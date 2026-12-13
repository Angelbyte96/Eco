//! The three application modes. Phase 1 implements only [`Mode::Dictado`].

/// Operating mode of the application.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// Microphone dictation: record, transcribe in Spanish, copy.
    #[default]
    Dictado,
    /// Planned: record system audio and microphone on separate tracks
    /// (PipeWire monitor on Linux, WASAPI loopback on Windows), with mute.
    /// Will reuse `eco_capture::AudioSource` with a system-audio source.
    Entorno,
    /// Planned: transcribe existing audio or video files.
    Convertir,
}

impl Mode {
    /// Whether the mode is implemented in this build.
    pub fn is_available(self) -> bool {
        matches!(self, Mode::Dictado)
    }

    /// Spanish label shown in the UI.
    pub fn label(self) -> &'static str {
        match self {
            Mode::Dictado => "Dictado",
            Mode::Entorno => "Entorno",
            Mode::Convertir => "Convertir",
        }
    }
}
