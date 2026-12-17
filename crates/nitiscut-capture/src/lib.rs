//! Capture bounded context adapter (`nokhwa` video up to 4K/60fps + `cpal` audio toggle, RF09)
//! with zero-copy bounded fan-out.

pub mod audio;
pub mod fanout;
pub mod video;

pub use audio::{list_audio_input_devices, CpalAudioSource, DEFAULT_AUDIO_CHANNEL_CAPACITY};
pub use fanout::{
    FanOutMetrics, FanOutReceivers, FanOutSnapshot, FrameFanOut, DEFAULT_MOTION_CAPACITY,
    DEFAULT_PREVIEW_CAPACITY, DEFAULT_RECORDER_CAPACITY,
};
pub use video::{list_camera_devices, NokhwaVideoSource};

/// Errors emitted by the capture subsystem.
#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    /// Wrapper for domain-level failures.
    #[error(transparent)]
    Domain(#[from] nitiscut_domain::DomainError),
}
