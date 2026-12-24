//! User settings, persisted as JSON at [`AppPaths::settings_file`].
//!
//! A missing or corrupt file never stops Eco: the defaults are used instead and
//! the caller gets a Spanish notice to show in the window (S11/S13/S20/S14).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Where Whisper runs (S20). Only meaningful in builds with the `cuda` or `vulkan` feature.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Acceleration {
    /// GPU when available, CPU otherwise.
    #[default]
    Automatic,
    /// Always CPU.
    Cpu,
    /// GPU only; a build without GPU support reports the problem instead of running on CPU.
    Gpu,
}

impl Acceleration {
    /// Every choice, in the order the settings panel shows them.
    pub const ALL: [Self; 3] = [Self::Automatic, Self::Cpu, Self::Gpu];

    /// Spanish label for the settings panel.
    pub fn label(self) -> &'static str {
        match self {
            Self::Automatic => "Automática",
            Self::Cpu => "CPU",
            Self::Gpu => "GPU",
        }
    }
}

/// Dictation language handed to Whisper.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    /// Whisper is forced to Spanish.
    #[default]
    Spanish,
    /// Whisper is forced to English.
    English,
    /// Whisper detects the language of every chunk; needed for mixed dictations.
    Automatic,
}

impl Language {
    /// Every choice, in the order the settings panel shows them.
    pub const ALL: [Self; 3] = [Self::Spanish, Self::English, Self::Automatic];

    /// Spanish label for the settings panel.
    pub fn label(self) -> &'static str {
        match self {
            Self::Spanish => "Español",
            Self::English => "Inglés",
            Self::Automatic => "Automático",
        }
    }

    /// Whisper language code, or `None` to let Whisper detect it.
    pub fn whisper_code(self) -> Option<&'static str> {
        match self {
            Self::Spanish => Some("es"),
            Self::English => Some("en"),
            Self::Automatic => None,
        }
    }
}

/// How long recordings are kept before automatic cleanup (S4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioRetention {
    /// Delete audio recorded before today (S3).
    #[default]
    OneDay,
    SevenDays,
    ThirtyDays,
    /// Automatic cleanup is disabled; the manual button still works.
    Never,
}

impl AudioRetention {
    /// Every choice, in the order the settings panel shows them.
    pub const ALL: [Self; 4] = [Self::OneDay, Self::SevenDays, Self::ThirtyDays, Self::Never];

    /// Spanish label for the settings panel.
    pub fn label(self) -> &'static str {
        match self {
            Self::OneDay => "1 día",
            Self::SevenDays => "7 días",
            Self::ThirtyDays => "30 días",
            Self::Never => "Nunca",
        }
    }

    /// Days an audio may stay, or `None` when automatic cleanup is disabled.
    pub fn days(self) -> Option<u32> {
        match self {
            Self::OneDay => Some(1),
            Self::SevenDays => Some(7),
            Self::ThirtyDays => Some(30),
            Self::Never => None,
        }
    }
}

/// How long history entries are kept before automatic cleanup (S5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryRetention {
    /// Delete entries recorded before today (S4).
    OneDay,
    SevenDays,
    ThirtyDays,
    /// Automatic history cleanup is disabled; the manual buttons still work.
    /// Default: nothing leaves the history unless the user chooses it (S5).
    #[default]
    Never,
}

impl HistoryRetention {
    /// Every choice, in the order the settings panel shows them.
    pub const ALL: [Self; 4] = [Self::OneDay, Self::SevenDays, Self::ThirtyDays, Self::Never];

    /// Spanish label for the settings panel.
    pub fn label(self) -> &'static str {
        match self {
            Self::OneDay => "1 día",
            Self::SevenDays => "7 días",
            Self::ThirtyDays => "30 días",
            Self::Never => "Nunca",
        }
    }

    /// Days an entry may stay, or `None` when automatic cleanup is disabled.
    pub fn days(self) -> Option<u32> {
        match self {
            Self::OneDay => Some(1),
            Self::SevenDays => Some(7),
            Self::ThirtyDays => Some(30),
            Self::Never => None,
        }
    }
}

/// Which backend to try, and what to tell the user if the GPU is unavailable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendPlan {
    /// Backends in the order they should be tried.
    pub order: Vec<BackendChoice>,
    /// Notice to show when a later backend had to replace the first one.
    pub fallback_notice: Option<String>,
}

impl BackendPlan {
    /// Whether trying the first backend may fall back to a later one.
    pub fn has_fallback(&self) -> bool {
        self.order.len() > 1 && self.fallback_notice.is_some()
    }
}

/// A hardware backend the driver can ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendChoice {
    Cpu,
    Gpu,
}

/// Decides the backend order for a setting. `gpu_built` is a parameter so the
/// decision can be tested without changing `cfg!` flags (S20).
pub fn plan_backends(acceleration: Acceleration, gpu_built: bool) -> BackendPlan {
    if !gpu_built {
        return match acceleration {
            Acceleration::Gpu => BackendPlan {
                order: vec![BackendChoice::Cpu],
                fallback_notice: Some(
                    "Esta compilación no puede usar la GPU; se usa la CPU. Compilá con «--features cuda» (NVIDIA) o «--features vulkan»."
                        .into(),
                ),
            },
            Acceleration::Automatic | Acceleration::Cpu => BackendPlan {
                order: vec![BackendChoice::Cpu],
                fallback_notice: None,
            },
        };
    }
    match acceleration {
        Acceleration::Automatic => BackendPlan {
            order: vec![BackendChoice::Gpu, BackendChoice::Cpu],
            fallback_notice: Some("No se pudo iniciar la GPU; se usa la CPU.".into()),
        },
        Acceleration::Cpu => BackendPlan {
            order: vec![BackendChoice::Cpu],
            fallback_notice: None,
        },
        Acceleration::Gpu => BackendPlan {
            order: vec![BackendChoice::Gpu],
            fallback_notice: None,
        },
    }
}

/// S2: the global shortcut Eco registers on Windows when the user never chose
/// another one, «Ctrl+Alt+Espacio», in the canonical form stored in the file.
///
/// It lives here and not with the window so `settings.json` keeps one owner for
/// the value the user reads and edits by hand.
pub const DEFAULT_HOTKEY: &str = "ctrl+alt+space";

/// Persisted settings. Every field has a default so old files keep working.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// S11: copy the transcript as soon as it is ready. Off by default.
    pub auto_copy: bool,
    /// S13: microphone id, or `None` for the system default input.
    pub microphone: Option<String>,
    /// S20: Whisper backend.
    pub acceleration: Acceleration,
    /// Dictation language. Spanish by default.
    pub language: Language,
    /// How long recordings are kept (S4). One day by default.
    pub audio_retention: AudioRetention,
    /// How long history entries are kept (S5). Nothing is deleted by default.
    pub history_retention: HistoryRetention,
    /// S2: global shortcut registered by Eco on Windows, e.g. `"ctrl+alt+space"`
    /// for «Ctrl+Alt+Espacio». An unreadable value falls back to the default when
    /// it is registered, so a hand-edited file never stops Eco.
    pub hotkey: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            auto_copy: false,
            microphone: None,
            acceleration: Acceleration::default(),
            language: Language::default(),
            audio_retention: AudioRetention::default(),
            history_retention: HistoryRetention::default(),
            hotkey: default_hotkey(),
        }
    }
}

/// Serde default of [`Settings::hotkey`], so a file written before S2 keeps
/// opening and registering the same shortcut as a fresh install.
fn default_hotkey() -> String {
    DEFAULT_HOTKEY.to_string()
}

/// Result of reading the settings file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedSettings {
    pub settings: Settings,
    /// Set when the file existed but could not be read or parsed.
    pub notice: Option<String>,
}

impl Settings {
    /// Reads the settings, falling back to the defaults when the file is
    /// missing or corrupt (S14). Never fails.
    pub fn load(path: &Path) -> LoadedSettings {
        match std::fs::read_to_string(path) {
            Ok(text) => match serde_json::from_str::<Self>(&text) {
                Ok(settings) => LoadedSettings {
                    settings,
                    notice: None,
                },
                Err(err) => {
                    tracing::warn!(
                        path = %path.display(),
                        error = %err,
                        "ajustes ilegibles; se usan los predeterminados"
                    );
                    LoadedSettings {
                        settings: Self::default(),
                        notice: Some(format!(
                            "No se pudo leer {}; se usan los ajustes predeterminados.",
                            path.display()
                        )),
                    }
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => LoadedSettings {
                settings: Self::default(),
                notice: None,
            },
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "no se pudieron leer los ajustes; se usan los predeterminados"
                );
                LoadedSettings {
                    settings: Self::default(),
                    notice: Some(format!(
                        "No se pudieron leer los ajustes de {}; se usan los predeterminados.",
                        path.display()
                    )),
                }
            }
        }
    }

    /// Writes the settings as pretty JSON, replacing the file atomically.
    pub fn save(&self, path: &Path) -> Result<(), SettingsError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| SettingsError::Write {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|source| SettingsError::Serialize(source.to_string()))?;
        let temp = path.with_extension("json.tmp");
        std::fs::write(&temp, json).map_err(|source| SettingsError::Write {
            path: temp.clone(),
            source,
        })?;
        std::fs::rename(&temp, path).map_err(|source| SettingsError::Write {
            path: PathBuf::from(path),
            source,
        })
    }
}

/// Failures while writing the settings file.
#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("no se pudieron escribir los ajustes en {path}: {source}")]
    Write {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("no se pudieron serializar los ajustes: {0}")]
    Serialize(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_file(dir: &Path) -> PathBuf {
        dir.join("eco/settings.json")
    }

    #[test]
    fn defaults_are_off_system_and_automatic() {
        let settings = Settings::default();
        assert!(!settings.auto_copy);
        assert_eq!(settings.microphone, None);
        assert_eq!(settings.acceleration, Acceleration::Automatic);
    }

    #[test]
    fn hotkey_defaults_to_ctrl_alt_space() {
        assert_eq!(DEFAULT_HOTKEY, "ctrl+alt+space");
        assert_eq!(Settings::default().hotkey, DEFAULT_HOTKEY);
    }

    #[test]
    fn hotkey_round_trips_and_old_files_keep_the_default() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = temp_file(dir.path());
        let settings = Settings {
            hotkey: "ctrl+shift+space".into(),
            ..Settings::default()
        };
        settings.save(&path).expect("guardar ajustes");
        let json = std::fs::read_to_string(&path).expect("leer json");
        assert!(json.contains("\"hotkey\": \"ctrl+shift+space\""));
        assert_eq!(Settings::load(&path).settings.hotkey, "ctrl+shift+space");

        std::fs::write(&path, "{\"auto_copy\": true}").expect("escribir ajustes viejos");
        assert_eq!(Settings::load(&path).settings.hotkey, DEFAULT_HOTKEY);
    }

    #[test]
    fn an_empty_settings_file_keeps_the_hotkey_default() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = temp_file(dir.path());
        std::fs::create_dir_all(path.parent().expect("padre")).expect("crear dir");
        std::fs::write(&path, "{}").expect("escribir ajustes vacíos");
        assert_eq!(Settings::load(&path).settings.hotkey, DEFAULT_HOTKEY);
    }

    #[test]
    fn missing_file_yields_defaults_without_notice() {
        let dir = tempfile::tempdir().expect("tempdir");
        let loaded = Settings::load(&temp_file(dir.path()));
        assert_eq!(loaded.settings, Settings::default());
        assert!(loaded.notice.is_none());
    }

    #[test]
    fn settings_round_trip_through_json() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = temp_file(dir.path());
        let settings = Settings {
            auto_copy: true,
            microphone: Some("pipewire:mic-usb".into()),
            acceleration: Acceleration::Gpu,
            language: Language::English,
            ..Settings::default()
        };
        settings.save(&path).expect("guardar ajustes");
        let loaded = Settings::load(&path);
        assert_eq!(loaded.settings, settings);
        assert!(loaded.notice.is_none());
        let json = std::fs::read_to_string(&path).expect("leer json");
        assert!(json.contains("\"auto_copy\": true"));
    }

    #[test]
    fn corrupt_file_returns_defaults_and_a_notice() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = temp_file(dir.path());
        std::fs::create_dir_all(path.parent().expect("padre")).expect("crear dir");
        std::fs::write(&path, "{ not json").expect("escribir basura");
        let loaded = Settings::load(&path);
        assert_eq!(loaded.settings, Settings::default());
        assert!(
            loaded
                .notice
                .as_deref()
                .unwrap_or_default()
                .contains("ajustes predeterminados")
        );
    }

    #[test]
    fn missing_fields_keep_their_defaults() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = temp_file(dir.path());
        std::fs::create_dir_all(path.parent().expect("padre")).expect("crear dir");
        std::fs::write(&path, "{\"auto_copy\": true}").expect("escribir ajustes parciales");
        let loaded = Settings::load(&path);
        assert!(loaded.settings.auto_copy);
        assert_eq!(loaded.settings.microphone, None);
        assert_eq!(loaded.settings.acceleration, Acceleration::Automatic);
        assert!(loaded.notice.is_none());
    }

    #[test]
    fn retention_defaults_to_one_day() {
        assert_eq!(Settings::default().audio_retention, AudioRetention::OneDay);
    }

    #[test]
    fn retention_labels_order_and_days() {
        assert_eq!(
            AudioRetention::ALL.map(AudioRetention::label),
            ["1 día", "7 días", "30 días", "Nunca"]
        );
        assert_eq!(AudioRetention::OneDay.days(), Some(1));
        assert_eq!(AudioRetention::SevenDays.days(), Some(7));
        assert_eq!(AudioRetention::ThirtyDays.days(), Some(30));
        assert_eq!(AudioRetention::Never.days(), None);
    }

    #[test]
    fn retention_round_trips_and_old_files_keep_one_day() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = temp_file(dir.path());
        let settings = Settings {
            audio_retention: AudioRetention::SevenDays,
            ..Settings::default()
        };
        settings.save(&path).expect("guardar ajustes");
        let json = std::fs::read_to_string(&path).expect("leer json");
        assert!(json.contains("\"audio_retention\": \"seven_days\""));
        assert_eq!(
            Settings::load(&path).settings.audio_retention,
            AudioRetention::SevenDays
        );

        std::fs::write(&path, "{\"auto_copy\": true}").expect("escribir ajustes viejos");
        assert_eq!(
            Settings::load(&path).settings.audio_retention,
            AudioRetention::OneDay
        );
    }

    #[test]
    fn history_retention_defaults_to_never() {
        assert_eq!(
            Settings::default().history_retention,
            HistoryRetention::Never
        );
    }

    #[test]
    fn history_retention_labels_order_and_days() {
        assert_eq!(
            HistoryRetention::ALL.map(HistoryRetention::label),
            ["1 día", "7 días", "30 días", "Nunca"]
        );
        assert_eq!(HistoryRetention::OneDay.days(), Some(1));
        assert_eq!(HistoryRetention::SevenDays.days(), Some(7));
        assert_eq!(HistoryRetention::ThirtyDays.days(), Some(30));
        assert_eq!(HistoryRetention::Never.days(), None);
    }

    #[test]
    fn history_retention_round_trips_and_old_files_keep_never() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = temp_file(dir.path());
        let settings = Settings {
            history_retention: HistoryRetention::SevenDays,
            ..Settings::default()
        };
        settings.save(&path).expect("guardar ajustes");
        let json = std::fs::read_to_string(&path).expect("leer json");
        assert!(json.contains("\"history_retention\": \"seven_days\""));
        assert_eq!(
            Settings::load(&path).settings.history_retention,
            HistoryRetention::SevenDays
        );

        std::fs::write(&path, "{\"auto_copy\": true}").expect("escribir ajustes viejos");
        assert_eq!(
            Settings::load(&path).settings.history_retention,
            HistoryRetention::Never
        );
    }

    #[test]
    fn language_defaults_to_spanish() {
        assert_eq!(Settings::default().language, Language::Spanish);
    }

    #[test]
    fn language_labels_codes_and_order() {
        assert_eq!(
            Language::ALL.map(Language::label),
            ["Español", "Inglés", "Automático"]
        );
        assert_eq!(Language::Spanish.whisper_code(), Some("es"));
        assert_eq!(Language::English.whisper_code(), Some("en"));
        assert_eq!(Language::Automatic.whisper_code(), None);
    }

    #[test]
    fn language_round_trips_and_old_files_keep_spanish() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = temp_file(dir.path());
        let settings = Settings {
            language: Language::Automatic,
            ..Settings::default()
        };
        settings.save(&path).expect("guardar ajustes");
        let json = std::fs::read_to_string(&path).expect("leer json");
        assert!(json.contains("\"language\": \"automatic\""));
        assert_eq!(Settings::load(&path).settings.language, Language::Automatic);

        std::fs::write(&path, "{\"auto_copy\": true}").expect("escribir ajustes viejos");
        assert_eq!(Settings::load(&path).settings.language, Language::Spanish);
    }

    #[test]
    fn automatic_acceleration_tries_gpu_then_cpu() {
        let plan = plan_backends(Acceleration::Automatic, true);
        assert_eq!(plan.order, vec![BackendChoice::Gpu, BackendChoice::Cpu]);
        assert!(plan.has_fallback());
        assert!(
            plan.fallback_notice
                .as_deref()
                .unwrap_or_default()
                .contains("CPU")
        );
    }

    #[test]
    fn explicit_choices_do_not_fall_back() {
        assert_eq!(
            plan_backends(Acceleration::Cpu, true).order,
            vec![BackendChoice::Cpu]
        );
        let gpu = plan_backends(Acceleration::Gpu, true);
        assert_eq!(gpu.order, vec![BackendChoice::Gpu]);
        assert!(!gpu.has_fallback());
    }

    #[test]
    fn gpu_without_gpu_build_is_explained_and_uses_cpu() {
        let plan = plan_backends(Acceleration::Gpu, false);
        assert_eq!(plan.order, vec![BackendChoice::Cpu]);
        assert_eq!(
            plan.fallback_notice.as_deref(),
            Some(
                "Esta compilación no puede usar la GPU; se usa la CPU. Compilá con «--features cuda» (NVIDIA) o «--features vulkan»."
            )
        );
        assert_eq!(
            plan_backends(Acceleration::Automatic, false).order,
            vec![BackendChoice::Cpu]
        );
    }
}
