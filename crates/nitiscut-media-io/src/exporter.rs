//! Pure FFmpeg export pipeline planner & executor (`-c copy` fast path vs `filter_complex`).

use crate::binaries::{background_command, ffprobe_command, resolve_ffmpeg_binary};
use nitiscut_domain::{
    DomainError, ExportPreset, ExportReport, MediaExporter, OverlayContent, Timeline, VideoCodec,
};
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};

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

/// Probes whether a media file contains at least one audio stream via `ffprobe`.
#[must_use]
pub fn probe_has_audio_stream(path: &Path) -> bool {
    if !path.is_file() {
        return true;
    }
    ffprobe_command()
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "stream=index",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .is_ok_and(|out| {
            out.status.success() && !String::from_utf8_lossy(&out.stdout).trim().is_empty()
        })
}

/// Builds a deterministic [`ExportPlan`] from a [`Timeline`] and [`ExportPreset`].
pub fn build_export_plan(
    timeline: &Timeline,
    preset: &ExportPreset,
    output_path: &Path,
) -> Result<ExportPlan, DomainError> {
    let all_have_audio = vec![true; timeline.base_track.len()];
    build_export_plan_with_audio_flags(timeline, preset, output_path, &all_have_audio)
}

/// Builds an [`ExportPlan`] using explicit per-clip audio stream presence flags so clips
/// without an audio track receive synthesized silence instead of failing `filter_complex`.
pub fn build_export_plan_with_audio_flags(
    timeline: &Timeline,
    preset: &ExportPreset,
    output_path: &Path,
    clip_has_audio: &[bool],
) -> Result<ExportPlan, DomainError> {
    if timeline.base_track.is_empty() {
        return Err(DomainError::EmptyTimeline);
    }

    if timeline.can_export_with_stream_copy(preset) {
        return Ok(build_stream_copy_plan(timeline, output_path));
    }

    Ok(build_filter_complex_plan(
        timeline,
        preset,
        output_path,
        clip_has_audio,
    ))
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
    clip_has_audio: &[bool],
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

        // Audio chain: real audio stream if present, otherwise synthesized silence matching effective duration
        let has_audio = clip_has_audio.get(idx).copied().unwrap_or(true);
        if has_audio {
            let gain = if clip.muted { 0.0 } else { clip.volume.value() };
            let atempo = build_atempo_chain(speed);
            filter_parts.push(format!(
                "[{input_idx}:a]atrim=start={start_s}:end={end_s},asetpts=PTS-STARTPTS,\
                 {atempo},volume={gain:.3}[a{idx}]"
            ));
        } else {
            let eff_dur_s = format_seconds(clip.effective_duration_ms().max(100));
            filter_parts.push(format!(
                "anullsrc=channel_layout=stereo:sample_rate=48000,atrim=duration={eff_dur_s},asetpts=PTS-STARTPTS[a{idx}]"
            ));
        }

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
        if !layer.visible {
            continue;
        }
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

    /// Executes an export with real-time progress reporting (`0.0..=1.0`), cooperative cancellation,
    /// automatic silent-audio fallback for video-only clips, and captured FFmpeg error diagnostics.
    pub fn export_with_progress<F>(
        &self,
        timeline: &Timeline,
        preset: &ExportPreset,
        output_path: &Path,
        cancel: &AtomicBool,
        mut on_progress: F,
    ) -> Result<ExportReport, DomainError>
    where
        F: FnMut(f32),
    {
        let clip_has_audio: Vec<bool> = timeline
            .base_track
            .clips()
            .iter()
            .map(|c| probe_has_audio_stream(&c.source_path))
            .collect();

        let mut plan =
            build_export_plan_with_audio_flags(timeline, preset, output_path, &clip_has_audio)?;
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

        let mut exec_args = vec![
            "-v".to_owned(),
            "error".to_owned(),
            "-progress".to_owned(),
            "pipe:1".to_owned(),
            "-nostats".to_owned(),
        ];
        exec_args.extend(plan.args);

        tracing::info!(
            strategy = ?plan.strategy,
            output = %output_path.display(),
            "running ffmpeg export with progress"
        );

        let mut child = background_command(&self.ffmpeg_binary)
            .args(&exec_args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| DomainError::PortFailure(format!("failed to spawn ffmpeg: {err}")))?;

        let stderr_handle = child.stderr.take().map(|mut err_pipe| {
            std::thread::spawn(move || {
                let mut buf = String::new();
                let _ = err_pipe.read_to_string(&mut buf);
                buf
            })
        });

        let total_us = (timeline.total_duration_ms().max(1) as f64) * 1_000.0;
        let mut was_cancelled = false;

        if let Some(stdout) = child.stdout.take() {
            let reader = BufReader::new(stdout);
            for line in reader.lines().map_while(Result::ok) {
                if cancel.load(Ordering::Acquire) {
                    was_cancelled = true;
                    let _ = child.kill();
                    break;
                }
                if let Some(raw) = line.strip_prefix("out_time_us=") {
                    if let Ok(us) = raw.trim().parse::<i64>() {
                        if us >= 0 {
                            let frac = ((us as f64) / total_us).clamp(0.0, 0.99) as f32;
                            on_progress(frac);
                        }
                    }
                } else if line.trim() == "progress=end" {
                    on_progress(1.0);
                }
            }
        }

        let status = child
            .wait()
            .map_err(|err| DomainError::PortFailure(format!("failed waiting for ffmpeg: {err}")))?;

        let stderr_text = stderr_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();

        if let Some(path) = temp_manifest {
            let _ = std::fs::remove_file(path);
        }

        if was_cancelled || cancel.load(Ordering::Acquire) {
            let _ = std::fs::remove_file(output_path);
            return Err(DomainError::PortFailure(
                "Exportação cancelada pelo usuário.".to_owned(),
            ));
        }

        if !status.success() {
            let _ = std::fs::remove_file(output_path);
            let detail = stderr_text
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .map(str::trim)
                .unwrap_or("erro desconhecido no FFmpeg");
            return Err(DomainError::PortFailure(format!(
                "Falha ao exportar vídeo: {detail}"
            )));
        }

        on_progress(1.0);
        Ok(ExportReport {
            output_path: output_path.to_path_buf(),
            used_stream_copy: plan.strategy == ExportStrategy::StreamCopy,
            duration_ms: timeline.total_duration_ms(),
        })
    }
}

impl MediaExporter for FfmpegExporter {
    fn export(
        &self,
        timeline: &Timeline,
        preset: &ExportPreset,
        output_path: &Path,
    ) -> Result<ExportReport, DomainError> {
        let cancel = AtomicBool::new(false);
        self.export_with_progress(timeline, preset, output_path, &cancel, |_| {})
    }
}
