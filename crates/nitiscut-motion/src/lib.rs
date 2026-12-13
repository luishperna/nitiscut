//! Motion detection bounded context (parallel pixel-diff + pre/post-roll).
//!
//! Full image + rayon motion engine is implemented in TASK-04.

/// Errors emitted by the motion analysis engine.
#[derive(Debug, thiserror::Error)]
pub enum MotionError {
    /// Wrapper for domain-level failures.
    #[error(transparent)]
    Domain(#[from] nitiscut_domain::DomainError),
}
