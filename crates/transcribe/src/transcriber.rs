//! Whisper wrapper: chosen or auto-detected language, VAD-filtered input.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use eco_dsp::WHISPER_SAMPLE_RATE;
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

use crate::TranscribeError;
use crate::vad::{
    FilterConfig, SileroVad, extract_speech, extracted_len, group_spans, seconds_to_samples,
    speech_spans,
};

/// Longest audio handed to a single Whisper call, in seconds.
///
/// Whisper works in 30 s windows and, inside one call, feeds the text of the
/// previous window back as a prompt. Over a long dictation that carried prompt
/// made the model loop on the last sentence ("... a detener la grabación" five
/// times in a 2 min 18 s dictation). The speech is decoded in independent
/// chunks instead: every chunk fits a single window and gets a fresh decoder
/// state, which also bounds the cost of one call.
pub const CHUNK_SECONDS: f32 = 25.0;

/// Prompt that biases Whisper towards correct punctuation and capitalization
/// in the chosen language. Every prompt names "Eco" so the app's name is not
/// written as "Echo".
fn initial_prompt(language: Option<&str>) -> &'static str {
    match language {
        Some("es") => {
            "Hola, ¿cómo estás? Esto es un dictado en Eco, en español, con puntuación correcta."
        }
        Some("en") => {
            "Hello, how are you? This is a dictation in Eco, in English, with correct punctuation."
        }
        _ => "Eco: dictado, dictation.",
    }
}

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

/// Whether this build can run Whisper on a GPU.
pub const GPU_BUILT: bool = cfg!(any(feature = "cuda", feature = "vulkan"));

/// Hardware the model runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Cpu,
    /// Only available when built with the `cuda` or `vulkan` feature.
    Gpu,
}

impl Backend {
    /// GPU when compiled with GPU support, CPU otherwise.
    pub fn preferred() -> Self {
        if GPU_BUILT { Self::Gpu } else { Self::Cpu }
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
    pub fn load(
        whisper_model: &Path,
        vad_model: &Path,
        backend: Backend,
    ) -> Result<Self, TranscribeError> {
        for model in [whisper_model, vad_model] {
            if !model.is_file() {
                return Err(TranscribeError::ModelMissing(model.to_path_buf()));
            }
        }
        crate::install_logging();
        if backend == Backend::Gpu {
            check_gpu()?;
        }
        let n_threads = default_threads();
        let path = whisper_model
            .to_str()
            .filter(|p| !p.contains('\0'))
            .ok_or_else(|| {
                TranscribeError::ModelLoad(format!("ruta inválida: {}", whisper_model.display()))
            })?;
        let mut params = WhisperContextParameters::default();
        params.use_gpu(backend == Backend::Gpu);
        params.flash_attn(backend == Backend::Gpu);
        let started = Instant::now();
        let whisper = WhisperContext::new_with_params(path, params).map_err(|e| {
            TranscribeError::ModelLoad(format!("Whisper ({}): {e}", whisper_model.display()))
        })?;
        let vad = SileroVad::load(vad_model, n_threads)?;
        tracing::info!(?backend, elapsed = ?started.elapsed(), "modelos cargados");
        Ok(Self {
            whisper,
            vad,
            n_threads,
            filter: FilterConfig::default(),
        })
    }

    /// Transcribes 16 kHz mono audio. `language` is a Whisper code such as
    /// `"es"`, or `None` to detect the language of every chunk.
    pub fn transcribe(
        &mut self,
        samples: &[f32],
        language: Option<&str>,
        cancel: &CancelToken,
        mut on_progress: impl FnMut(Progress) + Send + 'static,
    ) -> Result<Transcript, TranscribeError> {
        let started = Instant::now();
        let audio = samples_to_duration(samples.len());

        on_progress(Progress::DetectingSpeech);
        let segments = self.vad.detect(samples)?;
        let joiner = seconds_to_samples(self.filter.joiner_seconds, WHISPER_SAMPLE_RATE);
        let spans = speech_spans(samples.len(), &segments, WHISPER_SAMPLE_RATE, &self.filter);
        let chunks = group_spans(
            &spans,
            seconds_to_samples(CHUNK_SECONDS, WHISPER_SAMPLE_RATE),
            joiner,
        );
        let speech: usize = chunks
            .iter()
            .map(|chunk| extracted_len(chunk, joiner))
            .sum();
        tracing::info!(
            segments = segments.len(),
            chunks = chunks.len(),
            audio_s = audio.as_secs_f32(),
            speech_s = samples_to_duration(speech).as_secs_f32(),
            "VAD aplicado"
        );
        if cancel.is_cancelled() {
            return Err(TranscribeError::Cancelled);
        }
        if speech == 0 {
            on_progress(Progress::Transcribing(100));
            return Ok(Transcript {
                text: String::new(),
                audio,
                speech: Duration::ZERO,
                elapsed: started.elapsed(),
            });
        }

        let reporter = Reporter {
            on_progress: Rc::new(RefCell::new(on_progress)),
            chunks: chunks.len(),
        };
        let mut parts = Vec::new();
        for (index, chunk) in chunks.iter().enumerate() {
            if cancel.is_cancelled() {
                return Err(TranscribeError::Cancelled);
            }
            let chunk_audio = extract_speech(samples, chunk, joiner);
            // A fresh state per chunk: whisper.cpp never sees a previous
            // window's text, which is what it echoed back.
            let mut state = self
                .whisper
                .create_state()
                .map_err(|e| TranscribeError::Whisper(e.to_string()))?;
            let params = self.chunk_params(index, language, &reporter);
            state
                .full(params, &chunk_audio)
                .map_err(|e| TranscribeError::Whisper(e.to_string()))?;
            if cancel.is_cancelled() {
                return Err(TranscribeError::Cancelled);
            }
            for segment in state.as_iter() {
                let text = segment
                    .to_str_lossy()
                    .map_err(|e| TranscribeError::Whisper(e.to_string()))?;
                tracing::debug!(chunk = index + 1, text = %text.trim(), "segmento");
                parts.push(text.trim().to_owned());
            }
        }
        Ok(Transcript {
            text: join_segments(&parts),
            audio,
            speech: samples_to_duration(speech),
            elapsed: started.elapsed(),
        })
    }

    /// Parameters for one chunk: the same model knobs every time, with progress
    /// reported for the whole recording.
    ///
    /// No abort callback: `whisper-rs`'s `set_abort_callback_safe` hands its
    /// trampoline a boxed closure where it expects the closure itself, so
    /// whisper.cpp read garbage and stopped at random with "failed to encode"
    /// (error -6). Cancellation is checked between chunks instead, and
    /// [`CHUNK_SECONDS`] bounds how long one chunk can take.
    fn chunk_params<'a>(
        &self,
        index: usize,
        language: Option<&'a str>,
        reporter: &Reporter,
    ) -> FullParams<'a, '_> {
        let mut params = FullParams::new(SamplingStrategy::BeamSearch {
            beam_size: 5,
            patience: -1.0,
        });
        // `None` makes whisper.cpp detect the language ("auto").
        params.set_language(Some(language.unwrap_or("auto")));
        params.set_n_threads(self.n_threads);
        params.set_initial_prompt(initial_prompt(language));
        params.set_suppress_nst(true);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_special(false);
        params.set_print_timestamps(false);
        let progress_reporter = reporter.clone();
        params.set_progress_callback_safe(move |p: i32| progress_reporter.report(index, p));
        params
    }
}

/// Maps whisper's per-chunk progress onto the whole recording.
#[derive(Clone)]
struct Reporter {
    on_progress: Rc<RefCell<dyn FnMut(Progress)>>,
    chunks: usize,
}

impl Reporter {
    fn report(&self, index: usize, percent: i32) {
        let overall = overall_percent(index, percent, self.chunks);
        (self.on_progress.borrow_mut())(Progress::Transcribing(overall));
    }
}

/// Overall 0-100 percent for chunk `index` (0-based) at `percent` of its own work.
fn overall_percent(index: usize, percent: i32, chunks: usize) -> u8 {
    let chunks = u32::try_from(chunks.max(1)).unwrap_or(1);
    let done = u32::try_from(index).unwrap_or(0).saturating_mul(100)
        + u32::from(percent.clamp(0, 100) as u8);
    u8::try_from((done / chunks).min(100)).unwrap_or(100)
}

fn samples_to_duration(samples: usize) -> Duration {
    Duration::from_secs_f64(samples as f64 / f64::from(WHISPER_SAMPLE_RATE))
}

/// whisper.cpp silently runs on the CPU when Vulkan finds no GPU, so that is an
/// error here: the caller falls back with a notice or reports it.
#[cfg(feature = "vulkan")]
fn check_gpu() -> Result<(), TranscribeError> {
    // Listing GPUs through whisper.cpp throws a C++ exception, which ends the
    // process, when no driver answers. So ask in a way that can fail first.
    check_vulkan_driver()
        .map_err(|err| TranscribeError::ModelLoad(format!("no se pudo iniciar Vulkan: {err}")))?;
    let gpus: Vec<String> = whisper_rs::vulkan::list_devices()
        .into_iter()
        .map(|gpu| gpu.name)
        .collect();
    if gpus.is_empty() {
        return Err(TranscribeError::ModelLoad(
            "no se encontró una GPU compatible con Vulkan".into(),
        ));
    }
    tracing::info!(?gpus, "GPU con Vulkan");
    Ok(())
}

/// The two steps that whisper.cpp does without a way back: Vulkan 1.2 or newer
/// and an instance, which needs at least one working driver.
#[cfg(feature = "vulkan")]
fn check_vulkan_driver() -> Result<(), Box<dyn std::error::Error>> {
    use vulkano::instance::{Instance, InstanceCreateInfo};

    let library = vulkano::VulkanLibrary::new()?;
    if library.api_version() < vulkano::Version::V1_2 {
        return Err("hace falta Vulkan 1.2 o posterior".into());
    }
    Instance::new(library, InstanceCreateInfo::default()).map_err(vulkano::Validated::unwrap)?;
    Ok(())
}

#[cfg(not(feature = "vulkan"))]
fn check_gpu() -> Result<(), TranscribeError> {
    Ok(())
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
    /// Runs itself again with no Vulkan driver: whisper.cpp used to abort the
    /// process there instead of letting the caller fall back to the CPU.
    #[cfg(feature = "vulkan")]
    #[test]
    fn without_a_vulkan_driver_the_gpu_check_fails_instead_of_aborting() {
        const CHILD: &str = "ECO_TEST_NO_VULKAN_DRIVER";
        if std::env::var_os(CHILD).is_some() {
            assert!(matches!(
                super::check_gpu(),
                Err(super::TranscribeError::ModelLoad(_))
            ));
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("without_a_vulkan_driver")
            .env(CHILD, "1")
            .env("VK_DRIVER_FILES", "no-such-driver.json")
            .env("VK_ICD_FILENAMES", "no-such-driver.json")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    use super::*;

    #[test]
    fn join_skips_blank_segments() {
        let parts = vec![" Hola,".into(), "".into(), "  ".into(), "¿qué tal? ".into()];
        assert_eq!(join_segments(&parts), "Hola, ¿qué tal?");
    }

    #[test]
    fn overall_progress_spans_every_chunk() {
        assert_eq!(overall_percent(0, 0, 4), 0);
        assert_eq!(overall_percent(0, 100, 4), 25);
        assert_eq!(overall_percent(1, 0, 4), 25);
        assert_eq!(overall_percent(1, 50, 4), 37);
        assert_eq!(overall_percent(3, 100, 4), 100);
        assert_eq!(overall_percent(0, 100, 1), 100);
    }

    #[test]
    fn overall_progress_clamps_odd_input() {
        assert_eq!(overall_percent(0, 120, 2), 50);
        assert_eq!(overall_percent(0, 50, 0), 50);
        assert_eq!(overall_percent(9, 100, 2), 100);
    }

    #[test]
    fn initial_prompt_matches_the_language_and_names_eco() {
        let spanish = initial_prompt(Some("es"));
        assert!(spanish.contains("español"));
        let english = initial_prompt(Some("en"));
        assert!(english.contains("English"));
        let automatic = initial_prompt(None);
        for prompt in [spanish, english, automatic] {
            assert!(prompt.contains("Eco"), "{prompt}");
        }
        assert_ne!(spanish, english);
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
