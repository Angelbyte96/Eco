//! The dictation driver shared by `eco serve` (headless) and the GPUI window.
//!
//! It owns the [`Session`] state machine, the recorder, the model slot and the
//! transcription worker. Nothing here knows about a window or a socket: it
//! consumes [`DriverCommand`]s, emits [`DriverEvent`]s and logs with `tracing`.

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use eco_capture::{CaptureError, DeviceChoice, MicSource, Recorder, RecorderEvent};
use eco_core::{
    AppPaths, DictationState, DriverCommand, DriverEvent, DriverMode, Effect, Input, ModelStatus,
    Session, Snapshot, UserError,
};
use eco_ipc::{Reply, Request};
use eco_transcribe::models::{
    self, DownloadProgress, ModelError, REQUIRED_MODELS, SILERO_VAD, WHISPER_LARGE_V3_TURBO,
};
use eco_transcribe::{Backend, CancelToken, Progress, TranscribeError, Transcriber, audio};
use flume::{Receiver, Sender};
use tracing::{debug, info, warn};

/// How long the driver waits for a command before checking the workers.
const POLL: Duration = Duration::from_millis(50);

/// How often the timer and the level meter are updated while recording (S7).
const TICK: Duration = Duration::from_millis(100);

/// How long an IPC handler waits for the driver to answer.
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);

/// Messages from worker threads (model, download, transcription) to the driver.
enum Worker {
    Input(Input),
    Status(ModelStatus),
    Loaded,
    LoadFailed(UserError),
    Downloaded,
    DownloadFailed(UserError),
}

/// Starts the driver on its own thread. Commands come from the UI or IPC; events
/// go to whoever displays them; the model starts loading on `StartModelLoad`.
pub fn spawn(
    paths: AppPaths,
    commands: Receiver<DriverCommand>,
    events: Sender<DriverEvent>,
    mode: DriverMode,
) -> Result<JoinHandle<()>> {
    let (workers, worker_rx) = flume::unbounded();
    thread::Builder::new()
        .name("eco-dictation".into())
        .spawn(move || {
            Driver {
                session: Session::new(),
                paths,
                commands,
                events,
                workers,
                worker_rx,
                model: Arc::new(Mutex::new(None)),
                loading: Arc::new(AtomicBool::new(false)),
                downloading: Arc::new(AtomicBool::new(false)),
                model_status: ModelStatus::Checking,
                recorder: None,
                recorder_events: None,
                last_audio: None,
                backend: Backend::preferred(),
                mode,
                recording_started: None,
                last_tick: Instant::now(),
            }
            .run();
        })
        .context("no se pudo iniciar el hilo del dictado")
}

/// Turns an IPC request into a driver command and its reply.
///
/// The same function runs inside `eco serve` and inside the GPUI process, so
/// `eco toggle-dictado` behaves identically with either instance (S6).
pub fn ipc_dispatch(tx: &Sender<DriverCommand>, request: Request) -> Reply {
    match request {
        Request::ToggleDictation => {
            if let Err(reply) = send(tx, DriverCommand::Toggle) {
                return reply;
            }
            match snapshot(tx) {
                Ok(snapshot) => Reply::Ack {
                    state: state_name(&snapshot.state).to_string(),
                },
                Err(reply) => reply,
            }
        }
        Request::Status => match snapshot(tx) {
            Ok(snapshot) => Reply::Status {
                state: state_name(&snapshot.state).to_string(),
                detail: snapshot.detail,
            },
            Err(reply) => reply,
        },
        Request::Quit => match snapshot(tx) {
            Ok(snapshot) => {
                let _ = send(tx, DriverCommand::Quit);
                Reply::Ack {
                    state: state_name(&snapshot.state).to_string(),
                }
            }
            Err(reply) => reply,
        },
    }
}

fn send(tx: &Sender<DriverCommand>, command: DriverCommand) -> Result<(), Reply> {
    tx.send(command).map_err(|_| Reply::Error {
        message: "el servidor de Eco no está disponible".into(),
    })
}

fn snapshot(tx: &Sender<DriverCommand>) -> Result<Snapshot, Reply> {
    let (reply_tx, reply_rx) = flume::bounded(1);
    send(tx, DriverCommand::Snapshot(reply_tx))?;
    reply_rx
        .recv_timeout(REPLY_TIMEOUT)
        .map_err(|_| Reply::Error {
            message: "el servidor de Eco no respondió a tiempo".into(),
        })
}

/// Owns the dictation session and everything attached to it.
struct Driver {
    session: Session,
    paths: AppPaths,
    commands: Receiver<DriverCommand>,
    events: Sender<DriverEvent>,
    workers: Sender<Worker>,
    worker_rx: Receiver<Worker>,
    model: Arc<Mutex<Option<Transcriber>>>,
    loading: Arc<AtomicBool>,
    downloading: Arc<AtomicBool>,
    model_status: ModelStatus,
    recorder: Option<Recorder>,
    recorder_events: Option<Receiver<RecorderEvent>>,
    last_audio: Option<PathBuf>,
    backend: Backend,
    mode: DriverMode,
    recording_started: Option<Instant>,
    last_tick: Instant,
}

impl Driver {
    fn run(mut self) {
        loop {
            match self.commands.recv_timeout(POLL) {
                Ok(command) => {
                    if self.handle_command(command) {
                        break;
                    }
                }
                Err(flume::RecvTimeoutError::Timeout) => {}
                Err(flume::RecvTimeoutError::Disconnected) => break,
            }
            self.handle_workers();
            self.drain_recorder_events();
            self.pump_recording();
        }
        self.stop_recording_quietly();
        info!("el dictado se detuvo");
    }

    /// Returns true when the driver must stop.
    fn handle_command(&mut self, command: DriverCommand) -> bool {
        match command {
            DriverCommand::Toggle => self.apply(Input::Toggle),
            DriverCommand::Retry => self.apply(Input::Retry),
            DriverCommand::Dismiss => self.apply(Input::Dismiss),
            DriverCommand::StartModelLoad => self.start_model_load(),
            DriverCommand::DownloadModels => self.download_models(),
            DriverCommand::Snapshot(reply) => {
                let _ = reply.send(self.snapshot());
            }
            DriverCommand::Quit => {
                self.stop_recording_quietly();
                let _ = self.events.send(DriverEvent::Stopped);
                return true;
            }
        }
        false
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            state: self.session.state().clone(),
            detail: detail(self.session.state()),
        }
    }

    fn handle_workers(&mut self) {
        let messages: Vec<Worker> = self.worker_rx.try_iter().collect();
        for message in messages {
            match message {
                Worker::Input(input) => self.apply(input),
                Worker::Status(status) => self.set_model_status(status),
                Worker::Loaded => {
                    self.set_model_status(ModelStatus::Ready);
                    self.apply(Input::ModelLoaded);
                }
                Worker::LoadFailed(error) => self.handle_model_failure(error),
                Worker::Downloaded => {
                    self.downloading.store(false, Ordering::SeqCst);
                    self.set_model_status(ModelStatus::Checking);
                    self.start_model_load();
                }
                Worker::DownloadFailed(error) => {
                    self.downloading.store(false, Ordering::SeqCst);
                    self.handle_model_failure(error);
                }
            }
        }
    }

    /// Feeds the state machine and executes its effects.
    fn apply(&mut self, input: Input) {
        let before = self.session.state().clone();
        let effects = self.session.handle(input.clone());
        if self.session.state() != &before {
            self.log_transition(&before);
            let _ = self
                .events
                .send(DriverEvent::State(self.session.state().clone()));
        } else {
            debug!(?input, "entrada sin cambio de estado");
        }
        for effect in effects {
            self.execute(effect);
        }
    }

    fn log_transition(&self, before: &DictationState) {
        let state = self.session.state();
        if matches!(state, DictationState::Transcribing { .. }) {
            debug!(
                from = state_name(before),
                state = state_name(state),
                "estado"
            );
            return;
        }
        info!(
            from = state_name(before),
            state = state_name(state),
            "estado"
        );
        match state {
            DictationState::WaitingForModel => info!("Cargando modelo…"),
            DictationState::Error { error, .. } => warn!("{error}"),
            _ => {}
        }
    }

    fn execute(&mut self, effect: Effect) {
        match effect {
            Effect::StartRecording => self.start_recording(),
            Effect::StopRecording => self.stop_recording(),
            Effect::StartTranscription => self.start_transcription(),
            Effect::EnsureModelLoading => self.ensure_model_loading(),
            Effect::Notify(notice) => {
                info!("{}", notice.message());
                let _ = self
                    .events
                    .send(DriverEvent::Notice(notice.message().to_string()));
            }
            Effect::TranscriptionReady => self.announce_transcript(),
        }
    }

    fn start_recording(&mut self) {
        if !matches!(self.session.state(), DictationState::Recording) {
            return;
        }
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
        let path = self.paths.new_recording_path(&stamp);
        let (events_tx, events_rx) = flume::unbounded();
        match Recorder::start(
            Box::new(MicSource::new(DeviceChoice::SystemDefault)),
            &path,
            events_tx,
        ) {
            Ok(recorder) => {
                info!(
                    device = recorder.device_name(),
                    path = %path.display(),
                    "● Grabando (segundo toggle para detener)"
                );
                // A new dictation starts from scratch: no audio to retry yet.
                self.last_audio = None;
                self.recorder = Some(recorder);
                self.recorder_events = Some(events_rx);
                self.recording_started = Some(Instant::now());
                self.last_tick = Instant::now();
            }
            Err(err) => {
                let audio_saved = self.last_audio.is_some();
                self.apply(Input::Failed {
                    error: capture_user_error(&err),
                    audio_saved,
                });
            }
        }
    }

    fn stop_recording(&mut self) {
        self.recording_started = None;
        let Some(recorder) = self.recorder.take() else {
            return;
        };
        self.recorder_events = None;
        match recorder.stop() {
            Ok(summary) => {
                info!(
                    path = %summary.path.display(),
                    duration_s = summary.duration.as_secs_f32(),
                    reconnections = summary.reconnections,
                    "grabación guardada"
                );
                self.last_audio = Some(summary.path);
                if let Some(err) = summary.error {
                    self.apply(Input::Failed {
                        error: capture_user_error(&err),
                        audio_saved: true,
                    });
                }
            }
            Err(err) => {
                self.apply(Input::Failed {
                    error: capture_user_error(&err),
                    audio_saved: false,
                });
            }
        }
    }

    /// Stops the recording without transcribing (used on `quit`).
    fn stop_recording_quietly(&mut self) {
        self.recording_started = None;
        self.recorder_events = None;
        let Some(recorder) = self.recorder.take() else {
            return;
        };
        match recorder.stop() {
            Ok(summary) => info!(
                path = %summary.path.display(),
                duration_s = summary.duration.as_secs_f32(),
                "grabación guardada al detener la instancia"
            ),
            Err(err) => {
                warn!(error = %err, "no se pudo cerrar la grabación al detener la instancia")
            }
        }
    }

    fn start_transcription(&mut self) {
        if !matches!(self.session.state(), DictationState::Transcribing { .. }) {
            return;
        }
        let Some(wav) = self.last_audio.clone() else {
            self.apply(Input::Failed {
                error: UserError::Io("no hay ninguna grabación para transcribir".into()),
                audio_saved: false,
            });
            return;
        };
        let model = Arc::clone(&self.model);
        let workers = self.workers.clone();
        let spawned = thread::Builder::new()
            .name("eco-transcribe".into())
            .spawn(move || transcribe_worker(wav, model, workers));
        if let Err(err) = spawned {
            self.apply(Input::Failed {
                error: UserError::Transcription(err.to_string()),
                audio_saved: true,
            });
        }
    }

    /// S15/S5: load the models in the background, or report that they are missing.
    fn start_model_load(&mut self) {
        if self.downloading.load(Ordering::SeqCst) || self.loading.load(Ordering::SeqCst) {
            return;
        }
        if model_slot(&self.model).is_some() {
            self.set_model_status(ModelStatus::Ready);
            return;
        }
        let missing = REQUIRED_MODELS
            .iter()
            .filter(|spec| !models::is_installed(&self.paths.models_dir, spec))
            .count();
        if missing > 0 {
            info!(missing, "faltan modelos; se pueden descargar desde la UI");
            self.set_model_status(ModelStatus::Missing);
            return;
        }
        self.spawn_model_loader();
    }

    fn ensure_model_loading(&mut self) {
        if model_slot(&self.model).is_some() {
            self.apply(Input::ModelLoaded);
            return;
        }
        if self.loading.load(Ordering::SeqCst) {
            info!("Cargando modelo… la transcripción espera a que termine");
            return;
        }
        let missing = REQUIRED_MODELS
            .iter()
            .any(|spec| !models::is_installed(&self.paths.models_dir, spec));
        if missing {
            // S14: keep the saved audio and let the UI offer the download.
            self.apply(Input::Failed {
                error: UserError::ModelMissing,
                audio_saved: self.last_audio.is_some(),
            });
            return;
        }
        self.spawn_model_loader();
    }

    /// S5: downloads the missing models on a worker thread, reporting progress.
    fn download_models(&mut self) {
        if !matches!(
            self.model_status,
            ModelStatus::Missing | ModelStatus::Failed(_)
        ) {
            return;
        }
        if self.downloading.swap(true, Ordering::SeqCst) {
            return;
        }
        let models_dir = self.paths.models_dir.clone();
        let workers = self.workers.clone();
        let spawned = thread::Builder::new()
            .name("eco-download".into())
            .spawn(move || download_worker(models_dir, workers));
        if let Err(err) = spawned {
            self.downloading.store(false, Ordering::SeqCst);
            self.handle_model_failure(UserError::ModelDownload(err.to_string()));
        }
    }

    fn spawn_model_loader(&mut self) {
        if self.loading.swap(true, Ordering::SeqCst) {
            return;
        }
        self.set_model_status(ModelStatus::Loading);
        let whisper = models::model_path(&self.paths.models_dir, &WHISPER_LARGE_V3_TURBO);
        let vad = models::model_path(&self.paths.models_dir, &SILERO_VAD);
        let model = Arc::clone(&self.model);
        let workers = self.workers.clone();
        let loading = Arc::clone(&self.loading);
        let backend = self.backend;
        let spawned = thread::Builder::new()
            .name("eco-model".into())
            .spawn(move || {
                info!("Cargando modelo… ({backend:?})");
                let result = Transcriber::load(&whisper, &vad, backend);
                loading.store(false, Ordering::SeqCst);
                match result {
                    Ok(transcriber) => {
                        *model_slot(&model) = Some(transcriber);
                        let _ = workers.send(Worker::Loaded);
                    }
                    Err(err) => {
                        warn!(error = %err, "no se pudo cargar el modelo");
                        let _ = workers.send(Worker::LoadFailed(transcribe_user_error(&err)));
                    }
                }
            });
        if let Err(err) = spawned {
            self.loading.store(false, Ordering::SeqCst);
            warn!(error = %err, "no se pudo iniciar la carga del modelo");
            self.handle_model_failure(UserError::ModelLoad(err.to_string()));
        }
    }

    fn handle_model_failure(&mut self, error: UserError) {
        self.set_model_status(ModelStatus::Failed(error.clone()));
        if matches!(self.session.state(), DictationState::WaitingForModel) {
            self.apply(Input::Failed {
                error,
                audio_saved: self.last_audio.is_some(),
            });
        } else {
            warn!(%error, "el modelo no está disponible; se reintentará al transcribir");
        }
    }

    fn set_model_status(&mut self, status: ModelStatus) {
        if self.model_status == status {
            return;
        }
        self.model_status = status.clone();
        let _ = self.events.send(DriverEvent::Model(status));
    }

    /// Reads recorder events without blocking the driver loop.
    fn drain_recorder_events(&mut self) {
        let events: Vec<RecorderEvent> = match &self.recorder_events {
            Some(rx) => rx.try_iter().collect(),
            None => return,
        };
        for event in events {
            match event {
                RecorderEvent::DeviceLost(reason) => {
                    warn!(reason = %reason, "se perdió el micrófono; reconectando");
                    self.apply(Input::DeviceLost);
                }
                RecorderEvent::DeviceRecovered(device) => {
                    info!(device = %device, "micrófono reconectado");
                    self.apply(Input::DeviceRecovered);
                }
                RecorderEvent::Failed(err) => self.apply(Input::Failed {
                    error: capture_user_error(&err),
                    audio_saved: true,
                }),
            }
        }
    }

    /// S7: the meter and timer are the only live updates while recording.
    fn pump_recording(&mut self) {
        let Some(recorder) = &self.recorder else {
            return;
        };
        if self.last_tick.elapsed() < TICK {
            return;
        }
        self.last_tick = Instant::now();
        let elapsed = self
            .recording_started
            .map_or(Duration::ZERO, |started| started.elapsed());
        let _ = self.events.send(DriverEvent::Recording {
            elapsed,
            level: recorder.level(),
        });
    }

    /// S2/S15: the headless instance prints the transcript; nothing stops a
    /// recording on silence.
    fn announce_transcript(&self) {
        if self.mode != DriverMode::Headless {
            return;
        }
        if let DictationState::Ready { text } = self.session.state() {
            if text.is_empty() {
                info!("transcripción vacía (no se detectó voz)");
                return;
            }
            let mut stdout = std::io::stdout().lock();
            if writeln!(stdout, "{text}").is_err() || stdout.flush().is_err() {
                warn!("no se pudo escribir la transcripción en la salida estándar");
            }
        }
    }
}

/// Downloads every missing model, reporting progress to the driver.
fn download_worker(models_dir: PathBuf, workers: Sender<Worker>) {
    for spec in REQUIRED_MODELS {
        if models::is_installed(&models_dir, &spec) {
            continue;
        }
        info!(model = spec.label, "descargando modelo");
        let label = spec.label;
        let mut last_percent = 255_u8;
        let mut on_progress = |progress: DownloadProgress| {
            let percent = (progress.fraction() * 100.0).round() as u8;
            if percent != last_percent {
                last_percent = percent;
                let _ = workers.send(Worker::Status(ModelStatus::Downloading { label, percent }));
            }
        };
        match models::ensure_model(&models_dir, &spec, &mut on_progress) {
            Ok(path) => info!(model = spec.label, path = %path.display(), "modelo listo"),
            Err(err) => {
                warn!(model = spec.label, error = %err, "no se pudo descargar el modelo");
                let _ = workers.send(Worker::DownloadFailed(model_user_error(&err)));
                return;
            }
        }
    }
    let _ = workers.send(Worker::Downloaded);
}

/// Transcribes one recording on a worker thread, then returns the model to the slot.
fn transcribe_worker(
    wav: PathBuf,
    model: Arc<Mutex<Option<Transcriber>>>,
    workers: Sender<Worker>,
) {
    let samples = match audio::load_for_whisper(&wav) {
        Ok(samples) => samples,
        Err(err) => {
            let _ = workers.send(Worker::Input(Input::Failed {
                error: UserError::Io(err.to_string()),
                audio_saved: true,
            }));
            return;
        }
    };
    let Some(mut transcriber) = model_slot(&model).take() else {
        let _ = workers.send(Worker::Input(Input::Failed {
            error: UserError::ModelMissing,
            audio_saved: true,
        }));
        return;
    };
    let progress_workers = workers.clone();
    let result = transcriber.transcribe(&samples, &CancelToken::default(), move |progress| {
        let percent = match progress {
            Progress::DetectingSpeech => 0,
            Progress::Transcribing(percent) => percent,
        };
        let _ = progress_workers.send(Worker::Input(Input::Progress(percent)));
    });
    // Give the model back so the next dictation reuses it.
    *model_slot(&model) = Some(transcriber);
    match result {
        Ok(transcript) => {
            info!(
                audio_s = transcript.audio.as_secs_f32(),
                speech_s = transcript.speech.as_secs_f32(),
                elapsed_s = transcript.elapsed.as_secs_f32(),
                "transcripción terminada"
            );
            let _ = workers.send(Worker::Input(Input::TranscriptionFinished(transcript.text)));
        }
        Err(err) => {
            warn!(error = %err, "falló la transcripción");
            let _ = workers.send(Worker::Input(Input::Failed {
                error: transcribe_user_error(&err),
                audio_saved: true,
            }));
        }
    }
}

fn model_slot(slot: &Mutex<Option<Transcriber>>) -> MutexGuard<'_, Option<Transcriber>> {
    slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Maps a capture failure to the Spanish message the UI shows (S14).
pub fn capture_user_error(error: &CaptureError) -> UserError {
    match error {
        CaptureError::NoDevice => UserError::NoMicrophone,
        CaptureError::PermissionDenied => UserError::PermissionDenied,
        CaptureError::DiskFull => UserError::DiskFull,
        CaptureError::DeviceBusy
        | CaptureError::UnsupportedFormat(_)
        | CaptureError::Device(_)
        | CaptureError::Internal(_) => UserError::Audio(error.to_string()),
        CaptureError::Io(_) => UserError::Io(error.to_string()),
    }
}

fn transcribe_user_error(error: &TranscribeError) -> UserError {
    match error {
        TranscribeError::ModelMissing(_) => UserError::ModelMissing,
        TranscribeError::ModelLoad(message) => UserError::ModelLoad(message.clone()),
        other => UserError::Transcription(other.to_string()),
    }
}

/// Maps a model download failure; a full disk gets its own message (S14).
pub fn model_user_error(error: &ModelError) -> UserError {
    if error.is_disk_full() {
        UserError::DiskFull
    } else {
        UserError::ModelDownload(error.to_string())
    }
}

/// Stable token sent over IPC. Keep these names (they are protocol values).
pub fn state_name(state: &DictationState) -> &'static str {
    match state {
        DictationState::Idle => "idle",
        DictationState::Recording => "recording",
        DictationState::Reconnecting => "reconnecting",
        DictationState::WaitingForModel => "waiting_for_model",
        DictationState::Transcribing { .. } => "transcribing",
        DictationState::Ready { .. } => "ready",
        DictationState::Error { .. } => "error",
    }
}

/// Extra protocol detail for `status` and `toggle` replies.
fn detail(state: &DictationState) -> Option<String> {
    match state {
        DictationState::Ready { text } if !text.is_empty() => Some(text.clone()),
        DictationState::Error { error, .. } => Some(error.to_string()),
        DictationState::Transcribing { progress } => Some(format!("{progress}%")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_tokens_are_stable() {
        assert_eq!(state_name(&DictationState::Idle), "idle");
        assert_eq!(state_name(&DictationState::Recording), "recording");
        assert_eq!(state_name(&DictationState::Reconnecting), "reconnecting");
        assert_eq!(
            state_name(&DictationState::WaitingForModel),
            "waiting_for_model"
        );
        assert_eq!(
            state_name(&DictationState::Transcribing { progress: 42 }),
            "transcribing"
        );
        assert_eq!(
            state_name(&DictationState::Ready {
                text: "hola".into()
            }),
            "ready"
        );
        assert_eq!(
            state_name(&DictationState::Error {
                error: UserError::ModelMissing,
                can_retry: true
            }),
            "error"
        );
    }

    #[test]
    fn status_detail_matches_the_state() {
        assert_eq!(detail(&DictationState::Idle), None);
        assert_eq!(
            detail(&DictationState::Transcribing { progress: 7 }),
            Some("7%".into())
        );
        assert_eq!(
            detail(&DictationState::Ready {
                text: "hola".into()
            }),
            Some("hola".into())
        );
        assert_eq!(
            detail(&DictationState::Ready {
                text: String::new()
            }),
            None
        );
        assert_eq!(
            detail(&DictationState::Error {
                error: UserError::DiskFull,
                can_retry: true
            }),
            Some(UserError::DiskFull.to_string())
        );
    }

    #[test]
    fn capture_failures_become_user_facing_errors() {
        assert_eq!(
            capture_user_error(&CaptureError::NoDevice),
            UserError::NoMicrophone
        );
        assert_eq!(
            capture_user_error(&CaptureError::PermissionDenied),
            UserError::PermissionDenied
        );
        assert_eq!(
            capture_user_error(&CaptureError::DiskFull),
            UserError::DiskFull
        );
        assert!(matches!(
            capture_user_error(&CaptureError::DeviceBusy),
            UserError::Audio(_)
        ));
        assert!(matches!(
            capture_user_error(&CaptureError::Io("sin espacio".into())),
            UserError::Io(_)
        ));
    }

    #[test]
    fn missing_model_is_reported_as_such() {
        assert_eq!(
            transcribe_user_error(&TranscribeError::ModelMissing(PathBuf::from("modelo.bin"))),
            UserError::ModelMissing
        );
        assert_eq!(
            transcribe_user_error(&TranscribeError::ModelLoad("corrupto".into())),
            UserError::ModelLoad("corrupto".into())
        );
        assert!(matches!(
            transcribe_user_error(&TranscribeError::Whisper("falló".into())),
            UserError::Transcription(_)
        ));
    }

    #[test]
    fn full_disk_during_download_keeps_its_message() {
        let full = ModelError::Io {
            path: PathBuf::from("modelo.bin"),
            source: std::io::Error::from(std::io::ErrorKind::StorageFull),
        };
        assert_eq!(model_user_error(&full), UserError::DiskFull);

        let checksum = ModelError::ChecksumMismatch { label: "Whisper" };
        assert!(matches!(
            model_user_error(&checksum),
            UserError::ModelDownload(_)
        ));
    }
}
