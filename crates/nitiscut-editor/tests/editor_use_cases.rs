#![allow(clippy::unwrap_used, clippy::expect_used)]

use nitiscut_domain::{
    AspectRatio, AudioClip, CropFrame, DomainEvent, OverlayContent, OverlayItem, OverlayPosition,
    PlaybackSpeed, TimecodeMs, VideoClip, VolumeLevel,
};
use nitiscut_editor::{EditorError, EditorSession};
use std::path::PathBuf;

fn make_clip(duration_ms: u64) -> VideoClip {
    VideoClip::new(PathBuf::from("paint_4k.mp4"), 0, duration_ms).unwrap()
}

#[test]
fn split_and_magnetic_delete_with_undo_redo_rf01_rf05() {
    let mut editor = EditorSession::default();
    editor.append_video_clip(make_clip(10_000));

    // Split at 4s -> [0..4s] + [4s..10s]
    editor.seek(TimecodeMs::new(4_000));
    let event = editor.split_at_playhead().unwrap();
    assert!(matches!(event, DomainEvent::ClipSplit { .. }));
    assert_eq!(editor.timeline().base_track.len(), 2);

    // Delete left half (auto-selected after split)
    let del_event = editor.delete_selected_clips().unwrap();
    assert!(matches!(del_event, DomainEvent::ClipsDeleted { .. }));
    assert_eq!(editor.timeline().base_track.len(), 1);
    assert_eq!(editor.timeline().total_duration_ms(), 6_000);

    // Undo delete -> restores both clips (10s)
    editor.undo().unwrap();
    assert_eq!(editor.timeline().base_track.len(), 2);
    assert_eq!(editor.timeline().total_duration_ms(), 10_000);

    // Undo split -> back to 1 clip (10s)
    editor.undo().unwrap();
    assert_eq!(editor.timeline().base_track.len(), 1);

    // Redo split -> 2 clips again
    editor.redo().unwrap();
    assert_eq!(editor.timeline().base_track.len(), 2);
}

#[test]
fn batch_select_all_applies_speed_zoom_and_mute_to_all_clips_rf03_rf04() {
    let mut editor = EditorSession::default();
    let id1 = editor.append_video_clip(make_clip(4_000));
    let id2 = editor.append_video_clip(make_clip(6_000));
    let id3 = editor.append_video_clip(make_clip(2_000));

    // Single clip edit (RF03)
    editor.select_clip(id1).unwrap();
    assert!(!editor.selection().is_batch());
    editor.set_selected_muted(true).unwrap();
    assert!(editor.timeline().base_track.clip(id1).unwrap().muted);
    assert!(!editor.timeline().base_track.clip(id2).unwrap().muted);

    // Select all (Ctrl+A, RF04)
    let count = editor.select_all_clips();
    assert_eq!(count, 3);
    assert!(editor.selection().is_batch());

    // Batch 2.0x speed halves total duration from 12s to 6s
    let updated = editor
        .set_selected_speed(PlaybackSpeed::new(2.0).unwrap())
        .unwrap();
    assert_eq!(updated, 3);
    assert_eq!(editor.timeline().total_duration_ms(), 6_000);

    // Batch vertical 9:16 crop + zoom
    let crop_9x16 = CropFrame::new(1.25, 0.0, 0.0, AspectRatio::Vertical9x16).unwrap();
    editor.set_selected_crop(crop_9x16).unwrap();
    for id in [id1, id2, id3] {
        assert_eq!(
            editor.timeline().base_track.clip(id).unwrap().crop,
            crop_9x16
        );
    }

    // Undo batch crop restores identity crop on all 3 clips
    editor.undo().unwrap();
    assert_eq!(
        editor.timeline().base_track.clip(id2).unwrap().crop,
        CropFrame::identity()
    );
}

#[test]
fn overlay_stacking_order_and_dedicated_voiceover_track_rf06_rf07_rf08_rf10() {
    let mut editor = EditorSession::default();
    editor.append_video_clip(make_clip(15_000));

    let text = OverlayItem::new(
        0,
        3_000,
        OverlayPosition::centered(),
        OverlayContent::Text {
            text: "Layer 1".to_owned(),
            font_size_px: 36,
        },
    )
    .unwrap();
    let img = OverlayItem::new(
        1_000,
        4_000,
        OverlayPosition::centered(),
        OverlayContent::Image {
            source_path: PathBuf::from("badge.png"),
        },
    )
    .unwrap();
    let pip = OverlayItem::new(
        2_000,
        5_000,
        OverlayPosition::centered(),
        OverlayContent::PipVideo {
            source_path: PathBuf::from("palette_cam.mp4"),
            in_ms: 0,
            out_ms: 5_000,
            muted: true,
        },
    )
    .unwrap();

    editor.add_overlay_on_new_layer("Text", text);
    editor.add_overlay_on_new_layer("Image", img);
    editor.add_overlay_on_new_layer("PiP", pip);

    let initial_order = editor.overlay_layer_ids();
    assert_eq!(initial_order.len(), 3);

    // Move bottom overlay layer (0) to top (2)
    editor.reorder_overlay_layer(0, 2).unwrap();
    let reordered = editor.overlay_layer_ids();
    assert_eq!(reordered[2], initial_order[0]);
    assert_eq!(reordered[0], initial_order[1]);

    // Attach voiceover (RF08, RF10)
    let vo = AudioClip::new(PathBuf::from("narration.wav"), 1_000, 8_000, true).unwrap();
    let (vo_id, ev) = editor.attach_audio_clip(vo);
    assert!(matches!(ev, Some(DomainEvent::VoiceoverAttached { .. })));
    editor
        .set_audio_clip_volume(vo_id, VolumeLevel::new(1.5).unwrap())
        .unwrap();
    assert_eq!(editor.timeline().audio_track.clips().len(), 1);

    // Empty selection error guard
    editor.clear_selection();
    assert_eq!(
        editor.delete_selected_clips(),
        Err(EditorError::NoClipsSelected)
    );
}

#[test]
fn overlay_selection_movement_text_edit_and_delete() {
    let mut editor = EditorSession::default();
    editor.append_video_clip(make_clip(20_000));

    let text = OverlayItem::new(
        1_000,
        3_000,
        OverlayPosition::centered(),
        OverlayContent::Text {
            text: "Novo Texto".to_owned(),
            font_size_px: 48,
        },
    )
    .unwrap();
    let ev = editor.add_overlay_on_new_layer("Texto 1", text);
    let DomainEvent::OverlayAdded { overlay_id, .. } = ev else {
        panic!("expected OverlayAdded event");
    };

    // Selecting overlay clears base clip selection and resolves via UI index 0
    assert_eq!(editor.overlay_id_at_ui_index(0), Some(overlay_id));
    editor.select_overlay(overlay_id).unwrap();
    assert!(editor.selection().is_empty());
    assert_eq!(editor.selected_overlay_id(), Some(overlay_id));

    // Move horizontally, edit text, font size, duration, and viewport position
    editor.move_overlay(overlay_id, 5_000).unwrap();
    editor
        .set_selected_overlay_text("Miniatura Final".to_owned())
        .unwrap();
    editor.set_selected_overlay_font_size(64).unwrap();
    editor.set_selected_overlay_duration(4_500).unwrap();
    editor
        .set_selected_overlay_position(OverlayPosition::new(0.25, 0.75, 1.3).unwrap())
        .unwrap();

    let (layer_name, item) = editor.selected_overlay().unwrap();
    assert_eq!(layer_name, "Texto 1");
    assert_eq!(item.start_ms, 5_000);
    assert_eq!(item.duration_ms(), 4_500);
    assert_eq!(
        item.content,
        OverlayContent::Text {
            text: "Miniatura Final".to_owned(),
            font_size_px: 64,
        }
    );
    assert!((item.position.x_norm() - 0.25).abs() < 1e-4);
    assert!((item.position.scale() - 1.3).abs() < 1e-4);

    // Deleting selected overlay prunes its empty layer and clears selection
    editor.remove_selected_overlay().unwrap();
    assert!(editor.selected_overlay().is_none());
    assert!(editor.overlay_layer_ids().is_empty());

    // Undo restores the deleted overlay layer
    editor.undo().unwrap();
    assert_eq!(editor.overlay_layer_ids().len(), 1);
}

#[test]
fn clip_edge_trim_and_magnetic_reorder_preserve_zero_gaps() {
    let mut editor = EditorSession::default();
    let id1 = editor.append_video_clip(make_clip(10_000));
    let id2 = editor.append_video_clip(make_clip(6_000));

    // Trim right edge of clip 0 by -3s -> duration 7s, total 13s
    editor.trim_clip_end(0, -3_000).unwrap();
    assert_eq!(editor.timeline().base_track.clips()[0].out_ms(), 7_000);
    assert_eq!(editor.timeline().total_duration_ms(), 13_000);

    // Extend right edge of clip 0 back by +2s -> duration 9s (capped at source_duration_ms = 10s)
    editor.trim_clip_end(0, 2_000).unwrap();
    assert_eq!(editor.timeline().base_track.clips()[0].out_ms(), 9_000);

    // Trim left edge of clip 0 by +2s -> in_ms = 2s, duration 7s
    editor.trim_clip_start(0, 2_000).unwrap();
    assert_eq!(editor.timeline().base_track.clips()[0].in_ms(), 2_000);
    assert_eq!(
        editor.timeline().base_track.clips()[0].effective_duration_ms(),
        7_000
    );

    // Reorder clip 0 to position 1 -> clip 1 (id2) is now first, zero gaps
    editor.move_clip(0, 1).unwrap();
    assert_eq!(editor.timeline().base_track.clips()[0].id, id2);
    assert_eq!(editor.timeline().base_track.clips()[1].id, id1);
    assert_eq!(editor.timeline().base_track.placements()[0].start_ms, 0);
    assert_eq!(editor.timeline().base_track.placements()[1].start_ms, 6_000);
}

#[test]
fn ctrl_and_shift_multi_select_edits_only_selected_takes() {
    let mut editor = EditorSession::default();
    let id0 = editor.append_video_clip(make_clip(4_000));
    let id1 = editor.append_video_clip(make_clip(4_000));
    let id2 = editor.append_video_clip(make_clip(4_000));
    let id3 = editor.append_video_clip(make_clip(4_000));

    // Shift+Click range from index 1 to index 3 selects clips 1, 2, 3
    editor.select_clip(id1).unwrap();
    assert_eq!(editor.select_clip_range(3).unwrap(), 3);
    assert!(!editor.selection().is_selected(id0));
    assert!(editor.selection().is_selected(id1));
    assert!(editor.selection().is_selected(id2));
    assert!(editor.selection().is_selected(id3));

    // Ctrl+Click removes clip 2 from selection, leaving clips 1 and 3
    editor.toggle_clip_selection(id2).unwrap();
    assert_eq!(editor.selection().len(), 2);
    assert!(!editor.selection().is_selected(id2));

    // Batch edit applies speed 2.0x only to selected takes (1 and 3)
    editor
        .set_selected_speed(PlaybackSpeed::new(2.0).unwrap())
        .unwrap();
    let clips = editor.timeline().base_track.clips();
    assert!((clips[0].speed.value() - 1.0).abs() < 1e-4);
    assert!((clips[1].speed.value() - 2.0).abs() < 1e-4);
    assert!((clips[2].speed.value() - 1.0).abs() < 1e-4);
    assert!((clips[3].speed.value() - 2.0).abs() < 1e-4);
}

#[test]
fn select_split_mute_and_delete_audio_clip_with_undo() {
    let mut editor = EditorSession::default();
    editor.append_video_clip(make_clip(10_000));

    let vo = AudioClip::new(PathBuf::from("voiceover_001.wav"), 1_000, 8_000, true).unwrap();
    editor.attach_audio_clip(vo);

    // Select the audio clip on the dedicated audio track
    editor.select_audio_clip_at(0).unwrap();
    assert!(editor.selected_audio_clip().is_some());
    assert!(editor.selection().is_empty());

    // Split at 4s (3s into the audio clip starting at 1s)
    editor.seek(TimecodeMs::new(4_000));
    let (left_id, right_id) = editor.split_selected_audio_at_playhead().unwrap();
    assert_ne!(left_id, right_id);
    let audio_clips = editor.timeline().audio_track.clips();
    assert_eq!(audio_clips.len(), 2);
    assert_eq!(audio_clips[0].start_ms, 1_000);
    assert_eq!(audio_clips[0].source_start_ms, 0);
    assert_eq!(audio_clips[0].duration_ms(), 3_000);
    assert_eq!(audio_clips[1].start_ms, 4_000);
    assert_eq!(audio_clips[1].source_start_ms, 3_000);
    assert_eq!(audio_clips[1].duration_ms(), 5_000);

    // Left half is selected -> mute & delete it
    editor.set_selected_audio_muted(true).unwrap();
    assert!(editor.selected_audio_clip().unwrap().muted);
    assert_eq!(editor.selected_audio_clip().unwrap().id, left_id);
    editor.remove_selected_audio_clip().unwrap();
    assert_eq!(editor.timeline().audio_track.clips().len(), 1);
    assert_eq!(editor.timeline().audio_track.clips()[0].id, right_id);
    assert!(editor.selected_audio_clip().is_none());

    // Undo restores the deleted left half
    editor.undo().unwrap();
    assert_eq!(editor.timeline().audio_track.clips().len(), 2);
}

#[test]
fn seek_next_and_previous_take_navigates_clip_boundaries() {
    let mut editor = EditorSession::default();
    editor.append_video_clip(make_clip(4_000)); // [0..4000)
    editor.append_video_clip(make_clip(6_000)); // [4000..10000)
    editor.append_video_clip(make_clip(5_000)); // [10000..15000)

    assert_eq!(editor.playhead().as_u64(), 0);

    // Forward through takes: 0 -> 4000 -> 10000 -> 15000 (end) -> 15000
    assert_eq!(editor.seek_next_take().as_u64(), 4_000);
    assert_eq!(editor.seek_next_take().as_u64(), 10_000);
    assert_eq!(editor.seek_next_take().as_u64(), 15_000);
    assert_eq!(editor.seek_next_take().as_u64(), 15_000);

    // Backward through takes: 15000 -> 10000 -> 4000 -> 0 -> 0
    assert_eq!(editor.seek_previous_take().as_u64(), 10_000);
    assert_eq!(editor.seek_previous_take().as_u64(), 4_000);
    assert_eq!(editor.seek_previous_take().as_u64(), 0);
    assert_eq!(editor.seek_previous_take().as_u64(), 0);

    // Mid-take seek: backward jumps to start of current take, forward jumps to next take
    editor.seek(TimecodeMs::new(7_250));
    assert_eq!(editor.seek_previous_take().as_u64(), 4_000);
    editor.seek(TimecodeMs::new(7_250));
    assert_eq!(editor.seek_next_take().as_u64(), 10_000);

    // Frame-by-frame stepping at 30fps advances/rewinds exact SMPTE frames
    editor.seek(TimecodeMs::ZERO);
    let f1 = editor.seek_frames(1, 30);
    assert_eq!(f1.format_smpte(30), "00:00:00:01");
    let f2 = editor.seek_frames(1, 30);
    assert_eq!(f2.format_smpte(30), "00:00:00:02");
    let back = editor.seek_frames(-1, 30);
    assert_eq!(back.format_smpte(30), "00:00:00:01");
}

#[test]
fn merge_contiguous_split_takes_in_memory_and_replace_different_files_with_undo() {
    let mut editor = EditorSession::default();
    editor.append_video_clip(make_clip(10_000));

    // Split into 2 contiguous takes from the same source file
    editor.seek(TimecodeMs::new(4_000));
    editor.split_at_playhead().unwrap();
    assert_eq!(editor.timeline().base_track.len(), 2);

    // Select both and merge instantaneously in memory
    editor.select_all_clips();
    let merged_id = editor
        .try_merge_selected_clips_in_memory()
        .unwrap()
        .expect("contiguous split takes should merge in memory");
    assert_eq!(editor.timeline().base_track.len(), 1);
    assert_eq!(editor.timeline().total_duration_ms(), 10_000);
    assert!(editor.selection().is_selected(merged_id));

    // Undo restores the 2 split takes
    editor.undo().unwrap();
    assert_eq!(editor.timeline().base_track.len(), 2);

    // Different source files require FFmpeg concat (returns Ok(None)), then replace_clips_with_merged applies result
    let other = VideoClip::new(PathBuf::from("take_002.mp4"), 0, 5_000).unwrap();
    let other_id = editor.append_video_clip(other);
    editor.select_all_clips();
    assert!(editor
        .try_merge_selected_clips_in_memory()
        .unwrap()
        .is_none());

    let all_ids: Vec<_> = editor
        .timeline()
        .base_track
        .clips()
        .iter()
        .map(|c| c.id)
        .collect();
    assert!(all_ids.contains(&other_id));
    let combined = VideoClip::new(PathBuf::from("take_merged_001.mp4"), 0, 15_000).unwrap();
    let combined_id = editor
        .replace_clips_with_merged(&all_ids, combined)
        .unwrap();
    assert_eq!(editor.timeline().base_track.len(), 1);
    assert_eq!(editor.timeline().total_duration_ms(), 15_000);
    assert!(editor.selection().is_selected(combined_id));

    // Undo restores all 3 original clips
    editor.undo().unwrap();
    assert_eq!(editor.timeline().base_track.len(), 3);
}

#[test]
fn audio_move_trim_and_overlay_split_at_playhead_with_undo() {
    let mut editor = EditorSession::default();
    editor.append_video_clip(make_clip(12_000));

    // Add audio clip [1000..7000) -> move to 2000, trim left +500 -> [2500..8000, src=500], trim right -1000 -> dur 4500
    let audio = AudioClip::new(PathBuf::from("bgm.mp3"), 1_000, 6_000, false).unwrap();
    editor.attach_audio_clip(audio);
    editor.move_audio_clip(0, 2_000).unwrap();
    assert_eq!(editor.timeline().audio_track.clips()[0].start_ms, 2_000);

    editor.trim_audio_clip_start(0, 500).unwrap();
    let trimmed = &editor.timeline().audio_track.clips()[0];
    assert_eq!(trimmed.start_ms, 2_500);
    assert_eq!(trimmed.source_start_ms, 500);
    assert_eq!(trimmed.duration_ms(), 5_500);

    editor.trim_audio_clip_end(0, -1_000).unwrap();
    assert_eq!(
        editor.timeline().audio_track.clips()[0].duration_ms(),
        4_500
    );

    // Add text overlay [1000..5000) and split at playhead 3000 -> [1000..3000) + [3000..5000)
    let ov = OverlayItem::new(
        1_000,
        4_000,
        OverlayPosition::centered(),
        OverlayContent::Text {
            text: "Intro".to_owned(),
            font_size_px: 42,
        },
    )
    .unwrap();
    let ev = editor.add_overlay_on_new_layer("Texto 1", ov);
    if let DomainEvent::OverlayAdded { overlay_id, .. } = ev {
        editor.select_overlay(overlay_id).unwrap();
    }
    editor.seek(TimecodeMs::new(3_000));
    let (left_id, right_id) = editor.split_selected_overlay_at_playhead().unwrap();
    assert_ne!(left_id, right_id);
    assert_eq!(editor.timeline().overlay_layers_bottom_to_top().len(), 2);
    assert_eq!(editor.selected_overlay().unwrap().1.id, left_id);
    assert_eq!(editor.selected_overlay().unwrap().1.start_ms, 1_000);
    assert_eq!(editor.selected_overlay().unwrap().1.duration_ms(), 2_000);

    // Undo restores single unsplit overlay
    editor.undo().unwrap();
    assert_eq!(editor.timeline().overlay_layers_bottom_to_top().len(), 1);
}

#[test]
fn two_point_split_selects_middle_segment_for_video_audio_and_overlay() {
    let mut editor = EditorSession::default();
    editor.append_video_clip(make_clip(10_000));

    // Video: split at 2s (selects [0..2s]), then at 6s (selects [2s..6s]) -> delete removes [2s..6s]
    editor.seek(TimecodeMs::new(2_000));
    let DomainEvent::ClipSplit { left_id: v1, .. } = editor.split_at_playhead().unwrap() else {
        panic!("expected ClipSplit");
    };
    assert!(editor.selection().is_selected(v1));

    editor.seek(TimecodeMs::new(6_000));
    let DomainEvent::ClipSplit {
        left_id: v_mid,
        right_id: v_tail,
        ..
    } = editor.split_at_playhead().unwrap()
    else {
        panic!("expected ClipSplit");
    };
    assert!(editor.selection().is_selected(v_mid));
    assert!(!editor.selection().is_selected(v_tail));

    editor.delete_selected_clips().unwrap();
    assert_eq!(editor.timeline().base_track.len(), 2);
    assert_eq!(editor.timeline().total_duration_ms(), 6_000);
    assert_eq!(editor.playhead().as_u64(), 2_000);

    // Audio: split at 2s (selects [0..2s]), then at 6s without re-selecting (selects [2s..6s])
    let audio = AudioClip::new(PathBuf::from("narration.wav"), 0, 10_000, true).unwrap();
    editor.attach_audio_clip(audio);
    editor.select_audio_clip_at(0).unwrap();

    editor.seek(TimecodeMs::new(2_000));
    let (a1, _) = editor.split_selected_audio_at_playhead().unwrap();
    assert_eq!(editor.selected_audio_clip_id(), Some(a1));

    editor.seek(TimecodeMs::new(6_000));
    let (a_mid, _) = editor.split_selected_audio_at_playhead().unwrap();
    assert_eq!(editor.selected_audio_clip_id(), Some(a_mid));
    assert_eq!(editor.selected_audio_clip().unwrap().start_ms, 2_000);
    assert_eq!(editor.selected_audio_clip().unwrap().duration_ms(), 4_000);

    editor.remove_selected_audio_clip().unwrap();
    assert_eq!(editor.timeline().audio_track.clips().len(), 2);
    assert_eq!(editor.timeline().audio_track.clips()[0].start_ms, 0);
    assert_eq!(editor.timeline().audio_track.clips()[1].start_ms, 6_000);

    // Overlay: split at 2s (selects [0..2s]), then at 6s without re-selecting (selects [2s..6s])
    let ov = OverlayItem::new(
        0,
        10_000,
        OverlayPosition::centered(),
        OverlayContent::Text {
            text: "Legenda".to_owned(),
            font_size_px: 36,
        },
    )
    .unwrap();
    let DomainEvent::OverlayAdded { overlay_id, .. } = editor.add_overlay_on_new_layer("Texto", ov)
    else {
        panic!("expected OverlayAdded");
    };
    editor.select_overlay(overlay_id).unwrap();

    editor.seek(TimecodeMs::new(2_000));
    let (o1, _) = editor.split_selected_overlay_at_playhead().unwrap();
    assert_eq!(editor.selected_overlay_id(), Some(o1));

    editor.seek(TimecodeMs::new(6_000));
    let (o_mid, _) = editor.split_selected_overlay_at_playhead().unwrap();
    assert_eq!(editor.selected_overlay_id(), Some(o_mid));
    assert_eq!(editor.selected_overlay().unwrap().1.start_ms, 2_000);
    assert_eq!(editor.selected_overlay().unwrap().1.duration_ms(), 4_000);

    editor.remove_selected_overlay().unwrap();
    assert_eq!(editor.timeline().overlay_layers_bottom_to_top().len(), 2);
}

#[test]
fn apply_auto_edit_plan_updates_magnetic_track_with_single_undo() {
    use nitiscut_domain::{AutoEditMode, AutoEditPlan, AutoEditSegment};

    let mut editor = EditorSession::default();
    let clip_id = editor.append_video_clip(make_clip(120_000));
    editor.select_clip(clip_id).unwrap();
    let (target_ids, windows, orig_ms) = editor.snapshot_selected_source_windows();
    assert_eq!(target_ids, vec![clip_id]);
    assert_eq!(windows.len(), 1);
    assert_eq!(orig_ms, 120_000);

    let speed = PlaybackSpeed::new(16.0).unwrap();
    let plan = AutoEditPlan {
        mode: AutoEditMode::Timelapse,
        segments: vec![
            AutoEditSegment {
                source_clip_index: 0,
                in_ms: 10_000,
                out_ms: 42_000,
                activity_score: 0.12,
            },
            AutoEditSegment {
                source_clip_index: 0,
                in_ms: 70_000,
                out_ms: 102_000,
                activity_score: 0.14,
            },
        ],
        applied_speed: speed,
        mute_audio: true,
        original_duration_ms: orig_ms,
        resulting_duration_ms: 4_000,
    };

    let summary = editor
        .apply_auto_edit_plan(&target_ids, &windows, &plan)
        .unwrap();
    assert_eq!(summary.segment_count, 2);
    assert_eq!(summary.resulting_duration_ms, 4_000);
    assert_eq!(editor.timeline().base_track.len(), 2);
    assert!(editor.timeline().base_track.clips().iter().all(|c| c.muted));
    assert_eq!(
        editor.timeline().base_track.clips()[0].source_duration_ms(),
        120_000
    );

    // Single Undo restores the entire original clip untouched
    editor.undo().unwrap();
    assert_eq!(editor.timeline().base_track.len(), 1);
    assert_eq!(editor.timeline().total_duration_ms(), 120_000);
    assert!(!editor.timeline().base_track.clips()[0].muted);
}

#[test]
fn apply_auto_edit_plan_affects_only_selected_clips_preserving_unselected_in_place() {
    use nitiscut_domain::{AutoEditMode, AutoEditPlan, AutoEditSegment};

    let mut editor = EditorSession::default();
    let id_a = editor.append_video_clip(make_clip(30_000));
    let id_b = editor.append_video_clip(make_clip(60_000));
    let id_c = editor.append_video_clip(make_clip(40_000));

    // Non-contiguous selection: select first and third takes only (leave middle untouched)
    editor.select_clip(id_a).unwrap();
    editor.toggle_clip_selection(id_c).unwrap();

    let (target_ids, windows, orig_ms) = editor.snapshot_selected_source_windows();
    assert_eq!(target_ids, vec![id_a, id_c]);
    assert_eq!(windows.len(), 2);
    assert_eq!(orig_ms, 70_000);

    let speed = PlaybackSpeed::new(4.0).unwrap();
    let plan = AutoEditPlan {
        mode: AutoEditMode::SpeedDrawing,
        segments: vec![
            AutoEditSegment {
                source_clip_index: 0,
                in_ms: 2_000,
                out_ms: 18_000,
                activity_score: 0.2,
            },
            AutoEditSegment {
                source_clip_index: 1,
                in_ms: 5_000,
                out_ms: 25_000,
                activity_score: 0.25,
            },
            AutoEditSegment {
                source_clip_index: 1,
                in_ms: 28_000,
                out_ms: 36_000,
                activity_score: 0.3,
            },
        ],
        applied_speed: speed,
        mute_audio: true,
        original_duration_ms: orig_ms,
        resulting_duration_ms: 11_000,
    };

    let summary = editor
        .apply_auto_edit_plan(&target_ids, &windows, &plan)
        .unwrap();
    assert_eq!(summary.original_duration_ms, 70_000);
    assert_eq!(summary.resulting_duration_ms, 11_000);
    assert_eq!(summary.segment_count, 3);

    // Track should be: [A_seg0 (4s), B_untouched (60s), C_seg0 (5s), C_seg1 (2s)]
    let clips = editor.timeline().base_track.clips();
    assert_eq!(clips.len(), 4);
    assert_eq!(clips[0].effective_duration_ms(), 4_000);
    assert!(clips[0].muted);
    assert_eq!(clips[1].id, id_b);
    assert_eq!(clips[1].effective_duration_ms(), 60_000);
    assert!(!clips[1].muted);
    assert_eq!(clips[2].effective_duration_ms(), 5_000);
    assert!(clips[2].muted);
    assert_eq!(clips[3].effective_duration_ms(), 2_000);
    assert!(clips[3].muted);
    assert_eq!(editor.timeline().total_duration_ms(), 71_000);

    // Single Undo restores all 3 original clips untouched
    editor.undo().unwrap();
    assert_eq!(editor.timeline().base_track.len(), 3);
    assert_eq!(editor.timeline().base_track.clips()[0].id, id_a);
    assert_eq!(editor.timeline().base_track.clips()[1].id, id_b);
    assert_eq!(editor.timeline().base_track.clips()[2].id, id_c);
    assert_eq!(editor.timeline().total_duration_ms(), 130_000);
}

#[test]
fn absolute_audio_trim_and_end_of_video_audio_split_work_cleanly() {
    let mut editor = EditorSession::default();
    editor.append_video_clip(make_clip(15_000)); // Video ends at 15s

    // Song longer than video (45s)
    let song = AudioClip::new(PathBuf::from("music.mpeg"), 0, 45_000, false).unwrap();
    editor.attach_audio_clip(song);

    // Absolute left trim to 3s, idempotent repeat returns false
    assert!(editor.trim_audio_clip_start_to(0, 3_000).unwrap());
    assert!(!editor.trim_audio_clip_start_to(0, 3_000).unwrap());
    assert_eq!(editor.timeline().audio_track.clips()[0].start_ms, 3_000);
    assert_eq!(editor.timeline().audio_track.clips()[0].end_ms(), 45_000);

    // Absolute right trim snapped to video end (15s)
    assert!(editor.trim_audio_clip_end_to(0, 15_000).unwrap());
    assert_eq!(editor.timeline().audio_track.clips()[0].end_ms(), 15_000);
    assert_eq!(
        editor.timeline().audio_track.clips()[0].duration_ms(),
        12_000
    );

    // Extend back out to 30s and split at exact video end (15s) without selecting audio first
    assert!(editor.trim_audio_clip_end_to(0, 30_000).unwrap());
    editor.clear_selection();
    editor.seek(TimecodeMs::new(15_000));
    let (left_id, right_id) = editor.split_audio_under_playhead().unwrap();
    assert_ne!(left_id, right_id);
    // Selects the trailing right piece so pressing Delete discards excess music immediately
    assert_eq!(editor.selected_audio_clip().unwrap().id, right_id);
    assert_eq!(editor.timeline().audio_track.clips()[0].end_ms(), 15_000);
    assert_eq!(editor.timeline().audio_track.clips()[1].start_ms, 15_000);
}
