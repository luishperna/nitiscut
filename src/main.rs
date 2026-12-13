//! NitisCut Composition Root (`nitis-cut` binary).
//!
//! Responsible for logging initialization, dependency wiring across bounded contexts,
//! runtime management, and bootstrapping the Slint presentation window.

use anyhow::Context;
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
        "starting NitisCut workspace bootstrap"
    );

    nitiscut_ui::run_app().context("failed to run NitisCut UI")?;

    Ok(())
}
