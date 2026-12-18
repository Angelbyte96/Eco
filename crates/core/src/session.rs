//! Dictation session state machine.
//!
//! Pure and synchronous: it never touches audio or threads. The driver feeds
//! it [`Input`]s and executes the returned [`Effect`]s. Recording only starts
//! and stops on [`Input::Toggle`]; silence never stops it.

use crate::error::UserError;

/// What the dictation card shows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum DictationState {
    #[default]
    Idle,
    /// Red dot, timer, live level meter, "Detener" button.
    Recording,
    /// The device was lost; the WAV stays open and recording resumes when it returns.
    Reconnecting,
    /// Audio is saved; waiting for the background model load ("Cargando modelo…").
    WaitingForModel,
    /// Transcription running on a worker thread.
    Transcribing {
        progress: u8,
    },
    /// Text available: "Ver transcripción" and "Copiar".
    Ready {
        text: String,
    },
    Error {
        error: UserError,
        can_retry: bool,
    },
}

/// Events coming from the user, the audio pipeline or the transcriber.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    /// Shortcut, IPC `toggle-dictado` or the main button.
    Toggle,
    DeviceLost,
    DeviceRecovered,
    ModelLoaded,
    Progress(u8),
    TranscriptionFinished(String),
    /// A failure; `audio_saved` tells whether a recording exists to retry with.
    Failed {
        error: UserError,
        audio_saved: bool,
    },
    /// Close the result or the error and go back to idle.
    Dismiss,
    /// Retry transcribing the last saved recording.
    Retry,
}

/// Work the driver must perform after a transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    StartRecording,
    StopRecording,
    StartTranscription,
    /// Make sure the model is being loaded (no-op if already loading).
    EnsureModelLoading,
    /// Show a notice without changing state.
    Notify(Notice),
    /// Transcription finished: notify, store in history, optionally auto-copy.
    TranscriptionReady,
}

/// Transient messages for the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    DeviceLost,
    DeviceRecovered,
    /// A toggle arrived while a transcription is still in progress.
    Busy,
}

impl Notice {
    pub fn message(self) -> &'static str {
        match self {
            Notice::DeviceLost => "Se perdió el micrófono. Reconectando… lo grabado está a salvo.",
            Notice::DeviceRecovered => "Micrófono reconectado. La grabación continúa.",
            Notice::Busy => "Todavía transcribiendo…",
        }
    }
}

/// The dictation session.
#[derive(Debug, Default)]
pub struct Session {
    state: DictationState,
    model_loaded: bool,
}

impl Session {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn state(&self) -> &DictationState {
        &self.state
    }

    pub fn model_loaded(&self) -> bool {
        self.model_loaded
    }

    /// Applies an input and returns the effects to execute, in order.
    pub fn handle(&mut self, input: Input) -> Vec<Effect> {
        use DictationState as S;
        match (&self.state, input) {
            (S::Idle | S::Ready { .. } | S::Error { .. }, Input::Toggle) => {
                self.state = S::Recording;
                vec![Effect::StartRecording]
            }
            (S::Recording | S::Reconnecting, Input::Toggle) => {
                let mut effects = vec![Effect::StopRecording];
                effects.extend(self.begin_transcription());
                effects
            }
            (S::WaitingForModel | S::Transcribing { .. }, Input::Toggle) => {
                vec![Effect::Notify(Notice::Busy)]
            }

            (S::Recording, Input::DeviceLost) => {
                self.state = S::Reconnecting;
                vec![Effect::Notify(Notice::DeviceLost)]
            }
            (S::Reconnecting, Input::DeviceRecovered) => {
                self.state = S::Recording;
                vec![Effect::Notify(Notice::DeviceRecovered)]
            }

            (state, Input::ModelLoaded) => {
                self.model_loaded = true;
                if matches!(state, S::WaitingForModel) {
                    self.state = S::Transcribing { progress: 0 };
                    vec![Effect::StartTranscription]
                } else {
                    Vec::new()
                }
            }

            (S::Transcribing { progress }, Input::Progress(p)) => {
                let progress = (*progress).max(p.min(100));
                self.state = S::Transcribing { progress };
                Vec::new()
            }
            (S::Transcribing { .. }, Input::TranscriptionFinished(text)) => {
                self.state = S::Ready { text };
                vec![Effect::TranscriptionReady]
            }

            (state, Input::Failed { error, audio_saved }) => {
                let (can_retry, effects) = match state {
                    S::Recording | S::Reconnecting => (audio_saved, vec![Effect::StopRecording]),
                    S::WaitingForModel | S::Transcribing { .. } => (true, Vec::new()),
                    S::Idle | S::Ready { .. } | S::Error { .. } => (false, Vec::new()),
                };
                if matches!(error, UserError::ModelMissing) {
                    self.model_loaded = false;
                }
                self.state = S::Error { error, can_retry };
                effects
            }

            (S::Ready { .. } | S::Error { .. }, Input::Dismiss) => {
                self.state = S::Idle;
                Vec::new()
            }
            (
                S::Error {
                    can_retry: true, ..
                },
                Input::Retry,
            ) => self.begin_transcription(),

            // Everything else is stale or irrelevant for the current state.
            _ => Vec::new(),
        }
    }

    fn begin_transcription(&mut self) -> Vec<Effect> {
        if self.model_loaded {
            self.state = DictationState::Transcribing { progress: 0 };
            vec![Effect::StartTranscription]
        } else {
            self.state = DictationState::WaitingForModel;
            vec![Effect::EnsureModelLoading]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use DictationState as S;

    fn recording() -> Session {
        let mut s = Session::new();
        assert_eq!(s.handle(Input::Toggle), vec![Effect::StartRecording]);
        s
    }

    fn loaded_recording() -> Session {
        let mut s = recording();
        s.handle(Input::ModelLoaded);
        s
    }

    #[test]
    fn starts_idle_without_model() {
        let s = Session::new();
        assert_eq!(s.state(), &S::Idle);
        assert!(!s.model_loaded());
    }

    #[test]
    fn toggle_starts_recording() {
        assert_eq!(recording().state(), &S::Recording);
    }

    #[test]
    fn only_toggle_stops_recording() {
        // No input other than Toggle (or a failure) ends the recording:
        // there is no silence-driven stop.
        let mut s = loaded_recording();
        for input in [
            Input::Progress(50),
            Input::Dismiss,
            Input::Retry,
            Input::DeviceRecovered,
        ] {
            assert_eq!(s.handle(input), Vec::new());
            assert_eq!(s.state(), &S::Recording);
        }
    }

    #[test]
    fn toggle_with_model_goes_straight_to_transcribing() {
        let mut s = loaded_recording();
        assert_eq!(
            s.handle(Input::Toggle),
            vec![Effect::StopRecording, Effect::StartTranscription]
        );
        assert_eq!(s.state(), &S::Transcribing { progress: 0 });
    }

    #[test]
    fn toggle_without_model_waits_then_transcribes() {
        let mut s = recording();
        assert_eq!(
            s.handle(Input::Toggle),
            vec![Effect::StopRecording, Effect::EnsureModelLoading]
        );
        assert_eq!(s.state(), &S::WaitingForModel);
        assert_eq!(
            s.handle(Input::ModelLoaded),
            vec![Effect::StartTranscription]
        );
        assert_eq!(s.state(), &S::Transcribing { progress: 0 });
    }

    #[test]
    fn model_loaded_while_idle_only_sets_flag() {
        let mut s = Session::new();
        assert_eq!(s.handle(Input::ModelLoaded), Vec::new());
        assert_eq!(s.state(), &S::Idle);
        assert!(s.model_loaded());
    }

    #[test]
    fn device_loss_and_recovery_keep_session() {
        let mut s = recording();
        assert_eq!(
            s.handle(Input::DeviceLost),
            vec![Effect::Notify(Notice::DeviceLost)]
        );
        assert_eq!(s.state(), &S::Reconnecting);
        assert_eq!(
            s.handle(Input::DeviceRecovered),
            vec![Effect::Notify(Notice::DeviceRecovered)]
        );
        assert_eq!(s.state(), &S::Recording);
    }

    #[test]
    fn toggle_while_reconnecting_stops_and_transcribes() {
        let mut s = loaded_recording();
        s.handle(Input::DeviceLost);
        assert_eq!(
            s.handle(Input::Toggle),
            vec![Effect::StopRecording, Effect::StartTranscription]
        );
    }

    #[test]
    fn progress_is_monotonic_and_capped() {
        let mut s = loaded_recording();
        s.handle(Input::Toggle);
        s.handle(Input::Progress(40));
        s.handle(Input::Progress(10));
        assert_eq!(s.state(), &S::Transcribing { progress: 40 });
        s.handle(Input::Progress(250));
        assert_eq!(s.state(), &S::Transcribing { progress: 100 });
    }

    #[test]
    fn toggle_while_transcribing_is_busy_notice() {
        let mut s = loaded_recording();
        s.handle(Input::Toggle);
        assert_eq!(s.handle(Input::Toggle), vec![Effect::Notify(Notice::Busy)]);
        assert_eq!(s.state(), &S::Transcribing { progress: 0 });
    }

    #[test]
    fn finished_transcription_is_ready() {
        let mut s = loaded_recording();
        s.handle(Input::Toggle);
        assert_eq!(
            s.handle(Input::TranscriptionFinished("hola".into())),
            vec![Effect::TranscriptionReady]
        );
        assert_eq!(
            s.state(),
            &S::Ready {
                text: "hola".into()
            }
        );
    }

    #[test]
    fn toggle_from_ready_starts_new_recording() {
        let mut s = loaded_recording();
        s.handle(Input::Toggle);
        s.handle(Input::TranscriptionFinished("hola".into()));
        assert_eq!(s.handle(Input::Toggle), vec![Effect::StartRecording]);
        assert_eq!(s.state(), &S::Recording);
    }

    #[test]
    fn disk_full_while_recording_stops_and_allows_retry() {
        let mut s = recording();
        let effects = s.handle(Input::Failed {
            error: UserError::DiskFull,
            audio_saved: true,
        });
        assert_eq!(effects, vec![Effect::StopRecording]);
        assert_eq!(
            s.state(),
            &S::Error {
                error: UserError::DiskFull,
                can_retry: true
            }
        );
    }

    #[test]
    fn missing_microphone_at_start_cannot_retry() {
        let mut s = recording();
        s.handle(Input::Failed {
            error: UserError::NoMicrophone,
            audio_saved: false,
        });
        assert_eq!(
            s.state(),
            &S::Error {
                error: UserError::NoMicrophone,
                can_retry: false
            }
        );
        assert_eq!(s.handle(Input::Retry), Vec::new());
        assert_eq!(s.handle(Input::Dismiss), Vec::new());
        assert_eq!(s.state(), &S::Idle);
    }

    #[test]
    fn transcription_failure_can_retry() {
        let mut s = loaded_recording();
        s.handle(Input::Toggle);
        s.handle(Input::Failed {
            error: UserError::Transcription("x".into()),
            audio_saved: true,
        });
        assert_eq!(s.handle(Input::Retry), vec![Effect::StartTranscription]);
        assert_eq!(s.state(), &S::Transcribing { progress: 0 });
    }

    #[test]
    fn missing_model_clears_flag_and_retry_reloads() {
        let mut s = loaded_recording();
        s.handle(Input::Toggle);
        s.handle(Input::Failed {
            error: UserError::ModelMissing,
            audio_saved: true,
        });
        assert!(!s.model_loaded());
        assert_eq!(s.handle(Input::Retry), vec![Effect::EnsureModelLoading]);
        assert_eq!(s.state(), &S::WaitingForModel);
    }

    #[test]
    fn stale_inputs_are_ignored() {
        let mut s = Session::new();
        for input in [
            Input::DeviceLost,
            Input::DeviceRecovered,
            Input::Progress(5),
            Input::TranscriptionFinished("x".into()),
            Input::Dismiss,
            Input::Retry,
        ] {
            assert_eq!(s.handle(input), Vec::new());
            assert_eq!(s.state(), &S::Idle);
        }
    }
}
