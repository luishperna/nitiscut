//! Presentation adapter built on Slint 1.x.
//!
//! Strictly decoupled from capture hardware, motion analysis, and FFmpeg processes.
//! All visual tokens are centralized in `ui/theme.slint`.

use slint::ComponentHandle;

#[allow(
    unsafe_code,
    clippy::unwrap_used,
    clippy::expect_used,
    missing_debug_implementations
)]
mod generated {
    slint::include_modules!();
}

pub use generated::{MainWindow, Theme};

/// Errors emitted by the Slint presentation layer.
#[derive(Debug, thiserror::Error)]
pub enum UiError {
    /// Failure originating from the Slint runtime or windowing backend.
    #[error("slint platform error: {0}")]
    Platform(#[from] slint::PlatformError),
}

/// Instantiates and runs the frameless NitisCut main window.
pub fn run_app() -> Result<(), UiError> {
    let window = MainWindow::new()?;
    let weak = window.as_weak();

    window.on_request_close(move || {
        if let Some(win) = weak.upgrade() {
            if let Err(err) = win.hide() {
                tracing::error!(error = %err, "failed to hide main window on close");
            }
        }
    });

    window.run()?;
    Ok(())
}
