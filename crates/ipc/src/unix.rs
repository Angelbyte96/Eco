//! Unix-domain socket transport.
//!
//! The listener is created with mode `0600` (user only) because this is a
//! local control channel, not a network service. A socket file left behind by
//! a crashed instance has no listener: [`Server::bind`] detects it by trying to
//! connect and replaces it. A live socket answers that probe, so a second
//! instance gets [`IpcError::AlreadyRunning`] instead of stealing it.
//!
//! [`Server::serve`] runs the accept loop on its own thread and hands every
//! request to a handler closure. The handler usually forwards the request over
//! a channel to the process that owns the dictation session; that is how
//! `eco serve` works now and how the GPUI process embeds it later.
//!
//! Windows is documented only (S17): a future backend binds a named pipe
//! (e.g. `\\.\pipe\eco-<user>`) and exposes the same `connect`/`request` and
//! `Server`/`ServerHandle` API, keeping protocol and callers unchanged.

use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use tracing::{error, warn};

use crate::protocol::{
    ProtocolError, Reply, Request, decode_reply, decode_request, encode_reply, encode_request,
};

/// Longest line accepted from a peer, to bound memory use.
pub const MAX_LINE: usize = 1024 * 1024;

/// How long a peer may take to send a line before it is dropped.
const IO_TIMEOUT: Duration = Duration::from_secs(5);

/// How often the accept loop checks the shutdown flag.
const POLL_INTERVAL: Duration = Duration::from_millis(25);

/// A transport-level failure. Messages are in Spanish because the CLI shows them.
#[derive(Debug, thiserror::Error)]
pub enum IpcError {
    #[error("ya hay una instancia de Eco escuchando en {0}")]
    AlreadyRunning(PathBuf),
    #[error("no se pudo crear el socket {path}: {source}")]
    Bind {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("no se pudo conectar con la instancia de Eco en {path}: {source}")]
    Connect {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("no se pudo limpiar el socket {path}: {source}")]
    Cleanup {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("error de entrada/salida en el canal IPC: {0}")]
    Io(#[from] std::io::Error),
    #[error("error de protocolo: {0}")]
    Protocol(#[from] ProtocolError),
    #[error("la conexión se cerró antes de recibir una respuesta")]
    Closed,
    #[error("la línea recibida supera el límite de {MAX_LINE} bytes")]
    LineTooLong,
    #[error("no se pudo iniciar el hilo del servidor: {0}")]
    Thread(std::io::Error),
}

/// One client or server end of a connection. Requests and replies are read and
/// written as single lines.
pub struct Connection {
    stream: BufReader<UnixStream>,
}

impl Connection {
    fn new(stream: UnixStream) -> Result<Self, IpcError> {
        stream.set_read_timeout(Some(IO_TIMEOUT))?;
        stream.set_write_timeout(Some(IO_TIMEOUT))?;
        Ok(Self {
            stream: BufReader::new(stream),
        })
    }

    /// Sends one request line.
    pub fn send_request(&mut self, request: &Request) -> Result<(), IpcError> {
        self.write_line(&encode_request(request))
    }

    /// Reads one reply line.
    pub fn read_reply(&mut self) -> Result<Reply, IpcError> {
        let line = self.read_line()?;
        Ok(decode_reply(&line)?)
    }

    /// Reads one request line (server side).
    pub fn read_request(&mut self) -> Result<Request, IpcError> {
        let line = self.read_line()?;
        Ok(decode_request(&line)?)
    }

    /// Sends one reply line (server side).
    pub fn send_reply(&mut self, reply: &Reply) -> Result<(), IpcError> {
        self.write_line(&encode_reply(reply))
    }

    /// Writes a raw line; used by tests and protocol tooling.
    pub fn write_line(&mut self, line: &str) -> Result<(), IpcError> {
        let stream = self.stream.get_mut();
        stream.write_all(line.as_bytes())?;
        stream.flush()?;
        Ok(())
    }

    fn read_line(&mut self) -> Result<String, IpcError> {
        let mut line = Vec::new();
        loop {
            let (chunk, taken) = {
                let available = self.stream.fill_buf()?;
                if available.is_empty() {
                    return Err(IpcError::Closed);
                }
                let take = match available.iter().position(|byte| *byte == b'\n') {
                    Some(index) => index + 1,
                    None => available.len(),
                };
                (available[..take].to_vec(), take)
            };
            if line.len() + chunk.len() > MAX_LINE {
                return Err(IpcError::LineTooLong);
            }
            let complete = chunk.last() == Some(&b'\n');
            line.extend_from_slice(&chunk);
            self.stream.consume(taken);
            if complete {
                break;
            }
        }
        String::from_utf8(line).map_err(|_| IpcError::Protocol(ProtocolError::NotUtf8))
    }
}

/// Bound listening socket. Dropping it without serving removes the file.
pub struct Server {
    listener: Option<UnixListener>,
    path: PathBuf,
    cleanup: bool,
    /// Exclusive instance lock, held for the whole server lifetime.
    lock: Option<File>,
}

/// Path of the lock file that serializes startup for `socket`.
pub fn lock_path(socket: &Path) -> PathBuf {
    let mut name = socket.as_os_str().to_owned();
    name.push(".lock");
    PathBuf::from(name)
}

/// Takes the exclusive instance lock for `socket` without blocking.
///
/// The lock file is never deleted: removing it while held would let a new
/// instance lock a fresh inode and run alongside the current one.
fn acquire_instance_lock(socket: &Path) -> Result<File, IpcError> {
    let path = lock_path(socket);
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|source| IpcError::Bind {
            path: socket.to_path_buf(),
            source,
        })?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(&path)
        .map_err(|source| IpcError::Bind {
            path: socket.to_path_buf(),
            source,
        })?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => {
            Err(IpcError::AlreadyRunning(socket.to_path_buf()))
        }
        Err(std::fs::TryLockError::Error(source)) => Err(IpcError::Bind {
            path: socket.to_path_buf(),
            source,
        }),
    }
}

impl Server {
    /// Binds `path`, replacing a stale socket file but never a live instance.
    ///
    /// Startup is serialized by an exclusive lock on `<path>.lock`, held until
    /// the server stops, so the stale-socket probe, its removal and the bind
    /// can never interleave with another instance starting at the same time.
    pub fn bind(path: &Path) -> Result<Self, IpcError> {
        let lock = acquire_instance_lock(path)?;
        if path.exists() {
            match UnixStream::connect(path) {
                Ok(_) => return Err(IpcError::AlreadyRunning(path.to_path_buf())),
                Err(_) => {
                    warn!(
                        socket = %path.display(),
                        "socket huérfano de una instancia anterior; lo reemplazo"
                    );
                    match std::fs::remove_file(path) {
                        Ok(()) => {}
                        Err(source) if source.kind() == std::io::ErrorKind::NotFound => {}
                        Err(source) => {
                            return Err(IpcError::Cleanup {
                                path: path.to_path_buf(),
                                source,
                            });
                        }
                    }
                }
            }
        }
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|source| IpcError::Bind {
                path: path.to_path_buf(),
                source,
            })?;
        }
        let listener = UnixListener::bind(path).map_err(|source| match source.kind() {
            std::io::ErrorKind::AddrInUse => IpcError::AlreadyRunning(path.to_path_buf()),
            _ => IpcError::Bind {
                path: path.to_path_buf(),
                source,
            },
        })?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(
            |source| IpcError::Bind {
                path: path.to_path_buf(),
                source,
            },
        )?;
        Ok(Self {
            listener: Some(listener),
            path: path.to_path_buf(),
            cleanup: true,
            lock: Some(lock),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Runs the accept loop on a new thread and returns its control handle.
    pub fn serve<H>(mut self, handler: H) -> Result<ServerHandle, IpcError>
    where
        H: FnMut(Request) -> Reply + Send + 'static,
    {
        let listener = self.listener.take().ok_or_else(|| {
            IpcError::Thread(std::io::Error::other("el servidor ya estaba en marcha"))
        })?;
        let path = self.path.clone();
        let shutdown = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&shutdown);
        let thread = thread::Builder::new()
            .name("eco-ipc".into())
            .spawn(move || accept_loop(listener, path, handler, flag))
            .map_err(IpcError::Thread)?;
        self.cleanup = false;
        Ok(ServerHandle {
            shutdown,
            thread: Some(thread),
            path: self.path.clone(),
            lock: self.lock.take(),
        })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.listener.take();
        if !self.cleanup {
            return;
        }
        remove_socket(&self.path);
    }
}

/// A running server. Dropping the handle stops it and joins the thread.
pub struct ServerHandle {
    shutdown: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    path: PathBuf,
    /// Instance lock; fields drop after `Drop::drop` joins the thread, so the
    /// lock is released only once the socket file has been removed.
    #[allow(dead_code)]
    lock: Option<File>,
}

impl ServerHandle {
    pub fn socket_path(&self) -> &Path {
        &self.path
    }

    /// Asks the accept loop to stop after the current connection.
    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Relaxed);
    }

    /// Waits for the accept loop to finish on its own (after `quit`).
    ///
    /// Use [`ServerHandle::shutdown`] first when the loop must be stopped
    /// without a `quit` request. Dropping the handle does both.
    pub fn join(mut self) -> Result<(), IpcError> {
        match self.thread.take() {
            Some(thread) => thread.join().map_err(|_| {
                IpcError::Thread(std::io::Error::other(
                    "el hilo del servidor terminó con pánico",
                ))
            }),
            None => Ok(()),
        }
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.shutdown();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Opens a connection to a running instance.
pub fn connect(path: &Path) -> Result<Connection, IpcError> {
    let stream = UnixStream::connect(path).map_err(|source| IpcError::Connect {
        path: path.to_path_buf(),
        source,
    })?;
    Connection::new(stream)
}

/// Sends one request and reads the reply.
pub fn request(path: &Path, request: &Request) -> Result<Reply, IpcError> {
    let mut connection = connect(path)?;
    connection.send_request(request)?;
    connection.read_reply()
}

fn accept_loop<H>(listener: UnixListener, path: PathBuf, mut handler: H, shutdown: Arc<AtomicBool>)
where
    H: FnMut(Request) -> Reply,
{
    if let Err(err) = listener.set_nonblocking(true) {
        error!(error = %err, "no se pudo configurar el socket como no bloqueante");
    }
    while !shutdown.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _address)) => {
                if handle_connection(stream, &mut handler) {
                    break;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(POLL_INTERVAL);
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err) => {
                error!(error = %err, "el socket IPC dejó de aceptar conexiones");
                break;
            }
        }
    }
    drop(listener);
    remove_socket(&path);
}

/// Serves one connection; returns true when it carried `quit`.
fn handle_connection<H>(stream: UnixStream, handler: &mut H) -> bool
where
    H: FnMut(Request) -> Reply,
{
    let mut connection = match Connection::new(stream) {
        Ok(connection) => connection,
        Err(err) => {
            warn!(error = %err, "no se pudo preparar la conexión IPC");
            return false;
        }
    };
    let request = match connection.read_request() {
        Ok(request) => request,
        Err(IpcError::Protocol(err)) => {
            warn!(error = %err, "comando IPC rechazado");
            let _ = connection.send_reply(&Reply::Error {
                message: err.to_string(),
            });
            return false;
        }
        Err(err) => {
            warn!(error = %err, "no se pudo leer el comando IPC");
            return false;
        }
    };
    let quit = request == Request::Quit;
    let reply = handler(request);
    if let Err(err) = connection.send_reply(&reply) {
        warn!(error = %err, "no se pudo enviar la respuesta IPC");
    }
    quit
}

fn remove_socket(path: &Path) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => warn!(socket = %path.display(), error = %err, "no se pudo borrar el socket"),
    }
}
