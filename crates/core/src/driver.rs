//! The channel contract between the dictation driver and whatever displays it.
//!
//! The driver (recorder + model + transcription) lives outside this crate, but
//! the messages it exchanges with a UI or the IPC server are plain data, so the
//! state machine, the headless `eco serve` and the GPUI window all speak the
//! same vocabulary. Nothing here touches audio, threads or a window.

use std::time::Duration;

use crate::error::UserError;
use crate::session::DictationState;

/// State of the transcription models, shown by the UI and used to decide
/// whether a dictation can be transcribed yet.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ModelStatus {
    /// Startup: checking which files are installed.
    #[default]
    Checking,
    /// At least one model is not downloaded (S5/S14).
    Missing,
    /// A model is being downloaded; `percent` is 0-100.
    Downloading { label: &'static str, percent: u8 },
    /// Models are being loaded into memory in the background (S15).
    Loading,
    /// Models are ready to transcribe.
    Ready,
    /// Downloading or loading failed; retry is offered.
    Failed(UserError),
}

impl ModelStatus {
    /// Text shown next to the window status while the model is not ready.
    pub fn label(&self) -> Option<String> {
        match self {
            ModelStatus::Checking => Some("Comprobando modelos…".into()),
            ModelStatus::Missing => {
                Some("Faltan los modelos de transcripción. Podés descargarlos ahora.".into())
            }
            ModelStatus::Downloading { label, percent } => {
                Some(format!("Descargando {label}… {percent} %"))
            }
            ModelStatus::Loading => Some("Cargando modelo…".into()),
            ModelStatus::Ready => None,
            ModelStatus::Failed(error) => Some(error.to_string()),
        }
    }

    /// Whether the UI should offer the download button.
    pub fn can_download(&self) -> bool {
        matches!(self, ModelStatus::Missing | ModelStatus::Failed(_))
    }
}

/// Events the driver emits. The UI redraws only when one of these arrives.
#[derive(Debug, Clone, PartialEq)]
pub enum DriverEvent {
    /// The dictation card changed state (S7).
    State(DictationState),
    /// Live meter and timer while recording; the only high-frequency event.
    Recording { elapsed: Duration, level: f32 },
    /// Background model progress (S5/S15).
    Model(ModelStatus),
    /// A short notice that does not change the state.
    Notice(String),
    /// The driver is stopping (IPC `quit`): the window must close.
    Stopped,
}

/// Commands the UI or the IPC server send to the driver.
#[derive(Debug, Clone)]
pub enum DriverCommand {
    /// The Grabar/Detener button, the shortcut or `eco toggle-dictado` (S2/S6).
    Toggle,
    Retry,
    Dismiss,
    /// Start loading the models after the window opened (S15).
    StartModelLoad,
    /// Download missing models with a progress bar (S5).
    DownloadModels,
    /// Ask for the current state; used to answer IPC `status`/`toggle`.
    Snapshot(flume::Sender<Snapshot>),
    /// Stop the driver, closing an open recording.
    Quit,
}

/// A point-in-time view of the driver, used for IPC replies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub state: DictationState,
    /// Extra protocol detail: transcript, percentage or error message.
    pub detail: Option<String>,
}

/// How the driver announces a finished transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriverMode {
    /// `eco serve`: print the text on stdout so the CLI user gets it.
    Headless,
    /// GPUI window: the UI owns the result (T5 adds the system notification).
    Ui,
}
