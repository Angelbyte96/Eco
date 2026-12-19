//! The global shortcut on Windows (S2).
//!
//! `RegisterHotKey` needs a Win32 message loop on the thread that registers the
//! combination, and `GlobalHotKeyManager` is `!Send`. GPUI already pumps the
//! messages on the main thread, so the manager is created there — the same
//! thread the notification-area icon uses ([`crate::tray::windows`]) — and kept
//! in a thread local.
//!
//! A press arrives on that thread inside the window procedure and only sends
//! [`DriverCommand::Toggle`] on the driver channel, exactly what the tray
//! «Grabar/Detener» line and `eco toggle-dictado` send. Registration changes
//! come from the settings event the driver sends, so a value chosen in
//! «Ajustes» is persisted first and applied here afterwards.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU32, Ordering};

use eco_core::DriverCommand;
use flume::Sender;
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use tracing::{info, warn};

use super::{Outcome, Resolved, Shortcut, resolve, taken_notice};

thread_local! {
    /// Manager and the combination it holds, owned by the GPUI main thread.
    static REGISTRATION: RefCell<Option<Registration>> = const { RefCell::new(None) };
}

/// Id of the combination Windows is holding, or 0 while there is none.
///
/// The event handler is called from the window procedure, so the id travels
/// through an atomic instead of the thread local: a press of an older
/// combination must never toggle the dictation.
static CURRENT_ID: AtomicU32 = AtomicU32::new(0);

/// The manager and the combination it registered.
struct Registration {
    manager: GlobalHotKeyManager,
    current: Option<(Shortcut, HotKey)>,
}

/// Applies the shortcut stored in the settings, registering it on the calling
/// thread (the GPUI main thread).
///
/// Returns what «Ajustes» must show and the value to write back, if any. A
/// combination Windows refuses leaves the previous one registered: nothing is
/// released before the new one is taken, so a hotkey another program already
/// owns never leaves Eco without one (S2).
pub fn sync(commands: &Sender<DriverCommand>, stored: &str) -> Outcome {
    // One handler for the process: it only forwards the press, which is all the
    // hotkey does — start or stop the dictation like «Grabar/Detener».
    GlobalHotKeyEvent::set_event_handler(Some({
        let commands = commands.clone();
        move |event: GlobalHotKeyEvent| {
            if event.state() == HotKeyState::Pressed
                && event.id() == CURRENT_ID.load(Ordering::Relaxed)
            {
                let _ = commands.send(DriverCommand::Toggle);
            }
        }
    }));

    let Resolved { shortcut, notice } = resolve(stored);
    let (applied, kept) = REGISTRATION.with(|slot| {
        let mut slot = slot.borrow_mut();
        let kept = slot
            .as_ref()
            .and_then(|registration| registration.current.map(|(shortcut, _)| shortcut));
        (apply(&mut slot, shortcut), kept)
    });
    match applied {
        Ok(()) => Outcome {
            notice,
            restore: None,
        },
        Err(err) => {
            warn!(
                error = %err,
                atajo = %shortcut.label(),
                "no se pudo registrar el atajo global"
            );
            let refused = taken_notice(&shortcut, kept.as_ref());
            Outcome {
                notice: Some(match notice {
                    Some(notice) => format!("{notice} {refused}"),
                    None => refused,
                }),
                // The previous combination still works: the window writes it
                // back so the file never keeps a shortcut that does not.
                restore: kept.map(|kept| kept.value()),
            }
        }
    }
}

/// Registers `shortcut`, replacing the previous one only once Windows accepted
/// the new one.
fn apply(slot: &mut Option<Registration>, shortcut: Shortcut) -> Result<(), String> {
    // `Shortcut::value` is the canonical form `global-hotkey` parses.
    let hotkey: HotKey = shortcut
        .value()
        .parse()
        .map_err(|err: global_hotkey::hotkey::HotKeyParseError| err.to_string())?;
    if slot.is_none() {
        let manager = GlobalHotKeyManager::new().map_err(|err| err.to_string())?;
        *slot = Some(Registration {
            manager,
            current: None,
        });
    }
    let Some(registration) = slot.as_mut() else {
        return Err("no se pudo crear el gestor de atajos de Windows".into());
    };
    if registration.current.map(|(_, hotkey)| hotkey) == Some(hotkey) {
        return Ok(());
    }
    registration
        .manager
        .register(hotkey)
        .map_err(|err| err.to_string())?;
    if let Some((previous_shortcut, previous_hotkey)) =
        registration.current.replace((shortcut, hotkey))
        && let Err(err) = registration.manager.unregister(previous_hotkey)
    {
        // The new one already works; an unreleased old one would be a leak the
        // process cleans up on exit.
        warn!(
            error = %err,
            atajo = %previous_shortcut.label(),
            "no se pudo liberar el atajo anterior"
        );
    }
    CURRENT_ID.store(hotkey.id(), Ordering::Relaxed);
    info!(atajo = %shortcut.label(), "atajo global registrado");
    Ok(())
}

#[cfg(test)]
mod tests {
    use global_hotkey::hotkey::HotKey;

    use super::super::{PRESETS, Shortcut};

    /// `global-hotkey` must accept every preset «Ajustes» offers, default
    /// included, so the stored value never fails to register for being
    /// unreadable (S2). Runs in the Windows CI job.
    #[test]
    fn presets_parse_with_global_hotkey() {
        for preset in PRESETS {
            let shortcut = Shortcut::parse(preset.value).expect("atajo del preset");
            let parsed = shortcut.value().parse::<HotKey>();
            assert!(parsed.is_ok(), "global-hotkey rechazó «{}»", preset.value);
        }
    }
}
