//! Persistent diagnostic file logging and hardware/RAM telemetry.
//!
//! In Windows release builds (`windows_subsystem = "windows"`), stdout/stderr are detached.
//! Writing structured `tracing` logs directly to `%LOCALAPPDATA%\NitisCut\logs\` with
//! immediate flush guarantees every hardware detail, FFmpeg command, stderr warning, and
//! progress heartbeat is captured on disk for post-mortem troubleshooting.

use nitiscut_media_io::{
    background_command, detect_hardware_encoder, detect_hardware_hevc_encoder,
    resolve_ffmpeg_binary, resolve_ffprobe_binary,
};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::EnvFilter;

const MAX_RETAINED_LOGS: usize = 10;

/// Returns the standard per-user directory where NitisCut writes diagnostic `.log` files.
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

#[derive(Clone)]
struct TeeLogMaker {
    file: Option<Arc<Mutex<File>>>,
    also_stderr: bool,
}

struct TeeLogWriter {
    file: Option<Arc<Mutex<File>>>,
    also_stderr: bool,
}

impl Write for TeeLogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.also_stderr {
            let _ = io::stderr().write_all(buf);
        }
        if let Some(ref f) = self.file {
            if let Ok(mut guard) = f.lock() {
                let _ = guard.write_all(buf);
                let _ = guard.flush();
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.also_stderr {
            let _ = io::stderr().flush();
        }
        if let Some(ref f) = self.file {
            if let Ok(mut guard) = f.lock() {
                let _ = guard.flush();
            }
        }
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for TeeLogMaker {
    type Writer = TeeLogWriter;

    fn make_writer(&'a self) -> Self::Writer {
        TeeLogWriter {
            file: self.file.clone(),
            also_stderr: self.also_stderr,
        }
    }
}

fn prune_old_logs(dir: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut logs: Vec<(std::time::SystemTime, PathBuf)> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("nitiscut_") && n.ends_with(".log"))
        })
        .map(|p| {
            let mtime = fs::metadata(&p)
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            (mtime, p)
        })
        .collect();

    logs.sort_by_key(|a| std::cmp::Reverse(a.0));
    for (_, old_path) in logs.into_iter().skip(keep) {
        let _ = fs::remove_file(old_path);
    }
}

/// Initializes global `tracing` logging to a timestamped file under [`logs_dir`]
/// (plus stderr in debug builds) and returns the active log file path.
pub fn init_logging() -> Option<PathBuf> {
    let dir = logs_dir();
    let _ = fs::create_dir_all(&dir);
    prune_old_logs(&dir, MAX_RETAINED_LOGS.saturating_sub(1));

    let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S");
    let log_path = dir.join(format!("nitiscut_{stamp}.log"));
    let file_handle = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .ok()
        .map(|f| Arc::new(Mutex::new(f)));

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let maker = TeeLogMaker {
        file: file_handle.clone(),
        also_stderr: cfg!(debug_assertions),
    };

    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(true)
        .with_ansi(false)
        .with_writer(maker)
        .init();

    if file_handle.is_some() {
        tracing::info!(log_file = %log_path.display(), "diagnostic file logging initialized");
        Some(log_path)
    } else {
        tracing::warn!(dir = %dir.display(), "could not create diagnostic log file");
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

/// Logs current system RAM usage with a contextual stage tag (used before/after exports).
pub fn log_memory_checkpoint(stage: &str) {
    if let Some(mem) = system_memory_snapshot() {
        tracing::info!(
            stage,
            ram_total_mb = mem.total_mb,
            ram_avail_mb = mem.available_mb,
            ram_load_pct = mem.load_percent,
            "memory checkpoint"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
