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
