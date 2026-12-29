//! `eco install-desktop`: the application icon and the `.desktop` file (S6).

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// Application name, shared by the icon name, the window class and the file names.
pub const APP_ID: &str = "eco";

/// Full neon badge, embedded so the icon is always installed from the binary.
const ICON_SVG: &[u8] = include_bytes!("../../../assets/eco.svg");

/// The two files `eco install-desktop` writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    pub desktop_file: PathBuf,
    pub icon_file: PathBuf,
}

/// XDG data home: `$XDG_DATA_HOME` when it is an absolute path, else `$HOME/.local/share`.
pub fn data_home(xdg_data_home: Option<&OsStr>, home: Option<&OsStr>) -> Result<PathBuf> {
    if let Some(absolute) = xdg_data_home
        .map(Path::new)
        .filter(|path| path.is_absolute())
    {
        return Ok(absolute.to_path_buf());
    }
    let home = home.map(Path::new).ok_or_else(|| {
        anyhow::anyhow!("no se pudo determinar el directorio personal del usuario")
    })?;
    Ok(home.join(".local/share"))
}

/// `[Desktop Entry]` text launching `exec` with the Eco icon (S6).
///
/// `StartupWMClass` matches the Wayland `app_id` the window sets, so GNOME
/// groups the window and the launcher under the same icon.
pub fn desktop_entry(exec: &Path) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Eco\n\
         GenericName=Dictado\n\
         Comment=Dictado y transcripción local en español\n\
         Exec={}\n\
         Icon={APP_ID}\n\
         Terminal=false\n\
         Categories=Utility;\n\
         StartupWMClass={APP_ID}\n",
        exec_value(exec)
    )
}

/// The `Exec` value, quoted and escaped when the path needs it (Desktop Entry spec).
fn exec_value(exec: &Path) -> String {
    let value = exec.display().to_string();
    let needs_quotes = value
        .chars()
        .any(|c| !c.is_ascii_alphanumeric() && !"/._+-".contains(c));
    if needs_quotes {
        format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        value
    }
}

/// Writes `applications/eco.desktop` and the icon under `data_home`.
///
/// Only those two files are touched: creating the folders and overwriting its
/// own files is what makes the command repeatable, and nothing else in
/// `$XDG_DATA_HOME` is read or replaced.
pub fn install(data_home: &Path, exec: &Path) -> Result<Installed> {
    let desktop_file = data_home
        .join("applications")
        .join(format!("{APP_ID}.desktop"));
    let icon_file = data_home
        .join("icons")
        .join("hicolor")
        .join("scalable")
        .join("apps")
        .join(format!("{APP_ID}.svg"));
    for dir in [desktop_file.parent(), icon_file.parent()]
        .into_iter()
        .flatten()
    {
        fs::create_dir_all(dir).with_context(|| format!("no se pudo crear {}", dir.display()))?;
    }
    fs::write(&desktop_file, desktop_entry(exec))
        .with_context(|| format!("no se pudo escribir {}", desktop_file.display()))?;
    fs::write(&icon_file, ICON_SVG)
        .with_context(|| format!("no se pudo escribir {}", icon_file.display()))?;
    Ok(Installed {
        desktop_file,
        icon_file,
    })
}

/// `eco install-desktop`.
pub fn run() -> Result<()> {
    if !cfg!(target_os = "linux") {
        anyhow::bail!("«eco install-desktop» solo existe en Linux (escritorios XDG)");
    }
    let exec =
        std::env::current_exe().context("no se pudo determinar la ruta del ejecutable eco")?;
    let home = std::env::var_os("HOME");
    let data = data_home(
        std::env::var_os("XDG_DATA_HOME").as_deref(),
        home.as_deref(),
    )?;
    let installed = install(&data, &exec)?;
    println!("✓ Lanzador e icono de Eco instalados:");
    println!("  {}", installed.desktop_file.display());
    println!("  {}", installed.icon_file.display());
    Ok(())
}

// XDG paths are Unix paths ("/datos/ana" is not absolute on Windows), and
// `run` refuses off Linux, so these tests only run on Unix.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    use std::fs;

    fn exe() -> PathBuf {
        PathBuf::from("/opt/eco/bin/eco")
    }

    #[test]
    fn desktop_entry_has_the_required_keys() {
        let text = desktop_entry(&exe());
        assert!(text.starts_with("[Desktop Entry]\n"), "{text}");
        assert!(text.contains("\nType=Application\n"), "{text}");
        assert!(text.contains("\nName=Eco\n"), "{text}");
        assert!(text.contains("\nExec=/opt/eco/bin/eco\n"), "{text}");
        assert!(text.contains("\nIcon=eco\n"), "{text}");
        assert!(text.contains("\nStartupWMClass=eco\n"), "{text}");
        assert!(text.contains("\nCategories=Utility;\n"), "{text}");
        assert!(text.contains("\nTerminal=false\n"), "{text}");
    }

    #[test]
    fn exec_with_spaces_is_quoted() {
        let text = desktop_entry(Path::new("/home/ana/Programas/Eco local/eco"));
        assert!(
            text.contains("\nExec=\"/home/ana/Programas/Eco local/eco\"\n"),
            "{text}"
        );
    }

    #[test]
    fn install_writes_the_desktop_file_and_the_icon() {
        let dir = tempfile::tempdir().expect("tempdir");
        let installed = install(dir.path(), &exe()).expect("install");
        assert_eq!(
            installed.desktop_file,
            dir.path().join("applications/eco.desktop")
        );
        assert_eq!(
            installed.icon_file,
            dir.path().join("icons/hicolor/scalable/apps/eco.svg")
        );
        let desktop = fs::read_to_string(&installed.desktop_file).expect("desktop file");
        assert_eq!(desktop, desktop_entry(&exe()));
        let icon = fs::read(&installed.icon_file).expect("icon file");
        assert_eq!(icon, ICON_SVG);
    }

    #[test]
    fn install_overwrites_its_own_files_and_keeps_foreign_ones() {
        let dir = tempfile::tempdir().expect("tempdir");
        let foreign = dir.path().join("icons/hicolor/scalable/apps/otra.svg");
        fs::create_dir_all(foreign.parent().expect("parent")).expect("mkdir");
        fs::write(&foreign, b"<svg/>").expect("foreign");
        let desktop = dir.path().join("applications/eco.desktop");
        fs::create_dir_all(desktop.parent().expect("parent")).expect("mkdir");
        fs::write(&desktop, "viejo").expect("old desktop");
        install(dir.path(), &exe()).expect("first install");
        let first = fs::read(&desktop).expect("desktop");
        let second = install(dir.path(), &exe()).expect("second install");
        assert_eq!(fs::read(&second.desktop_file).expect("desktop"), first);
        assert_eq!(fs::read(&foreign).expect("foreign"), b"<svg/>");
    }

    #[test]
    fn data_home_respects_xdg_data_home() {
        let home = Path::new("/home/ana");
        assert_eq!(
            data_home(Some(OsStr::new("/datos/ana")), Some(home.as_os_str())).expect("xdg"),
            PathBuf::from("/datos/ana")
        );
    }

    #[test]
    fn data_home_falls_back_to_local_share() {
        let home = Path::new("/home/ana");
        assert_eq!(
            data_home(None, Some(home.as_os_str())).expect("home"),
            PathBuf::from("/home/ana/.local/share")
        );
        // A relative XDG_DATA_HOME is invalid per the XDG spec, so it is ignored.
        assert_eq!(
            data_home(Some(OsStr::new("relativo")), Some(home.as_os_str())).expect("home"),
            PathBuf::from("/home/ana/.local/share")
        );
    }
}
