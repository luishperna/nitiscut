//! Motion detection bounded context (parallel pixel-diff with `image` + `rayon`
//! and pre-roll/post-roll recording state machine).

pub mod detector;
pub mod ring_buffer;

pub use detector::MotionDetector;
pub use ring_buffer::PreRollBuffer;

/// Errors emitted by the motion analysis engine.
#[derive(Debug, thiserror::Error)]
pub enum MotionError {
    /// Wrapper for domain-level failures.
    #[error(transparent)]
    Domain(#[from] nitiscut_domain::DomainError),
}
