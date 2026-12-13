//! `eco serve`: instancia sin UI que escucha por IPC y maneja la sesión.
//!
//! El servidor corre en su propio hilo ([`eco_ipc::Server::serve`]) y reenvía
//! cada comando por un canal al hilo que dueño de la sesión de dictado. La UI
//! de GPUI puede reutilizar este mismo bucle más adelante: solo necesita
//! escuchar el mismo canal y ejecutar los mismos [`Effect`]s, sin supuestos de
//! interfaz.

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};
use eco_capture::{CaptureError, DeviceChoice, MicSource, Recorder, RecorderEvent};
use eco_core::{AppPaths, DictationState, Effect, Input, Session, UserError};
use eco_ipc::{Reply, Request, Server};
use eco_transcribe::models::{self, SILERO_VAD, WHISPER_LARGE_V3_TURBO};
use eco_transcribe::{Backend, CancelToken, Progress, TranscribeError, Transcriber, audio};
use tracing::{debug, info, warn};

/// How long the driver waits for new messages before checking the shutdown flag.
const POLL: Duration = Duration::from_millis(100);

/// How long the IPC handler waits for the driver to answer.
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);

/// Messages the driver loop consumes: IPC commands, session inputs from worker
/// threads and the outcome of the background model load.
enum Message {
    Ipc {
        request: Request,
        reply: flume::Sender<Reply>,
    },
    Input(Input),
    ModelFailed(UserError),
}

/// Runs the headless instance until a `quit` request or a server failure.
pub fn run() -> Result<()> {
    let paths = AppPaths::discover().context("no se pudieron determinar las carpetas de Eco")?;
    paths.ensure_dirs()?;
    let server = Server::bind(&paths.socket_path)
        .with_context(|| format!("no se pudo escuchar en {}", paths.socket_path.display()))?;
    info!(
        socket = %paths.socket_path.display(),
        "eco serve escuchando (usá «eco toggle-dictado» para dictar)"
    );

    let (tx, rx) = flume::unbounded::<Message>();
    let model = Arc::new(Mutex::new(None));
    let loading = Arc::new(AtomicBool::new(false));
    let shutdown = Arc::new(AtomicBool::new(false));

    // S15: the model loads in the background; a toggle can arrive before it is ready.
    spawn_model_loader(
        paths.clone(),
        Arc::clone(&model),
        Arc::clone(&loading),
        tx.clone(),
        Backend::preferred(),
    );

    let handler_tx = tx.clone();
    let server_handle = server
        .serve(move |request| dispatch(&handler_tx, request))
        .context("no se pudo iniciar el servidor IPC")?;

    let driver_shutdown = Arc::clone(&shutdown);
    let driver = thread::Builder::new()
        .name("eco-dictation".into())
        .spawn(move || {
            Driver {
                session: Session::new(),
                paths,
                rx,
                tx,
                model,
                loading,
                shutdown: driver_shutdown,
                recorder: None,
                recorder_events: None,
                last_audio: None,
                backend: Backend::preferred(),
            }
            .run();
        })
        .context("no se pudo iniciar el hilo del dictado")?;

    let server_result = server_handle.join();
    shutdown.store(true, Ordering::Relaxed);
    if driver.join().is_err() {
        warn!("el hilo del dictado terminó con pánico");
    }
    server_result?;
    Ok(())
}

/// Forwards one IPC request to the driver and waits for its answer.
fn dispatch(tx: &flume::Sender<Message>, request: Request) -> Reply {
    let (reply_tx, reply_rx) = flume::bounded(1);
    if tx
        .send(Message::Ipc {
            request,
            reply: reply_tx,
        })
        .is_err()
    {
        return Reply::Error {
            message: "el servidor de Eco no está disponible".into(),
        };
    }
    match reply_rx.recv_timeout(REPLY_TIMEOUT) {
        Ok(reply) => reply,
        Err(_) => Reply::Error {
            message: "el servidor de Eco no respondió a tiempo".into(),
        },
    }
}

/// Owns the dictation session and everything attached to it. Lives on one
/// thread; worker threads only talk to it through the channel.
struct Driver {
    session: Session,
    paths: AppPaths,
    rx: flume::Receiver<Message>,
    tx: flume::Sender<Message>,
    model: Arc<Mutex<Option<Transcriber>>>,
    loading: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
    recorder: Option<Recorder>,
    recorder_events: Option<flume::Receiver<RecorderEvent>>,
    last_audio: Option<PathBuf>,
    backend: Backend,
}

impl Driver {
    fn run(mut self) {
        loop {
            if self.shutdown.load(Ordering::Relaxed) {
                break;
            }
            match self.rx.recv_timeout(POLL) {
                Ok(Message::Ipc { request, reply }) => {
                    let quit = request == Request::Quit;
                    let answer = self.handle_request(request);
                    let _ = reply.send(answer);
                    if quit {
                        break;
                    }
                }
                Ok(Message::Input(input)) => self.apply(input),
                Ok(Message::ModelFailed(error)) => self.handle_model_failure(error),
                Err(flume::RecvTimeoutError::Timeout) => {}
                Err(flume::RecvTimeoutError::Disconnected) => break,
            }
            self.drain_recorder_events();
        }
        self.stop_recording_quietly();
        info!("eco serve se detuvo");
    }

    fn handle_request(&mut self, request: Request) -> Reply {
        match request {
            Request::ToggleDictation => {
                self.apply(Input::Toggle);
                Reply::Ack {
                    state: state_name(self.session.state()).to_string(),
                }
            }
            Request::Status => self.status_reply(),
            Request::Quit => {
                self.stop_recording_quietly();
                Reply::Ack {
                    state: state_name(self.session.state()).to_string(),
                }
            }
        }
    }

    fn status_reply(&self) -> Reply {
        let detail = match self.session.state() {
            DictationState::Ready { text } if !text.is_empty() => Some(text.clone()),
            DictationState::Error { error, .. } => Some(error.to_string()),
            DictationState::Transcribing { progress } => Some(format!("{progress}%")),
            _ => None,
        };
        Reply::Status {
            state: state_name(self.session.state()).to_string(),
            detail,
        }
    }

    /// Feeds the state machine and executes its effects.
    fn apply(&mut self, input: Input) {
        let before = self.session.state().clone();
        let effects = self.session.handle(input.clone());
        if self.session.state() != &before {
            self.log_transition(&before);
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
            Effect::Notify(notice) => info!("{}", notice.message()),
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
        self.recorder_events = None;
        let Some(recorder) = self.recorder.take() else {
            return;
        };
        match recorder.stop() {
            Ok(summary) => info!(
                path = %summary.path.display(),
                duration_s = summary.duration.as_secs_f32(),
                "grabación guardada al detener el servidor"
            ),
            Err(err) => warn!(error = %err, "no se pudo cerrar la grabación al detener el servidor"),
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
        let tx = self.tx.clone();
        let spawned = thread::Builder::new()
            .name("eco-transcribe".into())
            .spawn(move || transcribe_worker(wav, model, tx));
        if let Err(err) = spawned {
            self.apply(Input::Failed {
                error: UserError::Transcription(err.to_string()),
                audio_saved: true,
            });
        }
    }

    fn ensure_model_loading(&mut self) {
        if model_slot(&self.model).is_some() {
            self.apply(Input::ModelLoaded);
            return;
        }
        if self.loading.load(Ordering::Relaxed) {
            info!("Cargando modelo… la transcripción espera a que termine");
            return;
        }
        spawn_model_loader(
            self.paths.clone(),
            Arc::clone(&self.model),
            Arc::clone(&self.loading),
            self.tx.clone(),
            self.backend,
        );
    }

    fn handle_model_failure(&mut self, error: UserError) {
        if matches!(self.session.state(), DictationState::WaitingForModel) {
            self.apply(Input::Failed {
                error,
                audio_saved: self.last_audio.is_some(),
            });
        } else {
            warn!(%error, "el modelo no está disponible; se reintentará al transcribir");
        }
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

    /// S2/S15: the transcript goes to stdout; nothing stops a recording on silence.
    fn announce_transcript(&self) {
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

/// Loads whisper + VAD on a worker thread (skipped if already loading).
fn spawn_model_loader(
    paths: AppPaths,
    model: Arc<Mutex<Option<Transcriber>>>,
    loading: Arc<AtomicBool>,
    tx: flume::Sender<Message>,
    backend: Backend,
) {
    if loading.swap(true, Ordering::SeqCst) {
        return;
    }
    let thread_loading = Arc::clone(&loading);
    let spawned = thread::Builder::new()
        .name("eco-model".into())
        .spawn(move || {
            info!("Cargando modelo… ({backend:?})");
            let whisper = models::model_path(&paths.models_dir, &WHISPER_LARGE_V3_TURBO);
            let vad = models::model_path(&paths.models_dir, &SILERO_VAD);
            let result = Transcriber::load(&whisper, &vad, backend);
            thread_loading.store(false, Ordering::SeqCst);
            match result {
                Ok(transcriber) => {
                    *model_slot(&model) = Some(transcriber);
                    let _ = tx.send(Message::Input(Input::ModelLoaded));
                }
                Err(err) => {
                    warn!(error = %err, "no se pudo cargar el modelo");
                    let _ = tx.send(Message::ModelFailed(transcribe_user_error(&err)));
                }
            }
        });
    if let Err(err) = spawned {
        loading.store(false, Ordering::SeqCst);
        warn!(error = %err, "no se pudo iniciar la carga del modelo");
    }
}

/// Transcribes one recording on a worker thread, then returns the model to the slot.
fn transcribe_worker(wav: PathBuf, model: Arc<Mutex<Option<Transcriber>>>, tx: flume::Sender<Message>) {
    let samples = match audio::load_for_whisper(&wav) {
        Ok(samples) => samples,
        Err(err) => {
            let _ = tx.send(Message::Input(Input::Failed {
                error: UserError::Io(err.to_string()),
                audio_saved: true,
            }));
            return;
        }
    };
    let Some(mut transcriber) = model_slot(&model).take() else {
        let _ = tx.send(Message::Input(Input::Failed {
            error: UserError::ModelMissing,
            audio_saved: true,
        }));
        return;
    };
    let progress_tx = tx.clone();
    let result = transcriber.transcribe(&samples, &CancelToken::default(), move |progress| {
        let percent = match progress {
            Progress::DetectingSpeech => 0,
            Progress::Transcribing(percent) => percent,
        };
        let _ = progress_tx.send(Message::Input(Input::Progress(percent)));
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
            let _ = tx.send(Message::Input(Input::TranscriptionFinished(transcript.text)));
        }
        Err(err) => {
            warn!(error = %err, "falló la transcripción");
            let _ = tx.send(Message::Input(Input::Failed {
                error: transcribe_user_error(&err),
                audio_saved: true,
            }));
        }
    }
}

fn model_slot(slot: &Mutex<Option<Transcriber>>) -> MutexGuard<'_, Option<Transcriber>> {
    slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn capture_user_error(error: &CaptureError) -> UserError {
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
        other => UserError::Transcription(other.to_string()),
    }
}

/// Stable token sent over IPC. Keep these names (they are protocol values).
fn state_name(state: &DictationState) -> &'static str {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_tokens_are_stable() {
        assert_eq!(state_name(&DictationState::Idle), "idle");
        assert_eq!(state_name(&DictationState::Recording), "recording");
        assert_eq!(state_name(&DictationState::Reconnecting), "reconnecting");
        assert_eq!(state_name(&DictationState::WaitingForModel), "waiting_for_model");
        assert_eq!(state_name(&DictationState::Transcribing { progress: 42 }), "transcribing");
        assert_eq!(state_name(&DictationState::Ready { text: "hola".into() }), "ready");
        assert_eq!(
            state_name(&DictationState::Error {
                error: UserError::ModelMissing,
                can_retry: true
            }),
            "error"
        );
    }

    #[test]
    fn capture_failures_become_user_facing_errors() {
        assert_eq!(capture_user_error(&CaptureError::NoDevice), UserError::NoMicrophone);
        assert_eq!(capture_user_error(&CaptureError::PermissionDenied), UserError::PermissionDenied);
        assert_eq!(capture_user_error(&CaptureError::DiskFull), UserError::DiskFull);
        assert!(matches!(capture_user_error(&CaptureError::DeviceBusy), UserError::Audio(_)));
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
        assert!(matches!(
            transcribe_user_error(&TranscribeError::Whisper("falló".into())),
            UserError::Transcription(_)
        ));
    }
}
