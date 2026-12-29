//! Desktop notifications (S10).
//!
//! `notify-rust` talks to the freedesktop notification daemon over D-Bus and
//! supports an inline action button. Showing and waiting for the action can
//! block, so every notification runs on its own thread and the UI/driver thread
//! never waits. A missing daemon only logs a warning.
//!
//! On Windows `notify-rust` shows a toast. Toasts there have no action
//! callback, so it only announces the transcript; auto-copy and the window's
//! «Copiar» still copy it.

/// Announces a finished transcript.
pub trait Notifier: Send + Sync {
    /// Shows "Transcripción lista" with a "Copiar" action. Returns immediately.
    fn transcript_ready(&self, text: String);
}

/// notify-rust notification with a "Copiar" action.
pub struct SystemNotifier;

impl Notifier for SystemNotifier {
    fn transcript_ready(&self, text: String) {
        if let Err(err) = std::thread::Builder::new()
            .name("eco-notify".into())
            .spawn(move || notify_ready(&text))
        {
            tracing::warn!(error = %err, "no se pudo iniciar la notificación");
        }
    }
}

#[cfg(target_os = "linux")]
fn notify_ready(text: &str) {
    let handle = match notify_rust::Notification::new()
        .summary("Eco")
        .body("Transcripción lista")
        .action("copiar", "Copiar")
        .timeout(notify_rust::Timeout::Milliseconds(8_000))
        .show()
    {
        Ok(handle) => handle,
        Err(err) => {
            tracing::warn!(error = %err, "no se pudo mostrar la notificación");
            return;
        }
    };
    let copy = text.to_string();
    handle.wait_for_action(move |action| {
        if action == "copiar"
            && let Err(err) = crate::platform::clipboard().set_text(&copy)
        {
            tracing::warn!(error = %err, "no se pudo copiar desde la notificación");
        }
    });
}

#[cfg(windows)]
fn notify_ready(_text: &str) {
    if let Err(err) = notify_rust::Notification::new()
        .summary("Eco")
        .body("Transcripción lista")
        .show()
    {
        tracing::warn!(error = %err, "no se pudo mostrar la notificación");
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
fn notify_ready(text: &str) {
    tracing::debug!(
        chars = text.chars().count(),
        "notificaciones no implementadas en este sistema"
    );
}
