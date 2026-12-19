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
//!
//! Named pipes have no I/O timeouts (`interprocess` answers `Unsupported`), so
//! every connection is switched to nonblocking mode and read and written by
//! polling with a deadline: a silent or slow peer neither leaks a thread nor
//! holds the accept loop, and a reply to a peer that stopped reading cannot
//! block it either.

use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use interprocess::local_socket::prelude::*;
use interprocess::local_socket::{
    GenericNamespaced, ListenerNonblockingMode, ListenerOptions, Name, Stream,
};
use tracing::{error, warn};

use crate::protocol::{
    ProtocolError, Reply, Request, decode_reply, decode_request, encode_reply, encode_request,
};

/// Longest line accepted from a peer, to bound memory use.
pub const MAX_LINE: usize = 1024 * 1024;

/// How long a peer may take to finish a line before it is dropped.
const IO_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a new connection may stay completely silent before it is dropped.
///
/// On a nonblocking named pipe "nothing to read yet" and "the peer closed its
/// end" are both an empty read — `interprocess` turns `ERROR_NO_DATA`,
/// `ERROR_BROKEN_PIPE` and `ERROR_PIPE_NOT_CONNECTED` into `Ok(0)` (its Windows
/// `downgrade_eof`), so the accept loop cannot tell a peer that left from one
/// that is about to speak. Without this bound the single-instance connect probe
/// of a second launch, and any client that gives up, would hold the loop for the
/// whole [`IO_TIMEOUT`].
const SILENT_TIMEOUT: Duration = Duration::from_secs(1);

/// How long a read or write that would block waits before it is retried.
const RETRY_INTERVAL: Duration = Duration::from_millis(10);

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

/// The error for a peer that let its deadline pass.
fn timed_out() -> IpcError {
    IpcError::Io(std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        "el otro extremo no respondió a tiempo",
    ))
}

/// Whether the other end is gone instead of the pipe being momentarily busy.
///
/// `ERROR_NO_DATA` covers both meanings on Windows — a closed pipe and a full
/// nonblocking buffer — and a reply is a short line that fits the pipe buffer,
/// so a broken pipe during a write means nobody will read it.
fn peer_gone(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::BrokenPipe
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::NotConnected
    )
}

/// One client or server end of a connection. Requests and replies are read and
/// written as single lines.
///
/// The stream is nonblocking: every read and write retries with
/// [`RETRY_INTERVAL`] until its deadline and then fails, which drops the stream
/// and closes its handle. No helper thread is involved, so a peer that goes
/// silent leaks nothing (R1-002/R4-001) and a peer that stops reading cannot
/// park the thread that sends the reply (R1-001).
pub struct Connection {
    stream: BufReader<Stream>,
    /// How long the peer may stay silent before the first byte of a line.
    silence: Duration,
}

impl Connection {
    /// Server end: a peer that never speaks is dropped after
    /// [`SILENT_TIMEOUT`], because this is the thread every command needs.
    fn server(stream: Stream) -> Result<Self, IpcError> {
        Self::new(stream, SILENT_TIMEOUT)
    }

    /// Client end: the reply gets the whole [`IO_TIMEOUT`].
    fn client(stream: Stream) -> Result<Self, IpcError> {
        Self::new(stream, IO_TIMEOUT)
    }

    fn new(stream: Stream, silence: Duration) -> Result<Self, IpcError> {
        // A read or write that would wait reports back instead of parking the
        // accept loop or the CLI; the loops below turn that into a deadline.
        stream.set_nonblocking(true)?;
        Ok(Self {
            stream: BufReader::new(stream),
            silence,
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

    /// Writes a raw line, bounded by [`IO_TIMEOUT`]; used by tests and protocol
    /// tooling.
    pub fn write_line(&mut self, line: &str) -> Result<(), IpcError> {
        let bytes = line.as_bytes();
        let stream = self.stream.get_mut();
        let mut written = 0;
        let mut deadline = Instant::now() + IO_TIMEOUT;
        while written < bytes.len() {
            match stream.write(&bytes[written..]) {
                // No room in the buffer yet: retry below.
                Ok(0) => {}
                Ok(count) => {
                    written += count;
                    deadline = Instant::now() + IO_TIMEOUT;
                    continue;
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
                // A peer that is gone (or closed its end) will not read the
                // reply: give up instead of spending the deadline on it.
                Err(err) if peer_gone(&err) => return Err(IpcError::Closed),
                Err(err) => return Err(err.into()),
            }
            if Instant::now() >= deadline {
                return Err(timed_out());
            }
            thread::sleep(RETRY_INTERVAL);
        }
        stream.flush()?;
        Ok(())
    }

    /// Reads one line, giving up after [`IO_TIMEOUT`] without progress and after
    /// [`Connection::silence`] before the first byte.
    fn read_line(&mut self) -> Result<String, IpcError> {
        let mut line = Vec::new();
        let mut deadline = Instant::now() + self.silence;
        loop {
            let (chunk, taken) = {
                let available = match self.stream.fill_buf() {
                    // Empty read: no data yet, or the peer closed its end, which
                    // a nonblocking named pipe reports the same way. Wait for
                    // the deadline instead of mistaking it for a closed line.
                    Ok([]) => {
                        if Instant::now() >= deadline {
                            return Err(timed_out());
                        }
                        thread::sleep(RETRY_INTERVAL);
                        continue;
                    }
                    Ok(available) => available,
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        if Instant::now() >= deadline {
                            return Err(timed_out());
                        }
                        thread::sleep(RETRY_INTERVAL);
                        continue;
                    }
                    // A client that closed its end shows up as a broken pipe.
                    Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => {
                        return Err(IpcError::Closed);
                    }
                    Err(err) => return Err(err.into()),
                };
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
            // The line is arriving: the rest gets the full deadline.
            deadline = Instant::now() + IO_TIMEOUT;
        }
        String::from_utf8(line).map_err(|_| IpcError::Protocol(ProtocolError::NotUtf8))
    }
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
        if Stream::connect(name_for(path).map_err(bind_error)?).is_ok() {
            return Err(IpcError::AlreadyRunning(path.to_path_buf()));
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

/// Opens a connection to a running instance.
pub fn connect(path: &Path) -> Result<Connection, IpcError> {
    let connect_error = |source| IpcError::Connect {
        path: path.to_path_buf(),
        source,
    };
    let stream = Stream::connect(name_for(path).map_err(connect_error)?).map_err(connect_error)?;
    Connection::client(stream).map_err(|err| match err {
        // Preparing the client stream is part of connecting, so the CLI still
        // says it could not connect instead of reporting a vague I/O failure.
        IpcError::Io(source) => connect_error(source),
        other => other,
    })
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
            // during the handshake, is one lost connection — the pipe instance is
            // still listening. Ending the loop here would leave the running
            // instance alive but unreachable, so skip the connection and carry
            // on. The sleep keeps a lasting failure from spinning the CPU.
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

/// Accept errors that only mean the connection that was arriving is gone.
///
/// `interprocess` handles `ERROR_NO_DATA` and `ERROR_PIPE_CONNECTED` inside
/// `accept` (it disconnects the dead instance and tries again), so these are the
/// per-connection failures Windows still reports for a listening pipe.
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
    let mut connection = match Connection::server(stream) {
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
