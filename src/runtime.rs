//! Composition Root Runtime Orchestrator (TASK-13).
//!
//! Wires `nitiscut-capture`, `nitiscut-motion`, `nitiscut-media-io`, `nitiscut-editor`,
//! and `nitiscut-ui` together using dedicated real-time threads and bounded channels
//! without blocking the Slint UI event loop.

use crossbeam_channel::{bounded, select, Receiver, Sender};
use nitiscut_capture::{CpalAudioSource, FrameFanOut, NokhwaVideoSource};
use nitiscut_domain::{
    AudioClip, AudioSource, CaptureProfile, FrameAnalyzer, MediaExporter, MediaRecorder,
    MotionConfig, MotionState, PixelFormat, TimecodeMs, Timeline, VideoClip, VideoSource,
    VoiceoverRecorder,
};
use nitiscut_editor::EditorSession;
use nitiscut_media_io::{CpalVoiceoverRecorder, FfmpegExporter, FfmpegRecorder};
use nitiscut_motion::MotionDetector;
use nitiscut_ui::export_vm::{ExportCommand, ExportViewModel};
use nitiscut_ui::record_vm::RecordCommand;
use nitiscut_ui::{sync_editor_ui, MainWindow};
use slint::{Image, Rgb8Pixel, SharedPixelBuffer, SharedString, Weak};
use std::cell::RefCell;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const EDITOR_PREVIEW_W: u32 = 960;
const EDITOR_PREVIEW_H: u32 = 540;
const EDITOR_PLAYBACK_FPS: u64 = 24;

enum PlayerCmd {
    Play {
        timeline: Timeline,
        start_ms: u64,
    },
    Seek {
        timeline: Timeline,
        position_ms: u64,
    },
}

/// Events posted from background media workers back to the UI thread.
#[derive(Debug)]
pub enum BackendUiEvent {
    /// A finished `.mp4` recording is ready to load into Edit mode.
    RecordingFinalized {
        output_path: PathBuf,
        duration_ms: u64,
    },
    /// A finished voiceover `.wav` is ready to attach to the dedicated audio track (RF08, RF10).
    VoiceoverFinalized {
        output_path: PathBuf,
        start_ms: u64,
        duration_ms: u64,
    },
}

/// Active background workers owned by the Composition Root.
pub struct AppRuntime {
    shutdown: Arc<AtomicBool>,
    workers: Vec<JoinHandle<()>>,
}

impl AppRuntime {
    /// Starts all background media threads and returns command channels for the UI.
    pub fn start(
        window_weak: Weak<MainWindow>,
        backend_event_tx: Sender<BackendUiEvent>,
    ) -> anyhow::Result<(Self, Sender<RecordCommand>, Sender<ExportCommand>)> {
        let shutdown = Arc::new(AtomicBool::new(false));
        let (record_cmd_tx, record_cmd_rx) = bounded::<RecordCommand>(32);
        let (export_cmd_tx, export_cmd_rx) = bounded::<ExportCommand>(16);
        let (fanout, receivers) = FrameFanOut::with_default_capacities();

        let mut workers = Vec::new();

        // 1. Live GPU Preview Pump Thread (downscaled off-UI + in-flight backpressure gate)
        {
            let weak = window_weak.clone();
            let stop = Arc::clone(&shutdown);
            let preview_rx = receivers.preview;
            let preview_in_flight = Arc::new(AtomicBool::new(false));
            let handle = thread::Builder::new()
                .name("nitiscut-preview-pump".to_owned())
                .spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        match preview_rx.recv_timeout(std::time::Duration::from_millis(50)) {
                            Ok(frame) if frame.format == PixelFormat::Rgb24 => {
                                // Never flood Slint's event loop if the UI is still rendering
                                // the previous frame.
                                if preview_in_flight.swap(true, Ordering::AcqRel) {
                                    continue;
                                }

                                let Some(buf) = build_preview_pixel_buffer(&frame, 960, 540) else {
                                    preview_in_flight.store(false, Ordering::Release);
                                    continue;
                                };

                                let weak_ui = weak.clone();
                                let in_flight_done = Arc::clone(&preview_in_flight);
                                if slint::invoke_from_event_loop(move || {
                                    if let Some(win) = weak_ui.upgrade() {
                                        win.set_camera_frame(Image::from_rgb8(buf));
                                        win.set_has_camera_frame(true);
                                    }
                                    in_flight_done.store(false, Ordering::Release);
                                })
                                .is_err()
                                {
                                    preview_in_flight.store(false, Ordering::Release);
                                    break;
                                }
                            }
                            Ok(_) | Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
                        }
                    }
                })?;
            workers.push(handle);
        }

        // 2. Capture + Parallel Motion Detection + Hardware MP4 Recorder Thread
        {
            let weak = window_weak.clone();
            let stop = Arc::clone(&shutdown);
            let motion_rx = receivers.motion;
            let recorder_rx = receivers.recorder;
            let ui_tx = backend_event_tx.clone();

            let handle = thread::Builder::new()
                .name("nitiscut-capture-orchestrator".to_owned())
                .spawn(move || {
                    run_capture_orchestrator(
                        weak,
                        stop,
                        fanout,
                        record_cmd_rx,
                        motion_rx,
                        recorder_rx,
                        ui_tx,
                    );
                })?;
            workers.push(handle);
        }

        // 3. Editor Real-Time Playback & Scrubbing Player Thread
        let (player_tx, player_rx) = bounded::<PlayerCmd>(8);
        let editor_playing = Arc::new(AtomicBool::new(false));
        {
            let weak = window_weak.clone();
            let stop = Arc::clone(&shutdown);
            let playing_flag = Arc::clone(&editor_playing);
            let handle = thread::Builder::new()
                .name("nitiscut-editor-player".to_owned())
                .spawn(move || {
                    run_editor_player(weak, stop, playing_flag, player_rx);
                })?;
            workers.push(handle);
        }

        // 4. Export (FFmpeg) & Synchronized Voiceover (RF10) Worker Thread
        {
            let weak = window_weak;
            let stop = Arc::clone(&shutdown);
            let handle = thread::Builder::new()
                .name("nitiscut-export-worker".to_owned())
                .spawn(move || {
                    run_export_and_voiceover_worker(
                        weak,
                        stop,
                        export_cmd_rx,
                        backend_event_tx,
                        player_tx,
                        editor_playing,
                    );
                })?;
            workers.push(handle);
        }

        Ok((Self { shutdown, workers }, record_cmd_tx, export_cmd_tx))
    }

    /// Signals all background threads to shut down cleanly.
    pub fn shutdown(mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

fn build_preview_pixel_buffer(
    frame: &nitiscut_domain::VideoFrame,
    max_w: u32,
    max_h: u32,
) -> Option<SharedPixelBuffer<Rgb8Pixel>> {
    let src_w = frame.width as usize;
    let src_h = frame.height as usize;
    let data = frame.data.as_ref();
    let expected = src_w.checked_mul(src_h)?.checked_mul(3)?;
    if src_w == 0 || src_h == 0 || data.len() < expected {
        return None;
    }

    if frame.width <= max_w && frame.height <= max_h {
        return Some(SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
            &data[..expected],
            frame.width,
            frame.height,
        ));
    }

    // Preserve aspect ratio within (max_w, max_h) using fast nearest-neighbor subsampling
    // on the background preview thread so the UI thread does zero heavy pixel copies.
    let scale = (f64::from(max_w) / src_w as f64).min(f64::from(max_h) / src_h as f64);
    let dst_w = ((src_w as f64 * scale).round() as usize).max(1);
    let dst_h = ((src_h as f64 * scale).round() as usize).max(1);

    let mut buf = SharedPixelBuffer::<Rgb8Pixel>::new(dst_w as u32, dst_h as u32);
    let dst_bytes = buf.make_mut_bytes();

    for y in 0..dst_h {
        let sy = (y * src_h) / dst_h;
        let src_row = sy * src_w * 3;
        let dst_row = y * dst_w * 3;
        for x in 0..dst_w {
            let sx = (x * src_w) / dst_w;
            let si = src_row + sx * 3;
            let di = dst_row + x * 3;
            dst_bytes[di] = data[si];
            dst_bytes[di + 1] = data[si + 1];
            dst_bytes[di + 2] = data[si + 2];
        }
    }

    Some(buf)
}

fn unix_timestamp_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Queries media duration in milliseconds using `ffprobe` when available on `PATH`.
fn probe_video_duration_ms(path: &std::path::Path) -> Option<u64> {
    let out = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
        ])
        .arg(path)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let secs: f64 = text.trim().parse().ok()?;
    if !secs.is_finite() || secs <= 0.0 {
        return None;
    }
    Some((secs * 1000.0).round() as u64)
}

/// Extracts a single RGB24 preview frame from a video file at `position_ms` using `ffmpeg`.
fn extract_video_preview_frame_at(
    path: &std::path::Path,
    position_ms: u64,
    w: u32,
    h: u32,
) -> Option<SharedPixelBuffer<Rgb8Pixel>> {
    let seek_secs = format!("{:.3}", position_ms as f64 / 1000.0);
    let vf = format!(
        "scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:black"
    );
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-ss", &seek_secs, "-i"])
        .arg(path)
        .args([
            "-frames:v",
            "1",
            "-vf",
            &vf,
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "pipe:1",
        ])
        .output()
        .ok()?;
    let expected = (w as usize) * (h as usize) * 3;
    if !out.status.success() || out.stdout.len() < expected {
        let stderr = String::from_utf8_lossy(&out.stderr);
        tracing::warn!(
            path = %path.display(),
            position_ms,
            stderr = %stderr.trim(),
            "failed extracting video preview frame via ffmpeg"
        );
        return None;
    }
    Some(SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
        &out.stdout[..expected],
        w,
        h,
    ))
}

fn extract_video_preview_frame(
    path: &std::path::Path,
    w: u32,
    h: u32,
) -> Option<SharedPixelBuffer<Rgb8Pixel>> {
    extract_video_preview_frame_at(path, 0, w, h)
}

/// Resolves which magnetic base-track clip covers `timeline_ms`, returning
/// `(clip_index, source_path, source_seek_ms, speed, clip_end_timeline_ms)`.
fn resolve_clip_at(
    timeline: &Timeline,
    timeline_ms: u64,
) -> Option<(usize, PathBuf, u64, f32, u64)> {
    let placements = timeline.base_track.placements();
    let clips = timeline.base_track.clips();
    for (idx, (clip, p)) in clips.iter().zip(placements.iter()).enumerate() {
        if timeline_ms < p.end_ms || idx + 1 == clips.len() {
            let offset_eff = timeline_ms.saturating_sub(p.start_ms);
            let source_offset = (offset_eff as f64 * f64::from(clip.speed.value())).round() as u64;
            let source_ms = clip
                .in_ms()
                .saturating_add(source_offset)
                .min(clip.out_ms());
            return Some((
                idx,
                clip.source_path.clone(),
                source_ms,
                clip.speed.value(),
                p.end_ms,
            ));
        }
    }
    None
}

fn run_editor_player(
    weak: Weak<MainWindow>,
    stop: Arc<AtomicBool>,
    playing_flag: Arc<AtomicBool>,
    rx: Receiver<PlayerCmd>,
) {
    let frame_bytes = (EDITOR_PREVIEW_W as usize) * (EDITOR_PREVIEW_H as usize) * 3;
    let frame_interval = Duration::from_millis(1000 / EDITOR_PLAYBACK_FPS);
    let ui_in_flight = Arc::new(AtomicBool::new(false));

    while !stop.load(Ordering::Relaxed) {
        let cmd = match rx.recv_timeout(Duration::from_millis(80)) {
            Ok(c) => c,
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        };

        match cmd {
            PlayerCmd::Seek {
                timeline,
                position_ms,
            } => {
                if let Some((_, path, source_ms, _, _)) = resolve_clip_at(&timeline, position_ms) {
                    if let Some(buf) = extract_video_preview_frame_at(
                        &path,
                        source_ms,
                        EDITOR_PREVIEW_W,
                        EDITOR_PREVIEW_H,
                    ) {
                        let weak_ui = weak.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(win) = weak_ui.upgrade() {
                                win.set_editor_frame(Image::from_rgb8(buf));
                                win.set_has_editor_frame(true);
                            }
                        });
                    }
                }
            }
            PlayerCmd::Play { timeline, start_ms } => {
                let total_ms = timeline.total_duration_ms();
                if total_ms == 0 {
                    playing_flag.store(false, Ordering::Release);
                    continue;
                }

                let mut cursor_ms = if start_ms >= total_ms { 0 } else { start_ms };
                {
                    let weak_ui = weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(win) = weak_ui.upgrade() {
                            win.set_is_playing(true);
                        }
                    });
                }

                while !stop.load(Ordering::Relaxed)
                    && playing_flag.load(Ordering::Acquire)
                    && cursor_ms < total_ms
                {
                    let Some((_, path, source_ms, speed, clip_end_ms)) =
                        resolve_clip_at(&timeline, cursor_ms)
                    else {
                        break;
                    };

                    let seek_secs = format!("{:.3}", source_ms as f64 / 1000.0);
                    let remaining_ms = clip_end_ms.saturating_sub(cursor_ms);
                    let dur_secs = format!("{:.3}", remaining_ms as f64 / 1000.0);
                    let vf = format!(
                        "setpts=(PTS-STARTPTS)/{speed:.3},\
                         scale={EDITOR_PREVIEW_W}:{EDITOR_PREVIEW_H}:force_original_aspect_ratio=decrease,\
                         pad={EDITOR_PREVIEW_W}:{EDITOR_PREVIEW_H}:(ow-iw)/2:(oh-ih)/2:black,\
                         fps={EDITOR_PLAYBACK_FPS}"
                    );

                    let Ok(mut child) = Command::new("ffmpeg")
                        .args(["-v", "error", "-ss", &seek_secs, "-i"])
                        .arg(&path)
                        .args([
                            "-t", &dur_secs, "-vf", &vf, "-f", "rawvideo", "-pix_fmt", "rgb24",
                            "pipe:1",
                        ])
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null())
                        .spawn()
                    else {
                        tracing::error!("failed to spawn ffmpeg for editor playback");
                        break;
                    };

                    let Some(mut stdout) = child.stdout.take() else {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    };

                    let mut raw = vec![0_u8; frame_bytes];
                    let clip_started_at = Instant::now();
                    let clip_start_cursor = cursor_ms;

                    while !stop.load(Ordering::Relaxed) && playing_flag.load(Ordering::Acquire) {
                        let tick_start = Instant::now();
                        if stdout.read_exact(&mut raw).is_err() {
                            break;
                        }

                        cursor_ms = clip_start_cursor
                            .saturating_add(clip_started_at.elapsed().as_millis() as u64)
                            .min(clip_end_ms);

                        if !ui_in_flight.swap(true, Ordering::AcqRel) {
                            let buf = SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
                                &raw,
                                EDITOR_PREVIEW_W,
                                EDITOR_PREVIEW_H,
                            );
                            let frac = (cursor_ms as f64 / total_ms.max(1) as f64) as f32;
                            let tc = TimecodeMs::new(cursor_ms).format_smpte(30);
                            let weak_ui = weak.clone();
                            let done = Arc::clone(&ui_in_flight);
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(win) = weak_ui.upgrade() {
                                    win.set_editor_frame(Image::from_rgb8(buf));
                                    win.set_has_editor_frame(true);
                                    win.set_playhead_fraction(frac);
                                    win.set_timecode(SharedString::from(tc));
                                }
                                done.store(false, Ordering::Release);
                            });
                        }

                        if let Some(sleep_dur) = frame_interval.checked_sub(tick_start.elapsed()) {
                            thread::sleep(sleep_dur);
                        }
                    }

                    let _ = child.kill();
                    let _ = child.wait();
                    cursor_ms = clip_end_ms;
                }

                playing_flag.store(false, Ordering::Release);
                let weak_ui = weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(win) = weak_ui.upgrade() {
                        win.set_is_playing(false);
                    }
                });
            }
        }
    }
}

fn run_capture_orchestrator(
    weak: Weak<MainWindow>,
    stop: Arc<AtomicBool>,
    fanout: FrameFanOut,
    cmd_rx: Receiver<RecordCommand>,
    motion_rx: Receiver<nitiscut_domain::VideoFrame>,
    recorder_rx: Receiver<nitiscut_domain::VideoFrame>,
    ui_tx: Sender<BackendUiEvent>,
) {
    let mut video_source = NokhwaVideoSource::new(0, fanout);
    let (mut audio_source, audio_rx) = CpalAudioSource::new(true);
    let mut active_profile = CaptureProfile::fhd_1080p_30();

    // Try starting camera gracefully; if none attached, keep app fully usable for editing.
    if let Err(err) = video_source.start(active_profile) {
        tracing::warn!(error = %err, "no live camera started at boot; Edit mode remains available");
    }
    if let Err(err) = audio_source.start() {
        tracing::warn!(error = %err, "no default microphone started at boot");
    }

    let mut detector = match MotionDetector::new(MotionConfig::default()) {
        Ok(d) => d,
        Err(err) => {
            tracing::error!(error = %err, "failed to initialize motion detector");
            return;
        }
    };
    let mut recorder = FfmpegRecorder::default();
    let mut recording_armed = false;
    let mut motion_auto_cut = true;
    let mut session_started_at: Option<Instant> = None;

    while !stop.load(Ordering::Relaxed) {
        select! {
            recv(cmd_rx) -> msg => {
                let Ok(cmd) = msg else { break };
                match cmd {
                    RecordCommand::ToggleRecording => {
                        if recording_armed {
                            recording_armed = false;
                            if recorder.is_recording() {
                                match recorder.finish() {
                                    Ok(path) => {
                                        let dur = probe_video_duration_ms(&path)
                                            .or_else(|| {
                                                session_started_at
                                                    .take()
                                                    .map(|t| (t.elapsed().as_millis() as u64).max(1_000))
                                            })
                                            .unwrap_or(1_000);
                                        if let Some(buf) = extract_video_preview_frame(&path, 960, 540)
                                        {
                                            let weak_ui = weak.clone();
                                            let _ = slint::invoke_from_event_loop(move || {
                                                if let Some(win) = weak_ui.upgrade() {
                                                    win.set_editor_frame(Image::from_rgb8(buf));
                                                    win.set_has_editor_frame(true);
                                                }
                                            });
                                        }
                                        let _ = ui_tx.try_send(BackendUiEvent::RecordingFinalized {
                                            output_path: path,
                                            duration_ms: dur,
                                        });
                                    }
                                    Err(err) => {
                                        tracing::error!(error = %err, "failed finalizing mp4");
                                    }
                                }
                            }
                        } else {
                            let path = PathBuf::from(format!("nitiscut_rec_{}.mp4", unix_timestamp_secs()));
                            if let Err(err) = recorder.start_recording(&path, active_profile, audio_source.is_enabled()) {
                                tracing::error!(error = %err, "failed starting ffmpeg recorder");
                            } else {
                                recording_armed = true;
                                session_started_at = Some(Instant::now());
                                detector.reset();
                            }
                        }
                    }
                    RecordCommand::SetMicEnabled(enabled) => {
                        let _ = audio_source.set_enabled(enabled);
                    }
                    RecordCommand::SetMotionAutoCut(enabled) => {
                        motion_auto_cut = enabled;
                    }
                    RecordCommand::SelectProfile(profile) => {
                        active_profile = profile;
                        let _ = video_source.stop();
                        if let Err(err) = video_source.start(profile) {
                            tracing::warn!(error = %err, ?profile, "could not switch camera profile");
                        }
                    }
                    RecordCommand::UpdateMotionConfig(cfg) => {
                        let _ = detector.update_config(cfg);
                    }
                }
            }
            recv(motion_rx) -> msg => {
                if let Ok(frame) = msg {
                    if let Ok(outcome) = detector.analyze(&frame) {
                        if recording_armed && motion_auto_cut && outcome.should_flush_pre_roll {
                            for pre_frame in detector.drain_pre_roll() {
                                let _ = recorder.push_video_frame(&pre_frame);
                            }
                        }
                        let weak_ui = weak.clone();
                        let score = outcome.motion_score;
                        let state = outcome.state;
                        let armed = recording_armed;
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(win) = weak_ui.upgrade() {
                                win.set_motion_level(score);
                                if armed {
                                    let (kind, label) = match state {
                                        MotionState::Standby => (0, "STANDBY"),
                                        MotionState::Recording => (1, "REC"),
                                        MotionState::PostRoll => (1, "POST-ROLL"),
                                    };
                                    win.set_status_kind(kind);
                                    win.set_status_label(SharedString::from(label));
                                }
                            }
                        });
                    }
                }
            }
            recv(recorder_rx) -> msg => {
                if let Ok(frame) = msg {
                    let should_write = recording_armed
                        && (!motion_auto_cut || detector.state() != MotionState::Standby);
                    if should_write && recorder.is_recording() {
                        let _ = recorder.push_video_frame(&frame);
                    }
                }
            }
            recv(audio_rx) -> msg => {
                if let Ok(chunk) = msg {
                    if recording_armed && recorder.is_recording() {
                        let _ = recorder.push_audio_chunk(&chunk);
                    }
                }
            }
            default(std::time::Duration::from_millis(50)) => {}
        }
    }

    let _ = video_source.stop();
    let _ = audio_source.stop();
}

fn run_export_and_voiceover_worker(
    weak: Weak<MainWindow>,
    stop: Arc<AtomicBool>,
    cmd_rx: Receiver<ExportCommand>,
    ui_tx: Sender<BackendUiEvent>,
    player_tx: Sender<PlayerCmd>,
    editor_playing: Arc<AtomicBool>,
) {
    let exporter = FfmpegExporter::default();
    let mut voiceover = CpalVoiceoverRecorder::new();
    let mut active_vo_start_ms: u64 = 0;

    while !stop.load(Ordering::Relaxed) {
        match cmd_rx.recv_timeout(std::time::Duration::from_millis(100)) {
            Ok(ExportCommand::TogglePlayback { timeline, start_ms }) => {
                if editor_playing.load(Ordering::Acquire) {
                    editor_playing.store(false, Ordering::Release);
                } else {
                    editor_playing.store(true, Ordering::Release);
                    let _ = player_tx.try_send(PlayerCmd::Play { timeline, start_ms });
                }
            }
            Ok(ExportCommand::SeekPreview {
                timeline,
                position_ms,
            }) => {
                editor_playing.store(false, Ordering::Release);
                let _ = player_tx.try_send(PlayerCmd::Seek {
                    timeline,
                    position_ms,
                });
            }
            Ok(ExportCommand::StartVoiceover { start_ms }) => {
                active_vo_start_ms = start_ms;
                let vo_path =
                    PathBuf::from(format!("nitiscut_voiceover_{}.wav", unix_timestamp_secs()));
                if let Err(err) = voiceover.start(&vo_path) {
                    tracing::error!(error = %err, "failed to start live voiceover (RF10)");
                }
            }
            Ok(ExportCommand::StopVoiceover) => {
                if voiceover.is_recording() {
                    match voiceover.stop() {
                        Ok(recorded) => {
                            let _ = ui_tx.try_send(BackendUiEvent::VoiceoverFinalized {
                                output_path: recorded.output_path,
                                start_ms: active_vo_start_ms,
                                duration_ms: recorded.duration_ms,
                            });
                        }
                        Err(err) => {
                            tracing::error!(error = %err, "failed to finalize live voiceover");
                        }
                    }
                }
            }
            Ok(ExportCommand::ImportVideo) => {
                if let Some(path) = rfd::FileDialog::new()
                    .set_title("Selecionar Vídeo para Editar")
                    .add_filter("Vídeos", &["mp4", "mov", "mkv", "avi"])
                    .pick_file()
                {
                    let duration_ms = probe_video_duration_ms(&path).unwrap_or(10_000);
                    if let Some(buf) = extract_video_preview_frame(&path, 960, 540) {
                        let weak_ui = weak.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(win) = weak_ui.upgrade() {
                                win.set_editor_frame(Image::from_rgb8(buf));
                                win.set_has_editor_frame(true);
                            }
                        });
                    }
                    let _ = ui_tx.try_send(BackendUiEvent::RecordingFinalized {
                        output_path: path,
                        duration_ms,
                    });
                }
            }
            Ok(ExportCommand::StartExport {
                timeline,
                preset,
                output_path,
            }) => {
                let result = exporter.export(&timeline, &preset, &output_path);
                let weak_ui = weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(win) = weak_ui.upgrade() {
                        win.set_is_exporting(false);
                        match result {
                            Ok(_report) => {
                                win.set_export_progress(1.0);
                                win.set_export_completed(true);
                                win.set_status_kind(2);
                                win.set_status_label(SharedString::from("EXPORTED"));
                            }
                            Err(err) => {
                                tracing::error!(error = %err, "ffmpeg export failed");
                                win.set_export_progress(0.0);
                                win.set_export_completed(false);
                            }
                        }
                    }
                });
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        }
    }
}

/// Polls completed backend media events on the UI thread and updates [`EditorSession`].
pub fn drain_backend_events(
    window: &MainWindow,
    session: &Rc<RefCell<EditorSession>>,
    rx: &Receiver<BackendUiEvent>,
) {
    let export_vm = ExportViewModel::default();
    while let Ok(ev) = rx.try_recv() {
        match ev {
            BackendUiEvent::RecordingFinalized {
                output_path,
                duration_ms,
            } => {
                if let Ok(clip) = VideoClip::new(output_path, 0, duration_ms) {
                    let mut ed = session.borrow_mut();
                    ed.append_video_clip(clip);
                    sync_editor_ui(window, &ed, &export_vm);
                    window.set_active_mode(1); // Switch smoothly to Edit mode
                }
            }
            BackendUiEvent::VoiceoverFinalized {
                output_path,
                start_ms,
                duration_ms,
            } => {
                if let Ok(audio) = AudioClip::new(output_path, start_ms, duration_ms, true) {
                    let mut ed = session.borrow_mut();
                    ed.attach_audio_clip(audio);
                    sync_editor_ui(window, &ed, &export_vm);
                }
            }
        }
    }
}
