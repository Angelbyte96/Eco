//! Local Spanish and English transcription for Eco.
//!
//! Pipeline: WAV (mono 16 kHz 16-bit, or older formats) → 16 kHz mono ([`audio`]) → Silero VAD keeps only
//! speech ([`vad`]) → Whisper large-v3-turbo with the chosen language (or auto-detection)
//! ([`transcriber`]). Models are downloaded and verified by [`models`].

pub mod audio;
pub mod models;
pub mod transcriber;
pub mod vad;

use std::path::PathBuf;
use std::sync::Once;

pub use models::{
    DownloadProgress, ModelError, ModelSpec, REQUIRED_MODELS, SILERO_VAD, WHISPER_LARGE_V3_TURBO,
};
pub use transcriber::{Backend, CancelToken, GPU_BUILT, Progress, Transcriber, Transcript};

#[derive(Debug, thiserror::Error)]
pub enum TranscribeError {
    #[error("falta el modelo {}. Ejecutá «eco models download».", .0.display())]
    ModelMissing(PathBuf),
    #[error("no se pudo cargar el modelo: {0}")]
    ModelLoad(String),
    #[error("falló la detección de voz: {0}")]
    Vad(String),
    #[error("falló Whisper: {0}")]
    Whisper(String),
    #[error("no se pudo leer el audio: {0}")]
    Audio(String),
    #[error("transcripción cancelada")]
    Cancelled,
}

/// Routes whisper.cpp/ggml logs to `tracing` instead of stderr (once).
pub(crate) fn install_logging() {
    static ONCE: Once = Once::new();
    ONCE.call_once(whisper_rs::install_logging_hooks);
}
