#![allow(clippy::unwrap_used, clippy::expect_used)]

use nitiscut_domain::CaptureProfile;
use nitiscut_media_io::{
    build_recorder_args, select_best_encoder, write_wav_pcm16, HardwareEncoder,
};
use std::path::Path;

#[test]
fn selects_hardware_encoders_with_proper_priority_and_fallback() {
    assert_eq!(
        select_best_encoder(" V..... h264_nvenc  NVIDIA NVENC\n V..... libx264"),
        HardwareEncoder::Nvenc
    );
    assert_eq!(
        select_best_encoder(" V..... h264_qsv    Intel QSV\n V..... libx264"),
        HardwareEncoder::QuickSync
    );
    assert_eq!(
        select_best_encoder(" V..... h264_amf    AMD AMF\n V..... libx264"),
        HardwareEncoder::Amf
    );
    assert_eq!(
        select_best_encoder(" V..... libx264     Software"),
        HardwareEncoder::SoftwareX264
    );
}

#[test]
fn builds_4k_60fps_recorder_args_with_faststart_mp4() {
    let args = build_recorder_args(
        CaptureProfile::uhd_4k_60(),
        HardwareEncoder::Nvenc,
        Path::new("session_01.mp4"),
    );

    assert!(args.contains(&"3840x2160".to_owned()));
    assert!(args.contains(&"60".to_owned()));
    assert!(args.contains(&"h264_nvenc".to_owned()));
    assert!(args.contains(&"+faststart".to_owned()));
    assert_eq!(args.last().unwrap(), "session_01.mp4");
}

#[test]
fn writes_valid_riff_wave_header_and_computes_voiceover_duration_rf10() {
    let tmp_path = std::env::temp_dir().join("nitiscut_test_voiceover.wav");
    // 1 second of 48kHz mono silence/tone
    let samples = vec![0.25_f32; 48_000];
    let duration_ms = write_wav_pcm16(&tmp_path, 48_000, 1, &samples).unwrap();
    assert_eq!(duration_ms, 1_000);

    let bytes = std::fs::read(&tmp_path).unwrap();
    assert_eq!(&bytes[0..4], b"RIFF");
    assert_eq!(&bytes[8..12], b"WAVE");
    assert_eq!(bytes.len(), 44 + 48_000 * 2);

    let _ = std::fs::remove_file(tmp_path);
}
