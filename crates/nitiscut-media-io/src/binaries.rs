//! Cross-platform `ffmpeg` / `ffprobe` binary discovery and silent process spawning.
//!
//! Resolution order (works identically for Windows installers, macOS `.app` bundles,
//! Linux AppImages, and local `cargo run` development):
//! 1. Explicit environment variable override (`NITISCUT_FFMPEG_PATH` / `NITISCUT_FFPROBE_PATH`).
//! 2. Bundled binary located in the same directory as the running `nitis-cut` executable.
//! 3. System `PATH` fallback (`ffmpeg` / `ffprobe`).

use std::path::{Path, PathBuf};
use std::process::Command;

/// Windows process creation flag that suppresses spawning a visible console window
/// when launching child CLI tools (`ffmpeg`, `ffprobe`) from a GUI application.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Resolves the best available `ffmpeg` executable path.
#[must_use]
pub fn resolve_ffmpeg_binary() -> PathBuf {
    resolve_tool_binary(
        "ffmpeg",
        "NITISCUT_FFMPEG_PATH",
        std::env::current_exe().ok().as_deref(),
    )
}

/// Resolves the best available `ffprobe` executable path.
#[must_use]
pub fn resolve_ffprobe_binary() -> PathBuf {
    resolve_tool_binary(
        "ffprobe",
        "NITISCUT_FFPROBE_PATH",
        std::env::current_exe().ok().as_deref(),
    )
}

/// Creates a [`Command`] configured for silent background execution (no console flash on Windows).
#[must_use]
pub fn background_command(program: &Path) -> Command {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Creates a silent [`Command`] targeting the resolved `ffmpeg` binary.
#[must_use]
pub fn ffmpeg_command() -> Command {
    let bin = resolve_ffmpeg_binary();
    background_command(&bin)
}

/// Creates a silent [`Command`] targeting the resolved `ffprobe` binary.
#[must_use]
pub fn ffprobe_command() -> Command {
    let bin = resolve_ffprobe_binary();
    background_command(&bin)
}

fn platform_binary_name(tool_name: &str) -> String {
    if cfg!(windows) {
        format!("{tool_name}.exe")
    } else {
        tool_name.to_owned()
    }
}

fn resolve_tool_binary(tool_name: &str, env_var: &str, current_exe: Option<&Path>) -> PathBuf {
    if let Ok(explicit) = std::env::var(env_var) {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }

    if let Some(exe_dir) = current_exe.and_then(Path::parent) {
        let bundled = exe_dir.join(platform_binary_name(tool_name));
        if bundled.is_file() {
            return bundled;
        }
    }

    PathBuf::from(tool_name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_bundled_binary_next_to_executable() {
        let temp_dir =
            std::env::temp_dir().join(format!("nitiscut_bin_test_{}", std::process::id()));
        std::fs::create_dir_all(&temp_dir).expect("create temp test dir");

        let fake_exe = temp_dir.join(platform_binary_name("nitis-cut"));
        let fake_ffmpeg = temp_dir.join(platform_binary_name("ffmpeg"));
        std::fs::write(&fake_ffmpeg, b"stub").expect("write fake ffmpeg");

        let resolved = resolve_tool_binary(
            "ffmpeg",
            "NITISCUT_NONEXISTENT_TEST_ENV_VAR_1",
            Some(&fake_exe),
        );
        assert_eq!(resolved, fake_ffmpeg);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn falls_back_to_system_path_when_not_bundled() {
        let temp_dir =
            std::env::temp_dir().join(format!("nitiscut_bin_fallback_{}", std::process::id()));
        std::fs::create_dir_all(&temp_dir).expect("create temp test dir");

        let fake_exe = temp_dir.join(platform_binary_name("nitis-cut"));
        let resolved = resolve_tool_binary(
            "ffprobe",
            "NITISCUT_NONEXISTENT_TEST_ENV_VAR_2",
            Some(&fake_exe),
        );
        assert_eq!(resolved, PathBuf::from("ffprobe"));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
