//! Server and client over a real Unix socket (a named pipe on Windows) named
//! after a path in a temporary directory.
//!
//! No audio device and no model is involved: the handler is a counter.
//! Integration-test crates are not compiled with `cfg(test)`, so they avoid
//! `unwrap`/`expect`/`panic` and return errors instead.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use eco_ipc::{IpcError, Reply, Request, Server, connect, request};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn temp_socket() -> Result<(tempfile::TempDir, PathBuf), std::io::Error> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("eco.sock");
    Ok((dir, path))
}

/// A handler that toggles between `idle` and `recording`.
fn handler() -> impl FnMut(Request) -> Reply + Send + 'static {
    let recording = Arc::new(AtomicBool::new(false));
    move |request| match request {
        Request::ToggleDictation => {
            let now = !recording.fetch_xor(true, Ordering::SeqCst);
            Reply::Ack {
                state: if now { "recording" } else { "idle" }.into(),
            }
        }
        Request::Status => Reply::Status {
            state: if recording.load(Ordering::SeqCst) {
                "recording"
            } else {
                "idle"
            }
            .into(),
            detail: None,
        },
        Request::Quit => Reply::Ack {
            state: "idle".into(),
        },
    }
}

fn assert_status(path: &Path, state: &str) -> TestResult {
    assert_eq!(
        request(path, &Request::Status)?,
        Reply::Status {
            state: state.into(),
            detail: None
        }
    );
    Ok(())
}

#[test]
fn toggle_status_and_quit_over_the_socket() -> TestResult {
    let (_dir, path) = temp_socket()?;
    let server = Server::bind(&path)?;
    assert_eq!(server.path(), path);
    let handle = server.serve(handler())?;
    #[cfg(unix)]
    assert!(path.exists(), "el socket existe mientras la instancia vive");

    assert_eq!(
        request(&path, &Request::ToggleDictation)?,
        Reply::Ack {
            state: "recording".into()
        }
    );
    assert_status(&path, "recording")?;
    assert_eq!(
        request(&path, &Request::ToggleDictation)?,
        Reply::Ack {
            state: "idle".into()
        }
    );
    assert_status(&path, "idle")?;

    assert_eq!(
        request(&path, &Request::Quit)?,
        Reply::Ack {
            state: "idle".into()
        }
    );
    handle.join()?;
    #[cfg(unix)]
    assert!(!path.exists(), "quitar la instancia borra el socket");
    assert!(matches!(connect(&path), Err(IpcError::Connect { .. })));
    Ok(())
}

#[cfg(unix)]
#[test]
fn stale_socket_file_is_replaced() -> TestResult {
    let (_dir, path) = temp_socket()?;
    // A crashed instance leaves the file but no listener.
    {
        let stale = std::os::unix::net::UnixListener::bind(&path)?;
        drop(stale);
    }
    assert!(path.exists(), "el socket huérfano quedó en disco");

    let server = Server::bind(&path)?;
    let handle = server.serve(handler())?;
    assert_status(&path, "idle")?;

    handle.shutdown();
    handle.join()?;
    assert!(!path.exists());
    Ok(())
}

#[test]
fn instance_mid_startup_is_not_raced() -> TestResult {
    // Another instance holds the startup lock but has not bound yet, so the
    // socket file still looks stale. Binding must fail without touching it,
    // otherwise both instances end up running and one becomes unreachable.
    let (dir, path) = temp_socket()?;
    #[cfg(unix)]
    {
        let stale = std::os::unix::net::UnixListener::bind(&path)?;
        drop(stale);
    }
    let lock = std::fs::File::create(dir.path().join("eco.sock.lock"))?;
    lock.try_lock()?;
    #[cfg(unix)]
    let inode_before = std::os::unix::fs::MetadataExt::ino(&std::fs::metadata(&path)?);

    match Server::bind(&path) {
        Err(IpcError::AlreadyRunning(reported)) => assert_eq!(reported, path),
        Err(other) => return Err(format!("se esperaba AlreadyRunning, se obtuvo: {other}").into()),
        Ok(_) => return Err("no debe arrancar mientras otra instancia tiene el lock".into()),
    }
    #[cfg(unix)]
    {
        let inode_after = std::os::unix::fs::MetadataExt::ino(&std::fs::metadata(&path)?);
        assert_eq!(
            inode_before, inode_after,
            "el socket de la otra instancia no se toca"
        );
    }

    // Once the other instance gives up, startup works and replaces the stale file.
    drop(lock);
    let handle = Server::bind(&path)?.serve(handler())?;
    assert_status(&path, "idle")?;
    handle.shutdown();
    handle.join()?;
    Ok(())
}

#[test]
fn live_socket_is_not_stolen() -> TestResult {
    let (_dir, path) = temp_socket()?;
    let first = Server::bind(&path)?.serve(handler())?;

    match Server::bind(&path) {
        Err(IpcError::AlreadyRunning(reported)) => assert_eq!(reported, path),
        Err(other) => return Err(format!("se esperaba AlreadyRunning, se obtuvo: {other}").into()),
        Ok(_) => {
            return Err("la segunda instancia no debe adueñarse del socket vivo".into());
        }
    }
    #[cfg(unix)]
    assert!(
        path.exists(),
        "el socket de la instancia viva sigue en su lugar"
    );
    assert_status(&path, "idle")?;

    first.shutdown();
    first.join()?;
    Ok(())
}

#[cfg(unix)]
#[test]
fn socket_file_is_user_only() -> TestResult {
    use std::os::unix::fs::PermissionsExt;

    let (_dir, path) = temp_socket()?;
    let server = Server::bind(&path)?;
    let mode = std::fs::metadata(&path)?.permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "el canal de control es solo para el usuario");
    drop(server);
    assert!(
        !path.exists(),
        "soltar el servidor sin servir también limpia"
    );
    Ok(())
}

#[cfg(windows)]
#[test]
fn each_path_gets_its_own_stable_pipe() -> TestResult {
    let (_dir_a, a) = temp_socket()?;
    let (_dir_b, b) = temp_socket()?;
    assert_eq!(eco_ipc::pipe_name(&a), eco_ipc::pipe_name(&a));
    assert_ne!(eco_ipc::pipe_name(&a), eco_ipc::pipe_name(&b));
    assert!(eco_ipc::pipe_name(&a).starts_with("eco-"));

    // Two instances on different paths run side by side.
    let first = Server::bind(&a)?.serve(handler())?;
    let second = Server::bind(&b)?.serve(handler())?;
    request(&a, &Request::ToggleDictation)?;
    assert_status(&a, "recording")?;
    assert_status(&b, "idle")?;
    first.shutdown();
    second.shutdown();
    first.join()?;
    second.join()?;
    Ok(())
}

#[test]
fn malformed_commands_are_rejected_and_the_server_keeps_serving() -> TestResult {
    let (_dir, path) = temp_socket()?;
    let handle = Server::bind(&path)?.serve(handler())?;

    let mut conn = connect(&path)?;
    conn.write_line("esto no es un comando\n")?;
    match conn.read_reply()? {
        Reply::Error { message } => assert!(!message.is_empty(), "mensaje de error legible"),
        other => {
            return Err(format!("se esperaba un error de protocolo, se obtuvo: {other:?}").into());
        }
    }
    drop(conn);

    assert_status(&path, "idle")?;
    assert_eq!(
        request(&path, &Request::Quit)?,
        Reply::Ack {
            state: "idle".into()
        }
    );
    handle.join()?;
    Ok(())
}
