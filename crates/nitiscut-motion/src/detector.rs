//! Parallel motion detection engine (`image` + `rayon`) implementing [`FrameAnalyzer`].

use crate::ring_buffer::PreRollBuffer;
use image::GrayImage;
use nitiscut_domain::{
    AnalysisOutcome, DomainError, FrameAnalyzer, MotionConfig, MotionState, PixelFormat, VideoFrame,
};
use rayon::prelude::*;

/// Stateful motion detector with parallel pixel-diffing, subsampling for 60fps streams,
/// pre-roll ring buffer, and post-roll grace window.
#[derive(Debug)]
pub struct MotionDetector {
    config: MotionConfig,
    state: MotionState,
    prev_luma: Option<Vec<u8>>,
    last_analyzed_ms: Option<u64>,
    last_motion_ms: Option<u64>,
    last_score: f32,
    pre_roll: PreRollBuffer,
}

impl MotionDetector {
    /// Creates a validated `MotionDetector`.
    pub fn new(config: MotionConfig) -> Result<Self, DomainError> {
        config.validate()?;
        Ok(Self {
            pre_roll: PreRollBuffer::new(config.pre_roll_ms),
            config,
            state: MotionState::Standby,
            prev_luma: None,
            last_analyzed_ms: None,
            last_motion_ms: None,
            last_score: 0.0,
        })
    }

    /// Current operational state (`Standby`, `Recording`, or `PostRoll`).
    #[must_use]
    pub const fn state(&self) -> MotionState {
        self.state
    }

    /// Active motion configuration.
    #[must_use]
    pub const fn config(&self) -> &MotionConfig {
        &self.config
    }

    /// Updates motion configuration dynamically (e.g., user adjusts sensitivity slider).
    pub fn update_config(&mut self, config: MotionConfig) -> Result<(), DomainError> {
        config.validate()?;
        self.config = config;
        self.pre_roll = PreRollBuffer::new(config.pre_roll_ms);
        self.prev_luma = None;
        Ok(())
    }

    /// Drains pre-roll frames captured right before the last transition into `Recording`.
    pub fn drain_pre_roll(&mut self) -> Vec<VideoFrame> {
        self.pre_roll.drain()
    }

    /// Number of frames currently held in the pre-roll ring buffer.
    #[must_use]
    pub fn pre_roll_len(&self) -> usize {
        self.pre_roll.len()
    }
}

impl FrameAnalyzer for MotionDetector {
    fn analyze(&mut self, frame: &VideoFrame) -> Result<AnalysisOutcome, DomainError> {
        let now_ms = frame.timestamp.as_u64();

        // Keep pre-roll populated only while waiting in Standby
        if self.state == MotionState::Standby {
            self.pre_roll.push(frame.clone());
        }

        // Subsample analysis rate (e.g., 20Hz analysis even on 60fps streams)
        let min_interval_ms = 1000 / u64::from(self.config.analysis_max_fps.max(1));
        if let Some(last_ms) = self.last_analyzed_ms {
            if now_ms.saturating_sub(last_ms) < min_interval_ms {
                return Ok(AnalysisOutcome {
                    state: self.state,
                    motion_score: self.last_score,
                    highlight_score: None,
                    should_flush_pre_roll: false,
                });
            }
        }
        self.last_analyzed_ms = Some(now_ms);

        let current_luma = downscale_to_luma(
            frame,
            self.config.analysis_width,
            self.config.analysis_height,
        )?;

        let score = match &self.prev_luma {
            Some(prev) if prev.len() == current_luma.len() => {
                parallel_normalized_diff(prev, &current_luma)
            }
            _ => 0.0,
        };
        self.prev_luma = Some(current_luma);
        self.last_score = score;

        let trigger_active = score >= self.config.sensitivity;
        // Hysteresis: while already recording, keep recording on subtle brush/hand movement
        // and only cut when the scene becomes genuinely still.
        let keep_alive_threshold = (self.config.sensitivity * 0.4).max(0.002);
        let sustain_active = score >= keep_alive_threshold;
        let mut should_flush_pre_roll = false;

        match self.state {
            MotionState::Standby => {
                if trigger_active {
                    self.state = MotionState::Recording;
                    self.last_motion_ms = Some(now_ms);
                    should_flush_pre_roll = true;
                    tracing::info!(
                        score,
                        now_ms,
                        "motion detected -> Recording (flushing pre-roll)"
                    );
                }
            }
            MotionState::Recording => {
                if sustain_active {
                    self.last_motion_ms = Some(now_ms);
                } else if self.config.post_roll_ms == 0 {
                    self.state = MotionState::Standby;
                    tracing::info!(now_ms, "motion stopped -> Standby (0ms post-roll)");
                } else {
                    self.state = MotionState::PostRoll;
                    tracing::debug!(now_ms, "motion stopped -> PostRoll window");
                }
            }
            MotionState::PostRoll => {
                if sustain_active {
                    self.state = MotionState::Recording;
                    self.last_motion_ms = Some(now_ms);
                    tracing::debug!(score, now_ms, "motion resumed during PostRoll -> Recording");
                } else if let Some(last_motion) = self.last_motion_ms {
                    if now_ms.saturating_sub(last_motion) >= self.config.post_roll_ms {
                        self.state = MotionState::Standby;
                        tracing::info!(now_ms, "post-roll expired -> Standby");
                    }
                }
            }
        }

        Ok(AnalysisOutcome {
            state: self.state,
            motion_score: score,
            highlight_score: None,
            should_flush_pre_roll,
        })
    }

    fn reset(&mut self) {
        self.state = MotionState::Standby;
        self.prev_luma = None;
        self.last_analyzed_ms = None;
        self.last_motion_ms = None;
        self.last_score = 0.0;
        self.pre_roll.clear();
    }
}

/// Minimum per-pixel luma delta (0..=255) required to count a pixel as actively moving.
/// Filters out static camera sensor noise (~1..10 luma) while staying sensitive to subtle
/// localized hand/brush movement on a painting desk.
const PIXEL_NOISE_FLOOR: u8 = 16;

/// Computes the fraction `[0.0, 1.0]` of pixels whose luma changed above [`PIXEL_NOISE_FLOOR`]
/// in parallel with `rayon`.
fn parallel_normalized_diff(prev: &[u8], curr: &[u8]) -> f32 {
    if prev.is_empty() {
        return 0.0;
    }
    let active_pixels: usize = prev
        .par_iter()
        .zip(curr.par_iter())
        .filter(|(&a, &b)| a.abs_diff(b) >= PIXEL_NOISE_FLOOR)
        .count();
    (active_pixels as f64 / prev.len() as f64) as f32
}

/// Directly subsamples a [`VideoFrame`] into a downscaled grayscale luma buffer
/// (`target_w * target_h`) without allocating or converting full 4K frames.
fn downscale_to_luma(
    frame: &VideoFrame,
    target_w: u32,
    target_h: u32,
) -> Result<Vec<u8>, DomainError> {
    let w = frame.width as usize;
    let h = frame.height as usize;
    let tw = target_w as usize;
    let th = target_h as usize;
    let data = frame.data.as_ref();

    if w == 0 || h == 0 || tw == 0 || th == 0 {
        return Err(DomainError::PortFailure(
            "invalid zero frame or target analysis dimension".to_owned(),
        ));
    }

    let mut out = vec![0_u8; tw * th];

    match frame.format {
        PixelFormat::Rgb24 => {
            let expected = w * h * 3;
            if data.len() < expected {
                return Err(DomainError::PortFailure(format!(
                    "Rgb24 frame too small: got {}, expected {expected}",
                    data.len()
                )));
            }
            for y in 0..th {
                let src_y = (y * h) / th;
                let row_offset = src_y * w * 3;
                let out_row = y * tw;
                for x in 0..tw {
                    let src_x = (x * w) / tw;
                    let idx = row_offset + src_x * 3;
                    let luma = (77 * u32::from(data[idx])
                        + 150 * u32::from(data[idx + 1])
                        + 29 * u32::from(data[idx + 2]))
                        >> 8;
                    out[out_row + x] = luma as u8;
                }
            }
        }
        PixelFormat::Rgba32 => {
            let expected = w * h * 4;
            if data.len() < expected {
                return Err(DomainError::PortFailure(format!(
                    "Rgba32 frame too small: got {}, expected {expected}",
                    data.len()
                )));
            }
            for y in 0..th {
                let src_y = (y * h) / th;
                let row_offset = src_y * w * 4;
                let out_row = y * tw;
                for x in 0..tw {
                    let src_x = (x * w) / tw;
                    let idx = row_offset + src_x * 4;
                    let luma = (77 * u32::from(data[idx])
                        + 150 * u32::from(data[idx + 1])
                        + 29 * u32::from(data[idx + 2]))
                        >> 8;
                    out[out_row + x] = luma as u8;
                }
            }
        }
        PixelFormat::Nv12 => {
            let y_len = w * h;
            if data.len() < y_len {
                return Err(DomainError::PortFailure(format!(
                    "Nv12 frame too small: got {}, expected at least {y_len}",
                    data.len()
                )));
            }
            for y in 0..th {
                let src_y = (y * h) / th;
                let row_offset = src_y * w;
                let out_row = y * tw;
                for x in 0..tw {
                    let src_x = (x * w) / tw;
                    out[out_row + x] = data[row_offset + src_x];
                }
            }
        }
        PixelFormat::Yuyv => {
            let expected = w * h * 2;
            if data.len() < expected {
                return Err(DomainError::PortFailure(format!(
                    "Yuyv frame too small: got {}, expected {expected}",
                    data.len()
                )));
            }
            for y in 0..th {
                let src_y = (y * h) / th;
                let row_offset = src_y * w * 2;
                let out_row = y * tw;
                for x in 0..tw {
                    let src_x = (x * w) / tw;
                    out[out_row + x] = data[row_offset + src_x * 2];
                }
            }
        }
    }

    let gray = GrayImage::from_raw(target_w, target_h, out).ok_or_else(|| {
        DomainError::PortFailure("failed to build downscaled luma GrayImage".to_owned())
    })?;
    Ok(gray.into_raw())
}
