//! Composition Root Runtime Orchestrator (TASK-13, TASK-17).
//!
//! Wires `nitiscut-capture`, `nitiscut-motion`, `nitiscut-media-io`, `nitiscut-editor`,
//! and `nitiscut-ui` together with:
//! - On-demand camera & microphone lifecycle (hardware ON strictly in Record mode).
//! - Continuous multi-take motion recording inside folder-based projects (`takes/take_NNN.mp4`).
//! - Real-time FFmpeg editor playback & frame scrubbing.

use crossbeam_channel::{bounded, select, Receiver, Sender};
use nitiscut_capture::{CpalAudioSource, FrameFanOut, NokhwaVideoSource};
use nitiscut_domain::{
    AudioClip, AudioSource, CaptureProfile, DomainEvent, FrameAnalyzer, MediaExporter,
    MediaRecorder, MotionConfig, MotionState, OverlayContent, OverlayItem, OverlayPosition,
    PixelFormat, ProjectSummary, ProjectWorkspace, TimecodeMs, Timeline, VideoClip, VideoSource,
    VoiceoverRecorder,
};
use nitiscut_editor::EditorSession;
use nitiscut_media_io::{CpalVoiceoverRecorder, FfmpegExporter, FfmpegRecorder};
use nitiscut_motion::MotionDetector;
use nitiscut_ui::export_vm::{ExportCommand, ExportViewModel};
use nitiscut_ui::record_vm::{RecordCommand, RecordViewModel};
use nitiscut_ui::{
    register_clip_filmstrip, register_pip_frame, sync_editor_ui, update_pip_viewport_frame,
    CameraProfileItem, MainWindow, ProjectCardItem,
};
use slint::{Image, ModelRc, Rgb8Pixel, SharedPixelBuffer, SharedString, VecModel, Weak};
use std::cell::RefCell;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const EDITOR_PREVIEW_W: u32 = 960;
const EDITOR_PREVIEW_H: u32 = 540;
const EDITOR_PLAYBACK_FPS: u64 = 24;
const PIP_PREVIEW_W: u32 = 320;
const PIP_PREVIEW_H: u32 = 180;
const FILMSTRIP_TILE_W: u32 = 112;
const FILMSTRIP_TILE_H: u32 = 64;
const FILMSTRIP_TILES: u32 = 5;
const PROJECT_THUMB_W: u32 = 480;
const PROJECT_THUMB_H: u32 = 270;

#[derive(Debug, Clone)]
pub(crate) struct ScannedProject {
    summary: ProjectSummary,
    updated_label: String,
    resolution_label: String,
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
    /// User imported an external `.mp4` inside Edit mode.
    VideoImported {
        output_path: PathBuf,
        duration_ms: u64,
        filmstrip: Option<SharedPixelBuffer<Rgb8Pixel>>,
    },
    /// User picked an image file for an upper overlay layer (RF05, RF06).
    ImageOverlayPicked { source_path: PathBuf },
    /// User picked a secondary video file for a PiP overlay layer (RF05, RF06).
    PipOverlayPicked {
        source_path: PathBuf,
        duration_ms: u64,
        initial_frame: Option<SharedPixelBuffer<Rgb8Pixel>>,
    },
    /// A folder-based project was created or opened; load all its takes and switch to `target_mode`.
    ProjectLoaded {
        project: ProjectWorkspace,
        takes: Vec<(PathBuf, u64, Option<SharedPixelBuffer<Rgb8Pixel>>)>,
        target_mode: i32,
    },
    /// Updated list of saved projects (paired with their original index in cache) for the Projects Hub.
    ProjectsRefreshed {
        root_dir: PathBuf,
        projects: Vec<(usize, ScannedProject)>,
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
    workers: Vec<JoinHandle<()>>,
}

impl AppRuntime {
    /// Starts all background media threads (with camera OFF initially) and returns command channels.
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
        let player_rx_evict = player_rx.clone();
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

        // 4. Projects Manager, Export (FFmpeg) & Synchronized Voiceover (RF10) Worker Thread
        {
            let weak = window_weak;
            let stop = Arc::clone(&shutdown);
            let rec_tx = record_cmd_tx.clone();
            let handle = thread::Builder::new()
                .name("nitiscut-export-worker".to_owned())
                .spawn(move || {
                    run_project_export_and_voiceover_worker(
                        weak,
                        stop,
                        export_cmd_rx,
                        backend_event_tx,
                        rec_tx,
                        player_tx,
                        player_rx_evict,
                        editor_playing,
                    );
                })?;
            workers.push(handle);
        }

        // Trigger initial scan of saved projects for the Projects Hub landing screen
        let _ = export_cmd_tx.try_send(ExportCommand::RefreshProjects);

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
    let out = Command::new("ffprobe")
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
    let vf = format!("scale={w}:{h}:force_original_aspect_ratio=increase,crop={w}:{h}");
    let out = Command::new("ffmpeg")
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
    Some(SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
        &out.stdout[..expected],
        w,
        h,
    ))
}

fn scan_saved_projects_fast(
    root_dir: &Path,
    existing: &[ScannedProject],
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
            let modified = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            let ws = ProjectWorkspace::from_existing_dir(path);
            let takes = list_project_takes(&ws);
            let take_count = takes.len();

            // Reuse cached thumbnail & resolution when the project folder and take count match
            let cached = existing
                .iter()
                .find(|p| p.summary.root_dir == ws.root_dir && p.summary.take_count == take_count);
            let (thumbnail, resolution_label, needs_probe) = match cached {
                Some(prev) if prev.thumbnail.is_some() || take_count == 0 => {
                    (prev.thumbnail.clone(), prev.resolution_label.clone(), None)
                }
                _ => (None, String::new(), takes.first().cloned()),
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
                    resolution_label,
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
    let out = Command::new("ffprobe")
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
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-noaccurate_seek", "-ss", &seek_secs, "-i"])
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

fn extract_clip_filmstrip(path: &Path, duration_ms: u64) -> Option<SharedPixelBuffer<Rgb8Pixel>> {
    let first = extract_video_preview_frame_at(path, 0, FILMSTRIP_TILE_W, FILMSTRIP_TILE_H)?;
    let mut tiles: Vec<SharedPixelBuffer<Rgb8Pixel>> = Vec::with_capacity(FILMSTRIP_TILES as usize);
    tiles.push(first.clone());
    for i in 1..FILMSTRIP_TILES {
        let ts = (duration_ms.saturating_mul(u64::from(i))) / u64::from(FILMSTRIP_TILES);
        let tile = extract_video_preview_frame_at(path, ts, FILMSTRIP_TILE_W, FILMSTRIP_TILE_H)
            .unwrap_or_else(|| first.clone());
        tiles.push(tile);
    }

    let total_w = FILMSTRIP_TILE_W * FILMSTRIP_TILES;
    let total_h = FILMSTRIP_TILE_H;
    let tile_row_bytes = (FILMSTRIP_TILE_W as usize) * 3;
    let mut stitched = vec![0_u8; (total_w as usize) * (total_h as usize) * 3];

    for (tile_idx, tile) in tiles.iter().enumerate() {
        let src = tile.as_bytes();
        for row in 0..(total_h as usize) {
            let src_start = row * tile_row_bytes;
            let dst_start = row * (total_w as usize) * 3 + tile_idx * tile_row_bytes;
            stitched[dst_start..dst_start + tile_row_bytes]
                .copy_from_slice(&src[src_start..src_start + tile_row_bytes]);
        }
    }

    Some(SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
        &stitched, total_w, total_h,
    ))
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
            "scale={PIP_PREVIEW_W}:{PIP_PREVIEW_H}:force_original_aspect_ratio=increase,\
             crop={PIP_PREVIEW_W}:{PIP_PREVIEW_H},\
             fps={EDITOR_PLAYBACK_FPS}"
        );
        let mut child = Command::new("ffmpeg")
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

                let mut cursor_ms = if start_ms >= total_ms { 0 } else { start_ms };
                {
                    let weak_ui = weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(win) = weak_ui.upgrade() {
                            win.set_is_playing(true);
                        }
                    });
                }

                let mut interrupted_by_cmd = false;
                let mut active_pip: Option<ActivePipStream> = None;

                while !stop.load(Ordering::Relaxed)
                    && playing_flag.load(Ordering::Acquire)
                    && cursor_ms < total_ms
                {
                    if !rx.is_empty() {
                        interrupted_by_cmd = true;
                        break;
                    }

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
                        if !rx.is_empty() {
                            interrupted_by_cmd = true;
                            break;
                        }

                        let tick_start = Instant::now();
                        if stdout.read_exact(&mut raw).is_err() {
                            break;
                        }

                        if !rx.is_empty() {
                            interrupted_by_cmd = true;
                            break;
                        }

                        cursor_ms = clip_start_cursor
                            .saturating_add(clip_started_at.elapsed().as_millis() as u64)
                            .min(clip_end_ms);

                        // Synchronize top-most visible PiP video stream if present at cursor_ms
                        let pip_frame_update: Option<(i32, PathBuf, SharedPixelBuffer<Rgb8Pixel>)> =
                            match active_pip_overlays_at(&timeline, cursor_ms)
                                .into_iter()
                                .next()
                            {
                                Some((ui_idx, pip_path, pip_src_ms)) => {
                                    let needs_spawn = active_pip
                                        .as_ref()
                                        .is_none_or(|p| p.ui_index != ui_idx || p.path != pip_path);
                                    if needs_spawn {
                                        if let Some(old) = active_pip.take() {
                                            old.stop();
                                        }
                                        active_pip = ActivePipStream::spawn(
                                            ui_idx,
                                            pip_path.clone(),
                                            pip_src_ms,
                                        );
                                    }
                                    if let Some(pip) = active_pip.as_mut() {
                                        if pip.stdout.read_exact(&mut pip.raw).is_ok() {
                                            Some((
                                                pip.ui_index,
                                                pip.path.clone(),
                                                SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
                                                    &pip.raw,
                                                    PIP_PREVIEW_W,
                                                    PIP_PREVIEW_H,
                                                ),
                                            ))
                                        } else {
                                            None
                                        }
                                    } else {
                                        None
                                    }
                                }
                                None => {
                                    if let Some(old) = active_pip.take() {
                                        old.stop();
                                    }
                                    None
                                }
                            };

                        if !ui_in_flight.swap(true, Ordering::AcqRel) {
                            let buf = SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
                                &raw,
                                EDITOR_PREVIEW_W,
                                EDITOR_PREVIEW_H,
                            );
                            let (display_ms, _) = timeline.ruler_scale_ms();
                            let frac = (cursor_ms as f64 / display_ms.max(1) as f64) as f32;
                            let tc = TimecodeMs::new(cursor_ms).format_smpte(30);
                            let weak_ui = weak.clone();
                            let done = Arc::clone(&ui_in_flight);
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(win) = weak_ui.upgrade() {
                                    win.set_editor_frame(Image::from_rgb8(buf));
                                    win.set_has_editor_frame(true);
                                    win.set_playhead_fraction(frac);
                                    win.set_timecode(SharedString::from(tc));
                                    if let Some((pip_idx, pip_path, pip_buf)) = pip_frame_update {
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

                        if let Some(sleep_dur) = frame_interval.checked_sub(tick_start.elapsed()) {
                            thread::sleep(sleep_dur);
                        }
                    }

                    let _ = child.kill();
                    let _ = child.wait();
                    if interrupted_by_cmd {
                        break;
                    }
                    cursor_ms = clip_end_ms;
                }

                if let Some(old) = active_pip.take() {
                    old.stop();
                }

                if !interrupted_by_cmd || !playing_flag.load(Ordering::Acquire) {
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
}

fn finalize_take_into_project(
    recorder: &mut FfmpegRecorder,
    take_started_at: &mut Option<Instant>,
    ui_tx: &Sender<BackendUiEvent>,
) {
    if !recorder.is_recording() {
        return;
    }
    match recorder.finish() {
        Ok(path) => {
            let dur = probe_video_duration_ms(&path)
                .or_else(|| {
                    take_started_at
                        .take()
                        .map(|t| (t.elapsed().as_millis() as u64).max(500))
                })
                .unwrap_or(1_000);
            let filmstrip = extract_clip_filmstrip(&path, dur);
            let _ = ui_tx.try_send(BackendUiEvent::TakeRecorded {
                output_path: path,
                duration_ms: dur,
                filmstrip,
            });
        }
        Err(err) => {
            tracing::debug!(error = %err, "take finalized with no frames");
            *take_started_at = None;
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
    let mut discovered_profiles: Vec<CaptureProfile> = Vec::new();
    let mut active_profile = CaptureProfile::fhd_1080p_30();
    let mut camera_active = false;

    let mut active_project: Option<ProjectWorkspace> = None;
    let mut next_take_index: usize = 1;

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
    let mut take_started_at: Option<Instant> = None;
    let mut last_frame_dims: Option<(u32, u32)> = None;
    // Buffers frames received during PostRoll so we ONLY write them if motion resumes;
    // if PostRoll expires into Standby (or user stops), we drop them cleanly so no static tail is saved!
    const MAX_POST_ROLL_FRAMES: usize = 300;
    let mut post_roll_buffer: Vec<nitiscut_domain::VideoFrame> = Vec::new();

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
                                        tracing::warn!(error = %err, "could not query camera profiles");
                                    }
                                }
                            }

                            camera_active = true;
                            if let Err(err) = video_source.start(active_profile) {
                                tracing::warn!(error = %err, "could not start camera on Record mode entry");
                            }
                            if let Err(err) = audio_source.start() {
                                tracing::warn!(error = %err, "could not start microphone on Record mode entry");
                            }
                        } else if !enable && camera_active {
                            // Stop any active recording cleanly before turning hardware OFF
                            if recording_armed {
                                recording_armed = false;
                                post_roll_buffer.clear();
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
                            tracing::info!("camera & microphone powered OFF to save memory");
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
                            post_roll_buffer.clear();
                            if recorder.is_recording() {
                                finalize_take_into_project(&mut recorder, &mut take_started_at, &ui_tx);
                            } else {
                                let _ = ui_tx.try_send(BackendUiEvent::RecordingNotice {
                                    message: "Nenhum movimento detectado (nada salvo)".to_owned(),
                                    is_ok: false,
                                });
                            }
                            tracing::info!("recording session stopped by user; staying in Record mode");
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
                            post_roll_buffer.clear();
                            detector.reset();
                            if !motion_auto_cut {
                                // Manual continuous mode: start take immediately
                                let rec_profile = last_frame_dims
                                    .and_then(|(w, h)| CaptureProfile::new(w, h, active_profile.fps()).ok())
                                    .unwrap_or(active_profile);
                                if let Some(path) = allocate_take_path(&active_project, &mut next_take_index) {
                                    if let Err(err) = recorder.start_recording(&path, rec_profile, audio_source.is_enabled()) {
                                        tracing::error!(error = %err, "failed starting manual recording take");
                                        recording_armed = false;
                                        let _ = ui_tx.try_send(BackendUiEvent::RecordingNotice {
                                            message: format!("Erro ao gravar: {err}"),
                                            is_ok: false,
                                        });
                                    } else {
                                        take_started_at = Some(Instant::now());
                                    }
                                }
                            } else {
                                tracing::info!("motion auto-cut armed: waiting for motion to record takes");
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
                                tracing::warn!(error = %err, ?profile, "could not switch camera profile");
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
                                    tracing::warn!(error = %err, ?profile, "could not switch camera profile");
                                }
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
                                        tracing::error!(error = %err, "failed starting motion-triggered take");
                                        let _ = ui_tx.try_send(BackendUiEvent::RecordingNotice {
                                            message: format!("Erro ao gravar: {err}"),
                                            is_ok: false,
                                        });
                                    } else {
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
                        let state = outcome.state;
                        let armed = recording_armed;
                        let auto = motion_auto_cut;
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(win) = weak_ui.upgrade() {
                                win.set_motion_level(score);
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
                        if !motion_auto_cut {
                            let _ = recorder.push_video_frame(&frame);
                        } else {
                            match detector.state() {
                                MotionState::Recording => {
                                    if !post_roll_buffer.is_empty() {
                                        for buffered in post_roll_buffer.drain(..) {
                                            let _ = recorder.push_video_frame(&buffered);
                                        }
                                    }
                                    let _ = recorder.push_video_frame(&frame);
                                }
                                MotionState::PostRoll => {
                                    if post_roll_buffer.len() < MAX_POST_ROLL_FRAMES {
                                        post_roll_buffer.push(frame);
                                    }
                                }
                                MotionState::Standby => {}
                            }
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

fn load_project_and_notify(
    project: ProjectWorkspace,
    target_mode: i32,
    rec_tx: &Sender<RecordCommand>,
    ui_tx: &Sender<BackendUiEvent>,
) {
    if let Err(err) = ensure_project_dirs(&project) {
        tracing::error!(error = %err, "failed creating project folders");
        return;
    }

    let takes: Vec<(PathBuf, u64, Option<SharedPixelBuffer<Rgb8Pixel>>)> =
        list_project_takes(&project)
            .into_iter()
            .map(|p| {
                let dur = probe_video_duration_ms(&p).unwrap_or(5_000);
                let strip = extract_clip_filmstrip(&p, dur);
                (p, dur, strip)
            })
            .collect();

    let _ = rec_tx.try_send(RecordCommand::SetActiveProject(project.clone()));
    let _ = rec_tx.try_send(RecordCommand::SetCameraActive(target_mode == 1));
    let _ = ui_tx.try_send(BackendUiEvent::ProjectLoaded {
        project,
        takes,
        target_mode,
    });
}

#[allow(clippy::too_many_arguments)]
fn run_project_export_and_voiceover_worker(
    weak: Weak<MainWindow>,
    stop: Arc<AtomicBool>,
    cmd_rx: Receiver<ExportCommand>,
    ui_tx: Sender<BackendUiEvent>,
    rec_tx: Sender<RecordCommand>,
    player_tx: Sender<PlayerCmd>,
    player_rx_evict: Receiver<PlayerCmd>,
    editor_playing: Arc<AtomicBool>,
) {
    let projects_root = default_projects_root();
    let mut cached_projects: Vec<ScannedProject> = Vec::new();
    let mut active_search_query = String::new();
    let mut active_project: Option<ProjectWorkspace> = None;
    let mut next_vo_index: usize = 1;

    let emit_filtered =
        |projects: &[ScannedProject], query: &str, root: &Path, tx: &Sender<BackendUiEvent>| {
            let q = query.trim().to_lowercase();
            let filtered: Vec<(usize, ScannedProject)> = projects
                .iter()
                .enumerate()
                .filter(|(_, p)| q.is_empty() || p.summary.name.to_lowercase().contains(&q))
                .map(|(idx, p)| (idx, p.clone()))
                .collect();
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
                // Phase 1: Instant filesystem scan (<5ms) so cards appear immediately
                let (fast_list, pending_thumbs) =
                    scan_saved_projects_fast(&projects_root, &cached_projects);
                cached_projects = fast_list;
                emit_filtered(
                    &cached_projects,
                    &active_search_query,
                    &projects_root,
                    &ui_tx,
                );

                // Phase 2: Progressive background thumbnail & resolution extraction
                for (proj_dir, first_take) in pending_thumbs {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let thumb =
                        extract_project_thumbnail(&first_take, PROJECT_THUMB_W, PROJECT_THUMB_H);
                    let res = probe_video_resolution(&first_take)
                        .map(|(w, h)| format!("{w} × {h}"))
                        .unwrap_or_default();
                    if let Some(entry) = cached_projects
                        .iter_mut()
                        .find(|p| p.summary.root_dir == proj_dir)
                    {
                        entry.thumbnail = thumb;
                        entry.resolution_label = res;
                        emit_filtered(
                            &cached_projects,
                            &active_search_query,
                            &projects_root,
                            &ui_tx,
                        );
                    }
                }
            }
            Ok(ExportCommand::FilterProjects { query }) => {
                active_search_query = query;
                emit_filtered(
                    &cached_projects,
                    &active_search_query,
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
                        if target.root_dir != current.root_dir && !target.root_dir.exists() {
                            if let Err(err) = std::fs::rename(&current.root_dir, &target.root_dir) {
                                tracing::warn!(error = %err, "failed to rename project folder");
                            } else {
                                active_project = Some(target.clone());
                                let _ = rec_tx
                                    .try_send(RecordCommand::SetActiveProject(target.clone()));
                                let weak_ren = weak.clone();
                                let display_name = target.name.clone();
                                let dir_str = target.root_dir.to_string_lossy().into_owned();
                                let exp_str =
                                    target.default_export_path().to_string_lossy().into_owned();
                                let _ = slint::invoke_from_event_loop(move || {
                                    if let Some(win) = weak_ren.upgrade() {
                                        win.set_active_project_name(SharedString::from(
                                            display_name,
                                        ));
                                        win.set_active_project_dir(SharedString::from(dir_str));
                                        win.set_export_output_path(SharedString::from(exp_str));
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
                                    &active_search_query,
                                    &projects_root,
                                    &ui_tx,
                                );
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
                        resolution_label: String::new(),
                        thumbnail: None,
                    };
                    load_project_and_notify(ws, 1, &rec_tx, &ui_tx);
                    cached_projects.insert(0, new_entry);
                    emit_filtered(
                        &cached_projects,
                        &active_search_query,
                        &projects_root,
                        &ui_tx,
                    );
                }
            }
            Ok(ExportCommand::OpenProject { index }) => {
                if let Some(scanned) = cached_projects.get(index) {
                    let summary = &scanned.summary;
                    let ws = ProjectWorkspace::from_existing_dir(summary.root_dir.clone());
                    let target_mode = if summary.take_count > 0 { 2 } else { 1 };
                    active_project = Some(ws.clone());
                    load_project_and_notify(ws, target_mode, &rec_tx, &ui_tx);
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
                        if target.root_dir != scanned.summary.root_dir && !target.root_dir.exists()
                        {
                            if let Err(err) =
                                std::fs::rename(&scanned.summary.root_dir, &target.root_dir)
                            {
                                tracing::warn!(error = %err, "failed to rename project folder");
                            } else {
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
                                    &active_search_query,
                                    &projects_root,
                                    &ui_tx,
                                );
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
                            &active_search_query,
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
                    load_project_and_notify(ws, target_mode, &rec_tx, &ui_tx);
                }
            }
            Ok(ExportCommand::OpenUrl { url }) => {
                open_url_in_browser(&url);
            }
            Ok(ExportCommand::OpenActiveProjectInExplorer) => {
                if let Some(ws) = &active_project {
                    open_folder_in_file_manager(&ws.takes_dir());
                } else {
                    open_folder_in_file_manager(&projects_root);
                }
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
            Ok(ExportCommand::StartVoiceover { start_ms }) => {
                active_vo_start_ms = start_ms;
                let Some(ws) = &active_project else {
                    tracing::warn!("cannot start voiceover without an active project");
                    continue;
                };
                let _ = ensure_project_dirs(ws);
                while ws.voiceover_path(next_vo_index).exists() {
                    next_vo_index += 1;
                }
                let vo_path = ws.voiceover_path(next_vo_index);
                next_vo_index += 1;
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
                    if let Some(buf) =
                        extract_video_preview_frame_at(&path, 0, EDITOR_PREVIEW_W, EDITOR_PREVIEW_H)
                    {
                        let weak_ui = weak.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(win) = weak_ui.upgrade() {
                                win.set_editor_frame(Image::from_rgb8(buf));
                                win.set_has_editor_frame(true);
                            }
                        });
                    }
                    let filmstrip = extract_clip_filmstrip(&path, duration_ms);
                    let _ = ui_tx.try_send(BackendUiEvent::VideoImported {
                        output_path: path,
                        duration_ms,
                        filmstrip,
                    });
                }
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
            Ok(ExportCommand::StartExport {
                timeline,
                preset,
                output_path,
            }) => {
                let final_output = match &active_project {
                    Some(ws) => {
                        let _ = ensure_project_dirs(ws);
                        ws.default_export_path()
                    }
                    None => output_path,
                };
                let result = exporter.export(&timeline, &preset, &final_output);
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

/// Polls completed backend events on the UI thread and updates [`EditorSession`] & UI models.
pub fn drain_backend_events(
    window: &MainWindow,
    session: &Rc<RefCell<EditorSession>>,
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
                    register_clip_filmstrip(output_path.clone(), Image::from_rgb8(buf));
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
            BackendUiEvent::VideoImported {
                output_path,
                duration_ms,
                filmstrip,
            } => {
                if let Some(buf) = filmstrip {
                    register_clip_filmstrip(output_path.clone(), Image::from_rgb8(buf));
                }
                if let Ok(clip) = VideoClip::new(output_path, 0, duration_ms) {
                    let mut ed = session.borrow_mut();
                    ed.append_video_clip(clip);
                    sync_editor_ui(window, &ed, &export_vm);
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
                takes,
                target_mode,
            } => {
                let mut new_timeline = Timeline::new();
                for (path, dur, strip) in takes {
                    if let Some(buf) = strip {
                        register_clip_filmstrip(path.clone(), Image::from_rgb8(buf));
                    }
                    if let Ok(clip) = VideoClip::new(path, 0, dur) {
                        new_timeline.base_track.append_clip(clip);
                    }
                }
                let mut ed = session.borrow_mut();
                *ed = EditorSession::new(new_timeline);
                sync_editor_ui(window, &ed, &export_vm);

                window.set_active_project_name(SharedString::from(project.name.as_str()));
                window.set_new_project_name(SharedString::new());
                window.set_active_project_dir(SharedString::from(
                    project.takes_dir().to_string_lossy().as_ref(),
                ));
                window.set_last_saved_label(SharedString::new());
                window.set_last_saved_is_ok(false);
                window.set_export_output_path(SharedString::from(
                    project.default_export_path().to_string_lossy().as_ref(),
                ));
                window.set_active_mode(target_mode);

                if target_mode == 2 && !ed.timeline().base_track.is_empty() {
                    let _ = export_tx.try_send(ExportCommand::SeekPreview {
                        timeline: ed.timeline().clone(),
                        position_ms: 0,
                    });
                }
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
                            updated_label: SharedString::from(scanned.updated_label.as_str()),
                            has_takes: p.take_count > 0,
                            has_thumbnail,
                            thumbnail,
                        }
                    })
                    .collect();
                window.set_projects(ModelRc::new(VecModel::from(cards)));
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
