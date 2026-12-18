//! Errors the user must see, with clear Spanish messages.

/// A failure shown in the UI. Messages are written for the user, in Spanish.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UserError {
    #[error("No se encontró ningún micrófono. Conectá uno y volvé a intentar.")]
    NoMicrophone,
    #[error("Permiso denegado para usar el micrófono.")]
    PermissionDenied,
    #[error(
        "El disco está lleno: no se pudo seguir guardando el audio. Lo grabado hasta ahora se conservó."
    )]
    DiskFull,
    #[error(
        "El modelo de transcripción no está descargado. Usá «Descargar modelos» en la ventana o «eco models download»."
    )]
    ModelMissing,
    #[error("No se pudo descargar el modelo: {0}. Revisá tu conexión y volvé a intentar.")]
    ModelDownload(String),
    #[error("No se pudo cargar el modelo: {0}")]
    ModelLoad(String),
    #[error("Error del dispositivo de audio: {0}")]
    Audio(String),
    #[error("Error al transcribir: {0}")]
    Transcription(String),
    #[error("Error de archivo: {0}")]
    Io(String),
}
