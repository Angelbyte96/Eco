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

/// arboard-backed clipboard.
///
/// On Linux the process that copied must stay alive as the selection owner to
/// serve later pastes; dropping the `arboard::Clipboard` right after
/// `set_text` can clear the selection. One handle therefore lives for the
/// whole process, shared by the window and the notification action. Windows
/// keeps the copied text after the handle is gone and arboard only opens the
/// clipboard during each call, so sharing the handle there is harmless.
pub struct SystemClipboard;

#[cfg(any(target_os = "linux", windows))]
static OWNER: std::sync::Mutex<Option<arboard::Clipboard>> = std::sync::Mutex::new(None);

impl Clipboard for SystemClipboard {
    fn set_text(&self, text: &str) -> Result<(), String> {
        #[cfg(any(target_os = "linux", windows))]
        {
            let mut owner = OWNER
                .lock()
                .map_err(|_| "el portapapeles quedó en un estado inválido".to_string())?;
            if owner.is_none() {
                *owner = Some(
                    arboard::Clipboard::new()
                        .map_err(|err| format!("no se pudo abrir el portapapeles: {err}"))?,
                );
            }
            let clipboard = owner
                .as_mut()
                .ok_or_else(|| "no se pudo abrir el portapapeles".to_string())?;
            clipboard
                .set_text(text)
                .map_err(|err| format!("no se pudo copiar al portapapeles: {err}"))
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            let _ = text;
            Err("el portapapeles todavía no está implementado en este sistema".into())
        }
    }
}
