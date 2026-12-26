//! Fast local FFmpeg pipe scanner producing low-resolution grayscale [`MotionSample`]
//! telemetry for automatic timelapse editing (TASK-22).

use crate::binaries::ffmpeg_command;
use nitiscut_domain::{DomainError, MediaMotionScanner, MotionSample};
use std::io::Read;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};

/// Default low-resolution grayscale width for fast offline motion scanning.
pub const DEFAULT_SCAN_WIDTH: u32 = 160;
/// Default low-resolution grayscale height for fast offline motion scanning.
pub const DEFAULT_SCAN_HEIGHT: u32 = 90;
/// Default sample rate in frames per second (`2 fps` = 500ms temporal resolution).
pub const DEFAULT_SCAN_FPS: u32 = 2;
/// Minimum per-pixel luma difference (0..=255) to count a pixel as changed.
const LUMA_NOISE_FLOOR: u8 = 16;
/// Number of samples between anchor-frame refreshes (~2s at 2 fps).
const ANCHOR_REFRESH_SAMPLES: usize = 4;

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
    ];

    if use_hwaccel {
        args.push("-hwaccel".to_owned());
        args.push("auto".to_owned());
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
        let hw_req = ScanRequest {
            in_ms,
            out_ms,
            sample_fps,
            use_hwaccel: true,
        };
        match self.run_scan_attempt(source_path, hw_req, cancel, on_scanned_ms) {
            Ok(samples) => Ok(samples),
            Err(err) if !cancel.load(Ordering::Relaxed) => {
                tracing::warn!(
                    path = %source_path.display(),
                    error = %err,
                    "hwaccel motion scan failed, retrying with software decode"
                );
                let sw_req = ScanRequest {
                    use_hwaccel: false,
                    ..hw_req
                };
                self.run_scan_attempt(source_path, sw_req, cancel, on_scanned_ms)
            }
            Err(err) => Err(err),
        }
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
        assert!(args.contains(&"30.000".to_owned()));
    }
}
