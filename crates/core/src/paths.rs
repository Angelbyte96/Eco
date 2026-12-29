//! Locations of Eco's data on disk.

use std::path::{Path, PathBuf};

use crate::APP_NAME;

#[derive(Debug, thiserror::Error)]
pub enum PathsError {
    #[error("no se pudo determinar el directorio personal del usuario")]
    NoHome,
    #[error("no se pudo crear {path}: {source}")]
    Create {
        path: PathBuf,
        source: std::io::Error,
    },
}

/// All filesystem locations used by the application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    /// `~/.local/share/eco`
    pub data_dir: PathBuf,
    /// `~/.local/share/eco/models`
    pub models_dir: PathBuf,
    /// `~/.local/share/eco/recordings`
    pub recordings_dir: PathBuf,
    /// `~/.local/share/eco/history.sqlite3`
    pub history_db: PathBuf,
    /// `~/.config/eco/settings.json`
    pub settings_file: PathBuf,
    /// `~/.local/share/eco/serve.log` (stdout/stderr of a detached `eco serve`).
    pub serve_log: PathBuf,
    /// `$XDG_RUNTIME_DIR/eco.sock` (falls back to the data dir).
    pub socket_path: PathBuf,
}

impl AppPaths {
    /// Resolves the standard XDG locations for the current user.
    pub fn discover() -> Result<Self, PathsError> {
        let dirs = directories::ProjectDirs::from("", "", APP_NAME).ok_or(PathsError::NoHome)?;
        // The socket lives directly in the runtime dir (`$XDG_RUNTIME_DIR/eco.sock`),
        // not in a per-app subdirectory, so clients and the instance agree on one path.
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        // The local (non-roaming) data dir: on Windows `%LOCALAPPDATA%\eco\data`,
        // so gigabytes of models and recordings never sync with a roaming
        // profile; on Linux it is the same `~/.local/share/eco` as `data_dir`.
        Ok(Self::from_roots(
            dirs.data_local_dir(),
            dirs.config_dir(),
            runtime.as_deref(),
        ))
    }

    /// Builds the layout under explicit roots (used by tests and portable setups).
    pub fn from_roots(data_dir: &Path, config_dir: &Path, runtime_dir: Option<&Path>) -> Self {
        let socket_dir = runtime_dir.unwrap_or(data_dir);
        Self {
            data_dir: data_dir.to_path_buf(),
            models_dir: data_dir.join("models"),
            recordings_dir: data_dir.join("recordings"),
            history_db: data_dir.join("history.sqlite3"),
            settings_file: config_dir.join("settings.json"),
            serve_log: data_dir.join("serve.log"),
            socket_path: socket_dir.join(format!("{APP_NAME}.sock")),
        }
    }

    /// Creates the data, models and recordings directories if missing.
    pub fn ensure_dirs(&self) -> Result<(), PathsError> {
        let config_dir = self.settings_file.parent().map(Path::to_path_buf);
        let dirs = [
            Some(self.data_dir.clone()),
            Some(self.models_dir.clone()),
            Some(self.recordings_dir.clone()),
            config_dir,
        ];
        for dir in dirs.into_iter().flatten() {
            std::fs::create_dir_all(&dir)
                .map_err(|source| PathsError::Create { path: dir, source })?;
        }
        Ok(())
    }

    /// Default file name for a new dictation, e.g. `dictado-20261212-231500.wav`.
    pub fn new_recording_path(&self, timestamp: &str) -> PathBuf {
        self.recordings_dir.join(format!("dictado-{timestamp}.wav"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_under_roots() {
        let p = AppPaths::from_roots(
            Path::new("/d/eco"),
            Path::new("/c/eco"),
            Some(Path::new("/run/user/1000")),
        );
        assert_eq!(p.models_dir, Path::new("/d/eco/models"));
        assert_eq!(p.recordings_dir, Path::new("/d/eco/recordings"));
        assert_eq!(p.history_db, Path::new("/d/eco/history.sqlite3"));
        assert_eq!(p.settings_file, Path::new("/c/eco/settings.json"));
        assert_eq!(p.serve_log, Path::new("/d/eco/serve.log"));
        assert_eq!(p.socket_path, Path::new("/run/user/1000/eco.sock"));
        assert_eq!(
            p.new_recording_path("20261212-231500"),
            Path::new("/d/eco/recordings/dictado-20261212-231500.wav")
        );
    }

    #[test]
    fn socket_falls_back_to_data_dir() {
        let p = AppPaths::from_roots(Path::new("/d/eco"), Path::new("/c/eco"), None);
        assert_eq!(p.socket_path, Path::new("/d/eco/eco.sock"));
    }
}
