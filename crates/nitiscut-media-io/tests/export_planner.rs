#![allow(clippy::unwrap_used, clippy::expect_used)]

use nitiscut_domain::{
    AspectRatio, AudioClip, CropFrame, ExportPreset, OverlayContent, OverlayItem, OverlayPosition,
    PlaybackSpeed, Timeline, VideoClip,
};
use nitiscut_media_io::{build_export_plan, ExportStrategy};
use std::path::{Path, PathBuf};

fn clip(path: &str, in_ms: u64, out_ms: u64) -> VideoClip {
    VideoClip::new(PathBuf::from(path), in_ms, out_ms).unwrap()
}

#[test]
fn selects_stream_copy_fast_path_for_pure_16x9_cuts() {
    let mut timeline = Timeline::new();
    timeline
        .base_track
        .append_clip(clip("take1.mp4", 1_000, 5_000));
    timeline.base_track.append_clip(clip("take2.mp4", 0, 3_000));

    let plan = build_export_plan(
        &timeline,
        &ExportPreset::youtube_4k_60(),
        Path::new("out.mp4"),
    )
    .unwrap();

    assert_eq!(plan.strategy, ExportStrategy::StreamCopy);
    assert!(plan.args.contains(&"copy".to_owned()));
    assert!(plan.args.contains(&"concat".to_owned()));
    let manifest = plan
        .concat_manifest
        .expect("concat manifest for multi-clip");
    assert!(manifest.contains("file 'take1.mp4'"));
    assert!(manifest.contains("inpoint 1.000"));
    assert!(manifest.contains("file 'take2.mp4'"));
}

#[test]
fn builds_filter_complex_with_bottom_to_top_overlays_speed_9x16_crop_and_voiceover() {
    let mut timeline = Timeline::new();
    let id = timeline
        .base_track
        .append_clip(clip("paint.mp4", 0, 10_000));
    {
        let c = timeline.base_track.clip_mut(id).unwrap();
        c.speed = PlaybackSpeed::new(4.0).unwrap();
        c.crop = CropFrame::new(1.5, 0.0, 0.0, AspectRatio::Vertical9x16).unwrap();
    }

    // Layer 0 (lower overlay): image
    let ov_img = OverlayItem::new(
        500,
        2_000,
        OverlayPosition::centered(),
        OverlayContent::Image {
            source_path: PathBuf::from("watermark.png"),
        },
    )
    .unwrap();
    timeline.add_overlay_on_new_layer("Watermark", ov_img);

    // Layer 1 (top overlay): text — must render AFTER watermark (RF07)
    let ov_txt = OverlayItem::new(
        1_000,
        1_500,
        OverlayPosition::centered(),
        OverlayContent::Text {
            text: "Drybrush Highlight".to_owned(),
            font_size_px: 54,
        },
    )
    .unwrap();
    timeline.add_overlay_on_new_layer("Title", ov_txt);

    // Dedicated bottom audio track: voiceover (RF08, RF10)
    let vo = AudioClip::new(PathBuf::from("voice.wav"), 250, 2_000, true).unwrap();
    timeline.audio_track.add_clip(vo);

    let plan = build_export_plan(
        &timeline,
        &ExportPreset::reels_vertical_60(),
        Path::new("reel.mp4"),
    )
    .unwrap();

    assert_eq!(plan.strategy, ExportStrategy::FilterComplex);
    let fc_idx = plan
        .args
        .iter()
        .position(|a| a == "-filter_complex")
        .expect("filter_complex flag");
    let fc = &plan.args[fc_idx + 1];

    // Speed 4.0x chains two atempo=2.000 filters
    assert!(fc.contains("atempo=2.000,atempo=2.000"));
    // Vertical 9:16 1080x1920 crop at 60fps
    assert!(fc.contains("crop=1080:1920"));
    assert!(fc.contains("fps=60"));
    // Strict bottom-to-top overlay ordering: image overlay -> v_ov0, then drawtext -> v_ov1
    let img_pos = fc
        .find("[v_base][ov_src0]overlay=")
        .expect("image overlay on base");
    let txt_pos = fc
        .find("[v_ov0]drawtext=text='Drybrush Highlight'")
        .expect("text on top of image");
    assert!(
        img_pos < txt_pos,
        "upper layer must apply after lower layer (RF07)"
    );
    // Dedicated audio track mixed with adelay + amix
    assert!(fc.contains("adelay=250|250"));
    assert!(fc.contains("amix=inputs=2"));
    assert!(plan.args.contains(&"[v_ov1]".to_owned()));
    assert!(plan.args.contains(&"[a_mix]".to_owned()));
}

#[test]
fn builds_four_stage_atempo_chain_for_16x_speed() {
    let mut timeline = Timeline::new();
    let id = timeline
        .base_track
        .append_clip(clip("timelapse.mp4", 0, 16_000));
    timeline.base_track.clip_mut(id).unwrap().speed = PlaybackSpeed::new(16.0).unwrap();

    let plan = build_export_plan(
        &timeline,
        &ExportPreset::youtube_1080p_60(),
        Path::new("fast.mp4"),
    )
    .unwrap();

    assert_eq!(plan.strategy, ExportStrategy::FilterComplex);
    let fc_idx = plan
        .args
        .iter()
        .position(|a| a == "-filter_complex")
        .expect("filter_complex flag");
    let fc = &plan.args[fc_idx + 1];
    assert!(fc.contains("atempo=2.000,atempo=2.000,atempo=2.000,atempo=2.000"));
}

#[test]
fn uses_input_seeking_before_input_and_respects_hidden_layers() {
    let mut timeline = Timeline::new();
    let id = timeline
        .base_track
        .append_clip(clip("long_3h.mp4", 7_200_000, 7_210_000));
    timeline.base_track.clip_mut(id).unwrap().speed = PlaybackSpeed::new(2.0).unwrap();

    // Hidden overlay must NOT appear in exported filter graph
    let hidden_ov = OverlayItem::new(
        0,
        2_000,
        OverlayPosition::centered(),
        OverlayContent::Text {
            text: "Secret Hidden".to_owned(),
            font_size_px: 40,
        },
    )
    .unwrap();
    timeline.add_overlay_on_new_layer("Hidden Layer", hidden_ov);
    timeline.overlay_layers_bottom_to_top_mut()[0].visible = false;

    let plan = build_export_plan(
        &timeline,
        &ExportPreset::youtube_1080p_30(),
        Path::new("out.mp4"),
    )
    .unwrap();

    assert_eq!(plan.strategy, ExportStrategy::FilterComplex);
    let ss_idx = plan
        .args
        .iter()
        .position(|a| a == "-ss")
        .expect("-ss before -i");
    let i_idx = plan.args.iter().position(|a| a == "-i").expect("-i");
    assert!(
        ss_idx < i_idx,
        "-ss must come before -i for fast input seeking"
    );
    assert_eq!(plan.args[ss_idx + 1], "7200.000");

    let fc_idx = plan
        .args
        .iter()
        .position(|a| a == "-filter_complex")
        .unwrap();
    let fc = &plan.args[fc_idx + 1];
    assert!(!fc.contains("Secret Hidden"));

    // Hiding the base track must render black canvas instead of base video
    timeline.base_track.visible = false;
    let hidden_base_plan = build_export_plan(
        &timeline,
        &ExportPreset::youtube_1080p_30(),
        Path::new("out_black.mp4"),
    )
    .unwrap();
    let fc_idx2 = hidden_base_plan
        .args
        .iter()
        .position(|a| a == "-filter_complex")
        .unwrap();
    assert!(hidden_base_plan.args[fc_idx2 + 1].contains("color=c=black"));
}

#[test]
fn composites_zoomed_out_clip_over_black_canvas() {
    let mut timeline = Timeline::new();
    let id = timeline
        .base_track
        .append_clip(clip("miniature.mp4", 0, 4_000));
    timeline.base_track.clip_mut(id).unwrap().crop =
        CropFrame::new(0.17, 0.0, 0.0, AspectRatio::Landscape16x9).unwrap();

    let plan = build_export_plan(
        &timeline,
        &ExportPreset::youtube_1080p_60(),
        Path::new("zoomed_out.mp4"),
    )
    .unwrap();

    assert_eq!(plan.strategy, ExportStrategy::FilterComplex);
    let fc_idx = plan
        .args
        .iter()
        .position(|a| a == "-filter_complex")
        .expect("filter_complex flag");
    let fc = &plan.args[fc_idx + 1];
    assert!(fc.contains("scale=326:184:force_original_aspect_ratio=increase"));
    assert!(fc.contains("color=c=black:s=1920x1080"));
    assert!(fc.contains("overlay=x=(W-w)/2"));
}

#[test]
fn applies_ffmpeg_rotate_filter_for_rotated_clip() {
    let mut timeline = Timeline::new();
    let id = timeline
        .base_track
        .append_clip(clip("tilted.mp4", 0, 4_000));
    timeline.base_track.clip_mut(id).unwrap().crop =
        CropFrame::new(0.5, 0.0, 0.0, AspectRatio::Landscape16x9)
            .unwrap()
            .with_rotation(-15.0)
            .unwrap();

    let plan = build_export_plan(
        &timeline,
        &ExportPreset::youtube_1080p_60(),
        Path::new("rotated.mp4"),
    )
    .unwrap();

    assert_eq!(plan.strategy, ExportStrategy::FilterComplex);
    let fc_idx = plan
        .args
        .iter()
        .position(|a| a == "-filter_complex")
        .expect("filter_complex flag");
    let fc = &plan.args[fc_idx + 1];
    assert!(fc.contains("format=rgba,rotate="));
    assert!(fc.contains("c=black@0"));
}

#[test]
fn drops_skipped_frames_before_scaling_and_skips_muted_audio_on_fast_timelapse() {
    let mut timeline = Timeline::new();
    let id = timeline
        .base_track
        .append_clip(clip("four_hours.mp4", 0, 14_400_000));
    let c = timeline.base_track.clip_mut(id).unwrap();
    c.speed = PlaybackSpeed::new(16.0).unwrap();
    c.muted = true;

    let plan = build_export_plan(
        &timeline,
        &ExportPreset::youtube_1080p_60(),
        Path::new("timelapse_17m.mp4"),
    )
    .unwrap();

    assert_eq!(plan.strategy, ExportStrategy::FilterComplex);
    assert!(plan.args.windows(2).any(|w| w == ["-hwaccel", "auto"]));
    assert!(plan.args.iter().any(|a| a == "-an"));
    assert!(plan.args.windows(2).any(|w| w == ["-preset", "veryfast"]));

    let fc_idx = plan
        .args
        .iter()
        .position(|a| a == "-filter_complex")
        .expect("filter_complex flag");
    let fc = &plan.args[fc_idx + 1];
    let fps_pos = fc.find("fps=60").expect("fps filter");
    let scale_pos = fc.find("scale=1920:1080").expect("scale filter");
    assert!(
        fps_pos < scale_pos,
        "fps=60 must run BEFORE scale so 93%+ skipped frames are dropped prior to scaling"
    );
    assert!(
        !fc.contains("atempo="),
        "muted clip must skip atempo audio decoding completely"
    );
}
