//! Persistent, subsystem-separated diagnostic file logging and hardware/RAM telemetry.
//!
//! Each app session creates a timestamped directory under `%LOCALAPPDATA%\NitisCut\logs\`
//! (retaining the 10 most recent sessions) and automatically routes `tracing` events by
//! target into dedicated, lazily-created log files so logs never mix together:
//! - `system.log`    — startup, hardware/GPU/RAM/FFmpeg, UI modes, power guard, general errors
//! - `export.log`    — FFmpeg export probing, dynamic policy, per-chunk progress, stderr, heartbeats
//! - `auto_edit.log` — Auto-Edit motion scanning, cache hits, worker pool, plan results
//! - `updater.log`   — GitHub Releases check, Ed25519/SHA-256 verification, installer launch
//! - `capture.log`   — camera/microphone lifecycle, motion auto-cut recording, live voiceover

use nitiscut_media_io::{
    background_command, detect_hardware_encoder, detect_hardware_hevc_encoder,
    resolve_ffmpeg_binary, resolve_ffprobe_binary,
};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use tracing::Metadata;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::EnvFilter;

const MAX_RETAINED_SESSIONS: usize = 10;

static ACTIVE_SESSION_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Logical subsystem buckets mapped to separate `.log` files inside each session folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LogCategory {
    /// App lifecycle, hardware snapshot, projects, UI modes, power guard, general events.
    System,
    /// Video export pipeline, probing, chunks, FFmpeg stderr and heartbeats.
    Export,
    /// Automatic editing, motion scanning, cache hits, and segment planning.
    AutoEdit,
    /// Self-updater checks, Ed25519/SHA-256 validation, download and installer launch.
    Updater,
    /// Camera/microphone hardware, motion recording, and voiceover recording.
    Capture,
}

impl LogCategory {
    /// Filename inside the active session log directory.
    #[must_use]
    pub const fn file_name(self) -> &'static str {
        match self {
            Self::System => "system.log",
            Self::Export => "export.log",
            Self::AutoEdit => "auto_edit.log",
            Self::Updater => "updater.log",
            Self::Capture => "capture.log",
        }
    }

    /// Maps a `tracing` target string to its dedicated log category.
    #[must_use]
    pub fn from_target(target: &str) -> Self {
        let t = target.to_ascii_lowercase();
        if t.contains("updater") {
            Self::Updater
        } else if t.contains("exporter") || t.contains("::export") {
            Self::Export
        } else if t.contains("motion_scanner")
            || t.contains("nitiscut_motion")
            || t.contains("auto_edit")
        {
            Self::AutoEdit
        } else if t.contains("capture") || t.contains("recorder") || t.contains("voiceover") {
            Self::Capture
        } else {
            Self::System
        }
    }
}

/// Returns the standard per-user root directory where NitisCut stores diagnostic log sessions.
#[must_use]
pub fn logs_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        return PathBuf::from(local).join("NitisCut").join("logs");
    }
    #[cfg(not(target_os = "windows"))]
    if let Ok(xdg) = std::env::var("XDG_STATE_HOME") {
        return PathBuf::from(xdg).join("nitiscut").join("logs");
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home)
            .join(".local")
            .join("state")
            .join("nitiscut")
            .join("logs");
    }
    PathBuf::from("nitiscut_logs")
}

/// Returns the current app session's log directory (falling back to [`logs_dir`]).
#[must_use]
pub fn active_session_dir() -> PathBuf {
    ACTIVE_SESSION_DIR.get().cloned().unwrap_or_else(logs_dir)
}

/// Snapshot of physical system RAM usage.
#[derive(Debug, Clone, Copy)]
pub struct SystemMemorySnapshot {
    /// Total installed physical RAM in MiB.
    pub total_mb: u64,
    /// Currently available physical RAM in MiB.
    pub available_mb: u64,
    /// OS-reported memory pressure percentage (`0..=100`).
    pub load_percent: u32,
}

/// Queries current physical RAM status with zero child processes.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
#[must_use]
pub fn system_memory_snapshot() -> Option<SystemMemorySnapshot> {
    #[repr(C)]
    struct MemoryStatusEx {
        dw_length: u32,
        dw_memory_load: u32,
        ull_total_phys: u64,
        ull_avail_phys: u64,
        ull_total_page_file: u64,
        ull_avail_page_file: u64,
        ull_total_virtual: u64,
        ull_avail_virtual: u64,
        ull_avail_extended_virtual: u64,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
    }

    let mut status = MemoryStatusEx {
        dw_length: std::mem::size_of::<MemoryStatusEx>() as u32,
        dw_memory_load: 0,
        ull_total_phys: 0,
        ull_avail_phys: 0,
        ull_total_page_file: 0,
        ull_avail_page_file: 0,
        ull_total_virtual: 0,
        ull_avail_virtual: 0,
        ull_avail_extended_virtual: 0,
    };

    // SAFETY: `status` is properly initialized with `dw_length == size_of::<MemoryStatusEx>()`
    // as required by Win32 `GlobalMemoryStatusEx`.
    let ok = unsafe { GlobalMemoryStatusEx(&raw mut status) };
    if ok == 0 {
        return None;
    }

    const MIB: u64 = 1024 * 1024;
    Some(SystemMemorySnapshot {
        total_mb: status.ull_total_phys / MIB,
        available_mb: status.ull_avail_phys / MIB,
        load_percent: status.dw_memory_load,
    })
}

/// Queries current physical RAM status (no-op fallback on non-Windows).
#[cfg(not(target_os = "windows"))]
#[must_use]
pub fn system_memory_snapshot() -> Option<SystemMemorySnapshot> {
    None
}

struct RoutedFiles {
    session_dir: PathBuf,
    open_files: Mutex<HashMap<LogCategory, File>>,
}

impl RoutedFiles {
    fn write_to(&self, category: LogCategory, buf: &[u8]) {
        let Ok(mut map) = self.open_files.lock() else {
            return;
        };
        if let std::collections::hash_map::Entry::Vacant(slot) = map.entry(category) {
            let path = self.session_dir.join(category.file_name());
            if let Ok(file) = OpenOptions::new().create(true).append(true).open(&path) {
                slot.insert(file);
            }
        }
        if let Some(file) = map.get_mut(&category) {
            let _ = file.write_all(buf);
            let _ = file.flush();
        }
    }

    fn flush_category(&self, category: LogCategory) {
        if let Ok(mut map) = self.open_files.lock() {
            if let Some(file) = map.get_mut(&category) {
                let _ = file.flush();
            }
        }
    }
}

#[derive(Clone)]
struct RoutedLogMaker {
    files: Arc<RoutedFiles>,
    also_stderr: bool,
}

struct RoutedLogWriter {
    files: Arc<RoutedFiles>,
    category: LogCategory,
    also_stderr: bool,
}

impl Write for RoutedLogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.also_stderr {
            let _ = io::stderr().write_all(buf);
        }
        self.files.write_to(self.category, buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.also_stderr {
            let _ = io::stderr().flush();
        }
        self.files.flush_category(self.category);
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for RoutedLogMaker {
    type Writer = RoutedLogWriter;

    fn make_writer(&'a self) -> Self::Writer {
        RoutedLogWriter {
            files: Arc::clone(&self.files),
            category: LogCategory::System,
            also_stderr: self.also_stderr,
        }
    }

    fn make_writer_for(&'a self, meta: &Metadata<'_>) -> Self::Writer {
        RoutedLogWriter {
            files: Arc::clone(&self.files),
            category: LogCategory::from_target(meta.target()),
            also_stderr: self.also_stderr,
        }
    }
}

fn prune_old_sessions(root: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut items: Vec<(std::time::SystemTime, PathBuf, bool)> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            (p.is_dir() && name.starts_with("session_"))
                || (p.is_file() && name.starts_with("nitiscut_") && name.ends_with(".log"))
        })
        .map(|p| {
            let is_dir = p.is_dir();
            let mtime = fs::metadata(&p)
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            (mtime, p, is_dir)
        })
        .collect();

    items.sort_by_key(|a| std::cmp::Reverse(a.0));
    for (_, old_path, is_dir) in items.into_iter().skip(keep) {
        if is_dir {
            let _ = fs::remove_dir_all(old_path);
        } else {
            let _ = fs::remove_file(old_path);
        }
    }
}

/// Initializes global `tracing` logging routed by subsystem into a timestamped session folder
/// under [`logs_dir`] (plus stderr in debug builds) and returns the active session directory.
pub fn init_logging() -> Option<PathBuf> {
    let root = logs_dir();
    let _ = fs::create_dir_all(&root);
    prune_old_sessions(&root, MAX_RETAINED_SESSIONS.saturating_sub(1));

    let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S");
    let session_dir = root.join(format!("session_{stamp}"));
    let created = fs::create_dir_all(&session_dir).is_ok();
    if created {
        let _ = ACTIVE_SESSION_DIR.set(session_dir.clone());
    }

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let maker = RoutedLogMaker {
        files: Arc::new(RoutedFiles {
            session_dir: session_dir.clone(),
            open_files: Mutex::new(HashMap::new()),
        }),
        also_stderr: cfg!(debug_assertions),
    };

    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(true)
        .with_ansi(false)
        .with_writer(maker)
        .init();

    if created {
        tracing::info!(
            session_dir = %session_dir.display(),
            "subsystem-separated diagnostic logging initialized (system/export/auto_edit/updater/capture)"
        );
        Some(session_dir)
    } else {
        tracing::warn!(dir = %session_dir.display(), "could not create diagnostic log session directory");
        None
    }
}

/// Logs a lightweight hardware & FFmpeg environment snapshot on a background thread.
pub fn log_hardware_diagnostics_async() {
    let _ = std::thread::Builder::new()
        .name("nitiscut-diag-hw".to_owned())
        .spawn(log_hardware_diagnostics);
}

/// Logs CPU, RAM, GPU, and FFmpeg version details for troubleshooting.
pub fn log_hardware_diagnostics() {
    let cpu_cores = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(0);
    let cpu_id = std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_else(|_| "unknown".to_owned());
    let mem = system_memory_snapshot();

    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        os = std::env::consts::OS,
        arch = std::env::consts::ARCH,
        cpu_cores,
        cpu_id = %cpu_id,
        ram_total_mb = mem.map_or(0, |m| m.total_mb),
        ram_avail_mb = mem.map_or(0, |m| m.available_mb),
        ram_load_pct = mem.map_or(0, |m| m.load_percent),
        "system hardware snapshot"
    );

    let ffmpeg_bin = resolve_ffmpeg_binary();
    let ffprobe_bin = resolve_ffprobe_binary();
    let ffmpeg_version = background_command(&ffmpeg_bin)
        .arg("-version")
        .output()
        .ok()
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .next()
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "unavailable".to_owned());

    let h264_enc = detect_hardware_encoder(&ffmpeg_bin);
    let hevc_enc = detect_hardware_hevc_encoder(&ffmpeg_bin);

    tracing::info!(
        ffmpeg_bin = %ffmpeg_bin.display(),
        ffprobe_bin = %ffprobe_bin.display(),
        ffmpeg_version = %ffmpeg_version,
        ?h264_enc,
        ?hevc_enc,
        "media toolchain snapshot"
    );

    // Optional GPU/VRAM probe via nvidia-smi when available (silent, non-fatal).
    #[cfg(target_os = "windows")]
    if let Ok(out) = background_command(Path::new("nvidia-smi"))
        .args([
            "--query-gpu=name,driver_version,memory.total,memory.free,memory.used",
            "--format=csv,noheader",
        ])
        .output()
    {
        if out.status.success() {
            let gpu_info = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if !gpu_info.is_empty() {
                tracing::info!(nvidia_gpu = %gpu_info, "detected NVIDIA GPU details");
            }
        }
    }
}

/// Logs current system RAM usage routed to the specified subsystem log file.
pub fn log_memory_checkpoint(category: LogCategory, stage: &str) {
    let Some(mem) = system_memory_snapshot() else {
        return;
    };
    match category {
        LogCategory::Export => tracing::info!(
            target: "nitiscut::export",
            stage,
            ram_total_mb = mem.total_mb,
            ram_avail_mb = mem.available_mb,
            ram_load_pct = mem.load_percent,
            "memory checkpoint"
        ),
        LogCategory::AutoEdit => tracing::info!(
            target: "nitiscut::auto_edit",
            stage,
            ram_total_mb = mem.total_mb,
            ram_avail_mb = mem.available_mb,
            ram_load_pct = mem.load_percent,
            "memory checkpoint"
        ),
        LogCategory::Updater => tracing::info!(
            target: "nitiscut::updater",
            stage,
            ram_total_mb = mem.total_mb,
            ram_avail_mb = mem.available_mb,
            ram_load_pct = mem.load_percent,
            "memory checkpoint"
        ),
        LogCategory::Capture => tracing::info!(
            target: "nitiscut::capture",
            stage,
            ram_total_mb = mem.total_mb,
            ram_avail_mb = mem.available_mb,
            ram_load_pct = mem.load_percent,
            "memory checkpoint"
        ),
        LogCategory::System => tracing::info!(
            stage,
            ram_total_mb = mem.total_mb,
            ram_avail_mb = mem.available_mb,
            ram_load_pct = mem.load_percent,
            "memory checkpoint"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_targets_to_distinct_subsystem_log_files() {
        assert_eq!(
            LogCategory::from_target("nitis_cut::updater"),
            LogCategory::Updater
        );
        assert_eq!(
            LogCategory::from_target("nitiscut::updater"),
            LogCategory::Updater
        );
        assert_eq!(
            LogCategory::from_target("nitiscut_media_io::exporter"),
            LogCategory::Export
        );
        assert_eq!(
            LogCategory::from_target("nitiscut::export"),
            LogCategory::Export
        );
        assert_eq!(
            LogCategory::from_target("nitiscut_media_io::motion_scanner"),
            LogCategory::AutoEdit
        );
        assert_eq!(
            LogCategory::from_target("nitiscut_motion::auto_edit"),
            LogCategory::AutoEdit
        );
        assert_eq!(
            LogCategory::from_target("nitiscut::auto_edit"),
            LogCategory::AutoEdit
        );
        assert_eq!(
            LogCategory::from_target("nitiscut_media_io::recorder"),
            LogCategory::Capture
        );
        assert_eq!(
            LogCategory::from_target("nitiscut_capture::video"),
            LogCategory::Capture
        );
        assert_eq!(
            LogCategory::from_target("nitis_cut::diagnostics"),
            LogCategory::System
        );
    }

    #[test]
    fn logs_dir_ends_with_logs_folder() {
        let dir = logs_dir();
        assert_eq!(dir.file_name().and_then(|n| n.to_str()), Some("logs"));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_memory_snapshot_reports_positive_ram() {
        let snap = system_memory_snapshot().expect("GlobalMemoryStatusEx succeeds");
        assert!(snap.total_mb > 512, "expected > 512 MB RAM");
        assert!(snap.load_percent <= 100);
    }
}
