//! Windows named-pipe transport (S6 of the Windows port).
//!
//! Exposes the same API as the Unix backend so the protocol and every caller
//! stay unchanged. The `path` callers pass (`AppPaths::socket_path`) is not a
//! file here: it names the instance. The pipe is `\\.\pipe\eco-<hash>`, where
//! `<hash>` is derived from the path; because the path lives under the user's
//! `%LOCALAPPDATA%`, every user (and every test directory) gets its own pipe.
//!
//! Single instance works as on Unix: an exclusive lock on `<path>.lock` is
//! held for the whole server lifetime. A named pipe disappears with the
//! process that created it, so there is never a stale pipe to replace; a live
//! one answers the connect probe and the second instance gets
//! [`IpcError::AlreadyRunning`]. The default pipe security only grants write
//! access to the creating user, SYSTEM and administrators, so other users
//! cannot send commands.

use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use interprocess::ConnectWaitMode;
use interprocess::local_socket::prelude::*;
use interprocess::local_socket::{
    ConnectOptions, GenericNamespaced, ListenerNonblockingMode, ListenerOptions, Name, Stream,
};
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
    #[error("no se pudo crear el canal {path}: {source}")]
    Bind {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("no se pudo conectar con la instancia de Eco en {path}: {source}")]
    Connect {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("no se pudo limpiar el canal {path}: {source}")]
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

/// Pipe name for the instance identified by `path`: `eco-` plus the FNV-1a
/// hash of the path, so it is stable across builds and needs no escaping.
pub fn pipe_name(path: &Path) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in path.as_os_str().as_encoded_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("eco-{hash:016x}")
}

fn name_for(path: &Path) -> std::io::Result<Name<'static>> {
    pipe_name(path).to_ns_name::<GenericNamespaced>()
}

/// One client or server end of a connection. Requests and replies are read and
/// written as single lines.
///
/// Named pipes have no I/O timeouts (`interprocess` answers `Unsupported`),
/// so each line is read on a short-lived thread and abandoned after
/// [`IO_TIMEOUT`]: a silent peer cannot block the accept loop or the CLI. The
/// abandoned thread ends as soon as that peer closes its end. Writes are single
/// short lines that fit the pipe buffer, so they do not block.
pub struct Connection {
    /// `None` once a read timed out: the stream stays with the reading thread.
    stream: Option<BufReader<Stream>>,
}

impl Connection {
    fn new(stream: Stream) -> Result<Self, IpcError> {
        Ok(Self {
            stream: Some(BufReader::new(stream)),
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
    ///
    /// A named-pipe write waits until the peer reads, so it is bounded like a read.
    pub fn write_line(&mut self, line: &str) -> Result<(), IpcError> {
        let bytes = line.as_bytes().to_vec();
        self.within_timeout("eco-ipc-write", move |stream| {
            let stream = stream.get_mut();
            stream.write_all(&bytes)?;
            stream.flush()?;
            Ok(())
        })
    }

    /// Reads one line, giving up after [`IO_TIMEOUT`].
    fn read_line(&mut self) -> Result<String, IpcError> {
        self.within_timeout("eco-ipc-read", read_line_from)
    }

    /// Runs one blocking operation on the stream in a short-lived thread and
    /// gives up after [`IO_TIMEOUT`]; the stream stays with that thread then.
    fn within_timeout<T, F>(&mut self, name: &str, operation: F) -> Result<T, IpcError>
    where
        T: Send + 'static,
        F: FnOnce(&mut BufReader<Stream>) -> Result<T, IpcError> + Send + 'static,
    {
        let mut stream = self.stream.take().ok_or(IpcError::Closed)?;
        let (sender, receiver) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let outcome = operation(&mut stream);
                let _ = sender.send((stream, outcome));
            })
            .map_err(IpcError::Thread)?;
        match receiver.recv_timeout(IO_TIMEOUT) {
            Ok((stream, outcome)) => {
                self.stream = Some(stream);
                outcome
            }
            Err(RecvTimeoutError::Timeout) => Err(IpcError::Io(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "el otro extremo no respondió a tiempo",
            ))),
            Err(RecvTimeoutError::Disconnected) => Err(IpcError::Closed),
        }
    }
}

/// Reads one line from `reader`, bounded by [`MAX_LINE`].
fn read_line_from(reader: &mut BufReader<Stream>) -> Result<String, IpcError> {
    let mut line = Vec::new();
    loop {
        let (chunk, taken) = {
            let available = match reader.fill_buf() {
                Ok(available) => available,
                // A client that closed its end shows up as a broken pipe.
                Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => {
                    return Err(IpcError::Closed);
                }
                Err(err) => return Err(err.into()),
            };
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
        reader.consume(taken);
        if complete {
            break;
        }
    }
    String::from_utf8(line).map_err(|_| IpcError::Protocol(ProtocolError::NotUtf8))
}

/// Bound listening pipe.
pub struct Server {
    listener: Option<LocalSocketListener>,
    path: PathBuf,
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
    /// Creates the pipe for `path`, refusing when another instance owns it.
    pub fn bind(path: &Path) -> Result<Self, IpcError> {
        let lock = acquire_instance_lock(path)?;
        let bind_error = |source| IpcError::Bind {
            path: path.to_path_buf(),
            source,
        };
        // Only a missing pipe means no instance: a busy or timed-out probe is a
        // live instance that cannot answer yet, so it must not be replaced.
        match connect_bounded(name_for(path).map_err(bind_error)?) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(IpcError::AlreadyRunning(path.to_path_buf())),
        }
        let listener = ListenerOptions::new()
            .name(name_for(path).map_err(bind_error)?)
            .nonblocking(ListenerNonblockingMode::Accept)
            .create_sync()
            .map_err(|source| match source.kind() {
                std::io::ErrorKind::AddrInUse | std::io::ErrorKind::PermissionDenied => {
                    IpcError::AlreadyRunning(path.to_path_buf())
                }
                _ => bind_error(source),
            })?;
        Ok(Self {
            listener: Some(listener),
            path: path.to_path_buf(),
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
        let shutdown = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&shutdown);
        let thread = thread::Builder::new()
            .name("eco-ipc".into())
            .spawn(move || accept_loop(listener, handler, flag))
            .map_err(IpcError::Thread)?;
        Ok(ServerHandle {
            shutdown,
            thread: Some(thread),
            path: self.path.clone(),
            lock: self.lock.take(),
        })
    }
}

/// A running server. Dropping the handle stops it and joins the thread.
pub struct ServerHandle {
    shutdown: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    path: PathBuf,
    /// Instance lock; released after `Drop::drop` joins the thread.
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

/// Connects, waiting at most [`IO_TIMEOUT`] for a free pipe instance.
///
/// The default wait is unbounded (`WaitNamedPipe` forever), so a server stuck on
/// another client would hang the caller too.
fn connect_bounded(name: Name<'_>) -> std::io::Result<Stream> {
    ConnectOptions::new()
        .name(name)
        .wait_mode(ConnectWaitMode::Timeout(IO_TIMEOUT))
        .connect_sync()
}

/// Opens a connection to a running instance.
pub fn connect(path: &Path) -> Result<Connection, IpcError> {
    let connect_error = |source| IpcError::Connect {
        path: path.to_path_buf(),
        source,
    };
    let stream = connect_bounded(name_for(path).map_err(connect_error)?).map_err(connect_error)?;
    Connection::new(stream)
}

/// Sends one request and reads the reply.
pub fn request(path: &Path, request: &Request) -> Result<Reply, IpcError> {
    let mut connection = connect(path)?;
    connection.send_request(request)?;
    connection.read_reply()
}

fn accept_loop<H>(listener: LocalSocketListener, mut handler: H, shutdown: Arc<AtomicBool>)
where
    H: FnMut(Request) -> Reply,
{
    while !shutdown.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok(stream) => {
                if handle_connection(stream, &mut handler) {
                    break;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(POLL_INTERVAL);
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            // R4-002: a client that connected and aborted, or a connection reset
            // during the handshake, is one lost connection; the pipe keeps
            // listening. Ending the loop would leave the instance alive but
            // unreachable, so skip it. The sleep keeps a lasting failure from
            // spinning the CPU.
            Err(err) if transient(&err) => {
                warn!(error = %err, "conexión IPC descartada al aceptar");
                thread::sleep(POLL_INTERVAL);
            }
            Err(err) => {
                error!(error = %err, "el canal IPC dejó de aceptar conexiones");
                break;
            }
        }
    }
}

/// Accept errors that only lose one connection.
fn transient(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionRefused
            | std::io::ErrorKind::BrokenPipe
            | std::io::ErrorKind::NotConnected
            | std::io::ErrorKind::TimedOut
    )
}

/// Serves one connection; returns true when it carried `quit`.
fn handle_connection<H>(stream: Stream, handler: &mut H) -> bool
where
    H: FnMut(Request) -> Reply,
{
    // The listener accepts without blocking; the connection itself blocks,
    // bounded by the I/O timeouts.
    if let Err(err) = stream.set_nonblocking(false) {
        warn!(error = %err, "no se pudo preparar la conexión IPC");
        return false;
    }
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
