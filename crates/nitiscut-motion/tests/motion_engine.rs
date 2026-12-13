#![allow(clippy::unwrap_used, clippy::expect_used)]

use nitiscut_domain::{
    FrameAnalyzer, MotionConfig, MotionState, PixelFormat, TimecodeMs, VideoFrame,
};
use nitiscut_motion::MotionDetector;
use std::sync::Arc;
use std::time::Instant;

fn solid_rgb_frame(width: u32, height: u32, luma: u8, timestamp_ms: u64) -> VideoFrame {
    let data: Vec<u8> = vec![luma; (width as usize) * (height as usize) * 3];
    VideoFrame {
        width,
        height,
        format: PixelFormat::Rgb24,
        timestamp: TimecodeMs::new(timestamp_ms),
        data: Arc::from(data),
    }
}

#[test]
fn static_frames_stay_standby_and_populate_pre_roll() {
    let cfg = MotionConfig {
        sensitivity: 0.10,
        analysis_width: 64,
        analysis_height: 36,
        analysis_max_fps: 30,
        pre_roll_ms: 1_000,
        post_roll_ms: 1_000,
    };
    let mut detector = MotionDetector::new(cfg).unwrap();

    for step in 0..5 {
        let out = detector
            .analyze(&solid_rgb_frame(64, 36, 40, step * 100))
            .unwrap();
        assert_eq!(out.state, MotionState::Standby);
        assert!(!out.should_flush_pre_roll);
    }
    assert_eq!(detector.pre_roll_len(), 5);
}

#[test]
fn motion_triggers_recording_flushes_pre_roll_and_respects_post_roll() {
    let cfg = MotionConfig {
        sensitivity: 0.15,
        analysis_width: 64,
        analysis_height: 36,
        analysis_max_fps: 60,
        pre_roll_ms: 500,
        post_roll_ms: 1_000,
    };
    let mut detector = MotionDetector::new(cfg).unwrap();

    // 3 static frames in Standby
    detector.analyze(&solid_rgb_frame(64, 36, 20, 0)).unwrap();
    detector.analyze(&solid_rgb_frame(64, 36, 20, 100)).unwrap();
    detector.analyze(&solid_rgb_frame(64, 36, 20, 200)).unwrap();
    assert_eq!(detector.state(), MotionState::Standby);

    // Big visual change at t=300ms -> triggers Recording and flushes pre-roll
    let trigger = detector
        .analyze(&solid_rgb_frame(64, 36, 220, 300))
        .unwrap();
    assert_eq!(trigger.state, MotionState::Recording);
    assert!(trigger.should_flush_pre_roll);
    let pre_roll_frames = detector.drain_pre_roll();
    assert_eq!(pre_roll_frames.len(), 4);

    // Static frame at t=500ms -> enters PostRoll (within 1000ms grace window)
    let post = detector
        .analyze(&solid_rgb_frame(64, 36, 220, 500))
        .unwrap();
    assert_eq!(post.state, MotionState::PostRoll);

    // Still static at t=1100ms (800ms since last motion at 300ms < 1000ms) -> stays PostRoll
    let still_post = detector
        .analyze(&solid_rgb_frame(64, 36, 220, 1_100))
        .unwrap();
    assert_eq!(still_post.state, MotionState::PostRoll);

    // Static at t=1350ms (1050ms >= 1000ms post_roll) -> returns to Standby
    let paused = detector
        .analyze(&solid_rgb_frame(64, 36, 220, 1_350))
        .unwrap();
    assert_eq!(paused.state, MotionState::Standby);
}

#[test]
fn analysis_latency_on_downscaled_resolution_is_fast() {
    let cfg = MotionConfig {
        analysis_width: 320,
        analysis_height: 180,
        analysis_max_fps: 60,
        ..MotionConfig::default()
    };
    let mut detector = MotionDetector::new(cfg).unwrap();
    let f1 = solid_rgb_frame(320, 180, 30, 0);
    let f2 = solid_rgb_frame(320, 180, 180, 100);

    detector.analyze(&f1).unwrap();
    let start = Instant::now();
    let out = detector.analyze(&f2).unwrap();
    let elapsed = start.elapsed();

    assert_eq!(out.state, MotionState::Recording);
    // Generous debug-mode budget (in release mode this is < 1ms)
    assert!(
        elapsed.as_millis() < 50,
        "motion diff took too long: {elapsed:?}"
    );
}

fn frame_with_patch(
    width: u32,
    height: u32,
    bg_luma: u8,
    patch_pixels: usize,
    patch_luma: u8,
    timestamp_ms: u64,
) -> VideoFrame {
    let total_pixels = (width as usize) * (height as usize);
    let mut data = vec![bg_luma; total_pixels * 3];
    for p in 0..patch_pixels.min(total_pixels) {
        data[p * 3] = patch_luma;
        data[p * 3 + 1] = patch_luma;
        data[p * 3 + 2] = patch_luma;
    }
    VideoFrame {
        width,
        height,
        format: PixelFormat::Rgb24,
        timestamp: TimecodeMs::new(timestamp_ms),
        data: Arc::from(data),
    }
}

#[test]
fn subtle_brush_motion_keeps_recording_while_camera_noise_stays_standby() {
    let cfg = MotionConfig {
        sensitivity: 0.01,
        analysis_width: 100,
        analysis_height: 100,
        analysis_max_fps: 20,
        pre_roll_ms: 500,
        post_roll_ms: 1_000,
    };
    let mut detector = MotionDetector::new(cfg).unwrap();

    // 1. Static drawing with small camera sensor noise (±6 luma across entire frame) -> Standby
    detector.analyze(&solid_rgb_frame(100, 100, 80, 0)).unwrap();
    let noisy = detector
        .analyze(&solid_rgb_frame(100, 100, 86, 100))
        .unwrap();
    assert_eq!(noisy.state, MotionState::Standby);
    assert_eq!(noisy.motion_score, 0.0);

    // 2. Small localized brush/hand movement (1.5% of frame = 150/10_000 px) -> triggers Recording
    let brush_start = detector
        .analyze(&frame_with_patch(100, 100, 86, 150, 180, 200))
        .unwrap();
    assert_eq!(brush_start.state, MotionState::Recording);

    // 3. Even subtler detail painting (0.6% of frame = 60/10_000 px changed) -> stays Recording via hysteresis
    let subtle_detail = detector
        .analyze(&frame_with_patch(100, 100, 86, 90, 180, 300))
        .unwrap();
    assert_eq!(subtle_detail.state, MotionState::Recording);

    // 4. Person leaves desk (only small sensor noise remains) -> PostRoll -> Standby
    let stop1 = detector
        .analyze(&frame_with_patch(100, 100, 84, 90, 178, 400))
        .unwrap();
    assert_eq!(stop1.state, MotionState::PostRoll);

    let stop2 = detector
        .analyze(&frame_with_patch(100, 100, 86, 90, 180, 1_500))
        .unwrap();
    assert_eq!(stop2.state, MotionState::Standby);
}
