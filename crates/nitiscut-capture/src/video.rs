//! Camera capture adapter (`nokhwa`) supporting up to 4K/60fps (and 1080p/60fps)
//! with a dedicated capture thread feeding [`FrameFanOut`].
//!
//! Because `nokhwa::Camera` is `!Send` (thread-affine COM/Media Foundation on Windows),
//! the camera handle is constructed and polled exclusively inside the capture worker thread.

use crate::fanout::FrameFanOut;
use crossbeam_channel::bounded;
use nitiscut_domain::{
    CaptureProfile, DomainError, PixelFormat, TimecodeMs, VideoFrame, VideoSource,
};
use nokhwa::pixel_format::RgbFormat;
use nokhwa::utils::{
    ApiBackend, CameraFormat, CameraIndex, FrameFormat, RequestedFormat, RequestedFormatType,
    Resolution,
};
use nokhwa::Camera;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Enumerates human-readable names of available system camera devices.
#[must_use]
pub fn list_camera_devices() -> Vec<String> {
    match nokhwa::query(ApiBackend::Auto) {
        Ok(infos) if !infos.is_empty() => infos
            .into_iter()
            .enumerate()
            .map(|(i, info)| {
                let name = info.human_name();
                if name.trim().is_empty() {
                    format!("Câmera {}", i + 1)
                } else {
                    name
                }
            })
            .collect(),
        _ => vec!["Câmera padrão (0)".to_owned()],
    }
}

/// Native camera source backed by `nokhwa` (Media Foundation / V4L2 / AVFoundation).
pub struct NokhwaVideoSource {
    camera_index: CameraIndex,
    fanout: FrameFanOut,
    running: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for NokhwaVideoSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NokhwaVideoSource")
            .field("camera_index", &self.camera_index)
            .field("running", &self.running.load(Ordering::Relaxed))
            .finish()
    }
}

impl NokhwaVideoSource {
    /// Creates a new camera source for `index` publishing frames into `fanout`.
    #[must_use]
    pub fn new(index: u32, fanout: FrameFanOut) -> Self {
        Self {
            camera_index: CameraIndex::Index(index),
            fanout,
            running: Arc::new(AtomicBool::new(false)),
            worker: None,
        }
    }

    /// Switches the target camera device index (takes effect on next [`VideoSource::start`]).
    pub fn set_camera_index(&mut self, index: u32) {
        self.camera_index = CameraIndex::Index(index);
    }
}

impl VideoSource for NokhwaVideoSource {
    fn list_profiles(&self) -> Result<Vec<CaptureProfile>, DomainError> {
        let requested =
            RequestedFormat::new::<RgbFormat>(RequestedFormatType::AbsoluteHighestFrameRate);
        let mut camera = Camera::new(self.camera_index.clone(), requested)
            .map_err(|err| DomainError::PortFailure(format!("failed to open camera: {err}")))?;

        let formats = camera.compatible_camera_formats().map_err(|err| {
            DomainError::PortFailure(format!("failed to query camera formats: {err}"))
        })?;

        let mut profiles: Vec<CaptureProfile> = formats
            .into_iter()
            .filter_map(|fmt| {
                let res = fmt.resolution();
                if res.height_y < 360 || fmt.frame_rate() < 15 {
                    return None;
                }
                CaptureProfile::new(res.width_x, res.height_y, fmt.frame_rate()).ok()
            })
            .collect();

        profiles.sort_by(|a, b| {
            (b.width(), b.height(), b.fps()).cmp(&(a.width(), a.height(), a.fps()))
        });
        profiles.dedup();
        Ok(profiles)
    }

    fn start(&mut self, profile: CaptureProfile) -> Result<(), DomainError> {
        if self.running.load(Ordering::Relaxed) {
            return Ok(());
        }

        let (ready_tx, ready_rx) = bounded::<Result<(), DomainError>>(1);
        let camera_index = self.camera_index.clone();
        let running = Arc::clone(&self.running);
        let fanout = self.fanout.clone();

        let handle = thread::Builder::new()
            .name("nitiscut-camera-capture".to_owned())
            .spawn(move || {
                let target_format = CameraFormat::new(
                    Resolution::new(profile.width(), profile.height()),
                    FrameFormat::MJPEG,
                    profile.fps(),
                );
                let requested =
                    RequestedFormat::new::<RgbFormat>(RequestedFormatType::Closest(target_format));

                let mut camera = match Camera::new(camera_index, requested) {
                    Ok(cam) => cam,
                    Err(err) => {
                        let _ = ready_tx.send(Err(DomainError::PortFailure(format!(
                            "failed to open camera: {err}"
                        ))));
                        return;
                    }
                };

                // Negotiate the EXACT hardware format matching (width, height, fps) from the
                // camera's own advertised formats. Prioritize MJPEG over uncompressed NV12/YUYV
                // because USB webcams require MJPEG to deliver full 30fps at 4K/2K and 60fps at 1080p
                // (uncompressed NV12/YUYV often throttles down to 1-5fps over USB bandwidth).
                if let Ok(compat) = camera.compatible_camera_formats() {
                    let format_rank = |ff: FrameFormat| -> u8 {
                        match ff {
                            FrameFormat::MJPEG => 3,
                            FrameFormat::YUYV => 2,
                            FrameFormat::NV12 => 1,
                            _ => 0,
                        }
                    };
                    let best_exact = compat
                        .into_iter()
                        .filter(|fmt| {
                            fmt.resolution().width_x == profile.width()
                                && fmt.resolution().height_y == profile.height()
                                && fmt.frame_rate() == profile.fps()
                        })
                        .max_by_key(|fmt| format_rank(fmt.format()));

                    if let Some(exact_fmt) = best_exact {
                        let current = camera.camera_format();
                        let needs_switch = current.resolution() != exact_fmt.resolution()
                            || current.frame_rate() != exact_fmt.frame_rate()
                            || current.format() != exact_fmt.format();
                        if needs_switch {
                            let exact_req = RequestedFormat::new::<RgbFormat>(
                                RequestedFormatType::Exact(exact_fmt),
                            );
                            if let Err(err) = camera.set_camera_requset(exact_req) {
                                tracing::warn!(
                                    error = %err,
                                    ?exact_fmt,
                                    "failed applying exact camera format; using negotiated fallback"
                                );
                            }
                        }
                    }
                }

                if let Err(err) = camera.open_stream() {
                    let _ = ready_tx.send(Err(DomainError::PortFailure(format!(
                        "failed to open camera stream: {err}"
                    ))));
                    return;
                }

                running.store(true, Ordering::Relaxed);
                let _ = ready_tx.send(Ok(()));

                let started_at = Instant::now();
                let actual = camera.camera_format();
                tracing::info!(
                    requested_width = profile.width(),
                    requested_height = profile.height(),
                    requested_fps = profile.fps(),
                    actual_width = actual.resolution().width_x,
                    actual_height = actual.resolution().height_y,
                    actual_fps = actual.frame_rate(),
                    actual_format = ?actual.format(),
                    "camera capture thread started"
                );

                let mut consecutive_errors: u32 = 0;
                while running.load(Ordering::Relaxed) {
                    match camera.frame() {
                        Ok(buffer) => {
                            consecutive_errors = 0;
                            let res = buffer.resolution();
                            match buffer.decode_image::<RgbFormat>() {
                                Ok(rgb) => {
                                    let frame = VideoFrame {
                                        width: res.width_x,
                                        height: res.height_y,
                                        format: PixelFormat::Rgb24,
                                        timestamp: TimecodeMs::new(
                                            started_at.elapsed().as_millis() as u64,
                                        ),
                                        data: Arc::from(rgb.into_raw()),
                                    };
                                    fanout.publish(frame);
                                }
                                Err(err) => {
                                    tracing::warn!(error = %err, "failed to decode camera frame");
                                }
                            }
                        }
                        Err(err) => {
                            consecutive_errors = consecutive_errors.saturating_add(1);
                            if consecutive_errors == 1 || consecutive_errors.is_multiple_of(20) {
                                tracing::warn!(
                                    error = %err,
                                    consecutive_errors,
                                    "failed to grab frame from camera (backing off)"
                                );
                            }
                            let backoff_ms =
                                (25_u64 * u64::from(consecutive_errors.min(10))).min(250);
                            thread::sleep(Duration::from_millis(backoff_ms));
                        }
                    }
                }

                let _ = camera.stop_stream();
                tracing::info!("camera capture thread stopped");
            })
            .map_err(|err| {
                DomainError::PortFailure(format!("failed to spawn capture thread: {err}"))
            })?;

        match ready_rx.recv() {
            Ok(Ok(())) => {
                self.worker = Some(handle);
                Ok(())
            }
            Ok(Err(err)) => {
                self.running.store(false, Ordering::Relaxed);
                let _ = handle.join();
                Err(err)
            }
            Err(_) => {
                self.running.store(false, Ordering::Relaxed);
                let _ = handle.join();
                Err(DomainError::PortFailure(
                    "camera capture thread exited unexpectedly during startup".to_owned(),
                ))
            }
        }
    }

    fn stop(&mut self) -> Result<(), DomainError> {
        self.running.store(false, Ordering::Relaxed);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
        Ok(())
    }

    fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }
}

impl Drop for NokhwaVideoSource {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}
