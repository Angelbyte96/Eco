//! `eco` / `eco ui`: la ventana de GPUI con la instancia IPC embebida.
//!
//! El servidor escucha en el mismo socket que `eco serve` (S6) y reenvía los
//! comandos al mismo driver, así que `eco toggle-dictado` controla la ventana.
//! El proceso es de instancia única: si ya hay una, el segundo arranque le pide
//! que muestre su ventana (`show`, S10) y termina sin abrir otra.

use std::path::Path;

use anyhow::{Context, Result, bail};
use eco_core::{AppPaths, DriverCommand, DriverEvent, DriverMode};
use eco_ipc::{IpcError, Reply, Request, Server};
use eco_ui::tray::{self, UiCommand};
use flume::Sender;
use tracing::{info, warn};

use crate::driver;

/// Opens the window and keeps the IPC server and the driver alive until the
/// window closes.
pub fn run() -> Result<()> {
    let paths = AppPaths::discover().context("no se pudieron determinar las carpetas de Eco")?;
    paths.ensure_dirs()?;
    // Bind the socket before opening the window so `eco toggle-dictado` finds
    // the instance as soon as it starts (T3 single-instance rules stay intact).
    let server = match Server::bind(&paths.socket_path) {
        Ok(server) => server,
        // S10: there is already an instance; ask it to show its window and
        // leave with success instead of failing as a second instance.
        Err(IpcError::AlreadyRunning(_)) => {
            if let Err(err) = show_running_instance(&paths.socket_path) {
                // Keep the original error as context so the log explains that
                // the instance exists and what it answered.
                return Err(err.context(IpcError::AlreadyRunning(paths.socket_path.clone())));
            }
            info!(
                socket = %paths.socket_path.display(),
                "Eco ya estaba abierto; le pedí que muestre su ventana"
            );
            return Ok(());
        }
        Err(err) => {
            return Err(err).with_context(|| {
                format!("no se pudo escuchar en {}", paths.socket_path.display())
            });
        }
    };
    info!(
        socket = %paths.socket_path.display(),
        "eco escuchando (usá «eco toggle-dictado» o el atajo)"
    );

    let (commands, command_rx) = flume::unbounded::<DriverCommand>();
    let (events, event_rx) = flume::unbounded::<DriverEvent>();
    // S3: the top-bar indicator talks to the driver directly (Grabar/Detener)
    // and to the window through `ui_commands` (sections, Copiar, Salir).
    // S10: the IPC server shares this channel to show the window.
    let (ui_commands_tx, ui_commands) = flume::unbounded::<UiCommand>();
    let driver_thread = driver::spawn(paths, command_rx, events, DriverMode::Ui)?;

    let handler_tx = commands.clone();
    let window_tx = ui_commands_tx.clone();
    let server_handle = server
        .serve(move |request: Request| match request {
            Request::Show => show_window(&window_tx, &handler_tx),
            other => driver::ipc_dispatch(&handler_tx, other),
        })
        .context("no se pudo iniciar el servidor IPC")?;

    let tray = tray::start(commands.clone(), ui_commands_tx);

    let outcome = eco_ui::run(eco_ui::UiChannels {
        events: event_rx,
        commands: commands.clone(),
        // S20: the Aceleración row only exists in GPU builds.
        cuda: eco_transcribe::GPU_BUILT,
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

/// S10: a `show` request makes the window present itself and is acknowledged
/// with the current state, like a `toggle` ack.
fn show_window(window: &Sender<UiCommand>, commands: &Sender<DriverCommand>) -> Reply {
    if window.send(UiCommand::OpenWindow).is_err() {
        return Reply::Error {
            message: "la ventana de Eco no está disponible".into(),
        };
    }
    match driver::ipc_dispatch(commands, Request::Status) {
        Reply::Status { state, .. } => Reply::Ack { state },
        other => other,
    }
}

/// S10: asks the instance that already owns the socket to show its window.
///
/// A window instance acknowledges (or reports its state); the headless
/// `eco serve` has no window and answers a Spanish error, which this returns so
/// the second launch can explain why nothing appeared.
fn show_running_instance(socket: &Path) -> Result<()> {
    match eco_ipc::request(socket, &Request::Show)
        .context("no se pudo pedir a la instancia de Eco que muestre su ventana")?
    {
        Reply::Ack { .. } | Reply::Status { .. } => Ok(()),
        Reply::Error { message } => bail!("{message}"),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use eco_ipc::ServerHandle;

    use super::*;

    /// A server that records every `show` and answers with `reply`, standing in
    /// for the instance a second launch talks to.
    fn serve_answering_show(
        path: &Path,
        reply: Reply,
    ) -> Result<(ServerHandle, Arc<AtomicUsize>), Box<dyn std::error::Error>> {
        let shows = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&shows);
        let handle = Server::bind(path)?.serve(move |request| match request {
            Request::Show => {
                seen.fetch_add(1, Ordering::SeqCst);
                reply.clone()
            }
            _ => Reply::Error {
                message: "no soportado en la prueba".into(),
            },
        })?;
        Ok((handle, shows))
    }

    #[test]
    fn the_second_launch_asks_the_running_instance_to_show_its_window()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("eco.sock");
        let (handle, shows) = serve_answering_show(
            &path,
            Reply::Ack {
                state: "idle".into(),
            },
        )?;

        show_running_instance(&path)?;

        assert_eq!(
            shows.load(Ordering::SeqCst),
            1,
            "la instancia recibió «show»"
        );
        handle.shutdown();
        handle.join()?;
        Ok(())
    }

    #[test]
    fn a_headless_instance_reports_that_it_has_no_window() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("eco.sock");
        let (handle, shows) = serve_answering_show(
            &path,
            Reply::Error {
                message: "la ventana no está abierta: esta instancia corre sin interfaz".into(),
            },
        )?;

        let err = show_running_instance(&path).expect_err("eco serve no tiene ventana");
        assert!(
            err.to_string().contains("no está abierta"),
            "el mensaje del servidor llega al usuario: {err}"
        );
        assert_eq!(
            shows.load(Ordering::SeqCst),
            1,
            "la instancia recibió «show»"
        );
        handle.shutdown();
        handle.join()?;
        Ok(())
    }
}
