//! Whisper wrapper: Spanish, fixed language, VAD-filtered input.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use eco_dsp::WHISPER_SAMPLE_RATE;
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

use crate::TranscribeError;
use crate::vad::{FilterConfig, SileroVad, filter_speech};

/// Language Whisper is forced to use.
pub const LANGUAGE: &str = "es";

/// Biases Whisper towards Spanish punctuation and capitalization.
const INITIAL_PROMPT: &str = "Hola, ¿cómo estás? Esto es un dictado en español, con puntuación correcta.";

/// Where the transcription currently is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    /// Running VAD over the whole recording.
    DetectingSpeech,
    /// Whisper progress over the speech-only audio, 0–100.
    Transcribing(u8),
}

/// Result of transcribing one recording.
#[derive(Debug, Clone, PartialEq)]
pub struct Transcript {
    pub text: String,
    /// Length of the original recording.
    pub audio: Duration,
    /// Length of the speech kept after VAD.
    pub speech: Duration,
    /// Wall-clock time spent transcribing.
    pub elapsed: Duration,
}

/// Cooperative cancellation shared with a running transcription.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// Hardware the model runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Cpu,
    /// Only available when built with the `cuda` feature.
    Gpu,
}

impl Backend {
    /// GPU when compiled with CUDA support, CPU otherwise.
    pub fn preferred() -> Self {
        if cfg!(feature = "cuda") { Self::Gpu } else { Self::Cpu }
    }
}

/// Loaded Whisper and VAD models. Loading takes seconds, so create it once
/// in the background and reuse it for every dictation.
pub struct Transcriber {
    whisper: WhisperContext,
    vad: SileroVad,
    n_threads: i32,
    filter: FilterConfig,
}

impl Transcriber {
    pub fn load(whisper_model: &Path, vad_model: &Path, backend: Backend) -> Result<Self, TranscribeError> {
        for model in [whisper_model, vad_model] {
            if !model.is_file() {
                return Err(TranscribeError::ModelMissing(model.to_path_buf()));
            }
        }
        crate::install_logging();
        let n_threads = default_threads();
        let path = whisper_model
            .to_str()
            .filter(|p| !p.contains('\0'))
            .ok_or_else(|| TranscribeError::ModelLoad(format!("ruta inválida: {}", whisper_model.display())))?;
        let mut params = WhisperContextParameters::default();
        params.use_gpu(backend == Backend::Gpu);
        params.flash_attn(backend == Backend::Gpu);
        let started = Instant::now();
        let whisper = WhisperContext::new_with_params(path, params)
            .map_err(|e| TranscribeError::ModelLoad(format!("Whisper ({}): {e}", whisper_model.display())))?;
        let vad = SileroVad::load(vad_model, n_threads)?;
        tracing::info!(?backend, elapsed = ?started.elapsed(), "modelos cargados");
        Ok(Self {
            whisper,
            vad,
            n_threads,
            filter: FilterConfig::default(),
        })
    }

    /// Transcribes 16 kHz mono audio.
    pub fn transcribe(
        &mut self,
        samples: &[f32],
        cancel: &CancelToken,
        mut on_progress: impl FnMut(Progress) + Send + 'static,
    ) -> Result<Transcript, TranscribeError> {
        let started = Instant::now();
        let audio = samples_to_duration(samples.len());

        on_progress(Progress::DetectingSpeech);
        let segments = self.vad.detect(samples)?;
        let speech = filter_speech(samples, &segments, WHISPER_SAMPLE_RATE, &self.filter);
        tracing::info!(
            segments = segments.len(),
            audio_s = audio.as_secs_f32(),
            speech_s = samples_to_duration(speech.len()).as_secs_f32(),
            "VAD aplicado"
        );
        if cancel.is_cancelled() {
            return Err(TranscribeError::Cancelled);
        }
        if speech.is_empty() {
            on_progress(Progress::Transcribing(100));
            return Ok(Transcript {
                text: String::new(),
                audio,
                speech: Duration::ZERO,
                elapsed: started.elapsed(),
            });
        }

        let mut state = self
            .whisper
            .create_state()
            .map_err(|e| TranscribeError::Whisper(e.to_string()))?;
        let mut params = FullParams::new(SamplingStrategy::BeamSearch {
            beam_size: 5,
            patience: -1.0,
        });
        params.set_language(Some(LANGUAGE));
        params.set_n_threads(self.n_threads);
        params.set_initial_prompt(INITIAL_PROMPT);
        params.set_suppress_nst(true);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_special(false);
        params.set_print_timestamps(false);
        let cancel_flag = cancel.clone();
        params.set_abort_callback_safe(move || cancel_flag.is_cancelled());
        params.set_progress_callback_safe(move |p: i32| {
            on_progress(Progress::Transcribing(p.clamp(0, 100) as u8));
        });

        let result = state.full(params, &speech);
        if cancel.is_cancelled() {
            return Err(TranscribeError::Cancelled);
        }
        result.map_err(|e| TranscribeError::Whisper(e.to_string()))?;

        let mut parts = Vec::new();
        for segment in state.as_iter() {
            let text = segment
                .to_str_lossy()
                .map_err(|e| TranscribeError::Whisper(e.to_string()))?;
            parts.push(text.trim().to_owned());
        }
        Ok(Transcript {
            text: join_segments(&parts),
            audio,
            speech: samples_to_duration(speech.len()),
            elapsed: started.elapsed(),
        })
    }
}

fn samples_to_duration(samples: usize) -> Duration {
    Duration::from_secs_f64(samples as f64 / f64::from(WHISPER_SAMPLE_RATE))
}

fn default_threads() -> i32 {
    let cores = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
    i32::try_from(cores.min(8)).unwrap_or(4)
}

/// Joins segment texts with single spaces, skipping empty ones.
pub fn join_segments(parts: &[String]) -> String {
    parts
        .iter()
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_skips_blank_segments() {
        let parts = vec![" Hola,".into(), "".into(), "  ".into(), "¿qué tal? ".into()];
        assert_eq!(join_segments(&parts), "Hola, ¿qué tal?");
    }

    #[test]
    fn cancel_token_is_shared() {
        let token = CancelToken::default();
        let clone = token.clone();
        assert!(!clone.is_cancelled());
        token.cancel();
        assert!(clone.is_cancelled());
    }
}
