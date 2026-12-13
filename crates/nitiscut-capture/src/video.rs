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
    CameraFormat, CameraIndex, FrameFormat, RequestedFormat, RequestedFormatType, Resolution,
};
use nokhwa::Camera;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Instant;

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
                CaptureProfile::new(
                    fmt.resolution().width_x,
                    fmt.resolution().height_y,
                    fmt.frame_rate(),
                )
                .ok()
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

                if let Err(err) = camera.open_stream() {
                    let _ = ready_tx.send(Err(DomainError::PortFailure(format!(
                        "failed to open camera stream: {err}"
                    ))));
                    return;
                }

                running.store(true, Ordering::Relaxed);
                let _ = ready_tx.send(Ok(()));

                let started_at = Instant::now();
                tracing::info!(
                    width = profile.width(),
                    height = profile.height(),
                    fps = profile.fps(),
                    "camera capture thread started"
                );

                while running.load(Ordering::Relaxed) {
                    match camera.frame() {
                        Ok(buffer) => {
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
                            tracing::warn!(error = %err, "failed to grab frame from camera");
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
