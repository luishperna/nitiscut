//! Pure Domain-Driven Design (DDD) core for NitisCut.
//!
//! This crate has zero dependencies on UI frameworks, hardware capture, or FFmpeg.
//! Domain entities, value objects, events, and ports (traits) are implemented in TASK-02.

/// Top-level error type for domain invariant violations.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum DomainError {
    /// Placeholder variant until TASK-02 introduces full domain invariants.
    #[error("domain invariant violation: {0}")]
    InvariantViolation(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domain_error_formats_message() {
        let err = DomainError::InvariantViolation("test".to_owned());
        assert_eq!(err.to_string(), "domain invariant violation: test");
    }
}
