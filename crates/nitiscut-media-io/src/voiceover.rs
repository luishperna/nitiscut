//! Live synchronized voiceover recorder (`cpal` -> standard PCM16 WAV) for RF10.
//!
//! Uses a dedicated thread to own the `!Send` `cpal::Stream`, keeping
//! `CpalVoiceoverRecorder` 100% `Send` and safe.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::SampleFormat;
use crossbeam_channel::{bounded, Sender};
use nitiscut_domain::{DomainError, RecordedVoiceover, VoiceoverRecorder};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

/// Writes interleaved `f32` samples (`-1.0..=1.0`) to a standard 16-bit PCM RIFF/WAVE file
/// and returns the exact audio duration in milliseconds.
pub fn write_wav_pcm16(
    path: &Path,
    sample_rate: u32,
    channels: u16,
    samples: &[f32],
) -> Result<u64, DomainError> {
    let safe_channels = channels.max(1);
    let safe_rate = sample_rate.max(1);
    let bits_per_sample: u16 = 16;
    let byte_rate = safe_rate * u32::from(safe_channels) * u32::from(bits_per_sample / 8);
    let block_align = safe_channels * (bits_per_sample / 8);
    let data_bytes = (samples.len() * 2) as u32;
    let riff_size = 36_u32.saturating_add(data_bytes);

    let file = File::create(path)
        .map_err(|err| DomainError::PortFailure(format!("failed creating wav file: {err}")))?;
    let mut writer = BufWriter::new(file);

    let write_all = |w: &mut BufWriter<File>, bytes: &[u8]| -> Result<(), DomainError> {
        w.write_all(bytes)
            .map_err(|err| DomainError::PortFailure(format!("failed writing wav header: {err}")))
    };

    write_all(&mut writer, b"RIFF")?;
    write_all(&mut writer, &riff_size.to_le_bytes())?;
    write_all(&mut writer, b"WAVE")?;
    write_all(&mut writer, b"fmt ")?;
    write_all(&mut writer, &16_u32.to_le_bytes())?;
    write_all(&mut writer, &1_u16.to_le_bytes())?; // PCM format
    write_all(&mut writer, &safe_channels.to_le_bytes())?;
    write_all(&mut writer, &safe_rate.to_le_bytes())?;
    write_all(&mut writer, &byte_rate.to_le_bytes())?;
    write_all(&mut writer, &block_align.to_le_bytes())?;
    write_all(&mut writer, &bits_per_sample.to_le_bytes())?;
    write_all(&mut writer, b"data")?;
    write_all(&mut writer, &data_bytes.to_le_bytes())?;

    for &sample in samples {
        let clamped = sample.clamp(-1.0, 1.0);
        let pcm = (clamped * f32::from(i16::MAX)).round() as i16;
        writer
            .write_all(&pcm.to_le_bytes())
            .map_err(|err| DomainError::PortFailure(format!("failed writing wav sample: {err}")))?;
    }

    writer
        .flush()
        .map_err(|err| DomainError::PortFailure(format!("failed flushing wav file: {err}")))?;

    let frames = samples.len() as u64 / u64::from(safe_channels);
    let duration_ms = (frames * 1_000) / u64::from(safe_rate);
    Ok(duration_ms.max(1))
}

struct ActiveVoiceover {
    output_path: PathBuf,
    sample_rate: u32,
    channels: u16,
    samples: Arc<Mutex<Vec<f32>>>,
    shutdown_tx: Sender<()>,
    worker: JoinHandle<()>,
}

fn compute_vo_vu(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f32 = samples.iter().map(|&s| s * s).sum();
    ((sum_sq / samples.len() as f32).sqrt() * 3.2).clamp(0.0, 1.0)
}

/// Live microphone voiceover recorder implementing [`VoiceoverRecorder`] (RF10).
#[derive(Default)]
pub struct CpalVoiceoverRecorder {
    active: Option<ActiveVoiceover>,
    device_name: Option<String>,
    level_bits: Arc<AtomicU32>,
}

impl std::fmt::Debug for CpalVoiceoverRecorder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CpalVoiceoverRecorder")
            .field("is_recording", &self.active.is_some())
            .field("device_name", &self.device_name)
            .finish()
    }
}

impl CpalVoiceoverRecorder {
    /// Creates an idle voiceover recorder.
    #[must_use]
    pub fn new() -> Self {
        Self {
            active: None,
            device_name: None,
            level_bits: Arc::new(AtomicU32::new(0.0_f32.to_bits())),
        }
    }

    /// Selects a specific microphone input device by name (`None` uses system default).
    pub fn set_device_name(&mut self, name: Option<String>) {
        self.device_name = name;
    }

    /// Returns a shared atomic handle storing the live normalized VU level (`f32::to_bits`).
    #[must_use]
    pub fn level_handle(&self) -> Arc<AtomicU32> {
        Arc::clone(&self.level_bits)
    }
}

impl VoiceoverRecorder for CpalVoiceoverRecorder {
    fn start(&mut self, output_path: &Path) -> Result<(), DomainError> {
        if self.active.is_some() {
            return Err(DomainError::PortFailure(
                "voiceover recording is already active".to_owned(),
            ));
        }

        let (ready_tx, ready_rx) = bounded::<Result<(u32, u16), DomainError>>(1);
        let (shutdown_tx, shutdown_rx) = bounded::<()>(1);
        let samples: Arc<Mutex<Vec<f32>>> = Arc::new(Mutex::new(Vec::new()));
        let samples_worker = Arc::clone(&samples);
        let preferred_device = self.device_name.clone();
        let level_bits = Arc::clone(&self.level_bits);
        level_bits.store(0.0_f32.to_bits(), Ordering::Relaxed);

        let worker = thread::Builder::new()
            .name("nitiscut-voiceover".to_owned())
            .spawn(move || {
                let init = (|| -> Result<(cpal::Stream, u32, u16), DomainError> {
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
                            DomainError::PortFailure(
                                "no microphone available for voiceover".to_owned(),
                            )
                        })?;
                    let config = device.default_input_config().map_err(|err| {
                        DomainError::PortFailure(format!("failed to read mic config: {err}"))
                    })?;

                    let sample_rate = config.sample_rate();
                    let channels = config.channels();
                    let err_fn = |err| tracing::error!(error = %err, "voiceover cpal error");

                    let stream = match config.sample_format() {
                        SampleFormat::F32 => {
                            let buf = Arc::clone(&samples_worker);
                            let lvl = Arc::clone(&level_bits);
                            device.build_input_stream(
                                config.into(),
                                move |data: &[f32], _| {
                                    lvl.store(compute_vo_vu(data).to_bits(), Ordering::Relaxed);
                                    if let Ok(mut guard) = buf.lock() {
                                        guard.extend_from_slice(data);
                                    }
                                },
                                err_fn,
                                None,
                            )
                        }
                        SampleFormat::I16 => {
                            let buf = Arc::clone(&samples_worker);
                            let lvl = Arc::clone(&level_bits);
                            device.build_input_stream(
                                config.into(),
                                move |data: &[i16], _| {
                                    let converted: Vec<f32> = data
                                        .iter()
                                        .map(|&s| f32::from(s) / f32::from(i16::MAX))
                                        .collect();
                                    lvl.store(
                                        compute_vo_vu(&converted).to_bits(),
                                        Ordering::Relaxed,
                                    );
                                    if let Ok(mut guard) = buf.lock() {
                                        guard.extend_from_slice(&converted);
                                    }
                                },
                                err_fn,
                                None,
                            )
                        }
                        other => {
                            return Err(DomainError::PortFailure(format!(
                                "unsupported voiceover format: {other:?}"
                            )));
                        }
                    }
                    .map_err(|err| {
                        DomainError::PortFailure(format!("failed to open voiceover stream: {err}"))
                    })?;

                    stream.play().map_err(|err| {
                        DomainError::PortFailure(format!("failed to start voiceover stream: {err}"))
                    })?;

                    Ok((stream, sample_rate, channels))
                })();

                match init {
                    Ok((stream, sr, ch)) => {
                        let _ = ready_tx.send(Ok((sr, ch)));
                        let _ = shutdown_rx.recv();
                        drop(stream);
                    }
                    Err(err) => {
                        let _ = ready_tx.send(Err(err));
                    }
                }
            })
            .map_err(|err| {
                DomainError::PortFailure(format!("failed to spawn voiceover thread: {err}"))
            })?;

        match ready_rx.recv() {
            Ok(Ok((sample_rate, channels))) => {
                self.active = Some(ActiveVoiceover {
                    output_path: output_path.to_path_buf(),
                    sample_rate,
                    channels,
                    samples,
                    shutdown_tx,
                    worker,
                });
                tracing::info!(
                    sample_rate,
                    channels,
                    output = %output_path.display(),
                    "started live voiceover recording (RF10)"
                );
                Ok(())
            }
            Ok(Err(err)) => {
                let _ = worker.join();
                Err(err)
            }
            Err(_) => {
                let _ = worker.join();
                Err(DomainError::PortFailure(
                    "voiceover thread exited unexpectedly during startup".to_owned(),
                ))
            }
        }
    }

    fn stop(&mut self) -> Result<RecordedVoiceover, DomainError> {
        let Some(active) = self.active.take() else {
            return Err(DomainError::PortFailure(
                "no active voiceover recording to stop".to_owned(),
            ));
        };

        let _ = active.shutdown_tx.send(());
        let _ = active.worker.join();

        let captured = active
            .samples
            .lock()
            .map_err(|_| DomainError::PortFailure("voiceover buffer lock poisoned".to_owned()))?;
        let duration_ms = write_wav_pcm16(
            &active.output_path,
            active.sample_rate,
            active.channels,
            &captured,
        )?;

        tracing::info!(
            duration_ms,
            output = %active.output_path.display(),
            "saved live voiceover WAV (RF10)"
        );

        Ok(RecordedVoiceover {
            output_path: active.output_path,
            duration_ms,
        })
    }

    fn is_recording(&self) -> bool {
        self.active.is_some()
    }
}
