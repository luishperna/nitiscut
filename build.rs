//! Build script for the `nitis-cut` binary.
//!
//! On Windows MSVC targets, compiles `packaging/windows/nitis-cut.rc` using the
//! Windows SDK Resource Compiler (`rc.exe`) and links the resulting `.res` file
//! into `nitis-cut.exe` so Explorer, Taskbar, and shortcuts display the official icon.

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/logo/nitiscut.ico");
    println!("cargo:rerun-if-changed=packaging/windows/nitis-cut.rc");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os != "windows" || target_env != "msvc" {
        return;
    }

    let Ok(manifest_dir) = env::var("CARGO_MANIFEST_DIR") else {
        return;
    };
    let Ok(out_dir) = env::var("OUT_DIR") else {
        return;
    };

    let rc_file = Path::new(&manifest_dir)
        .join("packaging")
        .join("windows")
        .join("nitis-cut.rc");
    if !rc_file.is_file() {
        return;
    }

    let Some(rc_exe) = find_rc_exe() else {
        println!(
            "cargo:warning=Windows SDK rc.exe not found; nitis-cut.exe will be built without embedded icon."
        );
        return;
    };

    let res_file = Path::new(&out_dir).join("nitis-cut.res");
    let status = Command::new(&rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_file)
        .arg(&rc_file)
        .status();

    match status {
        Ok(s) if s.success() => {
            println!("cargo:rustc-link-arg-bin=nitis-cut={}", res_file.display());
        }
        Ok(s) => {
            println!(
                "cargo:warning=rc.exe failed with status {s}; nitis-cut.exe will be built without embedded icon."
            );
        }
        Err(err) => {
            println!(
                "cargo:warning=Failed to execute rc.exe ({err}); nitis-cut.exe will be built without embedded icon."
            );
        }
    }
}

fn find_rc_exe() -> Option<PathBuf> {
    if Command::new("rc.exe").arg("/?").output().is_ok() {
        return Some(PathBuf::from("rc.exe"));
    }

    let arch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        Ok("x86") => "x86",
        _ => "x64",
    };

    let kits_bin = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let entries = std::fs::read_dir(kits_bin).ok()?;
    let mut versions: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    versions.sort();

    for version_dir in versions.into_iter().rev() {
        let candidate = version_dir.join(arch).join("rc.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    None
}
