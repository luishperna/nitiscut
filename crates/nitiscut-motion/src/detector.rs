//! Parallel motion detection engine (`image` + `rayon`) implementing [`FrameAnalyzer`].

use crate::ring_buffer::PreRollBuffer;
use image::imageops::{resize, FilterType};
use image::{GrayImage, ImageBuffer, Rgb, Rgba};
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

        let motion_active = score >= self.config.sensitivity;
        let mut should_flush_pre_roll = false;

        match self.state {
            MotionState::Standby => {
                if motion_active {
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
                if motion_active {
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
                if motion_active {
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

/// Computes normalized mean absolute difference `[0.0, 1.0]` in parallel with `rayon`.
fn parallel_normalized_diff(prev: &[u8], curr: &[u8]) -> f32 {
    if prev.is_empty() {
        return 0.0;
    }
    let total_diff: u64 = prev
        .par_iter()
        .zip(curr.par_iter())
        .map(|(&a, &b)| u64::from(a.abs_diff(b)))
        .sum();
    let max_possible = (prev.len() as f64) * 255.0;
    (total_diff as f64 / max_possible) as f32
}

/// Converts a [`VideoFrame`] into a downscaled grayscale luma buffer (`target_w * target_h`).
fn downscale_to_luma(
    frame: &VideoFrame,
    target_w: u32,
    target_h: u32,
) -> Result<Vec<u8>, DomainError> {
    let w = frame.width;
    let h = frame.height;
    let data = frame.data.as_ref();

    let gray: GrayImage = match frame.format {
        PixelFormat::Rgb24 => {
            let expected = (w as usize) * (h as usize) * 3;
            if data.len() < expected {
                return Err(DomainError::PortFailure(format!(
                    "Rgb24 frame too small: got {}, expected {expected}",
                    data.len()
                )));
            }
            let img: ImageBuffer<Rgb<u8>, &[u8]> = ImageBuffer::from_raw(w, h, &data[..expected])
                .ok_or_else(|| {
                DomainError::PortFailure("failed to construct Rgb24 buffer".to_owned())
            })?;
            image::imageops::grayscale(&img)
        }
        PixelFormat::Rgba32 => {
            let expected = (w as usize) * (h as usize) * 4;
            if data.len() < expected {
                return Err(DomainError::PortFailure(format!(
                    "Rgba32 frame too small: got {}, expected {expected}",
                    data.len()
                )));
            }
            let img: ImageBuffer<Rgba<u8>, &[u8]> = ImageBuffer::from_raw(w, h, &data[..expected])
                .ok_or_else(|| {
                    DomainError::PortFailure("failed to construct Rgba32 buffer".to_owned())
                })?;
            image::imageops::grayscale(&img)
        }
        PixelFormat::Nv12 => {
            // NV12 begins with a full-resolution W*H luma (Y) plane
            let y_len = (w as usize) * (h as usize);
            if data.len() < y_len {
                return Err(DomainError::PortFailure(format!(
                    "Nv12 frame too small: got {}, expected at least {y_len}",
                    data.len()
                )));
            }
            GrayImage::from_raw(w, h, data[..y_len].to_vec()).ok_or_else(|| {
                DomainError::PortFailure("failed to construct Nv12 luma buffer".to_owned())
            })?
        }
        PixelFormat::Yuyv => {
            // YUYV stores [Y0, U, Y1, V] -> every even byte is a luma sample
            let expected = (w as usize) * (h as usize) * 2;
            if data.len() < expected {
                return Err(DomainError::PortFailure(format!(
                    "Yuyv frame too small: got {}, expected {expected}",
                    data.len()
                )));
            }
            let luma: Vec<u8> = data[..expected].iter().step_by(2).copied().collect();
            GrayImage::from_raw(w, h, luma).ok_or_else(|| {
                DomainError::PortFailure("failed to construct Yuyv luma buffer".to_owned())
            })?
        }
    };

    let resized = if w == target_w && h == target_h {
        gray
    } else {
        resize(&gray, target_w, target_h, FilterType::Nearest)
    };
    Ok(resized.into_raw())
}
