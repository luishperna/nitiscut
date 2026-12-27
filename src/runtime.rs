//! Composition Root Runtime Orchestrator (TASK-13, TASK-17).
//!
//! Wires `nitiscut-capture`, `nitiscut-motion`, `nitiscut-media-io`, `nitiscut-editor`,
//! and `nitiscut-ui` together with:
//! - On-demand camera & microphone lifecycle (hardware ON strictly in Record mode).
//! - Continuous multi-take motion recording inside folder-based projects (`takes/take_NNN.mp4`).
//! - Real-time FFmpeg editor playback & frame scrubbing.

use crate::audio_player::ActiveAudioPlayer;
use crate::audio_url::LocalRemoteAudioDownloader;
use crate::eta::EtaEstimator;
use crate::media_cache::{load_cached_rgb_buffer, probe_mp4_metadata_fast, save_cached_rgb_buffer};
use crate::power_guard::{KeepAwakeGuard, PowerKeepAwake};
use crossbeam_channel::{bounded, select, Receiver, Sender};
use nitiscut_capture::{
    list_audio_input_devices, list_camera_devices, CpalAudioSource, FrameFanOut, NokhwaVideoSource,
};
use nitiscut_domain::{
    AspectRatio, AudioClip, AudioSource, AutoEditPlan, CaptureProfile, ClipId, CropFrame,
    DomainError, DomainEvent, ExportPreset, FrameAnalyzer, MediaMotionScanner, MediaRecorder,
    MotionConfig, MotionSample, MotionState, OverlayContent, OverlayItem, OverlayPosition,
    PixelFormat, ProjectSummary, ProjectWorkspace, RemoteAudioDownloader, SourceClipWindow,
    TimecodeMs, Timeline, VideoClip, VideoSource, VoiceoverRecorder,
};
use nitiscut_editor::EditorSession;
use nitiscut_media_io::{
    active_encoder_label, detect_hardware_encoder, detect_hardware_hevc_encoder, ffmpeg_command,
    ffprobe_command, plan_scan_chunks, recommended_scan_worker_count, resolve_ffmpeg_binary,
    warm_up_hardware_encoder, CpalVoiceoverRecorder, FfmpegExporter, FfmpegMotionScanner,
    FfmpegRecorder, DEFAULT_SCAN_FPS,
};
use nitiscut_motion::{build_auto_edit_plan, MotionDetector};
use nitiscut_ui::export_vm::{
    classify_dropped_media_path, extract_export_file_stem, DroppedMediaKind, ExportCommand,
    ExportViewModel,
};
use nitiscut_ui::record_vm::{RecordCommand, RecordViewModel};
use nitiscut_ui::{
    register_audio_waveform, register_clip_filmstrip, register_pip_frame, sync_editor_ui,
    update_pip_viewport_frame, CameraProfileItem, MainWindow, ProjectCardItem,
    FILMSTRIP_ATLAS_COLS, FILMSTRIP_ATLAS_TILE_H,
};
use slint::{Image, Model, ModelRc, Rgb8Pixel, SharedPixelBuffer, SharedString, VecModel, Weak};
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const EDITOR_PREVIEW_W: u32 = 1280;
const EDITOR_PREVIEW_H: u32 = 720;
const EDITOR_REELS_W: u32 = 406;
const EDITOR_REELS_H: u32 = 720;
const EDITOR_PLAYBACK_FPS: u64 = 24;
const PIP_PREVIEW_W: u32 = 320;
const PIP_PREVIEW_H: u32 = 180;
/// Default atlas tile width (16:9) when the source resolution cannot be probed.
const FILMSTRIP_DEFAULT_TILE_W: u32 = 112;
const FILMSTRIP_MIN_TILE_W: u32 = 24;
const FILMSTRIP_MAX_TILE_W: u32 = 128;
/// Max atlas rows (`FILMSTRIP_ATLAS_COLS * 6 = 72` frames per source video).
const FILMSTRIP_MAX_ROWS: u32 = 6;
/// Concurrent FFmpeg row decoders per atlas (each input uses `-threads 1` + keyframe-only decode).
const FILMSTRIP_ROW_WORKERS: usize = 3;
/// Disk cache kind for v2 filmstrip atlases (supersedes the legacy 5-frame `clip_strip`).
const FILMSTRIP_CACHE_KIND: &str = "clip_atlas";
const PROJECT_THUMB_W: u32 = 480;
const PROJECT_THUMB_H: u32 = 270;
const BG_MEDIA_WORKERS: usize = 4;

type SharedProjectThumbCache =
    Arc<Mutex<HashMap<PathBuf, (Option<SharedPixelBuffer<Rgb8Pixel>>, String)>>>;

#[derive(Debug, Clone)]
pub(crate) struct ScannedProject {
    summary: ProjectSummary,
    updated_label: String,
    modified_time: std::time::SystemTime,
    created_time: std::time::SystemTime,
    duration_ms: u64,
    resolution_label: String,
    is_vertical: bool,
    clips_label: String,
    thumbnail: Option<SharedPixelBuffer<Rgb8Pixel>>,
}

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
    /// A finished take `.mp4` was saved in the project folder; append to timeline WITHOUT leaving Record mode.
    TakeRecorded {
        output_path: PathBuf,
        duration_ms: u64,
        filmstrip: Option<SharedPixelBuffer<Rgb8Pixel>>,
    },
    /// Informational or warning status message displayed in the Record controls bar.
    RecordingNotice { message: String, is_ok: bool },
    /// User imported one or more external videos inside Edit mode (batched for instant timeline open).
    VideosImported {
        clips: Vec<(PathBuf, u64, Option<SharedPixelBuffer<Rgb8Pixel>>)>,
    },
    /// User imported one or more external audio files into the dedicated audio track (RF08).
    AudiosImported { clips: Vec<(PathBuf, u64)> },
    /// Two or more selected clips finished concatenating into a single standard `.mp4` take.
    ClipsMerged {
        replaced_ids: Vec<ClipId>,
        merged_clip: VideoClip,
        filmstrip: Option<SharedPixelBuffer<Rgb8Pixel>>,
    },
    /// Background clip merge failed; re-enable merge button on the UI.
    ClipsMergeFailed,
    /// Local automatic timelapse analysis completed and is ready to apply atomically (TASK-22).
    AutoEditCompleted {
        clip_ids: Vec<ClipId>,
        windows: Vec<SourceClipWindow>,
        plan: AutoEditPlan,
    },
    /// User picked an image file for an upper overlay layer (RF05, RF06).
    ImageOverlayPicked { source_path: PathBuf },
    /// User picked a secondary video file for a PiP overlay layer (RF05, RF06).
    PipOverlayPicked {
        source_path: PathBuf,
        duration_ms: u64,
        initial_frame: Option<SharedPixelBuffer<Rgb8Pixel>>,
    },
    /// A folder-based project was created or opened; load its saved timeline (or raw takes) and switch to `target_mode`.
    ProjectLoaded {
        project: ProjectWorkspace,
        saved_timeline: Option<Timeline>,
        takes: Vec<(PathBuf, u64, Option<SharedPixelBuffer<Rgb8Pixel>>)>,
        cached_strips: Vec<(PathBuf, SharedPixelBuffer<Rgb8Pixel>)>,
        target_mode: i32,
    },
    /// The currently open project folder was renamed on disk; rebase in-memory clip paths.
    ActiveProjectRenamed {
        old_root: PathBuf,
        new_project: ProjectWorkspace,
    },
    /// Updated list of saved projects (paired with their original index in cache) for the Projects Hub.
    ProjectsRefreshed {
        root_dir: PathBuf,
        projects: Vec<(usize, ScannedProject)>,
    },
    /// A single project card's thumbnail & resolution finished decoding in the background.
    ProjectThumbnailReady {
        folder_name: String,
        resolution_label: String,
        thumbnail: Option<SharedPixelBuffer<Rgb8Pixel>>,
    },
    /// A single timeline clip's filmstrip finished decoding in the background after instant open.
    ClipFilmstripReady {
        path: PathBuf,
        filmstrip: SharedPixelBuffer<Rgb8Pixel>,
    },
    /// Decoded real PCM waveform peaks for an audio/voiceover clip.
    AudioWaveformReady {
        path: PathBuf,
        duration_ms: u64,
        peaks: Vec<f32>,
    },
    /// Hardware camera profiles discovered directly from the connected camera.
    CameraProfilesDiscovered {
        profiles: Vec<CaptureProfile>,
        selected_index: usize,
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
    power: PowerKeepAwake,
    workers: Vec<JoinHandle<()>>,
    playback_cursor_ms: Arc<AtomicU64>,
    playback_cursor_dirty: Arc<AtomicBool>,
}

impl AppRuntime {
    /// Returns shared atomic handles for syncing the player's live playhead back to `EditorSession`.
    pub fn playback_cursor_handles(&self) -> (Arc<AtomicU64>, Arc<AtomicBool>) {
        (
            Arc::clone(&self.playback_cursor_ms),
            Arc::clone(&self.playback_cursor_dirty),
        )
    }

    /// Starts all background media threads (with camera OFF initially) and returns command channels.
    pub fn start(
        window_weak: Weak<MainWindow>,
        backend_event_tx: Sender<BackendUiEvent>,
    ) -> anyhow::Result<(Self, Sender<RecordCommand>, Sender<ExportCommand>)> {
        let shutdown = Arc::new(AtomicBool::new(false));
        let playback_cursor_ms = Arc::new(AtomicU64::new(0));
        let playback_cursor_dirty = Arc::new(AtomicBool::new(false));
        let (record_cmd_tx, record_cmd_rx) = bounded::<RecordCommand>(32);
        let (export_cmd_tx, export_cmd_rx) = bounded::<ExportCommand>(16);
        let (fanout, receivers) = FrameFanOut::with_default_capacities();
        let (power, power_handle) = PowerKeepAwake::start()?;

        let mut workers = vec![power_handle];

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
                        match preview_rx.recv_timeout(Duration::from_millis(50)) {
                            Ok(frame) if frame.format == PixelFormat::Rgb24 => {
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

        // 2. On-Demand Capture + Parallel Motion Detection + Continuous Multi-Take Recorder Thread
        {
            let weak = window_weak.clone();
            let stop = Arc::clone(&shutdown);
            let motion_rx = receivers.motion;
            let recorder_rx = receivers.recorder;
            let ui_tx = backend_event_tx.clone();
            let power_capture = power.clone();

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
                        power_capture,
                    );
                })?;
            workers.push(handle);
        }

        // 3. Editor Real-Time Playback & Scrubbing Player Thread
        let (player_tx, player_rx) = bounded::<PlayerCmd>(8);
        let player_rx_evict = player_rx.clone();
        let editor_playing = Arc::new(AtomicBool::new(false));
        {
            let weak = window_weak.clone();
            let stop = Arc::clone(&shutdown);
            let playing_flag = Arc::clone(&editor_playing);
            let cursor_ms_atomic = Arc::clone(&playback_cursor_ms);
            let cursor_dirty_atomic = Arc::clone(&playback_cursor_dirty);
            let power_player = power.clone();
            let handle = thread::Builder::new()
                .name("nitiscut-editor-player".to_owned())
                .spawn(move || {
                    run_editor_player(
                        weak,
                        stop,
                        playing_flag,
                        cursor_ms_atomic,
                        cursor_dirty_atomic,
                        player_rx,
                        power_player,
                    );
                })?;
            workers.push(handle);
        }

        // 4. Projects Manager, Export (FFmpeg) & Synchronized Voiceover (RF10) Worker Thread
        {
            let weak = window_weak.clone();
            let stop = Arc::clone(&shutdown);
            let rec_tx = record_cmd_tx.clone();
            let self_tx = export_cmd_tx.clone();
            let power_export = power.clone();
            let handle = thread::Builder::new()
                .name("nitiscut-export-worker".to_owned())
                .spawn(move || {
                    run_project_export_and_voiceover_worker(
                        weak,
                        stop,
                        export_cmd_rx,
                        self_tx,
                        backend_event_tx,
                        rec_tx,
                        player_tx,
                        player_rx_evict,
                        editor_playing,
                        power_export,
                    );
                })?;
            workers.push(handle);
        }

        // Trigger initial scan of saved projects for the Projects Hub landing screen
        let _ = export_cmd_tx.try_send(ExportCommand::RefreshProjects);

        // Pre-warm hardware encoder detection at app startup and display active GPU/CPU accelerator in Export Modal
        {
            let weak_hw = window_weak.clone();
            let _ = thread::Builder::new()
                .name("nitiscut-hw-probe-ui".to_owned())
                .spawn(move || {
                    let ffmpeg_bin = resolve_ffmpeg_binary();
                    let h264_enc = detect_hardware_encoder(&ffmpeg_bin);
                    let hevc_enc = detect_hardware_hevc_encoder(&ffmpeg_bin);
                    tracing::info!(?h264_enc, ?hevc_enc, "hardware encoder probe pre-warmed");
                    let label = h264_enc.display_label().to_owned();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(win) = weak_hw.upgrade() {
                            win.set_export_encoder_label(SharedString::from(label));
                        }
                    });
                });
        }

        Ok((
            Self {
                shutdown,
                power,
                workers,
                playback_cursor_ms,
                playback_cursor_dirty,
            },
            record_cmd_tx,
            export_cmd_tx,
        ))
    }

    /// Signals all background threads to shut down cleanly.
    pub fn shutdown(mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        self.power.shutdown();
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

/// Returns the standardized base directory where NitisCut stores all folder-based projects.
///
/// Every project lives strictly in its own subfolder:
/// `<root>/<project>/{takes,voiceovers,exports}/`.
fn default_projects_root() -> PathBuf {
    if let Ok(profile) = std::env::var("USERPROFILE") {
        return PathBuf::from(profile).join("Videos").join("NitisCut");
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join("Videos").join("NitisCut");
    }
    PathBuf::from("NitisCutProjects")
}

fn app_settings_path() -> PathBuf {
    #[cfg(target_os = "windows")]
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        return PathBuf::from(local).join("NitisCut").join("settings.json");
    }
    #[cfg(not(target_os = "windows"))]
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        return PathBuf::from(xdg).join("nitiscut").join("settings.json");
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home)
            .join(".config")
            .join("nitiscut")
            .join("settings.json");
    }
    PathBuf::from("nitiscut_settings.json")
}

fn load_settings_json() -> serde_json::Map<String, serde_json::Value> {
    let settings_file = app_settings_path();
    if let Ok(raw) = std::fs::read_to_string(&settings_file) {
        if let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(&raw)
        {
            return map;
        }
    }
    serde_json::Map::new()
}

fn write_settings_json(map: &serde_json::Map<String, serde_json::Value>) {
    let settings_file = app_settings_path();
    if let Some(parent) = settings_file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string_pretty(&serde_json::Value::Object(map.clone())) {
        let tmp = settings_file.with_extension(format!("json.tmp.{}", std::process::id()));
        if std::fs::write(&tmp, &text).is_ok() {
            if std::fs::rename(&tmp, &settings_file).is_err() {
                let _ = std::fs::write(&settings_file, &text);
                let _ = std::fs::remove_file(&tmp);
            }
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

fn load_projects_root() -> PathBuf {
    let map = load_settings_json();
    if let Some(dir_str) = map.get("projects_root").and_then(|v| v.as_str()) {
        let trimmed = dir_str.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    default_projects_root()
}

fn save_projects_root(dir: &Path) {
    let mut map = load_settings_json();
    map.insert(
        "projects_root".to_owned(),
        serde_json::Value::String(dir.to_string_lossy().into_owned()),
    );
    write_settings_json(&map);
}

fn load_last_export_dir() -> Option<PathBuf> {
    let map = load_settings_json();
    let dir_str = map.get("last_export_dir")?.as_str()?.trim();
    if dir_str.is_empty() {
        return None;
    }
    let path = PathBuf::from(dir_str);
    path.is_dir().then_some(path)
}

fn save_last_export_dir(dir: &Path) {
    if dir.as_os_str().is_empty() {
        return;
    }
    let mut map = load_settings_json();
    map.insert(
        "last_export_dir".to_owned(),
        serde_json::Value::String(dir.to_string_lossy().into_owned()),
    );
    write_settings_json(&map);
}

fn resolve_export_path_with_saved_dir(
    project: &ProjectWorkspace,
    saved_dir: Option<&Path>,
) -> PathBuf {
    let default_path = project.default_export_path();
    let Some(dir) = saved_dir.filter(|d| d.is_dir()) else {
        return default_path;
    };
    let file_name = default_path
        .file_name()
        .filter(|n| !n.is_empty())
        .map(std::ffi::OsStr::to_os_string)
        .unwrap_or_else(|| std::ffi::OsString::from("nitiscut_export.mp4"));
    dir.join(file_name)
}

fn preferred_export_path_for_project(project: &ProjectWorkspace) -> PathBuf {
    let saved = load_last_export_dir();
    resolve_export_path_with_saved_dir(project, saved.as_deref())
}

/// Loads persisted custom keyboard shortcuts once at startup from `settings.json`.
pub fn load_saved_shortcuts() -> std::collections::BTreeMap<String, crate::shortcuts::SavedShortcut>
{
    let map = load_settings_json();
    let mut out = std::collections::BTreeMap::new();
    if let Some(obj) = map.get("shortcuts").and_then(|v| v.as_object()) {
        for (action_id, val) in obj {
            if let Some(binding) = crate::shortcuts::SavedShortcut::from_json(val) {
                out.insert(action_id.clone(), binding);
            }
        }
    }
    out
}

/// Persists updated keyboard shortcuts to `settings.json` on a background thread
/// so the UI never blocks and no repeated reads happen during editing.
pub fn save_shortcuts_async(
    shortcuts: std::collections::BTreeMap<String, crate::shortcuts::SavedShortcut>,
) {
    std::thread::spawn(move || {
        let mut map = load_settings_json();
        let mut obj = serde_json::Map::new();
        for (action_id, binding) in shortcuts {
            obj.insert(action_id, binding.to_json());
        }
        map.insert("shortcuts".to_owned(), serde_json::Value::Object(obj));
        write_settings_json(&map);
    });
}

fn open_url_in_browser(url: &str) {
    if !url.starts_with("https://") {
        return;
    }
    #[cfg(target_os = "windows")]
    let _ = Command::new("cmd").args(["/C", "start", "", url]).spawn();
    #[cfg(target_os = "macos")]
    let _ = Command::new("open").arg(url).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = Command::new("xdg-open").arg(url).spawn();
}

fn open_folder_in_file_manager(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    #[cfg(target_os = "windows")]
    let _ = Command::new("explorer").arg(dir).spawn();
    #[cfg(target_os = "macos")]
    let _ = Command::new("open").arg(dir).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = Command::new("xdg-open").arg(dir).spawn();
}

fn ensure_project_dirs(project: &ProjectWorkspace) -> std::io::Result<()> {
    std::fs::create_dir_all(project.takes_dir())?;
    std::fs::create_dir_all(project.voiceovers_dir())?;
    std::fs::create_dir_all(project.exports_dir())?;
    Ok(())
}

fn list_project_takes(project: &ProjectWorkspace) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(project.takes_dir()) else {
        return Vec::new();
    };
    let mut takes: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("mp4"))
        })
        .collect();
    takes.sort();
    takes
}

/// Formats a `SystemTime` as local `dd/mm/yyyy HH:MM` for the Project Summary inspector.
pub fn format_saved_timestamp(time: std::time::SystemTime) -> String {
    let dt: chrono::DateTime<chrono::Local> = time.into();
    dt.format("%d/%m/%Y %H:%M").to_string()
}

fn format_relative_time(modified: std::time::SystemTime) -> String {
    let Ok(elapsed) = std::time::SystemTime::now().duration_since(modified) else {
        return "agora mesmo".to_owned();
    };
    let secs = elapsed.as_secs();
    if secs < 60 {
        "agora mesmo".to_owned()
    } else if secs < 3_600 {
        let mins = secs / 60;
        format!("há {mins} min")
    } else if secs < 86_400 {
        let hours = secs / 3_600;
        if hours == 1 {
            "há 1 hora".to_owned()
        } else {
            format!("há {hours} horas")
        }
    } else if secs < 2_592_000 {
        let days = secs / 86_400;
        if days == 1 {
            "há 1 dia".to_owned()
        } else {
            format!("há {days} dias")
        }
    } else {
        let months = secs / 2_592_000;
        if months == 1 {
            "há 1 mês".to_owned()
        } else {
            format!("há {months} meses")
        }
    }
}

fn probe_video_resolution(path: &Path) -> Option<(u32, u32)> {
    if let Some(meta) = probe_mp4_metadata_fast(path) {
        if let Some(res) = meta.resolution {
            return Some(res);
        }
    }
    let out = ffprobe_command()
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height",
            "-of",
            "csv=s=x:p=0",
        ])
        .arg(path)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().next()?.trim();
    let (w_str, h_str) = line.split_once('x')?;
    let w: u32 = w_str.trim().parse().ok()?;
    let h: u32 = h_str.trim().parse().ok()?;
    if w == 0 || h == 0 {
        return None;
    }
    Some((w, h))
}

fn extract_project_thumbnail(path: &Path, w: u32, h: u32) -> Option<SharedPixelBuffer<Rgb8Pixel>> {
    if let Some(cached) = load_cached_rgb_buffer(path, "project_thumb", w, h) {
        return Some(cached);
    }

    let vf = format!("scale={w}:{h}:force_original_aspect_ratio=increase,crop={w}:{h}");
    let out = ffmpeg_command()
        .args(["-v", "error", "-i"])
        .arg(path)
        .args([
            "-an",
            "-sn",
            "-dn",
            "-frames:v",
            "1",
            "-sws_flags",
            "fast_bilinear",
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
        return None;
    }
    let buf = SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(&out.stdout[..expected], w, h);
    save_cached_rgb_buffer(path, "project_thumb", &buf);
    Some(buf)
}

fn scan_saved_projects_fast(
    root_dir: &Path,
    existing: &[ScannedProject],
    shared_thumbs: &SharedProjectThumbCache,
) -> (Vec<ScannedProject>, Vec<(PathBuf, PathBuf)>) {
    let _ = std::fs::create_dir_all(root_dir);
    let Ok(entries) = std::fs::read_dir(root_dir) else {
        return (Vec::new(), Vec::new());
    };

    let mut projects_with_time: Vec<(std::time::SystemTime, ScannedProject, Option<PathBuf>)> =
        Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            let meta = entry.metadata().ok();
            let modified = meta
                .as_ref()
                .and_then(|m| m.modified().ok())
                .unwrap_or(std::time::UNIX_EPOCH);
            let created = meta
                .as_ref()
                .and_then(|m| m.created().ok())
                .unwrap_or(modified);
            let ws = ProjectWorkspace::from_existing_dir(path);
            let proj_file_modified = std::fs::metadata(ws.project_file_path())
                .and_then(|m| m.modified())
                .ok();
            let modified = proj_file_modified.map_or(modified, |pm| modified.max(pm));
            let saved_tl = load_project_timeline(&ws);
            let takes = list_project_takes(&ws);

            let (take_count, total_ms, first_media, is_vertical) = match saved_tl {
                Some(ref tl) if !tl.base_track.is_empty() => {
                    let clips = tl.base_track.clips();
                    let first = clips.first().map(|c| c.source_path.clone());
                    let vert = clips
                        .first()
                        .is_some_and(|c| c.crop.aspect_ratio() == AspectRatio::Vertical9x16);
                    (clips.len(), tl.total_duration_ms(), first, vert)
                }
                _ => {
                    let count = takes.len();
                    let dur: u64 = takes
                        .iter()
                        .filter_map(|p| probe_mp4_metadata_fast(p).and_then(|m| m.duration_ms))
                        .sum();
                    let vert = saved_tl.as_ref().is_some_and(|tl| {
                        tl.base_track
                            .clips()
                            .first()
                            .is_some_and(|c| c.crop.aspect_ratio() == AspectRatio::Vertical9x16)
                    });
                    (count, dur, takes.first().cloned(), vert)
                }
            };

            let clips_label = if take_count == 0 {
                String::new()
            } else {
                let count_txt = if take_count == 1 {
                    "1 clipe".to_owned()
                } else {
                    format!("{take_count} clipes")
                };
                if total_ms > 0 {
                    let secs = total_ms / 1_000;
                    let dur_txt = if secs >= 3600 {
                        format!(
                            "{:02}:{:02}:{:02}",
                            secs / 3600,
                            (secs % 3600) / 60,
                            secs % 60
                        )
                    } else {
                        format!("{:02}:{:02}", secs / 60, secs % 60)
                    };
                    format!("{count_txt} · {dur_txt}")
                } else {
                    count_txt
                }
            };

            // 1. Reuse in-memory cached thumbnail & resolution when take count and orientation match
            let mem_cached = existing
                .iter()
                .find(|p| {
                    p.summary.root_dir == ws.root_dir
                        && p.summary.take_count == take_count
                        && p.is_vertical == is_vertical
                })
                .filter(|prev| prev.thumbnail.is_some() || take_count == 0)
                .map(|prev| (prev.thumbnail.clone(), prev.resolution_label.clone()));

            let (thumbnail, resolution_label, needs_probe) = if let Some((thumb, res)) = mem_cached
            {
                (thumb, res, None)
            } else if let Some(first_take) = first_media.as_ref() {
                // 2. Fast-path (<1ms): read resolution from MP4 header & thumbnail from disk cache
                let fast_res = if is_vertical {
                    "1080 × 1920".to_owned()
                } else {
                    probe_mp4_metadata_fast(first_take)
                        .and_then(|m| m.resolution)
                        .map(|(w, h)| format!("{w} × {h}"))
                        .unwrap_or_default()
                };
                let disk_thumb = load_cached_rgb_buffer(
                    first_take,
                    "project_thumb",
                    PROJECT_THUMB_W,
                    PROJECT_THUMB_H,
                );
                let shared_hit = if disk_thumb.is_none() || fast_res.is_empty() {
                    shared_thumbs
                        .lock()
                        .ok()
                        .and_then(|map| map.get(&ws.root_dir).cloned())
                } else {
                    None
                };

                let thumb = disk_thumb.or_else(|| shared_hit.as_ref().and_then(|(t, _)| t.clone()));
                let res = if !fast_res.is_empty() {
                    fast_res
                } else {
                    shared_hit
                        .as_ref()
                        .map(|(_, r)| r.clone())
                        .unwrap_or_default()
                };

                let pending = if thumb.is_none() || res.is_empty() {
                    Some(first_take.clone())
                } else {
                    None
                };
                (thumb, res, pending)
            } else {
                (None, String::new(), None)
            };

            projects_with_time.push((
                modified,
                ScannedProject {
                    summary: ProjectSummary {
                        name: ws.name,
                        root_dir: ws.root_dir,
                        take_count,
                    },
                    updated_label: format_relative_time(modified),
                    modified_time: modified,
                    created_time: created,
                    duration_ms: total_ms,
                    resolution_label,
                    is_vertical,
                    clips_label,
                    thumbnail,
                },
                needs_probe,
            ));
        }
    }
    // Most recently modified projects first for quick resume
    projects_with_time.sort_by_key(|a| std::cmp::Reverse(a.0));

    let mut projects = Vec::with_capacity(projects_with_time.len());
    let mut pending_thumbs = Vec::new();
    for (_, proj, maybe_first_take) in projects_with_time {
        if let Some(first_take) = maybe_first_take {
            pending_thumbs.push((proj.summary.root_dir.clone(), first_take));
        }
        projects.push(proj);
    }
    (projects, pending_thumbs)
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

    let scale = (f64::from(max_w) / src_w as f64).min(f64::from(max_h) / src_h as f64);
    let dst_w = ((src_w as f64 * scale).round() as usize).max(1);
    let dst_h = ((src_h as f64 * scale).round() as usize).max(1);

    let mut buf = SharedPixelBuffer::<Rgb8Pixel>::new(dst_w as u32, dst_h as u32);
    let dst_bytes = buf.make_mut_bytes();

    // 2x2 area-averaged box filter per destination pixel: eliminates nearest-neighbor
    // aliasing when downscaling 4K (3840x2160) to preview resolution while staying fast.
    for y in 0..dst_h {
        let sy0 = (y * src_h) / dst_h;
        let sy1 = (((y + 1) * src_h) / dst_h)
            .saturating_sub(1)
            .clamp(sy0, src_h - 1);
        let row0 = sy0 * src_w * 3;
        let row1 = sy1 * src_w * 3;
        let dst_row = y * dst_w * 3;

        for x in 0..dst_w {
            let sx0 = (x * src_w) / dst_w;
            let sx1 = (((x + 1) * src_w) / dst_w)
                .saturating_sub(1)
                .clamp(sx0, src_w - 1);
            let i00 = row0 + sx0 * 3;
            let i10 = row0 + sx1 * 3;
            let i01 = row1 + sx0 * 3;
            let i11 = row1 + sx1 * 3;
            let di = dst_row + x * 3;

            dst_bytes[di] = ((u16::from(data[i00])
                + u16::from(data[i10])
                + u16::from(data[i01])
                + u16::from(data[i11]))
                >> 2) as u8;
            dst_bytes[di + 1] = ((u16::from(data[i00 + 1])
                + u16::from(data[i10 + 1])
                + u16::from(data[i01 + 1])
                + u16::from(data[i11 + 1]))
                >> 2) as u8;
            dst_bytes[di + 2] = ((u16::from(data[i00 + 2])
                + u16::from(data[i10 + 2])
                + u16::from(data[i01 + 2])
                + u16::from(data[i11 + 2]))
                >> 2) as u8;
        }
    }

    Some(buf)
}

fn next_default_project_name(projects_root: &Path) -> String {
    let mut n: usize = 1;
    loop {
        let candidate = format!("Projeto {n}");
        if let Ok(ws) = ProjectWorkspace::from_name(projects_root, &candidate) {
            if !ws.root_dir.exists() {
                return candidate;
            }
        }
        n += 1;
    }
}

fn probe_video_duration_ms(path: &Path) -> Option<u64> {
    if let Some(meta) = probe_mp4_metadata_fast(path) {
        if let Some(dur) = meta.duration_ms {
            return Some(dur);
        }
    }
    let out = ffprobe_command()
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

fn extract_video_preview_frame_at(
    path: &Path,
    position_ms: u64,
    w: u32,
    h: u32,
) -> Option<SharedPixelBuffer<Rgb8Pixel>> {
    let seek_secs = format!("{:.3}", position_ms as f64 / 1000.0);
    let vf = format!(
        "scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:black"
    );
    let out = ffmpeg_command()
        .args(["-v", "error", "-ss", &seek_secs, "-i"])
        .arg(path)
        .args([
            "-an",
            "-sn",
            "-dn",
            "-frames:v",
            "1",
            "-sws_flags",
            "fast_bilinear",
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

/// Grid layout `(tile_w, rows)` of a clip filmstrip atlas.
///
/// Tiles keep the video's real aspect ratio (no letterbox padding) and the frame count scales
/// with duration (~1 frame/s for short takes, capped at `FILMSTRIP_MAX_ROWS` rows). The layout
/// is deterministic per file so the persistent disk cache key stays stable between sessions.
fn clip_filmstrip_layout(path: &Path, duration_ms: u64) -> (u32, u32) {
    let tile_h = FILMSTRIP_ATLAS_TILE_H;
    let tile_w = probe_mp4_metadata_fast(path)
        .and_then(|m| m.resolution)
        .filter(|&(w, h)| w > 0 && h > 0)
        .map(|(w, h)| {
            let raw = f64::from(tile_h) * f64::from(w) / f64::from(h);
            (((raw / 2.0).round() as u32) * 2).clamp(FILMSTRIP_MIN_TILE_W, FILMSTRIP_MAX_TILE_W)
        })
        .unwrap_or(FILMSTRIP_DEFAULT_TILE_W);
    let secs = duration_ms.div_ceil(1000).max(1);
    let rows = secs
        .div_ceil(u64::from(FILMSTRIP_ATLAS_COLS))
        .clamp(1, u64::from(FILMSTRIP_MAX_ROWS)) as u32;
    (tile_w, rows)
}

/// Loads a previously generated filmstrip atlas from the persistent disk cache.
fn load_cached_clip_filmstrip(
    path: &Path,
    duration_ms: u64,
) -> Option<SharedPixelBuffer<Rgb8Pixel>> {
    let (tile_w, rows) = clip_filmstrip_layout(path, duration_ms);
    load_cached_rgb_buffer(
        path,
        FILMSTRIP_CACHE_KIND,
        tile_w * FILMSTRIP_ATLAS_COLS,
        rows * FILMSTRIP_ATLAS_TILE_H,
    )
}

/// Fast keyframe-only single-tile decode used as fallback when multi-seek `hstack` fails.
fn extract_fast_keyframe_tile(
    path: &Path,
    position_ms: u64,
    w: u32,
    h: u32,
) -> Option<SharedPixelBuffer<Rgb8Pixel>> {
    let seek_secs = format!("{:.3}", position_ms as f64 / 1000.0);
    let vf = format!(
        "scale={w}:{h}:force_original_aspect_ratio=decrease:flags=fast_bilinear,\
         pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:black"
    );
    let out = ffmpeg_command()
        .args([
            "-v",
            "error",
            "-threads",
            "1",
            "-skip_frame",
            "nokey",
            "-noaccurate_seek",
            "-ss",
            &seek_secs,
            "-i",
        ])
        .arg(path)
        .args([
            "-an",
            "-sn",
            "-dn",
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
        return None;
    }
    Some(SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
        &out.stdout[..expected],
        w,
        h,
    ))
}

/// Decodes one atlas row (`timestamps.len()` frames side by side) with a single FFmpeg
/// multi-seek + `hstack` process using single-threaded keyframe-only decoding.
/// Returns tightly packed RGB24 rows of `tile_h` lines.
fn extract_filmstrip_row(
    path: &Path,
    timestamps: &[u64],
    tile_w: u32,
    tile_h: u32,
) -> Option<Vec<u8>> {
    let n = timestamps.len();
    if n == 0 {
        return None;
    }
    let mut cmd = ffmpeg_command();
    cmd.args(["-v", "error"]);
    for ts_ms in timestamps {
        let seek_secs = format!("{:.3}", *ts_ms as f64 / 1000.0);
        cmd.args([
            "-threads",
            "1",
            "-skip_frame",
            "nokey",
            "-noaccurate_seek",
            "-ss",
            &seek_secs,
            "-i",
        ])
        .arg(path);
    }

    let mut filter = String::new();
    for i in 0..n {
        filter.push_str(&format!(
            "[{i}:v]trim=end_frame=1,setpts=PTS-STARTPTS,\
             scale={tile_w}:{tile_h}:force_original_aspect_ratio=decrease:flags=fast_bilinear,\
             pad={tile_w}:{tile_h}:(ow-iw)/2:(oh-ih)/2:black[v{i}];"
        ));
    }
    for i in 0..n {
        filter.push_str(&format!("[v{i}]"));
    }
    filter.push_str(&format!("hstack=inputs={n}[out]"));

    let out = cmd
        .args([
            "-filter_complex",
            &filter,
            "-map",
            "[out]",
            "-an",
            "-sn",
            "-dn",
            "-frames:v",
            "1",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "pipe:1",
        ])
        .output()
        .ok()?;
    let expected = (tile_w as usize) * n * (tile_h as usize) * 3;
    if !out.status.success() || out.stdout.len() < expected {
        tracing::debug!(
            path = %path.display(),
            stderr = %String::from_utf8_lossy(&out.stderr).trim(),
            "filmstrip row extraction failed; falling back to per-frame decode"
        );
        return None;
    }
    let mut bytes = out.stdout;
    bytes.truncate(expected);
    Some(bytes)
}

/// Copies a `tile_w x tile_h` RGB24 tile into the atlas at grid cell `(col, row)`.
fn blit_atlas_tile(
    atlas: &mut [u8],
    atlas_w: u32,
    tile: &[u8],
    tile_w: u32,
    tile_h: u32,
    col: u32,
    row: u32,
) {
    let tile_row_bytes = (tile_w as usize) * 3;
    let atlas_row_bytes = (atlas_w as usize) * 3;
    for y in 0..(tile_h as usize) {
        let src = y * tile_row_bytes;
        let dst = ((row * tile_h) as usize + y) * atlas_row_bytes + (col as usize) * tile_row_bytes;
        if src + tile_row_bytes <= tile.len() && dst + tile_row_bytes <= atlas.len() {
            atlas[dst..dst + tile_row_bytes].copy_from_slice(&tile[src..src + tile_row_bytes]);
        }
    }
}

/// Copies tile `src_idx` from a horizontal `hstack` strip (`src_tiles * tile_w x tile_h`)
/// into the atlas at grid cell `(dst_col, dst_row)`.
#[allow(clippy::too_many_arguments)]
fn blit_strip_tile(
    atlas: &mut [u8],
    atlas_w: u32,
    strip: &[u8],
    src_tiles: usize,
    src_idx: usize,
    tile_w: u32,
    tile_h: u32,
    dst_col: u32,
    dst_row: u32,
) {
    let tile_row_bytes = (tile_w as usize) * 3;
    let strip_row_bytes = src_tiles * tile_row_bytes;
    let atlas_row_bytes = (atlas_w as usize) * 3;
    for y in 0..(tile_h as usize) {
        let src = y * strip_row_bytes + src_idx * tile_row_bytes;
        let dst = ((dst_row * tile_h) as usize + y) * atlas_row_bytes
            + (dst_col as usize) * tile_row_bytes;
        if src + tile_row_bytes <= strip.len() && dst + tile_row_bytes <= atlas.len() {
            atlas[dst..dst + tile_row_bytes].copy_from_slice(&strip[src..src + tile_row_bytes]);
        }
    }
}

/// Extracts a single `tile_w x tile_h` tile out of the atlas at `(col, row)`.
fn read_atlas_tile(
    atlas: &[u8],
    atlas_w: u32,
    tile_w: u32,
    tile_h: u32,
    col: u32,
    row: u32,
) -> Vec<u8> {
    let tile_row_bytes = (tile_w as usize) * 3;
    let atlas_row_bytes = (atlas_w as usize) * 3;
    let mut tile = Vec::with_capacity(tile_row_bytes * tile_h as usize);
    for y in 0..(tile_h as usize) {
        let src = ((row * tile_h) as usize + y) * atlas_row_bytes + (col as usize) * tile_row_bytes;
        if src + tile_row_bytes <= atlas.len() {
            tile.extend_from_slice(&atlas[src..src + tile_row_bytes]);
        }
    }
    tile
}

/// Generates (or loads from disk cache) the filmstrip atlas for a whole source video using a
/// progressive two-pass pipeline:
///
/// 1. **Pass 1 (instant preview):** decodes 12 evenly spaced keyframes across the video in one
///    lightweight FFmpeg call (`-threads 1 -skip_frame nokey`) and immediately notifies
///    `on_preview` so the timeline populates within ~0.3–1s.
/// 2. **Pass 2 (background refinement):** reuses all 12 Pass 1 tiles (zero wasted decodes) and
///    decodes the remaining frames in parallel, saving the full atlas to disk cache.
fn extract_clip_filmstrip_progressive(
    path: &Path,
    duration_ms: u64,
    is_cancelled: &(impl Fn() -> bool + Sync),
    mut on_preview: impl FnMut(SharedPixelBuffer<Rgb8Pixel>),
) -> Option<SharedPixelBuffer<Rgb8Pixel>> {
    let (tile_w, rows) = clip_filmstrip_layout(path, duration_ms);
    let tile_h = FILMSTRIP_ATLAS_TILE_H;
    let cols = FILMSTRIP_ATLAS_COLS;
    let total_w = tile_w * cols;
    let total_h = tile_h * rows;
    if let Some(cached) = load_cached_rgb_buffer(path, FILMSTRIP_CACHE_KIND, total_w, total_h) {
        return Some(cached);
    }
    if is_cancelled() {
        return None;
    }

    let count = cols * rows;
    let row_bytes = (total_w as usize) * (tile_h as usize) * 3;
    let mut atlas = vec![0_u8; row_bytes * rows as usize];

    // Very short clips (or single-keyframe streams): decode one frame and repeat it.
    if duration_ms < 800 {
        let first = extract_fast_keyframe_tile(path, 0, tile_w, tile_h)
            .or_else(|| extract_video_preview_frame_at(path, 0, tile_w, tile_h))?;
        for idx in 0..count {
            blit_atlas_tile(
                &mut atlas,
                total_w,
                first.as_bytes(),
                tile_w,
                tile_h,
                idx % cols,
                idx / cols,
            );
        }
        let buf = SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(&atlas, total_w, total_h);
        save_cached_rgb_buffer(path, FILMSTRIP_CACHE_KIND, &buf);
        return Some(buf);
    }

    let max_seek_ms = duration_ms.saturating_sub(200);
    let timestamps: Vec<u64> = (0..u64::from(count))
        .map(|k| ((2 * k + 1) * duration_ms / (2 * u64::from(count))).min(max_seek_ms))
        .collect();

    let mut any_ok = false;
    let mut filled = vec![false; count as usize];

    // Pass 1: decode 12 evenly spaced frames across the whole video in a single fast call.
    // For multi-row videos this gives an instant 1-row timeline preview; every decoded tile is
    // placed directly into its final slot in `atlas` so Pass 2 never decodes it twice.
    let pass1_indices: Vec<u32> = if rows == 1 {
        (0..cols).collect()
    } else {
        (0..cols).map(|c| c * rows + rows / 2).collect()
    };
    let pass1_ts: Vec<u64> = pass1_indices
        .iter()
        .map(|&idx| timestamps[idx as usize])
        .collect();

    if let Some(strip) = extract_filmstrip_row(path, &pass1_ts, tile_w, tile_h) {
        if rows > 1 && !is_cancelled() {
            let preview_buf =
                SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(&strip, total_w, tile_h);
            on_preview(preview_buf);
        }
        for (j, &idx) in pass1_indices.iter().enumerate() {
            blit_strip_tile(
                &mut atlas,
                total_w,
                &strip,
                cols as usize,
                j,
                tile_w,
                tile_h,
                idx % cols,
                idx / cols,
            );
            filled[idx as usize] = true;
        }
        any_ok = true;
    }

    if is_cancelled() {
        return None;
    }

    // Pass 2: decode all remaining frames in parallel batches of `cols`.
    if rows > 1 {
        let remaining: Vec<u32> = (0..count).filter(|&idx| !filled[idx as usize]).collect();
        let batches: Vec<&[u32]> = remaining.chunks(cols as usize).collect();
        let next_batch = std::sync::atomic::AtomicUsize::new(0);
        let worker_count = batches.len().min(FILMSTRIP_ROW_WORKERS);

        let decoded: Vec<(usize, Option<Vec<u8>>)> = thread::scope(|scope| {
            let handles: Vec<_> = (0..worker_count)
                .map(|_| {
                    scope.spawn(|| {
                        let mut local = Vec::new();
                        loop {
                            if is_cancelled() {
                                break;
                            }
                            let b_idx = next_batch.fetch_add(1, Ordering::Relaxed);
                            if b_idx >= batches.len() {
                                break;
                            }
                            let batch_ts: Vec<u64> = batches[b_idx]
                                .iter()
                                .map(|&idx| timestamps[idx as usize])
                                .collect();
                            local.push((
                                b_idx,
                                extract_filmstrip_row(path, &batch_ts, tile_w, tile_h),
                            ));
                        }
                        local
                    })
                })
                .collect();
            handles
                .into_iter()
                .flat_map(|h| h.join().unwrap_or_default())
                .collect()
        });

        if is_cancelled() {
            return None;
        }

        for (b_idx, bytes) in decoded {
            if let Some(strip) = bytes {
                let batch = batches[b_idx];
                for (j, &idx) in batch.iter().enumerate() {
                    blit_strip_tile(
                        &mut atlas,
                        total_w,
                        &strip,
                        batch.len(),
                        j,
                        tile_w,
                        tile_h,
                        idx % cols,
                        idx / cols,
                    );
                    filled[idx as usize] = true;
                }
                any_ok = true;
            }
        }
    }

    // Per-frame fast keyframe fallback for any batch whose multi-seek decode failed.
    for idx in 0..count {
        if filled[idx as usize] {
            continue;
        }
        if is_cancelled() {
            return None;
        }
        if let Some(tile) =
            extract_fast_keyframe_tile(path, timestamps[idx as usize], tile_w, tile_h).or_else(
                || extract_video_preview_frame_at(path, timestamps[idx as usize], tile_w, tile_h),
            )
        {
            blit_atlas_tile(
                &mut atlas,
                total_w,
                tile.as_bytes(),
                tile_w,
                tile_h,
                idx % cols,
                idx / cols,
            );
            filled[idx as usize] = true;
            any_ok = true;
        }
    }
    if !any_ok || is_cancelled() {
        return None;
    }

    // Fill any still-missing cells forward then backward with the nearest decoded frame (never black).
    let mut last_tile: Option<Vec<u8>> = None;
    for idx in 0..count {
        let (col, row) = (idx % cols, idx / cols);
        if filled[idx as usize] {
            last_tile = Some(read_atlas_tile(&atlas, total_w, tile_w, tile_h, col, row));
        } else if let Some(ref tile) = last_tile {
            blit_atlas_tile(&mut atlas, total_w, tile, tile_w, tile_h, col, row);
            filled[idx as usize] = true;
        }
    }
    let mut next_tile: Option<Vec<u8>> = None;
    for idx in (0..count).rev() {
        let (col, row) = (idx % cols, idx / cols);
        if filled[idx as usize] {
            next_tile = Some(read_atlas_tile(&atlas, total_w, tile_w, tile_h, col, row));
        } else if let Some(ref tile) = next_tile {
            blit_atlas_tile(&mut atlas, total_w, tile, tile_w, tile_h, col, row);
        }
    }

    let buf = SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(&atlas, total_w, total_h);
    save_cached_rgb_buffer(path, FILMSTRIP_CACHE_KIND, &buf);
    Some(buf)
}

fn active_pip_overlays_at(timeline: &Timeline, timeline_ms: u64) -> Vec<(i32, PathBuf, u64)> {
    let mut result = Vec::new();
    let mut ui_index: i32 = 0;
    for layer in timeline.overlay_layers_bottom_to_top().iter().rev() {
        for item in layer.items() {
            if layer.visible && timeline_ms >= item.start_ms && timeline_ms <= item.end_ms() {
                if let OverlayContent::PipVideo {
                    source_path,
                    in_ms,
                    out_ms,
                    ..
                } = &item.content
                {
                    let offset = timeline_ms
                        .saturating_sub(item.start_ms)
                        .min(out_ms.saturating_sub(*in_ms));
                    result.push((ui_index, source_path.clone(), in_ms.saturating_add(offset)));
                }
            }
            ui_index += 1;
        }
    }
    result
}

struct ActivePipStream {
    ui_index: i32,
    path: PathBuf,
    child: Child,
    stdout: ChildStdout,
    raw: Vec<u8>,
}

impl ActivePipStream {
    fn spawn(ui_index: i32, path: PathBuf, source_ms: u64) -> Option<Self> {
        let seek_secs = format!("{:.3}", source_ms as f64 / 1000.0);
        let vf = format!(
            "fps={EDITOR_PLAYBACK_FPS},\
             scale={PIP_PREVIEW_W}:{PIP_PREVIEW_H}:force_original_aspect_ratio=increase,\
             crop={PIP_PREVIEW_W}:{PIP_PREVIEW_H}"
        );
        let mut child = ffmpeg_command()
            .args(["-v", "error", "-ss", &seek_secs, "-i"])
            .arg(&path)
            .args([
                "-an", "-sn", "-dn", "-vf", &vf, "-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let stdout = child.stdout.take()?;
        let raw = vec![0_u8; (PIP_PREVIEW_W as usize) * (PIP_PREVIEW_H as usize) * 3];
        Some(Self {
            ui_index,
            path,
            child,
            stdout,
            raw,
        })
    }

    fn stop(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn build_preview_source_vf(path: &Path) -> (u32, u32, String) {
    let source_is_portrait = probe_mp4_metadata_fast(path)
        .and_then(|m| m.resolution)
        .is_some_and(|(w, h)| h > w);
    let (w, h) = if source_is_portrait {
        (EDITOR_REELS_W, EDITOR_REELS_H)
    } else {
        (EDITOR_PREVIEW_W, EDITOR_PREVIEW_H)
    };
    let vf = format!(
        "scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:black"
    );
    (w, h, vf)
}

fn run_ffmpeg_single_frame(
    path: &Path,
    seek_flag: &str,
    seek_val: &str,
    w: u32,
    h: u32,
    vf: &str,
) -> Option<SharedPixelBuffer<Rgb8Pixel>> {
    let out = ffmpeg_command()
        .args(["-v", "error", seek_flag, seek_val, "-i"])
        .arg(path)
        .args([
            "-an",
            "-sn",
            "-dn",
            "-frames:v",
            "1",
            "-sws_flags",
            "bilinear",
            "-vf",
            vf,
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
        return None;
    }
    Some(SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
        &out.stdout[..expected],
        w,
        h,
    ))
}

fn extract_video_preview_frame_with_vf(
    path: &Path,
    position_ms: u64,
    w: u32,
    h: u32,
    vf: &str,
) -> Option<SharedPixelBuffer<Rgb8Pixel>> {
    let seek_secs = format!("{:.3}", position_ms as f64 / 1000.0);
    if let Some(buf) = run_ffmpeg_single_frame(path, "-ss", &seek_secs, w, h, vf) {
        return Some(buf);
    }
    // Fallback when fast-seeking near/at EOF yields 0 frames (VFR or slightly short last packet)
    if position_ms > 0 {
        if let Some(buf) = run_ffmpeg_single_frame(path, "-sseof", "-0.25", w, h, vf) {
            return Some(buf);
        }
        if let Some(buf) = run_ffmpeg_single_frame(path, "-ss", "0.000", w, h, vf) {
            return Some(buf);
        }
    }
    tracing::warn!(
        path = %path.display(),
        position_ms,
        "failed extracting video preview frame via ffmpeg"
    );
    None
}

struct ResolvedClip {
    path: PathBuf,
    source_ms: u64,
    speed: f32,
    clip_end_ms: u64,
    crop: CropFrame,
    muted: bool,
    volume: f32,
}

fn resolve_clip_at(timeline: &Timeline, timeline_ms: u64) -> Option<ResolvedClip> {
    let placements = timeline.base_track.placements();
    let clips = timeline.base_track.clips();
    for (clip, p) in clips.iter().zip(placements.iter()) {
        if timeline_ms < p.end_ms {
            let offset_eff = timeline_ms.saturating_sub(p.start_ms);
            let source_offset = (offset_eff as f64 * f64::from(clip.speed.value())).round() as u64;
            let source_ms = clip
                .in_ms()
                .saturating_add(source_offset)
                .min(clip.out_ms());
            return Some(ResolvedClip {
                path: clip.source_path.clone(),
                source_ms,
                speed: clip.speed.value(),
                clip_end_ms: p.end_ms,
                crop: clip.crop,
                muted: clip.muted,
                volume: clip.volume.value(),
            });
        }
    }
    None
}

fn active_audio_clip_at(
    timeline: &Timeline,
    timeline_ms: u64,
) -> Option<(usize, PathBuf, u64, u64, f32)> {
    for (idx, audio) in timeline.audio_track.clips().iter().enumerate() {
        if !audio.muted && timeline_ms >= audio.start_ms && timeline_ms < audio.end_ms() {
            let offset_ms = audio
                .source_start_ms
                .saturating_add(timeline_ms.saturating_sub(audio.start_ms));
            let remaining_ms = audio.end_ms().saturating_sub(timeline_ms);
            return Some((
                idx,
                audio.source_path.clone(),
                offset_ms,
                remaining_ms,
                audio.volume.value(),
            ));
        }
    }
    None
}

fn send_latest_player_cmd(
    tx: &Sender<PlayerCmd>,
    rx_evict: &Receiver<PlayerCmd>,
    mut cmd: PlayerCmd,
) {
    loop {
        match tx.try_send(cmd) {
            Ok(()) => break,
            Err(crossbeam_channel::TrySendError::Full(returned)) => {
                cmd = returned;
                let _ = rx_evict.try_recv();
            }
            Err(crossbeam_channel::TrySendError::Disconnected(_)) => break,
        }
    }
}

fn spawn_clip_video_decoder(
    resolved: &ResolvedClip,
    remaining_ms: u64,
) -> Option<(
    std::process::Child,
    std::process::ChildStdout,
    u32,
    u32,
    bool,
)> {
    let seek_secs = format!("{:.3}", resolved.source_ms as f64 / 1000.0);
    let dur_secs = format!("{:.3}", remaining_ms.max(40) as f64 / 1000.0);
    let (frame_w, frame_h, crop_vf) = build_preview_source_vf(&resolved.path);
    let is_vertical = resolved.crop.aspect_ratio() == AspectRatio::Vertical9x16;
    let vf = format!(
        "setpts=(PTS-STARTPTS)/{:.3},fps={EDITOR_PLAYBACK_FPS},{crop_vf}",
        resolved.speed
    );

    let mut cmd = ffmpeg_command();
    cmd.args(["-v", "error", "-flags2", "fast"]);
    if resolved.speed >= 4.0 {
        // High-speed timelapse/speed-drawing preview: skip non-keyframes at the demuxer level
        // (`-discard nokey`) and decoder level so 4K/60fps sources avoid reading ~95% of disk bytes.
        cmd.args([
            "-discard",
            "nokey",
            "-skip_frame",
            "nokey",
            "-skip_loop_filter",
            "all",
        ]);
    } else if resolved.speed >= 2.0 {
        cmd.args(["-skip_frame", "bidir", "-skip_loop_filter", "all"]);
    } else {
        cmd.args(["-hwaccel", "auto"]);
    }
    let mut child = cmd
        .args(["-ss", &seek_secs, "-i"])
        .arg(&resolved.path)
        .args([
            "-an",
            "-sn",
            "-dn",
            "-t",
            &dur_secs,
            "-sws_flags",
            "bilinear",
            "-vf",
            &vf,
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "pipe:1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    Some((child, stdout, frame_w, frame_h, is_vertical))
}

fn run_editor_player(
    weak: Weak<MainWindow>,
    stop: Arc<AtomicBool>,
    playing_flag: Arc<AtomicBool>,
    playback_cursor_ms: Arc<AtomicU64>,
    playback_cursor_dirty: Arc<AtomicBool>,
    rx: Receiver<PlayerCmd>,
    power: PowerKeepAwake,
) {
    let frame_interval = Duration::from_millis(1000 / EDITOR_PLAYBACK_FPS);
    let ui_in_flight = Arc::new(AtomicBool::new(false));

    while !stop.load(Ordering::Relaxed) {
        let mut cmd = match rx.recv_timeout(Duration::from_millis(80)) {
            Ok(c) => c,
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        };

        // Coalesce rapid scrub seeks: drain queued stale seeks and only decode the latest position
        while let Ok(newer) = rx.try_recv() {
            cmd = newer;
        }

        match cmd {
            PlayerCmd::Seek {
                timeline,
                position_ms,
            } => {
                playback_cursor_ms.store(position_ms, Ordering::Release);
                let base_dur_ms = timeline.base_track.total_duration_ms();
                let seek_ms = if position_ms == base_dur_ms && base_dur_ms > 0 {
                    base_dur_ms - 1
                } else {
                    position_ms
                };
                if let Some(resolved) = resolve_clip_at(&timeline, seek_ms) {
                    let (w, h, vf) = build_preview_source_vf(&resolved.path);
                    let is_vertical = resolved.crop.aspect_ratio() == AspectRatio::Vertical9x16;
                    let clip_zoom = resolved.crop.zoom();
                    let clip_pan_x = resolved.crop.pan_x();
                    let clip_pan_y = resolved.crop.pan_y();
                    let clip_rot = resolved.crop.rotation_deg();
                    if let Some(buf) = extract_video_preview_frame_with_vf(
                        &resolved.path,
                        resolved.source_ms,
                        w,
                        h,
                        &vf,
                    ) {
                        let weak_ui = weak.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(win) = weak_ui.upgrade() {
                                win.set_editor_aspect_vertical(is_vertical);
                                win.set_clip_zoom_value(clip_zoom);
                                win.set_clip_pan_x(clip_pan_x);
                                win.set_clip_pan_y(clip_pan_y);
                                win.set_clip_rotation_deg(clip_rot);
                                win.set_editor_frame(Image::from_rgb8(buf));
                                win.set_has_editor_frame(true);
                                win.set_editor_past_video(false);
                            }
                        });
                    }
                } else {
                    let past_video = !timeline.base_track.is_empty();
                    let weak_ui = weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(win) = weak_ui.upgrade() {
                            win.set_has_editor_frame(false);
                            win.set_editor_past_video(past_video);
                        }
                    });
                }
                for (ui_index, pip_path, pip_source_ms) in
                    active_pip_overlays_at(&timeline, position_ms)
                {
                    if let Some(pip_buf) = extract_video_preview_frame_at(
                        &pip_path,
                        pip_source_ms,
                        PIP_PREVIEW_W,
                        PIP_PREVIEW_H,
                    ) {
                        let weak_ui = weak.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(win) = weak_ui.upgrade() {
                                let img = Image::from_rgb8(pip_buf);
                                register_pip_frame(pip_path, img.clone());
                                update_pip_viewport_frame(&win, ui_index, img);
                            }
                        });
                    }
                }
            }
            PlayerCmd::Play { timeline, start_ms } => {
                if !playing_flag.load(Ordering::Acquire) {
                    let weak_ui = weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(win) = weak_ui.upgrade() {
                            win.set_is_playing(false);
                        }
                    });
                    continue;
                }

                let total_ms = timeline.total_duration_ms();
                if total_ms == 0 {
                    playing_flag.store(false, Ordering::Release);
                    continue;
                }
                let _keep_awake = power.acquire_display("playback");

                let mut cursor_ms = if start_ms >= total_ms { 0 } else { start_ms };
                playback_cursor_ms.store(cursor_ms, Ordering::Release);
                playback_cursor_dirty.store(true, Ordering::Release);
                {
                    let weak_ui = weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(win) = weak_ui.upgrade() {
                            win.set_is_playing(true);
                        }
                    });
                }

                let mut interrupted_by_cmd = false;
                let mut active_pips: std::collections::HashMap<i32, ActivePipStream> =
                    std::collections::HashMap::new();
                let mut active_vo_audio: Option<(usize, ActiveAudioPlayer)> = None;
                let mut preloaded_next: Option<(
                    u64,
                    std::process::Child,
                    std::process::ChildStdout,
                    u32,
                    u32,
                    bool,
                )> = None;

                while !stop.load(Ordering::Relaxed)
                    && playing_flag.load(Ordering::Acquire)
                    && cursor_ms < total_ms
                {
                    if !rx.is_empty() {
                        interrupted_by_cmd = true;
                        break;
                    }

                    let Some(resolved) = resolve_clip_at(&timeline, cursor_ms) else {
                        // Past end of base video: keep playing audio / overlays over a black preview canvas
                        let black_start_cursor = cursor_ms;
                        let black_started = Instant::now();
                        let mut black_frame_index: u64 = 0;
                        let past_video = !timeline.base_track.is_empty();

                        while !stop.load(Ordering::Relaxed)
                            && playing_flag.load(Ordering::Acquire)
                            && cursor_ms < total_ms
                        {
                            if !rx.is_empty() {
                                interrupted_by_cmd = true;
                                break;
                            }

                            let frame_pts_ms = (black_frame_index * 1_000) / EDITOR_PLAYBACK_FPS;
                            black_frame_index += 1;
                            cursor_ms = black_start_cursor
                                .saturating_add(frame_pts_ms)
                                .min(total_ms);
                            playback_cursor_ms.store(cursor_ms, Ordering::Release);
                            playback_cursor_dirty.store(true, Ordering::Release);

                            // Keep voiceover / audio track synchronized past video end
                            match active_audio_clip_at(&timeline, cursor_ms) {
                                Some((audio_idx, audio_path, offset_ms, rem_ms, vol)) => {
                                    let needs_spawn = active_vo_audio
                                        .as_ref()
                                        .is_none_or(|(idx, _)| *idx != audio_idx);
                                    if needs_spawn {
                                        if let Some((_, old)) = active_vo_audio.take() {
                                            old.stop();
                                        }
                                        if let Some(player) = ActiveAudioPlayer::spawn(
                                            &audio_path,
                                            offset_ms,
                                            rem_ms,
                                            1.0,
                                            vol,
                                        ) {
                                            active_vo_audio = Some((audio_idx, player));
                                        }
                                    }
                                }
                                None => {
                                    if let Some((_, old)) = active_vo_audio.take() {
                                        old.stop();
                                    }
                                }
                            }

                            // Keep PiP overlays synchronized past video end
                            let desired_pips = active_pip_overlays_at(&timeline, cursor_ms);
                            let desired_ids: Vec<i32> =
                                desired_pips.iter().map(|(id, _, _)| *id).collect();
                            let stale_ids: Vec<i32> = active_pips
                                .keys()
                                .copied()
                                .filter(|id| !desired_ids.contains(id))
                                .collect();
                            for id in stale_ids {
                                if let Some(old) = active_pips.remove(&id) {
                                    old.stop();
                                }
                            }
                            let mut pip_frame_updates: Vec<(
                                i32,
                                PathBuf,
                                SharedPixelBuffer<Rgb8Pixel>,
                            )> = Vec::new();
                            for (ui_idx, pip_path, pip_src_ms) in desired_pips {
                                if let std::collections::hash_map::Entry::Vacant(slot) =
                                    active_pips.entry(ui_idx)
                                {
                                    if let Some(stream) =
                                        ActivePipStream::spawn(ui_idx, pip_path.clone(), pip_src_ms)
                                    {
                                        slot.insert(stream);
                                    }
                                }
                                if let Some(pip) = active_pips.get_mut(&ui_idx) {
                                    if pip.stdout.read_exact(&mut pip.raw).is_ok() {
                                        pip_frame_updates.push((
                                            pip.ui_index,
                                            pip.path.clone(),
                                            SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
                                                &pip.raw,
                                                PIP_PREVIEW_W,
                                                PIP_PREVIEW_H,
                                            ),
                                        ));
                                    }
                                }
                            }

                            if !ui_in_flight.swap(true, Ordering::AcqRel) {
                                let (display_ms, _) = timeline.ruler_scale_ms();
                                let frac = (cursor_ms as f64 / display_ms.max(1) as f64) as f32;
                                let tc = TimecodeMs::new(cursor_ms).format_smpte(30);
                                let weak_ui = weak.clone();
                                let done = Arc::clone(&ui_in_flight);
                                let _ = slint::invoke_from_event_loop(move || {
                                    if let Some(win) = weak_ui.upgrade() {
                                        win.set_has_editor_frame(false);
                                        win.set_editor_past_video(past_video);
                                        win.set_playhead_fraction(frac);
                                        win.set_timecode(SharedString::from(tc));
                                        for (pip_idx, pip_path, pip_buf) in pip_frame_updates {
                                            let img = Image::from_rgb8(pip_buf);
                                            register_pip_frame(pip_path, img.clone());
                                            update_pip_viewport_frame(&win, pip_idx, img);
                                        }
                                    }
                                    done.store(false, Ordering::Release);
                                });
                            }

                            if cursor_ms >= total_ms {
                                break;
                            }

                            let next_pts_ms = (black_frame_index * 1_000) / EDITOR_PLAYBACK_FPS;
                            let now_elapsed = black_started.elapsed().as_millis() as u64;
                            if next_pts_ms > now_elapsed {
                                thread::sleep(Duration::from_millis(
                                    (next_pts_ms - now_elapsed)
                                        .min(frame_interval.as_millis() as u64),
                                ));
                            }
                        }
                        break;
                    };

                    let remaining_ms = resolved.clip_end_ms.saturating_sub(cursor_ms);
                    let (mut child, mut stdout, frame_w, frame_h, is_vertical) =
                        if let Some((pre_cursor, pre_child, pre_stdout, pw, ph, pvert)) =
                            preloaded_next.take()
                        {
                            if pre_cursor == cursor_ms {
                                (pre_child, pre_stdout, pw, ph, pvert)
                            } else {
                                let mut old_child = pre_child;
                                let _ = old_child.kill();
                                let _ = old_child.wait();
                                let Some(spawned) =
                                    spawn_clip_video_decoder(&resolved, remaining_ms)
                                else {
                                    tracing::error!("failed to spawn ffmpeg for editor playback");
                                    break;
                                };
                                spawned
                            }
                        } else {
                            let Some(spawned) = spawn_clip_video_decoder(&resolved, remaining_ms)
                            else {
                                tracing::error!("failed to spawn ffmpeg for editor playback");
                                break;
                            };
                            spawned
                        };

                    let frame_bytes = (frame_w as usize) * (frame_h as usize) * 3;
                    let mut raw = vec![0_u8; frame_bytes];
                    let clip_start_cursor = cursor_ms;
                    let mut base_audio: Option<ActiveAudioPlayer> = None;
                    let mut clip_started_at: Option<Instant> = None;
                    let mut last_presented_at = Instant::now();
                    let mut frame_index: u64 = 0;

                    while !stop.load(Ordering::Relaxed) && playing_flag.load(Ordering::Acquire) {
                        if !rx.is_empty() {
                            interrupted_by_cmd = true;
                            break;
                        }

                        if stdout.read_exact(&mut raw).is_err() {
                            break;
                        }

                        if !rx.is_empty() {
                            interrupted_by_cmd = true;
                            break;
                        }

                        // Start wall-clock & synchronized audio on the FIRST decoded frame so 4K
                        // cold-start latency never desynchronizes audio from video.
                        let started = *clip_started_at.get_or_insert_with(|| {
                            if !resolved.muted {
                                base_audio = ActiveAudioPlayer::spawn(
                                    &resolved.path,
                                    resolved.source_ms,
                                    remaining_ms,
                                    resolved.speed,
                                    resolved.volume,
                                );
                            }
                            Instant::now()
                        });

                        let frame_pts_ms = (frame_index * 1_000) / EDITOR_PLAYBACK_FPS;
                        frame_index += 1;
                        let elapsed_ms = started.elapsed().as_millis() as u64;

                        // Pre-warm the next clip's FFmpeg decoder ~3.0s before this clip ends
                        // (so short 1–3s auto-edited takes immediately pre-load the next cut
                        // without inter-clip stutter).
                        if preloaded_next.is_none()
                            && resolved.clip_end_ms < total_ms
                            && remaining_ms.saturating_sub(elapsed_ms) <= 3_000
                        {
                            if let Some(next_resolved) =
                                resolve_clip_at(&timeline, resolved.clip_end_ms)
                            {
                                let next_rem = next_resolved
                                    .clip_end_ms
                                    .saturating_sub(resolved.clip_end_ms);
                                if let Some((nc, ns, nw, nh, nv)) =
                                    spawn_clip_video_decoder(&next_resolved, next_rem)
                                {
                                    preloaded_next =
                                        Some((resolved.clip_end_ms, nc, ns, nw, nh, nv));
                                }
                            }
                        }

                        // Drop UI presentation for frames that fell behind real-time (e.g. heavy 4K
                        // or high-speed timelapse), but always present at least every ~85ms (~12fps)
                        // so heavy clips never freeze visually or stall the playhead.
                        if frame_pts_ms.saturating_add(90) < elapsed_ms
                            && last_presented_at.elapsed() < Duration::from_millis(85)
                        {
                            continue;
                        }
                        last_presented_at = Instant::now();

                        cursor_ms = clip_start_cursor
                            .saturating_add(frame_pts_ms)
                            .min(resolved.clip_end_ms);
                        playback_cursor_ms.store(cursor_ms, Ordering::Release);
                        playback_cursor_dirty.store(true, Ordering::Release);

                        // Synchronize dedicated voiceover / audio track playback (RF08, RF10)
                        match active_audio_clip_at(&timeline, cursor_ms) {
                            Some((audio_idx, audio_path, offset_ms, rem_ms, vol)) => {
                                let needs_spawn = active_vo_audio
                                    .as_ref()
                                    .is_none_or(|(idx, _)| *idx != audio_idx);
                                if needs_spawn {
                                    if let Some((_, old)) = active_vo_audio.take() {
                                        old.stop();
                                    }
                                    if let Some(player) = ActiveAudioPlayer::spawn(
                                        &audio_path,
                                        offset_ms,
                                        rem_ms,
                                        1.0,
                                        vol,
                                    ) {
                                        active_vo_audio = Some((audio_idx, player));
                                    }
                                }
                            }
                            None => {
                                if let Some((_, old)) = active_vo_audio.take() {
                                    old.stop();
                                }
                            }
                        }

                        // Synchronize ALL visible PiP video streams active at cursor_ms simultaneously
                        let desired_pips = active_pip_overlays_at(&timeline, cursor_ms);
                        let desired_ids: std::collections::HashSet<i32> =
                            desired_pips.iter().map(|(id, _, _)| *id).collect();
                        let stale_ids: Vec<i32> = active_pips
                            .keys()
                            .copied()
                            .filter(|id| !desired_ids.contains(id))
                            .collect();
                        for stale_id in stale_ids {
                            if let Some(old) = active_pips.remove(&stale_id) {
                                old.stop();
                            }
                        }

                        let mut pip_frame_updates: Vec<(
                            i32,
                            PathBuf,
                            SharedPixelBuffer<Rgb8Pixel>,
                        )> = Vec::new();
                        for (ui_idx, pip_path, pip_src_ms) in desired_pips {
                            let needs_spawn =
                                active_pips.get(&ui_idx).is_none_or(|p| p.path != pip_path);
                            if needs_spawn {
                                if let Some(old) = active_pips.remove(&ui_idx) {
                                    old.stop();
                                }
                                if let Some(stream) =
                                    ActivePipStream::spawn(ui_idx, pip_path.clone(), pip_src_ms)
                                {
                                    active_pips.insert(ui_idx, stream);
                                }
                            }
                            if let Some(pip) = active_pips.get_mut(&ui_idx) {
                                if pip.stdout.read_exact(&mut pip.raw).is_ok() {
                                    pip_frame_updates.push((
                                        pip.ui_index,
                                        pip.path.clone(),
                                        SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
                                            &pip.raw,
                                            PIP_PREVIEW_W,
                                            PIP_PREVIEW_H,
                                        ),
                                    ));
                                }
                            }
                        }

                        if !ui_in_flight.swap(true, Ordering::AcqRel) {
                            let buf = SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
                                &raw, frame_w, frame_h,
                            );
                            let (display_ms, _) = timeline.ruler_scale_ms();
                            let frac = (cursor_ms as f64 / display_ms.max(1) as f64) as f32;
                            let tc = TimecodeMs::new(cursor_ms).format_smpte(30);
                            let clip_zoom = resolved.crop.zoom();
                            let clip_pan_x = resolved.crop.pan_x();
                            let clip_pan_y = resolved.crop.pan_y();
                            let clip_rot = resolved.crop.rotation_deg();
                            let weak_ui = weak.clone();
                            let done = Arc::clone(&ui_in_flight);
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(win) = weak_ui.upgrade() {
                                    win.set_editor_aspect_vertical(is_vertical);
                                    win.set_clip_zoom_value(clip_zoom);
                                    win.set_clip_pan_x(clip_pan_x);
                                    win.set_clip_pan_y(clip_pan_y);
                                    win.set_clip_rotation_deg(clip_rot);
                                    win.set_editor_frame(Image::from_rgb8(buf));
                                    win.set_has_editor_frame(true);
                                    win.set_editor_past_video(false);
                                    win.set_playhead_fraction(frac);
                                    win.set_timecode(SharedString::from(tc));
                                    for (pip_idx, pip_path, pip_buf) in pip_frame_updates {
                                        let img = Image::from_rgb8(pip_buf);
                                        register_pip_frame(pip_path, img.clone());
                                        update_pip_viewport_frame(&win, pip_idx, img);
                                    }
                                }
                                done.store(false, Ordering::Release);
                            });
                        }

                        if !rx.is_empty() {
                            interrupted_by_cmd = true;
                            break;
                        }

                        let next_pts_ms = (frame_index * 1_000) / EDITOR_PLAYBACK_FPS;
                        let now_elapsed = started.elapsed().as_millis() as u64;
                        if next_pts_ms > now_elapsed {
                            thread::sleep(Duration::from_millis(
                                (next_pts_ms - now_elapsed).min(frame_interval.as_millis() as u64),
                            ));
                        }
                    }

                    if let Some(audio) = base_audio {
                        audio.stop();
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    if interrupted_by_cmd
                        || !playing_flag.load(Ordering::Acquire)
                        || stop.load(Ordering::Relaxed)
                    {
                        break;
                    }
                    cursor_ms = resolved.clip_end_ms;
                    playback_cursor_ms.store(cursor_ms, Ordering::Release);
                    playback_cursor_dirty.store(true, Ordering::Release);
                }

                if let Some((_, mut pre_child, _, _, _, _)) = preloaded_next.take() {
                    let _ = pre_child.kill();
                    let _ = pre_child.wait();
                }
                if let Some((_, old)) = active_vo_audio.take() {
                    old.stop();
                }
                for (_, old) in active_pips.drain() {
                    old.stop();
                }

                if !interrupted_by_cmd || !playing_flag.load(Ordering::Acquire) {
                    playing_flag.store(false, Ordering::Release);
                    let reached_past_video = !interrupted_by_cmd
                        && cursor_ms >= timeline.base_track.total_duration_ms()
                        && !timeline.base_track.is_empty();
                    let (display_ms, _) = timeline.ruler_scale_ms();
                    let final_frac = (cursor_ms as f64 / display_ms.max(1) as f64) as f32;
                    let final_tc = TimecodeMs::new(cursor_ms).format_smpte(30);
                    let weak_ui = weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(win) = weak_ui.upgrade() {
                            win.set_is_playing(false);
                            if reached_past_video {
                                win.set_has_editor_frame(false);
                                win.set_editor_past_video(true);
                                win.set_playhead_fraction(final_frac);
                                win.set_timecode(SharedString::from(final_tc));
                            }
                        }
                    });
                }
            }
        }
    }
}

fn finalize_take_into_project(
    recorder: &mut FfmpegRecorder,
    take_started_at: &mut Option<Instant>,
    ui_tx: &Sender<BackendUiEvent>,
) {
    if !recorder.is_recording() {
        return;
    }
    // Swap out the active recorder immediately and finalize in a background thread so
    // motion detection and subsequent takes are NEVER blocked by FFmpeg mux/faststart/filmstrip.
    let mut finished_recorder = std::mem::take(recorder);
    let started = take_started_at.take();
    let ui_tx = ui_tx.clone();
    let _ = thread::Builder::new()
        .name("nitiscut-take-finalizer".to_owned())
        .spawn(move || match finished_recorder.finish() {
            Ok(path) => {
                let dur = probe_video_duration_ms(&path)
                    .or_else(|| started.map(|t| (t.elapsed().as_millis() as u64).max(500)))
                    .unwrap_or(1_000);
                tracing::info!(
                    target: "nitiscut::capture",
                    path = %path.display(),
                    duration_ms = dur,
                    "recorded take finalized and saved"
                );
                let _ = ui_tx.try_send(BackendUiEvent::TakeRecorded {
                    output_path: path.clone(),
                    duration_ms: dur,
                    filmstrip: None,
                });
                let never_cancel = || false;
                let tx_preview = ui_tx.clone();
                let path_preview = path.clone();
                if let Some(filmstrip) =
                    extract_clip_filmstrip_progressive(&path, dur, &never_cancel, move |preview| {
                        let _ = tx_preview.try_send(BackendUiEvent::ClipFilmstripReady {
                            path: path_preview.clone(),
                            filmstrip: preview,
                        });
                    })
                {
                    let _ = ui_tx.try_send(BackendUiEvent::ClipFilmstripReady { path, filmstrip });
                }
            }
            Err(err) => {
                let msg = err.to_string();
                if msg.contains("no frames") {
                    tracing::debug!(target: "nitiscut::capture", error = %err, "take finalized with no frames");
                } else {
                    tracing::error!(target: "nitiscut::capture", error = %err, "failed finalizing recorded take");
                    let _ = ui_tx.try_send(BackendUiEvent::RecordingNotice {
                        message: format!("Falha ao salvar take: {msg}"),
                        is_ok: false,
                    });
                }
            }
        });
}

#[allow(clippy::too_many_arguments)]
fn run_capture_orchestrator(
    weak: Weak<MainWindow>,
    stop: Arc<AtomicBool>,
    fanout: FrameFanOut,
    cmd_rx: Receiver<RecordCommand>,
    motion_rx: Receiver<nitiscut_domain::VideoFrame>,
    recorder_rx: Receiver<nitiscut_domain::VideoFrame>,
    ui_tx: Sender<BackendUiEvent>,
    power: PowerKeepAwake,
) {
    let mut video_source = NokhwaVideoSource::new(0, fanout);
    let (mut audio_source, audio_rx) = CpalAudioSource::new(true);
    let audio_level_handle = audio_source.level_handle();
    let mut camera_devices: Vec<String> = Vec::new();
    let mut mic_devices: Vec<String> = Vec::new();
    let mut hw_warmed_up = false;
    let mut discovered_profiles: Vec<CaptureProfile> = Vec::new();
    let mut active_profile = CaptureProfile::fhd_1080p_30();
    let mut camera_active = false;

    let mut active_project: Option<ProjectWorkspace> = None;
    let mut next_take_index: usize = 1;

    let mut detector = match MotionDetector::new(MotionConfig::default()) {
        Ok(d) => d,
        Err(err) => {
            tracing::error!(target: "nitiscut::capture", error = %err, "failed to initialize motion detector");
            return;
        }
    };
    let mut recorder = FfmpegRecorder::default();
    let mut recording_armed = false;
    let mut recording_keep_awake: Option<KeepAwakeGuard> = None;
    let mut motion_auto_cut = true;
    let mut take_started_at: Option<Instant> = None;
    let mut last_frame_dims: Option<(u32, u32)> = None;
    // Buffers frames received during PostRoll so we ONLY write them if motion resumes;
    // capped by total bytes (~384 MB) so 4K60 never balloons RAM.
    const MAX_POST_ROLL_BYTES: usize = 384 * 1024 * 1024;
    let mut post_roll_buffer: Vec<nitiscut_domain::VideoFrame> = Vec::new();
    let mut post_roll_bytes: usize = 0;

    let allocate_take_path =
        |proj: &Option<ProjectWorkspace>, idx: &mut usize| -> Option<PathBuf> {
            let ws = proj.as_ref()?;
            let _ = ensure_project_dirs(ws);
            while ws.take_path(*idx).exists() {
                *idx += 1;
            }
            let path = ws.take_path(*idx);
            *idx += 1;
            Some(path)
        };

    while !stop.load(Ordering::Relaxed) {
        select! {
            recv(cmd_rx) -> msg => {
                let Ok(cmd) = msg else { break };
                match cmd {
                    RecordCommand::SetCameraActive(enable) => {
                        if enable && !camera_active {
                            if !hw_warmed_up {
                                hw_warmed_up = true;
                                warm_up_hardware_encoder();
                            }
                            if camera_devices.is_empty() {
                                camera_devices = list_camera_devices();
                                mic_devices = list_audio_input_devices();
                                let cams = camera_devices.clone();
                                let mics = mic_devices.clone();
                                let weak_ui = weak.clone();
                                let _ = slint::invoke_from_event_loop(move || {
                                    if let Some(win) = weak_ui.upgrade() {
                                        let cam_items: Vec<SharedString> =
                                            cams.into_iter().map(SharedString::from).collect();
                                        let mic_items: Vec<SharedString> =
                                            mics.into_iter().map(SharedString::from).collect();
                                        win.set_camera_devices(ModelRc::new(VecModel::from(cam_items)));
                                        win.set_mic_devices(ModelRc::new(VecModel::from(mic_items)));
                                    }
                                });
                            }

                            // Discover real hardware resolutions & FPS on first camera activation
                            if discovered_profiles.is_empty() {
                                match video_source.list_profiles() {
                                    Ok(profiles) if !profiles.is_empty() => {
                                        // Pick highest resolution profile with >= 30fps (e.g. 4K@30fps)
                                        let selected_idx = profiles
                                            .iter()
                                            .position(|p| p.fps() >= 30)
                                            .unwrap_or(0);
                                        active_profile = profiles[selected_idx];
                                        discovered_profiles = profiles.clone();
                                        let _ = ui_tx.try_send(
                                            BackendUiEvent::CameraProfilesDiscovered {
                                                profiles,
                                                selected_index: selected_idx,
                                            },
                                        );
                                    }
                                    Ok(_) => {}
                                    Err(err) => {
                                        tracing::warn!(target: "nitiscut::capture", error = %err, "could not query camera profiles");
                                    }
                                }
                            }

                            camera_active = true;
                            tracing::info!(
                                target: "nitiscut::capture",
                                profile = ?active_profile,
                                cameras_found = camera_devices.len(),
                                mics_found = mic_devices.len(),
                                "activating camera and microphone"
                            );
                            if let Err(err) = video_source.start(active_profile) {
                                tracing::warn!(target: "nitiscut::capture", error = %err, "could not start camera on Record mode entry");
                                let _ = ui_tx.try_send(BackendUiEvent::RecordingNotice {
                                    message: format!("Erro na câmera: {err}"),
                                    is_ok: false,
                                });
                            }
                            if let Err(err) = audio_source.start() {
                                tracing::warn!(target: "nitiscut::capture", error = %err, "could not start microphone on Record mode entry");
                                let _ = ui_tx.try_send(BackendUiEvent::RecordingNotice {
                                    message: format!("Erro no microfone: {err}"),
                                    is_ok: false,
                                });
                            }
                        } else if !enable && camera_active {
                            // Stop any active recording cleanly before turning hardware OFF
                            if recording_armed {
                                recording_armed = false;
                                recording_keep_awake.take();
                                post_roll_buffer.clear();
                                post_roll_bytes = 0;
                                finalize_take_into_project(&mut recorder, &mut take_started_at, &ui_tx);
                            }
                            camera_active = false;
                            let _ = video_source.stop();
                            let _ = audio_source.stop();
                            last_frame_dims = None;
                            let weak_ui = weak.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(win) = weak_ui.upgrade() {
                                    win.set_has_camera_frame(false);
                                    win.set_is_recording(false);
                                    win.set_motion_level(0.0);
                                }
                            });
                            tracing::info!(target: "nitiscut::capture", "camera & microphone powered OFF to save memory");
                        }
                    }
                    RecordCommand::SetActiveProject(ws) => {
                        next_take_index = list_project_takes(&ws).len() + 1;
                        active_project = Some(ws);
                    }
                    RecordCommand::ToggleRecording => {
                        if recording_armed {
                            // User explicitly stopped the recording session — drop static post-roll tail & stay in Record mode!
                            recording_armed = false;
                            recording_keep_awake.take();
                            post_roll_buffer.clear();
                            if recorder.is_recording() {
                                finalize_take_into_project(&mut recorder, &mut take_started_at, &ui_tx);
                            } else {
                                let _ = ui_tx.try_send(BackendUiEvent::RecordingNotice {
                                    message: "Nenhum movimento detectado (nada salvo)".to_owned(),
                                    is_ok: false,
                                });
                            }
                            tracing::info!(target: "nitiscut::capture", "recording session stopped by user; staying in Record mode");
                        } else {
                            let Some(ws) = active_project.as_ref() else {
                                let _ = ui_tx.try_send(BackendUiEvent::RecordingNotice {
                                    message: "Abra ou crie um projeto antes de gravar".to_owned(),
                                    is_ok: false,
                                });
                                continue;
                            };
                            let _ = ensure_project_dirs(ws);
                            recording_armed = true;
                            recording_keep_awake.replace(power.acquire_display("recording"));
                            post_roll_buffer.clear();
                            detector.reset();
                            if !motion_auto_cut {
                                // Manual continuous mode: start take immediately
                                let rec_profile = last_frame_dims
                                    .and_then(|(w, h)| CaptureProfile::new(w, h, active_profile.fps()).ok())
                                    .unwrap_or(active_profile);
                                if let Some(path) = allocate_take_path(&active_project, &mut next_take_index) {
                                    if let Err(err) = recorder.start_recording(&path, rec_profile, audio_source.is_enabled()) {
                                        tracing::error!(target: "nitiscut::capture", error = %err, "failed starting manual recording take");
                                        recording_armed = false;
                                        recording_keep_awake.take();
                                        let weak_ui = weak.clone();
                                        let _ = slint::invoke_from_event_loop(move || {
                                            if let Some(win) = weak_ui.upgrade() {
                                                win.set_is_recording(false);
                                                win.set_status_kind(0);
                                                win.set_status_label(SharedString::from("STANDBY"));
                                            }
                                        });
                                        let _ = ui_tx.try_send(BackendUiEvent::RecordingNotice {
                                            message: format!("Erro ao gravar: {err}"),
                                            is_ok: false,
                                        });
                                    } else {
                                        tracing::info!(
                                            target: "nitiscut::capture",
                                            path = %path.display(),
                                            profile = ?rec_profile,
                                            mic_enabled = audio_source.is_enabled(),
                                            "manual recording take started"
                                        );
                                        take_started_at = Some(Instant::now());
                                    }
                                }
                            } else {
                                tracing::info!(target: "nitiscut::capture", "motion auto-cut armed: waiting for motion to record takes");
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
                        let (label, detail) = RecordViewModel::format_profile_item(profile);
                        let badge = format!("{label} ({detail})");
                        let weak_ui = weak.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(win) = weak_ui.upgrade() {
                                win.set_profile_badge(SharedString::from(badge));
                            }
                        });
                        if camera_active {
                            let _ = video_source.stop();
                            last_frame_dims = None;
                            if let Err(err) = video_source.start(profile) {
                                tracing::warn!(target: "nitiscut::capture", error = %err, ?profile, "could not switch camera profile");
                            }
                        }
                    }
                    RecordCommand::SelectProfileIndex(idx) => {
                        if let Some(&profile) = discovered_profiles.get(idx) {
                            active_profile = profile;
                            let (label, detail) = RecordViewModel::format_profile_item(profile);
                            let badge = format!("{label} ({detail})");
                            let weak_ui = weak.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(win) = weak_ui.upgrade() {
                                    win.set_selected_profile_index(idx as i32);
                                    win.set_profile_badge(SharedString::from(badge));
                                }
                            });
                            if camera_active {
                                let _ = video_source.stop();
                                last_frame_dims = None;
                                if let Err(err) = video_source.start(profile) {
                                    tracing::warn!(target: "nitiscut::capture", error = %err, ?profile, "could not switch camera profile");
                                }
                            }
                        }
                    }
                    RecordCommand::SelectCameraDevice(idx) => {
                        let was_active = camera_active;
                        if was_active {
                            let _ = video_source.stop();
                            last_frame_dims = None;
                        }
                        video_source.set_camera_index(idx as u32);
                        discovered_profiles.clear();
                        if let Ok(profiles) = video_source.list_profiles() {
                            if !profiles.is_empty() {
                                let selected_idx =
                                    profiles.iter().position(|p| p.fps() >= 30).unwrap_or(0);
                                active_profile = profiles[selected_idx];
                                discovered_profiles = profiles.clone();
                                let _ = ui_tx.try_send(BackendUiEvent::CameraProfilesDiscovered {
                                    profiles,
                                    selected_index: selected_idx,
                                });
                            }
                        }
                        if was_active {
                            if let Err(err) = video_source.start(active_profile) {
                                tracing::warn!(target: "nitiscut::capture", error = %err, idx, "could not switch camera device");
                                let _ = ui_tx.try_send(BackendUiEvent::RecordingNotice {
                                    message: format!("Erro ao trocar câmera: {err}"),
                                    is_ok: false,
                                });
                            }
                        }
                    }
                    RecordCommand::SelectMicDevice(idx) => {
                        let chosen = mic_devices.get(idx).cloned();
                        audio_source.set_device_name(chosen);
                        if camera_active {
                            let _ = audio_source.stop();
                            if let Err(err) = audio_source.start() {
                                tracing::warn!(target: "nitiscut::capture", error = %err, idx, "could not switch mic device");
                                let _ = ui_tx.try_send(BackendUiEvent::RecordingNotice {
                                    message: format!("Erro ao trocar microfone: {err}"),
                                    is_ok: false,
                                });
                            }
                        }
                    }
                    RecordCommand::UpdateMotionConfig(cfg) => {
                        let _ = detector.update_config(cfg);
                    }
                }
            }
            recv(motion_rx) -> msg => {
                if let Ok(frame) = msg {
                    if !camera_active {
                        continue;
                    }
                    let prev_state = detector.state();
                    if let Ok(outcome) = detector.analyze(&frame) {
                        if recording_armed && motion_auto_cut {
                            // Transition Standby -> Recording: open a new take in project/takes/ & flush pre-roll
                            if outcome.should_flush_pre_roll && !recorder.is_recording() {
                                post_roll_buffer.clear();
                                let rec_profile = last_frame_dims
                                    .and_then(|(w, h)| CaptureProfile::new(w, h, active_profile.fps()).ok())
                                    .unwrap_or(active_profile);
                                if let Some(path) = allocate_take_path(&active_project, &mut next_take_index) {
                                    if let Err(err) = recorder.start_recording(&path, rec_profile, audio_source.is_enabled()) {
                                        tracing::error!(target: "nitiscut::capture", error = %err, "failed starting motion-triggered take");
                                        let _ = ui_tx.try_send(BackendUiEvent::RecordingNotice {
                                            message: format!("Erro ao gravar: {err}"),
                                            is_ok: false,
                                        });
                                    } else {
                                        tracing::info!(
                                            target: "nitiscut::capture",
                                            path = %path.display(),
                                            profile = ?rec_profile,
                                            mic_enabled = audio_source.is_enabled(),
                                            "motion-triggered take started"
                                        );
                                        take_started_at = Some(Instant::now());
                                        for pre_frame in detector.drain_pre_roll() {
                                            let _ = recorder.push_video_frame(&pre_frame);
                                        }
                                    }
                                }
                            }
                            // Transition PostRoll -> Recording: motion resumed within grace window, flush buffered bridge frames
                            if prev_state == MotionState::PostRoll
                                && outcome.state == MotionState::Recording
                                && recorder.is_recording()
                            {
                                for buffered in post_roll_buffer.drain(..) {
                                    let _ = recorder.push_video_frame(&buffered);
                                }
                            }
                            // Transition PostRoll/Recording -> Standby: discard static PostRoll tail and finalize clean cut!
                            if prev_state != MotionState::Standby
                                && outcome.state == MotionState::Standby
                                && recorder.is_recording()
                            {
                                post_roll_buffer.clear();
                                finalize_take_into_project(&mut recorder, &mut take_started_at, &ui_tx);
                            }
                        }

                        let weak_ui = weak.clone();
                        let score = outcome.motion_score;
                        let vu = f32::from_bits(audio_level_handle.load(Ordering::Relaxed));
                        let state = outcome.state;
                        let armed = recording_armed;
                        let auto = motion_auto_cut;
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(win) = weak_ui.upgrade() {
                                win.set_motion_level(score);
                                win.set_audio_level(vu);
                                if armed {
                                    let (kind, label) = if !auto {
                                        (1, "REC")
                                    } else {
                                        match state {
                                            MotionState::Standby => (0, "AGUARDANDO"),
                                            MotionState::Recording => (1, "REC"),
                                            MotionState::PostRoll => (0, "CORTANDO..."),
                                        }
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
                    if !camera_active {
                        continue;
                    }
                    last_frame_dims = Some((frame.width, frame.height));
                    if recording_armed && recorder.is_recording() {
                        let mut write_failed: Option<String> = None;
                        if !motion_auto_cut {
                            if let Err(err) = recorder.push_video_frame(&frame) {
                                write_failed = Some(err.to_string());
                            }
                        } else {
                            match detector.state() {
                                MotionState::Recording => {
                                    if !post_roll_buffer.is_empty() {
                                        for buffered in post_roll_buffer.drain(..) {
                                            if let Err(err) = recorder.push_video_frame(&buffered) {
                                                write_failed = Some(err.to_string());
                                                break;
                                            }
                                        }
                                        post_roll_bytes = 0;
                                    }
                                    if write_failed.is_none() {
                                        if let Err(err) = recorder.push_video_frame(&frame) {
                                            write_failed = Some(err.to_string());
                                        }
                                    }
                                }
                                MotionState::PostRoll => {
                                    let frame_bytes = frame.data.len();
                                    if post_roll_bytes.saturating_add(frame_bytes) <= MAX_POST_ROLL_BYTES {
                                        post_roll_bytes = post_roll_bytes.saturating_add(frame_bytes);
                                        post_roll_buffer.push(frame);
                                    }
                                }
                                MotionState::Standby => {}
                            }
                        }
                        if let Some(err_msg) = write_failed {
                            tracing::error!(target: "nitiscut::capture", error = %err_msg, "recording video write failed");
                            recording_armed = false;
                            recording_keep_awake.take();
                            post_roll_buffer.clear();
                            post_roll_bytes = 0;
                            let _ = recorder.finish();
                            take_started_at = None;
                            let weak_ui = weak.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(win) = weak_ui.upgrade() {
                                    win.set_is_recording(false);
                                    win.set_status_kind(0);
                                    win.set_status_label(SharedString::from("STANDBY"));
                                }
                            });
                            let _ = ui_tx.try_send(BackendUiEvent::RecordingNotice {
                                message: format!("Erro na gravação (disco/encoder): {err_msg}"),
                                is_ok: false,
                            });
                        }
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
            default(Duration::from_millis(50)) => {}
        }
    }

    if recorder.is_recording() {
        let _ = recorder.finish();
    }
    let _ = video_source.stop();
    let _ = audio_source.stop();
}

fn spawn_parallel_project_thumbnails(
    pending: Vec<(PathBuf, PathBuf)>,
    gen_id: u64,
    current_gen: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    shared_thumbs: SharedProjectThumbCache,
    ui_tx: Sender<BackendUiEvent>,
) {
    if pending.is_empty() {
        return;
    }
    let worker_count = pending.len().min(BG_MEDIA_WORKERS);
    let queue = Arc::new(Mutex::new(pending.into_iter()));

    for worker_idx in 0..worker_count {
        let queue = Arc::clone(&queue);
        let current_gen = Arc::clone(&current_gen);
        let stop = Arc::clone(&stop);
        let shared_thumbs = Arc::clone(&shared_thumbs);
        let ui_tx = ui_tx.clone();
        let _ = thread::Builder::new()
            .name(format!("nitiscut-thumb-worker-{worker_idx}"))
            .spawn(move || loop {
                if stop.load(Ordering::Relaxed) || current_gen.load(Ordering::Acquire) != gen_id {
                    break;
                }
                let next_job = queue.lock().ok().and_then(|mut iter| iter.next());
                let Some((proj_dir, first_take)) = next_job else {
                    break;
                };

                let thumb =
                    extract_project_thumbnail(&first_take, PROJECT_THUMB_W, PROJECT_THUMB_H);
                let res = probe_video_resolution(&first_take)
                    .map(|(w, h)| format!("{w} × {h}"))
                    .unwrap_or_default();

                if let Ok(mut map) = shared_thumbs.lock() {
                    map.insert(proj_dir.clone(), (thumb.clone(), res.clone()));
                }

                if stop.load(Ordering::Relaxed) || current_gen.load(Ordering::Acquire) != gen_id {
                    break;
                }

                let folder_name = proj_dir
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| proj_dir.to_string_lossy().into_owned());

                let _ = ui_tx.try_send(BackendUiEvent::ProjectThumbnailReady {
                    folder_name,
                    resolution_label: res,
                    thumbnail: thumb,
                });
            });
    }
}

fn send_filmstrip_event(
    ui_tx: &Sender<BackendUiEvent>,
    path: PathBuf,
    filmstrip: SharedPixelBuffer<Rgb8Pixel>,
    stop: &AtomicBool,
    current_gen: &AtomicU64,
    gen_id: u64,
) -> bool {
    let mut event = Some(BackendUiEvent::ClipFilmstripReady { path, filmstrip });
    while let Some(ev) = event.take() {
        if stop.load(Ordering::Relaxed) || current_gen.load(Ordering::Acquire) != gen_id {
            return false;
        }
        match ui_tx.send_timeout(ev, Duration::from_millis(200)) {
            Ok(()) => return true,
            Err(crossbeam_channel::SendTimeoutError::Timeout(unsent)) => {
                event = Some(unsent);
            }
            Err(crossbeam_channel::SendTimeoutError::Disconnected(_)) => {
                return false;
            }
        }
    }
    true
}

fn spawn_parallel_clip_filmstrips(
    missing: Vec<(PathBuf, u64)>,
    gen_id: u64,
    current_gen: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    ui_tx: Sender<BackendUiEvent>,
) {
    if missing.is_empty() {
        return;
    }
    let worker_count = missing.len().min(BG_MEDIA_WORKERS);
    let queue = Arc::new(Mutex::new(missing.into_iter()));

    for worker_idx in 0..worker_count {
        let queue = Arc::clone(&queue);
        let current_gen = Arc::clone(&current_gen);
        let stop = Arc::clone(&stop);
        let ui_tx = ui_tx.clone();
        let _ = thread::Builder::new()
            .name(format!("nitiscut-strip-worker-{worker_idx}"))
            .spawn(move || loop {
                if stop.load(Ordering::Relaxed) || current_gen.load(Ordering::Acquire) != gen_id {
                    break;
                }
                let next_job = queue.lock().ok().and_then(|mut iter| iter.next());
                let Some((path, dur)) = next_job else {
                    break;
                };

                let is_cancelled = || {
                    stop.load(Ordering::Relaxed) || current_gen.load(Ordering::Acquire) != gen_id
                };
                let preview_tx = ui_tx.clone();
                let preview_path = path.clone();
                let preview_stop = Arc::clone(&stop);
                let preview_gen = Arc::clone(&current_gen);

                let effective_dur = if dur == 0 {
                    probe_video_duration_ms(&path).unwrap_or(5_000)
                } else {
                    dur
                };
                if let Some(cached) = load_cached_clip_filmstrip(&path, effective_dur) {
                    let _ = send_filmstrip_event(&ui_tx, path, cached, &stop, &current_gen, gen_id);
                    continue;
                }

                if let Some(filmstrip) = extract_clip_filmstrip_progressive(
                    &path,
                    effective_dur,
                    &is_cancelled,
                    move |preview| {
                        let _ = send_filmstrip_event(
                            &preview_tx,
                            preview_path.clone(),
                            preview,
                            &preview_stop,
                            &preview_gen,
                            gen_id,
                        );
                    },
                ) {
                    if !send_filmstrip_event(&ui_tx, path, filmstrip, &stop, &current_gen, gen_id) {
                        break;
                    }
                }
            });
    }
}

/// Captures the current playhead, zoom level, and horizontal scroll position from the UI
/// into `timeline` so reopening the project restores the exact editor view.
pub fn capture_timeline_view_state(window: &MainWindow, ed: &EditorSession, tl: &mut Timeline) {
    tl.saved_playhead_ms = ed.playhead().as_u64();
    let zoom = window.get_timeline_px_per_sec();
    tl.saved_timeline_zoom = if zoom.is_finite() {
        Some(zoom.clamp(0.05, 240.0))
    } else {
        None
    };
    let scroll_x = window.get_timeline_scroll_x();
    tl.saved_timeline_scroll_x = if scroll_x.is_finite() {
        Some(scroll_x.max(0.0))
    } else {
        None
    };
}

/// Copies persisted view-only fields (playhead, zoom, scroll) from the last saved timeline
/// so dirty-checking only flags real timeline edits.
pub fn preserve_saved_view_state(saved: Option<&Timeline>, tl: &mut Timeline) {
    if let Some(prev) = saved {
        tl.saved_playhead_ms = prev.saved_playhead_ms;
        tl.saved_timeline_zoom = prev.saved_timeline_zoom;
        tl.saved_timeline_scroll_x = prev.saved_timeline_scroll_x;
    } else {
        tl.saved_playhead_ms = 0;
        tl.saved_timeline_zoom = None;
        tl.saved_timeline_scroll_x = None;
    }
}

/// Atomically saves a project's non-destructive timeline edits to `<project>/project.json`.
pub fn save_project_timeline(project: &ProjectWorkspace, timeline: &Timeline) {
    let target = project.project_file_path();
    let Some(parent) = target.parent() else {
        return;
    };
    if !parent.is_dir() {
        return;
    }
    let Ok(json) = serde_json::to_vec_pretty(timeline) else {
        tracing::warn!("failed to serialize project timeline to JSON");
        return;
    };
    let tmp = target.with_extension(format!("json.tmp.{}", std::process::id()));
    if std::fs::write(&tmp, &json).is_ok() {
        if let Err(err) = std::fs::rename(&tmp, &target) {
            // Fallback on Windows if rename over existing fails
            if std::fs::write(&target, &json).is_err() {
                tracing::warn!(error = %err, path = %target.display(), "failed writing project.json");
            }
            let _ = std::fs::remove_file(&tmp);
        }
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// Renames a project directory on disk, supporting case-only renames on case-insensitive
/// filesystems (e.g. Windows NTFS: `lavandas` -> `Lavandas`) via a two-step temporary rename.
fn rename_project_dir(from: &Path, to: &Path) -> std::io::Result<bool> {
    if from == to {
        return Ok(false);
    }
    let is_case_only = from
        .to_string_lossy()
        .eq_ignore_ascii_case(&to.to_string_lossy());
    if !is_case_only && to.exists() {
        return Ok(false);
    }
    if is_case_only {
        let parent = from.parent().unwrap_or_else(|| Path::new("."));
        let tmp = parent.join(format!(".nitiscut_rename_tmp_{}", std::process::id()));
        std::fs::rename(from, &tmp)?;
        if let Err(err) = std::fs::rename(&tmp, to) {
            let _ = std::fs::rename(&tmp, from);
            return Err(err);
        }
        Ok(true)
    } else {
        std::fs::rename(from, to)?;
        Ok(true)
    }
}

fn load_project_timeline(project: &ProjectWorkspace) -> Option<Timeline> {
    let path = project.project_file_path();
    let bytes = std::fs::read(&path).ok()?;
    let mut timeline: Timeline = serde_json::from_slice(&bytes).ok()?;
    timeline.retain_existing_media();
    Some(timeline)
}

fn load_project_and_notify(
    project: ProjectWorkspace,
    target_mode: i32,
    rec_tx: &Sender<RecordCommand>,
    ui_tx: &Sender<BackendUiEvent>,
    project_load_gen: &Arc<AtomicU64>,
    stop: &Arc<AtomicBool>,
) {
    if let Err(err) = ensure_project_dirs(&project) {
        tracing::error!(error = %err, "failed creating project folders");
        return;
    }

    let gen_id = project_load_gen.fetch_add(1, Ordering::AcqRel) + 1;

    let mut takes: Vec<(PathBuf, u64, Option<SharedPixelBuffer<Rgb8Pixel>>)> = Vec::new();
    let cached_strips: Vec<(PathBuf, SharedPixelBuffer<Rgb8Pixel>)> = Vec::new();
    let mut missing_filmstrips: Vec<(PathBuf, u64)> = Vec::new();
    let saved_timeline = load_project_timeline(&project);

    let effective_mode = if let Some(ref tl) = saved_timeline {
        let mut seen = std::collections::HashSet::new();
        for clip in tl.base_track.clips() {
            if !seen.insert(clip.source_path.clone()) {
                continue;
            }
            // Offload both cached and uncached filmstrip loading to parallel background workers
            // so opening projects with hundreds of takes is instant (<100ms).
            missing_filmstrips.push((clip.source_path.clone(), clip.source_duration_ms()));
        }
        if !tl.base_track.is_empty() {
            2
        } else {
            target_mode
        }
    } else {
        for p in list_project_takes(&project) {
            let dur = probe_mp4_metadata_fast(&p)
                .and_then(|m| m.duration_ms)
                .filter(|&d| d > 0)
                .unwrap_or(5_000);
            missing_filmstrips.push((p.clone(), dur));
            takes.push((p, dur, None));
        }
        target_mode
    };

    let saved_audio_paths: Vec<PathBuf> = saved_timeline
        .as_ref()
        .map(|tl| {
            let mut seen = std::collections::HashSet::new();
            let mut paths = Vec::new();
            for c in tl.audio_track.clips() {
                if seen.insert(c.source_path.clone()) {
                    paths.push(c.source_path.clone());
                }
            }
            for c in tl.base_track.clips() {
                if seen.insert(c.source_path.clone()) {
                    paths.push(c.source_path.clone());
                }
            }
            paths
        })
        .unwrap_or_else(|| takes.iter().map(|(p, _, _)| p.clone()).collect());

    let _ = rec_tx.try_send(RecordCommand::SetActiveProject(project.clone()));
    let _ = rec_tx.try_send(RecordCommand::SetCameraActive(effective_mode == 1));
    let _ = ui_tx.try_send(BackendUiEvent::ProjectLoaded {
        project,
        saved_timeline,
        takes,
        cached_strips,
        target_mode: effective_mode,
    });

    // Generate any uncached clip filmstrips in parallel without delaying project open
    spawn_parallel_clip_filmstrips(
        missing_filmstrips,
        gen_id,
        Arc::clone(project_load_gen),
        Arc::clone(stop),
        ui_tx.clone(),
    );

    // Extract real PCM waveforms for any audio/voiceover clips in the project
    if !saved_audio_paths.is_empty() {
        spawn_audio_waveform_extraction(
            saved_audio_paths,
            gen_id,
            Arc::clone(project_load_gen),
            Arc::clone(stop),
            ui_tx.clone(),
        );
    }
}

/// Decodes an audio file into mono 4 kHz 16-bit PCM via FFmpeg and buckets it into 512
/// normalized peak amplitudes (`0.0..=1.0`) for crisp timeline waveform visualization.
fn extract_audio_waveform_peaks(path: &Path) -> Option<(u64, Vec<f32>)> {
    if !path.is_file() {
        return None;
    }
    const SAMPLE_RATE: u64 = 4000;
    const BUCKETS: usize = 512;

    let output = ffmpeg_command()
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-vn", "-ac", "1", "-ar", "4000", "-f", "s16le", "pipe:1"])
        .output()
        .ok()?;
    if !output.status.success() || output.stdout.len() < 4 {
        return None;
    }

    let sample_count = output.stdout.len() / 2;
    let duration_ms = ((sample_count as u64 * 1000) / SAMPLE_RATE).max(1);
    let mut peaks = Vec::with_capacity(BUCKETS);
    for b in 0..BUCKETS {
        let s0 = (b * sample_count) / BUCKETS;
        let s1 = (((b + 1) * sample_count) / BUCKETS)
            .max(s0 + 1)
            .min(sample_count);
        let mut max_abs = 0_i32;
        for s in s0..s1 {
            let idx = s * 2;
            let sample = i16::from_le_bytes([output.stdout[idx], output.stdout[idx + 1]]);
            let abs = i32::from(sample).abs();
            if abs > max_abs {
                max_abs = abs;
            }
        }
        // Gentle perceptual curve (powf(0.72)) so quiet speech is legible while loud peaks stand out
        let norm = (max_abs as f32 / 32768.0).clamp(0.0, 1.0);
        peaks.push(norm.powf(0.72));
    }
    Some((duration_ms, peaks))
}

fn spawn_audio_waveform_extraction(
    paths: Vec<PathBuf>,
    gen_id: u64,
    current_gen: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    ui_tx: Sender<BackendUiEvent>,
) {
    if paths.is_empty() {
        return;
    }
    let _ = thread::Builder::new()
        .name("nitiscut-waveform-bg".to_owned())
        .spawn(move || {
            for path in paths {
                if stop.load(Ordering::Relaxed) || current_gen.load(Ordering::Acquire) != gen_id {
                    return;
                }
                if let Some((duration_ms, peaks)) = extract_audio_waveform_peaks(&path) {
                    let _ = ui_tx.send(BackendUiEvent::AudioWaveformReady {
                        path,
                        duration_ms,
                        peaks,
                    });
                }
            }
        });
}

#[allow(clippy::too_many_arguments)]
fn run_project_export_and_voiceover_worker(
    weak: Weak<MainWindow>,
    stop: Arc<AtomicBool>,
    cmd_rx: Receiver<ExportCommand>,
    self_tx: Sender<ExportCommand>,
    ui_tx: Sender<BackendUiEvent>,
    rec_tx: Sender<RecordCommand>,
    player_tx: Sender<PlayerCmd>,
    player_rx_evict: Receiver<PlayerCmd>,
    editor_playing: Arc<AtomicBool>,
    power: PowerKeepAwake,
) {
    let mut voiceover_keep_awake: Option<KeepAwakeGuard> = None;
    let mut projects_root = load_projects_root();
    let mut cached_projects: Vec<ScannedProject> = Vec::new();
    let shared_thumbs: SharedProjectThumbCache = Arc::new(Mutex::new(HashMap::new()));
    let thumb_gen = Arc::new(AtomicU64::new(0));
    let project_load_gen = Arc::new(AtomicU64::new(0));
    let export_cancel = Arc::new(AtomicBool::new(false));
    let auto_edit_cancel = Arc::new(AtomicBool::new(false));
    let url_audio_cancel = Arc::new(AtomicBool::new(false));
    let url_audio_busy = Arc::new(AtomicBool::new(false));
    let motion_scan_cache: SharedMotionScanCache = Arc::new(Mutex::new(HashMap::new()));
    let mut active_search_query = String::new();
    let mut active_sort_mode: i32 = 0; // 0 = Most recent, 1 = Name A-Z
    let mut active_project: Option<ProjectWorkspace> = None;
    let mut next_vo_index: usize = 1;

    let emit_filtered = |projects: &[ScannedProject],
                         thumbs: &SharedProjectThumbCache,
                         query: &str,
                         sort_mode: i32,
                         root: &Path,
                         tx: &Sender<BackendUiEvent>| {
        let q = query.trim().to_lowercase();
        let thumb_guard = thumbs.lock().ok();
        let mut filtered: Vec<(usize, ScannedProject)> = projects
            .iter()
            .enumerate()
            .filter(|(_, p)| q.is_empty() || p.summary.name.to_lowercase().contains(&q))
            .map(|(idx, p)| {
                let mut cloned = p.clone();
                if let Some(ref map) = thumb_guard {
                    if let Some((thumb, res)) = map.get(&cloned.summary.root_dir) {
                        if cloned.thumbnail.is_none() {
                            cloned.thumbnail = thumb.clone();
                        }
                        if cloned.resolution_label.is_empty() && !res.is_empty() {
                            cloned.resolution_label = res.clone();
                        }
                    }
                }
                (idx, cloned)
            })
            .collect();
        let sort_field = sort_mode % 10;
        let sort_reversed = sort_mode >= 10;
        filtered.sort_by(|a, b| {
            let ord = match sort_field {
                1 => b.1.created_time.cmp(&a.1.created_time),
                2 => {
                    a.1.summary
                        .name
                        .to_lowercase()
                        .cmp(&b.1.summary.name.to_lowercase())
                }
                3 => b.1.duration_ms.cmp(&a.1.duration_ms),
                _ => b.1.modified_time.cmp(&a.1.modified_time),
            };
            if sort_reversed {
                ord.reverse()
            } else {
                ord
            }
        });
        let _ = tx.try_send(BackendUiEvent::ProjectsRefreshed {
            root_dir: root.to_path_buf(),
            projects: filtered,
        });
    };

    let exporter = FfmpegExporter::default();
    let mut voiceover = CpalVoiceoverRecorder::new();
    let mut active_vo_start_ms: u64 = 0;

    while !stop.load(Ordering::Relaxed) {
        match cmd_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(ExportCommand::RefreshProjects) => {
                // Phase 1: Instant filesystem + MP4 header + disk cache scan (<5ms)
                let (fast_list, pending_thumbs) =
                    scan_saved_projects_fast(&projects_root, &cached_projects, &shared_thumbs);
                cached_projects = fast_list;
                emit_filtered(
                    &cached_projects,
                    &shared_thumbs,
                    &active_search_query,
                    active_sort_mode,
                    &projects_root,
                    &ui_tx,
                );

                // Phase 2: Non-blocking parallel background thumbnail extraction (never blocks OpenProject!)
                let gen_id = thumb_gen.fetch_add(1, Ordering::AcqRel) + 1;
                spawn_parallel_project_thumbnails(
                    pending_thumbs,
                    gen_id,
                    Arc::clone(&thumb_gen),
                    Arc::clone(&stop),
                    Arc::clone(&shared_thumbs),
                    ui_tx.clone(),
                );
            }
            Ok(ExportCommand::FilterProjects { query }) => {
                active_search_query = query;
                emit_filtered(
                    &cached_projects,
                    &shared_thumbs,
                    &active_search_query,
                    active_sort_mode,
                    &projects_root,
                    &ui_tx,
                );
            }
            Ok(ExportCommand::SetProjectSortMode { sort_mode }) => {
                active_sort_mode = sort_mode;
                emit_filtered(
                    &cached_projects,
                    &shared_thumbs,
                    &active_search_query,
                    active_sort_mode,
                    &projects_root,
                    &ui_tx,
                );
            }
            Ok(ExportCommand::RenameActiveProject { new_name }) => {
                if let Some(current) = active_project.clone() {
                    let parent = current
                        .root_dir
                        .parent()
                        .unwrap_or(&projects_root)
                        .to_path_buf();
                    if let Ok(target) = ProjectWorkspace::from_name(&parent, &new_name) {
                        match rename_project_dir(&current.root_dir, &target.root_dir) {
                            Ok(true) => {
                                active_project = Some(target.clone());
                                let _ = rec_tx
                                    .try_send(RecordCommand::SetActiveProject(target.clone()));
                                let _ = ui_tx.try_send(BackendUiEvent::ActiveProjectRenamed {
                                    old_root: current.root_dir.clone(),
                                    new_project: target.clone(),
                                });
                                let weak_ren = weak.clone();
                                let display_name = target.name.clone();
                                let dir_str = target.root_dir.to_string_lossy().into_owned();
                                let exp_path = preferred_export_path_for_project(&target);
                                let exp_str = exp_path.to_string_lossy().into_owned();
                                let exp_stem = extract_export_file_stem(&exp_path);
                                let _ = slint::invoke_from_event_loop(move || {
                                    if let Some(win) = weak_ren.upgrade() {
                                        win.set_active_project_name(SharedString::from(
                                            display_name,
                                        ));
                                        win.set_active_project_dir(SharedString::from(dir_str));
                                        win.set_export_output_path(SharedString::from(exp_str));
                                        win.set_export_file_name(SharedString::from(exp_stem));
                                    }
                                });
                                if let Some(entry) = cached_projects
                                    .iter_mut()
                                    .find(|p| p.summary.root_dir == current.root_dir)
                                {
                                    entry.summary.name = target.name;
                                    entry.summary.root_dir = target.root_dir;
                                }
                                emit_filtered(
                                    &cached_projects,
                                    &shared_thumbs,
                                    &active_search_query,
                                    active_sort_mode,
                                    &projects_root,
                                    &ui_tx,
                                );
                            }
                            Ok(false) => {}
                            Err(err) => {
                                tracing::warn!(error = %err, "failed to rename project folder");
                            }
                        }
                    }
                }
            }
            Ok(ExportCommand::CreateProject { name }) => {
                let effective_name = if name.trim().is_empty() {
                    next_default_project_name(&projects_root)
                } else {
                    name
                };
                if let Ok(ws) = ProjectWorkspace::from_name(&projects_root, &effective_name) {
                    active_project = Some(ws.clone());
                    let new_entry = ScannedProject {
                        summary: ProjectSummary {
                            name: ws.name.clone(),
                            root_dir: ws.root_dir.clone(),
                            take_count: 0,
                        },
                        updated_label: "agora mesmo".to_owned(),
                        modified_time: std::time::SystemTime::now(),
                        created_time: std::time::SystemTime::now(),
                        duration_ms: 0,
                        resolution_label: String::new(),
                        is_vertical: false,
                        clips_label: String::new(),
                        thumbnail: None,
                    };
                    load_project_and_notify(ws, 1, &rec_tx, &ui_tx, &project_load_gen, &stop);
                    cached_projects.insert(0, new_entry);
                    emit_filtered(
                        &cached_projects,
                        &shared_thumbs,
                        &active_search_query,
                        active_sort_mode,
                        &projects_root,
                        &ui_tx,
                    );
                }
            }
            Ok(ExportCommand::OpenProject { index }) => {
                if let Some(scanned) = cached_projects.get(index) {
                    editor_playing.store(false, Ordering::Release);
                    let summary = &scanned.summary;
                    let ws = ProjectWorkspace::from_existing_dir(summary.root_dir.clone());
                    let target_mode = if summary.take_count > 0 { 2 } else { 1 };
                    active_project = Some(ws.clone());
                    load_project_and_notify(
                        ws,
                        target_mode,
                        &rec_tx,
                        &ui_tx,
                        &project_load_gen,
                        &stop,
                    );
                } else {
                    let weak_ui = weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(win) = weak_ui.upgrade() {
                            win.set_is_opening_project(false);
                        }
                    });
                }
            }
            Ok(ExportCommand::ShowProjectInFolder { index }) => {
                if let Some(scanned) = cached_projects.get(index) {
                    open_folder_in_file_manager(&scanned.summary.root_dir);
                }
            }
            Ok(ExportCommand::RenameProjectByIndex { index, new_name }) => {
                if let Some(scanned) = cached_projects.get(index).cloned() {
                    let parent = scanned
                        .summary
                        .root_dir
                        .parent()
                        .unwrap_or(&projects_root)
                        .to_path_buf();
                    if let Ok(target) = ProjectWorkspace::from_name(&parent, &new_name) {
                        match rename_project_dir(&scanned.summary.root_dir, &target.root_dir) {
                            Ok(true) => {
                                if active_project
                                    .as_ref()
                                    .is_some_and(|a| a.root_dir == scanned.summary.root_dir)
                                {
                                    active_project = Some(target.clone());
                                }
                                if let Some(entry) = cached_projects.get_mut(index) {
                                    entry.summary.name = target.name;
                                    entry.summary.root_dir = target.root_dir;
                                }
                                emit_filtered(
                                    &cached_projects,
                                    &shared_thumbs,
                                    &active_search_query,
                                    active_sort_mode,
                                    &projects_root,
                                    &ui_tx,
                                );
                            }
                            Ok(false) => {}
                            Err(err) => {
                                tracing::warn!(error = %err, "failed to rename project folder");
                            }
                        }
                    }
                }
            }
            Ok(ExportCommand::DeleteProject { index }) => {
                if let Some(scanned) = cached_projects.get(index).cloned() {
                    if let Err(err) = std::fs::remove_dir_all(&scanned.summary.root_dir) {
                        tracing::warn!(error = %err, "failed to delete project folder");
                    } else {
                        if active_project
                            .as_ref()
                            .is_some_and(|a| a.root_dir == scanned.summary.root_dir)
                        {
                            active_project = None;
                        }
                        cached_projects.remove(index);
                        emit_filtered(
                            &cached_projects,
                            &shared_thumbs,
                            &active_search_query,
                            active_sort_mode,
                            &projects_root,
                            &ui_tx,
                        );
                    }
                }
            }
            Ok(ExportCommand::OpenProjectFolder) => {
                if let Some(folder) = rfd::FileDialog::new()
                    .set_title("Abrir Pasta de Projeto NitisCut")
                    .pick_folder()
                {
                    let ws = ProjectWorkspace::from_existing_dir(folder);
                    let target_mode = if list_project_takes(&ws).is_empty() {
                        1
                    } else {
                        2
                    };
                    active_project = Some(ws.clone());
                    load_project_and_notify(
                        ws,
                        target_mode,
                        &rec_tx,
                        &ui_tx,
                        &project_load_gen,
                        &stop,
                    );
                }
            }
            Ok(ExportCommand::OpenUrl { url }) => {
                open_url_in_browser(&url);
            }
            Ok(ExportCommand::OpenActiveProjectInExplorer) => {
                if let Some(ws) = &active_project {
                    open_folder_in_file_manager(&ws.takes_dir());
                } else {
                    let _ = std::fs::create_dir_all(&projects_root);
                    open_folder_in_file_manager(&projects_root);
                }
            }
            Ok(ExportCommand::OpenProjectsRootInExplorer) => {
                let _ = std::fs::create_dir_all(&projects_root);
                open_folder_in_file_manager(&projects_root);
            }
            Ok(ExportCommand::OpenLogsInExplorer) => {
                let dir = crate::diagnostics::active_session_dir();
                let _ = std::fs::create_dir_all(&dir);
                open_folder_in_file_manager(&dir);
            }
            Ok(ExportCommand::ChangeProjectsRoot) => {
                let current_root = projects_root.clone();
                let tx_back = self_tx.clone();
                let _ = thread::Builder::new()
                    .name("nitiscut-pick-root".to_owned())
                    .spawn(move || {
                        let _ = std::fs::create_dir_all(&current_root);
                        if let Some(picked) = rfd::FileDialog::new()
                            .set_title("Escolher Pasta Padrão de Projetos — NitisCut")
                            .set_directory(&current_root)
                            .pick_folder()
                        {
                            let _ = tx_back.try_send(ExportCommand::SetProjectsRoot(picked));
                        }
                    });
            }
            Ok(ExportCommand::SetProjectsRoot(new_root)) => {
                let _ = std::fs::create_dir_all(&new_root);
                save_projects_root(&new_root);
                projects_root = new_root;
                cached_projects.clear();
                let (fast_list, pending_thumbs) =
                    scan_saved_projects_fast(&projects_root, &cached_projects, &shared_thumbs);
                cached_projects = fast_list;
                emit_filtered(
                    &cached_projects,
                    &shared_thumbs,
                    &active_search_query,
                    active_sort_mode,
                    &projects_root,
                    &ui_tx,
                );
                let gen_id = thumb_gen.fetch_add(1, Ordering::AcqRel) + 1;
                spawn_parallel_project_thumbnails(
                    pending_thumbs,
                    gen_id,
                    Arc::clone(&thumb_gen),
                    Arc::clone(&stop),
                    Arc::clone(&shared_thumbs),
                    ui_tx.clone(),
                );
            }
            Ok(ExportCommand::MergeClips { clips, clip_ids }) => {
                if clips.len() < 2 {
                    let _ = ui_tx.send(BackendUiEvent::ClipsMergeFailed);
                    continue;
                }
                let out_dir = active_project
                    .as_ref()
                    .map(|ws| ws.takes_dir())
                    .or_else(|| {
                        clips
                            .first()
                            .and_then(|c| c.source_path.parent().map(Path::to_path_buf))
                    })
                    .unwrap_or_else(|| projects_root.clone());
                let ui_tx_merge = ui_tx.clone();
                let power_merge = power.clone();
                let _ = thread::Builder::new()
                    .name("nitiscut-merge-clips".to_owned())
                    .spawn(move || {
                        let _keep_awake = power_merge.acquire_system("merge_clips");
                        let _ = std::fs::create_dir_all(&out_dir);
                        let ts = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_millis())
                            .unwrap_or(0);
                        let out_path = out_dir.join(format!("take_merged_{ts}.mp4"));

                        let first_aspect = clips
                            .first()
                            .map(|c| c.crop.aspect_ratio())
                            .unwrap_or(AspectRatio::Landscape16x9);
                        let is_4k = clips.first().is_some_and(|c| {
                            probe_mp4_metadata_fast(&c.source_path)
                                .and_then(|m| m.resolution)
                                .is_some_and(|(w, h)| w >= 3840 || h >= 2160)
                        });
                        let preset = match (first_aspect, is_4k) {
                            (AspectRatio::Vertical9x16, true) => ExportPreset::vertical_4k_60(),
                            (AspectRatio::Vertical9x16, false) => ExportPreset::reels_vertical_60(),
                            (AspectRatio::Landscape16x9, true) => ExportPreset::youtube_4k_60(),
                            (AspectRatio::Landscape16x9, false) => ExportPreset::youtube_1080p_60(),
                        };

                        let mut mini_tl = Timeline::new();
                        let fallback_dur: u64 = clips
                            .iter()
                            .map(VideoClip::effective_duration_ms)
                            .sum::<u64>()
                            .max(1_000);
                        for c in clips {
                            mini_tl.base_track.append_clip(c);
                        }

                        let exporter = FfmpegExporter::default();
                        let cancel_flag = Arc::new(AtomicBool::new(false));
                        match exporter.export_with_progress(
                            &mini_tl,
                            &preset,
                            &out_path,
                            &cancel_flag,
                            |_| {},
                        ) {
                            Ok(_) => {
                                let duration_ms = probe_mp4_metadata_fast(&out_path)
                                    .and_then(|m| m.duration_ms)
                                    .filter(|&d| d > 0)
                                    .unwrap_or(fallback_dur);
                                if let Ok(mut merged_clip) =
                                    VideoClip::new(out_path.clone(), 0, duration_ms)
                                {
                                    if let Ok(crop) = CropFrame::new(1.0, 0.0, 0.0, first_aspect) {
                                        merged_clip.crop = crop;
                                    }
                                    let _ = ui_tx_merge.send(BackendUiEvent::ClipsMerged {
                                        replaced_ids: clip_ids,
                                        merged_clip,
                                        filmstrip: None,
                                    });
                                    let never_cancel = || false;
                                    let tx_preview = ui_tx_merge.clone();
                                    let path_preview = out_path.clone();
                                    if let Some(filmstrip) = extract_clip_filmstrip_progressive(
                                        &out_path,
                                        duration_ms,
                                        &never_cancel,
                                        move |preview| {
                                            let _ = tx_preview.send(
                                                BackendUiEvent::ClipFilmstripReady {
                                                    path: path_preview.clone(),
                                                    filmstrip: preview,
                                                },
                                            );
                                        },
                                    ) {
                                        let _ =
                                            ui_tx_merge.send(BackendUiEvent::ClipFilmstripReady {
                                                path: out_path,
                                                filmstrip,
                                            });
                                    }
                                } else {
                                    let _ = ui_tx_merge.send(BackendUiEvent::ClipsMergeFailed);
                                }
                            }
                            Err(err) => {
                                tracing::error!(error = %err, "failed to merge selected clips");
                                let _ = ui_tx_merge.send(BackendUiEvent::ClipsMergeFailed);
                            }
                        }
                    });
            }
            Ok(ExportCommand::StopPlayback) => {
                editor_playing.store(false, Ordering::Release);
                let weak_ui = weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(win) = weak_ui.upgrade() {
                        win.set_is_playing(false);
                    }
                });
            }
            Ok(ExportCommand::TogglePlayback { timeline, start_ms }) => {
                if editor_playing.load(Ordering::Acquire) {
                    editor_playing.store(false, Ordering::Release);
                } else {
                    editor_playing.store(true, Ordering::Release);
                    send_latest_player_cmd(
                        &player_tx,
                        &player_rx_evict,
                        PlayerCmd::Play { timeline, start_ms },
                    );
                }
            }
            Ok(ExportCommand::SeekPreview {
                timeline,
                position_ms,
            }) => {
                if editor_playing.load(Ordering::Acquire) {
                    send_latest_player_cmd(
                        &player_tx,
                        &player_rx_evict,
                        PlayerCmd::Play {
                            timeline,
                            start_ms: position_ms,
                        },
                    );
                } else {
                    send_latest_player_cmd(
                        &player_tx,
                        &player_rx_evict,
                        PlayerCmd::Seek {
                            timeline,
                            position_ms,
                        },
                    );
                }
            }
            Ok(ExportCommand::StartVoiceover { timeline, start_ms }) => {
                active_vo_start_ms = start_ms;
                let vo_path = if let Some(ws) = &active_project {
                    let _ = ensure_project_dirs(ws);
                    while ws.voiceover_path(next_vo_index).exists() {
                        next_vo_index += 1;
                    }
                    let path = ws.voiceover_path(next_vo_index);
                    next_vo_index += 1;
                    path
                } else {
                    // Fallback folder so voiceover still works for standalone imported videos
                    let fallback_dir = projects_root.join("_voiceovers");
                    let _ = std::fs::create_dir_all(&fallback_dir);
                    loop {
                        let candidate = fallback_dir.join(format!("vo_{next_vo_index:03}.wav"));
                        next_vo_index += 1;
                        if !candidate.exists() {
                            break candidate;
                        }
                    }
                };
                if let Err(err) = voiceover.start(&vo_path) {
                    tracing::error!(target: "nitiscut::capture", error = %err, path = %vo_path.display(), "failed to start live voiceover (RF10)");
                    let _ = ui_tx.try_send(BackendUiEvent::RecordingNotice {
                        message: format!("Erro na narração: {err}"),
                        is_ok: false,
                    });
                    let weak_ui = weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(win) = weak_ui.upgrade() {
                            win.set_voiceover_phase(0);
                            win.set_voiceover_audio_level(0.0);
                            win.set_status_kind(0);
                            win.set_status_label(SharedString::from("PRONTO"));
                        }
                    });
                } else {
                    tracing::info!(
                        target: "nitiscut::capture",
                        path = %vo_path.display(),
                        start_ms,
                        "live voiceover recording started (RF10)"
                    );
                    voiceover_keep_awake.replace(power.acquire_display("voiceover"));
                    // Spawn a lightweight VU poller while voiceover is recording
                    let vu_handle = voiceover.level_handle();
                    let stop_vu = Arc::clone(&stop);
                    let weak_vu = weak.clone();
                    let _ = thread::Builder::new()
                        .name("nitiscut-vo-vu".to_owned())
                        .spawn(move || {
                            while !stop_vu.load(Ordering::Relaxed) {
                                let vu = f32::from_bits(vu_handle.load(Ordering::Relaxed));
                                let weak_ui = weak_vu.clone();
                                let still_active = Arc::new(AtomicBool::new(true));
                                let flag = Arc::clone(&still_active);
                                let _ = slint::invoke_from_event_loop(move || {
                                    if let Some(win) = weak_ui.upgrade() {
                                        if win.get_voiceover_phase() < 0 {
                                            win.set_voiceover_audio_level(vu);
                                        } else {
                                            win.set_voiceover_audio_level(0.0);
                                            flag.store(false, Ordering::Release);
                                        }
                                    } else {
                                        flag.store(false, Ordering::Release);
                                    }
                                });
                                thread::sleep(Duration::from_millis(50));
                                if !still_active.load(Ordering::Acquire) {
                                    break;
                                }
                            }
                        });

                    if !timeline.base_track.is_empty() {
                        // RF10: Play the timeline video in real time while recording synchronized narration
                        editor_playing.store(true, Ordering::Release);
                        send_latest_player_cmd(
                            &player_tx,
                            &player_rx_evict,
                            PlayerCmd::Play { timeline, start_ms },
                        );
                    }
                }
            }
            Ok(ExportCommand::StopVoiceover) => {
                voiceover_keep_awake.take();
                if voiceover.is_recording() {
                    editor_playing.store(false, Ordering::Release);
                    match voiceover.stop() {
                        Ok(recorded) => {
                            tracing::info!(
                                target: "nitiscut::capture",
                                path = %recorded.output_path.display(),
                                start_ms = active_vo_start_ms,
                                duration_ms = recorded.duration_ms,
                                "live voiceover finalized"
                            );
                            let vo_path = recorded.output_path.clone();
                            let _ = ui_tx.try_send(BackendUiEvent::VoiceoverFinalized {
                                output_path: recorded.output_path,
                                start_ms: active_vo_start_ms,
                                duration_ms: recorded.duration_ms,
                            });
                            spawn_audio_waveform_extraction(
                                vec![vo_path],
                                project_load_gen.load(Ordering::Acquire),
                                Arc::clone(&project_load_gen),
                                Arc::clone(&stop),
                                ui_tx.clone(),
                            );
                        }
                        Err(err) => {
                            tracing::error!(target: "nitiscut::capture", error = %err, "failed to finalize live voiceover");
                            let _ = ui_tx.try_send(BackendUiEvent::RecordingNotice {
                                message: format!("Erro ao salvar narração: {err}"),
                                is_ok: false,
                            });
                        }
                    }
                    let weak_ui = weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(win) = weak_ui.upgrade() {
                            win.set_is_playing(false);
                            win.set_voiceover_audio_level(0.0);
                        }
                    });
                }
            }
            Ok(ExportCommand::ImportAudio) => {
                let gen_id = project_load_gen.load(Ordering::Acquire);
                let current_gen = Arc::clone(&project_load_gen);
                let stop_flag = Arc::clone(&stop);
                let ui_tx_bg = ui_tx.clone();

                let _ = thread::Builder::new()
                    .name("nitiscut-import-audio".to_owned())
                    .spawn(move || {
                        let Some(paths) = rfd::FileDialog::new()
                            .set_title("Importar Áudio — NitisCut")
                            .add_filter(
                                "Áudio",
                                &[
                                    "mp3", "wav", "aac", "m4a", "mpeg", "mpga", "ogg", "oga",
                                    "opus", "flac", "wma", "weba", "amr", "aiff", "aif",
                                ],
                            )
                            .pick_files()
                        else {
                            return;
                        };
                        if paths.is_empty() {
                            return;
                        }
                        let mut clips = Vec::with_capacity(paths.len());
                        for path in paths {
                            if stop_flag.load(Ordering::Relaxed)
                                || current_gen.load(Ordering::Acquire) != gen_id
                            {
                                return;
                            }
                            let duration_ms = probe_video_duration_ms(&path).unwrap_or(10_000);
                            clips.push((path, duration_ms.max(250)));
                        }
                        if !clips.is_empty()
                            && !stop_flag.load(Ordering::Relaxed)
                            && current_gen.load(Ordering::Acquire) == gen_id
                        {
                            let wf_paths: Vec<PathBuf> =
                                clips.iter().map(|(p, _)| p.clone()).collect();
                            let _ = ui_tx_bg.send(BackendUiEvent::AudiosImported { clips });
                            spawn_audio_waveform_extraction(
                                wf_paths,
                                gen_id,
                                current_gen,
                                stop_flag,
                                ui_tx_bg,
                            );
                        }
                    });
            }
            Ok(ExportCommand::CancelImportAudioFromUrl) => {
                url_audio_cancel.store(true, Ordering::Release);
            }
            Ok(ExportCommand::ImportAudioFromUrl { url }) => {
                let parsed = match nitiscut_domain::parse_audio_url(&url) {
                    Ok(p) => p,
                    Err(err) => {
                        let msg = clean_domain_error_message(&err);
                        let weak_ui = weak.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(win) = weak_ui.upgrade() {
                                win.set_url_audio_is_downloading(false);
                                win.set_url_audio_completed(false);
                                win.set_url_audio_error(SharedString::from(msg));
                            }
                        });
                        continue;
                    }
                };

                if url_audio_busy.swap(true, Ordering::AcqRel) {
                    continue;
                }
                url_audio_cancel.store(false, Ordering::Release);

                let gen_id = project_load_gen.load(Ordering::Acquire);
                let current_gen = Arc::clone(&project_load_gen);
                let stop_flag = Arc::clone(&stop);
                let cancel_flag = Arc::clone(&url_audio_cancel);
                let busy_flag = Arc::clone(&url_audio_busy);
                let ui_tx_bg = ui_tx.clone();
                let weak_ui = weak.clone();
                let dest_dir = active_project
                    .as_ref()
                    .map(ProjectWorkspace::audios_dir)
                    .unwrap_or_else(|| projects_root.join("_audios"));

                let source_label = parsed.source.display_name().to_owned();
                let weak_init = weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(win) = weak_init.upgrade() {
                        win.set_url_audio_is_downloading(true);
                        win.set_url_audio_completed(false);
                        win.set_url_audio_error(SharedString::new());
                        win.set_url_audio_progress(0.02);
                        win.set_url_audio_stage(SharedString::from("Iniciando importação..."));
                        win.set_url_audio_title(SharedString::new());
                        win.set_url_audio_eta_label(SharedString::from(source_label));
                    }
                });

                let _ = thread::Builder::new()
                    .name("nitiscut-import-audio-url".to_owned())
                    .spawn(move || {
                        let downloader = LocalRemoteAudioDownloader;
                        let mut last_ui_push = Instant::now() - Duration::from_secs(1);
                        let mut last_stage = String::new();
                        let mut last_title = String::new();

                        let result = downloader.download_audio(
                            &parsed,
                            &dest_dir,
                            &cancel_flag,
                            &mut |prog| {
                                if stop_flag.load(Ordering::Relaxed) {
                                    cancel_flag.store(true, Ordering::Release);
                                    return;
                                }
                                let title_str = prog.title.clone().unwrap_or_default();
                                let important_change =
                                    prog.stage != last_stage || title_str != last_title;
                                if !important_change
                                    && last_ui_push.elapsed() < Duration::from_millis(80)
                                {
                                    return;
                                }
                                last_ui_push = Instant::now();
                                last_stage.clone_from(&prog.stage);
                                last_title.clone_from(&title_str);

                                let weak_prog = weak_ui.clone();
                                let stage = prog.stage;
                                let eta = prog.eta_label;
                                let pct = prog.progress.clamp(0.0, 1.0);
                                let _ = slint::invoke_from_event_loop(move || {
                                    if let Some(win) = weak_prog.upgrade() {
                                        win.set_url_audio_stage(SharedString::from(stage));
                                        if !title_str.is_empty() {
                                            win.set_url_audio_title(SharedString::from(title_str));
                                        }
                                        win.set_url_audio_progress(pct);
                                        win.set_url_audio_eta_label(SharedString::from(eta));
                                    }
                                });
                            },
                        );

                        busy_flag.store(false, Ordering::Release);

                        match result {
                            Ok(downloaded) => {
                                let same_project = !stop_flag.load(Ordering::Relaxed)
                                    && current_gen.load(Ordering::Acquire) == gen_id;
                                if same_project {
                                    let wf_paths = vec![downloaded.file_path.clone()];
                                    let _ = ui_tx_bg.send(BackendUiEvent::AudiosImported {
                                        clips: vec![(
                                            downloaded.file_path.clone(),
                                            downloaded.duration_ms,
                                        )],
                                    });
                                    spawn_audio_waveform_extraction(
                                        wf_paths,
                                        gen_id,
                                        current_gen,
                                        stop_flag,
                                        ui_tx_bg,
                                    );
                                }
                                let total_secs = downloaded.duration_ms / 1000;
                                let mins = total_secs / 60;
                                let secs = total_secs % 60;
                                let dur_label = format!("{mins}:{secs:02}");
                                let title = downloaded.title;
                                let weak_done = weak_ui.clone();
                                let _ = slint::invoke_from_event_loop(move || {
                                    if let Some(win) = weak_done.upgrade() {
                                        win.set_url_audio_is_downloading(false);
                                        win.set_url_audio_completed(true);
                                        win.set_url_audio_progress(1.0);
                                        win.set_url_audio_title(SharedString::from(title));
                                        win.set_url_audio_stage(SharedString::from(
                                            "Áudio salvo no projeto e adicionado à timeline.",
                                        ));
                                        win.set_url_audio_eta_label(SharedString::from(dur_label));
                                        win.set_url_audio_error(SharedString::new());
                                    }
                                });
                            }
                            Err(err) => {
                                let was_cancelled = cancel_flag.load(Ordering::Relaxed);
                                let msg = if was_cancelled {
                                    String::new()
                                } else {
                                    clean_domain_error_message(&err)
                                };
                                let weak_err = weak_ui.clone();
                                let _ = slint::invoke_from_event_loop(move || {
                                    if let Some(win) = weak_err.upgrade() {
                                        win.set_url_audio_is_downloading(false);
                                        win.set_url_audio_completed(false);
                                        win.set_url_audio_progress(0.0);
                                        win.set_url_audio_error(SharedString::from(msg));
                                    }
                                });
                            }
                        }
                    });
            }
            Ok(ExportCommand::ImportVideo) => {
                let gen_id = project_load_gen.load(Ordering::Acquire);
                let current_gen = Arc::clone(&project_load_gen);
                let stop_flag = Arc::clone(&stop);
                let ui_tx_bg = ui_tx.clone();
                let weak_ui = weak.clone();

                let _ = thread::Builder::new()
                    .name("nitiscut-import-worker".to_owned())
                    .spawn(move || {
                        let Some(paths) = rfd::FileDialog::new()
                            .set_title("Selecionar Vídeos para Editar")
                            .add_filter("Vídeos", &["mp4", "mov", "mkv", "avi"])
                            .pick_files()
                        else {
                            return;
                        };
                        if paths.is_empty() {
                            return;
                        }
                        let first_path = paths.first().cloned();

                        let mut clips: Vec<(PathBuf, u64, Option<SharedPixelBuffer<Rgb8Pixel>>)> =
                            Vec::with_capacity(paths.len());
                        let mut missing_filmstrips: Vec<(PathBuf, u64)> = Vec::new();

                        for path in paths {
                            if stop_flag.load(Ordering::Relaxed)
                                || current_gen.load(Ordering::Acquire) != gen_id
                            {
                                return;
                            }
                            let duration_ms = probe_video_duration_ms(&path).unwrap_or(10_000);
                            let cached_strip = load_cached_clip_filmstrip(&path, duration_ms);
                            if cached_strip.is_none() {
                                missing_filmstrips.push((path.clone(), duration_ms));
                            }
                            clips.push((path, duration_ms, cached_strip));
                        }

                        if clips.is_empty()
                            || stop_flag.load(Ordering::Relaxed)
                            || current_gen.load(Ordering::Acquire) != gen_id
                        {
                            return;
                        }

                        // Phase 1: Push all imported clips to the timeline in a single instant batch
                        if ui_tx_bg
                            .send(BackendUiEvent::VideosImported { clips })
                            .is_err()
                        {
                            return;
                        }

                        // Phase 2a: Decode initial viewport preview frame off-thread
                        if let Some(preview_path) = first_path {
                            let preview_gen = Arc::clone(&current_gen);
                            let preview_stop = Arc::clone(&stop_flag);
                            let _ = thread::Builder::new()
                                .name("nitiscut-import-preview".to_owned())
                                .spawn(move || {
                                    if preview_stop.load(Ordering::Relaxed)
                                        || preview_gen.load(Ordering::Acquire) != gen_id
                                    {
                                        return;
                                    }
                                    if let Some(buf) = extract_video_preview_frame_at(
                                        &preview_path,
                                        0,
                                        EDITOR_PREVIEW_W,
                                        EDITOR_PREVIEW_H,
                                    ) {
                                        if preview_stop.load(Ordering::Relaxed)
                                            || preview_gen.load(Ordering::Acquire) != gen_id
                                        {
                                            return;
                                        }
                                        let _ = slint::invoke_from_event_loop(move || {
                                            if let Some(win) = weak_ui.upgrade() {
                                                win.set_editor_frame(Image::from_rgb8(buf));
                                                win.set_has_editor_frame(true);
                                                win.set_editor_past_video(false);
                                            }
                                        });
                                    }
                                });
                        }

                        // Phase 2b: Generate uncached filmstrips & audio waveforms in parallel without blocking Play/Seek
                        let wf_paths: Vec<PathBuf> =
                            missing_filmstrips.iter().map(|(p, _)| p.clone()).collect();
                        spawn_parallel_clip_filmstrips(
                            missing_filmstrips,
                            gen_id,
                            Arc::clone(&current_gen),
                            Arc::clone(&stop_flag),
                            ui_tx_bg.clone(),
                        );
                        spawn_audio_waveform_extraction(
                            wf_paths,
                            gen_id,
                            current_gen,
                            stop_flag,
                            ui_tx_bg,
                        );
                    });
            }
            Ok(ExportCommand::PickImageOverlay) => {
                if let Some(path) = rfd::FileDialog::new()
                    .set_title("Selecionar Imagem para Camada Superior")
                    .add_filter("Imagens", &["png", "jpg", "jpeg", "webp", "bmp"])
                    .pick_file()
                {
                    let _ =
                        ui_tx.try_send(BackendUiEvent::ImageOverlayPicked { source_path: path });
                }
            }
            Ok(ExportCommand::PickPipOverlay) => {
                if let Some(path) = rfd::FileDialog::new()
                    .set_title("Selecionar Vídeo Secundário (PiP)")
                    .add_filter("Vídeos", &["mp4", "mov", "mkv", "avi"])
                    .pick_file()
                {
                    let duration_ms = probe_video_duration_ms(&path).unwrap_or(4_000).max(500);
                    let initial_frame =
                        extract_video_preview_frame_at(&path, 0, PIP_PREVIEW_W, PIP_PREVIEW_H);
                    let _ = ui_tx.try_send(BackendUiEvent::PipOverlayPicked {
                        source_path: path,
                        duration_ms,
                        initial_frame,
                    });
                }
            }
            Ok(ExportCommand::ImportDroppedFiles { paths }) => {
                let mut video_paths: Vec<PathBuf> = Vec::new();
                let mut image_paths: Vec<PathBuf> = Vec::new();
                let mut audio_paths: Vec<PathBuf> = Vec::new();

                for path in paths {
                    if !path.is_file() {
                        continue;
                    }
                    match classify_dropped_media_path(&path) {
                        Some(DroppedMediaKind::Video) => video_paths.push(path),
                        Some(DroppedMediaKind::Image) => image_paths.push(path),
                        Some(DroppedMediaKind::Audio) => audio_paths.push(path),
                        None => {}
                    }
                }

                if video_paths.is_empty() && image_paths.is_empty() && audio_paths.is_empty() {
                    continue;
                }

                let gen_id = project_load_gen.load(Ordering::Acquire);
                let current_gen = Arc::clone(&project_load_gen);
                let stop_flag = Arc::clone(&stop);
                let ui_tx_bg = ui_tx.clone();
                let weak_ui = weak.clone();

                let _ = thread::Builder::new()
                    .name("nitiscut-drop-import-worker".to_owned())
                    .spawn(move || {
                        // 1. Images -> upper overlay layers
                        for path in image_paths {
                            if stop_flag.load(Ordering::Relaxed)
                                || current_gen.load(Ordering::Acquire) != gen_id
                            {
                                return;
                            }
                            let _ = ui_tx_bg
                                .send(BackendUiEvent::ImageOverlayPicked { source_path: path });
                        }

                        // 2. Videos -> base magnetic track (with filmstrip & waveform extraction)
                        if !video_paths.is_empty() {
                            let first_path = video_paths.first().cloned();
                            let mut clips: Vec<(
                                PathBuf,
                                u64,
                                Option<SharedPixelBuffer<Rgb8Pixel>>,
                            )> = Vec::with_capacity(video_paths.len());
                            let mut missing_filmstrips: Vec<(PathBuf, u64)> = Vec::new();

                            for path in video_paths {
                                if stop_flag.load(Ordering::Relaxed)
                                    || current_gen.load(Ordering::Acquire) != gen_id
                                {
                                    return;
                                }
                                let duration_ms = probe_video_duration_ms(&path).unwrap_or(10_000);
                                let cached_strip = load_cached_clip_filmstrip(&path, duration_ms);
                                if cached_strip.is_none() {
                                    missing_filmstrips.push((path.clone(), duration_ms));
                                }
                                clips.push((path, duration_ms, cached_strip));
                            }

                            if !clips.is_empty()
                                && !stop_flag.load(Ordering::Relaxed)
                                && current_gen.load(Ordering::Acquire) == gen_id
                                && ui_tx_bg
                                    .send(BackendUiEvent::VideosImported { clips })
                                    .is_ok()
                            {
                                if let Some(preview_path) = first_path {
                                    let preview_gen = Arc::clone(&current_gen);
                                    let preview_stop = Arc::clone(&stop_flag);
                                    let weak_preview = weak_ui.clone();
                                    let _ = thread::Builder::new()
                                        .name("nitiscut-drop-preview".to_owned())
                                        .spawn(move || {
                                            if preview_stop.load(Ordering::Relaxed)
                                                || preview_gen.load(Ordering::Acquire) != gen_id
                                            {
                                                return;
                                            }
                                            if let Some(buf) = extract_video_preview_frame_at(
                                                &preview_path,
                                                0,
                                                EDITOR_PREVIEW_W,
                                                EDITOR_PREVIEW_H,
                                            ) {
                                                if preview_stop.load(Ordering::Relaxed)
                                                    || preview_gen.load(Ordering::Acquire) != gen_id
                                                {
                                                    return;
                                                }
                                                let _ = slint::invoke_from_event_loop(move || {
                                                    if let Some(win) = weak_preview.upgrade() {
                                                        win.set_editor_frame(Image::from_rgb8(buf));
                                                        win.set_has_editor_frame(true);
                                                        win.set_editor_past_video(false);
                                                    }
                                                });
                                            }
                                        });
                                }

                                let wf_paths: Vec<PathBuf> =
                                    missing_filmstrips.iter().map(|(p, _)| p.clone()).collect();
                                spawn_parallel_clip_filmstrips(
                                    missing_filmstrips,
                                    gen_id,
                                    Arc::clone(&current_gen),
                                    Arc::clone(&stop_flag),
                                    ui_tx_bg.clone(),
                                );
                                spawn_audio_waveform_extraction(
                                    wf_paths,
                                    gen_id,
                                    Arc::clone(&current_gen),
                                    Arc::clone(&stop_flag),
                                    ui_tx_bg.clone(),
                                );
                            }
                        }

                        // 3. Audio -> dedicated bottom audio track (with waveform extraction)
                        if !audio_paths.is_empty() {
                            let mut clips = Vec::with_capacity(audio_paths.len());
                            for path in audio_paths {
                                if stop_flag.load(Ordering::Relaxed)
                                    || current_gen.load(Ordering::Acquire) != gen_id
                                {
                                    return;
                                }
                                let duration_ms = probe_video_duration_ms(&path).unwrap_or(10_000);
                                clips.push((path, duration_ms.max(250)));
                            }
                            if !clips.is_empty()
                                && !stop_flag.load(Ordering::Relaxed)
                                && current_gen.load(Ordering::Acquire) == gen_id
                            {
                                let wf_paths: Vec<PathBuf> =
                                    clips.iter().map(|(p, _)| p.clone()).collect();
                                let _ = ui_tx_bg.send(BackendUiEvent::AudiosImported { clips });
                                spawn_audio_waveform_extraction(
                                    wf_paths,
                                    gen_id,
                                    current_gen,
                                    stop_flag,
                                    ui_tx_bg,
                                );
                            }
                        }
                    });
            }
            Ok(ExportCommand::PickExportPath { current_path }) => {
                let weak_ui = weak.clone();
                let _ = thread::Builder::new()
                    .name("nitiscut-export-folder-dialog".to_owned())
                    .spawn(move || {
                        let mut dialog = rfd::FileDialog::new()
                            .set_title("Escolher Pasta de Destino — NitisCut");
                        if let Some(parent) = current_path.parent() {
                            if parent.is_dir() {
                                dialog = dialog.set_directory(parent);
                            }
                        }
                        let file_name = current_path
                            .file_name()
                            .filter(|n| !n.is_empty())
                            .map(std::ffi::OsStr::to_os_string)
                            .unwrap_or_else(|| std::ffi::OsString::from("nitiscut_export.mp4"));

                        let picked_str = dialog.pick_folder().map(|folder| {
                            save_last_export_dir(&folder);
                            let mut dest = folder.join(&file_name);
                            if dest.extension().is_none() {
                                dest.set_extension("mp4");
                            }
                            dest.to_string_lossy().into_owned()
                        });

                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(win) = weak_ui.upgrade() {
                                win.set_is_picking_export_path(false);
                                win.set_export_modal_open(true);
                                if let Some(path_str) = picked_str {
                                    win.set_export_output_path(SharedString::from(path_str));
                                    win.set_export_completed(false);
                                    win.set_export_error(SharedString::new());
                                }
                            }
                        });
                    });
            }
            Ok(ExportCommand::CancelExport) => {
                export_cancel.store(true, Ordering::Release);
            }
            Ok(ExportCommand::CancelAutoEdit) => {
                auto_edit_cancel.store(true, Ordering::Release);
            }
            Ok(ExportCommand::StartAutoEdit {
                clip_ids,
                windows,
                config,
                original_duration_ms,
            }) => {
                auto_edit_cancel.store(false, Ordering::Release);
                let cancel_flag = Arc::clone(&auto_edit_cancel);
                let stop_flag = Arc::clone(&stop);
                let weak_ui = weak.clone();
                let ui_tx_auto = ui_tx.clone();
                let scan_cache = Arc::clone(&motion_scan_cache);
                let power_auto = power.clone();

                let _ = thread::Builder::new()
                    .name("nitiscut-auto-edit".to_owned())
                    .spawn(move || {
                        let _keep_awake = power_auto.acquire_system("auto_edit");
                        let auto_edit_started = Instant::now();
                        let scanner = FfmpegMotionScanner::default();
                        let total_clips = windows.len();
                        let total_raw_ms: u64 = windows
                            .iter()
                            .map(SourceClipWindow::raw_duration_ms)
                            .sum::<u64>()
                            .max(1);

                        crate::diagnostics::log_memory_checkpoint(
                            crate::diagnostics::LogCategory::AutoEdit,
                            "auto_edit_start",
                        );
                        tracing::info!(
                            target: "nitiscut::auto_edit",
                            total_clips,
                            total_raw_ms,
                            original_duration_ms,
                            mode = ?config.mode,
                            speed = config.speed.value(),
                            target_duration = ?config.target_duration,
                            sensitivity = ?config.sensitivity,
                            mute_audio = config.mute_original_audio,
                            "starting automatic edit analysis"
                        );

                        // 1. Resolve cached takes upfront so only uncached clips hit FFmpeg.
                        let mut samples_slots: Vec<Option<Vec<MotionSample>>> =
                            vec![None; total_clips];
                        let mut uncached_indices: Vec<usize> = Vec::new();
                        let mut initial_done_ms: u64 = 0;

                        for (idx, win_clip) in windows.iter().enumerate() {
                            if let Some(cached) = lookup_cached_motion(
                                &scan_cache,
                                &win_clip.source_path,
                                win_clip.in_ms,
                                win_clip.out_ms,
                            ) {
                                samples_slots[idx] = Some(cached);
                                initial_done_ms =
                                    initial_done_ms.saturating_add(win_clip.raw_duration_ms());
                            } else {
                                uncached_indices.push(idx);
                            }
                        }

                        let cached_done_ms = initial_done_ms;
                        let uncached_total_ms = total_raw_ms.saturating_sub(cached_done_ms).max(1);
                        let mut eta_estimator =
                            EtaEstimator::new(uncached_total_ms as f64, Instant::now());
                        let mut max_displayed_frac =
                            ((cached_done_ms as f64 / total_raw_ms as f64) * 0.95)
                                .clamp(0.0, 0.95) as f32;

                        // 1b. Consolidate multiple cuts from the SAME source file into a single
                        //     parallel scan of [min_in, max_out] whenever >= 4 takes share a file
                        //     and cover >= 35% of that span (avoids spawning 500+ FFmpeg processes
                        //     on the same 3h file).
                        let mut by_source: HashMap<PathBuf, Vec<usize>> = HashMap::new();
                        for &idx in &uncached_indices {
                            by_source
                                .entry(windows[idx].source_path.clone())
                                .or_default()
                                .push(idx);
                        }
                        let mut consolidated_groups: Vec<(PathBuf, u64, u64, Vec<usize>)> =
                            Vec::new();
                        let mut pending_indices: Vec<usize> = Vec::new();
                        for (path, indices) in by_source {
                            if indices.len() >= 4 {
                                let min_in = indices
                                    .iter()
                                    .map(|&i| windows[i].in_ms)
                                    .min()
                                    .unwrap_or(0);
                                let max_out = indices
                                    .iter()
                                    .map(|&i| windows[i].out_ms)
                                    .max()
                                    .unwrap_or(min_in);
                                let span_ms = max_out.saturating_sub(min_in).max(1);
                                let covered_ms: u64 = indices
                                    .iter()
                                    .map(|&i| windows[i].raw_duration_ms())
                                    .sum();
                                if covered_ms.saturating_mul(100) / span_ms >= 35 {
                                    consolidated_groups.push((path, min_in, max_out, indices));
                                    continue;
                                }
                            }
                            pending_indices.extend(indices);
                        }
                        pending_indices.sort_unstable();

                        tracing::info!(
                            target: "nitiscut::auto_edit",
                            cached_clips = total_clips.saturating_sub(uncached_indices.len()),
                            uncached_clips = uncached_indices.len(),
                            cached_ms = cached_done_ms,
                            uncached_ms = uncached_total_ms,
                            consolidated_groups = consolidated_groups.len(),
                            pending_clips = pending_indices.len(),
                            "auto-edit scan plan prepared"
                        );

                        let mut scan_err: Option<String> = None;

                        if !consolidated_groups.is_empty() {
                            let mut last_ui_push = Instant::now()
                                .checked_sub(Duration::from_millis(500))
                                .unwrap_or_else(Instant::now);

                            for (src_path, min_in, max_out, group_indices) in consolidated_groups {
                                if cancel_flag.load(Ordering::Relaxed)
                                    || stop_flag.load(Ordering::Relaxed)
                                {
                                    break;
                                }
                                let span_ms = max_out.saturating_sub(min_in).max(1);
                                let group_covered_ms: u64 = group_indices
                                    .iter()
                                    .map(|&i| windows[i].raw_duration_ms())
                                    .sum();
                                let group_count = group_indices.len();
                                tracing::info!(
                                    target: "nitiscut::auto_edit",
                                    source = %src_path.display(),
                                    group_count,
                                    min_in_ms = min_in,
                                    max_out_ms = max_out,
                                    span_ms,
                                    "scanning consolidated take group"
                                );

                                let mut on_group_progress = |scanned_ms: u64| {
                                    if stop_flag.load(Ordering::Relaxed) {
                                        cancel_flag.store(true, Ordering::Release);
                                        return;
                                    }
                                    let now = Instant::now();
                                    if now.duration_since(last_ui_push) < Duration::from_millis(120)
                                    {
                                        return;
                                    }
                                    last_ui_push = now;

                                    let mapped_ms = ((scanned_ms as f64 / span_ms as f64)
                                        .clamp(0.0, 1.0)
                                        * group_covered_ms as f64)
                                        .round()
                                        as u64;
                                    let global_done = initial_done_ms.saturating_add(mapped_ms);
                                    let work_done = global_done.saturating_sub(cached_done_ms);
                                    let raw_frac =
                                        ((global_done as f64 / total_raw_ms as f64) * 0.95)
                                            .clamp(0.0, 0.95) as f32;
                                    max_displayed_frac = max_displayed_frac.max(raw_frac);
                                    let frac = max_displayed_frac;
                                    let eta_label = match eta_estimator.update(work_done as f64, now)
                                    {
                                        Some(rem) => format_eta_remaining(rem),
                                        None => "Calculando tempo...".to_owned(),
                                    };
                                    let stage = format!(
                                        "Analisando vídeo base ({group_count} takes em paralelo)..."
                                    );
                                    let w = weak_ui.clone();
                                    let _ = slint::invoke_from_event_loop(move || {
                                        if let Some(win) = w.upgrade() {
                                            win.set_auto_edit_progress(frac);
                                            win.set_auto_edit_eta_label(SharedString::from(
                                                eta_label,
                                            ));
                                            win.set_auto_edit_stage_label(SharedString::from(
                                                stage,
                                            ));
                                        }
                                    });
                                };

                                match scanner.scan_clip_motion(
                                    &src_path,
                                    min_in,
                                    max_out,
                                    DEFAULT_SCAN_FPS,
                                    &cancel_flag,
                                    &mut on_group_progress,
                                ) {
                                    Ok(all_samples) => {
                                        store_cached_motion(
                                            &scan_cache,
                                            &src_path,
                                            min_in,
                                            max_out,
                                            &all_samples,
                                        );
                                        for &idx in &group_indices {
                                            let w = &windows[idx];
                                            let start_pos = all_samples
                                                .partition_point(|s| s.timestamp_ms < w.in_ms);
                                            let end_pos = all_samples
                                                .partition_point(|s| s.timestamp_ms <= w.out_ms);
                                            samples_slots[idx] =
                                                Some(all_samples[start_pos..end_pos].to_vec());
                                        }
                                        initial_done_ms =
                                            initial_done_ms.saturating_add(group_covered_ms);
                                    }
                                    Err(err) => {
                                        scan_err = Some(err.to_string());
                                        break;
                                    }
                                }
                            }
                        }

                        // 2. Scan remaining uncached clips: parallel worker pool across takes when
                        //    multiple takes are pending, or single-clip internal chunking when 1.
                        if scan_err.is_none()
                            && !cancel_flag.load(Ordering::Relaxed)
                            && !stop_flag.load(Ordering::Relaxed)
                            && !pending_indices.is_empty()
                        {
                            scan_err = if pending_indices.len() <= 1 {
                            let mut last_ui_push = Instant::now()
                                .checked_sub(Duration::from_millis(500))
                                .unwrap_or_else(Instant::now);
                            let mut err_out: Option<String> = None;

                            for &idx in &pending_indices {
                                if cancel_flag.load(Ordering::Relaxed)
                                    || stop_flag.load(Ordering::Relaxed)
                                {
                                    break;
                                }
                                let win_clip = &windows[idx];
                                let clip_num = idx + 1;
                                let mut on_progress = |clip_scanned_ms: u64| {
                                    if stop_flag.load(Ordering::Relaxed) {
                                        cancel_flag.store(true, Ordering::Release);
                                        return;
                                    }
                                    let now = Instant::now();
                                    if now.duration_since(last_ui_push) < Duration::from_millis(120)
                                    {
                                        return;
                                    }
                                    last_ui_push = now;

                                    let global_done =
                                        initial_done_ms.saturating_add(clip_scanned_ms);
                                    let work_done = global_done.saturating_sub(cached_done_ms);
                                    let raw_frac =
                                        ((global_done as f64 / total_raw_ms as f64) * 0.95)
                                            .clamp(0.0, 0.95) as f32;
                                    max_displayed_frac = max_displayed_frac.max(raw_frac);
                                    let frac = max_displayed_frac;
                                    let eta_label = match eta_estimator.update(work_done as f64, now)
                                    {
                                        Some(rem) => format_eta_remaining(rem),
                                        None => "Calculando tempo...".to_owned(),
                                    };
                                    let stage =
                                        format!("Analisando take {clip_num} de {total_clips}...");
                                    let w = weak_ui.clone();
                                    let _ = slint::invoke_from_event_loop(move || {
                                        if let Some(win) = w.upgrade() {
                                            win.set_auto_edit_progress(frac);
                                            win.set_auto_edit_eta_label(SharedString::from(
                                                eta_label,
                                            ));
                                            win.set_auto_edit_stage_label(SharedString::from(
                                                stage,
                                            ));
                                        }
                                    });
                                };

                                match scanner.scan_clip_motion(
                                    &win_clip.source_path,
                                    win_clip.in_ms,
                                    win_clip.out_ms,
                                    DEFAULT_SCAN_FPS,
                                    &cancel_flag,
                                    &mut on_progress,
                                ) {
                                    Ok(samples) => {
                                        store_cached_motion(
                                            &scan_cache,
                                            &win_clip.source_path,
                                            win_clip.in_ms,
                                            win_clip.out_ms,
                                            &samples,
                                        );
                                        samples_slots[idx] = Some(samples);
                                    }
                                    Err(err) => {
                                        err_out = Some(err.to_string());
                                        break;
                                    }
                                }
                            }
                            err_out
                        } else {
                            use std::sync::atomic::AtomicUsize;

                            struct ScanJob {
                                clip_idx: usize,
                                chunk_in_ms: u64,
                                chunk_out_ms: u64,
                                prefer_keyframes: bool,
                            }

                            let batch_is_long = total_raw_ms >= 90_000;
                            let max_workers = recommended_scan_worker_count();

                            // Flatten every pending clip (splitting long clips into parallel chunks)
                            // into a single unified work queue so ALL workers stay busy until the end,
                            // avoiding the throughput cliff when short takes finish before a long take.
                            let mut jobs: Vec<ScanJob> = Vec::new();
                            let remaining_chunks_per_clip: Vec<AtomicUsize> =
                                (0..total_clips).map(|_| AtomicUsize::new(0)).collect();

                            for &clip_idx in &pending_indices {
                                let win_clip = &windows[clip_idx];
                                let clip_dur = win_clip.raw_duration_ms();
                                let prefer_keyframes =
                                    clip_dur >= 30_000 || (batch_is_long && clip_dur >= 8_000);
                                let chunks =
                                    plan_scan_chunks(win_clip.in_ms, win_clip.out_ms, max_workers);
                                remaining_chunks_per_clip[clip_idx]
                                    .store(chunks.len(), Ordering::Relaxed);
                                for (chunk_in_ms, chunk_out_ms) in chunks {
                                    jobs.push(ScanJob {
                                        clip_idx,
                                        chunk_in_ms,
                                        chunk_out_ms,
                                        prefer_keyframes,
                                    });
                                }
                            }

                            let worker_count = max_workers.min(jobs.len()).max(1);
                            tracing::info!(
                                target: "nitiscut::auto_edit",
                                jobs_count = jobs.len(),
                                worker_count,
                                batch_is_long,
                                "launching parallel auto-edit scan pool"
                            );
                            let next_job = AtomicUsize::new(0);
                            let completed_takes =
                                AtomicUsize::new(total_clips.saturating_sub(pending_indices.len()));
                            let shared_slots: Mutex<Vec<Option<Vec<MotionSample>>>> =
                                Mutex::new(samples_slots);
                            let clip_sample_parts: Mutex<Vec<Vec<MotionSample>>> =
                                Mutex::new(vec![Vec::new(); total_clips]);
                            let first_error: Mutex<Option<String>> = Mutex::new(None);
                            let (prog_tx, prog_rx) = std::sync::mpsc::channel::<(usize, u64)>();

                            std::thread::scope(|scope| {
                                for _ in 0..worker_count {
                                    let tx = prog_tx.clone();
                                    let next_ref = &next_job;
                                    let done_ref = &completed_takes;
                                    let jobs_ref = &jobs;
                                    let remaining_ref = &remaining_chunks_per_clip;
                                    let windows_ref = &windows;
                                    let slots_ref = &shared_slots;
                                    let parts_ref = &clip_sample_parts;
                                    let err_ref = &first_error;
                                    let cancel_ref = &cancel_flag;
                                    let stop_ref = &stop_flag;
                                    let cache_ref = &scan_cache;

                                    scope.spawn(move || loop {
                                        if cancel_ref.load(Ordering::Relaxed)
                                            || stop_ref.load(Ordering::Relaxed)
                                        {
                                            cancel_ref.store(true, Ordering::Release);
                                            break;
                                        }
                                        let job_idx = next_ref.fetch_add(1, Ordering::Relaxed);
                                        let Some(job) = jobs_ref.get(job_idx) else {
                                            break;
                                        };
                                        let win_clip = &windows_ref[job.clip_idx];
                                        let chunk_dur =
                                            job.chunk_out_ms.saturating_sub(job.chunk_in_ms);
                                        let mut last_sent = Instant::now()
                                            .checked_sub(Duration::from_millis(200))
                                            .unwrap_or_else(Instant::now);

                                        let mut on_chunk_progress = |scanned_ms: u64| {
                                            if stop_ref.load(Ordering::Relaxed) {
                                                cancel_ref.store(true, Ordering::Release);
                                                return;
                                            }
                                            let now = Instant::now();
                                            if scanned_ms == 0
                                                || scanned_ms >= chunk_dur
                                                || now.duration_since(last_sent)
                                                    >= Duration::from_millis(100)
                                            {
                                                last_sent = now;
                                                let _ = tx.send((job_idx, scanned_ms));
                                            }
                                        };

                                        match scanner.scan_chunk_for_pool(
                                            &win_clip.source_path,
                                            job.chunk_in_ms,
                                            job.chunk_out_ms,
                                            DEFAULT_SCAN_FPS,
                                            job.prefer_keyframes,
                                            cancel_ref,
                                            &mut on_chunk_progress,
                                        ) {
                                            Ok(mut chunk_samples) => {
                                                let is_last_chunk_of_clip = remaining_ref
                                                    [job.clip_idx]
                                                    .fetch_sub(1, Ordering::AcqRel)
                                                    == 1;
                                                let finalized =
                                                    if let Ok(mut parts) = parts_ref.lock() {
                                                        parts[job.clip_idx]
                                                            .append(&mut chunk_samples);
                                                        if is_last_chunk_of_clip {
                                                            let mut all = std::mem::take(
                                                                &mut parts[job.clip_idx],
                                                            );
                                                            all.sort_by_key(|s| s.timestamp_ms);
                                                            Some(all)
                                                        } else {
                                                            None
                                                        }
                                                    } else {
                                                        None
                                                    };

                                                if let Some(samples) = finalized {
                                                    store_cached_motion(
                                                        cache_ref,
                                                        &win_clip.source_path,
                                                        win_clip.in_ms,
                                                        win_clip.out_ms,
                                                        &samples,
                                                    );
                                                    if let Ok(mut guard) = slots_ref.lock() {
                                                        guard[job.clip_idx] = Some(samples);
                                                    }
                                                    done_ref.fetch_add(1, Ordering::Relaxed);
                                                }
                                                let _ = tx.send((job_idx, chunk_dur));
                                            }
                                            Err(err) => {
                                                if let Ok(mut guard) = err_ref.lock() {
                                                    if guard.is_none() {
                                                        *guard = Some(err.to_string());
                                                    }
                                                }
                                                cancel_ref.store(true, Ordering::Release);
                                                break;
                                            }
                                        }
                                    });
                                }
                                drop(prog_tx);

                                let mut per_job_ms = vec![0u64; jobs.len()];
                                let mut last_ui_push = Instant::now()
                                    .checked_sub(Duration::from_millis(500))
                                    .unwrap_or_else(Instant::now);

                                loop {
                                    match prog_rx.recv_timeout(Duration::from_millis(250)) {
                                        Ok((job_idx, ms)) => {
                                            if let Some(slot) = per_job_ms.get_mut(job_idx) {
                                                *slot = ms;
                                            }
                                        }
                                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                                            if stop_flag.load(Ordering::Relaxed) {
                                                cancel_flag.store(true, Ordering::Release);
                                            }
                                        }
                                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                                            break;
                                        }
                                    }

                                    let now = Instant::now();
                                    if now.duration_since(last_ui_push) < Duration::from_millis(120)
                                    {
                                        continue;
                                    }
                                    last_ui_push = now;

                                    let jobs_done_ms: u64 = per_job_ms.iter().sum();
                                    let global_done = initial_done_ms.saturating_add(jobs_done_ms);
                                    let work_done = global_done.saturating_sub(cached_done_ms);
                                    let raw_frac =
                                        ((global_done as f64 / total_raw_ms as f64) * 0.95)
                                            .clamp(0.0, 0.95) as f32;
                                    max_displayed_frac = max_displayed_frac.max(raw_frac);
                                    let frac = max_displayed_frac;
                                    let eta_label = match eta_estimator.update(work_done as f64, now)
                                    {
                                        Some(rem) => format_eta_remaining(rem),
                                        None => "Calculando tempo...".to_owned(),
                                    };
                                    let done_count = completed_takes
                                        .load(Ordering::Relaxed)
                                        .saturating_add(1)
                                        .min(total_clips);
                                    let stage = format!(
                                        "Analisando take {done_count} de {total_clips} ({worker_count}x paralelo)..."
                                    );
                                    let w = weak_ui.clone();
                                    let _ = slint::invoke_from_event_loop(move || {
                                        if let Some(win) = w.upgrade() {
                                            win.set_auto_edit_progress(frac);
                                            win.set_auto_edit_eta_label(SharedString::from(
                                                eta_label,
                                            ));
                                            win.set_auto_edit_stage_label(SharedString::from(
                                                stage,
                                            ));
                                        }
                                    });
                                }
                            });

                            samples_slots = shared_slots
                                .into_inner()
                                .unwrap_or_else(|e| e.into_inner());
                            first_error.into_inner().unwrap_or_else(|e| e.into_inner())
                        };
                        }

                        if let Some(err_msg) = scan_err {
                            let was_cancelled = cancel_flag.load(Ordering::Relaxed)
                                || stop_flag.load(Ordering::Relaxed);
                            if was_cancelled {
                                tracing::info!(
                                    target: "nitiscut::auto_edit",
                                    elapsed_ms = auto_edit_started.elapsed().as_millis() as u64,
                                    "auto-edit cancelled during scan"
                                );
                            } else {
                                tracing::error!(
                                    target: "nitiscut::auto_edit",
                                    elapsed_ms = auto_edit_started.elapsed().as_millis() as u64,
                                    error = %err_msg,
                                    "auto-edit scan failed"
                                );
                            }
                            crate::diagnostics::log_memory_checkpoint(
                                crate::diagnostics::LogCategory::AutoEdit,
                                "auto_edit_end",
                            );
                            let msg = if was_cancelled {
                                String::new()
                            } else {
                                err_msg
                            };
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(win) = weak_ui.upgrade() {
                                    win.set_is_auto_editing(false);
                                    win.set_auto_edit_progress(0.0);
                                    win.set_auto_edit_error(SharedString::from(msg));
                                }
                            });
                            return;
                        }

                        if cancel_flag.load(Ordering::Relaxed) || stop_flag.load(Ordering::Relaxed)
                        {
                            tracing::info!(
                                target: "nitiscut::auto_edit",
                                elapsed_ms = auto_edit_started.elapsed().as_millis() as u64,
                                "auto-edit cancelled by user"
                            );
                            crate::diagnostics::log_memory_checkpoint(
                                crate::diagnostics::LogCategory::AutoEdit,
                                "auto_edit_end",
                            );
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(win) = weak_ui.upgrade() {
                                    win.set_is_auto_editing(false);
                                    win.set_auto_edit_progress(0.0);
                                }
                            });
                            return;
                        }

                        let samples_per_clip: Vec<Vec<MotionSample>> = samples_slots
                            .into_iter()
                            .map(|slot| slot.unwrap_or_default())
                            .collect();

                        {
                            let w = weak_ui.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(win) = w.upgrade() {
                                    win.set_auto_edit_progress(0.97);
                                    win.set_auto_edit_eta_label(SharedString::from(
                                        "Finalizando...",
                                    ));
                                    win.set_auto_edit_stage_label(SharedString::from(
                                        "Aplicando cortes na timeline...",
                                    ));
                                }
                            });
                        }

                        match build_auto_edit_plan(
                            &windows,
                            &samples_per_clip,
                            &config,
                            original_duration_ms,
                        ) {
                            Ok(plan) => {
                                tracing::info!(
                                    target: "nitiscut::auto_edit",
                                    elapsed_ms = auto_edit_started.elapsed().as_millis() as u64,
                                    generated_segments = plan.segments.len(),
                                    original_duration_ms = plan.original_duration_ms,
                                    resulting_duration_ms = plan.resulting_duration_ms,
                                    applied_speed = plan.applied_speed.value(),
                                    mute_audio = plan.mute_audio,
                                    "auto-edit plan completed"
                                );
                                crate::diagnostics::log_memory_checkpoint(
                                    crate::diagnostics::LogCategory::AutoEdit,
                                    "auto_edit_end",
                                );
                                let _ = ui_tx_auto.send(BackendUiEvent::AutoEditCompleted {
                                    clip_ids,
                                    windows,
                                    plan,
                                });
                            }
                            Err(err) => {
                                tracing::error!(
                                    target: "nitiscut::auto_edit",
                                    elapsed_ms = auto_edit_started.elapsed().as_millis() as u64,
                                    error = %err,
                                    "auto-edit plan build failed"
                                );
                                crate::diagnostics::log_memory_checkpoint(
                                    crate::diagnostics::LogCategory::AutoEdit,
                                    "auto_edit_end",
                                );
                                let msg = err.to_string();
                                let _ = slint::invoke_from_event_loop(move || {
                                    if let Some(win) = weak_ui.upgrade() {
                                        win.set_is_auto_editing(false);
                                        win.set_auto_edit_progress(0.0);
                                        win.set_auto_edit_error(SharedString::from(msg));
                                    }
                                });
                            }
                        }
                    });
            }
            Ok(ExportCommand::OpenExportFolder { output_path }) => {
                let folder = output_path
                    .parent()
                    .filter(|p| p.is_dir())
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| projects_root.clone());
                open_folder_in_file_manager(&folder);
            }
            Ok(ExportCommand::StartExport {
                timeline,
                preset,
                output_path,
            }) => {
                let final_output = if output_path.as_os_str().is_empty()
                    || output_path == Path::new("nitiscut_export.mp4")
                {
                    match &active_project {
                        Some(ws) => {
                            let _ = ensure_project_dirs(ws);
                            ws.default_export_path()
                        }
                        None => projects_root.join("nitiscut_export.mp4"),
                    }
                } else {
                    if let Some(parent) = output_path.parent() {
                        if !parent.as_os_str().is_empty() {
                            let _ = std::fs::create_dir_all(parent);
                        }
                    }
                    output_path
                };

                export_cancel.store(false, Ordering::Release);
                let cancel_flag = Arc::clone(&export_cancel);
                let stop_flag = Arc::clone(&stop);
                let exporter_clone = exporter.clone();
                let weak_ui = weak.clone();
                let final_output_str = final_output.to_string_lossy().into_owned();
                let power_export = power.clone();

                let _ = thread::Builder::new()
                    .name("nitiscut-export-render".to_owned())
                    .spawn(move || {
                        let _keep_awake = power_export.acquire_system("export");
                        let export_started = Instant::now();
                        crate::diagnostics::log_memory_checkpoint(
                            crate::diagnostics::LogCategory::Export,
                            "export_start",
                        );
                        let weak_prog = weak_ui.clone();
                        let eta_estimator = RefCell::new(EtaEstimator::new(1.0, Instant::now()));
                        let last_reported = std::cell::Cell::new(-1_i32);
                        let last_eta_secs = std::cell::Cell::new(u64::MAX);
                        let combined_cancel = AtomicBool::new(false);

                        tracing::info!(
                            target: "nitiscut::export",
                            preset = preset.name,
                            width = preset.width,
                            height = preset.height,
                            fps = preset.fps,
                            codec = ?preset.video_codec,
                            aspect = ?preset.aspect_ratio,
                            output = %final_output.display(),
                            "starting mp4 export with selected options"
                        );

                        {
                            let enc_label = active_encoder_label(preset.video_codec).to_owned();
                            let w_enc = weak_ui.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(win) = w_enc.upgrade() {
                                    win.set_export_encoder_label(SharedString::from(enc_label));
                                }
                            });
                        }

                        let result = exporter_clone.export_with_progress(
                            &timeline,
                            &preset,
                            &final_output,
                            &cancel_flag,
                            |frac| {
                                if stop_flag.load(Ordering::Relaxed) {
                                    cancel_flag.store(true, Ordering::Release);
                                    combined_cancel.store(true, Ordering::Release);
                                    return;
                                }
                                let pct = (frac * 100.0).round() as i32;
                                let rem_secs = eta_estimator
                                    .borrow_mut()
                                    .update(f64::from(frac), Instant::now())
                                    .unwrap_or(u64::MAX);
                                if pct != last_reported.get() || rem_secs != last_eta_secs.get() {
                                    last_reported.set(pct);
                                    last_eta_secs.set(rem_secs);
                                    let eta_label = if frac >= 0.99 {
                                        "Finalizando...".to_owned()
                                    } else if rem_secs != u64::MAX {
                                        format_eta_remaining(rem_secs)
                                    } else {
                                        "Calculando tempo...".to_owned()
                                    };
                                    let w = weak_prog.clone();
                                    let _ = slint::invoke_from_event_loop(move || {
                                        if let Some(win) = w.upgrade() {
                                            win.set_export_progress(frac);
                                            win.set_export_eta_label(SharedString::from(eta_label));
                                        }
                                    });
                                }
                            },
                        );

                        let was_cancelled = cancel_flag.load(Ordering::Acquire)
                            || combined_cancel.load(Ordering::Acquire);
                        let export_elapsed_ms = export_started.elapsed().as_millis() as u64;
                        crate::diagnostics::log_memory_checkpoint(
                            crate::diagnostics::LogCategory::Export,
                            "export_end",
                        );

                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(win) = weak_ui.upgrade() {
                                win.set_is_exporting(false);
                                match result {
                                    Ok(_report) => {
                                        tracing::info!(
                                            target: "nitiscut::export",
                                            elapsed_ms = export_elapsed_ms,
                                            output = %final_output_str,
                                            "ffmpeg export completed successfully"
                                        );
                                        let final_stem =
                                            extract_export_file_stem(Path::new(&final_output_str));
                                        win.set_export_output_path(SharedString::from(
                                            final_output_str,
                                        ));
                                        win.set_export_file_name(SharedString::from(final_stem));
                                        win.set_export_progress(1.0);
                                        win.set_export_eta_label(SharedString::new());
                                        win.set_export_completed(true);
                                        win.set_export_error(SharedString::new());
                                        win.set_status_kind(2);
                                        win.set_status_label(SharedString::from("EXPORTED"));
                                    }
                                    Err(err) => {
                                        win.set_export_progress(0.0);
                                        win.set_export_eta_label(SharedString::from(
                                            "Calculando tempo...",
                                        ));
                                        win.set_export_completed(false);
                                        if was_cancelled {
                                            tracing::info!(
                                                target: "nitiscut::export",
                                                elapsed_ms = export_elapsed_ms,
                                                "ffmpeg export cancelled by user"
                                            );
                                            win.set_export_error(SharedString::new());
                                        } else {
                                            tracing::error!(
                                                target: "nitiscut::export",
                                                elapsed_ms = export_elapsed_ms,
                                                error = %err,
                                                "ffmpeg export failed"
                                            );
                                            let friendly = match err {
                                                nitiscut_domain::DomainError::PortFailure(msg) => {
                                                    msg
                                                }
                                                other => other.to_string(),
                                            };
                                            win.set_export_error(SharedString::from(friendly));
                                        }
                                    }
                                }
                            }
                        });
                    });
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        }
    }
}

/// Polls completed backend events on the UI thread and updates [`EditorSession`] & UI models.
pub fn drain_backend_events(
    window: &MainWindow,
    session: &Rc<RefCell<EditorSession>>,
    active_project: &Rc<RefCell<Option<ProjectWorkspace>>>,
    last_saved_timeline: &Rc<RefCell<Option<Timeline>>>,
    rx: &Receiver<BackendUiEvent>,
    export_tx: &Sender<ExportCommand>,
) {
    let export_vm = ExportViewModel::default();
    while let Ok(ev) = rx.try_recv() {
        match ev {
            BackendUiEvent::TakeRecorded {
                output_path,
                duration_ms,
                filmstrip,
            } => {
                let file_name = output_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "take.mp4".to_owned());
                window.set_last_saved_label(SharedString::from(format!(
                    "✓ Salvo: takes/{file_name}"
                )));
                window.set_last_saved_is_ok(true);

                if let Some(buf) = filmstrip {
                    register_clip_filmstrip(output_path.clone(), buf);
                }

                // Append recorded take to project timeline WITHOUT forcing mode switch!
                if let Ok(clip) = VideoClip::new(output_path, 0, duration_ms) {
                    let mut ed = session.borrow_mut();
                    ed.append_video_clip(clip);
                    sync_editor_ui(window, &ed, &export_vm);
                }
            }
            BackendUiEvent::RecordingNotice { message, is_ok } => {
                window.set_last_saved_label(SharedString::from(message));
                window.set_last_saved_is_ok(is_ok);
            }
            BackendUiEvent::AudiosImported { clips } => {
                let mut ed = session.borrow_mut();
                let mut cursor_ms = ed.playhead().as_u64();
                let mut added_any = false;
                for (source_path, duration_ms) in clips {
                    if let Ok(audio_clip) =
                        AudioClip::new(source_path, cursor_ms, duration_ms, false)
                    {
                        ed.attach_audio_clip(audio_clip);
                        cursor_ms = cursor_ms.saturating_add(duration_ms);
                        added_any = true;
                    }
                }
                if added_any {
                    let last_idx = ed.timeline().audio_track.clips().len().saturating_sub(1);
                    let _ = ed.select_audio_clip_at(last_idx);
                    sync_editor_ui(window, &ed, &export_vm);
                }
            }
            BackendUiEvent::VideosImported { clips } => {
                let mut ed = session.borrow_mut();
                let mut added_any = false;
                for (output_path, duration_ms, filmstrip) in clips {
                    if let Some(buf) = filmstrip {
                        register_clip_filmstrip(output_path.clone(), buf);
                    }
                    if let Ok(clip) = VideoClip::new(output_path, 0, duration_ms) {
                        ed.append_video_clip(clip);
                        added_any = true;
                    }
                }
                if added_any {
                    sync_editor_ui(window, &ed, &export_vm);
                    let _ = export_tx.try_send(ExportCommand::SeekPreview {
                        timeline: ed.timeline().clone(),
                        position_ms: ed.playhead().as_u64(),
                    });
                }
            }
            BackendUiEvent::ImageOverlayPicked { source_path } => {
                let mut ed = session.borrow_mut();
                let start = ed.playhead().as_u64();
                if let Ok(item) = OverlayItem::new(
                    start,
                    3_000,
                    OverlayPosition::centered(),
                    OverlayContent::Image { source_path },
                ) {
                    let layer_num = ed.overlay_layer_ids().len() + 1;
                    let ev = ed.add_overlay_on_new_layer(format!("Imagem {layer_num}"), item);
                    if let DomainEvent::OverlayAdded { overlay_id, .. } = ev {
                        let _ = ed.select_overlay(overlay_id);
                    }
                    window.set_inspector_open(true);
                    sync_editor_ui(window, &ed, &export_vm);
                }
            }
            BackendUiEvent::PipOverlayPicked {
                source_path,
                duration_ms,
                initial_frame,
            } => {
                if let Some(buf) = initial_frame {
                    register_pip_frame(source_path.clone(), Image::from_rgb8(buf));
                }
                let mut ed = session.borrow_mut();
                let start = ed.playhead().as_u64();
                let pip_dur = duration_ms.clamp(1_000, 10_000);
                if let Ok(item) = OverlayItem::new(
                    start,
                    pip_dur,
                    OverlayPosition::centered(),
                    OverlayContent::PipVideo {
                        source_path,
                        in_ms: 0,
                        out_ms: pip_dur,
                        muted: true,
                    },
                ) {
                    let layer_num = ed.overlay_layer_ids().len() + 1;
                    let ev = ed.add_overlay_on_new_layer(format!("PiP {layer_num}"), item);
                    if let DomainEvent::OverlayAdded { overlay_id, .. } = ev {
                        let _ = ed.select_overlay(overlay_id);
                    }
                    window.set_inspector_open(true);
                    sync_editor_ui(window, &ed, &export_vm);
                }
            }
            BackendUiEvent::ProjectLoaded {
                project,
                saved_timeline,
                takes,
                cached_strips,
                target_mode,
            } => {
                window.set_is_opening_project(false);
                // Flush pending edits & view state from any previously open project before switching
                if let Some(prev_ws) = active_project.borrow().as_ref() {
                    let prev_ed = session.borrow();
                    let mut prev_tl = prev_ed.timeline().clone();
                    capture_timeline_view_state(window, &prev_ed, &mut prev_tl);
                    if last_saved_timeline.borrow().as_ref() != Some(&prev_tl) {
                        save_project_timeline(prev_ws, &prev_tl);
                    }
                }

                for (path, buf) in cached_strips {
                    register_clip_filmstrip(path, buf);
                }

                let new_timeline = if let Some(restored) = saved_timeline {
                    restored
                } else {
                    let mut tl = Timeline::new();
                    for (path, dur, strip) in takes {
                        if let Some(buf) = strip {
                            register_clip_filmstrip(path.clone(), buf);
                        }
                        if let Ok(clip) = VideoClip::new(path, 0, dur) {
                            tl.base_track.append_clip(clip);
                        }
                    }
                    tl
                };
                let restored_playhead_ms = new_timeline.saved_playhead_ms;
                let restored_zoom = new_timeline
                    .saved_timeline_zoom
                    .filter(|z| z.is_finite())
                    .map_or(16.0, |z| z.clamp(0.05, 240.0));
                let has_saved_scroll = new_timeline
                    .saved_timeline_scroll_x
                    .is_some_and(|x| x.is_finite());
                let restored_scroll_x = new_timeline
                    .saved_timeline_scroll_x
                    .filter(|x| x.is_finite())
                    .map_or(0.0, |x| x.max(0.0));

                let mut ed = session.borrow_mut();
                *ed = EditorSession::new(new_timeline);
                if restored_playhead_ms > 0 {
                    ed.seek(TimecodeMs::new(restored_playhead_ms));
                }
                sync_editor_ui(window, &ed, &export_vm);

                window.set_timeline_px_per_sec(restored_zoom);
                window.set_timeline_scroll_x(restored_scroll_x);
                window.set_timeline_has_saved_scroll(has_saved_scroll);

                let mut initial_saved_tl = ed.timeline().clone();
                initial_saved_tl.saved_playhead_ms = ed.playhead().as_u64();
                *active_project.borrow_mut() = Some(project.clone());
                *last_saved_timeline.borrow_mut() = Some(initial_saved_tl);

                window.set_active_project_name(SharedString::from(project.name.as_str()));
                window.set_project_save_status(0);
                let saved_at = std::fs::metadata(project.project_file_path())
                    .and_then(|m| m.modified())
                    .ok()
                    .map(format_saved_timestamp)
                    .unwrap_or_default();
                window.set_project_last_saved_at(SharedString::from(saved_at));
                window.set_new_project_name(SharedString::new());
                window.set_active_project_dir(SharedString::from(
                    project.takes_dir().to_string_lossy().as_ref(),
                ));
                window.set_last_saved_label(SharedString::new());
                window.set_last_saved_is_ok(false);
                let pref_export = preferred_export_path_for_project(&project);
                window.set_export_output_path(SharedString::from(
                    pref_export.to_string_lossy().as_ref(),
                ));
                window.set_export_file_name(SharedString::from(extract_export_file_stem(
                    &pref_export,
                )));
                window.set_active_mode(target_mode);
                window.set_timeline_reveal_seq(window.get_timeline_reveal_seq().wrapping_add(1));

                if target_mode == 2 && !ed.timeline().base_track.is_empty() {
                    let _ = export_tx.try_send(ExportCommand::SeekPreview {
                        timeline: ed.timeline().clone(),
                        position_ms: ed.playhead().as_u64(),
                    });
                }
            }
            BackendUiEvent::ActiveProjectRenamed {
                old_root,
                new_project,
            } => {
                let mut ed = session.borrow_mut();
                ed.rebase_media_paths(&old_root, &new_project.root_dir);
                sync_editor_ui(window, &ed, &export_vm);
                let mut tl = ed.timeline().clone();
                capture_timeline_view_state(window, &ed, &mut tl);
                save_project_timeline(&new_project, &tl);
                window.set_project_last_saved_at(SharedString::from(format_saved_timestamp(
                    std::time::SystemTime::now(),
                )));
                *active_project.borrow_mut() = Some(new_project);
                *last_saved_timeline.borrow_mut() = Some(tl);
            }
            BackendUiEvent::ProjectsRefreshed { root_dir, projects } => {
                window.set_projects_root_label(SharedString::from(
                    root_dir.to_string_lossy().as_ref(),
                ));
                let cards: Vec<ProjectCardItem> = projects
                    .into_iter()
                    .map(|(orig_idx, scanned)| {
                        let p = scanned.summary;
                        let folder_name = p
                            .root_dir
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| p.root_dir.to_string_lossy().into_owned());
                        let (has_thumbnail, thumbnail) = match scanned.thumbnail {
                            Some(buf) => (true, Image::from_rgb8(buf)),
                            None => (false, Image::default()),
                        };
                        ProjectCardItem {
                            index: orig_idx as i32,
                            name: SharedString::from(p.name.as_str()),
                            path_label: SharedString::from(folder_name),
                            resolution_label: SharedString::from(scanned.resolution_label.as_str()),
                            is_vertical: scanned.is_vertical,
                            clips_label: SharedString::from(scanned.clips_label.as_str()),
                            updated_label: SharedString::from(scanned.updated_label.as_str()),
                            has_takes: p.take_count > 0,
                            has_thumbnail,
                            thumbnail,
                        }
                    })
                    .collect();
                window.set_projects(ModelRc::new(VecModel::from(cards)));
            }
            BackendUiEvent::ProjectThumbnailReady {
                folder_name,
                resolution_label,
                thumbnail,
            } => {
                let model = window.get_projects();
                if let Some(vec_model) = model.as_any().downcast_ref::<VecModel<ProjectCardItem>>()
                {
                    for row in 0..vec_model.row_count() {
                        if let Some(mut item) = vec_model.row_data(row) {
                            if item.path_label.as_str() == folder_name {
                                if let Some(buf) = thumbnail {
                                    item.thumbnail = Image::from_rgb8(buf);
                                    item.has_thumbnail = true;
                                }
                                if !item.is_vertical && !resolution_label.is_empty() {
                                    item.resolution_label =
                                        SharedString::from(resolution_label.as_str());
                                }
                                vec_model.set_row_data(row, item);
                                break;
                            }
                        }
                    }
                }
            }
            BackendUiEvent::ClipsMerged {
                replaced_ids,
                merged_clip,
                filmstrip,
            } => {
                window.set_is_merging(false);
                if let Some(buf) = filmstrip {
                    register_clip_filmstrip(merged_clip.source_path.clone(), buf);
                }
                let mut ed = session.borrow_mut();
                if ed
                    .replace_clips_with_merged(&replaced_ids, merged_clip)
                    .is_ok()
                {
                    sync_editor_ui(window, &ed, &export_vm);
                    let _ = export_tx.try_send(ExportCommand::SeekPreview {
                        timeline: ed.timeline().clone(),
                        position_ms: ed.playhead().as_u64(),
                    });
                }
            }
            BackendUiEvent::ClipsMergeFailed => {
                window.set_is_merging(false);
            }
            BackendUiEvent::AutoEditCompleted {
                clip_ids,
                windows,
                plan,
            } => {
                window.set_is_auto_editing(false);
                let mut ed = session.borrow_mut();
                match ed.apply_auto_edit_plan(&clip_ids, &windows, &plan) {
                    Ok(summary) => {
                        sync_editor_ui(window, &ed, &export_vm);
                        let _ = export_tx.try_send(ExportCommand::SeekPreview {
                            timeline: ed.timeline().clone(),
                            position_ms: ed.playhead().as_u64(),
                        });
                        let mode_name = match plan.mode {
                            nitiscut_domain::AutoEditMode::Timelapse => "Timelapse",
                            nitiscut_domain::AutoEditMode::SpeedDrawing => "Speed Drawing",
                        };
                        let label = format!(
                            "{mode_name} · {} → {} · {} trechos em {:.1}x",
                            format_compact_duration(summary.original_duration_ms),
                            format_compact_duration(summary.resulting_duration_ms),
                            summary.segment_count,
                            summary.applied_speed,
                        );
                        window.set_auto_edit_progress(1.0);
                        window.set_auto_edit_summary_label(SharedString::from(label));
                        window.set_auto_edit_error(SharedString::new());
                        window.set_auto_edit_completed(true);
                    }
                    Err(err) => {
                        window.set_auto_edit_progress(0.0);
                        window.set_auto_edit_completed(false);
                        window.set_auto_edit_error(SharedString::from(err.to_string()));
                    }
                }
            }
            BackendUiEvent::ClipFilmstripReady { path, filmstrip } => {
                register_clip_filmstrip(path.clone(), filmstrip);
                let ed = session.borrow();
                if ed
                    .timeline()
                    .base_track
                    .clips()
                    .iter()
                    .any(|c| c.source_path == path)
                {
                    sync_editor_ui(window, &ed, &export_vm);
                }
            }
            BackendUiEvent::AudioWaveformReady {
                path,
                duration_ms,
                peaks,
            } => {
                register_audio_waveform(path.clone(), duration_ms, peaks);
                let ed = session.borrow();
                let matches_audio = ed
                    .timeline()
                    .audio_track
                    .clips()
                    .iter()
                    .any(|c| c.source_path == path);
                let matches_base = ed
                    .timeline()
                    .base_track
                    .clips()
                    .iter()
                    .any(|c| c.source_path == path);
                if matches_audio || matches_base {
                    sync_editor_ui(window, &ed, &export_vm);
                }
            }
            BackendUiEvent::CameraProfilesDiscovered {
                profiles,
                selected_index,
            } => {
                let items: Vec<CameraProfileItem> = profiles
                    .iter()
                    .enumerate()
                    .map(|(i, &p)| {
                        let (label, detail) = RecordViewModel::format_profile_item(p);
                        CameraProfileItem {
                            index: i as i32,
                            label: SharedString::from(label),
                            detail: SharedString::from(detail),
                        }
                    })
                    .collect();
                window.set_camera_profiles(ModelRc::new(VecModel::from(items)));
                window.set_selected_profile_index(selected_index as i32);
                if let Some(&sel) = profiles.get(selected_index) {
                    let (label, detail) = RecordViewModel::format_profile_item(sel);
                    window.set_profile_badge(SharedString::from(format!("{label} ({detail})")));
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

fn format_eta_remaining(secs: u64) -> String {
    if secs < 60 {
        format!("Restam ~{secs}s")
    } else {
        let mins = secs / 60;
        let rem = secs % 60;
        format!("Restam ~{mins}m {rem:02}s")
    }
}

fn format_compact_duration(ms: u64) -> String {
    let total_secs = ms / 1000;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours}h {mins:02}m {secs:02}s")
    } else if mins > 0 {
        format!("{mins}m {secs:02}s")
    } else {
        format!("{secs}s")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct MotionCacheFileKey {
    path: PathBuf,
    size_bytes: u64,
    modified_secs: u64,
}

#[derive(Debug, Clone)]
struct CachedMotionEntry {
    in_ms: u64,
    out_ms: u64,
    samples: Vec<MotionSample>,
}

type SharedMotionScanCache = Arc<Mutex<HashMap<MotionCacheFileKey, Vec<CachedMotionEntry>>>>;

const MAX_CACHED_MOTION_FILES: usize = 32;

fn build_motion_cache_key(path: &Path) -> Option<MotionCacheFileKey> {
    let meta = std::fs::metadata(path).ok()?;
    let modified_secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    Some(MotionCacheFileKey {
        path: path.to_path_buf(),
        size_bytes: meta.len(),
        modified_secs,
    })
}

fn lookup_cached_motion(
    cache: &SharedMotionScanCache,
    path: &Path,
    in_ms: u64,
    out_ms: u64,
) -> Option<Vec<MotionSample>> {
    let key = build_motion_cache_key(path)?;
    let guard = cache.lock().ok()?;
    let entries = guard.get(&key)?;
    for entry in entries {
        if entry.in_ms <= in_ms && entry.out_ms >= out_ms {
            let start_pos = entry.samples.partition_point(|s| s.timestamp_ms < in_ms);
            let end_pos = entry.samples.partition_point(|s| s.timestamp_ms <= out_ms);
            if end_pos > start_pos {
                return Some(entry.samples[start_pos..end_pos].to_vec());
            }
        }
    }
    None
}

fn store_cached_motion(
    cache: &SharedMotionScanCache,
    path: &Path,
    in_ms: u64,
    out_ms: u64,
    samples: &[MotionSample],
) {
    if samples.is_empty() {
        return;
    }
    let Some(key) = build_motion_cache_key(path) else {
        return;
    };
    let Ok(mut guard) = cache.lock() else {
        return;
    };
    if guard.len() >= MAX_CACHED_MOTION_FILES && !guard.contains_key(&key) {
        if let Some(first_key) = guard.keys().next().cloned() {
            guard.remove(&first_key);
        }
    }
    let entries = guard.entry(key).or_default();
    if !entries
        .iter()
        .any(|e| e.in_ms <= in_ms && e.out_ms >= out_ms)
    {
        entries.push(CachedMotionEntry {
            in_ms,
            out_ms,
            samples: samples.to_vec(),
        });
    }
}

fn clean_domain_error_message(err: &DomainError) -> String {
    match err {
        DomainError::PortFailure(msg) => msg.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod runtime_audio_tests {
    use super::active_audio_clip_at;
    use nitiscut_domain::{AudioClip, Timeline};
    use std::path::{Path, PathBuf};

    #[test]
    fn active_audio_clip_includes_source_start_ms_after_split_and_trim() {
        let mut tl = Timeline::default();
        let clip = AudioClip::new(PathBuf::from("music.mpeg"), 0, 30_000, false).unwrap();
        let id = clip.id;
        tl.audio_track.add_clip(clip);
        let (_, right_id) = tl.audio_track.split_clip(id, 12_000).unwrap();

        // Playback at 12.5s enters the second half -> must seek to 12.5s in source file (not 0.5s!)
        let (idx, _, offset_ms, remaining_ms, _) = active_audio_clip_at(&tl, 12_500).unwrap();
        assert_eq!(idx, 1);
        assert_eq!(offset_ms, 12_500);
        assert_eq!(remaining_ms, 17_500);

        // Moving the second half to start at 2s on timeline still preserves its 12s source offset
        if let Some(right) = tl.audio_track.clip_mut(right_id) {
            right.start_ms = 2_000;
        }
        let (_, _, moved_offset_ms, _, _) = active_audio_clip_at(&tl, 2_500).unwrap();
        // Clip 0 covers [0..12s) first, so remove clip 0 to test clip 1 at 2.5s
        assert_eq!(moved_offset_ms, 2_500);
        tl.audio_track.remove_clip(id).unwrap();
        let (idx2, _, moved_offset_ms, rem2, _) = active_audio_clip_at(&tl, 2_500).unwrap();
        assert_eq!(idx2, 0);
        assert_eq!(moved_offset_ms, 12_500);
        assert_eq!(rem2, 17_500);
    }

    #[test]
    fn preferred_export_path_reuses_saved_export_directory_when_available() {
        use super::resolve_export_path_with_saved_dir;
        use nitiscut_domain::ProjectWorkspace;

        let project =
            ProjectWorkspace::from_name(Path::new("C:/Projects"), "Pintura Mini").unwrap();
        let existing_dir = std::env::temp_dir();

        let with_saved = resolve_export_path_with_saved_dir(&project, Some(&existing_dir));
        assert_eq!(with_saved, existing_dir.join("Pintura Mini_export.mp4"));

        let missing_dir = existing_dir.join("nitiscut_definitely_nonexistent_dir_99999");
        let with_missing = resolve_export_path_with_saved_dir(&project, Some(&missing_dir));
        assert_eq!(with_missing, project.default_export_path());

        let with_none = resolve_export_path_with_saved_dir(&project, None);
        assert_eq!(with_none, project.default_export_path());
    }
}
