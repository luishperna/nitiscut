//! Pure FFmpeg export pipeline planner & executor (`-c copy` fast path vs `filter_complex`).

use crate::binaries::{background_command, ffprobe_command, resolve_ffmpeg_binary};
use crate::recorder::{
    detect_hardware_encoder, detect_hardware_hevc_encoder, HardwareEncoder, HardwareHevcEncoder,
};
use nitiscut_domain::{
    AudioClip, DomainError, ExportPreset, ExportReport, MediaExporter, OverlayContent, Timeline,
    VideoClip, VideoCodec,
};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const GPU_MAX_PARALLEL_WORKERS: usize = 3;
/// Max concurrent `ffprobe` calls when inspecting unique source files at export start.
const MAX_PARALLEL_PROBES: usize = 4;
/// Fixed per-chunk FFmpeg + GPU encoder startup cost expressed in equivalent raw video ms (~1.8s).
/// Adding this to each chunk's weight prevents short chunks from looking "slower" than long chunks
/// and keeps the export ETA steady from start to finish.
const CHUNK_STARTUP_OVERHEAD_WEIGHT_MS: u64 = 10_000;

type ProbeCacheKey = (PathBuf, u64, u64);
static GLOBAL_PROBE_CACHE: OnceLock<Mutex<HashMap<ProbeCacheKey, MediaStreamInfo>>> =
    OnceLock::new();

fn probe_cache_key(path: &Path) -> Option<ProbeCacheKey> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    Some((path.to_path_buf(), meta.len(), mtime))
}

/// Queries currently available physical RAM in MiB so export concurrency scales dynamically
/// to the machine's live free memory.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn available_system_ram_mb() -> u64 {
    #[repr(C)]
    struct MemoryStatusEx {
        dw_length: u32,
        dw_memory_load: u32,
        ull_total_phys: u64,
        ull_avail_phys: u64,
        ull_total_page_file: u64,
        ull_avail_page_file: u64,
        ull_total_virtual: u64,
        ull_avail_virtual: u64,
        ull_avail_extended_virtual: u64,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
    }

    let mut status = MemoryStatusEx {
        dw_length: std::mem::size_of::<MemoryStatusEx>() as u32,
        dw_memory_load: 0,
        ull_total_phys: 0,
        ull_avail_phys: 0,
        ull_total_page_file: 0,
        ull_avail_page_file: 0,
        ull_total_virtual: 0,
        ull_avail_virtual: 0,
        ull_avail_extended_virtual: 0,
    };

    // SAFETY: `status.dw_length` is initialized to `size_of::<MemoryStatusEx>()` per Win32 spec.
    if unsafe { GlobalMemoryStatusEx(&raw mut status) } != 0 {
        status.ull_avail_phys / (1024 * 1024)
    } else {
        8_192
    }
}

#[cfg(not(target_os = "windows"))]
fn available_system_ram_mb() -> u64 {
    8_192
}

fn host_cpu_cores() -> usize {
    std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(8)
}

/// Returns the VBR bitrate ceiling (`maxrate` in Mbps) for the chosen export preset.
///
/// Matches YouTube / Reels / TikTok & local 4K playback clarity (e.g. 55 Mbps for 4K60 H.264)
/// while preventing fast 12x–16x timelapses from spiking above 120+ Mbps and bloating files.
#[must_use]
pub fn export_maxrate_mbps(preset: &ExportPreset) -> u32 {
    let is_4k = preset.width >= 3840 || preset.height >= 2160;
    let is_high_fps = preset.fps >= 50;
    let is_hevc = preset.video_codec == VideoCodec::Hevc;

    match (is_4k, is_high_fps, is_hevc) {
        (true, true, false) => 55,
        (true, false, false) => 40,
        (true, true, true) => 40,
        (true, false, true) => 30,
        (false, true, false) => 20,
        (false, false, false) => 14,
        (false, true, true) => 14,
        (false, false, true) => 10,
    }
}

/// Returns the software `-skip_frame` mode for sped-up clips, or `None` to keep `-hwaccel auto`.
///
/// High-speed timelapses (`>= 4x`) discard 75-94% of frames after `setpts+fps`, so decoding
/// 100% of 4K frames via NVDEC + PCIe download is ~2.5-3.6x slower than CPU decode with
/// `-skip_frame noref -skip_loop_filter all -flags2 fast` (which also uses zero GPU decoder VRAM).
fn fast_skip_decode_mode(speed: f32, raw_duration_ms: u64) -> Option<&'static str> {
    if speed >= 4.0 && raw_duration_ms >= 2_500 {
        Some("noref")
    } else if speed >= 2.0 && raw_duration_ms >= 1_500 {
        Some("bidir")
    } else {
        None
    }
}

/// Dynamically computes the RAM- and CPU-aware `filter_complex` execution policy:
/// `(chunk_size, worker_count, decode_threads_per_input, filter_complex_threads)`.
///
/// Scales up to 3 parallel GPU chunks on high-headroom machines (e.g. 12+ cores, 12+ GB free RAM)
/// and gracefully drops down to 1 low-RAM worker when free memory is tight (< 6 GB free).
fn dynamic_chunk_execution_policy(
    preset: &ExportPreset,
    is_hw_gpu: bool,
    chunk_count: usize,
    avail_ram_mb: u64,
    cpu_cores: usize,
) -> (usize, usize, usize, usize) {
    let is_4k = preset.width >= 3840 || preset.height >= 2160;
    if is_4k {
        if is_hw_gpu && avail_ram_mb >= 12_000 && cpu_cores >= 12 {
            let workers = GPU_MAX_PARALLEL_WORKERS.min(chunk_count).max(1);
            (6, workers, 3, 2)
        } else if is_hw_gpu && avail_ram_mb >= 6_000 && cpu_cores >= 8 {
            let workers = 2.min(chunk_count).max(1);
            (4, workers, 3, 2)
        } else {
            (2, 1, 3, 2)
        }
    } else if is_hw_gpu && avail_ram_mb >= 8_000 && cpu_cores >= 8 {
        let workers = GPU_MAX_PARALLEL_WORKERS.min(chunk_count).max(1);
        (8, workers, 2, 2)
    } else if is_hw_gpu && avail_ram_mb >= 4_000 {
        let workers = 2.min(chunk_count).max(1);
        (6, workers, 2, 2)
    } else {
        (4, 1, 3, 2)
    }
}

/// Computes source-duration-weighted progress across chunks (`0.0..=1.0`).
fn weighted_chunk_progress(per_chunk_prog: &[f32], chunk_weights: &[f64]) -> f32 {
    let total_weight: f64 = chunk_weights.iter().sum::<f64>();
    if total_weight <= 0.0 {
        return 0.0;
    }
    let done_weight: f64 = per_chunk_prog
        .iter()
        .zip(chunk_weights.iter())
        .map(|(&p, &w)| f64::from(p.clamp(0.0, 1.0)) * w)
        .sum();
    (done_weight / total_weight).clamp(0.0, 1.0) as f32
}

/// Technical metadata probed from a media file via `ffprobe` to validate `-c copy` safety.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaStreamInfo {
    /// Video frame width in pixels.
    pub width: u32,
    /// Video frame height in pixels.
    pub height: u32,
    /// Video frame rate (frames per second).
    pub fps: f64,
    /// Lowercase video codec name (e.g. `"h264"`, `"hevc"`).
    pub codec_name: String,
    /// Whether the file contains at least one audio stream.
    pub has_audio: bool,
}

/// Probes video stream geometry/codec/FPS and audio presence in a single fast `ffprobe` call
/// (with bounded probesize and process-wide caching keyed by file path, size, and mtime).
#[must_use]
pub fn probe_media_stream_info(path: &Path) -> Option<MediaStreamInfo> {
    if !path.is_file() {
        return None;
    }
    let cache = GLOBAL_PROBE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let cache_key = probe_cache_key(path);
    if let Some(ref key) = cache_key {
        if let Ok(guard) = cache.lock() {
            if let Some(hit) = guard.get(key) {
                return Some(hit.clone());
            }
        }
    }

    let output = ffprobe_command()
        .args([
            "-v",
            "error",
            "-probesize",
            "500000",
            "-analyzeduration",
            "500000",
            "-show_entries",
            "stream=codec_type,codec_name,width,height,r_frame_rate:stream_side_data=rotation",
            "-of",
            "default=noprint_wrappers=0",
        ])
        .arg(path)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let parsed = parse_ffprobe_stream_info(&stdout)?;
    if let Some(key) = cache_key {
        if let Ok(mut guard) = cache.lock() {
            guard.insert(key, parsed.clone());
        }
    }
    Some(parsed)
}

/// Parses `ffprobe -show_entries stream=codec_type,codec_name,width,height,r_frame_rate -of default=noprint_wrappers=0` output.
#[must_use]
pub fn parse_ffprobe_stream_info(stdout: &str) -> Option<MediaStreamInfo> {
    let mut video_info: Option<(String, u32, u32, f64)> = None;
    let mut has_audio = false;

    let mut codec_type = String::new();
    let mut codec_name = String::new();
    let mut width: Option<u32> = None;
    let mut height: Option<u32> = None;
    let mut fps: Option<f64> = None;
    let mut rotation_deg: i32 = 0;

    let flush_stream = |codec_type: &str,
                        codec_name: &str,
                        width: Option<u32>,
                        height: Option<u32>,
                        fps: Option<f64>,
                        rotation_deg: i32,
                        video_info: &mut Option<(String, u32, u32, f64)>,
                        has_audio: &mut bool| {
        if codec_type == "audio" {
            *has_audio = true;
        } else if codec_type == "video" && video_info.is_none() {
            if let (Some(w), Some(h), Some(rate)) = (width, height, fps) {
                if w > 0 && h > 0 && rate > 0.0 && !codec_name.is_empty() {
                    let quarter_turn = rotation_deg.abs() % 180 == 90;
                    let (disp_w, disp_h) = if quarter_turn { (h, w) } else { (w, h) };
                    *video_info = Some((codec_name.to_ascii_lowercase(), disp_w, disp_h, rate));
                }
            }
        }
    };

    for raw_line in stdout.lines() {
        let line = raw_line.trim();
        if line == "[STREAM]" {
            codec_type.clear();
            codec_name.clear();
            width = None;
            height = None;
            fps = None;
            rotation_deg = 0;
            continue;
        }
        if line == "[/STREAM]" {
            flush_stream(
                &codec_type,
                &codec_name,
                width,
                height,
                fps,
                rotation_deg,
                &mut video_info,
                &mut has_audio,
            );
            continue;
        }
        if let Some((key, val)) = line.split_once('=') {
            let v = val.trim();
            match key.trim() {
                "codec_type" => codec_type = v.to_ascii_lowercase(),
                "codec_name" => codec_name = v.to_ascii_lowercase(),
                "width" => width = v.parse::<u32>().ok(),
                "height" => height = v.parse::<u32>().ok(),
                "r_frame_rate" => fps = parse_frame_rate(v),
                "rotation" => {
                    if let Ok(deg) = v.parse::<f64>() {
                        rotation_deg = deg.round() as i32;
                    }
                }
                _ => {}
            }
        }
    }

    // Flush in case output ended without a trailing [/STREAM]
    flush_stream(
        &codec_type,
        &codec_name,
        width,
        height,
        fps,
        rotation_deg,
        &mut video_info,
        &mut has_audio,
    );

    let (codec_name, width, height, fps) = video_info?;
    Some(MediaStreamInfo {
        width,
        height,
        fps,
        codec_name,
        has_audio,
    })
}

fn parse_frame_rate(raw: &str) -> Option<f64> {
    if let Some((num_s, den_s)) = raw.split_once('/') {
        let num: f64 = num_s.parse().ok()?;
        let den: f64 = den_s.parse().ok()?;
        if den > 0.0 && num > 0.0 {
            return Some(num / den);
        }
        return None;
    }
    let val: f64 = raw.parse().ok()?;
    (val > 0.0).then_some(val)
}

fn can_safely_stream_copy(
    clips: &[VideoClip],
    preset: &ExportPreset,
    probes: &HashMap<PathBuf, Option<MediaStreamInfo>>,
) -> bool {
    let expected_codec = match preset.video_codec {
        VideoCodec::H264 => "h264",
        VideoCodec::Hevc => "hevc",
    };

    let mut reference: Option<&MediaStreamInfo> = None;
    for clip in clips {
        let Some(Some(info)) = probes.get(&clip.source_path) else {
            return false;
        };
        if info.width != preset.width || info.height != preset.height {
            return false;
        }
        if (info.fps - f64::from(preset.fps)).abs() > 1.5 {
            return false;
        }
        if info.codec_name != expected_codec {
            return false;
        }
        if let Some(first) = reference {
            if first.width != info.width
                || first.height != info.height
                || first.codec_name != info.codec_name
                || first.has_audio != info.has_audio
                || (first.fps - info.fps).abs() > 1.0
            {
                return false;
            }
        } else {
            reference = Some(info);
        }
    }
    reference.is_some()
}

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
        None,
        HardwareEncoder::SoftwareX264,
        HardwareHevcEncoder::SoftwareX265,
        true,
        0,
        0,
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
        .replace('%', "\\%")
}

#[cfg(target_os = "windows")]
fn default_drawtext_font_clause() -> String {
    let arial = Path::new("C:/Windows/Fonts/arial.ttf");
    if arial.is_file() {
        return "fontfile='C\\:/Windows/Fonts/arial.ttf':".to_owned();
    }
    String::new()
}

#[cfg(not(target_os = "windows"))]
fn default_drawtext_font_clause() -> String {
    String::new()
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

/// Builds an [`ExportPlan`] with optional probed stream metadata so clips that already match
/// the preset resolution at `1.0x` zoom skip redundant CPU `crop`/`scale` passes.
pub fn build_export_plan_with_probes(
    timeline: &Timeline,
    preset: &ExportPreset,
    output_path: &Path,
    clip_has_audio: &[bool],
    probe_cache: &HashMap<PathBuf, Option<MediaStreamInfo>>,
) -> Result<ExportPlan, DomainError> {
    if timeline.base_track.is_empty() {
        return Err(DomainError::EmptyTimeline);
    }

    if timeline.can_export_with_stream_copy(preset)
        && can_safely_stream_copy(timeline.base_track.clips(), preset, probe_cache)
    {
        return Ok(build_stream_copy_plan(timeline, output_path));
    }

    Ok(build_filter_complex_plan(
        timeline,
        preset,
        output_path,
        clip_has_audio,
        Some(probe_cache),
        HardwareEncoder::SoftwareX264,
        HardwareHevcEncoder::SoftwareX265,
        true,
        0,
        0,
    ))
}

#[allow(clippy::too_many_arguments)]
fn build_filter_complex_plan(
    timeline: &Timeline,
    preset: &ExportPreset,
    output_path: &Path,
    clip_has_audio: &[bool],
    probe_cache: Option<&HashMap<PathBuf, Option<MediaStreamInfo>>>,
    hw_encoder: HardwareEncoder,
    hw_hevc_encoder: HardwareHevcEncoder,
    faststart: bool,
    decode_threads_cap: usize,
    filter_threads_cap: usize,
) -> ExportPlan {
    let mut args: Vec<String> = vec!["-y".to_owned()];
    let mut filter_parts: Vec<String> = Vec::new();
    let mut next_input_idx: usize = 0;

    // 1. Base magnetic track clips (RF01, RF05, RF06)
    let clips = timeline.base_track.clips();
    let base_visible = timeline.base_track.visible;
    let single_clip = clips.len() == 1;
    let mut concat_inputs = String::new();

    for (idx, clip) in clips.iter().enumerate() {
        let v_out = if single_clip {
            "v_base".to_owned()
        } else {
            format!("v{idx}")
        };
        let a_out = if single_clip {
            "a_base".to_owned()
        } else {
            format!("a{idx}")
        };
        let start_s = format_seconds(clip.in_ms());
        let clip_raw_ms = clip.raw_duration_ms().max(40);
        let source_dur_s = format_seconds(clip_raw_ms);
        let eff_dur_s = format_seconds(clip.effective_duration_ms().max(40));
        let speed = clip.speed.value();
        let zoom = clip.crop.zoom();
        let out_w = preset.width;
        let out_h = preset.height;
        let scaled_w = (((f64::from(out_w) * f64::from(zoom)).round() as u32).max(16)) & !1;
        let scaled_h = (((f64::from(out_h) * f64::from(zoom)).round() as u32).max(16)) & !1;
        let pan_x = f64::from(clip.crop.pan_x());
        let pan_y = f64::from(clip.crop.pan_y());
        let rot_deg = f64::from(clip.crop.rotation_deg());
        let has_rotation = rot_deg.abs() > 0.05;
        let has_free_pan = pan_x.abs() > 0.0005 || pan_y.abs() > 0.0005;
        let needs_canvas_composite = has_free_pan || zoom < 0.9995 || has_rotation;
        let has_audio = clip_has_audio.get(idx).copied().unwrap_or(true);
        let audio_active = has_audio && !clip.muted && clip.volume.value() >= 0.0005;

        // For sped-up timelapses (>= 2x), CPU decode with `-skip_frame noref/bidir` skips
        // 50-75% of 4K frames BEFORE decoding and uses zero GPU decoder VRAM (~3.6x faster
        // than NVDEC + PCIe download). Normal-speed clips keep `-hwaccel auto`.
        let input_idx = if base_visible || audio_active {
            let i = next_input_idx;
            next_input_idx += 1;
            if base_visible {
                if let Some(skip_mode) = fast_skip_decode_mode(speed, clip_raw_ms) {
                    if decode_threads_cap > 0 {
                        args.push("-threads".to_owned());
                        args.push(decode_threads_cap.to_string());
                    }
                    args.extend([
                        "-skip_frame".to_owned(),
                        skip_mode.to_owned(),
                        "-skip_loop_filter".to_owned(),
                        "all".to_owned(),
                        "-flags2".to_owned(),
                        "fast".to_owned(),
                    ]);
                } else {
                    if decode_threads_cap > 0 {
                        args.push("-threads".to_owned());
                        args.push(decode_threads_cap.to_string());
                    }
                    args.push("-hwaccel".to_owned());
                    args.push("auto".to_owned());
                }
            }
            args.push("-ss".to_owned());
            args.push(start_s.clone());
            args.push("-t".to_owned());
            args.push(source_dur_s.clone());
            if !audio_active {
                args.push("-an".to_owned());
            }
            args.push("-i".to_owned());
            args.push(clip.source_path.to_string_lossy().into_owned());
            Some(i)
        } else {
            None
        };

        // Video chain: ALWAYS run `setpts` + `fps` BEFORE `crop`/`scale`/`rotate` so sped-up
        // timelapses (e.g. 4h at 16x -> 17m) drop 93%+ skipped frames before expensive scaling!
        // When the source already matches the exact preset resolution at 1.0x zoom with no pan or
        // rotation, skip CPU `crop`/`scale` completely to keep 4K60 throughput GPU-bound.
        if base_visible {
            if let Some(i) = input_idx {
                let probed_info = probe_cache
                    .and_then(|cache| cache.get(&clip.source_path))
                    .and_then(Option::as_ref);
                let exact_resolution_match = !needs_canvas_composite
                    && (zoom - 1.0).abs() <= 0.0005
                    && probed_info.is_some_and(|info| info.width == out_w && info.height == out_h);

                if exact_resolution_match {
                    let same_speed = (speed - 1.0).abs() <= 0.001;
                    let same_fps = probed_info
                        .is_some_and(|info| (info.fps - f64::from(preset.fps)).abs() <= 0.5);
                    if same_speed && same_fps {
                        filter_parts.push(format!("[{i}:v]setpts=PTS-STARTPTS,setsar=1[{v_out}]"));
                    } else {
                        filter_parts.push(format!(
                            "[{i}:v]setpts=(PTS-STARTPTS)/{speed:.3},fps={fps},setsar=1[{v_out}]",
                            fps = preset.fps
                        ));
                    }
                } else if needs_canvas_composite {
                    // Composite over a black canvas so the video can be zoomed out (<100%), rotated, or freely positioned
                    let rotate_clause = if has_rotation {
                        let rad = rot_deg.to_radians();
                        format!(",format=rgba,rotate={rad:.5}:ow=rotw({rad:.5}):oh=roth({rad:.5}):c=black@0")
                    } else {
                        String::new()
                    };
                    filter_parts.push(format!(
                        "[{i}:v]setpts=(PTS-STARTPTS)/{speed:.3},fps={fps},\
                         scale={scaled_w}:{scaled_h}:force_original_aspect_ratio=increase:flags=bilinear,\
                         setsar=1{rotate_clause}[vs{idx}]",
                        fps = preset.fps
                    ));
                    filter_parts.push(format!(
                        "color=c=black:s={out_w}x{out_h}:r={fps}:d={eff_dur_s},setsar=1[vbg{idx}]",
                        fps = preset.fps
                    ));
                    filter_parts.push(format!(
                        "[vbg{idx}][vs{idx}]overlay=x=(W-w)/2+W*({pan_x:.4}):y=(H-h)/2+H*({pan_y:.4}):shortest=1[{v_out}]"
                    ));
                } else {
                    filter_parts.push(format!(
                        "[{i}:v]setpts=(PTS-STARTPTS)/{speed:.3},fps={fps},\
                         crop=w='max(2,trunc(min(iw,ih*{out_w}/{out_h})/{zoom:.4}/2)*2)':\
                         h='max(2,trunc(min(ih,iw*{out_h}/{out_w})/{zoom:.4}/2)*2)':\
                         x='(iw-ow)/2':y='(ih-oh)/2',\
                         scale={out_w}:{out_h}:flags=bilinear,\
                         setsar=1[{v_out}]",
                        fps = preset.fps
                    ));
                }
            }
        } else {
            filter_parts.push(format!(
                "color=c=black:s={out_w}x{out_h}:r={fps}:d={eff_dur_s},setsar=1[{v_out}]",
                fps = preset.fps
            ));
        }

        // Audio chain: skip decoding & atempo entirely when muted or silent (huge speedup on 4h timelapses!)
        if audio_active {
            if let Some(i) = input_idx {
                let gain = clip.volume.value();
                let atempo = build_atempo_chain(speed);
                filter_parts.push(format!(
                    "[{i}:a]asetpts=PTS-STARTPTS,{atempo},volume={gain:.3}[{a_out}]"
                ));
            }
        } else {
            filter_parts.push(format!(
                "anullsrc=channel_layout=stereo:sample_rate=48000,atrim=duration={eff_dur_s},asetpts=PTS-STARTPTS[{a_out}]"
            ));
        }

        if !single_clip {
            let _ = write!(concat_inputs, "[{v_out}][{a_out}]");
        }
    }

    if !single_clip {
        filter_parts.push(format!(
            "{concat_inputs}concat=n={}:v=1:a=1[v_base][a_base]",
            clips.len()
        ));
    }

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
            let ov_rot_deg = f64::from(item.position.rotation_deg());
            let ov_rotate_clause = if ov_rot_deg.abs() > 0.05 {
                let rad = ov_rot_deg.to_radians();
                format!(",format=rgba,rotate={rad:.5}:ow=rotw({rad:.5}):oh=roth({rad:.5}):c=none")
            } else {
                String::new()
            };

            match &item.content {
                OverlayContent::Text { text, font_size_px } => {
                    let escaped = escape_drawtext(text);
                    let scaled_font =
                        ((*font_size_px as f32) * scale).round().clamp(12.0, 240.0) as u32;
                    let font_clause = default_drawtext_font_clause();
                    filter_parts.push(format!(
                        "[{current_video_pad}]drawtext=text='{escaped}':{font_clause}\
                         fontsize={scaled_font}:fontcolor=white:borderw=2:bordercolor=black@0.85:\
                         shadowcolor=black@0.65:shadowx=2:shadowy=2:\
                         box=1:boxcolor=black@0.42:boxborderw=8:\
                         x=(w-text_w)*{x_norm:.3}:y=(h-text_h)*{y_norm:.3}:\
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
                        "[{input_idx}:v]scale=iw*{scale:.3}:ih*{scale:.3}{ov_rotate_clause}[{scaled_pad}]"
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
                    let pip_in = format_seconds(*in_ms);
                    let pip_dur = format_seconds(out_ms.saturating_sub(*in_ms).max(40));
                    args.push("-ss".to_owned());
                    args.push(pip_in);
                    args.push("-t".to_owned());
                    args.push(pip_dur);
                    args.push("-i".to_owned());
                    args.push(source_path.to_string_lossy().into_owned());

                    let scaled_pad = format!("ov_src{overlay_counter}");
                    filter_parts.push(format!(
                        "[{input_idx}:v]setpts=PTS-STARTPTS+{start_s}/TB,\
                         scale=iw*{scale:.3}:ih*{scale:.3}{ov_rotate_clause}[{scaled_pad}]"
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

            let start_s = audio.source_start_ms as f64 / 1000.0;
            let dur_s = audio.duration_ms() as f64 / 1000.0;
            let delay_ms = audio.start_ms;
            let gain = if audio.muted {
                0.0
            } else {
                audio.volume.value()
            };
            let pad = format!("a_ext{idx}");
            filter_parts.push(format!(
                "[{input_idx}:a]atrim=start={start_s:.3}:duration={dur_s:.3},asetpts=PTS-STARTPTS,adelay={delay_ms}|{delay_ms},volume={gain:.3}[{pad}]"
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
    let fc_threads = if filter_threads_cap > 0 {
        filter_threads_cap.to_string()
    } else {
        "0".to_owned()
    };
    args.extend([
        "-filter_complex_threads".to_owned(),
        fc_threads,
        "-filter_complex".to_owned(),
        filter_complex,
        "-map".to_owned(),
        format!("[{current_video_pad}]"),
        "-map".to_owned(),
        format!("[{final_audio_pad}]"),
    ]);

    match preset.video_codec {
        VideoCodec::H264 => {
            args.push("-c:v".to_owned());
            args.push(hw_encoder.ffmpeg_name().to_owned());
            args.extend(
                hw_encoder
                    .export_preset_args()
                    .iter()
                    .map(|s| (*s).to_owned()),
            );
        }
        VideoCodec::Hevc => {
            args.push("-c:v".to_owned());
            args.push(hw_hevc_encoder.ffmpeg_name().to_owned());
            args.extend(
                hw_hevc_encoder
                    .export_preset_args()
                    .iter()
                    .map(|s| (*s).to_owned()),
            );
        }
    }

    let maxrate_mbps = export_maxrate_mbps(preset);
    let bufsize_mbps = maxrate_mbps.saturating_mul(2);
    args.extend([
        "-maxrate".to_owned(),
        format!("{maxrate_mbps}M"),
        "-bufsize".to_owned(),
        format!("{bufsize_mbps}M"),
        "-pix_fmt".to_owned(),
        "yuv420p".to_owned(),
        "-c:a".to_owned(),
        "aac".to_owned(),
        "-b:a".to_owned(),
        format!("{}k", preset.audio_bitrate_kbps),
    ]);
    if faststart {
        args.extend(["-movflags".to_owned(), "+faststart".to_owned()]);
    }
    args.push(output_path.to_string_lossy().into_owned());

    ExportPlan {
        strategy: ExportStrategy::FilterComplex,
        args,
        concat_manifest: None,
    }
}

/// Builds an audio-only mix plan that stream-copies (`-c:v copy`) an already-rendered video
/// while mixing external audio/voiceover tracks (`RF08`, `RF10`) into AAC without re-encoding video.
#[must_use]
pub fn build_audio_mix_stream_copy_plan(
    base_video_path: &Path,
    audio_clips: &[AudioClip],
    preset: &ExportPreset,
    output_path: &Path,
) -> ExportPlan {
    let mut args: Vec<String> = vec![
        "-y".to_owned(),
        "-i".to_owned(),
        base_video_path.to_string_lossy().into_owned(),
    ];
    let mut filter_parts: Vec<String> = Vec::new();
    let mut mix_inputs = String::from("[0:a]");

    for (idx, audio) in audio_clips.iter().enumerate() {
        let input_idx = idx + 1;
        args.push("-i".to_owned());
        args.push(audio.source_path.to_string_lossy().into_owned());

        let start_s = audio.source_start_ms as f64 / 1000.0;
        let dur_s = audio.duration_ms() as f64 / 1000.0;
        let delay_ms = audio.start_ms;
        let gain = if audio.muted {
            0.0
        } else {
            audio.volume.value()
        };
        let pad = format!("a_ext{idx}");
        filter_parts.push(format!(
            "[{input_idx}:a]atrim=start={start_s:.3}:duration={dur_s:.3},asetpts=PTS-STARTPTS,adelay={delay_ms}|{delay_ms},volume={gain:.3}[{pad}]"
        ));
        let _ = write!(mix_inputs, "[{pad}]");
    }

    let total_inputs = 1 + audio_clips.len();
    filter_parts.push(format!(
        "{mix_inputs}amix=inputs={total_inputs}:duration=longest:normalize=0[a_mix]"
    ));

    args.extend([
        "-filter_complex".to_owned(),
        filter_parts.join(";"),
        "-map".to_owned(),
        "0:v:0".to_owned(),
        "-map".to_owned(),
        "[a_mix]".to_owned(),
        "-c:v".to_owned(),
        "copy".to_owned(),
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
    /// automatic silent-audio fallback for video-only clips, stream-copy safety validation,
    /// chunked rendering for long timelines with many cuts, and captured FFmpeg error diagnostics.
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
        if timeline.base_track.is_empty() {
            return Err(DomainError::EmptyTimeline);
        }

        let export_started = Instant::now();
        let clips = timeline.base_track.clips();
        let total_raw_ms: u64 = clips.iter().map(VideoClip::raw_duration_ms).sum();
        let total_output_ms = timeline.total_duration_ms();
        tracing::info!(
            total_clips = clips.len(),
            total_raw_ms,
            total_output_ms,
            preset = preset.name,
            width = preset.width,
            height = preset.height,
            fps = preset.fps,
            codec = ?preset.video_codec,
            output = %output_path.display(),
            "export_with_progress started"
        );

        // Probe each unique source file once in parallel (up to 4 threads, cancel-aware, cached).
        let probe_started = Instant::now();
        let mut unique_paths: Vec<PathBuf> = Vec::new();
        for clip in clips {
            if !unique_paths.contains(&clip.source_path) {
                unique_paths.push(clip.source_path.clone());
            }
        }
        let probe_map: Mutex<HashMap<PathBuf, Option<MediaStreamInfo>>> =
            Mutex::new(HashMap::with_capacity(unique_paths.len()));
        let next_probe_idx = std::sync::atomic::AtomicUsize::new(0);
        let probe_workers = MAX_PARALLEL_PROBES.min(unique_paths.len()).max(1);
        std::thread::scope(|scope| {
            for _ in 0..probe_workers {
                let paths_ref = &unique_paths;
                let idx_ref = &next_probe_idx;
                let map_ref = &probe_map;
                scope.spawn(move || loop {
                    if cancel.load(Ordering::Acquire) {
                        break;
                    }
                    let i = idx_ref.fetch_add(1, Ordering::Relaxed);
                    let Some(path) = paths_ref.get(i) else {
                        break;
                    };
                    let info = probe_media_stream_info(path);
                    if let Ok(mut guard) = map_ref.lock() {
                        guard.insert(path.clone(), info);
                    }
                });
            }
        });
        if cancel.load(Ordering::Acquire) {
            return Err(DomainError::PortFailure(
                "Exportação cancelada pelo usuário.".to_owned(),
            ));
        }
        let probe_cache = probe_map.into_inner().unwrap_or_else(|e| e.into_inner());
        let probe_ms = probe_started.elapsed().as_millis();
        tracing::info!(
            unique_sources = probe_cache.len(),
            probe_workers,
            probe_elapsed_ms = probe_ms,
            "finished probing unique source files"
        );
        for (idx, (path, info)) in probe_cache.iter().take(12).enumerate() {
            let file_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("<unknown>");
            let file_size_mb = std::fs::metadata(path)
                .map(|m| m.len() as f64 / (1024.0 * 1024.0))
                .unwrap_or(0.0);
            match info {
                Some(meta) => tracing::info!(
                    source_idx = idx,
                    file = file_name,
                    size_mb = format_args!("{file_size_mb:.1}"),
                    width = meta.width,
                    height = meta.height,
                    fps = format_args!("{:.2}", meta.fps),
                    codec = %meta.codec_name,
                    has_audio = meta.has_audio,
                    "probed source stream"
                ),
                None => tracing::warn!(
                    source_idx = idx,
                    file = file_name,
                    size_mb = format_args!("{file_size_mb:.1}"),
                    "ffprobe returned no stream info for source"
                ),
            }
        }

        let clip_has_audio: Vec<bool> = clips
            .iter()
            .map(|c| {
                probe_cache
                    .get(&c.source_path)
                    .and_then(|info| info.as_ref().map(|i| i.has_audio))
                    .unwrap_or_else(|| probe_has_audio_stream(&c.source_path))
            })
            .collect();

        let wants_stream_copy = timeline.can_export_with_stream_copy(preset);
        let safe_stream_copy =
            wants_stream_copy && can_safely_stream_copy(clips, preset, &probe_cache);

        if wants_stream_copy && !safe_stream_copy {
            tracing::info!(
                "stream copy skipped: source clips do not match preset geometry/FPS/codec or are heterogeneous; falling back to filter_complex"
            );
        }

        let hw_encoder = detect_hardware_encoder(&self.ffmpeg_binary);
        let hw_hevc_encoder = detect_hardware_hevc_encoder(&self.ffmpeg_binary);
        let is_hw_gpu = match preset.video_codec {
            VideoCodec::H264 => hw_encoder.is_hardware(),
            VideoCodec::Hevc => hw_hevc_encoder.is_hardware(),
        };
        let avail_ram_mb = available_system_ram_mb();
        let cpu_cores = host_cpu_cores();
        let (chunk_size, _, dec_threads, fc_threads) =
            dynamic_chunk_execution_policy(preset, is_hw_gpu, 1, avail_ram_mb, cpu_cores);

        tracing::info!(
            safe_stream_copy,
            ?hw_encoder,
            ?hw_hevc_encoder,
            avail_ram_mb,
            cpu_cores,
            chunk_size,
            dec_threads,
            fc_threads,
            maxrate_mbps = export_maxrate_mbps(preset),
            "resolved export execution strategy"
        );

        // For long timelines with many cuts in FilterComplex mode, render the base track in
        // bounded chunks so FFmpeg never opens dozens of simultaneous decoders or exhausts RAM/VRAM.
        if !safe_stream_copy && timeline.base_track.len() > chunk_size {
            let report = self.export_chunked_filter_complex(
                timeline,
                preset,
                output_path,
                &clip_has_audio,
                &probe_cache,
                hw_encoder,
                hw_hevc_encoder,
                cancel,
                on_progress,
            )?;
            tracing::info!(
                total_elapsed_ms = export_started.elapsed().as_millis(),
                output = %report.output_path.display(),
                "chunked export completed successfully"
            );
            return Ok(report);
        }

        let plan = if safe_stream_copy {
            build_stream_copy_plan(timeline, output_path)
        } else {
            build_filter_complex_plan(
                timeline,
                preset,
                output_path,
                &clip_has_audio,
                Some(&probe_cache),
                hw_encoder,
                hw_hevc_encoder,
                true,
                dec_threads,
                fc_threads,
            )
        };

        self.run_export_plan(
            plan,
            timeline.total_duration_ms(),
            output_path,
            cancel,
            &mut on_progress,
        )?;

        on_progress(1.0);
        Ok(ExportReport {
            output_path: output_path.to_path_buf(),
            used_stream_copy: safe_stream_copy,
            duration_ms: timeline.total_duration_ms(),
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn export_chunked_filter_complex<F>(
        &self,
        timeline: &Timeline,
        preset: &ExportPreset,
        output_path: &Path,
        clip_has_audio: &[bool],
        probe_cache: &HashMap<PathBuf, Option<MediaStreamInfo>>,
        hw_encoder: HardwareEncoder,
        hw_hevc_encoder: HardwareHevcEncoder,
        cancel: &AtomicBool,
        mut on_progress: F,
    ) -> Result<ExportReport, DomainError>
    where
        F: FnMut(f32),
    {
        use std::sync::atomic::AtomicUsize;
        use std::sync::{mpsc, Mutex};

        let clips = timeline.base_track.clips();
        let has_visible_overlays = timeline
            .overlay_layers_bottom_to_top()
            .iter()
            .any(|l| l.visible && !l.is_empty());
        let has_ext_audio = !timeline.audio_track.is_empty();
        let needs_final_pass = has_visible_overlays || has_ext_audio;

        let is_hw_gpu = match preset.video_codec {
            VideoCodec::H264 => hw_encoder.is_hardware(),
            VideoCodec::Hevc => hw_hevc_encoder.is_hardware(),
        };
        let avail_ram_mb = available_system_ram_mb();
        let cpu_cores = host_cpu_cores();
        let (chunk_size, _, _, _) =
            dynamic_chunk_execution_policy(preset, is_hw_gpu, 1, avail_ram_mb, cpu_cores);
        let chunk_count = clips.len().div_ceil(chunk_size);
        let (_, worker_count, dec_threads, fc_threads) =
            dynamic_chunk_execution_policy(preset, is_hw_gpu, chunk_count, avail_ram_mb, cpu_cores);

        tracing::info!(
            total_clips = clips.len(),
            avail_ram_mb,
            cpu_cores,
            chunk_size,
            chunk_count,
            worker_count,
            dec_threads,
            fc_threads,
            maxrate_mbps = export_maxrate_mbps(preset),
            has_visible_overlays,
            has_ext_audio,
            "starting chunked filter_complex export"
        );

        let chunk_weights: Vec<f64> = (0..chunk_count)
            .map(|idx| {
                let start_i = idx * chunk_size;
                let end_i = (start_i + chunk_size).min(clips.len());
                let raw_ms = clips[start_i..end_i]
                    .iter()
                    .map(VideoClip::raw_duration_ms)
                    .sum::<u64>();
                raw_ms.saturating_add(CHUNK_STARTUP_OVERHEAD_WEIGHT_MS) as f64
            })
            .collect();

        let base_weight = if has_visible_overlays {
            0.70_f32
        } else if has_ext_audio {
            0.88_f32
        } else {
            0.94_f32
        };

        let chunk_paths: Vec<PathBuf> = (0..chunk_count)
            .map(|idx| output_path.with_extension(format!("nitiscut_chunk_{idx:03}.mp4")))
            .collect();

        let cleanup = |paths: &[PathBuf], extra: Option<&Path>| {
            for p in paths {
                let _ = std::fs::remove_file(p);
            }
            if let Some(e) = extra {
                let _ = std::fs::remove_file(e);
            }
        };

        let chunk_cancel = AtomicBool::new(false);
        let next_chunk = AtomicUsize::new(0);
        let first_err: Mutex<Option<DomainError>> = Mutex::new(None);
        let (prog_tx, prog_rx) = mpsc::channel::<(usize, f32)>();

        std::thread::scope(|scope| {
            for _ in 0..worker_count {
                let tx = prog_tx.clone();
                let next_ref = &next_chunk;
                let err_ref = &first_err;
                let local_cancel = &chunk_cancel;
                let paths_ref = &chunk_paths;

                scope.spawn(move || loop {
                    if cancel.load(Ordering::Acquire) || local_cancel.load(Ordering::Acquire) {
                        local_cancel.store(true, Ordering::Release);
                        break;
                    }
                    let chunk_idx = next_ref.fetch_add(1, Ordering::Relaxed);
                    if chunk_idx >= chunk_count {
                        break;
                    }

                    let start_i = chunk_idx * chunk_size;
                    let end_i = (start_i + chunk_size).min(clips.len());
                    let clip_chunk = &clips[start_i..end_i];
                    let chunk_audio_flags =
                        &clip_has_audio[start_i..end_i.min(clip_has_audio.len())];

                    let mut sub_tl = Timeline::new();
                    sub_tl.base_track.visible = timeline.base_track.visible;
                    for c in clip_chunk {
                        sub_tl.base_track.append_clip(c.clone());
                    }

                    let chunk_started = Instant::now();
                    let chunk_raw_ms: u64 = clip_chunk.iter().map(VideoClip::raw_duration_ms).sum();
                    let chunk_speeds: Vec<String> = clip_chunk
                        .iter()
                        .map(|c| format!("{:.1}x({}ms)", c.speed.value(), c.raw_duration_ms()))
                        .collect();
                    tracing::info!(
                        chunk_idx,
                        chunk_count,
                        clip_range = %format!("{start_i}..{end_i}"),
                        chunk_raw_ms,
                        chunk_out_ms = sub_tl.total_duration_ms(),
                        clips = %chunk_speeds.join(", "),
                        "starting export chunk"
                    );

                    let chunk_path = &paths_ref[chunk_idx];
                    let chunk_plan = build_filter_complex_plan(
                        &sub_tl,
                        preset,
                        chunk_path,
                        chunk_audio_flags,
                        Some(probe_cache),
                        hw_encoder,
                        hw_hevc_encoder,
                        false,
                        dec_threads,
                        fc_threads,
                    );

                    if chunk_idx == 0 {
                        tracing::info!(
                            chunk_idx,
                            args = ?chunk_plan.args,
                            "chunk 0 ffmpeg plan"
                        );
                    }

                    let mut chunk_cb = |p: f32| {
                        if cancel.load(Ordering::Acquire) {
                            local_cancel.store(true, Ordering::Release);
                        }
                        let _ = tx.send((chunk_idx, p.clamp(0.0, 1.0)));
                    };

                    if let Err(err) = self.run_export_plan(
                        chunk_plan,
                        sub_tl.total_duration_ms(),
                        chunk_path,
                        local_cancel,
                        &mut chunk_cb,
                    ) {
                        tracing::error!(
                            chunk_idx,
                            chunk_count,
                            elapsed_ms = chunk_started.elapsed().as_millis(),
                            error = %err,
                            "export chunk failed"
                        );
                        if let Ok(mut guard) = err_ref.lock() {
                            if guard.is_none() {
                                *guard = Some(err);
                            }
                        }
                        local_cancel.store(true, Ordering::Release);
                        break;
                    }
                    let out_bytes = std::fs::metadata(chunk_path).map(|m| m.len()).unwrap_or(0);
                    tracing::info!(
                        chunk_idx,
                        chunk_count,
                        elapsed_ms = chunk_started.elapsed().as_millis(),
                        out_bytes,
                        "export chunk completed"
                    );
                    let _ = tx.send((chunk_idx, 1.0));
                });
            }
            drop(prog_tx);

            let mut per_chunk_prog = vec![0.0_f32; chunk_count];
            while let Ok((chunk_idx, p)) = prog_rx.recv() {
                if cancel.load(Ordering::Acquire) {
                    chunk_cancel.store(true, Ordering::Release);
                }
                if let Some(slot) = per_chunk_prog.get_mut(chunk_idx) {
                    *slot = slot.max(p);
                }
                let weighted = weighted_chunk_progress(&per_chunk_prog, &chunk_weights);
                on_progress((weighted * base_weight).clamp(0.0, 0.99));
            }
        });

        if cancel.load(Ordering::Acquire) {
            cleanup(&chunk_paths, None);
            return Err(DomainError::PortFailure(
                "Exportação cancelada pelo usuário.".to_owned(),
            ));
        }
        if let Some(err) = first_err.into_inner().unwrap_or_else(|e| e.into_inner()) {
            cleanup(&chunk_paths, None);
            return Err(err);
        }

        // Concatenate rendered chunks losslessly with -f concat -c copy
        let merged_base_path = if needs_final_pass {
            output_path.with_extension("nitiscut_base_merged.mp4")
        } else {
            output_path.to_path_buf()
        };

        // Build direct concat manifest without inpoint/outpoint so full chunks are joined cleanly
        let mut manifest = String::new();
        for p in &chunk_paths {
            let escaped = p.to_string_lossy().replace('\'', "'\\''");
            let _ = writeln!(manifest, "file '{escaped}'");
        }
        let mut concat_args = vec![
            "-y".to_owned(),
            "-fflags".to_owned(),
            "+genpts".to_owned(),
            "-f".to_owned(),
            "concat".to_owned(),
            "-safe".to_owned(),
            "0".to_owned(),
            "-i".to_owned(),
            "concat_list.txt".to_owned(),
            "-c".to_owned(),
            "copy".to_owned(),
        ];
        if !needs_final_pass {
            concat_args.extend(["-movflags".to_owned(), "+faststart".to_owned()]);
        }
        concat_args.push(merged_base_path.to_string_lossy().into_owned());
        let concat_plan = ExportPlan {
            strategy: ExportStrategy::StreamCopy,
            args: concat_args,
            concat_manifest: Some(manifest),
        };

        let mut concat_cb = |p: f32| {
            let target = if has_visible_overlays {
                0.75
            } else if has_ext_audio {
                0.93
            } else {
                0.99
            };
            on_progress((base_weight + p * (target - base_weight)).clamp(0.0, 0.99));
        };
        if let Err(err) = self.run_export_plan(
            concat_plan,
            timeline.total_duration_ms(),
            &merged_base_path,
            cancel,
            &mut concat_cb,
        ) {
            cleanup(
                &chunk_paths,
                needs_final_pass.then_some(merged_base_path.as_path()),
            );
            return Err(err);
        }

        // Remove individual chunks as soon as merged base exists
        cleanup(&chunk_paths, None);

        if has_visible_overlays {
            let mut final_tl = Timeline::new();
            let total_ms = timeline.total_duration_ms().max(100);
            if let Ok(base_clip) = VideoClip::new(merged_base_path.clone(), 0, total_ms) {
                final_tl.base_track.append_clip(base_clip);
            }
            for layer in timeline.overlay_layers_bottom_to_top() {
                if !layer.visible {
                    continue;
                }
                for item in layer.items() {
                    final_tl.add_overlay_on_new_layer(&layer.name, item.clone());
                }
            }
            for audio in timeline.audio_track.clips() {
                final_tl.audio_track.add_clip(audio.clone());
            }

            let mut merged_probe: HashMap<PathBuf, Option<MediaStreamInfo>> = HashMap::new();
            merged_probe.insert(
                merged_base_path.clone(),
                Some(MediaStreamInfo {
                    width: preset.width,
                    height: preset.height,
                    fps: f64::from(preset.fps),
                    codec_name: match preset.video_codec {
                        VideoCodec::H264 => "h264".to_owned(),
                        VideoCodec::Hevc => "hevc".to_owned(),
                    },
                    has_audio: true,
                }),
            );

            let final_plan = build_filter_complex_plan(
                &final_tl,
                preset,
                output_path,
                &[true],
                Some(&merged_probe),
                hw_encoder,
                hw_hevc_encoder,
                true,
                dec_threads,
                fc_threads,
            );
            let mut final_cb = |p: f32| {
                on_progress((0.75 + p * 0.24).clamp(0.0, 0.99));
            };
            let res =
                self.run_export_plan(final_plan, total_ms, output_path, cancel, &mut final_cb);
            let _ = std::fs::remove_file(&merged_base_path);
            res?;
        } else if has_ext_audio {
            // Audio-only second pass: stream-copy the already-encoded 4K60 video (`-c:v copy`)
            // and mix only the audio tracks to avoid re-encoding the entire video twice!
            let total_ms = timeline.total_duration_ms().max(100);
            let audio_mix_plan = build_audio_mix_stream_copy_plan(
                &merged_base_path,
                timeline.audio_track.clips(),
                preset,
                output_path,
            );
            let mut mix_cb = |p: f32| {
                on_progress((0.93 + p * 0.06).clamp(0.0, 0.99));
            };
            let res =
                self.run_export_plan(audio_mix_plan, total_ms, output_path, cancel, &mut mix_cb);
            let _ = std::fs::remove_file(&merged_base_path);
            res?;
        }

        on_progress(1.0);
        Ok(ExportReport {
            output_path: output_path.to_path_buf(),
            used_stream_copy: false,
            duration_ms: timeline.total_duration_ms(),
        })
    }

    fn run_export_plan<F>(
        &self,
        mut plan: ExportPlan,
        total_duration_ms: u64,
        output_path: &Path,
        cancel: &AtomicBool,
        on_progress: &mut F,
    ) -> Result<(), DomainError>
    where
        F: FnMut(f32),
    {
        let mut temp_manifest: Option<PathBuf> = None;
        let mut temp_filter_script: Option<PathBuf> = None;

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

        // Write filter_complex graph to a temporary script file to avoid Windows CLI length limits.
        // Uses `-/filter_complex` (FFmpeg 7.0+ / 8.0+ syntax; `-filter_complex_script` was removed in FFmpeg 8.0).
        if let Some(fc_pos) = plan.args.iter().position(|a| a == "-filter_complex") {
            if let Some(graph) = plan.args.get(fc_pos + 1).cloned() {
                let script_path = output_path.with_extension("nitiscut_fc.txt");
                if std::fs::write(&script_path, &graph).is_ok() {
                    plan.args[fc_pos] = "-/filter_complex".to_owned();
                    plan.args[fc_pos + 1] = script_path.to_string_lossy().into_owned();
                    temp_filter_script = Some(script_path);
                }
            }
        }

        let mut exec_args = vec![
            "-v".to_owned(),
            "warning".to_owned(),
            "-progress".to_owned(),
            "pipe:1".to_owned(),
            "-nostats".to_owned(),
        ];
        exec_args.extend(plan.args);

        let run_started = Instant::now();
        let mut child = background_command(&self.ffmpeg_binary)
            .args(&exec_args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| {
                if let Some(path) = &temp_manifest {
                    let _ = std::fs::remove_file(path);
                }
                if let Some(path) = &temp_filter_script {
                    let _ = std::fs::remove_file(path);
                }
                DomainError::PortFailure(format!("failed to spawn ffmpeg: {err}"))
            })?;

        let pid = child.id();
        tracing::info!(
            pid,
            strategy = ?plan.strategy,
            expected_ms = total_duration_ms,
            output = %output_path.display(),
            "spawned ffmpeg export process"
        );

        let stderr_handle = child.stderr.take().map(|err_pipe| {
            std::thread::spawn(move || {
                let reader = BufReader::new(err_pipe);
                let mut collected = String::new();
                let mut logged_lines = 0usize;
                for line in reader.lines().map_while(Result::ok) {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        if logged_lines < 40 {
                            tracing::warn!(pid, ffmpeg_stderr = %trimmed, "ffmpeg stderr");
                            logged_lines += 1;
                        }
                        collected.push_str(trimmed);
                        collected.push('\n');
                    }
                }
                collected
            })
        });

        let last_out_us = Arc::new(AtomicI64::new(-1));
        let done_flag = Arc::new(AtomicBool::new(false));
        let watchdog = {
            let last_us = Arc::clone(&last_out_us);
            let done = Arc::clone(&done_flag);
            let out_name = output_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("export")
                .to_owned();
            std::thread::spawn(move || {
                let mut ticks = 0u64;
                while !done.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(500));
                    if done.load(Ordering::Acquire) {
                        break;
                    }
                    ticks += 1;
                    if ticks.is_multiple_of(10) {
                        let us = last_us.load(Ordering::Acquire);
                        tracing::info!(
                            pid,
                            file = %out_name,
                            elapsed_s = run_started.elapsed().as_secs(),
                            last_out_time_us = us,
                            expected_ms = total_duration_ms,
                            "ffmpeg export heartbeat"
                        );
                    }
                }
            })
        };

        let total_us = (total_duration_ms.max(1) as f64) * 1_000.0;
        let mut was_cancelled = false;
        let mut logged_first_progress = false;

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
                            last_out_us.store(us, Ordering::Release);
                            if !logged_first_progress {
                                logged_first_progress = true;
                                tracing::info!(
                                    pid,
                                    first_progress_ms = run_started.elapsed().as_millis(),
                                    out_time_us = us,
                                    "received first ffmpeg progress frame"
                                );
                            }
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

        done_flag.store(true, Ordering::Release);
        let _ = watchdog.join();

        let stderr_text = stderr_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();

        tracing::info!(
            pid,
            exit_status = %status,
            elapsed_ms = run_started.elapsed().as_millis(),
            last_out_time_us = last_out_us.load(Ordering::Acquire),
            "ffmpeg export process exited"
        );

        if let Some(path) = temp_manifest {
            let _ = std::fs::remove_file(path);
        }
        if let Some(path) = temp_filter_script {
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
            let non_empty: Vec<&str> = stderr_text
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect();
            let detail = match non_empty.as_slice() {
                [] => "erro desconhecido no FFmpeg".to_owned(),
                [only] => (*only).to_owned(),
                [.., prev, last] => format!("{prev} — {last}"),
            };
            return Err(DomainError::PortFailure(format!(
                "Falha ao exportar vídeo: {detail}"
            )));
        }

        Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamic_policy_scales_with_free_ram_and_cpu_cores() {
        let preset_4k = ExportPreset::vertical_4k_60();
        let preset_1080 = ExportPreset::youtube_1080p_60();

        // High-headroom PC (e.g. 16 cores, 25 GB free RAM, RTX GPU) -> 3 parallel 4K workers
        assert_eq!(
            dynamic_chunk_execution_policy(&preset_4k, true, 30, 25_000, 16),
            (6, 3, 3, 2)
        );
        // Medium-headroom PC (8 cores, 8 GB free RAM, GPU) -> 2 parallel 4K workers
        assert_eq!(
            dynamic_chunk_execution_policy(&preset_4k, true, 30, 8_000, 8),
            (4, 2, 3, 2)
        );
        // Tight free RAM (< 6 GB free) -> safe single low-RAM worker
        assert_eq!(
            dynamic_chunk_execution_policy(&preset_4k, true, 30, 4_000, 16),
            (2, 1, 3, 2)
        );
        // 1080p on high-headroom PC -> 3 parallel workers
        assert_eq!(
            dynamic_chunk_execution_policy(&preset_1080, true, 12, 16_000, 12),
            (8, 3, 2, 2)
        );
    }

    #[test]
    fn export_maxrate_caps_4k_and_1080p_sensibly() {
        assert_eq!(export_maxrate_mbps(&ExportPreset::vertical_4k_60()), 55);
        assert_eq!(export_maxrate_mbps(&ExportPreset::youtube_4k_60()), 55);
        assert_eq!(export_maxrate_mbps(&ExportPreset::youtube_1080p_60()), 20);
        assert_eq!(export_maxrate_mbps(&ExportPreset::youtube_1080p_30()), 14);
    }

    #[test]
    fn fast_skip_decode_mode_respects_speed_and_minimum_duration() {
        assert_eq!(fast_skip_decode_mode(16.0, 10_000), Some("noref"));
        assert_eq!(fast_skip_decode_mode(4.0, 2_500), Some("noref"));
        assert_eq!(fast_skip_decode_mode(4.0, 1_000), None);
        assert_eq!(fast_skip_decode_mode(2.0, 2_000), Some("bidir"));
        assert_eq!(fast_skip_decode_mode(1.0, 60_000), None);
    }

    #[test]
    fn parse_ffprobe_swaps_dimensions_for_rotated_portrait_video() {
        let sample = "\
[STREAM]
codec_name=h264
codec_type=video
width=3840
height=2160
r_frame_rate=60/1
[SIDE_DATA]
rotation=-90
[/SIDE_DATA]
[/STREAM]
";
        let info = parse_ffprobe_stream_info(sample).expect("parsed video stream");
        assert_eq!(info.width, 2160);
        assert_eq!(info.height, 3840);
        assert!((info.fps - 60.0).abs() < 0.01);
    }

    #[test]
    fn weighted_chunk_progress_reflects_chunk_duration_not_chunk_count() {
        // Chunk 0 is 10s, Chunk 1 is 90s -> finishing Chunk 0 should report 10%, not 50%.
        let prog = weighted_chunk_progress(&[1.0, 0.0], &[10_000.0, 90_000.0]);
        assert!((prog - 0.10).abs() < 0.001, "expected 0.10, got {prog}");

        let half_second = weighted_chunk_progress(&[1.0, 0.5], &[10_000.0, 90_000.0]);
        assert!(
            (half_second - 0.55).abs() < 0.001,
            "expected 0.55, got {half_second}"
        );
    }
}
