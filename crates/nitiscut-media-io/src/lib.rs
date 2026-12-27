//! Media I/O bounded context: FFmpeg HW recording, export planner, and live voiceover (RF10).

pub mod binaries;
pub mod exporter;
pub mod motion_scanner;
pub mod recorder;
pub mod voiceover;

pub use binaries::{
    background_command, ffmpeg_command, ffprobe_command, resolve_ffmpeg_binary,
    resolve_ffprobe_binary,
};
pub use exporter::{build_export_plan, ExportPlan, ExportStrategy, FfmpegExporter};
pub use motion_scanner::{
    build_motion_scan_args, plan_scan_chunks, recommended_scan_worker_count, FfmpegMotionScanner,
    DEFAULT_SCAN_FPS, DEFAULT_SCAN_HEIGHT, DEFAULT_SCAN_WIDTH,
};
pub use recorder::{
    active_encoder_label, build_recorder_args, detect_hardware_encoder,
    detect_hardware_hevc_encoder, select_best_encoder, warm_up_hardware_encoder, FfmpegRecorder,
    HardwareEncoder, HardwareHevcEncoder,
};
pub use voiceover::{write_wav_pcm16, CpalVoiceoverRecorder};

/// Errors emitted by media recording, export, or voiceover adapters.
#[derive(Debug, thiserror::Error)]
pub enum MediaIoError {
    /// Wrapper for domain-level failures.
    #[error(transparent)]
    Domain(#[from] nitiscut_domain::DomainError),
}
