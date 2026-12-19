//! The Run value itself (S11), on Windows.
//!
//! Every call goes through `winreg`, a safe API over the registry (the workspace
//! forbids `unsafe`): reading is what «Ajustes» shows, writing happens only when
//! the user flips the switch. Failures come back as text instead of panicking,
//! so the window keeps running and explains itself in the «Ajustes» tab.

use std::io::ErrorKind;
use std::path::PathBuf;

use tracing::{info, warn};
use winreg::RegKey;
use winreg::enums::HKEY_CURRENT_USER;

use super::{Autostart, GUI_EXECUTABLE, RUN_KEY, VALUE_NAME, gui_executable, run_command};

/// The window executable Windows would start at sign-in: `eco-gui.exe` next to
/// the running program (T6 keeps both in the same folder).
fn gui_path() -> Option<PathBuf> {
    gui_executable(&std::env::current_exe().ok()?)
}

/// The user's Run key.
fn run_key() -> RegKey {
    RegKey::predef(HKEY_CURRENT_USER)
}

/// Whether the Run value exists, which is exactly what Windows would start.
fn stored() -> bool {
    let run = match run_key().open_subkey(RUN_KEY) {
        Ok(run) => run,
        Err(err) => {
            warn!(error = %err, "no se pudo abrir la clave Run");
            return false;
        }
    };
    match run.get_value::<String, _>(VALUE_NAME) {
        Ok(_) => true,
        Err(err) if err.kind() == ErrorKind::NotFound => false,
        // A value of another type is not one Eco wrote: show the switch off and
        // let the next press replace it.
        Err(err) => {
            warn!(error = %err, "valor de inicio con Windows ilegible");
            false
        }
    }
}

/// Reads the switch from the registry (S11).
pub fn current() -> Autostart {
    if gui_path().is_none() {
        warn!(
            executable = GUI_EXECUTABLE,
            "no se encontró el ejecutable de la ventana"
        );
        return Autostart::MissingExecutable;
    }
    Autostart::Available { enabled: stored() }
}

/// Writes the quoted window path or removes the value (S11).
pub fn set(enabled: bool) -> Result<(), String> {
    let Some(gui) = gui_path() else {
        return Err(format!("no se encontró «{GUI_EXECUTABLE}» junto a Eco"));
    };
    if enabled {
        let (run, _) = run_key()
            .create_subkey(RUN_KEY)
            .map_err(|err| format!("no se pudo abrir la clave Run ({err})"))?;
        let command = run_command(&gui);
        run.set_value(VALUE_NAME, &command)
            .map_err(|err| format!("no se pudo escribir la entrada ({err})"))?;
        info!(value = %command, "Eco arrancará con Windows");
        return Ok(());
    }
    // Turning the switch off only removes Eco's own value: any other program's
    // entry in the Run key stays untouched.
    let run = match run_key().open_subkey(RUN_KEY) {
        Ok(run) => run,
        // No Run key at all means the value is already gone: the switch is off.
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(format!("no se pudo abrir la clave Run ({err})")),
    };
    match run.delete_value(VALUE_NAME) {
        Ok(()) => {
            info!("Eco ya no arrancará con Windows");
            Ok(())
        }
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("no se pudo quitar la entrada ({err})")),
    }
}
