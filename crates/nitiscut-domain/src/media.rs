//! Hardware-agnostic media frame and audio chunk structures for zero-copy fan-out.

use crate::value_objects::TimecodeMs;
use std::sync::Arc;

/// Pixel layout of captured video frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PixelFormat {
    /// Packed 24-bit RGB (3 bytes per pixel).
    Rgb24,
    /// Packed 32-bit RGBA (4 bytes per pixel).
    Rgba32,
    /// Planar YUV 4:2:0 semi-planar (NV12, common on HW encoders).
    Nv12,
    /// Packed YUV 4:2:2 (YUYV, common on UVC webcams).
    Yuyv,
}

/// Shared, immutable video frame designed for zero-copy fan-out up to 4K/60fps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoFrame {
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Pixel format of `data`.
    pub format: PixelFormat,
    /// Monotonic capture timestamp.
    pub timestamp: TimecodeMs,
    /// Reference-counted pixel buffer shared across preview, motion, and recorder consumers.
    pub data: Arc<[u8]>,
}

/// Shared, immutable interleaved PCM audio chunk (`f32` samples in `-1.0..=1.0`).
#[derive(Debug, Clone, PartialEq)]
pub struct AudioChunk {
    /// Sample rate in Hz (e.g., `48_000`).
    pub sample_rate: u32,
    /// Number of interleaved audio channels (e.g., `1` mono or `2` stereo).
    pub channels: u16,
    /// Monotonic capture timestamp.
    pub timestamp: TimecodeMs,
    /// Reference-counted PCM sample buffer.
    pub samples: Arc<[f32]>,
}

/// Operational state of the motion-triggered recording state machine.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MotionState {
    /// Waiting for motion above sensitivity threshold (UI token: `Theme.standby`).
    #[default]
    Standby,
    /// Actively recording motion (UI token: `Theme.rec`).
    Recording,
    /// Motion ceased; holding recording open during post-roll grace window.
    PostRoll,
}
