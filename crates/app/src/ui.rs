//! `eco` / `eco ui`: la ventana de GPUI con la instancia IPC embebida.
//!
//! El servidor escucha en el mismo socket que `eco serve` (S6) y reenvía los
//! comandos al mismo driver, así que `eco toggle-dictado` controla la ventana.
//! El proceso es de instancia única: si ya hay una, el arranque falla.

use anyhow::{Context, Result};
use eco_core::{AppPaths, DriverCommand, DriverEvent, DriverMode};
use eco_ipc::{Request, Server};
use eco_ui::tray::{self, UiCommand};
use tracing::{info, warn};

use crate::driver;

/// Opens the window and keeps the IPC server and the driver alive until the
/// window closes.
pub fn run() -> Result<()> {
    let paths = AppPaths::discover().context("no se pudieron determinar las carpetas de Eco")?;
    paths.ensure_dirs()?;
    // Bind the socket before opening the window so `eco toggle-dictado` finds
    // the instance as soon as it starts (T3 single-instance rules stay intact).
    let server = Server::bind(&paths.socket_path)
        .with_context(|| format!("no se pudo escuchar en {}", paths.socket_path.display()))?;
    info!(
        socket = %paths.socket_path.display(),
        "eco escuchando (usá «eco toggle-dictado» o el atajo)"
    );

    let (commands, command_rx) = flume::unbounded::<DriverCommand>();
    let (events, event_rx) = flume::unbounded::<DriverEvent>();
    let driver_thread = driver::spawn(paths, command_rx, events, DriverMode::Ui)?;

    let handler_tx = commands.clone();
    let server_handle = server
        .serve(move |request: Request| driver::ipc_dispatch(&handler_tx, request))
        .context("no se pudo iniciar el servidor IPC")?;

    // S3: the top-bar indicator talks to the driver directly (Grabar/Detener)
    // and to the window through `ui_commands` (sections, Copiar, Salir).
    let (ui_commands_tx, ui_commands) = flume::unbounded::<UiCommand>();
    let tray = tray::start(commands.clone(), ui_commands_tx);

    let outcome = eco_ui::run(eco_ui::UiChannels {
        events: event_rx,
        commands: commands.clone(),
        // S20: the Aceleración row only exists in CUDA builds.
        cuda: cfg!(feature = "cuda"),
        ui_commands,
        tray: tray.clone(),
    });

    // Close the window first, then stop the driver (it saves an open recording).
    let _ = commands.send(DriverCommand::Quit);
    drop(server_handle);
    if driver_thread.join().is_err() {
        warn!("el hilo del dictado terminó con pánico");
    }
    if let Some(tray) = tray {
        tray.shutdown();
    }
    outcome
}
