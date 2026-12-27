//! Fast local FFmpeg pipe scanner producing low-resolution grayscale [`MotionSample`]
//! telemetry for automatic timelapse editing (TASK-22).
//!
//! Performance architecture:
//! - Long clips (`>= 90s`) are split into parallel chronological chunks across a bounded
//!   worker pool so multi-hour recordings scan in seconds instead of minutes.
//! - Clips `>= 120s` use keyframe-only decoding (`-skip_frame nokey -skip_loop_filter all`)
//!   with exact PTS extraction via `showinfo`, falling back automatically to dense `fps=2`
//!   fast-decode (`-skip_frame bidir`) if a file has overly sparse keyframes (`> 6s` avg gap).

use crate::binaries::ffmpeg_command;
use nitiscut_domain::{DomainError, MediaMotionScanner, MotionSample};
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Default low-resolution grayscale width for fast offline motion scanning.
pub const DEFAULT_SCAN_WIDTH: u32 = 128;
/// Default low-resolution grayscale height for fast offline motion scanning.
pub const DEFAULT_SCAN_HEIGHT: u32 = 72;
/// Default sample rate in frames per second (`2 fps` = 500ms temporal resolution).
pub const DEFAULT_SCAN_FPS: u32 = 2;
/// Minimum per-pixel luma difference (0..=255) to count a pixel as changed.
const LUMA_NOISE_FLOOR: u8 = 16;
/// Number of samples between anchor-frame refreshes (~2s at 2 fps).
const ANCHOR_REFRESH_SAMPLES: usize = 4;
/// Minimum clip duration (ms) to split into parallel FFmpeg scan chunks.
const MIN_PARALLEL_CLIP_MS: u64 = 90_000;
/// Minimum duration (ms) per parallel scan chunk.
const MIN_CHUNK_MS: u64 = 45_000;
/// Minimum clip duration (ms) to use ultra-fast keyframe-only scanning for a standalone clip.
const MIN_KEYFRAME_SCAN_MS: u64 = 30_000;
/// Minimum clip duration (ms) to attempt keyframe-only scanning inside a long multi-take batch.
const MIN_BATCH_KEYFRAME_SCAN_MS: u64 = 8_000;
/// Maximum average spacing (ms) between keyframes before falling back to dense `fps` scan.
const MAX_KEYFRAME_GAP_MS: u64 = 6_000;
/// Upper bound on concurrent FFmpeg scan workers to avoid I/O and CPU oversubscription.
const MAX_SCAN_WORKERS: usize = 6;

/// Fast local [`MediaMotionScanner`] backed by an `ffmpeg` raw grayscale pipe.
#[derive(Debug, Clone, Copy)]
pub struct FfmpegMotionScanner {
    /// Analysis frame width (default `160`).
    pub width: u32,
    /// Analysis frame height (default `90`).
    pub height: u32,
}

impl Default for FfmpegMotionScanner {
    fn default() -> Self {
        Self {
            width: DEFAULT_SCAN_WIDTH,
            height: DEFAULT_SCAN_HEIGHT,
        }
    }
}

/// Pure builder for the `ffmpeg` motion-scanning CLI arguments (unit-testable without FFmpeg).
#[must_use]
pub fn build_motion_scan_args(
    source_path: &Path,
    in_ms: u64,
    out_ms: u64,
    sample_fps: u32,
    width: u32,
    height: u32,
    use_hwaccel: bool,
) -> Vec<String> {
    let duration_ms = out_ms.saturating_sub(in_ms).max(1);
    let safe_fps = sample_fps.max(1);
    let safe_w = width.max(16);
    let safe_h = height.max(16);

    let mut args = vec![
        "-hide_banner".to_owned(),
        "-loglevel".to_owned(),
        "error".to_owned(),
        "-nostdin".to_owned(),
        "-threads".to_owned(),
        "2".to_owned(),
    ];

    if use_hwaccel {
        args.push("-hwaccel".to_owned());
        args.push("auto".to_owned());
    } else {
        args.extend([
            "-skip_frame".to_owned(),
            "bidir".to_owned(),
            "-skip_loop_filter".to_owned(),
            "all".to_owned(),
            "-flags2".to_owned(),
            "fast".to_owned(),
        ]);
    }

    if in_ms > 0 {
        args.push("-ss".to_owned());
        args.push(format!("{:.3}", in_ms as f64 / 1000.0));
    }

    args.extend([
        "-t".to_owned(),
        format!("{:.3}", duration_ms as f64 / 1000.0),
        "-i".to_owned(),
        source_path.to_string_lossy().into_owned(),
        "-an".to_owned(),
        "-sn".to_owned(),
        "-dn".to_owned(),
        "-vf".to_owned(),
        format!("fps={safe_fps},scale={safe_w}:{safe_h}:flags=fast_bilinear,format=gray"),
        "-f".to_owned(),
        "rawvideo".to_owned(),
        "-pix_fmt".to_owned(),
        "gray".to_owned(),
        "pipe:1".to_owned(),
    ]);

    args
}

/// Pure builder for ultra-fast keyframe-only (`-skip_frame nokey`) FFmpeg motion-scanning
/// arguments with `showinfo` PTS reporting on stderr (unit-testable without FFmpeg).
#[must_use]
pub fn build_keyframe_scan_args(
    source_path: &Path,
    in_ms: u64,
    out_ms: u64,
    width: u32,
    height: u32,
) -> Vec<String> {
    let duration_ms = out_ms.saturating_sub(in_ms).max(1);
    let safe_w = width.max(16);
    let safe_h = height.max(16);

    let mut args = vec![
        "-hide_banner".to_owned(),
        "-loglevel".to_owned(),
        "info".to_owned(),
        "-nostdin".to_owned(),
        "-threads".to_owned(),
        "2".to_owned(),
        // Demuxer-level discard skips ~95% of non-keyframe bytes on disk (huge speedup on large 4K MP4s).
        "-discard".to_owned(),
        "nokey".to_owned(),
        "-skip_frame".to_owned(),
        "nokey".to_owned(),
        "-skip_loop_filter".to_owned(),
        "all".to_owned(),
        "-flags2".to_owned(),
        "fast".to_owned(),
    ];

    if in_ms > 0 {
        args.push("-ss".to_owned());
        args.push(format!("{:.3}", in_ms as f64 / 1000.0));
    }

    args.extend([
        "-t".to_owned(),
        format!("{:.3}", duration_ms as f64 / 1000.0),
        "-i".to_owned(),
        source_path.to_string_lossy().into_owned(),
        "-an".to_owned(),
        "-sn".to_owned(),
        "-dn".to_owned(),
        "-fps_mode".to_owned(),
        "passthrough".to_owned(),
        "-vf".to_owned(),
        format!("scale={safe_w}:{safe_h}:flags=fast_bilinear,format=gray,showinfo"),
        "-f".to_owned(),
        "rawvideo".to_owned(),
        "-pix_fmt".to_owned(),
        "gray".to_owned(),
        "pipe:1".to_owned(),
    ]);

    args
}

/// Splits `[in_ms, out_ms)` into contiguous chronological chunks for parallel scanning.
#[must_use]
pub fn plan_scan_chunks(in_ms: u64, out_ms: u64, max_workers: usize) -> Vec<(u64, u64)> {
    let duration_ms = out_ms.saturating_sub(in_ms);
    if duration_ms == 0 {
        return Vec::new();
    }
    if duration_ms < MIN_PARALLEL_CLIP_MS || max_workers <= 1 {
        return vec![(in_ms, out_ms)];
    }

    let max_by_duration = (duration_ms / MIN_CHUNK_MS).max(1) as usize;
    let chunk_count = max_by_duration.min(max_workers).max(1);
    let step = duration_ms / chunk_count as u64;

    let mut chunks = Vec::with_capacity(chunk_count);
    for idx in 0..chunk_count {
        let start = in_ms + idx as u64 * step;
        let end = if idx + 1 == chunk_count {
            out_ms
        } else {
            in_ms + (idx as u64 + 1) * step
        };
        if end > start {
            chunks.push((start, end));
        }
    }
    chunks
}

/// Parses `pts_time:<seconds>` from an FFmpeg `showinfo` log line into milliseconds.
#[must_use]
pub fn parse_showinfo_pts_ms(line: &str) -> Option<u64> {
    let idx = line.find("pts_time:")?;
    let rest = &line[idx + "pts_time:".len()..];
    let token = rest.split_whitespace().next()?;
    let secs: f64 = token.parse().ok()?;
    if !secs.is_finite() {
        return None;
    }
    Some((secs.max(0.0) * 1000.0).round() as u64)
}

/// Recommended number of concurrent FFmpeg motion-scan workers for this CPU.
#[must_use]
pub fn recommended_scan_worker_count() -> usize {
    std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(4)
        .clamp(2, MAX_SCAN_WORKERS)
}

fn default_worker_count() -> usize {
    recommended_scan_worker_count()
}

#[derive(Debug, Clone, Copy)]
struct ChunkScanSpec {
    in_ms: u64,
    out_ms: u64,
    sample_fps: u32,
    prefer_keyframes: bool,
}

#[derive(Debug, Clone, Copy)]
struct ScanRequest {
    in_ms: u64,
    out_ms: u64,
    sample_fps: u32,
    use_hwaccel: bool,
}

impl FfmpegMotionScanner {
    fn run_scan_attempt(
        &self,
        source_path: &Path,
        req: ScanRequest,
        cancel: &AtomicBool,
        on_scanned_ms: &mut dyn FnMut(u64),
    ) -> Result<Vec<MotionSample>, DomainError> {
        let safe_fps = req.sample_fps.max(1);
        let duration_ms = req.out_ms.saturating_sub(req.in_ms);
        let frame_bytes = (self.width as usize).saturating_mul(self.height as usize);
        if frame_bytes == 0 || duration_ms == 0 {
            return Ok(Vec::new());
        }

        let args = build_motion_scan_args(
            source_path,
            req.in_ms,
            req.out_ms,
            safe_fps,
            self.width,
            self.height,
            req.use_hwaccel,
        );

        let mut child = ffmpeg_command()
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| DomainError::PortFailure(format!("failed to spawn ffmpeg: {err}")))?;

        let Some(mut stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(DomainError::PortFailure(
                "ffmpeg motion scanner stdout unavailable".to_owned(),
            ));
        };

        let step_ms = (1000u64 / u64::from(safe_fps)).max(1);
        let estimated_samples = ((duration_ms / step_ms) + 2) as usize;
        let mut samples = Vec::with_capacity(estimated_samples);

        let mut current = vec![0u8; frame_bytes];
        let mut prev: Vec<u8> = Vec::new();
        let mut anchor: Vec<u8> = Vec::new();
        let mut frame_index: u64 = 0;

        loop {
            if cancel.load(Ordering::Relaxed) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(DomainError::PortFailure("cancelled".to_owned()));
            }

            match read_exact_or_eof(&mut stdout, &mut current) {
                Ok(true) => {}
                Ok(false) => break,
                Err(err) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(DomainError::PortFailure(format!(
                        "ffmpeg motion scan read failed: {err}"
                    )));
                }
            }

            let motion_score = if prev.len() == frame_bytes {
                luma_diff_fraction(&prev, &current)
            } else {
                0.0
            };

            let anchor_delta = if anchor.len() == frame_bytes {
                luma_diff_fraction(&anchor, &current)
            } else {
                motion_score
            };

            let rel_ms = (frame_index * step_ms).min(duration_ms);
            samples.push(MotionSample {
                timestamp_ms: req.in_ms.saturating_add(rel_ms),
                motion_score,
                anchor_delta,
            });

            if prev.len() != frame_bytes {
                prev.resize(frame_bytes, 0);
            }
            prev.copy_from_slice(&current);

            if anchor.len() != frame_bytes
                || (frame_index as usize).is_multiple_of(ANCHOR_REFRESH_SAMPLES)
            {
                if anchor.len() != frame_bytes {
                    anchor.resize(frame_bytes, 0);
                }
                anchor.copy_from_slice(&current);
            }

            frame_index += 1;
            on_scanned_ms(rel_ms.min(duration_ms));
        }

        let status = child
            .wait()
            .map_err(|err| DomainError::PortFailure(format!("ffmpeg wait failed: {err}")))?;

        if !status.success() && samples.is_empty() {
            return Err(DomainError::PortFailure(format!(
                "ffmpeg motion scan exited with status {status}"
            )));
        }

        on_scanned_ms(duration_ms);
        Ok(samples)
    }

    fn run_keyframe_scan_attempt(
        &self,
        source_path: &Path,
        in_ms: u64,
        out_ms: u64,
        cancel: &AtomicBool,
        on_scanned_ms: &mut dyn FnMut(u64),
    ) -> Result<Option<Vec<MotionSample>>, DomainError> {
        let duration_ms = out_ms.saturating_sub(in_ms);
        let frame_bytes = (self.width as usize).saturating_mul(self.height as usize);
        if frame_bytes == 0 || duration_ms == 0 {
            return Ok(Some(Vec::new()));
        }

        let args = build_keyframe_scan_args(source_path, in_ms, out_ms, self.width, self.height);

        let mut child = ffmpeg_command()
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| DomainError::PortFailure(format!("failed to spawn ffmpeg: {err}")))?;

        let (Some(mut stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        };

        let (pts_tx, pts_rx) = mpsc::channel::<u64>();
        let stderr_thread = std::thread::spawn(move || {
            let reader = BufReader::new(stderr);
            for line in reader.lines().map_while(Result::ok) {
                if let Some(pts_ms) = parse_showinfo_pts_ms(&line) {
                    if pts_tx.send(pts_ms).is_err() {
                        break;
                    }
                }
            }
        });

        let mut samples = Vec::new();
        let mut current = vec![0u8; frame_bytes];
        let mut prev: Vec<u8> = Vec::new();
        let mut anchor: Vec<u8> = Vec::new();
        let mut frame_index: u64 = 0;
        let mut last_rel_ms: u64 = 0;

        loop {
            if cancel.load(Ordering::Relaxed) {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stderr_thread.join();
                return Err(DomainError::PortFailure("cancelled".to_owned()));
            }

            match read_exact_or_eof(&mut stdout, &mut current) {
                Ok(true) => {}
                Ok(false) => break,
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stderr_thread.join();
                    return Ok(None);
                }
            }

            let rel_ms = match pts_rx.recv_timeout(Duration::from_secs(2)) {
                Ok(pts) => pts.min(duration_ms),
                Err(_) => last_rel_ms,
            };
            last_rel_ms = last_rel_ms.max(rel_ms);

            let motion_score = if prev.len() == frame_bytes {
                luma_diff_fraction(&prev, &current)
            } else {
                0.0
            };

            let anchor_delta = if anchor.len() == frame_bytes {
                luma_diff_fraction(&anchor, &current)
            } else {
                motion_score
            };

            samples.push(MotionSample {
                timestamp_ms: in_ms.saturating_add(last_rel_ms),
                motion_score,
                anchor_delta,
            });

            if prev.len() != frame_bytes {
                prev.resize(frame_bytes, 0);
            }
            prev.copy_from_slice(&current);

            if anchor.len() != frame_bytes
                || (frame_index as usize).is_multiple_of(ANCHOR_REFRESH_SAMPLES)
            {
                if anchor.len() != frame_bytes {
                    anchor.resize(frame_bytes, 0);
                }
                anchor.copy_from_slice(&current);
            }

            frame_index += 1;
            // Early abort if keyframes are clearly too sparse (avoids scanning 100% of the chunk
            // only to discard it and freeze the progress bar during dense fallback).
            if frame_index >= 3 && last_rel_ms > frame_index.saturating_mul(MAX_KEYFRAME_GAP_MS) {
                tracing::info!(
                    path = %source_path.display(),
                    frame_index,
                    last_rel_ms,
                    "detected sparse keyframes early; switching to dense scan"
                );
                let _ = child.kill();
                let _ = child.wait();
                let _ = stderr_thread.join();
                return Ok(None);
            }
            on_scanned_ms(last_rel_ms.min(duration_ms));
        }

        let _ = child.wait();
        let _ = stderr_thread.join();

        if samples.len() < 2 {
            return Ok(None);
        }
        let avg_gap_ms = duration_ms / samples.len() as u64;
        if avg_gap_ms > MAX_KEYFRAME_GAP_MS {
            tracing::info!(
                path = %source_path.display(),
                avg_gap_ms,
                "keyframes too sparse for keyframe-only motion scan; falling back to dense scan"
            );
            return Ok(None);
        }

        on_scanned_ms(duration_ms);
        Ok(Some(samples))
    }

    /// Scans a single chronological chunk (used by external unified worker pools across
    /// multiple clips so long takes are parallelized alongside short takes).
    #[allow(clippy::too_many_arguments)]
    pub fn scan_chunk_for_pool(
        &self,
        source_path: &Path,
        in_ms: u64,
        out_ms: u64,
        sample_fps: u32,
        prefer_keyframes: bool,
        cancel: &AtomicBool,
        on_scanned_ms: &mut dyn FnMut(u64),
    ) -> Result<Vec<MotionSample>, DomainError> {
        let duration_ms = out_ms.saturating_sub(in_ms);
        if duration_ms == 0 {
            return Ok(Vec::new());
        }

        self.scan_single_chunk(
            source_path,
            ChunkScanSpec {
                in_ms,
                out_ms,
                sample_fps,
                prefer_keyframes,
            },
            cancel,
            on_scanned_ms,
        )
    }

    /// Scans a single clip as part of an externally parallelized multi-take batch
    /// (avoids spawning nested chunk workers per clip while enabling keyframe-only fast scan
    /// for takes `>= 8s` when `batch_is_long` is true).
    #[allow(clippy::too_many_arguments)]
    pub fn scan_clip_for_batch(
        &self,
        source_path: &Path,
        in_ms: u64,
        out_ms: u64,
        sample_fps: u32,
        batch_is_long: bool,
        cancel: &AtomicBool,
        on_scanned_ms: &mut dyn FnMut(u64),
    ) -> Result<Vec<MotionSample>, DomainError> {
        let duration_ms = out_ms.saturating_sub(in_ms);
        if duration_ms == 0 {
            return Ok(Vec::new());
        }

        let prefer_keyframes = duration_ms >= MIN_KEYFRAME_SCAN_MS
            || (batch_is_long && duration_ms >= MIN_BATCH_KEYFRAME_SCAN_MS);

        self.scan_chunk_for_pool(
            source_path,
            in_ms,
            out_ms,
            sample_fps,
            prefer_keyframes,
            cancel,
            on_scanned_ms,
        )
    }

    fn scan_single_chunk(
        &self,
        source_path: &Path,
        spec: ChunkScanSpec,
        cancel: &AtomicBool,
        on_scanned_ms: &mut dyn FnMut(u64),
    ) -> Result<Vec<MotionSample>, DomainError> {
        if spec.prefer_keyframes {
            if let Some(samples) = self.run_keyframe_scan_attempt(
                source_path,
                spec.in_ms,
                spec.out_ms,
                cancel,
                on_scanned_ms,
            )? {
                return Ok(samples);
            }
            // Keyframe scan fell back to dense scan: reset this chunk's reported progress
            // so the caller tracks the real dense-scan progress instead of freezing.
            on_scanned_ms(0);
        }

        let sw_req = ScanRequest {
            in_ms: spec.in_ms,
            out_ms: spec.out_ms,
            sample_fps: spec.sample_fps,
            use_hwaccel: false,
        };
        match self.run_scan_attempt(source_path, sw_req, cancel, on_scanned_ms) {
            Ok(samples) => Ok(samples),
            Err(err) if !cancel.load(Ordering::Relaxed) => {
                tracing::warn!(
                    path = %source_path.display(),
                    error = %err,
                    "fast software motion scan failed, retrying with hwaccel"
                );
                let hw_req = ScanRequest {
                    use_hwaccel: true,
                    ..sw_req
                };
                self.run_scan_attempt(source_path, hw_req, cancel, on_scanned_ms)
            }
            Err(err) => Err(err),
        }
    }
}

impl MediaMotionScanner for FfmpegMotionScanner {
    fn scan_clip_motion(
        &self,
        source_path: &Path,
        in_ms: u64,
        out_ms: u64,
        sample_fps: u32,
        cancel: &AtomicBool,
        on_scanned_ms: &mut dyn FnMut(u64),
    ) -> Result<Vec<MotionSample>, DomainError> {
        let duration_ms = out_ms.saturating_sub(in_ms);
        if duration_ms == 0 {
            return Ok(Vec::new());
        }

        let prefer_keyframes = duration_ms >= MIN_KEYFRAME_SCAN_MS;
        let chunks = plan_scan_chunks(in_ms, out_ms, default_worker_count());

        if chunks.len() <= 1 {
            return self.scan_single_chunk(
                source_path,
                ChunkScanSpec {
                    in_ms,
                    out_ms,
                    sample_fps,
                    prefer_keyframes,
                },
                cancel,
                on_scanned_ms,
            );
        }

        let chunk_count = chunks.len();
        let (prog_tx, prog_rx) = mpsc::channel::<(usize, u64)>();

        let results: Vec<Result<Vec<MotionSample>, DomainError>> = std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(chunk_count);
            for (chunk_idx, &(c_in, c_out)) in chunks.iter().enumerate() {
                let tx = prog_tx.clone();
                let scanner = *self;
                handles.push(scope.spawn(move || {
                    let mut last_sent = Instant::now()
                        .checked_sub(Duration::from_millis(200))
                        .unwrap_or_else(Instant::now);
                    let mut cb = |chunk_ms: u64| {
                        let now = Instant::now();
                        if now.duration_since(last_sent) >= Duration::from_millis(80)
                            || chunk_ms >= c_out.saturating_sub(c_in)
                        {
                            last_sent = now;
                            let _ = tx.send((chunk_idx, chunk_ms));
                        }
                    };
                    scanner.scan_single_chunk(
                        source_path,
                        ChunkScanSpec {
                            in_ms: c_in,
                            out_ms: c_out,
                            sample_fps,
                            prefer_keyframes,
                        },
                        cancel,
                        &mut cb,
                    )
                }));
            }
            drop(prog_tx);

            let mut per_chunk_ms = vec![0u64; chunk_count];
            while let Ok((chunk_idx, ms)) = prog_rx.recv() {
                if let Some(slot) = per_chunk_ms.get_mut(chunk_idx) {
                    *slot = ms;
                }
                let total_done: u64 = per_chunk_ms.iter().sum();
                on_scanned_ms(total_done.min(duration_ms));
            }

            handles
                .into_iter()
                .map(|h| {
                    h.join().unwrap_or_else(|_| {
                        Err(DomainError::PortFailure(
                            "motion scan worker panicked".to_owned(),
                        ))
                    })
                })
                .collect()
        });

        let mut merged = Vec::new();
        for res in results {
            let mut part = res?;
            merged.append(&mut part);
        }
        merged.sort_by_key(|s| s.timestamp_ms);
        on_scanned_ms(duration_ms);
        Ok(merged)
    }
}

fn read_exact_or_eof<R: Read>(reader: &mut R, buf: &mut [u8]) -> std::io::Result<bool> {
    let mut filled = 0usize;
    while filled < buf.len() {
        let n = reader.read(&mut buf[filled..])?;
        if n == 0 {
            return Ok(false);
        }
        filled += n;
    }
    Ok(true)
}

fn luma_diff_fraction(prev: &[u8], curr: &[u8]) -> f32 {
    if prev.is_empty() || prev.len() != curr.len() {
        return 0.0;
    }
    let active = prev
        .iter()
        .zip(curr.iter())
        .filter(|(&a, &b)| a.abs_diff(b) >= LUMA_NOISE_FLOOR)
        .count();
    (active as f32 / prev.len() as f32).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_fast_grayscale_pipe_args_with_hwaccel_and_trim() {
        let args = build_motion_scan_args(
            Path::new("takes/take_001.mp4"),
            10_000,
            70_000,
            2,
            160,
            90,
            true,
        );
        assert!(args.contains(&"-hwaccel".to_owned()));
        assert!(args.contains(&"-ss".to_owned()));
        assert!(args.contains(&"10.000".to_owned()));
        assert!(args.contains(&"60.000".to_owned()));
        assert!(args.contains(&"fps=2,scale=160:90:flags=fast_bilinear,format=gray".to_owned()));
        assert_eq!(args.last().map(String::as_str), Some("pipe:1"));
    }

    #[test]
    fn omits_seek_when_starting_at_zero_and_skips_hwaccel_on_fallback() {
        let args = build_motion_scan_args(Path::new("clip.mp4"), 0, 30_000, 2, 160, 90, false);
        assert!(!args.contains(&"-hwaccel".to_owned()));
        assert!(!args.contains(&"-ss".to_owned()));
        assert!(args.contains(&"-skip_frame".to_owned()));
        assert!(args.contains(&"bidir".to_owned()));
        assert!(args.contains(&"30.000".to_owned()));
    }

    #[test]
    fn builds_keyframe_only_scan_args_with_showinfo_and_fast_flags() {
        let args = build_keyframe_scan_args(Path::new("long.mp4"), 60_000, 360_000, 128, 72);
        assert!(args.windows(2).any(|w| w == ["-discard", "nokey"]));
        assert!(args.contains(&"-skip_frame".to_owned()));
        assert!(args.contains(&"nokey".to_owned()));
        assert!(args.contains(&"-skip_loop_filter".to_owned()));
        assert!(args.contains(&"60.000".to_owned()));
        assert!(args.contains(&"300.000".to_owned()));
        assert!(args.contains(&"scale=128:72:flags=fast_bilinear,format=gray,showinfo".to_owned()));
    }

    #[test]
    fn plans_parallel_chunks_only_for_long_clips_and_covers_full_window() {
        assert_eq!(plan_scan_chunks(0, 30_000, 6), vec![(0, 30_000)]);
        let chunks = plan_scan_chunks(10_000, 610_000, 6);
        assert_eq!(chunks.len(), 6);
        assert_eq!(chunks.first().copied(), Some((10_000, 110_000)));
        assert_eq!(chunks.last().copied(), Some((510_000, 610_000)));
        for pair in chunks.windows(2) {
            assert_eq!(pair[0].1, pair[1].0);
        }
    }

    #[test]
    fn parses_showinfo_pts_time_in_milliseconds() {
        let line = "[Parsed_showinfo_2 @ 000001] n:   4 pts:  12345 pts_time:12.345 duration:...";
        assert_eq!(parse_showinfo_pts_ms(line), Some(12_345));
        assert_eq!(parse_showinfo_pts_ms("unrelated stderr line"), None);
    }
}
