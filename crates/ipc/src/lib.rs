//! Local control channel for Eco: a Unix socket on Unix, a named pipe on Windows.
//!
//! [`Server`] binds `$XDG_RUNTIME_DIR/eco.sock` with mode `0600`, detects and
//! replaces stale socket files, refuses to steal a live one, and turns each
//! line-delimited [`Request`] into a [`Reply`] through a handler closure. The
//! handler can forward the request over a channel, so the same server runs on
//! its own thread inside the headless `eco serve` today and inside the GPUI
//! process later.
//!
//! The protocol is versioned plain text ([`protocol`]): every line starts with
//! `eco-ipc/1` and carries `toggle`, `status`, `show` or `quit`; replies are
//! `ok`, `state` or `error`.
//!
//! Unix uses Unix-domain sockets (`unix`); Windows uses a per-user named pipe
//! (`windows`) behind the same API, so the protocol and callers are shared.

pub mod protocol;
#[cfg(unix)]
mod unix;

pub use protocol::{
    PROTOCOL_VERSION, ProtocolError, Reply, Request, decode_reply, decode_request, encode_reply,
    encode_request,
};
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub use unix::{Connection, IpcError, Server, ServerHandle, connect, request};
#[cfg(windows)]
pub use windows::{Connection, IpcError, Server, ServerHandle, connect, pipe_name, request};
