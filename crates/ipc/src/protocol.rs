//! Versioned, line-delimited plain-text protocol.
//!
//! One request or reply per line, always prefixed with `eco-ipc/1`:
//!
//! ```text
//! eco-ipc/1 toggle
//! eco-ipc/1 status
//! eco-ipc/1 show
//! eco-ipc/1 quit
//! eco-ipc/1 ok recording
//! eco-ipc/1 state ready Transcripción lista
//! eco-ipc/1 error el servidor no responde
//! ```
//!
//! Free text (status detail, error message) escapes `\`, newline and carriage
//! return, so a reply never spans more than one line.

/// Protocol version carried in every line.
pub const PROTOCOL_VERSION: &str = "1";

/// Prefix before the version.
pub const MAGIC: &str = "eco-ipc";

/// A command sent by the client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// Start or stop the current dictation.
    ToggleDictation,
    /// Ask for the session state without changing it.
    Status,
    /// Ask the running instance to show its window (S10: second launch).
    Show,
    /// Ask the instance to stop and remove its socket.
    Quit,
}

/// The server's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// The command was applied; `state` is a stable token such as `recording`.
    Ack { state: String },
    /// Current state plus optional detail (transcript, progress, error text).
    Status {
        state: String,
        detail: Option<String>,
    },
    /// The command was rejected; `message` is ready to show the user.
    Error { message: String },
}

/// Why a line could not be understood.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProtocolError {
    #[error("línea vacía")]
    Empty,
    #[error("la línea no es UTF-8 válido")]
    NotUtf8,
    #[error("falta el prefijo «eco-ipc/1»")]
    BadPrefix,
    #[error("versión de protocolo no soportada: {0}")]
    UnsupportedVersion(String),
    #[error("comando desconocido: {0}")]
    UnknownCommand(String),
    #[error("respuesta desconocida: {0}")]
    UnknownReply(String),
    #[error("faltan argumentos en la línea")]
    MissingArgument,
    #[error("hay argumentos de más en la línea")]
    ExtraArguments,
    #[error("secuencia de escape inválida")]
    BadEscape,
}

/// Encodes a request as one line (with trailing newline).
pub fn encode_request(request: &Request) -> String {
    let verb = match request {
        Request::ToggleDictation => "toggle",
        Request::Status => "status",
        Request::Show => "show",
        Request::Quit => "quit",
    };
    format!("{MAGIC}/{PROTOCOL_VERSION} {verb}\n")
}

/// Parses one request line.
pub fn decode_request(line: &str) -> Result<Request, ProtocolError> {
    let (verb, extra) = body(line)?;
    if !extra.is_empty() {
        return Err(ProtocolError::ExtraArguments);
    }
    match verb {
        "toggle" => Ok(Request::ToggleDictation),
        "status" => Ok(Request::Status),
        "show" => Ok(Request::Show),
        "quit" => Ok(Request::Quit),
        other => Err(ProtocolError::UnknownCommand(other.to_string())),
    }
}

/// Encodes a reply as one line (with trailing newline).
pub fn encode_reply(reply: &Reply) -> String {
    match reply {
        Reply::Ack { state } => format!("{MAGIC}/{PROTOCOL_VERSION} ok {state}\n"),
        Reply::Status {
            state,
            detail: None,
        } => format!("{MAGIC}/{PROTOCOL_VERSION} state {state}\n"),
        Reply::Status {
            state,
            detail: Some(detail),
        } => format!(
            "{MAGIC}/{PROTOCOL_VERSION} state {state} {}\n",
            escape(detail)
        ),
        Reply::Error { message } => {
            format!("{MAGIC}/{PROTOCOL_VERSION} error {}\n", escape(message))
        }
    }
}

/// Parses one reply line.
pub fn decode_reply(line: &str) -> Result<Reply, ProtocolError> {
    let (verb, rest) = body(line)?;
    match verb {
        "ok" => {
            if rest.is_empty() {
                return Err(ProtocolError::MissingArgument);
            }
            if rest.contains(' ') {
                return Err(ProtocolError::ExtraArguments);
            }
            Ok(Reply::Ack {
                state: rest.to_string(),
            })
        }
        "state" => {
            let (state, detail) = match rest.split_once(' ') {
                Some((state, detail)) => (state, Some(unescape(detail)?)),
                None => (rest, None),
            };
            if state.is_empty() {
                return Err(ProtocolError::MissingArgument);
            }
            Ok(Reply::Status {
                state: state.to_string(),
                detail,
            })
        }
        "error" => {
            if rest.is_empty() {
                return Err(ProtocolError::MissingArgument);
            }
            Ok(Reply::Error {
                message: unescape(rest)?,
            })
        }
        other => Err(ProtocolError::UnknownReply(other.to_string())),
    }
}

/// Splits the mandatory `eco-ipc/1` header from the rest of the line.
fn body(line: &str) -> Result<(&str, &str), ProtocolError> {
    let line = line.trim_end_matches(['\r', '\n']);
    if line.is_empty() {
        return Err(ProtocolError::Empty);
    }
    let Some((head, rest)) = line.split_once(' ') else {
        return Err(ProtocolError::BadPrefix);
    };
    let Some((magic, version)) = head.split_once('/') else {
        return Err(ProtocolError::BadPrefix);
    };
    if magic != MAGIC {
        return Err(ProtocolError::BadPrefix);
    }
    if version != PROTOCOL_VERSION {
        return Err(ProtocolError::UnsupportedVersion(version.to_string()));
    }
    if rest.is_empty() {
        return Err(ProtocolError::MissingArgument);
    }
    Ok(match rest.split_once(' ') {
        Some((verb, args)) => (verb, args),
        None => (rest, ""),
    })
}

/// Escapes `\`, newline and carriage return so free text fits in one line.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out
}

/// Reverses [`escape`]. An unknown escape is a protocol error.
fn unescape(text: &str) -> Result<String, ProtocolError> {
    let mut out = String::with_capacity(text.len());
    let mut characters = text.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            out.push(character);
            continue;
        }
        match characters.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            _ => return Err(ProtocolError::BadEscape),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip_exact_wire_format() {
        let cases = [
            (Request::ToggleDictation, "eco-ipc/1 toggle\n"),
            (Request::Status, "eco-ipc/1 status\n"),
            (Request::Quit, "eco-ipc/1 quit\n"),
            (Request::Show, "eco-ipc/1 show\n"),
        ];
        for (request, line) in cases {
            assert_eq!(encode_request(&request), line);
            assert_eq!(decode_request(line), Ok(request));
        }
    }

    #[test]
    fn show_is_additive_and_the_older_lines_keep_their_bytes() {
        // S10: an older instance must keep reading and writing exactly the
        // same lines; `show` is a new request on top of the existing ones.
        let older_requests = [
            ("eco-ipc/1 toggle\n", Request::ToggleDictation),
            ("eco-ipc/1 status\n", Request::Status),
            ("eco-ipc/1 quit\n", Request::Quit),
        ];
        for (line, request) in older_requests {
            assert_eq!(encode_request(&request), line);
            assert_eq!(decode_request(line), Ok(request));
        }
        let older_replies = [
            (
                "eco-ipc/1 ok recording\n",
                Reply::Ack {
                    state: "recording".into(),
                },
            ),
            (
                "eco-ipc/1 state idle\n",
                Reply::Status {
                    state: "idle".into(),
                    detail: None,
                },
            ),
            (
                "eco-ipc/1 state ready Hola\n",
                Reply::Status {
                    state: "ready".into(),
                    detail: Some("Hola".into()),
                },
            ),
            (
                "eco-ipc/1 error la ventana no está abierta\n",
                Reply::Error {
                    message: "la ventana no está abierta".into(),
                },
            ),
        ];
        for (line, reply) in older_replies {
            assert_eq!(encode_reply(&reply), line);
            assert_eq!(decode_reply(line), Ok(reply));
        }
    }

    #[test]
    fn replies_round_trip() {
        let replies = [
            Reply::Ack {
                state: "recording".into(),
            },
            Reply::Status {
                state: "idle".into(),
                detail: None,
            },
            Reply::Status {
                state: "ready".into(),
                detail: Some("Hola, ¿qué tal?".into()),
            },
            Reply::Status {
                state: "transcribing".into(),
                detail: Some("45%".into()),
            },
            Reply::Error {
                message: "El modelo no está descargado.".into(),
            },
        ];
        for reply in replies {
            let line = encode_reply(&reply);
            assert_eq!(decode_reply(&line), Ok(reply));
        }
    }

    #[test]
    fn free_text_with_special_characters_stays_on_one_line() {
        let reply = Reply::Status {
            state: "ready".into(),
            detail: Some("primera\nsegunda\\tercera\rfinal".into()),
        };
        let line = encode_reply(&reply);
        assert_eq!(
            line.matches('\n').count(),
            1,
            "solo el salto final: {line:?}"
        );
        assert_eq!(decode_reply(&line), Ok(reply));
    }

    #[test]
    fn rejects_malformed_requests() {
        assert_eq!(decode_request(""), Err(ProtocolError::Empty));
        assert_eq!(decode_request("\n"), Err(ProtocolError::Empty));
        assert_eq!(decode_request("toggle\n"), Err(ProtocolError::BadPrefix));
        assert_eq!(
            decode_request("otro/1 toggle\n"),
            Err(ProtocolError::BadPrefix)
        );
        assert_eq!(
            decode_request("eco-ipc/2 toggle\n"),
            Err(ProtocolError::UnsupportedVersion("2".into()))
        );
        assert_eq!(decode_request("eco-ipc/1\n"), Err(ProtocolError::BadPrefix));
        assert_eq!(
            decode_request("eco-ipc/1 explode\n"),
            Err(ProtocolError::UnknownCommand("explode".into()))
        );
        assert_eq!(
            decode_request("eco-ipc/1 toggle extra\n"),
            Err(ProtocolError::ExtraArguments)
        );
        assert_eq!(
            decode_request("eco-ipc/1 show extra\n"),
            Err(ProtocolError::ExtraArguments)
        );
    }

    #[test]
    fn rejects_malformed_replies() {
        assert_eq!(
            decode_reply("eco-ipc/1 ok\n"),
            Err(ProtocolError::MissingArgument)
        );
        assert_eq!(
            decode_reply("eco-ipc/1 ok recording extra\n"),
            Err(ProtocolError::ExtraArguments)
        );
        assert_eq!(
            decode_reply("eco-ipc/1 state\n"),
            Err(ProtocolError::MissingArgument)
        );
        assert_eq!(
            decode_reply("eco-ipc/1 error\n"),
            Err(ProtocolError::MissingArgument)
        );
        assert_eq!(
            decode_reply("eco-ipc/1 error fin\\x\n"),
            Err(ProtocolError::BadEscape)
        );
        assert_eq!(
            decode_reply("eco-ipc/1 hmm x\n"),
            Err(ProtocolError::UnknownReply("hmm".into()))
        );
    }
}
