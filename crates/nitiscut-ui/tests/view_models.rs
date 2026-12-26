#![allow(clippy::unwrap_used, clippy::expect_used)]

use nitiscut_domain::{
    AspectRatio, AudioClip, CropFrame, MotionState, OverlayContent, OverlayItem, OverlayPosition,
    PlaybackSpeed, TimecodeMs, VideoClip,
};
use nitiscut_editor::EditorSession;
use nitiscut_ui::editor_vm::build_inspector_state;
use nitiscut_ui::export_vm::{classify_dropped_media_path, DroppedMediaKind, ExportViewModel};
use nitiscut_ui::record_vm::RecordViewModel;
use nitiscut_ui::timeline_vm::build_timeline_snapshot;
use std::path::PathBuf;

#[test]
fn record_view_model_formats_profiles_and_semantic_badges() {
    let mut vm = RecordViewModel::default();
    assert_eq!(vm.profile_badge(), "4K · 60fps · 16:9");
    assert_eq!(vm.status_badge(), (0, "STANDBY"));

    vm.profile_index = 2;
    assert_eq!(vm.profile_badge(), "1080p · 60fps · 16:9");

    vm.is_recording = true;
    vm.motion_state = MotionState::Recording;
    assert_eq!(vm.status_badge(), (1, "REC"));

    vm.step_sensitivity(1);
    assert_eq!(vm.sensitivity_label(), "3%");
    vm.step_pre_roll(1);
    assert_eq!(vm.pre_roll_label(), "1.0s");
    vm.step_post_roll(-1);
    assert_eq!(vm.post_roll_label(), "1.0s");
}

#[test]
fn timeline_snapshot_maps_magnetic_clips_and_reverses_overlay_stack_for_top_down_ui() {
    let mut editor = EditorSession::default();
    editor.append_video_clip(VideoClip::new(PathBuf::from("part1.mp4"), 0, 4_000).unwrap());
    editor.append_video_clip(VideoClip::new(PathBuf::from("part2.mp4"), 0, 6_000).unwrap());

    let low = OverlayItem::new(
        0,
        2_000,
        OverlayPosition::centered(),
        OverlayContent::Text {
            text: "Bottom Overlay".to_owned(),
            font_size_px: 32,
        },
    )
    .unwrap();
    let high = OverlayItem::new(
        1_000,
        3_000,
        OverlayPosition::centered(),
        OverlayContent::Image {
            source_path: PathBuf::from("top_logo.png"),
        },
    )
    .unwrap();
    editor.add_overlay_on_new_layer("L1", low);
    editor.add_overlay_on_new_layer("L2", high);

    editor.attach_audio_clip(AudioClip::new(PathBuf::from("vo.wav"), 500, 5_000, true).unwrap());
    editor.seek(TimecodeMs::new(5_000));

    let snap = build_timeline_snapshot(&editor);
    assert_eq!(snap.base_clips.len(), 2);
    assert!((snap.base_clips[0].start_fraction - 0.0).abs() < 1e-4);
    assert!((snap.base_clips[0].width_fraction - 0.4).abs() < 1e-4);
    assert!((snap.base_clips[1].start_fraction - 0.4).abs() < 1e-4);
    assert!((snap.base_clips[1].width_fraction - 0.6).abs() < 1e-4);

    // Top-most Z-order layer ("L2") must appear first in UI overlay list (RF07)
    assert_eq!(snap.overlay_tracks.len(), 2);
    assert_eq!(snap.overlay_tracks[0].layer_name, "L2");
    assert_eq!(snap.overlay_tracks[1].layer_name, "L1");

    // Dedicated bottom audio track present (RF08)
    assert_eq!(snap.audio_clips.len(), 1);
    assert!(snap.audio_clips[0].is_voiceover);
    assert!((snap.playhead_fraction - 0.5).abs() < 1e-4);
}

#[test]
fn inspector_state_reflects_single_and_batch_selection_and_export_strategy_hint() {
    let mut editor = EditorSession::default();
    editor.append_video_clip(VideoClip::new(PathBuf::from("a.mp4"), 0, 5_000).unwrap());
    editor.append_video_clip(VideoClip::new(PathBuf::from("b.mp4"), 0, 5_000).unwrap());

    let mut export_vm = ExportViewModel::default();
    assert_eq!(
        export_vm.strategy_hint(editor.timeline()),
        "FFmpeg -c copy (Sem re-encode)"
    );

    // Select all (batch mode RF04) & apply 2x speed + 9:16 crop
    editor.select_all_clips();
    editor
        .set_selected_speed(PlaybackSpeed::new(2.0).unwrap())
        .unwrap();
    editor
        .set_selected_crop(CropFrame::new(1.5, 0.0, 0.0, AspectRatio::Vertical9x16).unwrap())
        .unwrap();

    let insp = build_inspector_state(&editor);
    assert_eq!(insp.selected_count, 2);
    assert_eq!(insp.speed_label, "2.0x");
    assert_eq!(insp.zoom_label, "1.50x");
    assert!(insp.aspect_is_vertical);
    assert!(insp.can_undo);

    export_vm.preset_index = 4; // Reels 9:16 60fps
    assert_eq!(
        export_vm.strategy_hint(editor.timeline()),
        "FFmpeg filter_complex (Composição)"
    );
}

#[test]
fn dropped_media_classifier_handles_videos_images_audio_and_rejects_unknown() {
    assert_eq!(
        classify_dropped_media_path(&PathBuf::from("take_001.MP4")),
        Some(DroppedMediaKind::Video)
    );
    assert_eq!(
        classify_dropped_media_path(&PathBuf::from("clip.mov")),
        Some(DroppedMediaKind::Video)
    );
    assert_eq!(
        classify_dropped_media_path(&PathBuf::from("photo.JPG")),
        Some(DroppedMediaKind::Image)
    );
    assert_eq!(
        classify_dropped_media_path(&PathBuf::from("logo.webp")),
        Some(DroppedMediaKind::Image)
    );
    assert_eq!(
        classify_dropped_media_path(&PathBuf::from("narration.wav")),
        Some(DroppedMediaKind::Audio)
    );
    assert_eq!(
        classify_dropped_media_path(&PathBuf::from("track.MP3")),
        Some(DroppedMediaKind::Audio)
    );
    assert_eq!(
        classify_dropped_media_path(&PathBuf::from("notes.txt")),
        None
    );
    assert_eq!(
        classify_dropped_media_path(&PathBuf::from("no_extension")),
        None
    );
}
