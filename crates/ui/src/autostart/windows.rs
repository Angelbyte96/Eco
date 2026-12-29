//! The Run value itself (S11), on Windows.
//!
//! Every call goes through `winreg`, a safe API over the registry (the workspace
//! forbids `unsafe`): reading is what «Ajustes» shows, writing happens only when
//! the user flips the switch. Failures come back as text instead of panicking,
//! so the window keeps running and explains itself in the «Ajustes» tab.
//!
//! Which change a press means — and what the switch shows — is decided by the
//! pure [`run_action`] and [`describe`] of the parent module, so it is tested on
//! every platform; this file only touches the registry.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use tracing::{info, warn};
use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE};

use super::{
    Autostart, GUI_EXECUTABLE, RUN_KEY, RunAction, VALUE_NAME, describe, gui_executable,
    run_action, run_command,
};

/// The window executable Windows would start at sign-in: `eco-gui.exe` next to
/// the running program (T6 keeps both in the same folder).
fn gui_path() -> Option<PathBuf> {
    gui_executable(&std::env::current_exe().ok()?)
}

/// The user's Run key.
fn run_key() -> RegKey {
    RegKey::predef(HKEY_CURRENT_USER)
}

/// The data of Eco's Run value, `None` when it is not there.
fn stored() -> Option<String> {
    let run = match run_key().open_subkey(RUN_KEY) {
        Ok(run) => run,
        Err(err) => {
            warn!(error = %err, "no se pudo abrir la clave Run");
            return None;
        }
    };
    match run.get_value::<String, _>(VALUE_NAME) {
        Ok(value) => Some(value),
        Err(err) if err.kind() == ErrorKind::NotFound => None,
        // A value of another type is not one Eco wrote: show the switch off and
        // let the next press replace it.
        Err(err) => {
            warn!(error = %err, "valor de inicio con Windows ilegible");
            None
        }
    }
}

/// Reads the switch from the registry (S11).
pub fn current() -> Autostart {
    let gui = gui_path();
    if gui.is_none() {
        warn!(
            executable = GUI_EXECUTABLE,
            "no se encontró el ejecutable de la ventana"
        );
    }
    describe(gui.as_deref(), stored().as_deref())
}

/// Writes the quoted window path or removes the value (S11).
///
/// Removing needs no window executable, so a value left behind by a moved or
/// deleted copy can always be taken out (R3-autostart-stale-run).
pub fn set(enabled: bool) -> Result<(), String> {
    match run_action(enabled, gui_path().as_deref())? {
        RunAction::Write(gui) => write(RUN_KEY, &gui),
        RunAction::Remove => remove(RUN_KEY),
    }
}

/// Writes Eco's value for `gui` in `key` (the Run key, except in tests).
fn write(key: &str, gui: &Path) -> Result<(), String> {
    let (run, _) = run_key()
        .create_subkey(key)
        .map_err(|err| format!("no se pudo abrir la clave Run ({err})"))?;
    let command = run_command(gui);
    run.set_value(VALUE_NAME, &command)
        .map_err(|err| format!("no se pudo escribir la entrada ({err})"))?;
    info!(value = %command, "Eco arrancará con Windows");
    Ok(())
}

/// Removes Eco's value from `key`, if it is there.
fn remove(key: &str) -> Result<(), String> {
    // Turning the switch off only removes Eco's own value: any other program's
    // entry in the Run key stays untouched.
    // `open_subkey` only reads: deleting a value needs the right to write them.
    let run = match run_key().open_subkey_with_flags(key, KEY_SET_VALUE) {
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Turning the switch off takes out what turning it on wrote, and nothing
    /// else. Uses a key of its own, never the user's Run key.
    #[test]
    fn the_value_is_removed_after_being_written() {
        let key = format!("Software\\eco-test-autostart-{}", std::process::id());
        assert_eq!(remove(&key), Ok(()), "sin clave no hay nada que quitar");

        write(&key, Path::new("C:\\Eco\\eco-gui.exe")).expect("escribir el valor");
        let run = run_key().open_subkey(&key).expect("abrir la clave");
        let stored: String = run.get_value(VALUE_NAME).expect("leer el valor");
        let (other, _) = run_key().create_subkey(&key).expect("abrir para escribir");
        other.set_value("Otro", &"otro.exe").expect("valor ajeno");

        let removed = remove(&key);
        let left: Vec<String> = run.enum_values().flatten().map(|(name, _)| name).collect();
        let again = remove(&key);
        run_key().delete_subkey_all(&key).expect("borrar la clave");

        assert_eq!(stored, "\"C:\\Eco\\eco-gui.exe\"");
        assert_eq!(removed, Ok(()));
        assert_eq!(left, ["Otro"]);
        assert_eq!(again, Ok(()), "quitarlo dos veces no es un error");
    }
}
