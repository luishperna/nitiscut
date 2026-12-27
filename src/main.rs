#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! NitisCut Composition Root (`nitis-cut` binary).
//!
//! Responsible for logging initialization, dependency wiring across all bounded contexts,
//! on-demand camera lifecycle, folder-based projects, and bootstrapping the Slint UI.

mod audio_player;
mod audio_url;
mod diagnostics;
mod eta;
mod media_cache;
mod power_guard;
mod runtime;
mod shortcuts;
mod updater;

use anyhow::Context;
use crossbeam_channel::bounded;
use nitiscut_domain::{
    AppUpdater, ProjectWorkspace, TimecodeMs, Timeline, UpdateCheckResult, UpdateInfo,
};
use nitiscut_editor::EditorSession;
use nitiscut_ui::export_vm::ExportCommand;
use nitiscut_ui::record_vm::RecordCommand;
use nitiscut_ui::{
    wire_editor_and_export_controls, wire_record_controls, wire_window_controls, MainWindow,
};
use runtime::{
    capture_timeline_view_state, drain_backend_events, format_saved_timestamp,
    load_saved_shortcuts, preserve_saved_view_state, save_project_timeline, save_shortcuts_async,
    AppRuntime, BackendUiEvent,
};
use shortcuts::{SavedShortcut, ShortcutRegistry};
use slint::{ComponentHandle, Timer, TimerMode};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn init_tracing() {
    let _ = diagnostics::init_logging();
}

/// Attaches the current process to a Windows Job Object with `KILL_ON_JOB_CLOSE`
/// so any child `ffmpeg`/`ffprobe` processes are automatically terminated by the OS
/// if NitisCut closes or crashes abruptly.
#[cfg(target_os = "windows")]
struct ChildProcessJobGuard(*mut std::ffi::c_void);

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
impl Drop for ChildProcessJobGuard {
    fn drop(&mut self) {
        #[link(name = "kernel32")]
        extern "system" {
            fn CloseHandle(h_object: *mut std::ffi::c_void) -> i32;
        }
        if !self.0.is_null() {
            // SAFETY: Handle was returned by `CreateJobObjectW` and owned exclusively by this guard.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn attach_kill_on_close_job() -> Option<ChildProcessJobGuard> {
    #[repr(C)]
    #[derive(Default)]
    struct JobObjectBasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectExtendedLimitInformation {
        basic_limit_information: JobObjectBasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
    const JOB_OBJECT_LIMIT_BREAKAWAY_OK: u32 = 0x0000_0800;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(
            lp_job_attributes: *mut std::ffi::c_void,
            lp_name: *const u16,
        ) -> *mut std::ffi::c_void;
        fn SetInformationJobObject(
            h_job: *mut std::ffi::c_void,
            job_object_info_class: u32,
            lp_job_object_info: *const std::ffi::c_void,
            cb_job_object_info_length: u32,
        ) -> i32;
        fn AssignProcessToJobObject(
            h_job: *mut std::ffi::c_void,
            h_process: *mut std::ffi::c_void,
        ) -> i32;
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
    }

    // SAFETY: Standard Win32 Job Object creation and assignment to the current process.
    unsafe {
        let job = CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
        if job.is_null() {
            return None;
        }
        let guard = ChildProcessJobGuard(job);
        let mut info = JobObjectExtendedLimitInformation::default();
        // Allow explicitly detached processes (specifically the self-updater installer) to
        // break away via `CREATE_BREAKAWAY_FROM_JOB`, while still killing `ffmpeg`/`ffprobe`
        // automatically when NitisCut closes or crashes.
        info.basic_limit_information.limit_flags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
        let ok_set = SetInformationJobObject(
            job,
            JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
            (&raw const info).cast::<std::ffi::c_void>(),
            std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32,
        );
        if ok_set == 0 {
            return None;
        }
        let ok_assign = AssignProcessToJobObject(job, GetCurrentProcess());
        if ok_assign == 0 {
            return None;
        }
        Some(guard)
    }
}

fn main() -> anyhow::Result<()> {
    init_tracing();

    #[cfg(target_os = "windows")]
    let _child_job_guard = attach_kill_on_close_job();

    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        "starting NitisCut desktop application"
    );
    diagnostics::log_hardware_diagnostics_async();

    let window = MainWindow::new().context("failed to instantiate Slint MainWindow")?;
    window.set_app_version(slint::SharedString::from(env!("CARGO_PKG_VERSION")));

    // Best-effort cleanup of stale installer files from previous updates (TASK-21)
    let _ = std::thread::Builder::new()
        .name("nitiscut-update-cleanup".to_owned())
        .spawn(updater::cleanup_stale_installers);

    let (backend_event_tx, backend_event_rx) = bounded::<BackendUiEvent>(128);
    let (app_runtime, record_cmd_tx, export_cmd_tx) =
        AppRuntime::start(window.as_weak(), backend_event_tx)
            .context("failed to start NitisCut media runtime")?;
    let (playback_cursor_ms, playback_cursor_dirty) = app_runtime.playback_cursor_handles();

    wire_window_controls(&window, Some(export_cmd_tx.clone()));
    wire_record_controls(&window, Some(record_cmd_tx.clone()));

    let editor_session = Rc::new(RefCell::new(EditorSession::default()));
    let active_project: Rc<RefCell<Option<ProjectWorkspace>>> = Rc::new(RefCell::new(None));
    let last_saved_timeline: Rc<RefCell<Option<Timeline>>> = Rc::new(RefCell::new(None));
    wire_editor_and_export_controls(
        &window,
        Rc::clone(&editor_session),
        Some(export_cmd_tx.clone()),
    );

    // Save indicator & inactivity-debounced autosave state:
    // - save_spinner_ticks: 30ms ticks for the quick saving spinner (~360ms = 12 ticks)
    // - dirty_idle_steps: 180ms steps since last observed edit (17 steps ≈ 3.06s inactivity)
    // - last_observed_timeline: snapshot used to detect ongoing edits vs inactivity
    let save_spinner_ticks = Rc::new(Cell::new(0_u32));
    let dirty_idle_steps = Rc::new(Cell::new(0_u32));
    let last_observed_timeline: Rc<RefCell<Option<Timeline>>> = Rc::new(RefCell::new(None));

    // Strictly power camera ON only in Record mode (1), OFF in Projects (0) and Edit (2)
    {
        let rec_tx = record_cmd_tx;
        let exp_tx = export_cmd_tx.clone();
        let session_for_mode = Rc::clone(&editor_session);
        let project_for_mode = Rc::clone(&active_project);
        let saved_for_mode = Rc::clone(&last_saved_timeline);
        let spinner_for_mode = Rc::clone(&save_spinner_ticks);
        let idle_for_mode = Rc::clone(&dirty_idle_steps);
        let observed_for_mode = Rc::clone(&last_observed_timeline);
        let weak_mode = window.as_weak();
        window.on_mode_changed(move |mode| {
            let mode_name = match mode {
                0 => "Projetos",
                1 => "Gravar",
                _ => "Editar",
            };
            tracing::info!(mode = mode_name, "switched active workspace mode");

            let _ = rec_tx.try_send(RecordCommand::SetCameraActive(mode == 1));

            if mode != 2 {
                // P0 #6: Always stop editor playback & live voiceover when leaving Edit mode
                let _ = exp_tx.try_send(ExportCommand::StopPlayback);
                let _ = exp_tx.try_send(ExportCommand::StopVoiceover);
                if let Some(win) = weak_mode.upgrade() {
                    win.set_is_playing(false);
                    win.set_voiceover_phase(0);
                    if mode == 1 && !win.get_is_recording() {
                        win.set_timecode(slint::SharedString::from("00:00:00:00"));
                    }
                }
            }

            if mode == 0 {
                if let Some(ws) = project_for_mode.borrow().as_ref() {
                    let ed = session_for_mode.borrow();
                    let mut current_tl = ed.timeline().clone();
                    if let Some(win) = weak_mode.upgrade() {
                        capture_timeline_view_state(&win, &ed, &mut current_tl);
                    } else {
                        current_tl.saved_playhead_ms = ed.playhead().as_u64();
                    }
                    if saved_for_mode.borrow().as_ref() != Some(&current_tl) {
                        save_project_timeline(ws, &current_tl);
                        *saved_for_mode.borrow_mut() = Some(current_tl);
                    }
                }
                spinner_for_mode.set(0);
                idle_for_mode.set(0);
                *observed_for_mode.borrow_mut() = None;
                if let Some(win) = weak_mode.upgrade() {
                    win.set_project_save_status(0);
                }
                let _ = exp_tx.try_send(ExportCommand::RefreshProjects);
            } else if mode == 2 {
                let ed = session_for_mode.borrow();
                if !ed.timeline().base_track.is_empty() {
                    let _ = exp_tx.try_send(ExportCommand::SeekPreview {
                        timeline: ed.timeline().clone(),
                        position_ms: ed.playhead().as_u64(),
                    });
                }
            }
        });
    }

    // Load custom keyboard shortcuts once into memory and wire instant rebind/reset callbacks
    let shortcut_registry = Rc::new(RefCell::new(ShortcutRegistry::from_saved(
        &load_saved_shortcuts(),
    )));
    shortcut_registry.borrow().apply_to_window(&window);
    {
        let reg_for_rebind = Rc::clone(&shortcut_registry);
        let weak_rebind = window.as_weak();
        window.on_rebind_shortcut(move |action_id, key, ctrl, shift, alt| {
            let mut reg = reg_for_rebind.borrow_mut();
            let binding = SavedShortcut::new(key.as_str(), ctrl, shift, alt);
            if let Some(displaced_name) = reg.find_conflict(action_id.as_str(), &binding) {
                if let Some(win) = weak_rebind.upgrade() {
                    let s = win.global::<nitiscut_ui::ShortcutState>();
                    s.set_conflict_key_label(slint::SharedString::from(binding.format_label()));
                    s.set_conflict_target_action(action_id);
                    s.set_conflict_displaced_name(slint::SharedString::from(displaced_name));
                    s.set_conflict_pending_key(key);
                    s.set_conflict_pending_ctrl(ctrl);
                    s.set_conflict_pending_shift(shift);
                    s.set_conflict_pending_alt(alt);
                    s.set_conflict_open(true);
                }
                return;
            }
            if reg.rebind_force(action_id.as_str(), binding) {
                if let Some(win) = weak_rebind.upgrade() {
                    reg.apply_to_window(&win);
                }
                save_shortcuts_async(reg.as_map().clone());
            }
        });
    }
    {
        let reg_for_confirm = Rc::clone(&shortcut_registry);
        let weak_confirm = window.as_weak();
        window.on_confirm_rebind_shortcut(move |action_id, key, ctrl, shift, alt| {
            let mut reg = reg_for_confirm.borrow_mut();
            let binding = SavedShortcut::new(key.as_str(), ctrl, shift, alt);
            if reg.rebind_force(action_id.as_str(), binding) {
                if let Some(win) = weak_confirm.upgrade() {
                    reg.apply_to_window(&win);
                }
                save_shortcuts_async(reg.as_map().clone());
            }
        });
    }
    {
        let reg_for_reset = Rc::clone(&shortcut_registry);
        let weak_reset = window.as_weak();
        window.on_reset_shortcuts(move || {
            let mut reg = reg_for_reset.borrow_mut();
            reg.reset_defaults();
            if let Some(win) = weak_reset.upgrade() {
                reg.apply_to_window(&win);
            }
            save_shortcuts_async(reg.as_map().clone());
        });
    }

    // Manual Save button & Ctrl+S shortcut
    {
        let session_for_save = Rc::clone(&editor_session);
        let project_for_save = Rc::clone(&active_project);
        let saved_for_save = Rc::clone(&last_saved_timeline);
        let spinner_for_save = Rc::clone(&save_spinner_ticks);
        let idle_for_save = Rc::clone(&dirty_idle_steps);
        let observed_for_save = Rc::clone(&last_observed_timeline);
        let weak_save = window.as_weak();
        window.on_request_save(move || {
            if let Some(ws) = project_for_save.borrow().as_ref() {
                let ed = session_for_save.borrow();
                let mut current_tl = ed.timeline().clone();
                if let Some(win) = weak_save.upgrade() {
                    capture_timeline_view_state(&win, &ed, &mut current_tl);
                } else {
                    current_tl.saved_playhead_ms = ed.playhead().as_u64();
                }
                save_project_timeline(ws, &current_tl);
                *saved_for_save.borrow_mut() = Some(current_tl);
                *observed_for_save.borrow_mut() = None;
                idle_for_save.set(0);
                spinner_for_save.set(12);
                if let Some(win) = weak_save.upgrade() {
                    win.set_project_save_status(2);
                    win.set_project_last_saved_at(slint::SharedString::from(
                        format_saved_timestamp(std::time::SystemTime::now()),
                    ));
                }
            }
        });
    }

    // Self-updater controls inside Settings -> Sobre (TASK-21)
    let pending_update: Arc<Mutex<Option<UpdateInfo>>> = Arc::new(Mutex::new(None));
    let updater_busy = Arc::new(AtomicBool::new(false));
    {
        let pending_for_check = Arc::clone(&pending_update);
        let busy_for_check = Arc::clone(&updater_busy);
        let weak_check = window.as_weak();
        window.on_check_for_updates(move || {
            if busy_for_check.swap(true, Ordering::AcqRel) {
                return;
            }
            if let Some(win) = weak_check.upgrade() {
                win.set_update_status(1);
                win.set_update_message(slint::SharedString::new());
            }
            let pending = Arc::clone(&pending_for_check);
            let busy = Arc::clone(&busy_for_check);
            let weak = weak_check.clone();
            let _ = std::thread::Builder::new()
                .name("nitiscut-update-check".to_owned())
                .spawn(move || {
                    tracing::info!(
                        target: "nitiscut::updater",
                        current_version = env!("CARGO_PKG_VERSION"),
                        "user triggered update check"
                    );
                    let result = updater::GitHubReleaseUpdater::default()
                        .check_for_updates(env!("CARGO_PKG_VERSION"));
                    busy.store(false, Ordering::Release);
                    let _ = slint::invoke_from_event_loop(move || {
                        let Some(win) = weak.upgrade() else {
                            return;
                        };
                        match result {
                            Ok(UpdateCheckResult::UpToDate { current_version }) => {
                                tracing::info!(
                                    target: "nitiscut::updater",
                                    %current_version,
                                    "application is already up to date"
                                );
                                if let Ok(mut guard) = pending.lock() {
                                    *guard = None;
                                }
                                win.set_update_status(2);
                                win.set_update_message(slint::SharedString::from(format!(
                                    "Você já está usando a versão mais recente (v{current_version})."
                                )));
                            }
                            Ok(UpdateCheckResult::Available(info)) => {
                                let ver = info.version.clone();
                                let notes = info.notes.clone();
                                tracing::info!(
                                    target: "nitiscut::updater",
                                    available_version = %ver,
                                    download_url = %info.download_url,
                                    size_bytes = ?info.size_bytes,
                                    "update available for installation"
                                );
                                if let Ok(mut guard) = pending.lock() {
                                    *guard = Some(info);
                                }
                                win.set_update_available_version(slint::SharedString::from(ver));
                                win.set_update_notes(slint::SharedString::from(notes));
                                win.set_update_status(3);
                                win.set_update_message(slint::SharedString::new());
                            }
                            Err(err) => {
                                tracing::error!(
                                    target: "nitiscut::updater",
                                    error = %err,
                                    "update check failed"
                                );
                                win.set_update_status(6);
                                win.set_update_message(slint::SharedString::from(err.to_string()));
                            }
                        }
                    });
                });
        });
    }
    {
        let pending_for_install = Arc::clone(&pending_update);
        let busy_for_install = Arc::clone(&updater_busy);
        let weak_install = window.as_weak();
        window.on_install_update(move || {
            let Some(win) = weak_install.upgrade() else {
                return;
            };
            if win.get_is_recording() || win.get_is_exporting() {
                win.set_update_status(6);
                win.set_update_message(slint::SharedString::from(
                    "Finalize a gravação ou exportação antes de instalar a atualização.",
                ));
                return;
            }
            let info = pending_for_install
                .lock()
                .ok()
                .and_then(|guard| guard.clone());
            let Some(info) = info else {
                return;
            };
            if busy_for_install.swap(true, Ordering::AcqRel) {
                return;
            }

            win.set_update_status(4);
            win.set_update_progress(0.0);
            win.set_update_message(slint::SharedString::from(format!(
                "Baixando NitisCut v{}...",
                info.version
            )));

            let busy = Arc::clone(&busy_for_install);
            let weak = weak_install.clone();
            let _ = std::thread::Builder::new()
                .name("nitiscut-update-download".to_owned())
                .spawn(move || {
                    let mut last_report = Instant::now();
                    let mut on_progress = |progress: nitiscut_domain::DownloadProgress| {
                        let frac = progress.fraction();
                        if last_report.elapsed() >= Duration::from_millis(80) || frac >= 1.0 {
                            last_report = Instant::now();
                            let weak_p = weak.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(w) = weak_p.upgrade() {
                                    w.set_update_progress(frac);
                                }
                            });
                        }
                    };

                    let download_res = updater::GitHubReleaseUpdater::default()
                        .download_and_verify(&info, &mut on_progress);

                    match download_res {
                        Ok(installer_path) => {
                            let weak_launch = weak.clone();
                            let busy_launch = Arc::clone(&busy);
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(w) = weak_launch.upgrade() {
                                    w.set_update_progress(1.0);
                                    w.set_update_status(5);
                                }
                                match updater::launch_installer(&installer_path) {
                                    Ok(()) => {
                                        tracing::info!(
                                            target: "nitiscut::updater",
                                            installer = %installer_path.display(),
                                            "installer launched detached; quitting app so upgrade can proceed"
                                        );
                                        let _ = slint::quit_event_loop();
                                    }
                                    Err(err) => {
                                        tracing::error!(
                                            target: "nitiscut::updater",
                                            error = %err,
                                            installer = %installer_path.display(),
                                            "failed to launch installer"
                                        );
                                        busy_launch.store(false, Ordering::Release);
                                        if let Some(w) = weak_launch.upgrade() {
                                            w.set_update_status(6);
                                            w.set_update_message(slint::SharedString::from(
                                                err.to_string(),
                                            ));
                                        }
                                    }
                                }
                            });
                        }
                        Err(err) => {
                            tracing::error!(
                                target: "nitiscut::updater",
                                error = %err,
                                "update download or security verification failed"
                            );
                            busy.store(false, Ordering::Release);
                            let msg = err.to_string();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(w) = weak.upgrade() {
                                    w.set_update_status(6);
                                    w.set_update_message(slint::SharedString::from(msg));
                                }
                            });
                        }
                    }
                });
        });
    }

    // Periodic lightweight UI poll for completed takes, projects, voiceovers, playhead sync & autosave
    let poll_timer = Timer::default();
    let weak_poll = window.as_weak();
    let autosave_ticks = Rc::new(Cell::new(0_u32));
    let session_for_poll = Rc::clone(&editor_session);
    let project_for_poll = Rc::clone(&active_project);
    let saved_for_poll = Rc::clone(&last_saved_timeline);
    let spinner_for_poll = Rc::clone(&save_spinner_ticks);
    let idle_for_poll = Rc::clone(&dirty_idle_steps);
    let observed_for_poll = Rc::clone(&last_observed_timeline);
    poll_timer.start(TimerMode::Repeated, Duration::from_millis(30), move || {
        if playback_cursor_dirty.swap(false, Ordering::AcqRel) {
            let pos = playback_cursor_ms.load(Ordering::Acquire);
            session_for_poll.borrow_mut().seek(TimecodeMs::new(pos));
        }
        if let Some(win) = weak_poll.upgrade() {
            drain_backend_events(
                &win,
                &session_for_poll,
                &project_for_poll,
                &saved_for_poll,
                &backend_event_rx,
                &export_cmd_tx,
            );

            // Advance quick saving spinner (~360ms -> back to clean or dirty)
            let remaining = spinner_for_poll.get();
            if remaining > 0 {
                let next = remaining - 1;
                spinner_for_poll.set(next);
                if next == 0 {
                    let still_dirty = project_for_poll.borrow().is_some() && {
                        let ed = session_for_poll.borrow();
                        let mut current_tl = ed.timeline().clone();
                        preserve_saved_view_state(
                            saved_for_poll.borrow().as_ref(),
                            &mut current_tl,
                        );
                        saved_for_poll.borrow().as_ref() != Some(&current_tl)
                    };
                    win.set_project_save_status(if still_dirty { 1 } else { 0 });
                }
            }

            // Dirty detection (every ~180ms) + inactivity-debounced autosave (~3s after last edit)
            let tick = autosave_ticks.get().wrapping_add(1);
            autosave_ticks.set(tick);
            if tick.is_multiple_of(6) && spinner_for_poll.get() == 0 {
                if let Some(ws) = project_for_poll.borrow().as_ref() {
                    let ed = session_for_poll.borrow();
                    let mut current_tl = ed.timeline().clone();
                    preserve_saved_view_state(saved_for_poll.borrow().as_ref(), &mut current_tl);
                    let edits_changed = saved_for_poll.borrow().as_ref() != Some(&current_tl);

                    if !edits_changed {
                        idle_for_poll.set(0);
                        *observed_for_poll.borrow_mut() = None;
                        if win.get_project_save_status() != 0 {
                            win.set_project_save_status(0);
                        }
                    } else {
                        if win.get_project_save_status() != 1 {
                            win.set_project_save_status(1);
                        }
                        if observed_for_poll.borrow().as_ref() != Some(&current_tl) {
                            *observed_for_poll.borrow_mut() = Some(current_tl);
                            idle_for_poll.set(0);
                        } else {
                            let steps = idle_for_poll.get().saturating_add(1);
                            if steps >= 17 {
                                capture_timeline_view_state(&win, &ed, &mut current_tl);
                                save_project_timeline(ws, &current_tl);
                                *saved_for_poll.borrow_mut() = Some(current_tl);
                                *observed_for_poll.borrow_mut() = None;
                                idle_for_poll.set(0);
                                spinner_for_poll.set(12);
                                win.set_project_save_status(2);
                                win.set_project_last_saved_at(slint::SharedString::from(
                                    format_saved_timestamp(std::time::SystemTime::now()),
                                ));
                            } else {
                                idle_for_poll.set(steps);
                            }
                        }
                    }
                }
            }
        }
    });

    window.run().context("Slint event loop exited with error")?;

    // Final flush of any unsaved edits or timeline view state on exit
    if let Some(ws) = active_project.borrow().as_ref() {
        let ed = editor_session.borrow();
        let mut current_tl = ed.timeline().clone();
        capture_timeline_view_state(&window, &ed, &mut current_tl);
        if last_saved_timeline.borrow().as_ref() != Some(&current_tl) {
            save_project_timeline(ws, &current_tl);
        }
    }

    app_runtime.shutdown();
    Ok(())
}
