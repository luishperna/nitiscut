//! Microphone capture adapter (`cpal`) with live enable/mute toggle (RF09).
//!
//! Because `cpal::Stream` is intentionally `!Send` across platforms, the stream lives
//! exclusively on a dedicated audio host thread controlled via a shutdown channel.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::SampleFormat;
use crossbeam_channel::{bounded, Receiver, Sender, TrySendError};
use nitiscut_domain::{AudioChunk, AudioSource, DomainError, TimecodeMs};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Instant;

/// Default bounded capacity for captured PCM audio chunks.
pub const DEFAULT_AUDIO_CHANNEL_CAPACITY: usize = 128;

/// Enumerates human-readable names of available system microphone input devices.
#[must_use]
pub fn list_audio_input_devices() -> Vec<String> {
    let host = cpal::default_host();
    let mut names: Vec<String> = host
        .input_devices()
        .ok()
        .map(|devs| {
            devs.filter_map(|d| d.description().ok().map(|desc| desc.name().to_owned()))
                .filter(|n| !n.trim().is_empty())
                .collect()
        })
        .unwrap_or_default();
    if names.is_empty() {
        names.push("Microfone padrão".to_owned());
    }
    names
}

fn compute_vu_level(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f32 = samples.iter().map(|&s| s * s).sum();
    let rms = (sum_sq / samples.len() as f32).sqrt();
    // Map typical speech RMS (~0.02..0.35) cleanly to 0.0..=1.0
    (rms * 3.2).clamp(0.0, 1.0)
}

/// Live microphone source powered by `cpal` supporting seamless mute toggle (RF09).
pub struct CpalAudioSource {
    enabled: Arc<AtomicBool>,
    level_bits: Arc<AtomicU32>,
    device_name: Option<String>,
    tx: Sender<AudioChunk>,
    shutdown_tx: Option<Sender<()>>,
    worker: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for CpalAudioSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CpalAudioSource")
            .field("enabled", &self.enabled.load(Ordering::Relaxed))
            .field("stream_active", &self.worker.is_some())
            .finish()
    }
}

impl CpalAudioSource {
    /// Creates a new `CpalAudioSource` and returns `(source, audio_receiver)`.
    #[must_use]
    pub fn new(initially_enabled: bool) -> (Self, Receiver<AudioChunk>) {
        let (tx, rx) = bounded(DEFAULT_AUDIO_CHANNEL_CAPACITY);
        let source = Self {
            enabled: Arc::new(AtomicBool::new(initially_enabled)),
            level_bits: Arc::new(AtomicU32::new(0.0_f32.to_bits())),
            device_name: None,
            tx,
            shutdown_tx: None,
            worker: None,
        };
        (source, rx)
    }

    /// Returns a shared atomic handle so UI/controllers can toggle audio lock-free (RF09).
    #[must_use]
    pub fn enabled_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.enabled)
    }

    /// Returns a shared atomic handle storing the live normalized VU level (`f32::to_bits`).
    #[must_use]
    pub fn level_handle(&self) -> Arc<AtomicU32> {
        Arc::clone(&self.level_bits)
    }

    /// Selects a specific microphone input device by name (`None` uses system default).
    pub fn set_device_name(&mut self, name: Option<String>) {
        self.device_name = name;
    }
}

impl AudioSource for CpalAudioSource {
    fn set_enabled(&mut self, enabled: bool) -> Result<(), DomainError> {
        self.enabled.store(enabled, Ordering::Relaxed);
        tracing::info!(enabled, "microphone capture toggled (RF09)");
        Ok(())
    }

    fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    fn start(&mut self) -> Result<(), DomainError> {
        if self.worker.is_some() {
            return Ok(());
        }

        let (ready_tx, ready_rx) = bounded::<Result<(), DomainError>>(1);
        let (shutdown_tx, shutdown_rx) = bounded::<()>(1);
        let enabled = Arc::clone(&self.enabled);
        let level_bits = Arc::clone(&self.level_bits);
        let preferred_device = self.device_name.clone();
        let tx = self.tx.clone();

        let handle = thread::Builder::new()
            .name("nitiscut-audio-capture".to_owned())
            .spawn(move || {
                let init_result = (|| -> Result<cpal::Stream, DomainError> {
                    let host = cpal::default_host();
                    let device = preferred_device
                        .as_deref()
                        .and_then(|wanted| {
                            host.input_devices().ok().and_then(|mut devs| {
                                devs.find(|d| {
                                    d.description().ok().as_ref().map(|desc| desc.name())
                                        == Some(wanted)
                                })
                            })
                        })
                        .or_else(|| host.default_input_device())
                        .ok_or_else(|| {
                            DomainError::PortFailure("no microphone input device found".to_owned())
                        })?;

                    let config = device.default_input_config().map_err(|err| {
                        DomainError::PortFailure(format!(
                            "failed to query default input config: {err}"
                        ))
                    })?;

                    let sample_rate = config.sample_rate();
                    let channels = config.channels();
                    let started_at = Instant::now();

                    let err_fn = |err| {
                        tracing::error!(error = %err, "cpal input stream error");
                    };

                    let level_f32 = Arc::clone(&level_bits);
                    let level_i16 = Arc::clone(&level_bits);
                    let stream = match config.sample_format() {
                        SampleFormat::F32 => device.build_input_stream(
                            config.into(),
                            move |data: &[f32], _| {
                                if !enabled.load(Ordering::Relaxed) {
                                    level_f32.store(0.0_f32.to_bits(), Ordering::Relaxed);
                                    return;
                                }
                                let vu = compute_vu_level(data);
                                level_f32.store(vu.to_bits(), Ordering::Relaxed);
                                let chunk = AudioChunk {
                                    sample_rate,
                                    channels,
                                    timestamp: TimecodeMs::new(
                                        started_at.elapsed().as_millis() as u64
                                    ),
                                    samples: Arc::from(data),
                                };
                                if let Err(TrySendError::Full(_)) = tx.try_send(chunk) {
                                    tracing::trace!("audio channel full; dropping PCM chunk");
                                }
                            },
                            err_fn,
                            None,
                        ),
                        SampleFormat::I16 => device.build_input_stream(
                            config.into(),
                            move |data: &[i16], _| {
                                if !enabled.load(Ordering::Relaxed) {
                                    level_i16.store(0.0_f32.to_bits(), Ordering::Relaxed);
                                    return;
                                }
                                let converted: Vec<f32> = data
                                    .iter()
                                    .map(|&s| f32::from(s) / f32::from(i16::MAX))
                                    .collect();
                                let vu = compute_vu_level(&converted);
                                level_i16.store(vu.to_bits(), Ordering::Relaxed);
                                let chunk = AudioChunk {
                                    sample_rate,
                                    channels,
                                    timestamp: TimecodeMs::new(
                                        started_at.elapsed().as_millis() as u64
                                    ),
                                    samples: Arc::from(converted),
                                };
                                if let Err(TrySendError::Full(_)) = tx.try_send(chunk) {
                                    tracing::trace!("audio channel full; dropping PCM chunk");
                                }
                            },
                            err_fn,
                            None,
                        ),
                        other => {
                            return Err(DomainError::PortFailure(format!(
                                "unsupported microphone sample format: {other:?}"
                            )));
                        }
                    }
                    .map_err(|err| {
                        DomainError::PortFailure(format!("failed to build input stream: {err}"))
                    })?;

                    stream.play().map_err(|err| {
                        DomainError::PortFailure(format!("failed to start audio stream: {err}"))
                    })?;

                    tracing::info!(sample_rate, channels, "started cpal microphone capture");
                    Ok(stream)
                })();

                match init_result {
                    Ok(stream) => {
                        let _ = ready_tx.send(Ok(()));
                        // Keep the `!Send` cpal::Stream alive until shutdown is signaled.
                        let _ = shutdown_rx.recv();
                        drop(stream);
                        tracing::info!("stopped cpal microphone capture");
                    }
                    Err(err) => {
                        let _ = ready_tx.send(Err(err));
                    }
                }
            })
            .map_err(|err| {
                DomainError::PortFailure(format!("failed to spawn audio capture thread: {err}"))
            })?;

        match ready_rx.recv() {
            Ok(Ok(())) => {
                self.shutdown_tx = Some(shutdown_tx);
                self.worker = Some(handle);
                Ok(())
            }
            Ok(Err(err)) => {
                let _ = handle.join();
                Err(err)
            }
            Err(_) => {
                let _ = handle.join();
                Err(DomainError::PortFailure(
                    "audio capture thread exited unexpectedly during startup".to_owned(),
                ))
            }
        }
    }

    fn stop(&mut self) -> Result<(), DomainError> {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
        Ok(())
    }
}

impl Drop for CpalAudioSource {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}
