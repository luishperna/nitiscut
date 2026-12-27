//! Intelligent OS sleep/standby inhibition for long-running and hands-free NitisCut tasks.
//!
//! On Windows, `SetThreadExecutionState` is thread-local. Centralizing every OS power
//! update on a single dedicated worker thread guarantees that RAII [`KeepAwakeGuard`]
//! handles can be freely moved or dropped across threads without ever leaking an active
//! wake lock.

use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

/// Effective OS power inhibition mode computed from all active guards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerMode {
    /// No active long-running task; the OS may sleep the display and system normally.
    Idle,
    /// Prevent system standby/sleep while allowing the display to turn off normally
    /// (e.g. background export, automatic motion analysis, clip merging).
    SystemOnly,
    /// Prevent both system standby/sleep and display sleep
    /// (e.g. active recording/motion standby on the workbench, video playback, voiceover).
    SystemAndDisplay,
}

#[derive(Debug, Default)]
struct PowerState {
    system_only_count: usize,
    system_and_display_count: usize,
    shutdown: bool,
}

impl PowerState {
    fn mode(&self) -> PowerMode {
        if self.system_and_display_count > 0 {
            PowerMode::SystemAndDisplay
        } else if self.system_only_count > 0 {
            PowerMode::SystemOnly
        } else {
            PowerMode::Idle
        }
    }

    fn acquire(&mut self, keep_display: bool) {
        if keep_display {
            self.system_and_display_count = self.system_and_display_count.saturating_add(1);
        } else {
            self.system_only_count = self.system_only_count.saturating_add(1);
        }
    }

    fn release(&mut self, keep_display: bool) {
        if keep_display {
            self.system_and_display_count = self.system_and_display_count.saturating_sub(1);
        } else {
            self.system_only_count = self.system_only_count.saturating_sub(1);
        }
    }
}

#[derive(Debug)]
struct PowerInner {
    state: Mutex<PowerState>,
    changed: Condvar,
}

/// Thread-safe handle for acquiring RAII keep-awake guards during active tasks.
#[derive(Debug, Clone)]
pub struct PowerKeepAwake {
    inner: Arc<PowerInner>,
}

impl PowerKeepAwake {
    /// Spawns the dedicated OS power-guard thread and returns the handle + join handle.
    pub fn start() -> std::io::Result<(Self, JoinHandle<()>)> {
        let inner = Arc::new(PowerInner {
            state: Mutex::new(PowerState::default()),
            changed: Condvar::new(),
        });
        let worker_inner = Arc::clone(&inner);
        let handle = thread::Builder::new()
            .name("nitiscut-power-guard".to_owned())
            .spawn(move || run_power_worker(worker_inner))?;
        Ok((Self { inner }, handle))
    }

    /// Prevents system standby/sleep (display may still sleep) until the returned guard is dropped.
    pub fn acquire_system(&self, reason: &'static str) -> KeepAwakeGuard {
        self.acquire(false, reason)
    }

    /// Prevents both system standby/sleep and display sleep until the returned guard is dropped.
    pub fn acquire_display(&self, reason: &'static str) -> KeepAwakeGuard {
        self.acquire(true, reason)
    }

    fn acquire(&self, keep_display: bool, reason: &'static str) -> KeepAwakeGuard {
        if let Ok(mut guard) = self.inner.state.lock() {
            guard.acquire(keep_display);
            let mode = guard.mode();
            tracing::debug!(reason, keep_display, ?mode, "acquired keep-awake guard");
            self.inner.changed.notify_one();
        }
        KeepAwakeGuard {
            inner: Arc::clone(&self.inner),
            keep_display,
            reason,
        }
    }

    /// Signals the dedicated power thread to reset OS state to [`PowerMode::Idle`] and exit.
    pub fn shutdown(&self) {
        if let Ok(mut guard) = self.inner.state.lock() {
            guard.shutdown = true;
            self.inner.changed.notify_one();
        }
    }
}

/// RAII guard that releases its keep-awake reservation automatically on drop.
#[derive(Debug)]
pub struct KeepAwakeGuard {
    inner: Arc<PowerInner>,
    keep_display: bool,
    reason: &'static str,
}

impl Drop for KeepAwakeGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.inner.state.lock() {
            guard.release(self.keep_display);
            let mode = guard.mode();
            tracing::debug!(
                reason = self.reason,
                keep_display = self.keep_display,
                ?mode,
                "released keep-awake guard"
            );
            self.inner.changed.notify_one();
        }
    }
}

fn run_power_worker(inner: Arc<PowerInner>) {
    let mut applied_mode = PowerMode::Idle;

    loop {
        let desired = {
            let Ok(mut guard) = inner.state.lock() else {
                break;
            };
            while !guard.shutdown && guard.mode() == applied_mode {
                match inner.changed.wait(guard) {
                    Ok(next) => guard = next,
                    Err(_) => return,
                }
            }
            if guard.shutdown {
                break;
            }
            guard.mode()
        };

        apply_os_power_mode(desired);
        applied_mode = desired;
        tracing::info!(mode = ?applied_mode, "updated OS power keep-awake mode");
    }

    if applied_mode != PowerMode::Idle {
        apply_os_power_mode(PowerMode::Idle);
        tracing::info!("restored OS power mode to Idle on shutdown");
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn apply_os_power_mode(mode: PowerMode) {
    const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;
    const ES_DISPLAY_REQUIRED: u32 = 0x0000_0002;
    const ES_CONTINUOUS: u32 = 0x8000_0000;
    const PROCESS_POWER_THROTTLING: u32 = 4;
    const PROCESS_POWER_THROTTLING_CURRENT_VERSION: u32 = 1;
    const PROCESS_POWER_THROTTLING_EXECUTION_SPEED: u32 = 0x1;

    #[repr(C)]
    struct ProcessPowerThrottlingState {
        version: u32,
        control_mask: u32,
        state_mask: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn SetThreadExecutionState(es_flags: u32) -> u32;
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn SetProcessInformation(
            h_process: *mut std::ffi::c_void,
            process_information_class: u32,
            process_information: *const std::ffi::c_void,
            process_information_size: u32,
        ) -> i32;
    }

    let flags = match mode {
        PowerMode::Idle => ES_CONTINUOUS,
        PowerMode::SystemOnly => ES_CONTINUOUS | ES_SYSTEM_REQUIRED,
        PowerMode::SystemAndDisplay => ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED,
    };

    // Disable Windows 10/11 EcoQoS background CPU throttling while an active task is running
    // so switching focus away from NitisCut never stalls auto-edit or export.
    let throttling = match mode {
        PowerMode::Idle => ProcessPowerThrottlingState {
            version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            control_mask: 0,
            state_mask: 0,
        },
        PowerMode::SystemOnly | PowerMode::SystemAndDisplay => ProcessPowerThrottlingState {
            version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            control_mask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            state_mask: 0,
        },
    };

    // SAFETY: `SetThreadExecutionState` and `SetProcessInformation(ProcessPowerThrottling)`
    // are standard Win32 kernel32 calls operating on the current thread/process with valid
    // stack-allocated POD parameters.
    unsafe {
        let prev = SetThreadExecutionState(flags);
        if prev == 0 {
            tracing::warn!(?mode, "SetThreadExecutionState failed");
        }
        let _ = SetProcessInformation(
            GetCurrentProcess(),
            PROCESS_POWER_THROTTLING,
            (&raw const throttling).cast::<std::ffi::c_void>(),
            std::mem::size_of::<ProcessPowerThrottlingState>() as u32,
        );
    }
}

#[cfg(not(target_os = "windows"))]
fn apply_os_power_mode(mode: PowerMode) {
    tracing::debug!(?mode, "power keep-awake is a no-op on this platform");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_state_escalates_and_restores_cleanly() {
        let mut state = PowerState::default();
        assert_eq!(state.mode(), PowerMode::Idle);

        state.acquire(false);
        assert_eq!(state.mode(), PowerMode::SystemOnly);

        state.acquire(true);
        assert_eq!(state.mode(), PowerMode::SystemAndDisplay);

        state.release(false);
        assert_eq!(state.mode(), PowerMode::SystemAndDisplay);

        state.release(true);
        assert_eq!(state.mode(), PowerMode::Idle);

        // Extra release saturates safely at zero
        state.release(true);
        state.release(false);
        assert_eq!(state.mode(), PowerMode::Idle);
    }

    #[test]
    fn raii_guards_update_refcounts_and_shutdown_cleanly() {
        let (power, handle) = PowerKeepAwake::start().expect("power worker starts");
        {
            let _sys = power.acquire_system("export");
            {
                let _disp = power.acquire_display("playback");
                let guard = power.inner.state.lock().expect("state lock");
                assert_eq!(guard.mode(), PowerMode::SystemAndDisplay);
            }
            let guard = power.inner.state.lock().expect("state lock");
            assert_eq!(guard.mode(), PowerMode::SystemOnly);
        }
        {
            let guard = power.inner.state.lock().expect("state lock");
            assert_eq!(guard.mode(), PowerMode::Idle);
        }
        power.shutdown();
        handle.join().expect("power worker exits cleanly");
    }
}
