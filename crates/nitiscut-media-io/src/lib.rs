//! Media I/O bounded context: FFmpeg HW recording, export planner, and live voiceover (RF10).

pub mod exporter;

pub use exporter::{build_export_plan, ExportPlan, ExportStrategy, FfmpegExporter};

/// Errors emitted by media recording, export, or voiceover adapters.
#[derive(Debug, thiserror::Error)]
pub enum MediaIoError {
    /// Wrapper for domain-level failures.
    #[error(transparent)]
    Domain(#[from] nitiscut_domain::DomainError),
}
