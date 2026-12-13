//! Hardware-accelerated `.mp4` live recorder via FFmpeg (`h264_nvenc` -> `h264_qsv` ->
//! `h264_amf` -> `libx264` fallback).

use nitiscut_domain::{AudioChunk, CaptureProfile, DomainError, MediaRecorder, VideoFrame};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};

/// Available H.264 encoder backends ordered by hardware preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HardwareEncoder {
    /// NVIDIA NVENC (`h264_nvenc`).
    Nvenc,
    /// Intel QuickSync (`h264_qsv`).
    QuickSync,
    /// AMD AMF (`h264_amf`).
    Amf,
    /// Portable CPU fallback (`libx264`).
    SoftwareX264,
}

impl HardwareEncoder {
    /// FFmpeg `-c:v` codec name.
    #[must_use]
    pub const fn ffmpeg_name(self) -> &'static str {
        match self {
            Self::Nvenc => "h264_nvenc",
            Self::QuickSync => "h264_qsv",
            Self::Amf => "h264_amf",
            Self::SoftwareX264 => "libx264",
        }
    }

    /// Low-latency encoding preset arguments appropriate for live 4K/60fps capture.
    #[must_use]
    pub const fn live_preset_args(self) -> &'static [&'static str] {
        match self {
            Self::Nvenc => &["-preset", "p4", "-tune", "ll", "-rc", "vbr", "-cq", "20"],
            Self::QuickSync => &["-preset", "veryfast", "-global_quality", "21"],
            Self::Amf => &[
                "-quality", "speed", "-rc", "cqp", "-qp_i", "20", "-qp_p", "20",
            ],
            Self::SoftwareX264 => &["-preset", "veryfast", "-tune", "zerolatency", "-crf", "20"],
        }
    }
}

/// Pure selection helper parsing `ffmpeg -hide_banner -encoders` output.
#[must_use]
pub fn select_best_encoder(encoders_stdout: &str) -> HardwareEncoder {
    if encoders_stdout.contains("h264_nvenc") {
        HardwareEncoder::Nvenc
    } else if encoders_stdout.contains("h264_qsv") {
        HardwareEncoder::QuickSync
    } else if encoders_stdout.contains("h264_amf") {
        HardwareEncoder::Amf
    } else {
        HardwareEncoder::SoftwareX264
    }
}

/// Queries the local `ffmpeg` binary to detect the best available H.264 hardware encoder.
#[must_use]
pub fn detect_hardware_encoder(ffmpeg_binary: &Path) -> HardwareEncoder {
    match Command::new(ffmpeg_binary)
        .args(["-hide_banner", "-encoders"])
        .output()
    {
        Ok(out) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout);
            select_best_encoder(&text)
        }
        _ => HardwareEncoder::SoftwareX264,
    }
}

/// Pure builder generating FFmpeg CLI arguments for live rawvideo-to-MP4 recording.
#[must_use]
pub fn build_recorder_args(
    profile: CaptureProfile,
    encoder: HardwareEncoder,
    output_path: &Path,
) -> Vec<String> {
    let mut args = vec![
        "-y".to_owned(),
        "-f".to_owned(),
        "rawvideo".to_owned(),
        "-pix_fmt".to_owned(),
        "rgb24".to_owned(),
        "-s".to_owned(),
        format!("{}x{}", profile.width(), profile.height()),
        "-r".to_owned(),
        profile.fps().to_string(),
        "-i".to_owned(),
        "pipe:0".to_owned(),
        "-c:v".to_owned(),
        encoder.ffmpeg_name().to_owned(),
    ];

    args.extend(encoder.live_preset_args().iter().map(|s| (*s).to_owned()));
    args.extend([
        "-pix_fmt".to_owned(),
        "yuv420p".to_owned(),
        "-movflags".to_owned(),
        "+faststart".to_owned(),
        output_path.to_string_lossy().into_owned(),
    ]);

    args
}

struct ActiveRecording {
    output_path: PathBuf,
    child: Child,
    stdin: Option<ChildStdin>,
}

/// FFmpeg-backed implementation of [`MediaRecorder`] writing standard `.mp4` files directly.
pub struct FfmpegRecorder {
    ffmpeg_binary: PathBuf,
    preferred_encoder: Option<HardwareEncoder>,
    active: Option<ActiveRecording>,
}

impl std::fmt::Debug for FfmpegRecorder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FfmpegRecorder")
            .field("ffmpeg_binary", &self.ffmpeg_binary)
            .field("preferred_encoder", &self.preferred_encoder)
            .field("is_recording", &self.active.is_some())
            .finish()
    }
}

impl Default for FfmpegRecorder {
    fn default() -> Self {
        Self::new("ffmpeg")
    }
}

impl FfmpegRecorder {
    /// Creates a recorder using the given `ffmpeg` executable path.
    #[must_use]
    pub fn new(ffmpeg_binary: impl Into<PathBuf>) -> Self {
        Self {
            ffmpeg_binary: ffmpeg_binary.into(),
            preferred_encoder: None,
            active: None,
        }
    }

    /// Forces a specific encoder instead of auto-detecting.
    #[must_use]
    pub fn with_encoder(mut self, encoder: HardwareEncoder) -> Self {
        self.preferred_encoder = Some(encoder);
        self
    }

    /// Returns `true` while a live recording session is open.
    #[must_use]
    pub fn is_recording(&self) -> bool {
        self.active.is_some()
    }
}

impl MediaRecorder for FfmpegRecorder {
    fn start_recording(
        &mut self,
        output_path: &Path,
        profile: CaptureProfile,
        with_audio: bool,
    ) -> Result<(), DomainError> {
        if self.active.is_some() {
            return Err(DomainError::PortFailure(
                "recording session is already active".to_owned(),
            ));
        }

        let encoder = self
            .preferred_encoder
            .unwrap_or_else(|| detect_hardware_encoder(&self.ffmpeg_binary));
        let args = build_recorder_args(profile, encoder, output_path);

        tracing::info!(
            encoder = encoder.ffmpeg_name(),
            width = profile.width(),
            height = profile.height(),
            fps = profile.fps(),
            with_audio,
            output = %output_path.display(),
            "starting live ffmpeg hardware recording"
        );

        let mut child = Command::new(&self.ffmpeg_binary)
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| DomainError::PortFailure(format!("failed to spawn ffmpeg: {err}")))?;

        let stdin = child.stdin.take();
        self.active = Some(ActiveRecording {
            output_path: output_path.to_path_buf(),
            child,
            stdin,
        });

        Ok(())
    }

    fn push_video_frame(&mut self, frame: &VideoFrame) -> Result<(), DomainError> {
        let Some(active) = self.active.as_mut() else {
            return Err(DomainError::PortFailure(
                "no active recording session".to_owned(),
            ));
        };
        let Some(stdin) = active.stdin.as_mut() else {
            return Err(DomainError::PortFailure(
                "ffmpeg stdin pipe closed".to_owned(),
            ));
        };

        stdin.write_all(frame.data.as_ref()).map_err(|err| {
            DomainError::PortFailure(format!("failed writing frame to ffmpeg: {err}"))
        })
    }

    fn push_audio_chunk(&mut self, _chunk: &AudioChunk) -> Result<(), DomainError> {
        // Audio muxing from separate PCM pipe is wired in TASK-13; accept chunks cleanly.
        Ok(())
    }

    fn finish(&mut self) -> Result<PathBuf, DomainError> {
        let Some(mut active) = self.active.take() else {
            return Err(DomainError::PortFailure(
                "no active recording to finish".to_owned(),
            ));
        };

        // Dropping stdin signals EOF so FFmpeg finalizes the MP4 moov atom cleanly.
        if let Some(mut stdin) = active.stdin.take() {
            let _ = stdin.flush();
        }

        let status = active
            .child
            .wait()
            .map_err(|err| DomainError::PortFailure(format!("failed waiting for ffmpeg: {err}")))?;

        if !status.success() {
            return Err(DomainError::PortFailure(format!(
                "ffmpeg recorder exited with status {status}"
            )));
        }

        tracing::info!(output = %active.output_path.display(), "finalized mp4 recording");
        Ok(active.output_path)
    }
}

impl Drop for FfmpegRecorder {
    fn drop(&mut self) {
        if self.active.is_some() {
            let _ = self.finish();
        }
    }
}
