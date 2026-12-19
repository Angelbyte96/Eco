//! `eco-gui`: opens the Eco window without a console window (S4).
//!
//! `eco.exe` is a console program so the CLI can print; started from Explorer
//! on Windows it also opens a console next to the window. This binary is the
//! same window (`eco` with no subcommand) built for the Windows GUI subsystem,
//! so it has no console; its log goes to `serve.log` in the data folder.

#![cfg_attr(windows, windows_subsystem = "windows")]

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};
use eco_core::AppPaths;
use tracing_subscriber::EnvFilter;

const DEFAULT_FILTER: &str = "eco=info,eco_app=info,eco_core=info,eco_capture=info,eco_transcribe=info,eco_ipc=info,eco_ui=info";

/// Last-resort log for a start that never reached `serve.log`.
const FALLBACK_LOG: &str = "eco-gui-error.log";

fn main() -> Result<()> {
    // R4-005: with the GUI subsystem there is no console, so a failure before
    // the log is open (the data folders, `serve.log` itself) would leave no
    // trace at all. The trace goes to the system temp folder, always writable.
    start().inspect_err(|err| {
        let _ = report_failure(&std::env::temp_dir(), &format!("{err:#}"));
    })
}

/// Where the last-resort log sits inside `dir`.
fn fallback_log(dir: &Path) -> PathBuf {
    dir.join(FALLBACK_LOG)
}

/// Appends one line about a startup failure to [`FALLBACK_LOG`] inside `dir`.
///
/// The line can name paths and settings, so the file is user-only like
/// `serve.log` on Unix.
fn report_failure(dir: &Path, message: &str) -> std::io::Result<()> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(fallback_log(dir))?;
    writeln!(file, "{message}")
}

fn start() -> Result<()> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_before_the_log_is_open_leaves_a_trace() {
        // R4-005: with the GUI subsystem there is no console, so the error of a
        // start that never reached `serve.log` must end up somewhere readable.
        let dir = tempfile::tempdir().expect("carpeta temporal");
        report_failure(dir.path(), "no se pudo abrir serve.log").expect("traza escrita");
        report_failure(dir.path(), "no se encontraron las carpetas de Eco").expect("traza escrita");

        let text = std::fs::read_to_string(dir.path().join(FALLBACK_LOG)).expect("traza legible");
        assert_eq!(
            text,
            "no se pudo abrir serve.log\nno se encontraron las carpetas de Eco\n"
        );
    }

    #[test]
    fn the_fallback_log_lives_in_the_temp_folder() {
        // R4-005: it is a last resort next to the system temp folder, not in the
        // data folder that may be exactly what could not be opened.
        assert_eq!(
            fallback_log(&std::env::temp_dir()),
            std::env::temp_dir().join("eco-gui-error.log")
        );
    }
}
