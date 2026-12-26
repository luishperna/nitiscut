#![allow(clippy::unwrap_used, clippy::expect_used)]

use nitiscut_domain::{
    AspectRatio, AudioClip, CaptureProfile, CropFrame, DomainError, ExportPreset, MagneticTrack,
    MotionConfig, OverlayContent, OverlayItem, OverlayPosition, PlaybackSpeed, TimecodeMs,
    Timeline, VideoClip, VolumeLevel,
};
use std::path::PathBuf;

fn sample_clip(in_ms: u64, out_ms: u64) -> VideoClip {
    VideoClip::new(PathBuf::from("take_01.mp4"), in_ms, out_ms).unwrap()
}

#[test]
fn timecode_formats_smpte_at_30_and_60_fps() {
    let tc = TimecodeMs::new(3_661_500); // 1h 1m 1.5s
    assert_eq!(tc.format_smpte(30), "01:01:01:15");
    assert_eq!(tc.format_smpte(60), "01:01:01:30");
    assert_eq!(TimecodeMs::ZERO.to_string(), "00:00:00:00");
    assert_eq!(
        tc.checked_sub(TimecodeMs::new(500)),
        Some(TimecodeMs::new(3_661_000))
    );
    assert_eq!(TimecodeMs::new(100).checked_sub(TimecodeMs::new(200)), None);
}

#[test]
fn playback_speed_enforces_rf05_bounds_and_computes_duration() {
    assert!(PlaybackSpeed::new(0.5).is_ok());
    assert!(PlaybackSpeed::new(4.0).is_ok());
    assert!(PlaybackSpeed::new(16.0).is_ok());
    assert!(matches!(
        PlaybackSpeed::new(0.49),
        Err(DomainError::InvalidSpeed(_))
    ));
    assert!(matches!(
        PlaybackSpeed::new(16.01),
        Err(DomainError::InvalidSpeed(_))
    ));
    assert!(matches!(
        PlaybackSpeed::new(f32::NAN),
        Err(DomainError::InvalidSpeed(_))
    ));

    let fast = PlaybackSpeed::new(2.0).unwrap();
    assert_eq!(fast.effective_duration_ms(10_000), 5_000);

    let timelapse = PlaybackSpeed::new(16.0).unwrap();
    assert_eq!(timelapse.effective_duration_ms(16_000), 1_000);

    let slow = PlaybackSpeed::new(0.5).unwrap();
    assert_eq!(slow.effective_duration_ms(10_000), 20_000);
}

#[test]
fn volume_and_crop_frame_validate_invariants() {
    assert!(VolumeLevel::new(0.0).is_ok());
    assert!(VolumeLevel::new(2.0).is_ok());
    assert!(matches!(
        VolumeLevel::new(-0.1),
        Err(DomainError::InvalidVolume(_))
    ));
    assert!(matches!(
        VolumeLevel::new(2.1),
        Err(DomainError::InvalidVolume(_))
    ));

    let crop = CropFrame::new(1.5, 0.25, -0.5, AspectRatio::Vertical9x16).unwrap();
    assert!(!crop.is_identity_for(AspectRatio::Vertical9x16));
    assert!(CropFrame::identity().is_identity_for(AspectRatio::Landscape16x9));
    assert!(!CropFrame::identity().is_identity_for(AspectRatio::Vertical9x16));

    let zoomed_out = CropFrame::new(0.17, 0.0, 0.0, AspectRatio::Landscape16x9).unwrap();
    assert!(!zoomed_out.is_identity_for(AspectRatio::Landscape16x9));

    assert!(matches!(
        CropFrame::new(0.01, 0.0, 0.0, AspectRatio::Landscape16x9),
        Err(DomainError::InvalidTransform(_))
    ));
    assert!(matches!(
        CropFrame::new(1.0, 1.5, 0.0, AspectRatio::Landscape16x9),
        Err(DomainError::InvalidTransform(_))
    ));
}

#[test]
fn capture_profile_supports_up_to_4k_60fps_and_rejects_invalid() {
    let p4k60 = CaptureProfile::uhd_4k_60();
    assert_eq!(
        (p4k60.width(), p4k60.height(), p4k60.fps()),
        (3840, 2160, 60)
    );

    let p1080_60 = CaptureProfile::fhd_1080p_60();
    assert_eq!(
        (p1080_60.width(), p1080_60.height(), p1080_60.fps()),
        (1920, 1080, 60)
    );

    assert!(CaptureProfile::new(3840, 2160, 60).is_ok());
    assert!(matches!(
        CaptureProfile::new(7680, 4320, 30),
        Err(DomainError::InvalidCaptureProfile { .. })
    ));
    assert!(matches!(
        CaptureProfile::new(1920, 1080, 120),
        Err(DomainError::InvalidCaptureProfile { .. })
    ));
}

#[test]
fn motion_config_and_export_presets_are_valid() {
    let cfg = MotionConfig::default();
    assert!(cfg.validate().is_ok());

    let bad = MotionConfig {
        sensitivity: 0.0,
        ..cfg
    };
    assert!(matches!(
        bad.validate(),
        Err(DomainError::InvalidMotionConfig(_))
    ));

    let presets = ExportPreset::all_presets();
    assert_eq!(presets.len(), 6);
    let reels60 = ExportPreset::reels_vertical_60();
    assert_eq!(
        (reels60.width, reels60.height, reels60.fps),
        (1080, 1920, 60)
    );
    assert_eq!(reels60.aspect_ratio, AspectRatio::Vertical9x16);
}

#[test]
fn video_clip_split_preserves_properties_even_when_sped_up() {
    let mut clip = sample_clip(1_000, 11_000); // 10_000ms raw
    clip.speed = PlaybackSpeed::new(2.0).unwrap(); // 5_000ms effective
    clip.muted = true;

    let (left, right) = clip.split_at_effective_offset(2_000).unwrap();
    assert_eq!((left.in_ms(), left.out_ms()), (1_000, 5_000));
    assert_eq!((right.in_ms(), right.out_ms()), (5_000, 11_000));
    assert_eq!(
        left.effective_duration_ms() + right.effective_duration_ms(),
        5_000
    );
    assert!(left.muted && right.muted);
    assert_eq!(left.speed, clip.speed);

    assert!(matches!(
        clip.split_at_effective_offset(0),
        Err(DomainError::SplitOutOfBounds { .. })
    ));
    assert!(matches!(
        clip.split_at_effective_offset(5_000),
        Err(DomainError::SplitOutOfBounds { .. })
    ));
}

#[test]
fn magnetic_track_auto_ripples_on_delete_split_and_reorder_rf01() {
    let mut track = MagneticTrack::new();
    let id_a = track.append_clip(sample_clip(0, 4_000));
    let id_b = track.append_clip(sample_clip(0, 6_000));
    let id_c = track.append_clip(sample_clip(0, 5_000));

    assert_eq!(track.total_duration_ms(), 15_000);
    let placements = track.placements();
    assert_eq!((placements[0].start_ms, placements[0].end_ms), (0, 4_000));
    assert_eq!(
        (placements[1].start_ms, placements[1].end_ms),
        (4_000, 10_000)
    );
    assert_eq!(
        (placements[2].start_ms, placements[2].end_ms),
        (10_000, 15_000)
    );

    // Delete middle clip (RF01): clip C must magnetically snap to 4_000ms
    track.remove_clip(id_b).unwrap();
    assert_eq!(track.total_duration_ms(), 9_000);
    let p_c = track.placement_of(id_c).unwrap();
    assert_eq!((p_c.start_ms, p_c.end_ms), (4_000, 9_000));

    // Split clip C at timeline 6_000ms (2_000ms into C)
    let (orig, left_id, right_id) = track.split_at_timeline_ms(6_000).unwrap();
    assert_eq!(orig, id_c);
    assert_eq!(track.len(), 3);
    assert_eq!(track.total_duration_ms(), 9_000);
    assert_eq!(track.placement_of(left_id).unwrap().start_ms, 4_000);
    assert_eq!(track.placement_of(left_id).unwrap().end_ms, 6_000);
    assert_eq!(track.placement_of(right_id).unwrap().start_ms, 6_000);
    assert_eq!(track.placement_of(right_id).unwrap().end_ms, 9_000);

    // Move last clip to index 0 -> still zero gaps
    track.move_clip(2, 0).unwrap();
    assert_eq!(track.placements()[0].clip_id, right_id);
    assert_eq!(track.placements()[0].start_ms, 0);
    assert_eq!(track.placements()[1].clip_id, id_a);
    assert_eq!(track.placements()[1].start_ms, 3_000);
}

#[test]
fn timeline_enforces_bottom_to_top_overlay_stack_and_dedicated_audio_rf06_rf07_rf08() {
    let mut timeline = Timeline::new();
    timeline.base_track.append_clip(sample_clip(0, 10_000));

    let ov1 = OverlayItem::new(
        1_000,
        3_000,
        OverlayPosition::centered(),
        OverlayContent::Text {
            text: "Base Coat".to_owned(),
            font_size_px: 48,
        },
    )
    .unwrap();
    let ov2 = OverlayItem::new(
        2_000,
        4_000,
        OverlayPosition::centered(),
        OverlayContent::Image {
            source_path: PathBuf::from("logo.png"),
        },
    )
    .unwrap();

    let (layer1_id, ov1_id) = timeline.add_overlay_on_new_layer("Text", ov1);
    let (layer2_id, _ov2_id) = timeline.add_overlay_on_new_layer("Logo", ov2);

    // Bottom-to-top order: layer1 (index 0) below layer2 (index 1)
    assert_eq!(timeline.overlay_layers_bottom_to_top()[0].id, layer1_id);
    assert_eq!(timeline.overlay_layers_bottom_to_top()[1].id, layer2_id);

    // Reorder: move layer1 above layer2
    timeline.move_overlay_layer(0, 1).unwrap();
    assert_eq!(timeline.overlay_layers_bottom_to_top()[0].id, layer2_id);
    assert_eq!(timeline.overlay_layers_bottom_to_top()[1].id, layer1_id);

    // Removing the only item from layer1 prunes the empty layer automatically
    timeline.remove_overlay(ov1_id).unwrap();
    assert_eq!(timeline.overlay_layers_bottom_to_top().len(), 1);
    assert_eq!(timeline.overlay_layers_bottom_to_top()[0].id, layer2_id);

    // Attach voiceover on dedicated bottom audio track (RF08, RF10)
    let voice = AudioClip::new(PathBuf::from("voiceover_01.wav"), 500, 12_000, true).unwrap();
    timeline.audio_track.add_clip(voice);
    assert_eq!(timeline.total_duration_ms(), 12_500);
}

#[test]
fn timeline_detects_stream_copy_fast_path_vs_filter_complex() {
    let mut timeline = Timeline::new();
    let yt_4k = ExportPreset::youtube_4k_60();
    let reels = ExportPreset::reels_vertical_60();

    // Empty timeline cannot stream-copy
    assert!(!timeline.can_export_with_stream_copy(&yt_4k));

    // Pure cuts in 16:9 -> lossless -c copy fast path
    let clip_id = timeline.base_track.append_clip(sample_clip(0, 8_000));
    assert!(timeline.can_export_with_stream_copy(&yt_4k));

    // Exporting to 9:16 vertical requires crop -> filter_complex
    assert!(!timeline.can_export_with_stream_copy(&reels));

    // Speed change requires re-encode
    timeline.base_track.clip_mut(clip_id).unwrap().speed = PlaybackSpeed::new(2.0).unwrap();
    assert!(!timeline.can_export_with_stream_copy(&yt_4k));
    timeline.base_track.clip_mut(clip_id).unwrap().speed = PlaybackSpeed::normal();
    assert!(timeline.can_export_with_stream_copy(&yt_4k));

    // Adding an audio track requires amix -> filter_complex
    let voice = AudioClip::new(PathBuf::from("vo.wav"), 0, 2_000, true).unwrap();
    timeline.audio_track.add_clip(voice);
    assert!(!timeline.can_export_with_stream_copy(&yt_4k));
}

#[test]
fn project_workspace_sanitizes_names_and_builds_standard_mp4_folder_paths() {
    use nitiscut_domain::{sanitize_folder_name, ProjectWorkspace};
    use std::path::Path;

    assert_eq!(
        sanitize_folder_name("Space Marine: 4K / Paint!"),
        "Space Marine 4K Paint"
    );
    assert_eq!(
        sanitize_folder_name("  Meu   Projeto - Parte_1  "),
        "Meu Projeto - Parte_1"
    );
    assert_eq!(sanitize_folder_name("   "), "projeto");

    let ws = ProjectWorkspace::from_name(Path::new("/projects"), "Miniatura Orc #1").unwrap();
    assert_eq!(ws.root_dir, PathBuf::from("/projects/Miniatura Orc 1"));
    assert_eq!(
        ws.take_path(1),
        PathBuf::from("/projects/Miniatura Orc 1/takes/take_001.mp4")
    );
    assert_eq!(
        ws.voiceover_path(2),
        PathBuf::from("/projects/Miniatura Orc 1/voiceovers/voiceover_002.wav")
    );
    assert_eq!(
        ws.default_export_path(),
        PathBuf::from("/projects/Miniatura Orc 1/exports/Miniatura Orc 1_export.mp4")
    );
}
