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
    // Vertical 9:16 1080x1920 crop-before-scale at 60fps
    assert!(fc.contains("crop=w="));
    assert!(fc.contains("scale=1080:1920:flags=bilinear"));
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
    assert!(fc.contains("scale=326:184:force_original_aspect_ratio=increase:flags=bilinear"));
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
    assert!(plan.args.windows(2).any(|w| w == ["-skip_frame", "noref"]));
    assert!(plan
        .args
        .windows(2)
        .any(|w| w == ["-skip_loop_filter", "all"]));
    assert!(!plan.args.windows(2).any(|w| w == ["-hwaccel", "auto"]));
    assert!(plan.args.iter().any(|a| a == "-an"));
    assert!(plan.args.windows(2).any(|w| w == ["-preset", "veryfast"]));

    let fc_idx = plan
        .args
        .iter()
        .position(|a| a == "-filter_complex")
        .expect("filter_complex flag");
    let fc = &plan.args[fc_idx + 1];
    let fps_pos = fc.find("fps=60").expect("fps filter");
    let crop_pos = fc.find("crop=w=").expect("crop filter");
    let scale_pos = fc
        .find("scale=1920:1080:flags=bilinear")
        .expect("scale filter");
    assert!(
        fps_pos < crop_pos && crop_pos < scale_pos,
        "fps=60 and crop must run BEFORE scale so skipped & cropped pixels are dropped prior to scaling"
    );
    assert!(
        !fc.contains("atempo="),
        "muted clip must skip atempo audio decoding completely"
    );
}

#[test]
fn builds_vertical_4k_and_hevc_24fps_export_plans_accurately() {
    use nitiscut_domain::{ExportResolution, VideoCodec};

    let mut timeline = Timeline::new();
    let id = timeline
        .base_track
        .append_clip(clip("miniature_4k.mp4", 0, 5_000));
    timeline.base_track.clip_mut(id).unwrap().speed = PlaybackSpeed::new(2.0).unwrap();

    let vertical_4k = ExportPreset::from_options(
        AspectRatio::Vertical9x16,
        ExportResolution::Uhd4k,
        60,
        VideoCodec::H264,
    );
    let plan_v4k = build_export_plan(&timeline, &vertical_4k, Path::new("v4k.mp4")).unwrap();
    assert_eq!(plan_v4k.strategy, ExportStrategy::FilterComplex);
    let fc_idx = plan_v4k
        .args
        .iter()
        .position(|a| a == "-filter_complex")
        .unwrap();
    let fc = &plan_v4k.args[fc_idx + 1];
    assert!(fc.contains("fps=60"));
    assert!(fc.contains("crop=w="));
    assert!(fc.contains("scale=2160:3840:flags=bilinear"));

    let vertical_2k_hevc = ExportPreset::from_options(
        AspectRatio::Vertical9x16,
        ExportResolution::Qhd2k,
        24,
        VideoCodec::Hevc,
    );
    let plan_hevc =
        build_export_plan(&timeline, &vertical_2k_hevc, Path::new("v2k_hevc.mp4")).unwrap();
    assert!(plan_hevc.args.windows(2).any(|w| w == ["-c:v", "libx265"]));
    assert!(plan_hevc.args.windows(2).any(|w| w == ["-tag:v", "hvc1"]));
    let fc_idx2 = plan_hevc
        .args
        .iter()
        .position(|a| a == "-filter_complex")
        .unwrap();
    let fc2 = &plan_hevc.args[fc_idx2 + 1];
    assert!(fc2.contains("fps=24"));
    assert!(fc2.contains("crop=w="));
    assert!(fc2.contains("scale=1440:2560:flags=bilinear"));
}

#[test]
fn parses_ffprobe_stream_info_without_confusing_width_for_fps() {
    use nitiscut_media_io::exporter::parse_ffprobe_stream_info;

    let sample = "\
[STREAM]
codec_name=h264
codec_type=video
width=1920
height=1080
r_frame_rate=60/1
[/STREAM]
[STREAM]
codec_name=aac
codec_type=audio
[/STREAM]
";
    let info = parse_ffprobe_stream_info(sample).expect("parsed stream info");
    assert_eq!(info.codec_name, "h264");
    assert_eq!(info.width, 1920);
    assert_eq!(info.height, 1080);
    assert!(
        (info.fps - 60.0).abs() < 0.01,
        "expected 60fps, got {}",
        info.fps
    );
    assert!(info.has_audio);
}

#[test]
fn real_ffmpeg_export_matches_selected_resolution_fps_and_codec() {
    use nitiscut_domain::{ExportResolution, VideoCodec};
    use nitiscut_media_io::exporter::probe_media_stream_info;
    use nitiscut_media_io::{ffmpeg_command, FfmpegExporter};
    use std::sync::atomic::AtomicBool;

    // Skip cleanly in CI environments without ffmpeg installed
    if ffmpeg_command().arg("-version").output().is_err() {
        return;
    }

    let tmp_dir =
        std::env::temp_dir().join(format!("nitiscut_export_verify_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp_dir);
    let src_path = tmp_dir.join("source 16x9.mp4");

    // Generate a 0.5s 1280x720@30fps H.264 source clip (with a space in its path too!)
    let gen = ffmpeg_command()
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=0.5:size=1280x720:rate=30",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=0.5",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
        ])
        .arg(&src_path)
        .status()
        .expect("spawn ffmpeg for synthetic source");
    assert!(gen.success(), "failed to generate synthetic source mp4");

    let mut timeline = Timeline::new();
    timeline
        .base_track
        .append_clip(VideoClip::new(src_path, 0, 500).unwrap());

    let exporter = FfmpegExporter::default();
    let cancel = AtomicBool::new(false);

    // 1. Export Vertical Full HD 60fps H.264 from a 720p@30fps horizontal source
    let preset_v1080_60 = ExportPreset::from_options(
        AspectRatio::Vertical9x16,
        ExportResolution::Fhd1080p,
        60,
        VideoCodec::H264,
    );
    let out_v1080 = tmp_dir.join("out_v1080_60.mp4");
    exporter
        .export_with_progress(&timeline, &preset_v1080_60, &out_v1080, &cancel, |_| {})
        .expect("export vertical 1080p 60fps");
    let info_v1080 = probe_media_stream_info(&out_v1080).expect("probe vertical 1080p");
    assert_eq!((info_v1080.width, info_v1080.height), (1080, 1920));
    assert!(
        (info_v1080.fps - 60.0).abs() < 1.0,
        "got fps {}",
        info_v1080.fps
    );
    assert_eq!(info_v1080.codec_name, "h264");

    // 2. Export Horizontal 720p 24fps HEVC from a 720p@30fps H.264 source
    let preset_h720_24_hevc = ExportPreset::from_options(
        AspectRatio::Landscape16x9,
        ExportResolution::Hd720p,
        24,
        VideoCodec::Hevc,
    );
    let out_hevc = tmp_dir.join("out_h720_24_hevc.mp4");
    exporter
        .export_with_progress(&timeline, &preset_h720_24_hevc, &out_hevc, &cancel, |_| {})
        .expect("export horizontal 720p 24fps hevc");
    let info_hevc = probe_media_stream_info(&out_hevc).expect("probe hevc");
    assert_eq!((info_hevc.width, info_hevc.height), (1280, 720));
    assert!(
        (info_hevc.fps - 24.0).abs() < 1.0,
        "got fps {}",
        info_hevc.fps
    );
    assert_eq!(info_hevc.codec_name, "hevc");

    // 3. Export Horizontal 720p 30fps H.264 (matches source -> should use fast stream copy!)
    let preset_match = ExportPreset::from_options(
        AspectRatio::Landscape16x9,
        ExportResolution::Hd720p,
        30,
        VideoCodec::H264,
    );
    let out_copy = tmp_dir.join("out_match_copy.mp4");
    let report = exporter
        .export_with_progress(&timeline, &preset_match, &out_copy, &cancel, |_| {})
        .expect("export matching stream copy");
    assert!(
        report.used_stream_copy,
        "matching source should use -c copy"
    );
    let info_copy = probe_media_stream_info(&out_copy).expect("probe stream copy");
    assert_eq!((info_copy.width, info_copy.height), (1280, 720));
    assert!(
        (info_copy.fps - 30.0).abs() < 1.0,
        "got fps {}",
        info_copy.fps
    );
    assert_eq!(info_copy.codec_name, "h264");

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn skips_cpu_crop_and_scale_when_4k_clip_already_matches_preset_at_identity_zoom() {
    use nitiscut_media_io::exporter::{build_export_plan_with_probes, MediaStreamInfo};
    use std::collections::HashMap;

    let src = PathBuf::from("miniature_4k60.mp4");
    let mut timeline = Timeline::new();
    let id = timeline
        .base_track
        .append_clip(VideoClip::new(src.clone(), 0, 10_000).unwrap());
    let c = timeline.base_track.clip_mut(id).unwrap();
    c.speed = PlaybackSpeed::new(16.0).unwrap();
    c.muted = true;

    let mut probes = HashMap::new();
    probes.insert(
        src,
        Some(MediaStreamInfo {
            width: 3840,
            height: 2160,
            fps: 60.0,
            codec_name: "h264".to_owned(),
            has_audio: true,
        }),
    );

    let plan = build_export_plan_with_probes(
        &timeline,
        &ExportPreset::youtube_4k_60(),
        Path::new("out_4k60.mp4"),
        &[true],
        &probes,
    )
    .unwrap();

    assert_eq!(plan.strategy, ExportStrategy::FilterComplex);
    let fc_idx = plan
        .args
        .iter()
        .position(|a| a == "-filter_complex")
        .expect("filter_complex flag");
    let fc = &plan.args[fc_idx + 1];

    assert!(fc.contains("setpts=(PTS-STARTPTS)/16.000,fps=60,setsar=1"));
    assert!(
        !fc.contains("crop="),
        "must skip CPU crop when 4K source matches 4K preset at 1.0x zoom"
    );
    assert!(
        !fc.contains("scale="),
        "must skip CPU scale when 4K source matches 4K preset at 1.0x zoom"
    );
}

#[test]
fn audio_only_second_pass_stream_copies_video_without_reencoding() {
    use nitiscut_media_io::exporter::build_audio_mix_stream_copy_plan;

    let voice = AudioClip::new(PathBuf::from("voiceover.wav"), 1_000, 4_000, true).unwrap();
    let plan = build_audio_mix_stream_copy_plan(
        Path::new("merged_4k60.mp4"),
        &[voice],
        &ExportPreset::youtube_4k_60(),
        Path::new("final_4k60.mp4"),
    );

    assert!(plan.args.windows(2).any(|w| w == ["-c:v", "copy"]));
    assert!(plan.args.windows(2).any(|w| w == ["-c:a", "aac"]));
    let fc_idx = plan
        .args
        .iter()
        .position(|a| a == "-filter_complex")
        .expect("filter_complex flag");
    let fc = &plan.args[fc_idx + 1];
    assert!(fc.contains("adelay=1000|1000"));
    assert!(fc.contains("amix=inputs=2"));
}

#[test]
fn trimmed_clip_uses_raw_clip_duration_not_entire_source_file_duration() {
    let mut timeline = Timeline::new();
    // 10-second trimmed cut [600s..610s] inside a 1-hour (3600s) source file
    let mut trimmed = VideoClip::new_trimmed(
        PathBuf::from("huge_one_hour.mp4"),
        600_000,
        610_000,
        3_600_000,
    )
    .unwrap();
    trimmed.speed = PlaybackSpeed::new(16.0).unwrap();
    trimmed.muted = true;
    timeline.base_track.append_clip(trimmed);

    let plan = build_export_plan(
        &timeline,
        &ExportPreset::vertical_4k_60(),
        Path::new("trimmed_out.mp4"),
    )
    .unwrap();

    assert_eq!(plan.strategy, ExportStrategy::FilterComplex);
    let t_idx = plan.args.iter().position(|a| a == "-t").expect("-t flag");
    assert_eq!(
        plan.args[t_idx + 1],
        "10.000",
        "-t must equal trimmed raw_duration_ms (10s), never full source_duration_ms (3600s)"
    );
}
