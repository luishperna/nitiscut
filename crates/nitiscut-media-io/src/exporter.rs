//! Pure FFmpeg export pipeline planner & executor (`-c copy` fast path vs `filter_complex`).

use crate::binaries::{background_command, resolve_ffmpeg_binary};
use nitiscut_domain::{
    DomainError, ExportPreset, ExportReport, MediaExporter, OverlayContent, Timeline, VideoCodec,
};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// Strategy chosen automatically by the export planner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportStrategy {
    /// Lossless remux (`-c copy`) when no speed, crop, volume, overlay, or audio mix is needed.
    StreamCopy,
    /// Full re-encode composition graph (`-filter_complex`) supporting RF05–RF08 and RF10.
    FilterComplex,
}

/// Complete, testable FFmpeg invocation plan generated from a [`Timeline`] and [`ExportPreset`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportPlan {
    /// Selected strategy (`StreamCopy` vs `FilterComplex`).
    pub strategy: ExportStrategy,
    /// Ordered CLI arguments to pass to the `ffmpeg` binary.
    pub args: Vec<String>,
    /// Optional concat demuxer manifest content (used when `StreamCopy` has multiple clips).
    pub concat_manifest: Option<String>,
}

/// Builds a deterministic [`ExportPlan`] from a [`Timeline`] and [`ExportPreset`].
pub fn build_export_plan(
    timeline: &Timeline,
    preset: &ExportPreset,
    output_path: &Path,
) -> Result<ExportPlan, DomainError> {
    if timeline.base_track.is_empty() {
        return Err(DomainError::EmptyTimeline);
    }

    if timeline.can_export_with_stream_copy(preset) {
        return Ok(build_stream_copy_plan(timeline, output_path));
    }

    Ok(build_filter_complex_plan(timeline, preset, output_path))
}

fn format_seconds(ms: u64) -> String {
    format!("{:.3}", ms as f64 / 1000.0)
}

/// Builds a valid FFmpeg `atempo` chain for any speed in `0.5x..=16.0x`.
/// FFmpeg's `atempo` filter accepts `[0.5, 2.0]`, so speeds `> 2.0` chain multiple `atempo=2.000` stages.
fn build_atempo_chain(speed: f32) -> String {
    let mut parts = Vec::new();
    let mut remaining = speed.clamp(0.5, 16.0);
    while remaining > 2.0 + 0.001 {
        parts.push("atempo=2.000".to_owned());
        remaining /= 2.0;
    }
    parts.push(format!("atempo={remaining:.3}"));
    parts.join(",")
}

fn escape_drawtext(input: &str) -> String {
    input
        .replace('\\', "\\\\")
        .replace(':', "\\:")
        .replace('\'', "\\'")
}

fn build_stream_copy_plan(timeline: &Timeline, output_path: &Path) -> ExportPlan {
    let clips = timeline.base_track.clips();
    let out_str = output_path.to_string_lossy().into_owned();

    if let [single] = clips {
        let args = vec![
            "-y".to_owned(),
            "-ss".to_owned(),
            format_seconds(single.in_ms()),
            "-to".to_owned(),
            format_seconds(single.out_ms()),
            "-i".to_owned(),
            single.source_path.to_string_lossy().into_owned(),
            "-c".to_owned(),
            "copy".to_owned(),
            "-movflags".to_owned(),
            "+faststart".to_owned(),
            out_str,
        ];
        return ExportPlan {
            strategy: ExportStrategy::StreamCopy,
            args,
            concat_manifest: None,
        };
    }

    let mut manifest = String::new();
    for clip in clips {
        let path_escaped = clip.source_path.to_string_lossy().replace('\'', "'\\''");
        let _ = writeln!(manifest, "file '{path_escaped}'");
        let _ = writeln!(manifest, "inpoint {}", format_seconds(clip.in_ms()));
        let _ = writeln!(manifest, "outpoint {}", format_seconds(clip.out_ms()));
    }

    let args = vec![
        "-y".to_owned(),
        "-f".to_owned(),
        "concat".to_owned(),
        "-safe".to_owned(),
        "0".to_owned(),
        "-i".to_owned(),
        "concat_list.txt".to_owned(),
        "-c".to_owned(),
        "copy".to_owned(),
        "-movflags".to_owned(),
        "+faststart".to_owned(),
        out_str,
    ];

    ExportPlan {
        strategy: ExportStrategy::StreamCopy,
        args,
        concat_manifest: Some(manifest),
    }
}

fn build_filter_complex_plan(
    timeline: &Timeline,
    preset: &ExportPreset,
    output_path: &Path,
) -> ExportPlan {
    let mut args: Vec<String> = vec!["-y".to_owned()];
    let mut filter_parts: Vec<String> = Vec::new();
    let mut next_input_idx: usize = 0;

    // 1. Base magnetic track clips (RF01, RF05, RF06)
    let clips = timeline.base_track.clips();
    let mut concat_inputs = String::new();

    for (idx, clip) in clips.iter().enumerate() {
        let input_idx = next_input_idx;
        next_input_idx += 1;

        args.push("-i".to_owned());
        args.push(clip.source_path.to_string_lossy().into_owned());

        let start_s = format_seconds(clip.in_ms());
        let end_s = format_seconds(clip.out_ms());
        let speed = clip.speed.value();
        let zoom = clip.crop.zoom();
        let out_w = preset.width;
        let out_h = preset.height;
        let scaled_w = ((f64::from(out_w) * f64::from(zoom)).round() as u32).max(out_w);
        let scaled_h = ((f64::from(out_h) * f64::from(zoom)).round() as u32).max(out_h);
        let pan_x_frac = (f64::from(clip.crop.pan_x()) + 1.0) * 0.5;
        let pan_y_frac = (f64::from(clip.crop.pan_y()) + 1.0) * 0.5;

        // Video chain: trim -> reset pts -> speed -> scale (with aspect cover + zoom) -> crop -> fps
        filter_parts.push(format!(
            "[{input_idx}:v]trim=start={start_s}:end={end_s},setpts=(PTS-STARTPTS)/{speed:.3},\
             scale={scaled_w}:{scaled_h}:force_original_aspect_ratio=increase,\
             crop={out_w}:{out_h}:(iw-{out_w})*{pan_x_frac:.3}:(ih-{out_h})*{pan_y_frac:.3},\
             fps={fps},setsar=1[v{idx}]",
            fps = preset.fps
        ));

        // Audio chain: atrim -> reset pts -> atempo -> volume/mute
        let gain = if clip.muted { 0.0 } else { clip.volume.value() };
        let atempo = build_atempo_chain(speed);
        filter_parts.push(format!(
            "[{input_idx}:a]atrim=start={start_s}:end={end_s},asetpts=PTS-STARTPTS,\
             {atempo},volume={gain:.3}[a{idx}]"
        ));

        let _ = write!(concat_inputs, "[v{idx}][a{idx}]");
    }

    filter_parts.push(format!(
        "{concat_inputs}concat=n={}:v=1:a=1[v_base][a_base]",
        clips.len()
    ));

    // 2. Overlay layers stacked strictly bottom-to-top (RF06, RF07)
    let mut current_video_pad = "v_base".to_owned();
    let mut overlay_counter: usize = 0;

    for layer in timeline.overlay_layers_bottom_to_top() {
        for item in layer.items() {
            let next_pad = format!("v_ov{overlay_counter}");
            let start_s = format_seconds(item.start_ms);
            let end_s = format_seconds(item.end_ms());
            let x_norm = item.position.x_norm();
            let y_norm = item.position.y_norm();
            let scale = item.position.scale();

            match &item.content {
                OverlayContent::Text { text, font_size_px } => {
                    let escaped = escape_drawtext(text);
                    filter_parts.push(format!(
                        "[{current_video_pad}]drawtext=text='{escaped}':fontsize={font_size_px}:\
                         fontcolor=white:x=(w-text_w)*{x_norm:.3}:y=(h-text_h)*{y_norm:.3}:\
                         enable='between(t,{start_s},{end_s})'[{next_pad}]"
                    ));
                }
                OverlayContent::Image { source_path } => {
                    let input_idx = next_input_idx;
                    next_input_idx += 1;
                    args.push("-i".to_owned());
                    args.push(source_path.to_string_lossy().into_owned());

                    let scaled_pad = format!("ov_src{overlay_counter}");
                    filter_parts.push(format!(
                        "[{input_idx}:v]scale=iw*{scale:.3}:ih*{scale:.3}[{scaled_pad}]"
                    ));
                    filter_parts.push(format!(
                        "[{current_video_pad}][{scaled_pad}]overlay=\
                         x=(W-w)*{x_norm:.3}:y=(H-h)*{y_norm:.3}:\
                         enable='between(t,{start_s},{end_s})'[{next_pad}]"
                    ));
                }
                OverlayContent::PipVideo {
                    source_path,
                    in_ms,
                    out_ms,
                    ..
                } => {
                    let input_idx = next_input_idx;
                    next_input_idx += 1;
                    args.push("-i".to_owned());
                    args.push(source_path.to_string_lossy().into_owned());

                    let pip_in = format_seconds(*in_ms);
                    let pip_out = format_seconds(*out_ms);
                    let scaled_pad = format!("ov_src{overlay_counter}");
                    filter_parts.push(format!(
                        "[{input_idx}:v]trim=start={pip_in}:end={pip_out},\
                         setpts=PTS-STARTPTS+{start_s}/TB,\
                         scale=iw*{scale:.3}:ih*{scale:.3}[{scaled_pad}]"
                    ));
                    filter_parts.push(format!(
                        "[{current_video_pad}][{scaled_pad}]overlay=\
                         x=(W-w)*{x_norm:.3}:y=(H-h)*{y_norm:.3}:\
                         enable='between(t,{start_s},{end_s})'[{next_pad}]"
                    ));
                }
            }

            current_video_pad = next_pad;
            overlay_counter += 1;
        }
    }

    // 3. Dedicated bottom audio / voiceover track (RF08, RF10)
    let mut final_audio_pad = "a_base".to_owned();
    let audio_clips = timeline.audio_track.clips();
    if !audio_clips.is_empty() {
        let mut mix_inputs = String::from("[a_base]");
        for (idx, audio) in audio_clips.iter().enumerate() {
            let input_idx = next_input_idx;
            next_input_idx += 1;
            args.push("-i".to_owned());
            args.push(audio.source_path.to_string_lossy().into_owned());

            let delay_ms = audio.start_ms;
            let gain = if audio.muted {
                0.0
            } else {
                audio.volume.value()
            };
            let pad = format!("a_ext{idx}");
            filter_parts.push(format!(
                "[{input_idx}:a]adelay={delay_ms}|{delay_ms},volume={gain:.3}[{pad}]"
            ));
            let _ = write!(mix_inputs, "[{pad}]");
        }
        let total_inputs = 1 + audio_clips.len();
        filter_parts.push(format!(
            "{mix_inputs}amix=inputs={total_inputs}:duration=longest:normalize=0[a_mix]"
        ));
        final_audio_pad = "a_mix".to_owned();
    }

    let filter_complex = filter_parts.join(";");
    let vcodec = match preset.video_codec {
        VideoCodec::H264 => "libx264",
        VideoCodec::Hevc => "libx265",
    };

    args.extend([
        "-filter_complex".to_owned(),
        filter_complex,
        "-map".to_owned(),
        format!("[{current_video_pad}]"),
        "-map".to_owned(),
        format!("[{final_audio_pad}]"),
        "-c:v".to_owned(),
        vcodec.to_owned(),
        "-pix_fmt".to_owned(),
        "yuv420p".to_owned(),
        "-c:a".to_owned(),
        "aac".to_owned(),
        "-b:a".to_owned(),
        format!("{}k", preset.audio_bitrate_kbps),
        "-movflags".to_owned(),
        "+faststart".to_owned(),
        output_path.to_string_lossy().into_owned(),
    ]);

    ExportPlan {
        strategy: ExportStrategy::FilterComplex,
        args,
        concat_manifest: None,
    }
}

/// FFmpeg-backed implementation of [`MediaExporter`].
#[derive(Debug, Clone)]
pub struct FfmpegExporter {
    ffmpeg_binary: PathBuf,
}

impl Default for FfmpegExporter {
    fn default() -> Self {
        Self::new(resolve_ffmpeg_binary())
    }
}

impl FfmpegExporter {
    /// Creates an exporter pointing to a specific `ffmpeg` executable path.
    #[must_use]
    pub fn new(ffmpeg_binary: impl Into<PathBuf>) -> Self {
        Self {
            ffmpeg_binary: ffmpeg_binary.into(),
        }
    }
}

impl MediaExporter for FfmpegExporter {
    fn export(
        &self,
        timeline: &Timeline,
        preset: &ExportPreset,
        output_path: &Path,
    ) -> Result<ExportReport, DomainError> {
        let mut plan = build_export_plan(timeline, preset, output_path)?;
        let mut temp_manifest: Option<PathBuf> = None;

        if let Some(manifest) = &plan.concat_manifest {
            let manifest_path = output_path.with_extension("nitiscut_concat.txt");
            std::fs::write(&manifest_path, manifest)
                .map_err(|err| DomainError::PortFailure(format!("write concat list: {err}")))?;
            if let Some(arg) = plan
                .args
                .iter_mut()
                .find(|a| a.as_str() == "concat_list.txt")
            {
                *arg = manifest_path.to_string_lossy().into_owned();
            }
            temp_manifest = Some(manifest_path);
        }

        tracing::info!(
            strategy = ?plan.strategy,
            output = %output_path.display(),
            "running ffmpeg export"
        );

        let status = background_command(&self.ffmpeg_binary)
            .args(&plan.args)
            .status()
            .map_err(|err| DomainError::PortFailure(format!("failed to spawn ffmpeg: {err}")))?;

        if let Some(path) = temp_manifest {
            let _ = std::fs::remove_file(path);
        }

        if !status.success() {
            return Err(DomainError::PortFailure(format!(
                "ffmpeg exited with status {status}"
            )));
        }

        Ok(ExportReport {
            output_path: output_path.to_path_buf(),
            used_stream_copy: plan.strategy == ExportStrategy::StreamCopy,
            duration_ms: timeline.total_duration_ms(),
        })
    }
}
