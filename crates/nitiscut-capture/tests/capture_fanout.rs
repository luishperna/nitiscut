#![allow(clippy::unwrap_used, clippy::expect_used)]

use nitiscut_capture::{CpalAudioSource, FrameFanOut};
use nitiscut_domain::{AudioSource, PixelFormat, TimecodeMs, VideoFrame};
use std::sync::Arc;

fn synthetic_frame(ts_ms: u64) -> VideoFrame {
    VideoFrame {
        width: 16,
        height: 16,
        format: PixelFormat::Rgb24,
        timestamp: TimecodeMs::new(ts_ms),
        data: Arc::from(vec![0_u8; 16 * 16 * 3]),
    }
}

#[test]
fn slow_preview_never_blocks_capture_and_drops_oldest_while_recorder_keeps_all() {
    let (fanout, rx) = FrameFanOut::new(2, 4, 32);

    // Publish 10 frames rapidly without reading preview at all
    for i in 0..10_u64 {
        fanout.publish(synthetic_frame(i * 16));
    }

    let snap = fanout.metrics().snapshot();
    assert_eq!(snap.frames_published, 10);
    assert_eq!(snap.recorder_dropped, 0);
    assert!(snap.preview_dropped >= 8);

    // Recorder received every single frame in exact order
    let mut rec_timestamps = Vec::new();
    while let Ok(frame) = rx.recorder.try_recv() {
        rec_timestamps.push(frame.timestamp.as_u64());
    }
    assert_eq!(rec_timestamps.len(), 10);
    assert_eq!(rec_timestamps[0], 0);
    assert_eq!(rec_timestamps[9], 144);

    // Preview kept the most recent frames (drop-oldest policy)
    let mut preview_timestamps = Vec::new();
    while let Ok(frame) = rx.preview.try_recv() {
        preview_timestamps.push(frame.timestamp.as_u64());
    }
    assert_eq!(preview_timestamps.len(), 2);
    assert_eq!(*preview_timestamps.last().unwrap(), 144);
}

#[test]
fn audio_source_toggle_rf09_updates_state_before_capture_starts() {
    let (mut audio, _rx) = CpalAudioSource::new(false);
    assert!(!audio.is_enabled());

    audio.set_enabled(true).unwrap();
    assert!(audio.is_enabled());

    audio.set_enabled(false).unwrap();
    assert!(!audio.is_enabled());
}
