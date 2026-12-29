//! Turns the driver state into exactly what the window shows.
//!
//! This layer has no GPUI types: all labels, buttons, timer and progress text
//! are computed here and unit-tested without opening a window (S7/S8/S14).

use std::path::Path;
use std::time::Duration;

use eco_core::{
    Acceleration, AudioRetention, DictationState, HistoryCleanup, HistoryCleanupCounts,
    HistoryItem, HistoryRetention, Language, MicrophoneInfo, ModelStatus, Settings, UserError,
    format_size,
};

use crate::autostart::{Autostart, MISSING_NOTICE, MISSING_STORED_NOTICE, STALE_NOTICE};
use crate::hotkey::{PRESETS, resolve};

/// A button the user can press.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Grab,
    Stop,
    Copy,
    Retry,
    Dismiss,
    DownloadModels,
}

/// The three tabs of the top bar (S2); exactly one is shown at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    Dictation,
    History,
    Settings,
}

impl Tab {
    /// In the order the top bar draws them.
    pub const ALL: [Self; 3] = [Self::Dictation, Self::History, Self::Settings];

    pub fn label(self) -> &'static str {
        match self {
            Self::Dictation => "Dictar",
            Self::History => "Historial",
            Self::Settings => "Ajustes",
        }
    }
}

/// Visual tone of the card; the view maps it to colors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Idle,
    Recording,
    Working,
    Ready,
    Error,
}

/// Everything the view needs for one redraw.
#[derive(Debug, Clone, PartialEq)]
pub struct Presentation {
    pub tone: Tone,
    pub status: String,
    pub timer: Option<String>,
    /// S15: what the timer is, when it is not the live one: «Último dictado».
    pub timer_caption: Option<String>,
    pub level: Option<f32>,
    pub progress: Option<u8>,
    pub message: Option<String>,
    pub error: Option<String>,
    pub actions: Vec<Action>,
    /// S2: the tab to draw; «Dictar» whenever the other tabs are unavailable.
    pub tab: Tab,
    /// S2: «Historial» and «Ajustes» can be selected (idle or ready only).
    pub tabs_enabled: bool,
    /// S3: the «Transcripción» card has text to show.
    pub transcript_visible: bool,
    pub download_visible: bool,
    pub download_percent: Option<u8>,
    /// Rediseño S8: the «Copiar» button shows the animated check instead of
    /// its label while the copy feedback lasts.
    pub copy_confirmed: bool,
}

impl Presentation {
    pub fn has(&self, action: Action) -> bool {
        self.actions.contains(&action)
    }
}

/// A section the window can be opened directly on (S4: «Ver transcripción»,
/// «Historial» and «Ajustes» in the tray menu).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiSection {
    Transcript,
    History,
    Settings,
}

/// State accumulated from driver events.
#[derive(Debug, Clone, PartialEq)]
pub struct UiState {
    pub dictation: DictationState,
    pub model: ModelStatus,
    pub elapsed: Duration,
    pub level: f32,
    pub notice: Option<String>,
    /// S2: the selected tab.
    pub tab: Tab,
    /// True for ~2 s after a manual copy (S9).
    pub copied: bool,
    pub settings: Settings,
    pub devices: Vec<MicrophoneInfo>,
    /// S6: bytes of the audios the manual button can delete.
    pub audio_usage: Option<u64>,
    pub history: Vec<HistoryItem>,
    /// R3-004: history audios the driver found missing («sin audio», S8).
    pub missing_audio: std::collections::HashSet<std::path::PathBuf>,
    /// S10: entries each range of the delete modal would remove, planned by the
    /// driver with the same rule as the real cleanup.
    pub cleanup_counts: HistoryCleanupCounts,
    /// True while the editor shows an old dictation from the history list.
    pub history_editing: bool,
    /// Rediseño S7: the last [`METER_BARS`] level readings, oldest first.
    pub level_history: Vec<f32>,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            dictation: DictationState::Idle,
            model: ModelStatus::Checking,
            elapsed: Duration::ZERO,
            level: 0.0,
            notice: None,
            tab: Tab::Dictation,
            copied: false,
            settings: Settings::default(),
            devices: Vec::new(),
            audio_usage: None,
            history: Vec::new(),
            missing_audio: Default::default(),
            cleanup_counts: HistoryCleanupCounts::default(),
            history_editing: false,
            level_history: Vec::new(),
        }
    }
}

impl UiState {
    /// Records one level reading for the meter, keeping the last [`METER_BARS`].
    pub fn push_level(&mut self, level: f32) {
        self.level = level;
        self.level_history.push(level.clamp(0.0, 1.0));
        if self.level_history.len() > METER_BARS {
            let excess = self.level_history.len() - METER_BARS;
            self.level_history.drain(..excess);
        }
    }

    /// Shows `tab`; selecting the open tab keeps it open (S2).
    pub fn select_tab(&mut self, tab: Tab) {
        self.tab = tab;
    }

    /// Opens the tab matching a tray line (S2/S4): «Ver transcripción» is «Dictar».
    pub fn open_section(&mut self, section: UiSection) {
        self.select_tab(match section {
            UiSection::Transcript => Tab::Dictation,
            UiSection::History => Tab::History,
            UiSection::Settings => Tab::Settings,
        });
    }
}

/// Formats a duration as `mm:ss` (minutes are not capped).
pub fn format_mmss(elapsed: Duration) -> String {
    let total = elapsed.as_secs();
    format!("{:02}:{:02}", total / 60, total % 60)
}

/// Computes the presentation for the current state.
pub fn present(state: &UiState) -> Presentation {
    let transcript_visible =
        matches!(state.dictation, DictationState::Ready { .. }) || state.history_editing;
    let tabs_enabled = matches!(
        state.dictation,
        DictationState::Idle | DictationState::Ready { .. }
    );
    let mut presentation = Presentation {
        tone: Tone::Idle,
        status: String::from("Listo"),
        timer: None,
        timer_caption: None,
        level: None,
        progress: None,
        message: None,
        error: None,
        actions: vec![Action::Grab],
        tab: if tabs_enabled {
            state.tab
        } else {
            Tab::Dictation
        },
        tabs_enabled,
        transcript_visible,
        download_visible: false,
        download_percent: None,
        copy_confirmed: false,
    };

    match &state.dictation {
        DictationState::Idle => {}
        DictationState::Recording => {
            presentation.tone = Tone::Recording;
            presentation.status = "Grabando".into();
            presentation.timer = Some(format_mmss(state.elapsed));
            presentation.level = Some(state.level.clamp(0.0, 1.0));
            presentation.actions = vec![Action::Stop];
        }
        DictationState::Reconnecting => {
            presentation.tone = Tone::Recording;
            presentation.status = "Reconectando micrófono…".into();
            presentation.timer = Some(format_mmss(state.elapsed));
            presentation.level = Some(state.level.clamp(0.0, 1.0));
            presentation.actions = vec![Action::Stop];
        }
        DictationState::WaitingForModel => {
            presentation.tone = Tone::Working;
            presentation.status = "Cargando modelo…".into();
            presentation.progress = Some(0);
            presentation.actions = Vec::new();
        }
        DictationState::Transcribing { progress } => {
            let progress = (*progress).min(100);
            presentation.tone = Tone::Working;
            presentation.status = format!("Transcribiendo… {progress} %");
            presentation.progress = Some(progress);
            presentation.actions = Vec::new();
        }
        DictationState::Ready { .. } => {
            // The header draws the check mark; the status must not repeat it (L17).
            presentation.tone = Tone::Ready;
            presentation.status = "Listo".into();
            presentation.actions = vec![Action::Grab, Action::Copy];
            presentation.copy_confirmed = state.copied;
            // S14: a notice while Ready (history unavailable, settings save
            // failure) must stay visible as a warning line under the result.
            presentation.message = state.notice.clone();
        }
        DictationState::Error { error, can_retry } => {
            presentation.tone = Tone::Error;
            presentation.status = "Error".into();
            presentation.error = Some(error.to_string());
            presentation.actions = Vec::new();
            if matches!(error, UserError::ModelMissing) || state.model.can_download() {
                presentation.actions.push(Action::DownloadModels);
                presentation.download_visible = true;
            } else if *can_retry {
                presentation.actions.push(Action::Retry);
            }
            presentation.actions.push(Action::Dismiss);
        }
    }

    if matches!(state.dictation, DictationState::Idle) {
        presentation.actions = vec![Action::Grab];
        if state.model.can_download() {
            presentation.actions.push(Action::DownloadModels);
        }
        if transcript_visible {
            presentation.actions.push(Action::Copy);
            presentation.copy_confirmed = state.copied;
        }
    }

    if let Some(notice) = &state.notice
        && !matches!(
            state.dictation,
            DictationState::Reconnecting | DictationState::Ready { .. }
        )
    {
        presentation.message = Some(notice.clone());
    }

    match &state.model {
        ModelStatus::Missing => {
            presentation.download_visible = true;
            if presentation.message.is_none() {
                presentation.message = Some(ModelStatus::Missing.label().unwrap_or_default());
            }
        }
        ModelStatus::Downloading { label, percent } => {
            let percent = (*percent).min(100);
            presentation.download_visible = true;
            presentation.download_percent = Some(percent);
            presentation.message = Some(format!("Descargando {label}… {percent} %"));
        }
        ModelStatus::Loading => {
            if presentation.message.is_none() {
                presentation.message = Some("Cargando modelo…".into());
            }
        }
        ModelStatus::Failed(error) => {
            presentation.download_visible = true;
            if presentation.error.is_none() {
                presentation.error = Some(error.to_string());
            }
        }
        ModelStatus::Checking | ModelStatus::Ready => {}
    }

    // S15: a timer that is not the live one shows a finished dictation, so it
    // carries «Último dictado»; while recording the timer is the current one.
    if state.elapsed > Duration::ZERO {
        presentation
            .timer
            .get_or_insert_with(|| format_mmss(state.elapsed));
        if matches!(
            state.dictation,
            DictationState::Idle | DictationState::Ready { .. }
        ) {
            presentation.timer_caption = Some(String::from("Último dictado"));
        }
    }

    presentation
}

/// A value the settings panel can set; the view maps it to a driver command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsValue {
    AutoCopy(bool),
    Microphone(Option<String>),
    Acceleration(Acceleration),
    Language(Language),
    Retention(AudioRetention),
    HistoryRetention(HistoryRetention),
    /// S2: one of the [`PRESETS`] of the global shortcut, by canonical value.
    Hotkey(String),
    /// S11: «Iniciar con Windows», written to the Run value instead of
    /// `settings.json` (the registry is the source of truth).
    Autostart(bool),
}

/// One selectable option inside a settings row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsChoice {
    pub label: String,
    pub value: SettingsValue,
    pub selected: bool,
}

/// The card a settings row belongs to (S5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsGroup {
    Dictation,
    Storage,
    Performance,
}

impl SettingsGroup {
    /// In the order the «Ajustes» tab draws the cards.
    pub const ALL: [Self; 3] = [Self::Dictation, Self::Storage, Self::Performance];

    pub fn title(self) -> &'static str {
        match self {
            Self::Dictation => "Dictado",
            Self::Storage => "Almacenamiento",
            Self::Performance => "Rendimiento",
        }
    }
}

/// How a settings row offers its choices (S5/S11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsControl {
    /// A two-state switch: «Copiar automáticamente al terminar» (S5).
    Switch,
    /// A closed field that opens the list of choices: «Micrófono» (S11).
    Dropdown,
    /// The choices side by side (S5).
    Segmented,
}

/// One row of the plain settings panel (S11/S13/S20).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsRow {
    pub group: SettingsGroup,
    pub label: String,
    pub value: String,
    pub choices: Vec<SettingsChoice>,
    /// S11: a switch, a dropdown or segmented buttons.
    pub control: SettingsControl,
    /// S11: a row whose control cannot be used looks switched off and ignores
    /// presses, like «Iniciar con Windows» without `eco-gui.exe` next to Eco.
    pub enabled: bool,
}

impl SettingsRow {
    /// S5/S11: whether the switch of the row shows «on»: «Copiar automáticamente
    /// al terminar» or «Iniciar con Windows» turned the one state on.
    pub fn switch_on(&self) -> bool {
        self.choices.iter().any(|choice| {
            choice.selected
                && matches!(
                    choice.value,
                    SettingsValue::AutoCopy(true) | SettingsValue::Autostart(true)
                )
        })
    }
}

/// Number of bars of the level meter.
pub const METER_BARS: usize = 28;

/// Rediseño S7: the meter bars, one recent reading each with the newest on the
/// right; missing readings are flat.
pub fn meter_bars(history: &[f32]) -> Vec<f32> {
    let recent = &history[history.len().saturating_sub(METER_BARS)..];
    let mut bars = vec![0.0; METER_BARS - recent.len()];
    bars.extend(recent.iter().map(|level| level.clamp(0.0, 1.0)));
    bars
}

/// Computes the settings panel.
///
/// `gpu` is a parameter, not a `cfg!`: tests check that "Aceleración" only
/// appears in builds with GPU support (S20).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsView {
    pub rows: Vec<SettingsRow>,
    pub microphone_missing: bool,
    /// S6: «Audios: 381 MB», the space the manual button would free.
    pub audio_size: String,
    /// S11: why a disabled row is disabled, as the last line of «Ajustes».
    pub autostart_notice: Option<String>,
}

/// Computes the settings panel.
///
/// `gpu` and `hotkeys` are parameters, not `cfg!`s: tests check that
/// «Aceleración» only appears in builds with GPU support (S20) and that «Atajo
/// global» only appears where Eco registers the shortcut itself (S2; on Linux
/// the desktop keybinding runs `eco toggle-dictado`). `autostart` is a parameter
/// for the same reason: «Iniciar con Windows» only exists where Eco can write
/// the Run value (S11) and shows what the registry says. `audio_usage` is the
/// total size in bytes of the audios the manual button can delete; `None` while
/// the driver is still measuring them.
pub fn settings_view(
    settings: &Settings,
    gpu: bool,
    hotkeys: bool,
    autostart: Autostart,
    devices: &[MicrophoneInfo],
    audio_usage: Option<u64>,
) -> SettingsView {
    let mut rows = vec![SettingsRow {
        group: SettingsGroup::Dictation,
        label: "Copiar automáticamente al terminar".into(),
        value: if settings.auto_copy {
            "Activado".into()
        } else {
            "Desactivado".into()
        },
        choices: vec![
            SettingsChoice {
                label: "Sí".into(),
                value: SettingsValue::AutoCopy(true),
                selected: settings.auto_copy,
            },
            SettingsChoice {
                label: "No".into(),
                value: SettingsValue::AutoCopy(false),
                selected: !settings.auto_copy,
            },
        ],
        control: SettingsControl::Switch,
        enabled: true,
    }];

    let mut microphone_choices = vec![SettingsChoice {
        label: "Predeterminado del sistema".into(),
        value: SettingsValue::Microphone(None),
        selected: settings.microphone.is_none(),
    }];
    let mut selected_name = "Predeterminado del sistema".to_string();
    for device in devices {
        let selected = settings.microphone.as_deref() == Some(device.id.as_str());
        if selected {
            selected_name = device.name.clone();
        }
        microphone_choices.push(SettingsChoice {
            label: device.name.clone(),
            value: SettingsValue::Microphone(Some(device.id.clone())),
            selected,
        });
    }
    let microphone_missing = settings
        .microphone
        .as_ref()
        .is_some_and(|chosen| !devices.iter().any(|device| &device.id == chosen));
    if microphone_missing && let Some(chosen) = &settings.microphone {
        selected_name = format!("{chosen} (no disponible)");
    }
    rows.push(SettingsRow {
        group: SettingsGroup::Dictation,
        label: "Micrófono".into(),
        value: selected_name,
        choices: microphone_choices,
        // S11: the device list opens on click instead of showing every choice.
        control: SettingsControl::Dropdown,
        enabled: true,
    });

    if hotkeys {
        // S2: presets instead of key capture, so the row reuses the segmented
        // control and nothing has to swallow keys from the window. An
        // unreadable stored value shows the default it falls back to.
        let current = resolve(&settings.hotkey).shortcut;
        rows.push(SettingsRow {
            group: SettingsGroup::Dictation,
            label: "Atajo global".into(),
            value: current.label(),
            choices: PRESETS
                .iter()
                .map(|preset| SettingsChoice {
                    label: preset.label.into(),
                    value: SettingsValue::Hotkey(preset.value.to_string()),
                    selected: current.value() == preset.value,
                })
                .collect(),
            control: SettingsControl::Segmented,
            enabled: true,
        });
    }

    rows.push(SettingsRow {
        group: SettingsGroup::Dictation,
        label: "Idioma".into(),
        value: settings.language.label().into(),
        choices: Language::ALL
            .iter()
            .map(|language| SettingsChoice {
                label: language.label().into(),
                value: SettingsValue::Language(*language),
                selected: settings.language == *language,
            })
            .collect(),
        control: SettingsControl::Segmented,
        enabled: true,
    });

    rows.push(SettingsRow {
        group: SettingsGroup::Storage,
        label: "Conservar audios".into(),
        value: settings.audio_retention.label().into(),
        choices: AudioRetention::ALL
            .iter()
            .map(|retention| SettingsChoice {
                label: retention.label().into(),
                value: SettingsValue::Retention(*retention),
                selected: settings.audio_retention == *retention,
            })
            .collect(),
        control: SettingsControl::Segmented,
        enabled: true,
    });

    rows.push(SettingsRow {
        group: SettingsGroup::Storage,
        label: "Conservar historial".into(),
        value: settings.history_retention.label().into(),
        choices: HistoryRetention::ALL
            .iter()
            .map(|retention| SettingsChoice {
                label: retention.label().into(),
                value: SettingsValue::HistoryRetention(*retention),
                selected: settings.history_retention == *retention,
            })
            .collect(),
        control: SettingsControl::Segmented,
        enabled: true,
    });

    if gpu {
        rows.push(SettingsRow {
            group: SettingsGroup::Performance,
            label: "Aceleración".into(),
            value: settings.acceleration.label().into(),
            choices: Acceleration::ALL
                .iter()
                .map(|acceleration| SettingsChoice {
                    label: acceleration.label().into(),
                    value: SettingsValue::Acceleration(*acceleration),
                    selected: settings.acceleration == *acceleration,
                })
                .collect(),
            control: SettingsControl::Segmented,
            enabled: true,
        });
    }

    let mut autostart_notice = None;
    // S11: «Iniciar con Windows» — the last row of «Dictado», which is where the
    // other Windows-only setting («Atajo global») lives too. The registry is the
    // source of truth, so the switch shows what Windows would run at sign-in;
    // without `eco-gui.exe` next to Eco there is nothing to start and the row
    // says so instead of writing a value that would fail.
    match autostart {
        Autostart::Unsupported => {}
        Autostart::Available { enabled, stale } => {
            rows.push(SettingsRow {
                group: SettingsGroup::Dictation,
                label: "Iniciar con Windows".into(),
                value: if enabled {
                    "Activado".into()
                } else {
                    "Desactivado".into()
                },
                choices: vec![
                    SettingsChoice {
                        label: "Sí".into(),
                        value: SettingsValue::Autostart(true),
                        selected: enabled,
                    },
                    SettingsChoice {
                        label: "No".into(),
                        value: SettingsValue::Autostart(false),
                        selected: !enabled,
                    },
                ],
                control: SettingsControl::Switch,
                enabled: true,
            });
            // R4-004: the value names another file, so Windows would start that
            // one; the switch shows on and the page asks to turn it off and on.
            if stale {
                autostart_notice = Some(String::from(STALE_NOTICE));
            }
        }
        Autostart::MissingExecutable { enabled } => {
            // R3-autostart-stale-run: without `eco-gui.exe` the switch cannot be
            // turned on, but a value that is still there has to remain
            // removable, so the row stays enabled while it shows on.
            rows.push(SettingsRow {
                group: SettingsGroup::Dictation,
                label: "Iniciar con Windows".into(),
                value: if enabled {
                    "Activado".into()
                } else {
                    "No disponible".into()
                },
                choices: vec![
                    SettingsChoice {
                        label: "Sí".into(),
                        value: SettingsValue::Autostart(true),
                        selected: false,
                    },
                    SettingsChoice {
                        label: "No".into(),
                        value: SettingsValue::Autostart(false),
                        selected: enabled,
                    },
                ],
                control: SettingsControl::Switch,
                enabled,
            });
            autostart_notice = Some(String::from(if enabled {
                MISSING_STORED_NOTICE
            } else {
                MISSING_NOTICE
            }));
        }
    }

    SettingsView {
        rows,
        microphone_missing,
        audio_size: audio_usage.map_or_else(
            || "Audios: calculando…".to_string(),
            |bytes| format!("Audios: {}", format_size(bytes)),
        ),
        autostart_notice,
    }
}

/// S3: short chips under the record button naming the settings in use.
///
/// The acceleration only appears in GPU builds, where it can be chosen.
pub fn settings_chips(settings: &Settings, gpu: bool) -> Vec<String> {
    // Rediseño S16: each chip names its setting, so «Automático» alone never
    // leaves the user guessing what it refers to.
    let mut chips = vec![format!("Idioma: {}", settings.language.label())];
    if gpu {
        chips.push(format!("Aceleración: {}", settings.acceleration.label()));
    }
    if settings.auto_copy {
        chips.push("Copia automática".to_string());
    }
    chips
}

/// S14: the list left open after a press, `on_field` telling whether the press
/// landed on the dropdown's own field of row `row`.
///
/// A press on the field always toggles: the second click closes the list it
/// opened. Any other press closes it, whichever event the window turns it into.
pub fn dropdown_after_press(open: Option<usize>, row: usize, on_field: bool) -> Option<usize> {
    if on_field {
        (open != Some(row)).then_some(row)
    } else {
        None
    }
}

/// Rediseño S8: the «Copiar» button of history row `id` shows the check only
/// when that row was copied last, and only while the feedback lasts.
pub fn history_copy_confirmed(copied_entry: Option<i64>, copied: bool, id: i64) -> bool {
    copied && copied_entry == Some(id)
}

/// Rediseño S9: the text the «Ver» modal must save for entry `id` — only
/// when the entry still exists and the text differs from the stored one.
pub fn modal_text_to_save(history: &[HistoryItem], id: i64, text: &str) -> Option<String> {
    history
        .iter()
        .find(|item| item.id == id)
        .filter(|item| item.text != text)
        .map(|_| text.to_string())
}

/// One row of the history list (S12).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryRow {
    pub id: i64,
    /// `YYYY-MM-DD HH:MM` in local time.
    pub date: String,
    pub duration: String,
    /// First line of the text, shortened for the list.
    pub preview: String,
    /// «sin audio» when the WAV file no longer exists (S8); empty otherwise.
    pub audio: String,
    /// Rediseño S9: «editado» when the text was changed; empty otherwise.
    pub edited: String,
}

/// The history panel: a plain list with Ver/Copiar per row.
///
/// S10: the cleanup moved to the «Borrar historial…» modal, so the list never
/// deletes anything by itself and offers no per-range buttons.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryView {
    pub visible: bool,
    pub rows: Vec<HistoryRow>,
}

/// Computes the history panel.
pub fn history_view(
    open: bool,
    items: &[HistoryItem],
    audio_present: impl Fn(&Path) -> bool,
) -> HistoryView {
    HistoryView {
        visible: open,
        rows: items
            .iter()
            .map(|item| HistoryRow {
                id: item.id,
                date: format_history_date(&item.created_at),
                duration: format_mmss(item.duration),
                preview: preview(&item.text),
                audio: if audio_present(&item.audio_path) {
                    String::new()
                } else {
                    "sin audio".to_string()
                },
                edited: if item.edited {
                    "editado".to_string()
                } else {
                    String::new()
                },
            })
            .collect(),
    }
}

/// S10: one range of the «Borrar historial…» modal, in drawing order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HistoryDeleteRange {
    /// Entries older than one calendar day.
    #[default]
    MoreThanOneDay,
    /// Entries older than seven calendar days.
    MoreThanSevenDays,
    /// Entries older than thirty calendar days.
    MoreThanThirtyDays,
    /// Every entry, unparsable dates included.
    Everything,
}

impl HistoryDeleteRange {
    /// In the order the modal draws the choices.
    pub const ALL: [Self; 4] = [
        Self::MoreThanOneDay,
        Self::MoreThanSevenDays,
        Self::MoreThanThirtyDays,
        Self::Everything,
    ];

    /// S10: the labels read as ranges of age, not as filters (L6 item 4).
    pub fn label(self) -> &'static str {
        match self {
            Self::MoreThanOneDay => "más de 1 día",
            Self::MoreThanSevenDays => "más de 7 días",
            Self::MoreThanThirtyDays => "más de 30 días",
            Self::Everything => "Todo",
        }
    }

    /// The cleanup this range asks the driver for: the same calendar-day rule
    /// as the audio cleanup (S4).
    pub fn cleanup(self) -> HistoryCleanup {
        match self {
            Self::MoreThanOneDay => HistoryCleanup::OlderThanDays(1),
            Self::MoreThanSevenDays => HistoryCleanup::OlderThanDays(7),
            Self::MoreThanThirtyDays => HistoryCleanup::OlderThanDays(30),
            Self::Everything => HistoryCleanup::Everything,
        }
    }

    /// Entries the driver planned for this range (S10: «Borrar N entradas»).
    pub fn count(self, counts: &HistoryCleanupCounts) -> usize {
        match self {
            Self::MoreThanOneDay => counts.older_than_1_day,
            Self::MoreThanSevenDays => counts.older_than_7_days,
            Self::MoreThanThirtyDays => counts.older_than_30_days,
            Self::Everything => counts.everything,
        }
    }
}

/// S10: one range choice of the delete modal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryDeleteChoice {
    pub label: String,
    pub range: HistoryDeleteRange,
    pub selected: bool,
}

/// S10: what the «Borrar historial…» modal draws.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteModalView {
    pub title: String,
    pub ranges: Vec<HistoryDeleteChoice>,
    /// Entries the selected range would delete, as the driver planned them.
    pub count: usize,
    pub confirm_label: String,
    /// False with 0 entries: the confirm button is shown disabled.
    pub confirm_enabled: bool,
}

/// S10: «Borrar N entradas», «Borrar 1 entrada», or «Nada que borrar».
pub fn delete_confirm_label(count: usize) -> String {
    match count {
        0 => "Nada que borrar".to_string(),
        1 => "Borrar 1 entrada".to_string(),
        count => format!("Borrar {count} entradas"),
    }
}

/// Computes the delete modal for the selected range and the driver's counts.
pub fn delete_modal_view(
    selected: HistoryDeleteRange,
    counts: &HistoryCleanupCounts,
) -> DeleteModalView {
    let count = selected.count(counts);
    DeleteModalView {
        title: "Borrar historial".to_string(),
        ranges: HistoryDeleteRange::ALL
            .iter()
            .map(|range| HistoryDeleteChoice {
                label: range.label().to_string(),
                range: *range,
                selected: *range == selected,
            })
            .collect(),
        count,
        confirm_label: delete_confirm_label(count),
        confirm_enabled: count > 0,
    }
}

/// S10: a click inside the delete modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteModalClick {
    /// Chooses the range; nothing is deleted.
    Range(HistoryDeleteRange),
    /// «Borrar N entradas»: the only click that deletes.
    Confirm,
    /// «Cancelar» or the backdrop: closes and deletes nothing.
    Cancel,
}

/// S10: the modal after a click: the range still selected and the cleanup to
/// send, when the click was the confirmation and there is something to delete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeleteModalDecision {
    pub open: Option<HistoryDeleteRange>,
    pub cleanup: Option<HistoryCleanup>,
}

/// Decides what a click in the delete modal does (S10).
///
/// Choosing a range, cancelling or clicking outside never sends a cleanup, and
/// neither does the confirm button when the chosen range would delete nothing.
pub fn delete_modal_click(
    open: Option<HistoryDeleteRange>,
    counts: &HistoryCleanupCounts,
    click: DeleteModalClick,
) -> DeleteModalDecision {
    let Some(selected) = open else {
        return DeleteModalDecision {
            open: None,
            cleanup: None,
        };
    };
    match click {
        DeleteModalClick::Range(range) => DeleteModalDecision {
            open: Some(range),
            cleanup: None,
        },
        DeleteModalClick::Cancel => DeleteModalDecision {
            open: None,
            cleanup: None,
        },
        DeleteModalClick::Confirm => DeleteModalDecision {
            open: None,
            cleanup: (selected.count(counts) > 0).then(|| selected.cleanup()),
        },
    }
}

/// `2026-12-13T21:15:00-03:00` → `2026-12-13 21:15`.
pub fn format_history_date(created_at: &str) -> String {
    let mut out: String = created_at.chars().take(16).collect();
    if let Some(position) = out.find('T') {
        out.replace_range(position..=position, " ");
    }
    out
}

/// First line, at most 80 characters, with an ellipsis when it was cut.
pub fn preview(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default().trim();
    if line.chars().count() <= 80 {
        return line.to_string();
    }
    let mut short: String = line.chars().take(79).collect();
    short.push('…');
    short
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready(text: &str) -> DictationState {
        DictationState::Ready { text: text.into() }
    }

    #[test]
    fn formats_the_timer_as_mm_ss() {
        assert_eq!(format_mmss(Duration::ZERO), "00:00");
        assert_eq!(format_mmss(Duration::from_millis(59_900)), "00:59");
        assert_eq!(format_mmss(Duration::from_secs(60)), "01:00");
        assert_eq!(format_mmss(Duration::from_millis(61_500)), "01:01");
        assert_eq!(format_mmss(Duration::from_secs(3_599)), "59:59");
        assert_eq!(format_mmss(Duration::from_secs(3_600)), "60:00");
    }

    #[test]
    fn idle_offers_only_the_record_button() {
        let view = present(&UiState::default());
        assert_eq!(view.tone, Tone::Idle);
        assert_eq!(view.status, "Listo");
        assert_eq!(view.actions, vec![Action::Grab]);
        assert_eq!(view.tab, Tab::Dictation);
        assert!(view.tabs_enabled);
        assert!(!view.transcript_visible);
        assert!(view.timer.is_none() && view.level.is_none());
        assert!(view.error.is_none() && view.message.is_none());
    }

    #[test]
    fn recording_shows_red_dot_timer_level_and_stop() {
        let state = UiState {
            dictation: DictationState::Recording,
            elapsed: Duration::from_secs(75),
            level: 0.42,
            ..UiState::default()
        };
        let view = present(&state);
        assert_eq!(view.tone, Tone::Recording);
        assert_eq!(view.status, "Grabando");
        assert_eq!(view.timer.as_deref(), Some("01:15"));
        assert_eq!(view.level, Some(0.42));
        assert_eq!(view.actions, vec![Action::Stop]);
    }

    #[test]
    fn an_idle_timer_after_a_dictation_says_it_is_the_last_one() {
        // S15: el cronómetro quieto muestra la duración del último dictado y lo
        // dice, para que al abrir la ventana no parezca un contador sin dueño.
        let state = UiState {
            elapsed: Duration::from_secs(63),
            ..UiState::default()
        };
        let view = present(&state);
        assert_eq!(view.timer.as_deref(), Some("01:03"));
        assert_eq!(view.timer_caption.as_deref(), Some("Último dictado"));
    }

    #[test]
    fn the_caption_stays_with_the_text_of_the_last_dictation() {
        // S15: con el texto listo el cronómetro sigue siendo el último dictado.
        let state = UiState {
            dictation: ready("hola"),
            elapsed: Duration::from_secs(5),
            ..UiState::default()
        };
        let view = present(&state);
        assert_eq!(view.timer.as_deref(), Some("00:05"));
        assert_eq!(view.timer_caption.as_deref(), Some("Último dictado"));
    }

    #[test]
    fn the_live_timer_of_a_recording_has_no_caption() {
        // S15: mientras se graba, el cronómetro es el de ahora, no el pasado.
        let state = UiState {
            dictation: DictationState::Recording,
            elapsed: Duration::from_secs(12),
            ..UiState::default()
        };
        let view = present(&state);
        assert_eq!(view.timer.as_deref(), Some("00:12"));
        assert!(view.timer_caption.is_none());
    }

    #[test]
    fn a_fresh_window_has_neither_timer_nor_caption() {
        // S15: sin ningún dictado previo no hay marcador que explique.
        let view = present(&UiState::default());
        assert!(view.timer.is_none());
        assert!(view.timer_caption.is_none());
    }

    #[test]
    fn reconnecting_keeps_the_timer_and_the_stop_button() {
        let state = UiState {
            dictation: DictationState::Reconnecting,
            elapsed: Duration::from_secs(9),
            level: 1.7,
            ..UiState::default()
        };
        let view = present(&state);
        assert_eq!(view.status, "Reconectando micrófono…");
        assert_eq!(view.timer.as_deref(), Some("00:09"));
        assert_eq!(view.level, Some(1.0));
        assert_eq!(view.actions, vec![Action::Stop]);
    }

    #[test]
    fn waiting_for_the_model_says_cargando_modelo() {
        let state = UiState {
            dictation: DictationState::WaitingForModel,
            ..UiState::default()
        };
        let view = present(&state);
        assert_eq!(view.tone, Tone::Working);
        assert_eq!(view.status, "Cargando modelo…");
        assert!(view.actions.is_empty());
    }

    #[test]
    fn transcribing_shows_percentage_and_no_buttons() {
        let state = UiState {
            dictation: DictationState::Transcribing { progress: 42 },
            ..UiState::default()
        };
        let view = present(&state);
        assert_eq!(view.tone, Tone::Working);
        assert_eq!(view.status, "Transcribiendo… 42 %");
        assert_eq!(view.progress, Some(42));
        assert!(view.actions.is_empty());
    }

    #[test]
    fn ready_shows_check_and_result_buttons() {
        let state = UiState {
            dictation: ready("hola"),
            model: ModelStatus::Ready,
            ..UiState::default()
        };
        let view = present(&state);
        assert_eq!(view.tone, Tone::Ready);
        assert_eq!(view.status, "Listo");
        // S3: the result card is always shown in «Dictar» once there is text.
        assert_eq!(view.actions, vec![Action::Grab, Action::Copy]);
        assert!(view.transcript_visible);
        assert!(view.tabs_enabled);
        assert!(view.has(Action::Copy) && !view.copy_confirmed);
    }

    #[test]
    fn copy_button_confirms_with_a_check_while_the_feedback_lasts() {
        let state = UiState {
            dictation: ready("hola"),
            model: ModelStatus::Ready,
            copied: true,
            ..UiState::default()
        };
        let view = present(&state);
        assert!(
            view.copy_confirmed,
            "rediseño S8: the button shows the animated check"
        );
    }

    #[test]
    fn tabs_are_available_only_while_idle_or_ready() {
        // S2: «Historial» and «Ajustes» are reachable only while idle or ready,
        // like the old buttons; any other state shows «Dictar».
        let reachable = [DictationState::Idle, ready("hola")];
        for dictation in reachable {
            let state = UiState {
                dictation,
                tab: Tab::Settings,
                ..UiState::default()
            };
            let view = present(&state);
            assert!(view.tabs_enabled);
            assert_eq!(view.tab, Tab::Settings);
        }
        let busy = [
            DictationState::Recording,
            DictationState::Reconnecting,
            DictationState::WaitingForModel,
            DictationState::Transcribing { progress: 10 },
            DictationState::Error {
                error: UserError::NoMicrophone,
                can_retry: true,
            },
        ];
        for dictation in busy {
            let state = UiState {
                dictation,
                tab: Tab::History,
                ..UiState::default()
            };
            let view = present(&state);
            assert!(!view.tabs_enabled);
            assert_eq!(view.tab, Tab::Dictation);
        }
    }

    #[test]
    fn transcript_is_hidden_after_a_new_dictation_starts() {
        let state = UiState {
            dictation: DictationState::Recording,
            history_editing: false,
            ..UiState::default()
        };
        let view = present(&state);
        assert!(!view.transcript_visible);
        assert!(!view.has(Action::Copy));
    }

    #[test]
    fn the_tabs_are_named_dictar_historial_and_ajustes() {
        // S2: in this order, in the top bar.
        let labels: Vec<&str> = Tab::ALL.iter().map(|tab| tab.label()).collect();
        assert_eq!(labels, ["Dictar", "Historial", "Ajustes"]);
    }

    #[test]
    fn settings_chips_show_the_settings_in_use() {
        // S3/S16: each chip names its setting; aceleración only with GPU support,
        // «Copia automática» when on.
        let mut settings = Settings::default();
        assert_eq!(settings_chips(&settings, false), vec!["Idioma: Español"]);
        settings.auto_copy = true;
        settings.language = Language::Automatic;
        settings.acceleration = Acceleration::Gpu;
        assert_eq!(
            settings_chips(&settings, true),
            vec!["Idioma: Automático", "Aceleración: GPU", "Copia automática"]
        );
        settings.acceleration = Acceleration::Automatic;
        assert_eq!(
            settings_chips(&settings, true),
            vec![
                "Idioma: Automático",
                "Aceleración: Automática",
                "Copia automática"
            ]
        );
        settings.acceleration = Acceleration::Cpu;
        assert_eq!(
            settings_chips(&settings, true),
            vec!["Idioma: Automático", "Aceleración: CPU", "Copia automática"]
        );
    }

    #[test]
    fn settings_rows_are_grouped_as_dictado_almacenamiento_and_rendimiento() {
        // S5: three cards, in this order; «Rendimiento» only with GPU support.
        let view = settings_view(
            &Settings::default(),
            true,
            false,
            Autostart::Unsupported,
            &[],
            None,
        );
        let groups: Vec<(&str, SettingsGroup)> = view
            .rows
            .iter()
            .map(|row| (row.label.as_str(), row.group))
            .collect();
        assert_eq!(
            groups,
            vec![
                (
                    "Copiar automáticamente al terminar",
                    SettingsGroup::Dictation
                ),
                ("Micrófono", SettingsGroup::Dictation),
                ("Idioma", SettingsGroup::Dictation),
                ("Conservar audios", SettingsGroup::Storage),
                ("Conservar historial", SettingsGroup::Storage),
                ("Aceleración", SettingsGroup::Performance),
            ]
        );
        let titles: Vec<&str> = SettingsGroup::ALL
            .iter()
            .map(|group| group.title())
            .collect();
        assert_eq!(titles, ["Dictado", "Almacenamiento", "Rendimiento"]);
    }

    #[test]
    fn retryable_errors_offer_retry_and_dismiss() {
        let state = UiState {
            dictation: DictationState::Error {
                error: UserError::DiskFull,
                can_retry: true,
            },
            model: ModelStatus::Ready,
            ..UiState::default()
        };
        let view = present(&state);
        assert_eq!(view.tone, Tone::Error);
        assert_eq!(view.status, "Error");
        assert!(
            view.error
                .as_deref()
                .unwrap_or_default()
                .contains("disco está lleno")
        );
        assert_eq!(view.actions, vec![Action::Retry, Action::Dismiss]);
    }

    #[test]
    fn non_retryable_errors_only_offer_dismiss() {
        let state = UiState {
            dictation: DictationState::Error {
                error: UserError::NoMicrophone,
                can_retry: false,
            },
            model: ModelStatus::Ready,
            ..UiState::default()
        };
        let view = present(&state);
        assert!(
            view.error
                .as_deref()
                .unwrap_or_default()
                .contains("micrófono")
        );
        assert_eq!(view.actions, vec![Action::Dismiss]);
    }

    #[test]
    fn missing_model_offers_download_instead_of_retry() {
        let state = UiState {
            dictation: DictationState::Error {
                error: UserError::ModelMissing,
                can_retry: true,
            },
            model: ModelStatus::Missing,
            ..UiState::default()
        };
        let view = present(&state);
        assert!(view.download_visible);
        assert_eq!(view.actions, vec![Action::DownloadModels, Action::Dismiss]);
    }

    #[test]
    fn missing_models_are_offered_while_idle_too() {
        let state = UiState {
            model: ModelStatus::Missing,
            ..UiState::default()
        };
        let view = present(&state);
        assert_eq!(view.actions, vec![Action::Grab, Action::DownloadModels]);
        assert!(view.download_visible);
        assert!(
            view.message
                .as_deref()
                .unwrap_or_default()
                .contains("modelos")
        );
        assert_eq!(view.download_percent, None);
    }

    #[test]
    fn downloading_shows_the_percentage() {
        let state = UiState {
            model: ModelStatus::Downloading {
                label: "Whisper large-v3-turbo",
                percent: 37,
            },
            ..UiState::default()
        };
        let view = present(&state);
        assert!(view.download_visible);
        assert_eq!(view.download_percent, Some(37));
        assert_eq!(
            view.message.as_deref(),
            Some("Descargando Whisper large-v3-turbo… 37 %")
        );
    }

    #[test]
    fn loading_model_is_announced_while_idle() {
        let state = UiState {
            model: ModelStatus::Loading,
            ..UiState::default()
        };
        let view = present(&state);
        assert_eq!(view.message.as_deref(), Some("Cargando modelo…"));
    }

    #[test]
    fn model_load_failure_is_visible_with_download() {
        let state = UiState {
            model: ModelStatus::Failed(UserError::ModelLoad("corrupto".into())),
            ..UiState::default()
        };
        let view = present(&state);
        assert!(
            view.error
                .as_deref()
                .unwrap_or_default()
                .contains("corrupto")
        );
        assert!(view.download_visible);
    }

    #[test]
    fn notices_are_shown_except_where_the_status_covers_them() {
        let state = UiState {
            notice: Some("Micrófono reconectado. La grabación continúa.".into()),
            ..UiState::default()
        };
        let view = present(&state);
        assert_eq!(
            view.message.as_deref(),
            Some("Micrófono reconectado. La grabación continúa.")
        );

        let state = UiState {
            dictation: DictationState::Reconnecting,
            notice: Some("Se perdió el micrófono.".into()),
            ..UiState::default()
        };
        assert!(present(&state).message.is_none());
    }

    #[test]
    fn ready_keeps_a_notice_visible() {
        let state = UiState {
            dictation: ready("hola"),
            model: ModelStatus::Ready,
            notice: Some("El historial no está disponible; el dictado no quedó guardado.".into()),
            ..UiState::default()
        };
        let view = present(&state);
        assert_eq!(
            view.message.as_deref(),
            Some("El historial no está disponible; el dictado no quedó guardado.")
        );
        assert!(view.has(Action::Copy) && !view.copy_confirmed);
    }

    #[test]
    fn settings_show_acceleration_only_when_built_with_gpu() {
        let settings = Settings::default();
        let without = settings_view(&settings, false, false, Autostart::Unsupported, &[], None);
        assert!(!without.rows.iter().any(|row| row.label == "Aceleración"));
        assert_eq!(without.rows.len(), 5);

        let with = settings_view(&settings, true, false, Autostart::Unsupported, &[], None);
        let acceleration = with
            .rows
            .iter()
            .find(|row| row.label == "Aceleración")
            .expect("fila de aceleración");
        assert_eq!(acceleration.value, "Automática");
        assert_eq!(
            acceleration
                .choices
                .iter()
                .map(|choice| choice.label.as_str())
                .collect::<Vec<_>>(),
            vec!["Automática", "CPU", "GPU"]
        );
        assert!(acceleration.choices[0].selected);
    }

    #[test]
    fn selecting_a_tab_shows_only_that_tab() {
        // S2: exactly one tab at a time; selecting the open tab keeps it open.
        let mut state = UiState::default();
        assert_eq!(state.tab, Tab::Dictation);
        state.select_tab(Tab::Settings);
        assert_eq!(state.tab, Tab::Settings);
        state.select_tab(Tab::Settings);
        assert_eq!(state.tab, Tab::Settings);
        state.select_tab(Tab::History);
        assert_eq!(state.tab, Tab::History);
        state.select_tab(Tab::Dictation);
        assert_eq!(state.tab, Tab::Dictation);
    }

    #[test]
    fn open_section_opens_the_matching_tab() {
        // S2: the tray lines open «Dictar», «Historial» and «Ajustes».
        let mut state = UiState::default();
        state.open_section(UiSection::History);
        assert_eq!(state.tab, Tab::History);
        state.open_section(UiSection::History);
        assert_eq!(state.tab, Tab::History);
        state.open_section(UiSection::Settings);
        assert_eq!(state.tab, Tab::Settings);
        state.open_section(UiSection::Transcript);
        assert_eq!(state.tab, Tab::Dictation);
    }

    #[test]
    fn settings_offer_the_language_with_spanish_selected() {
        for gpu in [false, true] {
            let view = settings_view(
                &Settings::default(),
                gpu,
                false,
                Autostart::Unsupported,
                &[],
                None,
            );
            let language = view
                .rows
                .iter()
                .find(|row| row.label == "Idioma")
                .expect("fila de idioma");
            assert_eq!(language.value, "Español");
            assert_eq!(
                language
                    .choices
                    .iter()
                    .map(|choice| (choice.label.as_str(), choice.selected))
                    .collect::<Vec<_>>(),
                vec![("Español", true), ("Inglés", false), ("Automático", false)]
            );
            assert_eq!(
                language.choices[2].value,
                SettingsValue::Language(Language::Automatic)
            );
        }
    }

    #[test]
    fn settings_default_to_off_auto_copy_and_system_microphone() {
        let view = settings_view(
            &Settings::default(),
            true,
            false,
            Autostart::Unsupported,
            &[],
            None,
        );
        let auto_copy = &view.rows[0];
        assert_eq!(auto_copy.label, "Copiar automáticamente al terminar");
        assert_eq!(auto_copy.value, "Desactivado");
        assert!(auto_copy.choices[1].selected);
        let microphone = &view.rows[1];
        assert_eq!(microphone.value, "Predeterminado del sistema");
        assert!(microphone.choices[0].selected);
        assert!(!view.microphone_missing);
    }

    #[test]
    fn settings_show_the_saved_microphone_and_flag_an_unplugged_one() {
        let devices = vec![MicrophoneInfo {
            id: "pipewire:mic-usb".into(),
            name: "Micrófono USB".into(),
            is_default: false,
        }];
        let settings = Settings {
            microphone: Some("pipewire:mic-usb".into()),
            ..Settings::default()
        };
        let view = settings_view(
            &settings,
            false,
            false,
            Autostart::Unsupported,
            &devices,
            None,
        );
        assert_eq!(view.rows[1].value, "Micrófono USB");
        assert!(view.rows[1].choices[1].selected);

        let unplugged = Settings {
            microphone: Some("pipewire:gone".into()),
            ..Settings::default()
        };
        let view = settings_view(
            &unplugged,
            false,
            false,
            Autostart::Unsupported,
            &devices,
            None,
        );
        assert!(view.microphone_missing);
        assert!(view.rows[1].value.contains("no disponible"));
    }

    #[test]
    fn an_old_dictation_can_be_viewed_and_copied_while_idle() {
        let state = UiState {
            history_editing: true,
            ..UiState::default()
        };
        let view = present(&state);
        assert!(view.transcript_visible);
        assert_eq!(view.actions, vec![Action::Grab, Action::Copy]);
        assert!(view.has(Action::Copy) && !view.copy_confirmed);
    }

    #[test]
    fn settings_offer_audio_retention_with_one_day_selected() {
        let view = settings_view(
            &Settings::default(),
            false,
            false,
            Autostart::Unsupported,
            &[],
            None,
        );
        let retention = view
            .rows
            .iter()
            .find(|row| row.label == "Conservar audios")
            .expect("fila de retención");
        assert_eq!(retention.value, "1 día");
        assert_eq!(
            retention
                .choices
                .iter()
                .map(|choice| (choice.label.as_str(), choice.selected))
                .collect::<Vec<_>>(),
            vec![
                ("1 día", true),
                ("7 días", false),
                ("30 días", false),
                ("Nunca", false)
            ]
        );
        assert_eq!(
            retention.choices[2].value,
            SettingsValue::Retention(AudioRetention::ThirtyDays)
        );
    }

    #[test]
    fn settings_show_the_space_the_manual_button_would_free() {
        let measured = settings_view(
            &Settings::default(),
            false,
            false,
            Autostart::Unsupported,
            &[],
            Some(381_000_000),
        );
        assert_eq!(measured.audio_size, "Audios: 381 MB");

        let pending = settings_view(
            &Settings::default(),
            false,
            false,
            Autostart::Unsupported,
            &[],
            None,
        );
        assert_eq!(pending.audio_size, "Audios: calculando…");
    }

    #[test]
    fn history_marks_a_missing_audio_as_sin_audio() {
        let items = vec![
            HistoryItem {
                id: 7,
                created_at: "2026-12-13T21:15:00-03:00".into(),
                duration: Duration::from_secs(125),
                audio_path: "/tmp/borrado.wav".into(),
                text: "texto conservado".into(),
                edited: false,
            },
            HistoryItem {
                id: 8,
                created_at: "2026-12-13T21:20:00-03:00".into(),
                duration: Duration::from_secs(60),
                audio_path: "/tmp/presente.wav".into(),
                text: "texto con audio".into(),
                edited: false,
            },
        ];
        let view = history_view(true, &items, |path| path.ends_with("presente.wav"));
        assert_eq!(view.rows[0].audio, "sin audio");
        assert!(view.rows[1].audio.is_empty());
    }

    #[test]
    fn history_view_lists_rows_and_shortens_previews() {
        let items = vec![HistoryItem {
            id: 7,
            created_at: "2026-12-13T21:15:00-03:00".into(),
            duration: Duration::from_secs(125),
            audio_path: "/tmp/a.wav".into(),
            text: format!("{}\nsegunda línea", "a".repeat(120)),
            edited: false,
        }];
        let view = history_view(true, &items, |_| true);
        assert!(view.visible);
        assert_eq!(view.rows.len(), 1);
        let row = &view.rows[0];
        assert_eq!(row.id, 7);
        assert_eq!(row.date, "2026-12-13 21:15");
        assert_eq!(row.duration, "02:05");
        assert_eq!(row.preview.chars().count(), 80);
        assert!(row.preview.ends_with('…'));
        assert!(row.audio.is_empty());
    }

    #[test]
    fn settings_offer_history_retention_with_never_selected() {
        let view = settings_view(
            &Settings::default(),
            false,
            false,
            Autostart::Unsupported,
            &[],
            None,
        );
        let retention = view
            .rows
            .iter()
            .find(|row| row.label == "Conservar historial")
            .expect("fila de historial");
        assert_eq!(retention.value, "Nunca");
        assert_eq!(
            retention
                .choices
                .iter()
                .map(|choice| (choice.label.as_str(), choice.selected))
                .collect::<Vec<_>>(),
            vec![
                ("1 día", false),
                ("7 días", false),
                ("30 días", false),
                ("Nunca", true)
            ]
        );
        assert_eq!(
            retention.choices[1].value,
            SettingsValue::HistoryRetention(HistoryRetention::SevenDays)
        );
    }

    /// S10: the counts the driver planned for each range of the delete modal.
    fn counts(one: usize, seven: usize, thirty: usize, everything: usize) -> HistoryCleanupCounts {
        HistoryCleanupCounts {
            older_than_1_day: one,
            older_than_7_days: seven,
            older_than_30_days: thirty,
            everything,
        }
    }

    #[test]
    fn the_delete_modal_offers_the_four_ranges_with_the_selected_one_marked() {
        // S10: the ranges read as ages, not as filters, and one is selected.
        let view = delete_modal_view(HistoryDeleteRange::MoreThanSevenDays, &counts(1, 2, 3, 4));
        assert_eq!(view.title, "Borrar historial");
        let options: Vec<(&str, HistoryDeleteRange, bool)> = view
            .ranges
            .iter()
            .map(|range| (range.label.as_str(), range.range, range.selected))
            .collect();
        assert_eq!(
            options,
            vec![
                ("más de 1 día", HistoryDeleteRange::MoreThanOneDay, false),
                ("más de 7 días", HistoryDeleteRange::MoreThanSevenDays, true),
                (
                    "más de 30 días",
                    HistoryDeleteRange::MoreThanThirtyDays,
                    false
                ),
                ("Todo", HistoryDeleteRange::Everything, false),
            ]
        );
        // S10: the confirm button names the entries the chosen range would delete.
        assert_eq!(view.count, 2);
        assert_eq!(view.confirm_label, "Borrar 2 entradas");
        assert!(view.confirm_enabled);
    }

    #[test]
    fn the_confirm_button_counts_the_entries_with_the_singular_and_the_empty_case() {
        // S10: «Borrar 1 entrada», «Borrar 3 entradas», «Nada que borrar» con 0.
        assert_eq!(delete_confirm_label(0), "Nada que borrar");
        assert_eq!(delete_confirm_label(1), "Borrar 1 entrada");
        assert_eq!(delete_confirm_label(3), "Borrar 3 entradas");
        let empty = delete_modal_view(HistoryDeleteRange::MoreThanOneDay, &counts(0, 7, 30, 100));
        assert_eq!(empty.count, 0);
        assert_eq!(empty.confirm_label, "Nada que borrar");
        assert!(
            !empty.confirm_enabled,
            "sin entradas no hay nada que confirmar"
        );
        let three = delete_modal_view(
            HistoryDeleteRange::MoreThanThirtyDays,
            &counts(0, 7, 30, 100),
        );
        assert_eq!(three.confirm_label, "Borrar 30 entradas");
        assert!(three.confirm_enabled);
    }

    #[test]
    fn only_the_confirm_click_sends_a_cleanup_and_only_when_there_is_something() {
        // S10: elegir un rango no borra nada, Cancelar tampoco, y un clic con el
        // modal cerrado tampoco.
        let counts = counts(2, 3, 0, 5);
        let open = Some(HistoryDeleteRange::MoreThanOneDay);
        for range in HistoryDeleteRange::ALL {
            let decision = delete_modal_click(open, &counts, DeleteModalClick::Range(range));
            assert_eq!(decision.open, Some(range), "el rango queda seleccionado");
            assert_eq!(decision.cleanup, None, "elegir un rango no borra nada");
        }
        let cancel = delete_modal_click(open, &counts, DeleteModalClick::Cancel);
        assert_eq!(cancel.open, None);
        assert_eq!(cancel.cleanup, None);

        let week = delete_modal_click(
            Some(HistoryDeleteRange::MoreThanSevenDays),
            &counts,
            DeleteModalClick::Confirm,
        );
        assert_eq!(week.open, None, "confirmar cierra el modal");
        assert_eq!(week.cleanup, Some(HistoryCleanup::OlderThanDays(7)));
        let all = delete_modal_click(
            Some(HistoryDeleteRange::Everything),
            &counts,
            DeleteModalClick::Confirm,
        );
        assert_eq!(all.cleanup, Some(HistoryCleanup::Everything));

        // Con 0 entradas el botón está deshabilitado: no se envía ningún comando.
        let empty = delete_modal_click(
            Some(HistoryDeleteRange::MoreThanThirtyDays),
            &counts,
            DeleteModalClick::Confirm,
        );
        assert_eq!(empty.open, None);
        assert_eq!(empty.cleanup, None);

        // Un clic con el modal cerrado no hace nada.
        let closed = delete_modal_click(None, &counts, DeleteModalClick::Confirm);
        assert_eq!(closed.open, None);
        assert_eq!(closed.cleanup, None);
    }

    #[test]
    fn the_meter_scrolls_recent_levels_newest_on_the_right() {
        // Rediseño S7: each bar is one recent reading, so loud and quiet moments
        // draw different heights instead of one silhouette scaled up and down.
        let mut state = UiState::default();
        state.push_level(0.2);
        state.push_level(0.9);
        let bars = meter_bars(&state.level_history);
        assert_eq!(bars.len(), METER_BARS);
        assert_eq!(&bars[METER_BARS - 2..], &[0.2, 0.9]);
        assert!(bars[..METER_BARS - 2].iter().all(|bar| *bar == 0.0));
        for _ in 0..100 {
            state.push_level(1.5);
        }
        assert_eq!(state.level_history.len(), METER_BARS);
        assert!(
            meter_bars(&state.level_history)
                .iter()
                .all(|bar| *bar == 1.0)
        );
    }

    #[test]
    fn an_edited_history_row_is_marked_editado() {
        // Rediseño S9.
        let item = |id, edited| HistoryItem {
            id,
            created_at: "2026-12-13T21:15:00-03:00".into(),
            duration: Duration::from_secs(5),
            audio_path: "/tmp/a.wav".into(),
            text: "texto".into(),
            edited,
        };
        let view = history_view(true, &[item(1, true), item(2, false)], |_| true);
        assert_eq!(view.rows[0].edited, "editado");
        assert_eq!(view.rows[1].edited, "");
    }

    #[test]
    fn the_modal_saves_only_a_changed_text_of_an_existing_entry() {
        // Rediseño S9 (review R3-001): Copiar, Cerrar, a tab change and a new
        // recording all save through this decision.
        let items = vec![HistoryItem {
            id: 4,
            created_at: "2026-12-13T21:15:00-03:00".into(),
            duration: Duration::from_secs(5),
            audio_path: "/tmp/a.wav".into(),
            text: "original".into(),
            edited: false,
        }];
        assert_eq!(modal_text_to_save(&items, 4, "original"), None);
        assert_eq!(
            modal_text_to_save(&items, 4, "corregido").as_deref(),
            Some("corregido")
        );
        assert_eq!(
            modal_text_to_save(&items, 5, "corregido"),
            None,
            "entrada borrada"
        );
    }

    #[test]
    fn progress_is_capped_at_one_hundred() {
        let state = UiState {
            dictation: DictationState::Transcribing { progress: 120 },
            ..UiState::default()
        };
        let view = present(&state);
        assert_eq!(view.progress, Some(100));
        assert_eq!(view.status, "Transcribiendo… 100 %");
    }

    #[test]
    fn only_the_copied_history_row_confirms_while_the_feedback_lasts() {
        // Rediseño S8: only the row that was copied shows the check.
        assert!(history_copy_confirmed(Some(7), true, 7));
        assert!(!history_copy_confirmed(Some(7), true, 8));
        assert!(!history_copy_confirmed(Some(7), false, 7));
        assert!(!history_copy_confirmed(None, true, 7));
    }

    #[test]
    fn only_the_auto_copy_row_is_a_switch() {
        // Rediseño S5.
        let view = settings_view(
            &Settings::default(),
            true,
            false,
            Autostart::Unsupported,
            &[],
            None,
        );
        let switches: Vec<&str> = view
            .rows
            .iter()
            .filter(|row| row.control == SettingsControl::Switch)
            .map(|row| row.label.as_str())
            .collect();
        assert_eq!(switches, vec!["Copiar automáticamente al terminar"]);
    }

    #[test]
    fn only_the_microphone_row_is_a_dropdown() {
        // S11: los micrófonos se eligen en una lista desplegable y el resto de
        // los ajustes siguen segmentados (o en interruptor).
        let devices = vec![MicrophoneInfo {
            id: "pipewire:mic-usb".into(),
            name: "Micrófono USB".into(),
            is_default: false,
        }];
        let view = settings_view(
            &Settings::default(),
            true,
            false,
            Autostart::Unsupported,
            &devices,
            None,
        );
        let dropdowns: Vec<&str> = view
            .rows
            .iter()
            .filter(|row| row.control == SettingsControl::Dropdown)
            .map(|row| row.label.as_str())
            .collect();
        assert_eq!(dropdowns, vec!["Micrófono"]);
        let controls: Vec<SettingsControl> = view.rows.iter().map(|row| row.control).collect();
        assert_eq!(
            controls,
            vec![
                SettingsControl::Switch,
                SettingsControl::Dropdown,
                SettingsControl::Segmented,
                SettingsControl::Segmented,
                SettingsControl::Segmented,
                SettingsControl::Segmented,
            ]
        );
        // El campo cerrado muestra el dispositivo elegido o el del sistema.
        let microphone = view
            .rows
            .iter()
            .find(|row| row.control == SettingsControl::Dropdown)
            .expect("fila del micrófono");
        assert_eq!(microphone.value, "Predeterminado del sistema");
        assert!(microphone.choices[0].selected);
    }

    #[test]
    fn a_press_on_the_microphone_field_toggles_the_list() {
        // S14: el segundo clic sobre el campo cierra la lista que abrió el primero.
        let row = 1;
        assert_eq!(dropdown_after_press(None, row, true), Some(row));
        let open = dropdown_after_press(None, row, true);
        assert_eq!(dropdown_after_press(open, row, true), None);
        // Otra pulsación sobre el campo vuelve a abrirla.
        assert_eq!(dropdown_after_press(Some(row), row, true), None);
    }

    #[test]
    fn a_press_outside_the_field_closes_the_list_and_opens_nothing() {
        // S14: el clic fuera sigue cerrando la lista, y con la lista cerrada no
        // abre nada (el fallo era que ese clic la cerraba y el clic del campo la
        // volvía a abrir).
        assert_eq!(dropdown_after_press(Some(1), 1, false), None);
        assert_eq!(dropdown_after_press(None, 1, false), None);
    }

    #[test]
    fn chips_never_name_the_acceleration_without_gpu() {
        // Rediseño S3.
        let settings = Settings {
            acceleration: Acceleration::Gpu,
            auto_copy: true,
            ..Settings::default()
        };
        assert_eq!(
            settings_chips(&settings, false),
            vec!["Idioma: Español", "Copia automática"]
        );
    }

    #[test]
    fn the_copy_feedback_shows_for_an_opened_history_entry() {
        // Rediseño S3.
        let state = UiState {
            history_editing: true,
            copied: true,
            ..UiState::default()
        };
        let view = present(&state);
        assert!(view.transcript_visible);
        assert!(
            view.copy_confirmed,
            "rediseño S8: the button shows the animated check"
        );
    }

    #[test]
    fn the_global_shortcut_row_only_appears_where_eco_registers_it() {
        // S2: Linux keeps the GNOME keybinding that runs `eco toggle-dictado`.
        let settings = Settings::default();
        let linux = settings_view(&settings, false, false, Autostart::Unsupported, &[], None);
        assert!(!linux.rows.iter().any(|row| row.label == "Atajo global"));

        let windows = settings_view(&settings, false, true, Autostart::Unsupported, &[], None);
        let row = windows
            .rows
            .iter()
            .find(|row| row.label == "Atajo global")
            .expect("fila del atajo global");
        assert_eq!(row.group, SettingsGroup::Dictation);
        assert_eq!(row.value, "Ctrl+Alt+Espacio");
        assert_eq!(row.control, SettingsControl::Segmented);
        assert_eq!(
            row.choices
                .iter()
                .map(|choice| choice.label.as_str())
                .collect::<Vec<_>>(),
            vec![
                "Ctrl+Alt+Espacio",
                "Ctrl+Shift+Espacio",
                "Ctrl+Alt+D",
                "Win+Alt+Espacio"
            ]
        );
        assert_eq!(
            row.choices[0].value,
            SettingsValue::Hotkey("ctrl+alt+space".into())
        );
        assert!(row.choices[0].selected);
    }

    #[test]
    fn the_global_shortcut_row_selects_the_stored_combination() {
        let settings = Settings {
            hotkey: "ctrl+alt+d".into(),
            ..Settings::default()
        };
        let view = settings_view(&settings, false, true, Autostart::Unsupported, &[], None);
        let row = view
            .rows
            .iter()
            .find(|row| row.label == "Atajo global")
            .expect("fila del atajo global");
        assert_eq!(row.value, "Ctrl+Alt+D");
        let selected: Vec<&SettingsChoice> = row
            .choices
            .iter()
            .filter(|choice| choice.selected)
            .collect();
        assert_eq!(selected.len(), 1);
        assert_eq!(
            selected[0].value,
            SettingsValue::Hotkey("ctrl+alt+d".into())
        );
    }

    #[test]
    fn an_unreadable_shortcut_falls_back_to_the_default_in_the_row() {
        // S2: a hand-edited settings.json never leaves the row empty.
        let settings = Settings {
            hotkey: "ctrl+alt+ñ".into(),
            ..Settings::default()
        };
        let view = settings_view(&settings, false, true, Autostart::Unsupported, &[], None);
        let row = view
            .rows
            .iter()
            .find(|row| row.label == "Atajo global")
            .expect("fila del atajo global");
        assert_eq!(row.value, "Ctrl+Alt+Espacio");
        assert!(row.choices[0].selected);
    }

    #[test]
    fn the_start_with_windows_row_only_appears_where_windows_starts_eco() {
        // S11: the Run value exists only on Windows, so Linux keeps this panel.
        let settings = Settings::default();
        let linux = settings_view(&settings, false, false, Autostart::Unsupported, &[], None);
        assert!(
            !linux
                .rows
                .iter()
                .any(|row| row.label == "Iniciar con Windows")
        );

        let on = settings_view(
            &settings,
            false,
            false,
            Autostart::Available {
                enabled: true,
                stale: false,
            },
            &[],
            None,
        );
        let row = on
            .rows
            .iter()
            .find(|row| row.label == "Iniciar con Windows")
            .expect("fila de Iniciar con Windows");
        assert_eq!(row.group, SettingsGroup::Dictation);
        assert_eq!(row.value, "Activado");
        assert_eq!(row.control, SettingsControl::Switch);
        assert!(row.enabled);
        assert_eq!(
            row.choices
                .iter()
                .map(|choice| choice.label.as_str())
                .collect::<Vec<_>>(),
            vec!["Sí", "No"]
        );
        assert_eq!(row.choices[0].value, SettingsValue::Autostart(true));
        assert_eq!(row.choices[1].value, SettingsValue::Autostart(false));
        assert!(row.choices[0].selected);
        assert!(on.autostart_notice.is_none());
    }

    #[test]
    fn the_start_with_windows_row_follows_the_registry_not_the_settings() {
        // S11: the registry is the source of truth, so a value that is already
        // gone shows the switch off.
        let view = settings_view(
            &Settings::default(),
            false,
            false,
            Autostart::Available {
                enabled: false,
                stale: false,
            },
            &[],
            None,
        );
        let row = view
            .rows
            .iter()
            .find(|row| row.label == "Iniciar con Windows")
            .expect("fila de Iniciar con Windows");
        assert_eq!(row.value, "Desactivado");
        let selected: Vec<&SettingsChoice> = row
            .choices
            .iter()
            .filter(|choice| choice.selected)
            .collect();
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].value, SettingsValue::Autostart(false));
    }

    #[test]
    fn the_start_with_windows_row_is_disabled_without_the_window_executable() {
        // S11: nothing to start at sign-in, so the switch is disabled and the
        // page says why instead of writing a Run value Windows cannot start.
        let view = settings_view(
            &Settings::default(),
            false,
            false,
            Autostart::MissingExecutable { enabled: false },
            &[],
            None,
        );
        let row = view
            .rows
            .iter()
            .find(|row| row.label == "Iniciar con Windows")
            .expect("fila de Iniciar con Windows");
        assert!(!row.enabled);
        assert_eq!(row.value, "No disponible");
        assert!(row.choices.iter().all(|choice| !choice.selected));
        assert_eq!(
            view.autostart_notice.as_deref(),
            Some(
                "No se encontró «eco-gui.exe» junto a Eco, así que «Iniciar con Windows» no está disponible."
            )
        );
    }

    #[test]
    fn a_run_value_for_another_folder_shows_on_and_asks_to_flip_it() {
        // R4-004: the switch shows what Windows would run — on — and the page
        // explains that the entry points somewhere else.
        let view = settings_view(
            &Settings::default(),
            false,
            false,
            Autostart::Available {
                enabled: true,
                stale: true,
            },
            &[],
            None,
        );
        let row = view
            .rows
            .iter()
            .find(|row| row.label == "Iniciar con Windows")
            .expect("fila de Iniciar con Windows");
        assert_eq!(row.value, "Activado");
        assert!(row.enabled, "la fila sigue usable para apagarla");
        assert!(row.choices[0].selected);
        assert_eq!(view.autostart_notice.as_deref(), Some(STALE_NOTICE));
    }

    #[test]
    fn a_leftover_run_value_can_be_turned_off_without_the_window_executable() {
        // R3-autostart-stale-run: the row is enabled, so «No» reaches the
        // registry and deletes the value Eco left behind.
        let view = settings_view(
            &Settings::default(),
            false,
            false,
            Autostart::MissingExecutable { enabled: true },
            &[],
            None,
        );
        let row = view
            .rows
            .iter()
            .find(|row| row.label == "Iniciar con Windows")
            .expect("fila de Iniciar con Windows");
        assert!(row.enabled, "la fila permite apagar la entrada que quedó");
        assert_eq!(row.value, "Activado");
        assert!(
            !row.choices[0].selected,
            "«Sí» no está disponible sin el .exe"
        );
        assert!(row.choices[1].selected);
        assert_eq!(row.choices[1].value, SettingsValue::Autostart(false));
        assert_eq!(
            view.autostart_notice.as_deref(),
            Some(MISSING_STORED_NOTICE)
        );
    }

    #[test]
    fn copy_is_offered_exactly_when_the_transcript_card_is_shown() {
        // Rediseño S3: «Copiar» lives in the transcript card.
        for dictation in [
            DictationState::Idle,
            DictationState::Recording,
            DictationState::Transcribing { progress: 50 },
            ready("hola"),
        ] {
            let view = present(&UiState {
                dictation,
                ..UiState::default()
            });
            assert_eq!(view.has(Action::Copy), view.transcript_visible);
        }
    }
}
