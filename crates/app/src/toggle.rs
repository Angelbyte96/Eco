//! `eco toggle-dictado`: envía el comando a la instancia en ejecución y la
//! arranca si todavía no hay ninguna.
//!
//! Si no hay nadie escuchando, se lanza la ventana de Eco (`eco` sin
//! subcomando) desacoplada (con `setsid` cuando está disponible; en Windows,
//! como proceso separado sin consola) y su salida va a `serve.log` en la carpeta
//! de datos (`~/.local/share/eco/` en Linux). Después se espera como máximo
//! 5 segundos a que el canal de control acepte conexiones.

use std::fs::{File, OpenOptions};
use std::io::ErrorKind;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use eco_core::AppPaths;
use eco_ipc::{Connection, IpcError, Reply, Request, connect};
use tracing::{info, warn};

/// How long to wait for a freshly started instance to listen.
const START_TIMEOUT: Duration = Duration::from_secs(5);
/// Delay between connection attempts while the instance starts.
const RETRY_DELAY: Duration = Duration::from_millis(100);

pub fn run() -> Result<()> {
    let paths = AppPaths::discover().context("no se pudieron determinar las carpetas de Eco")?;
    paths.ensure_dirs()?;

    let reply = match connect(&paths.socket_path) {
        Ok(mut connection) => {
            connection
                .send_request(&Request::ToggleDictation)
                .context("no se pudo enviar el comando «toggle»")?;
            connection
                .read_reply()
                .context("no se pudo leer la respuesta de Eco")?
        }
        Err(IpcError::Connect { .. }) => {
            info!("no hay una instancia de Eco; la inicio");
            start_instance(&paths)?;
            let mut connection = wait_for_socket(&paths)?;
            connection
                .send_request(&Request::ToggleDictation)
                .context("no se pudo enviar el comando «toggle»")?;
            connection
                .read_reply()
                .context("no se pudo leer la respuesta de Eco")?
        }
        Err(err) => return Err(err).context("no se pudo conectar con la instancia de Eco"),
    };
    report(reply)
}

/// Retries until the socket accepts connections or the bounded wait expires.
fn wait_for_socket(paths: &AppPaths) -> Result<Connection> {
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        match connect(&paths.socket_path) {
            Ok(connection) => return Ok(connection),
            Err(IpcError::Connect { .. }) if Instant::now() < deadline => {
                thread::sleep(RETRY_DELAY)
            }
            Err(IpcError::Connect { .. }) => bail!(
                "Eco no arrancó en 5 segundos. Revisá el registro en {}.",
                paths.serve_log.display()
            ),
            Err(err) => return Err(err).context("no se pudo conectar con la instancia de Eco"),
        }
    }
}

fn start_instance(paths: &AppPaths) -> Result<()> {
    let exe =
        std::env::current_exe().context("no se pudo determinar la ruta del ejecutable de Eco")?;
    match spawn(&exe, paths, true) {
        Ok(_) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => {
            warn!("no se encontró «setsid»; inicio Eco sin desacoplarlo de la terminal");
            spawn(&exe, paths, false)
                .map(|_child| ())
                .context("no se pudo iniciar la ventana de Eco")
        }
        Err(err) => Err(err).context("no se pudo iniciar la ventana de Eco"),
    }
}

/// Starts the Eco window (`eco` with no subcommand) with its stdio in the log
/// file. `via_setsid` detaches it from the terminal so closing the terminal
/// does not stop the instance.
fn spawn(exe: &Path, paths: &AppPaths, via_setsid: bool) -> std::io::Result<Child> {
    let out = open_log(&paths.serve_log)?;
    let err = open_log(&paths.serve_log)?;
    let mut command = if via_setsid && cfg!(unix) {
        let mut command = Command::new("setsid");
        command.arg(exe);
        command
    } else {
        Command::new(exe)
    };
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // No console window, and not tied to the terminal that ran the shortcut.
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::from(out))
        .stderr(Stdio::from(err))
        .spawn()
}

/// Opens the log file; it contains transcripts, so it is private to the user
/// (mode `0600`, L14a). `create` applies the mode only on the first creation;
/// an existing file is tightened too.
fn open_log(path: &Path) -> std::io::Result<File> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

fn report(reply: Reply) -> Result<()> {
    match reply {
        Reply::Ack { state } => {
            println!("{}", describe(&state));
            Ok(())
        }
        Reply::Status { state, detail } => {
            match detail {
                Some(detail) => println!("{}: {detail}", describe(&state)),
                None => println!("{}", describe(&state)),
            }
            Ok(())
        }
        Reply::Error { message } => bail!("{message}"),
    }
}

/// Spanish label for the state tokens used by the protocol.
fn describe(state: &str) -> String {
    match state {
        "idle" => "Listo".into(),
        "recording" => "● Grabando…".into(),
        "reconnecting" => "Micrófono perdido, reconectando…".into(),
        "waiting_for_model" => "Cargando modelo…".into(),
        "transcribing" => "Transcribiendo…".into(),
        "ready" => "Transcripción lista".into(),
        "error" => "Error".into(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_known_states_in_spanish() {
        assert_eq!(describe("recording"), "● Grabando…");
        assert_eq!(describe("transcribing"), "Transcribiendo…");
        assert_eq!(describe("waiting_for_model"), "Cargando modelo…");
        assert_eq!(describe("ready"), "Transcripción lista");
        assert_eq!(describe("idle"), "Listo");
        assert_eq!(describe("reconnecting"), "Micrófono perdido, reconectando…");
        assert_eq!(describe("error"), "Error");
    }

    #[test]
    fn unknown_state_is_shown_verbatim() {
        assert_eq!(describe("raro"), "raro");
    }

    #[test]
    fn ack_is_success() {
        assert!(
            report(Reply::Ack {
                state: "recording".into()
            })
            .is_ok()
        );
    }

    #[test]
    fn status_reply_is_success() {
        assert!(
            report(Reply::Status {
                state: "ready".into(),
                detail: Some("hola".into())
            })
            .is_ok()
        );
    }

    #[test]
    fn server_error_fails_with_its_message() {
        let error = report(Reply::Error {
            message: "Todavía transcribiendo…".into(),
        })
        .expect_err("un error del servidor no es éxito");
        assert_eq!(error.to_string(), "Todavía transcribiendo…");
    }
}
