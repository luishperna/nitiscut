//! Real-time synchronized audio output for Edit viewport playback (P0 #5).
//!
//! Decodes clip or voiceover audio via FFmpeg into interleaved `f32le` PCM and feeds
//! the OS default audio output device through `cpal` without blocking the UI or video loop.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream};
use crossbeam_channel::{bounded, Receiver, SendTimeoutError};
use nitiscut_media_io::ffmpeg_command;
use std::collections::VecDeque;
use std::io::Read;
use std::path::Path;
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// Builds a valid FFmpeg audio filter chain (`atempo` + `volume`) for speeds in `[0.25, 16.0]`.
pub fn build_audio_filter_chain(speed: f32, volume: f32) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut remaining = speed.clamp(0.25, 16.0);
    while remaining > 2.0 + 0.001 {
        parts.push("atempo=2.0".to_owned());
        remaining /= 2.0;
    }
    while remaining < 0.5 - 0.001 {
        parts.push("atempo=0.5".to_owned());
        remaining /= 0.5;
    }
    if (remaining - 1.0).abs() > 0.005 {
        parts.push(format!("atempo={remaining:.3}"));
    }
    if (volume - 1.0).abs() > 0.005 {
        parts.push(format!("volume={:.3}", volume.clamp(0.0, 2.0)));
    }
    parts.join(",")
}

/// Active background audio playback stream backed by FFmpeg PCM decode + `cpal` output.
pub struct ActiveAudioPlayer {
    stop: Arc<AtomicBool>,
    child: Option<Child>,
    feeder: Option<JoinHandle<()>>,
    stream: Option<Stream>,
}

impl ActiveAudioPlayer {
    /// Spawns audio playback for a media file starting at `source_ms` for `remaining_ms`.
    ///
    /// Returns `None` gracefully if no audio output device is available or if spawning fails.
    pub fn spawn(
        path: &Path,
        source_ms: u64,
        remaining_ms: u64,
        speed: f32,
        volume: f32,
    ) -> Option<Self> {
        if remaining_ms == 0 || volume <= 0.001 {
            return None;
        }

        let host = cpal::default_host();
        let device = host.default_output_device()?;
        let supported = device.default_output_config().ok()?;
        let sample_format = supported.sample_format();
        let config: cpal::StreamConfig = supported.into();
        let sample_rate = config.sample_rate.0;
        let channels = config.channels;

        let seek_secs = format!("{:.3}", source_ms as f64 / 1000.0);
        let dur_secs = format!("{:.3}", remaining_ms as f64 / 1000.0);
        let af = build_audio_filter_chain(speed, volume);

        let mut cmd = ffmpeg_command();
        cmd.args(["-v", "error", "-ss", &seek_secs, "-i"])
            .arg(path)
            .args(["-t", &dur_secs, "-vn", "-sn", "-dn"]);
        if !af.is_empty() {
            cmd.args(["-af", &af]);
        }
        let mut child = cmd
            .args([
                "-ar",
                &sample_rate.to_string(),
                "-ac",
                &channels.to_string(),
                "-f",
                "f32le",
                "pipe:1",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;

        let mut stdout = child.stdout.take()?;
        let (tx, rx) = bounded::<Vec<f32>>(24);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_feeder = Arc::clone(&stop);

        let feeder = thread::Builder::new()
            .name("nitiscut-audio-feeder".to_owned())
            .spawn(move || {
                let mut byte_buf = [0_u8; 4096];
                while !stop_feeder.load(Ordering::Relaxed) {
                    match stdout.read(&mut byte_buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let sample_count = n / 4;
                            if sample_count == 0 {
                                continue;
                            }
                            let mut samples = Vec::with_capacity(sample_count);
                            for &chunk in byte_buf[..sample_count * 4].as_chunks::<4>().0 {
                                samples.push(f32::from_le_bytes(chunk));
                            }
                            let mut pending_samples = samples;
                            loop {
                                if stop_feeder.load(Ordering::Relaxed) {
                                    return;
                                }
                                match tx.send_timeout(pending_samples, Duration::from_millis(20)) {
                                    Ok(()) => break,
                                    Err(SendTimeoutError::Timeout(unsent)) => {
                                        pending_samples = unsent;
                                    }
                                    Err(SendTimeoutError::Disconnected(_)) => return,
                                }
                            }
                        }
                    }
                }
            })
            .ok()?;

        let fade_samples = ((sample_rate as usize) * (channels as usize) / 200).max(64);
        let stream = build_stream(
            &device,
            &config,
            sample_format,
            rx,
            Arc::clone(&stop),
            fade_samples,
        )?;
        if stream.play().is_err() {
            stop.store(true, Ordering::Relaxed);
            drop(stream);
            let _ = child.kill();
            let _ = child.wait();
            let _ = feeder.join();
            return None;
        }

        Some(Self {
            stop,
            child: Some(child),
            feeder: Some(feeder),
            stream: Some(stream),
        })
    }

    /// Immediately stops audio output and terminates the backing FFmpeg decoder without deadlocking.
    pub fn stop(mut self) {
        self.shutdown_inner();
    }

    fn shutdown_inner(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Drop the cpal Stream FIRST so its Receiver disconnects immediately and unblocks
        // any bounded send in the feeder thread before we join it.
        drop(self.stream.take());
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(handle) = self.feeder.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ActiveAudioPlayer {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

fn pull_sample(
    rx: &Receiver<Vec<f32>>,
    pending: &mut VecDeque<f32>,
    stop: &AtomicBool,
    fade_in_pos: &mut usize,
    fade_samples: usize,
) -> f32 {
    if stop.load(Ordering::Relaxed) {
        return 0.0;
    }
    if pending.is_empty() {
        if let Ok(chunk) = rx.try_recv() {
            pending.extend(chunk);
        }
    }
    let raw = pending.pop_front().unwrap_or(0.0);
    if *fade_in_pos < fade_samples {
        let gain = (*fade_in_pos as f32) / (fade_samples as f32);
        *fade_in_pos += 1;
        raw * gain
    } else {
        raw
    }
}

fn build_stream(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    format: SampleFormat,
    rx: Receiver<Vec<f32>>,
    stop: Arc<AtomicBool>,
    fade_samples: usize,
) -> Option<Stream> {
    let mut pending: VecDeque<f32> = VecDeque::with_capacity(2048);
    let mut fade_in_pos: usize = 0;
    let err_fn = |err| {
        tracing::debug!(error = %err, "cpal editor audio output stream error");
    };

    match format {
        SampleFormat::F32 => device
            .build_output_stream(
                config,
                move |data: &mut [f32], _| {
                    for out in data.iter_mut() {
                        *out =
                            pull_sample(&rx, &mut pending, &stop, &mut fade_in_pos, fade_samples)
                                .clamp(-1.0, 1.0);
                    }
                },
                err_fn,
                None,
            )
            .ok(),
        SampleFormat::I16 => device
            .build_output_stream(
                config,
                move |data: &mut [i16], _| {
                    for out in data.iter_mut() {
                        let s =
                            pull_sample(&rx, &mut pending, &stop, &mut fade_in_pos, fade_samples)
                                .clamp(-1.0, 1.0);
                        *out = (s * f32::from(i16::MAX)) as i16;
                    }
                },
                err_fn,
                None,
            )
            .ok(),
        SampleFormat::U16 => device
            .build_output_stream(
                config,
                move |data: &mut [u16], _| {
                    for out in data.iter_mut() {
                        let s =
                            pull_sample(&rx, &mut pending, &stop, &mut fade_in_pos, fade_samples)
                                .clamp(-1.0, 1.0);
                        *out = ((s * 0.5 + 0.5) * f32::from(u16::MAX)) as u16;
                    }
                },
                err_fn,
                None,
            )
            .ok(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_chained_atempo_and_volume_filters() {
        assert_eq!(build_audio_filter_chain(1.0, 1.0), "");
        assert_eq!(build_audio_filter_chain(2.0, 1.0), "atempo=2.000");
        assert_eq!(
            build_audio_filter_chain(4.0, 0.5),
            "atempo=2.0,atempo=2.000,volume=0.500"
        );
        assert_eq!(
            build_audio_filter_chain(16.0, 1.0),
            "atempo=2.0,atempo=2.0,atempo=2.0,atempo=2.000"
        );
        assert_eq!(
            build_audio_filter_chain(0.5, 1.5),
            "atempo=0.500,volume=1.500"
        );
    }
}
