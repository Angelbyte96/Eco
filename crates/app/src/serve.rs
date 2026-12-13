//! `eco serve`: instancia sin ventana que escucha por IPC y maneja la sesión.
//!
//! El servidor corre en su propio hilo ([`eco_ipc::Server::serve`]) y reenvía
//! cada comando al driver compartido ([`crate::driver`]), el mismo que usa la
//! ventana de GPUI. Así `eco toggle-dictado` funciona igual con cualquiera de
//! las dos instancias (S6).

use anyhow::{Context, Result};
use eco_core::{AppPaths, DriverCommand, DriverEvent, DriverMode};
use eco_ipc::{Request, Server};
use tracing::{info, warn};

use crate::driver;

/// Runs the headless instance until a `quit` request or a server failure.
pub fn run() -> Result<()> {
    let paths = AppPaths::discover().context("no se pudieron determinar las carpetas de Eco")?;
    paths.ensure_dirs()?;
    let server = Server::bind(&paths.socket_path)
        .with_context(|| format!("no se pudo escuchar en {}", paths.socket_path.display()))?;
    info!(
        socket = %paths.socket_path.display(),
        "eco serve escuchando (usá «eco toggle-dictado» para dictar)"
    );

    let (commands, command_rx) = flume::unbounded::<DriverCommand>();
    let (events, event_rx) = flume::unbounded::<DriverEvent>();
    let driver_thread = driver::spawn(paths, command_rx, events, DriverMode::Headless)?;

    // S15: the model loads in the background; a toggle can arrive before it is ready.
    let _ = commands.send(DriverCommand::StartModelLoad);

    let handler_tx = commands.clone();
    let server_handle = server
        .serve(move |request: Request| driver::ipc_dispatch(&handler_tx, request))
        .context("no se pudo iniciar el servidor IPC")?;

    // The driver logs transitions itself; this headless instance has no other
    // consumer for the event channel.
    drop(event_rx);

    let server_result = server_handle.join();
    let _ = commands.send(DriverCommand::Quit);
    if driver_thread.join().is_err() {
        warn!("el hilo del dictado terminó con pánico");
    }
    server_result?;
    Ok(())
}
