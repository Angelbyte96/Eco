//! The channel contract between the dictation driver and whatever displays it.
//!
//! The driver (recorder + model + transcription) lives outside this crate, but
//! the messages it exchanges with a UI or the IPC server are plain data, so the
//! state machine, the headless `eco serve` and the GPUI window all speak the
//! same vocabulary. Nothing here touches audio, threads or a window.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use crate::error::UserError;
use crate::history_cleanup::{HistoryCleanup, HistoryCleanupCounts};
use crate::session::DictationState;
use crate::settings::{Acceleration, AudioRetention, HistoryRetention, Language, Settings};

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
    /// The full history, newest first (S12).
    History(Vec<HistoryItem>),
    /// R3-004: audio files of the history that no longer exist, checked by
    /// the driver each time it sends the history (always right after
    /// [`DriverEvent::History`]) so the window never checks the disk per frame.
    MissingAudio(HashSet<PathBuf>),
    /// S10: entries each range of the history delete modal would remove; the
    /// confirm button says «Borrar N entradas» before anything is deleted.
    HistoryCleanupPreview(HistoryCleanupCounts),
    /// Id of the history entry for the transcript that just finished.
    HistorySaved(i64),
    /// Microphones offered by the settings selector (S13).
    Devices(Vec<MicrophoneInfo>),
    /// Settings changed (by the UI or on startup); the window refreshes its panel.
    Settings(Settings),
    /// S6: total bytes of the audios the manual cleanup button can delete.
    AudioUsage { deletable_bytes: u64 },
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
    /// S11: turn automatic copy on or off.
    SetAutoCopy(bool),
    /// S13: pick a microphone id, or `None` for the system default.
    SetMicrophone(Option<String>),
    /// S20: change the Whisper backend and reload the model in the background.
    SetAcceleration(Acceleration),
    /// Change the dictation language; applies from the next transcription.
    SetLanguage(Language),
    /// S4: change how long recordings are kept before automatic cleanup.
    SetRetention(AudioRetention),
    /// S5: change how long history entries are kept before automatic cleanup.
    SetHistoryRetention(HistoryRetention),
    /// S2: change the global shortcut Eco registers on Windows, e.g.
    /// `"ctrl+alt+space"` for «Ctrl+Alt+Espacio». On Linux the shortcut is a
    /// desktop keybinding and the value is only stored.
    SetHotkey(String),
    /// S4: delete history entries older than N days, or every entry.
    DeleteHistory(HistoryCleanup),
    /// S6: delete every deletable audio now, regardless of age.
    DeleteAudios,
    /// S6: ask for the size of the deletable audios (answered with [`DriverEvent::AudioUsage`]).
    LoadAudioUsage,
    /// S12: store the edited text of a history entry.
    SaveHistoryText {
        id: i64,
        text: String,
    },
    /// S12: ask for the history list (answered with [`DriverEvent::History`]).
    LoadHistory,
    /// S13: ask for the filtered microphone list (answered with [`DriverEvent::Devices`]).
    LoadDevices,
}

/// A point-in-time view of the driver, used for IPC replies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub state: DictationState,
    /// Extra protocol detail: transcript, percentage or error message.
    pub detail: Option<String>,
}

/// One saved dictation (S12): date, duration, audio file and text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryItem {
    pub id: i64,
    /// RFC 3339 timestamp in local time.
    pub created_at: String,
    pub duration: Duration,
    pub audio_path: PathBuf,
    pub text: String,
    /// Rediseño S9: the text was changed after the transcription.
    pub edited: bool,
}

/// A microphone the settings panel can offer (S13).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MicrophoneInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

/// How the driver announces a finished transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriverMode {
    /// `eco serve`: print the text on stdout so the CLI user gets it.
    Headless,
    /// GPUI window: the UI owns the result (T5 adds the system notification).
    Ui,
}
