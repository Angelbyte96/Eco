//! Turns the driver state into exactly what the window shows.
//!
//! This layer has no GPUI types: all labels, buttons, timer and progress text
//! are computed here and unit-tested without opening a window (S7/S8/S14).

use std::time::Duration;

use eco_core::{DictationState, ModelStatus, UserError};

/// A button the user can press.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Grab,
    Stop,
    ShowTranscript,
    HideTranscript,
    Copy,
    Retry,
    Dismiss,
    DownloadModels,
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
    pub level: Option<f32>,
    pub progress: Option<u8>,
    pub message: Option<String>,
    pub error: Option<String>,
    pub actions: Vec<Action>,
    pub transcript_visible: bool,
    pub download_visible: bool,
    pub download_percent: Option<u8>,
}

impl Presentation {
    pub fn has(&self, action: Action) -> bool {
        self.actions.contains(&action)
    }
}

/// State accumulated from driver events.
#[derive(Debug, Clone, PartialEq)]
pub struct UiState {
    pub dictation: DictationState,
    pub model: ModelStatus,
    pub elapsed: Duration,
    pub level: f32,
    pub notice: Option<String>,
    pub transcript_open: bool,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            dictation: DictationState::Idle,
            model: ModelStatus::Checking,
            elapsed: Duration::ZERO,
            level: 0.0,
            notice: None,
            transcript_open: false,
        }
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
        state.transcript_open && matches!(state.dictation, DictationState::Ready { .. });
    let mut presentation = Presentation {
        tone: Tone::Idle,
        status: String::from("Listo"),
        timer: None,
        level: None,
        progress: None,
        message: None,
        error: None,
        actions: vec![Action::Grab],
        transcript_visible,
        download_visible: false,
        download_percent: None,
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
            presentation.tone = Tone::Ready;
            presentation.status = "Listo ✓".into();
            presentation.actions = vec![Action::Grab];
            if transcript_visible {
                presentation.actions.push(Action::HideTranscript);
            } else {
                presentation.actions.push(Action::ShowTranscript);
            }
            presentation.actions.push(Action::Copy);
            if state.notice.is_some() {
                // The result is what matters; stale notices are dropped.
                presentation.message = None;
            }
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

    presentation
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
        assert_eq!(view.status, "Listo ✓");
        assert_eq!(
            view.actions,
            vec![Action::Grab, Action::ShowTranscript, Action::Copy]
        );
        assert!(!view.transcript_visible);
    }

    #[test]
    fn open_transcript_swaps_the_toggle_action() {
        let state = UiState {
            dictation: ready("hola"),
            model: ModelStatus::Ready,
            transcript_open: true,
            ..UiState::default()
        };
        let view = present(&state);
        assert!(view.transcript_visible);
        assert_eq!(
            view.actions,
            vec![Action::Grab, Action::HideTranscript, Action::Copy]
        );
    }

    #[test]
    fn transcript_is_hidden_after_a_new_dictation_starts() {
        let state = UiState {
            dictation: DictationState::Recording,
            transcript_open: true,
            ..UiState::default()
        };
        let view = present(&state);
        assert!(!view.transcript_visible);
        assert!(!view.has(Action::ShowTranscript));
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
    fn progress_is_capped_at_one_hundred() {
        let state = UiState {
            dictation: DictationState::Transcribing { progress: 120 },
            ..UiState::default()
        };
        let view = present(&state);
        assert_eq!(view.progress, Some(100));
        assert_eq!(view.status, "Transcribiendo… 100 %");
    }
}
