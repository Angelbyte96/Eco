//! `eco-gui`: opens the Eco window without a console window (S4).
//!
//! `eco.exe` is a console program so the CLI can print; started from Explorer
//! on Windows it also opens a console next to the window. This binary is the
//! same window (`eco` with no subcommand) built for the Windows GUI subsystem,
//! so it has no console; its log goes to `serve.log` in the data folder.

#![cfg_attr(windows, windows_subsystem = "windows")]

use std::fs::OpenOptions;
use std::sync::Mutex;

use anyhow::{Context, Result};
use eco_core::AppPaths;
use tracing_subscriber::EnvFilter;

const DEFAULT_FILTER: &str = "eco=info,eco_app=info,eco_core=info,eco_capture=info,eco_transcribe=info,eco_ipc=info,eco_ui=info";

fn main() -> Result<()> {
    let paths = AppPaths::discover().context("no se pudieron determinar las carpetas de Eco")?;
    paths.ensure_dirs()?;
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    // The log holds transcripts: user-only, like `eco toggle-dictado`'s (L14a).
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let log = options
        .open(&paths.serve_log)
        .with_context(|| format!("no se pudo abrir {}", paths.serve_log.display()))?;
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(DEFAULT_FILTER)),
        )
        .with_ansi(false)
        .with_writer(Mutex::new(log))
        .init();
    // Without a console nobody sees the error, so it goes to the log too.
    eco_app::ui::run().inspect_err(|err| {
        tracing::error!(error = format!("{err:#}"), "Eco no pudo abrir la ventana")
    })
}
