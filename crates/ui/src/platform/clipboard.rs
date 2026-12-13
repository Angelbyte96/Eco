//! Clipboard access.
//!
//! Uses `arboard` with the `wayland-data-control` feature rather than gpui's
//! window clipboard: a notification action runs on a worker thread with no
//! window context, and arboard can serve Wayland clipboard data from any thread
//! (it forks its own data-control server). See the design note in the report.

/// Something that can put text on the system clipboard.
pub trait Clipboard: Send + Sync {
    fn set_text(&self, text: &str) -> Result<(), String>;
}

/// arboard-backed clipboard; a new handle per call keeps it thread-safe.
pub struct SystemClipboard;

impl Clipboard for SystemClipboard {
    fn set_text(&self, text: &str) -> Result<(), String> {
        #[cfg(target_os = "linux")]
        {
            let mut clipboard =
                arboard::Clipboard::new().map_err(|err| format!("no se pudo abrir el portapapeles: {err}"))?;
            clipboard
                .set_text(text)
                .map_err(|err| format!("no se pudo copiar al portapapeles: {err}"))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = text;
            Err("el portapapeles todavía no está implementado en este sistema".into())
        }
    }
}
