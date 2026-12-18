//! Capture errors.

/// A capture failure. Messages are Spanish because they reach the UI.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CaptureError {
    #[error("no se encontró ningún micrófono")]
    NoDevice,
    #[error("permiso denegado para usar el micrófono")]
    PermissionDenied,
    #[error("el micrófono está ocupado por otra aplicación")]
    DeviceBusy,
    #[error("formato de audio no soportado: {0}")]
    UnsupportedFormat(String),
    #[error("el micrófono elegido no está disponible")]
    DeviceNotFound(String),
    #[error("esta fuente de audio no puede cambiar de dispositivo")]
    NotSwitchable,
    #[error("disco lleno")]
    DiskFull,
    #[error("error del dispositivo de audio: {0}")]
    Device(String),
    #[error("error de archivo: {0}")]
    Io(String),
    #[error("error interno de captura: {0}")]
    Internal(String),
}

impl CaptureError {
    pub(crate) fn from_cpal(err: &cpal::Error) -> Self {
        match err.kind() {
            cpal::ErrorKind::PermissionDenied => CaptureError::PermissionDenied,
            cpal::ErrorKind::DeviceNotAvailable => CaptureError::NoDevice,
            cpal::ErrorKind::DeviceBusy => CaptureError::DeviceBusy,
            cpal::ErrorKind::UnsupportedConfig => CaptureError::UnsupportedFormat(err.to_string()),
            _ => CaptureError::Device(err.to_string()),
        }
    }

    pub(crate) fn from_io(err: &std::io::Error) -> Self {
        match err.kind() {
            std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded => {
                CaptureError::DiskFull
            }
            _ => CaptureError::Io(err.to_string()),
        }
    }

    pub(crate) fn from_wav(err: hound::Error) -> Self {
        match err {
            hound::Error::IoError(io) => CaptureError::from_io(&io),
            other => CaptureError::Io(other.to_string()),
        }
    }
}
