//! Composition Root Runtime Orchestrator (TASK-13).
//!
//! Wires `nitiscut-capture`, `nitiscut-motion`, `nitiscut-media-io`, `nitiscut-editor`,
//! and `nitiscut-ui` together using dedicated real-time threads and bounded channels
//! without blocking the Slint UI event loop.

use crossbeam_channel::{bounded, select, Receiver, Sender};
use nitiscut_capture::{CpalAudioSource, FrameFanOut, NokhwaVideoSource};
use nitiscut_domain::{
    AudioClip, AudioSource, CaptureProfile, FrameAnalyzer, MediaExporter, MediaRecorder,
    MotionConfig, MotionState, PixelFormat, VideoClip, VideoSource, VoiceoverRecorder,
};
use nitiscut_editor::EditorSession;
use nitiscut_media_io::{CpalVoiceoverRecorder, FfmpegExporter, FfmpegRecorder};
use nitiscut_motion::MotionDetector;
use nitiscut_ui::export_vm::{ExportCommand, ExportViewModel};
use nitiscut_ui::record_vm::RecordCommand;
use nitiscut_ui::{sync_editor_ui, MainWindow};
use slint::{Image, Rgb8Pixel, SharedPixelBuffer, SharedString, Weak};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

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

        // 1. Live GPU Preview Pump Thread
        {
            let weak = window_weak.clone();
            let stop = Arc::clone(&shutdown);
            let preview_rx = receivers.preview;
            let handle = thread::Builder::new()
                .name("nitiscut-preview-pump".to_owned())
                .spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        match preview_rx.recv_timeout(std::time::Duration::from_millis(50)) {
                            Ok(frame) if frame.format == PixelFormat::Rgb24 => {
                                let w = frame.width;
                                let h = frame.height;
                                let data = Arc::clone(&frame.data);
                                let weak_ui = weak.clone();
                                let _ = slint::invoke_from_event_loop(move || {
                                    if let Some(win) = weak_ui.upgrade() {
                                        let expected = (w as usize) * (h as usize) * 3;
                                        if data.len() >= expected {
                                            let buf =
                                                SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
                                                    &data[..expected],
                                                    w,
                                                    h,
                                                );
                                            win.set_preview_frame(Image::from_rgb8(buf));
                                            win.set_has_frame(true);
                                        }
                                    }
                                });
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

        // 3. Export (FFmpeg) & Synchronized Voiceover (RF10) Worker Thread
        {
            let weak = window_weak;
            let stop = Arc::clone(&shutdown);
            let handle = thread::Builder::new()
                .name("nitiscut-export-worker".to_owned())
                .spawn(move || {
                    run_export_and_voiceover_worker(weak, stop, export_cmd_rx, backend_event_tx);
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

fn unix_timestamp_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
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
    let (mut audio_source, _audio_rx) = CpalAudioSource::new(true);
    let mut active_profile = CaptureProfile::uhd_4k_30();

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
                                        let dur = session_started_at
                                            .take()
                                            .map(|t| (t.elapsed().as_millis() as u64).max(1_000))
                                            .unwrap_or(1_000);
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
) {
    let exporter = FfmpegExporter::default();
    let mut voiceover = CpalVoiceoverRecorder::new();
    let mut active_vo_start_ms: u64 = 0;

    while !stop.load(Ordering::Relaxed) {
        match cmd_rx.recv_timeout(std::time::Duration::from_millis(100)) {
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
