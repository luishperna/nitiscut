//! NitisCut Composition Root (`nitis-cut` binary).
//!
//! Responsible for logging initialization, dependency wiring across all bounded contexts,
//! dedicated real-time media threads, and bootstrapping the Slint presentation window.

mod runtime;

use anyhow::Context;
use crossbeam_channel::bounded;
use nitiscut_editor::EditorSession;
use nitiscut_ui::{
    wire_editor_and_export_controls, wire_record_controls, wire_window_controls, MainWindow,
};
use runtime::{drain_backend_events, AppRuntime, BackendUiEvent};
use slint::{ComponentHandle, Timer, TimerMode};
use std::cell::RefCell;
use std::rc::Rc;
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

    let (backend_event_tx, backend_event_rx) = bounded::<BackendUiEvent>(16);
    let (app_runtime, record_cmd_tx, export_cmd_tx) =
        AppRuntime::start(window.as_weak(), backend_event_tx)
            .context("failed to start NitisCut media runtime")?;

    wire_record_controls(&window, Some(record_cmd_tx));

    let editor_session = Rc::new(RefCell::new(EditorSession::default()));
    wire_editor_and_export_controls(&window, Rc::clone(&editor_session), Some(export_cmd_tx));

    window.on_mode_changed(|mode| {
        let mode_name = if mode == 0 { "Gravar" } else { "Editar" };
        tracing::info!(mode = mode_name, "switched active workspace mode");
    });

    // Periodic lightweight UI poll for completed recordings & voiceovers
    let poll_timer = Timer::default();
    let weak_poll = window.as_weak();
    poll_timer.start(TimerMode::Repeated, Duration::from_millis(120), move || {
        if let Some(win) = weak_poll.upgrade() {
            drain_backend_events(&win, &editor_session, &backend_event_rx);
        }
    });

    window.run().context("Slint event loop exited with error")?;
    app_runtime.shutdown();
    Ok(())
}
