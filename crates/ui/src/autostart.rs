//! «Iniciar con Windows» (S11).
//!
//! Windows starts a program after a sign-in through a value of the user's Run
//! key, `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`: the switch in
//! «Ajustes» writes there the quoted path of `eco-gui.exe` or removes the value
//! again. Eco already starts hidden in the notification area when the tray icon
//! exists, so the value needs no argument.
//!
//! The registry is the source of truth, not `settings.json`: the user can switch
//! the entry off from Task Manager or `reg.exe` too, and the row must show what
//! Windows would really run at the next sign-in.
//!
//! The pure parts — the quoted value and locating `eco-gui.exe` next to the
//! running executable — are compiled and tested on every platform; the registry
//! I/O lives in [`windows`].

#[cfg(windows)]
pub mod windows;

use std::path::{Path, PathBuf};

/// Name of the value Eco owns under the Run key (S11).
pub const VALUE_NAME: &str = "Eco";

/// The per-user key Windows reads to start programs at sign-in.
pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// The window executable: what the Run value points at, so Eco starts in the
/// tray without a console (T6).
pub const GUI_EXECUTABLE: &str = "eco-gui.exe";

/// What «Iniciar con Windows» shows, read from the registry itself (S11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Autostart {
    /// Not Windows: the row is not offered and the panel stays the Linux one.
    Unsupported,
    /// Windows, with `eco-gui.exe` next to the running executable: the Run value
    /// decides the switch.
    Available { enabled: bool },
    /// Windows, but no `eco-gui.exe` next to the running executable: there is
    /// nothing to start at sign-in, so the switch is disabled and «Ajustes»
    /// says why.
    MissingExecutable,
}

/// The data the Run value holds for `exe` (S11): the absolute path in quotes, so
/// a folder with spaces — `%LOCALAPPDATA%\Programs\Eco`, or a portable unzip in
/// «Mis documentos» — starts correctly. Windows file names cannot contain a
/// `"`, so no character needs escaping.
pub fn run_command(exe: &Path) -> String {
    format!("\"{}\"", exe.display())
}

/// Where `eco-gui.exe` sits for the running executable `exe`.
///
/// The package keeps both programs in the same folder (T6), so the Run value
/// names a file that exists next to the one that is running. A path that already
/// is the window executable is kept as is.
pub fn gui_candidate(exe: &Path) -> Option<PathBuf> {
    if exe.file_name()?.eq_ignore_ascii_case(GUI_EXECUTABLE) {
        return Some(exe.to_path_buf());
    }
    Some(exe.parent()?.join(GUI_EXECUTABLE))
}

/// [`gui_candidate`], only when that file exists: the switch never writes a Run
/// value Windows could not start.
pub fn gui_executable(exe: &Path) -> Option<PathBuf> {
    let candidate = gui_candidate(exe)?;
    candidate.is_file().then_some(candidate)
}

/// Reads the switch from what Windows would run at the next sign-in.
pub fn current() -> Autostart {
    #[cfg(windows)]
    {
        windows::current()
    }
    #[cfg(not(windows))]
    {
        Autostart::Unsupported
    }
}

/// Writes or removes the Run value (S11).
///
/// `Err` carries the Spanish reason the switch keeps off, which «Ajustes» shows.
pub fn set(enabled: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        windows::set(enabled)
    }
    #[cfg(not(windows))]
    {
        let _ = enabled;
        Err(String::from("solo existe en Windows"))
    }
}

/// Spanish notice for a Run value that could not be changed (S11).
pub fn failed_notice(error: &str) -> String {
    format!("No se pudo cambiar «Iniciar con Windows»: {error}.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_run_command_quotes_the_path_so_a_folder_with_spaces_starts() {
        // S11: the Run value holds the absolute path in quotes.
        assert_eq!(
            run_command(Path::new(r"C:\Program Files\Eco\eco-gui.exe")),
            "\"C:\\Program Files\\Eco\\eco-gui.exe\""
        );
        // A path without spaces is quoted too: Windows then reads it whole.
        assert_eq!(
            run_command(Path::new(r"C:\Eco\eco-gui.exe")),
            "\"C:\\Eco\\eco-gui.exe\""
        );
    }

    #[test]
    fn the_window_executable_is_the_running_one_when_it_is_eco_gui() {
        // S11: eco-gui.exe started by hand still names its own path, without
        // looking for a second file. Windows file names ignore case.
        for name in ["eco-gui.exe", "Eco-GUI.exe", "ECO-GUI.EXE"] {
            let exe = Path::new("Apps").join("Eco").join(name);
            assert_eq!(gui_candidate(&exe), Some(exe.clone()), "{name}");
        }
    }

    #[test]
    fn the_window_executable_sits_next_to_the_running_one() {
        // S11: eco.exe looks for eco-gui.exe in its own folder.
        let folder = Path::new("Apps").join("Eco");
        assert_eq!(
            gui_candidate(&folder.join("eco.exe")),
            Some(folder.join(GUI_EXECUTABLE))
        );
        // The window executable is in the same folder, so the value never moves.
        assert_eq!(
            gui_candidate(&folder.join(GUI_EXECUTABLE)),
            Some(folder.join(GUI_EXECUTABLE))
        );
    }

    #[test]
    fn a_missing_window_executable_leaves_nothing_to_start() {
        // S11: without eco-gui.exe next to Eco there is no Run value to write.
        let dir = tempfile::tempdir().expect("carpeta temporal");
        let exe = dir.path().join("eco.exe");
        std::fs::write(&exe, b"").expect("eco.exe de prueba");
        assert_eq!(gui_executable(&exe), None);

        std::fs::write(dir.path().join(GUI_EXECUTABLE), b"").expect("eco-gui.exe de prueba");
        assert_eq!(gui_executable(&exe), Some(dir.path().join(GUI_EXECUTABLE)));
    }

    #[test]
    fn the_switch_is_unsupported_where_windows_does_not_start_programs() {
        // S11: Linux keeps starting Eco from the desktop session; the registry
        // is not touched there.
        #[cfg(not(windows))]
        {
            assert_eq!(current(), Autostart::Unsupported);
            assert!(set(true).is_err());
            assert!(set(false).is_err());
        }
    }

    #[test]
    fn a_failed_change_explains_itself_in_spanish() {
        // S11: a failure shows a notice in «Ajustes» instead of killing the app.
        assert_eq!(
            failed_notice("acceso denegado"),
            "No se pudo cambiar «Iniciar con Windows»: acceso denegado."
        );
    }
}
