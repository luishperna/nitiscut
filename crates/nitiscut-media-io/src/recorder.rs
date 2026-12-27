//! Hardware-accelerated `.mp4` live recorder via FFmpeg (`h264_nvenc` -> `h264_qsv` ->
//! `h264_amf` -> `libx264` fallback).

use crate::binaries::{background_command, resolve_ffmpeg_binary};
use crate::voiceover::write_wav_pcm16;
use nitiscut_domain::{AudioChunk, CaptureProfile, DomainError, MediaRecorder, VideoFrame};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::OnceLock;

static DETECTED_ENCODER: OnceLock<HardwareEncoder> = OnceLock::new();
static DETECTED_HEVC_ENCODER: OnceLock<HardwareHevcEncoder> = OnceLock::new();

/// Available H.265 / HEVC encoder backends ordered by hardware preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HardwareHevcEncoder {
    /// NVIDIA NVENC (`hevc_nvenc`).
    Nvenc,
    /// Intel QuickSync (`hevc_qsv`).
    QuickSync,
    /// AMD AMF (`hevc_amf`).
    Amf,
    /// Portable CPU fallback (`libx265`).
    SoftwareX265,
}

impl HardwareHevcEncoder {
    /// FFmpeg `-c:v` codec name.
    #[must_use]
    pub const fn ffmpeg_name(self) -> &'static str {
        match self {
            Self::Nvenc => "hevc_nvenc",
            Self::QuickSync => "hevc_qsv",
            Self::Amf => "hevc_amf",
            Self::SoftwareX265 => "libx265",
        }
    }

    /// Whether this backend uses dedicated GPU hardware acceleration.
    #[must_use]
    pub const fn is_hardware(self) -> bool {
        !matches!(self, Self::SoftwareX265)
    }

    /// Human-readable accelerator label for UI status and diagnostics.
    #[must_use]
    pub const fn display_label(self) -> &'static str {
        match self {
            Self::Nvenc => "GPU · NVIDIA NVENC (HEVC)",
            Self::QuickSync => "GPU · Intel QuickSync (HEVC)",
            Self::Amf => "GPU · AMD AMF (HEVC)",
            Self::SoftwareX265 => "CPU · libx265 (software)",
        }
    }

    /// High-throughput encoding arguments for fast HEVC MP4 export with universal `hvc1` tag.
    #[must_use]
    pub const fn export_preset_args(self) -> &'static [&'static str] {
        match self {
            Self::Nvenc => &[
                "-preset", "p3", "-rc", "vbr", "-cq", "22", "-b:v", "0", "-tag:v", "hvc1",
            ],
            Self::QuickSync => &[
                "-preset",
                "veryfast",
                "-global_quality",
                "22",
                "-tag:v",
                "hvc1",
            ],
            Self::Amf => &[
                "-quality", "speed", "-rc", "cqp", "-qp_i", "22", "-qp_p", "22", "-tag:v", "hvc1",
            ],
            Self::SoftwareX265 => &["-preset", "ultrafast", "-crf", "23", "-tag:v", "hvc1"],
        }
    }
}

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

    /// Whether this backend uses dedicated GPU hardware acceleration.
    #[must_use]
    pub const fn is_hardware(self) -> bool {
        !matches!(self, Self::SoftwareX264)
    }

    /// Human-readable accelerator label for UI status and diagnostics.
    #[must_use]
    pub const fn display_label(self) -> &'static str {
        match self {
            Self::Nvenc => "GPU · NVIDIA NVENC (H.264)",
            Self::QuickSync => "GPU · Intel QuickSync (H.264)",
            Self::Amf => "GPU · AMD AMF (H.264)",
            Self::SoftwareX264 => "CPU · libx264 (software)",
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

    /// High-throughput, YouTube/Reels-quality encoding arguments for fast video export.
    #[must_use]
    pub const fn export_preset_args(self) -> &'static [&'static str] {
        match self {
            Self::Nvenc => &["-preset", "p3", "-rc", "vbr", "-cq", "20", "-b:v", "0"],
            Self::QuickSync => &["-preset", "veryfast", "-global_quality", "20"],
            Self::Amf => &[
                "-quality", "speed", "-rc", "cqp", "-qp_i", "20", "-qp_p", "20",
            ],
            Self::SoftwareX264 => &["-preset", "veryfast", "-crf", "20"],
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

/// Probes the local `ffmpeg` binary with a tiny 256x256 encode to detect the best
/// actually working H.264 hardware encoder on this machine's GPU (cached process-wide).
#[must_use]
pub fn detect_hardware_encoder(ffmpeg_binary: &Path) -> HardwareEncoder {
    *DETECTED_ENCODER.get_or_init(|| {
        for candidate in [
            HardwareEncoder::Nvenc,
            HardwareEncoder::QuickSync,
            HardwareEncoder::Amf,
        ] {
            let ok = background_command(ffmpeg_binary)
                .args([
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "color=c=black:s=256x256:r=30:d=0.1",
                    "-pix_fmt",
                    "yuv420p",
                    "-c:v",
                    candidate.ffmpeg_name(),
                    "-f",
                    "null",
                    "-",
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());

            if ok {
                tracing::info!(
                    encoder = candidate.ffmpeg_name(),
                    "detected H.264 hardware encoder"
                );
                return candidate;
            }
            tracing::debug!(
                encoder = candidate.ffmpeg_name(),
                "H.264 hardware encoder unavailable"
            );
        }
        tracing::info!("falling back to software libx264 encoder");
        HardwareEncoder::SoftwareX264
    })
}

/// Probes the local `ffmpeg` binary with a tiny 256x256 encode to detect the best
/// actually working H.265 / HEVC hardware encoder on this machine's GPU (cached process-wide).
#[must_use]
pub fn detect_hardware_hevc_encoder(ffmpeg_binary: &Path) -> HardwareHevcEncoder {
    *DETECTED_HEVC_ENCODER.get_or_init(|| {
        for candidate in [
            HardwareHevcEncoder::Nvenc,
            HardwareHevcEncoder::QuickSync,
            HardwareHevcEncoder::Amf,
        ] {
            let ok = background_command(ffmpeg_binary)
                .args([
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "color=c=black:s=256x256:r=30:d=0.1",
                    "-pix_fmt",
                    "yuv420p",
                    "-c:v",
                    candidate.ffmpeg_name(),
                    "-f",
                    "null",
                    "-",
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());

            if ok {
                tracing::info!(
                    encoder = candidate.ffmpeg_name(),
                    "detected HEVC hardware encoder"
                );
                return candidate;
            }
            tracing::debug!(
                encoder = candidate.ffmpeg_name(),
                "HEVC hardware encoder unavailable"
            );
        }
        tracing::info!("falling back to software libx265 encoder");
        HardwareHevcEncoder::SoftwareX265
    })
}

/// Returns a human-readable label describing the active encoder for `codec`
/// (uses the cached probe result if already warmed up, without blocking if not yet probed).
#[must_use]
pub fn active_encoder_label(codec: nitiscut_domain::VideoCodec) -> &'static str {
    match codec {
        nitiscut_domain::VideoCodec::H264 => DETECTED_ENCODER
            .get()
            .map_or("Detectando GPU...", |enc| enc.display_label()),
        nitiscut_domain::VideoCodec::Hevc => DETECTED_HEVC_ENCODER
            .get()
            .map_or("Detectando GPU...", |enc| enc.display_label()),
    }
}

/// Warms up hardware encoder detection on a background thread so the first recorded take
/// or export never stalls while probing NVENC / QuickSync / AMF.
pub fn warm_up_hardware_encoder() {
    let ffmpeg_bin = resolve_ffmpeg_binary();
    let _ = std::thread::Builder::new()
        .name("nitiscut-hw-probe".to_owned())
        .spawn(move || {
            let h264_enc = detect_hardware_encoder(&ffmpeg_bin);
            let hevc_enc = detect_hardware_hevc_encoder(&ffmpeg_bin);
            tracing::info!(?h264_enc, ?hevc_enc, "hardware encoder probe pre-warmed");
        });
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
        // 1 keyframe per second so editor timeline scrubbing seeks in O(1) without long GOP decode
        "-g".to_owned(),
        profile.fps().to_string(),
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
    video_target_path: PathBuf,
    with_audio: bool,
    audio_samples: Vec<f32>,
    audio_sample_rate: u32,
    audio_channels: u16,
    child: Child,
    stdin: Option<ChildStdin>,
    frames_written: u64,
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
        Self::new(resolve_ffmpeg_binary())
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
        let video_target_path = if with_audio {
            output_path.with_extension("video.tmp.mp4")
        } else {
            output_path.to_path_buf()
        };
        let args = build_recorder_args(profile, encoder, &video_target_path);

        tracing::info!(
            encoder = encoder.ffmpeg_name(),
            width = profile.width(),
            height = profile.height(),
            fps = profile.fps(),
            with_audio,
            output = %output_path.display(),
            "starting live ffmpeg hardware recording"
        );

        let mut child = background_command(&self.ffmpeg_binary)
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| DomainError::PortFailure(format!("failed to spawn ffmpeg: {err}")))?;

        let stdin = child.stdin.take();
        self.active = Some(ActiveRecording {
            output_path: output_path.to_path_buf(),
            video_target_path,
            with_audio,
            audio_samples: Vec::new(),
            audio_sample_rate: 48_000,
            audio_channels: 1,
            child,
            stdin,
            frames_written: 0,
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
        })?;
        active.frames_written += 1;
        Ok(())
    }

    fn push_audio_chunk(&mut self, chunk: &AudioChunk) -> Result<(), DomainError> {
        let Some(active) = self.active.as_mut() else {
            return Ok(());
        };
        if active.with_audio && !chunk.samples.is_empty() {
            active.audio_sample_rate = chunk.sample_rate.max(8_000);
            active.audio_channels = chunk.channels.max(1);
            active.audio_samples.extend_from_slice(&chunk.samples);
        }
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
            let _ = std::fs::remove_file(&active.video_target_path);
            let _ = std::fs::remove_file(&active.output_path);
            return Err(DomainError::PortFailure(format!(
                "ffmpeg recorder exited with status {status}"
            )));
        }

        if active.frames_written == 0 {
            let _ = std::fs::remove_file(&active.video_target_path);
            let _ = std::fs::remove_file(&active.output_path);
            return Err(DomainError::PortFailure(
                "no video frames were written (waiting for motion in standby)".to_owned(),
            ));
        }

        // Mux captured microphone audio (RF09) losslessly into the final MP4 if present
        if active.with_audio {
            if !active.audio_samples.is_empty() {
                let wav_tmp = active.output_path.with_extension("audio.tmp.wav");
                let mux_ok = write_wav_pcm16(
                    &wav_tmp,
                    active.audio_sample_rate,
                    active.audio_channels,
                    &active.audio_samples,
                )
                .is_ok()
                    && background_command(&self.ffmpeg_binary)
                        .args(["-y", "-v", "error", "-i"])
                        .arg(&active.video_target_path)
                        .args(["-i"])
                        .arg(&wav_tmp)
                        .args([
                            "-c:v",
                            "copy",
                            "-c:a",
                            "aac",
                            "-b:a",
                            "192k",
                            "-shortest",
                            "-movflags",
                            "+faststart",
                        ])
                        .arg(&active.output_path)
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                        .is_ok_and(|s| s.success());

                let _ = std::fs::remove_file(&wav_tmp);
                if mux_ok {
                    let _ = std::fs::remove_file(&active.video_target_path);
                } else {
                    // Fallback: keep video-only take rather than losing the recording
                    let _ = std::fs::rename(&active.video_target_path, &active.output_path);
                }
            } else {
                let _ = std::fs::rename(&active.video_target_path, &active.output_path);
            }
        }

        tracing::info!(
            frames = active.frames_written,
            audio_samples = active.audio_samples.len(),
            output = %active.output_path.display(),
            "finalized mp4 recording"
        );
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
