#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! NitisCut Composition Root (`nitis-cut` binary).
//!
//! Responsible for logging initialization, dependency wiring across all bounded contexts,
//! on-demand camera lifecycle, folder-based projects, and bootstrapping the Slint UI.

mod audio_player;
mod media_cache;
mod runtime;

use anyhow::Context;
use crossbeam_channel::bounded;
use nitiscut_domain::TimecodeMs;
use nitiscut_editor::EditorSession;
use nitiscut_ui::export_vm::ExportCommand;
use nitiscut_ui::record_vm::RecordCommand;
use nitiscut_ui::{
    wire_editor_and_export_controls, wire_record_controls, wire_window_controls, MainWindow,
};
use runtime::{drain_backend_events, AppRuntime, BackendUiEvent};
use slint::{ComponentHandle, Timer, TimerMode};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tracing_subscriber::EnvFilter;

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));

    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(true)
        .init();
}

fn main() -> anyhow::Result<()> {
    init_tracing();

    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        "starting NitisCut desktop application"
    );

    let window = MainWindow::new().context("failed to instantiate Slint MainWindow")?;
    wire_window_controls(&window);

    let (backend_event_tx, backend_event_rx) = bounded::<BackendUiEvent>(128);
    let (app_runtime, record_cmd_tx, export_cmd_tx) =
        AppRuntime::start(window.as_weak(), backend_event_tx)
            .context("failed to start NitisCut media runtime")?;
    let (playback_cursor_ms, playback_cursor_dirty) = app_runtime.playback_cursor_handles();

    wire_record_controls(&window, Some(record_cmd_tx.clone()));

    let editor_session = Rc::new(RefCell::new(EditorSession::default()));
    wire_editor_and_export_controls(
        &window,
        Rc::clone(&editor_session),
        Some(export_cmd_tx.clone()),
    );

    // Strictly power camera ON only in Record mode (1), OFF in Projects (0) and Edit (2)
    {
        let rec_tx = record_cmd_tx;
        let exp_tx = export_cmd_tx.clone();
        let session_for_mode = Rc::clone(&editor_session);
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
                }
            }

            if mode == 0 {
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

    // Periodic lightweight UI poll for completed takes, projects, voiceovers & live playhead sync
    let poll_timer = Timer::default();
    let weak_poll = window.as_weak();
    poll_timer.start(TimerMode::Repeated, Duration::from_millis(30), move || {
        if playback_cursor_dirty.swap(false, Ordering::AcqRel) {
            let pos = playback_cursor_ms.load(Ordering::Acquire);
            editor_session.borrow_mut().seek(TimecodeMs::new(pos));
        }
        if let Some(win) = weak_poll.upgrade() {
            drain_backend_events(&win, &editor_session, &backend_event_rx, &export_cmd_tx);
        }
    });

    window.run().context("Slint event loop exited with error")?;
    app_runtime.shutdown();
    Ok(())
}
