//! The dictation driver shared by `eco serve` (headless) and the GPUI window.
//!
//! It owns the [`Session`] state machine, the recorder, the model slot and the
//! transcription worker. Nothing here knows about a window or a socket: it
//! consumes [`DriverCommand`]s, emits [`DriverEvent`]s and logs with `tracing`.

use std::collections::HashSet;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use chrono::Datelike;
use eco_capture::{
    CaptureError, DeviceChoice, MicSource, Recorder, RecorderEvent, list_input_devices,
};
use eco_core::{
    AppPaths, AudioEntry, BackendChoice, CleanupMode, CleanupPlan, DictationState, DriverCommand,
    DriverEvent, DriverMode, Effect, HistoryCleanup, HistoryCleanupCounts, HistoryEntry,
    HistoryItem, HistoryRetention, Input, LocalDate, MicrophoneInfo, ModelStatus, Session,
    Settings, Snapshot, UserError, cleanup_plan, history_cleanup_plan, plan_backends,
};
use eco_history::{History, NewEntry};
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

/// Messages from worker threads (model, download, transcription, cleanup) to the driver.
enum Worker {
    Input(Input),
    Status(ModelStatus),
    Notice(String),
    Loaded,
    LoadFailed(UserError),
    Downloaded,
    DownloadFailed(UserError),
    Cleanup(CleanupOutcome),
}

/// A cleanup handed to the dedicated worker thread so the driver never blocks (S5).
struct CleanupRequest {
    /// Audio files to delete.
    plan: CleanupPlan,
    /// A manual action (S9): failures show a Spanish notice.
    manual: bool,
    /// History rows to delete once the files are gone (S4); empty for an
    /// audio-only cleanup.
    history_ids: Vec<i64>,
    /// Each planned row with its audio path: a row is only deleted once its
    /// planned audio is gone, so a failed deletion never orphans a WAV.
    history_rows: Vec<(i64, PathBuf)>,
}

/// What a cleanup deleted, for logging and the manual failure notice (S9).
#[derive(Debug, Clone, PartialEq, Eq)]
struct CleanupOutcome {
    manual: bool,
    deleted: usize,
    failed: usize,
    deleted_bytes: u64,
    /// Planned history rows, deleted on the driver thread after the files (S4).
    history_ids: Vec<i64>,
    /// Planned rows kept because their audio could not be deleted.
    kept_rows: usize,
}

/// History entries safe to plan, paths that must stay protected and an optional
/// reason why the audio set could not be inspected completely.
#[derive(Default)]
struct AudioCandidates {
    entries: Vec<AudioEntry>,
    protected: HashSet<PathBuf>,
    problem: Option<String>,
}

/// Starts the driver on its own thread. Commands come from the UI or IPC; events
/// go to whoever displays them; the model starts loading on `StartModelLoad`.
pub fn spawn(
    paths: AppPaths,
    commands: Receiver<DriverCommand>,
    events: Sender<DriverEvent>,
    mode: DriverMode,
) -> Result<JoinHandle<()>> {
    let loaded = Settings::load(&paths.settings_file);
    if let Some(notice) = &loaded.notice {
        let _ = events.send(DriverEvent::Notice(notice.clone()));
    }
    let _ = events.send(DriverEvent::Settings(loaded.settings.clone()));
    let (workers, worker_rx) = flume::unbounded();
    let (cleanup, cleanup_rx) = flume::unbounded();
    let cleanup_workers = workers.clone();
    thread::Builder::new()
        .name("eco-cleanup".into())
        .spawn(move || cleanup_worker(cleanup_rx, cleanup_workers))
        .context("no se pudo iniciar el hilo de limpieza de audios")?;
    thread::Builder::new()
        .name("eco-dictation".into())
        .spawn(move || {
            let history = match History::open(&paths.history_db) {
                Ok(history) => Some(history),
                Err(err) => {
                    warn!(error = %err, "no se pudo abrir el historial");
                    None
                }
            };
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
                settings: loaded.settings,
                history,
                recorder: None,
                recorder_events: None,
                recording_path: None,
                cleanup,
                last_audio: None,
                last_duration: None,
                reload_model: false,
                mode,
                recording_started: None,
                last_tick: Instant::now(),
                #[cfg(test)]
                history_reads: std::cell::Cell::new(0),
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
        // S10: only the GPUI instance has a window to show; `eco serve` answers
        // with a readable error instead of panicking or pretending to show it.
        Request::Show => Reply::Error {
            message: "la ventana no está abierta: esta instancia corre sin interfaz (eco serve)"
                .into(),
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
    settings: Settings,
    history: Option<History>,
    recorder: Option<Recorder>,
    recorder_events: Option<Receiver<RecorderEvent>>,
    /// Path being recorded right now; never deleted by a cleanup (S7).
    recording_path: Option<PathBuf>,
    cleanup: Sender<CleanupRequest>,
    last_audio: Option<PathBuf>,
    last_duration: Option<Duration>,
    reload_model: bool,
    mode: DriverMode,
    recording_started: Option<Instant>,
    last_tick: Instant,
    /// Test-only count of full history reads (R4-001).
    #[cfg(test)]
    history_reads: std::cell::Cell<usize>,
}

impl Driver {
    fn run(mut self) {
        // S5: startup is one of the two automatic cleanup moments. Measuring
        // the size only reads metadata on the driver thread; deleting files
        // happens on the cleanup worker thread.
        // S5: the history is cleaned automatically at startup too.
        let items = self.history_items();
        self.automatic_maintenance(items);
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
            DriverCommand::SetAutoCopy(enabled) => {
                self.update_settings(|settings| settings.auto_copy = enabled);
            }
            DriverCommand::SetMicrophone(id) => {
                self.update_settings(|settings| settings.microphone = id.clone());
                self.switch_active_microphone(id);
            }
            DriverCommand::SetAcceleration(acceleration) => {
                if self.settings.acceleration == acceleration {
                    return false;
                }
                self.update_settings(|settings| settings.acceleration = acceleration);
                self.reload_model = true;
            }
            DriverCommand::SetLanguage(language) => {
                self.update_settings(|settings| settings.language = language);
            }
            DriverCommand::SetRetention(retention) => {
                self.update_settings(|settings| settings.audio_retention = retention);
            }
            DriverCommand::SetHistoryRetention(retention) => {
                self.update_settings(|settings| settings.history_retention = retention);
            }
            DriverCommand::SetHotkey(hotkey) => {
                self.update_settings(|settings| settings.hotkey = hotkey);
            }
            DriverCommand::DeleteHistory(cleanup) => self.cleanup_history(cleanup),
            DriverCommand::DeleteAudios => self.cleanup_now(CleanupMode::Manual),
            DriverCommand::LoadAudioUsage => self.refresh_audio_usage(),
            DriverCommand::SaveHistoryText { id, text } => self.save_history_text(id, &text),
            DriverCommand::LoadHistory => self.send_history(),
            DriverCommand::LoadDevices => self.send_devices(),
        }
        false
    }

    /// Applies a settings change, persists it and tells the UI (S11/S13/S20).
    fn update_settings(&mut self, change: impl FnOnce(&mut Settings)) {
        change(&mut self.settings);
        if let Err(err) = self.settings.save(&self.paths.settings_file) {
            warn!(error = %err, "no se pudieron guardar los ajustes");
            let _ = self.events.send(DriverEvent::Notice(err.to_string()));
        }
        let _ = self
            .events
            .send(DriverEvent::Settings(self.settings.clone()));
    }

    /// Reads the history list, turning a failure into a message the manual
    /// button can show (S9/R4-002).
    fn history_items(&self) -> Result<Vec<HistoryItem>, String> {
        let Some(history) = &self.history else {
            return Err("el historial no está disponible".into());
        };
        #[cfg(test)]
        self.history_reads.set(self.history_reads.get() + 1);
        history.list().map_err(|err| {
            warn!(error = %err, "no se pudo leer el historial");
            format!("no se pudo leer el historial ({err})")
        })
    }

    /// S3/S7: history entries safe to plan, protected paths and an optional
    /// problem the manual button must report (S9).
    ///
    /// A path outside the recordings folder is skipped. An unreadable date is
    /// not planned but still protects its path, so a shared audio path is not
    /// deleted because one duplicate row looks old enough (R1-002).
    fn audio_candidates(&self) -> AudioCandidates {
        self.audio_candidates_with(self.history_items())
    }

    fn audio_candidates_with(&self, items: Result<Vec<HistoryItem>, String>) -> AudioCandidates {
        let mut candidates = AudioCandidates::default();
        let canonical_root = match self.paths.recordings_dir.canonicalize() {
            Ok(root) => root,
            Err(err) => {
                warn!(
                    path = %self.paths.recordings_dir.display(),
                    error = %err,
                    "no se pudo canonicalizar la carpeta de grabaciones"
                );
                candidates.problem = Some(format!(
                    "no se pudo revisar la carpeta de grabaciones ({err})"
                ));
                return candidates;
            }
        };
        let items = match items {
            Ok(items) => items,
            Err(problem) => {
                candidates.problem = Some(problem);
                return candidates;
            }
        };
        for item in items {
            if !audio_path_inside_recordings(
                &self.paths.recordings_dir,
                &canonical_root,
                &item.audio_path,
            ) {
                warn!(
                    id = item.id,
                    path = %item.audio_path.display(),
                    "audio del historial fuera de la carpeta de grabaciones; no se limpia"
                );
                continue;
            }
            let Some(date) = local_date(&item.created_at) else {
                debug!(
                    id = item.id,
                    created_at = %item.created_at,
                    "fecha del historial ilegible; el audio queda protegido"
                );
                candidates.protected.insert(item.audio_path);
                continue;
            };
            candidates.entries.push(AudioEntry {
                id: item.id,
                date,
                has_text: !item.text.trim().is_empty(),
                path: item.audio_path,
            });
        }
        candidates
    }

    /// Test helper: the eligible entries, without the protected-path set.
    #[cfg(test)]
    fn audio_entries(&self) -> Vec<AudioEntry> {
        self.audio_candidates().entries
    }

    /// Applies the pure policy and removes paths an unreadable row protects.
    fn plan_from_candidates(&self, mode: CleanupMode, candidates: &AudioCandidates) -> CleanupPlan {
        let in_progress = self.in_progress_audio().map(Path::to_path_buf);
        let mut plan = cleanup_plan(
            &candidates.entries,
            local_today(),
            mode,
            self.settings.audio_retention,
            in_progress.as_deref(),
        );
        plan.audios
            .retain(|audio| !candidates.protected.contains(&audio.path));
        plan
    }

    /// S7: the audio of a recording or transcription in progress is protected.
    fn in_progress_audio(&self) -> Option<&Path> {
        if let Some(path) = &self.recording_path {
            return Some(path.as_path());
        }
        if matches!(
            self.session.state(),
            DictationState::Transcribing { .. } | DictationState::WaitingForModel
        ) {
            return self.last_audio.as_deref();
        }
        None
    }

    /// S5: queues a cleanup on the worker thread; the driver keeps answering.
    fn cleanup_now(&mut self, mode: CleanupMode) {
        let candidates = self.audio_candidates();
        self.cleanup_with_candidates(mode, candidates);
    }

    fn cleanup_with_candidates(&mut self, mode: CleanupMode, candidates: AudioCandidates) {
        // R4-002/S9: a manual request must never fail silently.
        if let Some(problem) = &candidates.problem
            && mode == CleanupMode::Manual
        {
            let _ = self.events.send(DriverEvent::Notice(format!(
                "No se pudieron revisar los audios: {problem}."
            )));
        }
        let plan = self.plan_from_candidates(mode, &candidates);
        let mut queued = false;
        if !plan.is_empty() {
            info!(audios = plan.len(), ?mode, "limpiando audios");
            let request = CleanupRequest {
                plan,
                manual: mode == CleanupMode::Manual,
                history_ids: Vec::new(),
                history_rows: Vec::new(),
            };
            match self.cleanup.send(request) {
                Ok(()) => queued = true,
                Err(err) => warn!(error = %err, "no se pudo encolar la limpieza de audios"),
            }
        }
        // R3-001: a manual request always refreshes «Audios: N». When a cleanup
        // was queued, the refresh happens once it finishes; refreshing here
        // would race the worker and could show the size before the deletion.
        if mode == CleanupMode::Manual && !queued {
            self.refresh_audio_usage_from(&candidates);
        }
    }

    /// S5/S6: the automatic cleanup moments (startup and after each saved
    /// dictation) from one history read: refreshes «Audios: N», queues the old
    /// audios and applies the history retention.
    fn automatic_maintenance(&mut self, items: Result<Vec<HistoryItem>, String>) {
        let candidates = self.audio_candidates_with(items.clone());
        // S6: keep «Audios: N» current even when nothing is old enough to clean.
        self.refresh_audio_usage_from(&candidates);
        self.cleanup_with_candidates(CleanupMode::Automatic, candidates);
        if let Ok(items) = items {
            let history_retention = self.settings.history_retention;
            self.cleanup_history_with(items, HistoryCleanup::Automatic(history_retention));
        }
    }

    /// S6: total size of the audios the manual button would delete right now.
    fn refresh_audio_usage(&mut self) {
        let candidates = self.audio_candidates();
        self.refresh_audio_usage_from(&candidates);
    }

    fn refresh_audio_usage_from(&mut self, candidates: &AudioCandidates) {
        let plan = self.plan_from_candidates(CleanupMode::Manual, candidates);
        let deletable_bytes = plan
            .audios
            .iter()
            .filter_map(|audio| std::fs::metadata(&audio.path).ok())
            .map(|metadata| metadata.len())
            .sum();
        let _ = self
            .events
            .send(DriverEvent::AudioUsage { deletable_bytes });
    }

    /// S4/S5/S6: plans a history cleanup and hands the audio files to the
    /// cleanup worker; the rows are deleted when it finishes, so the list and
    /// the «Audios» size are refreshed once with the final state.
    fn cleanup_history(&mut self, cleanup: HistoryCleanup) {
        // «Nunca» disables the automatic cleanup entirely (S5).
        if matches!(cleanup, HistoryCleanup::Automatic(HistoryRetention::Never)) {
            return;
        }
        let items = match self.history_items() {
            Ok(items) => items,
            Err(problem) => {
                warn!(%problem, "no se pudo leer el historial para limpiarlo");
                if cleanup.is_manual() {
                    let _ = self.events.send(DriverEvent::Notice(
                        "No se pudo leer el historial; no se borró nada.".into(),
                    ));
                }
                return;
            }
        };
        self.cleanup_history_with(items, cleanup);
    }

    /// The history cleanup over an already read list (R4-001: the save path
    /// reuses the read that refreshed the window).
    fn cleanup_history_with(&mut self, items: Vec<HistoryItem>, cleanup: HistoryCleanup) {
        if matches!(cleanup, HistoryCleanup::Automatic(HistoryRetention::Never)) {
            return;
        }
        let (plan, audio_problem) = self.history_plan(&items, cleanup);
        // S6: a manual action says when the audio set could not be inspected;
        // the rows are deleted anyway, because a kept file is not a kept entry.
        if let Some(problem) = &audio_problem
            && cleanup.is_manual()
        {
            let _ = self.events.send(DriverEvent::Notice(format!(
                "No se pudieron revisar los audios del historial ({problem}); no se borró ninguna entrada."
            )));
        }
        if plan.is_empty() {
            return;
        }
        info!(
            entradas = plan.len(),
            audios = plan.audios.len(),
            ?cleanup,
            "limpiando historial"
        );
        let history_rows = items
            .iter()
            .filter(|item| plan.ids.contains(&item.id))
            .map(|item| (item.id, item.audio_path.clone()))
            .collect();
        let request = CleanupRequest {
            plan: CleanupPlan {
                audios: plan.audios,
            },
            manual: cleanup.is_manual(),
            history_ids: plan.ids,
            history_rows,
        };
        if let Err(err) = self.cleanup.send(request) {
            warn!(error = %err, "no se pudo encolar la limpieza del historial");
        }
    }

    /// S4/S6: applies the pure policy, then keeps only audios that live directly
    /// in the recordings folder (the same confinement as the audio cleanup).
    /// The optional problem is what a manual action must report.
    fn history_plan(
        &self,
        items: &[HistoryItem],
        cleanup: HistoryCleanup,
    ) -> (eco_core::HistoryCleanupPlan, Option<String>) {
        let entries: Vec<HistoryEntry> = items
            .iter()
            .map(|item| HistoryEntry {
                id: item.id,
                date: local_date(&item.created_at),
                path: item.audio_path.clone(),
            })
            .collect();
        let in_progress = self.in_progress_audio().map(Path::to_path_buf);
        let mut plan =
            history_cleanup_plan(&entries, local_today(), cleanup, in_progress.as_deref());
        let canonical_root = match self.paths.recordings_dir.canonicalize() {
            Ok(root) => root,
            Err(err) => {
                warn!(
                    path = %self.paths.recordings_dir.display(),
                    error = %err,
                    "no se pudo canonicalizar la carpeta de grabaciones para limpiar el historial"
                );
                plan.audios.clear();
                // Without the folder a row's audio cannot be deleted; deleting
                // the row anyway would orphan the WAV (review R3-001/R4).
                plan.ids.clear();
                return (
                    plan,
                    Some(format!(
                        "no se pudo revisar la carpeta de grabaciones ({err})"
                    )),
                );
            }
        };
        plan.audios.retain(|audio| {
            audio_path_inside_recordings(&self.paths.recordings_dir, &canonical_root, &audio.path)
        });
        (plan, None)
    }

    /// S9: a failed manual deletion is reported; automatic ones are only logged.
    fn handle_cleanup_done(&mut self, outcome: CleanupOutcome) {
        info!(
            deleted = outcome.deleted,
            failed = outcome.failed,
            bytes = outcome.deleted_bytes,
            rows = outcome.history_ids.len(),
            manual = outcome.manual,
            "limpieza terminada"
        );
        let rows_failed = self.delete_history_rows(&outcome.history_ids);
        // R3-004: «sin audio» comes from the driver, so deleted audios must
        // refresh the list even when no row was deleted (which already did).
        if outcome.deleted > 0 && (outcome.history_ids.is_empty() || rows_failed > 0) {
            self.send_history();
        }
        if outcome.manual {
            let notice = match (outcome.failed > 0, rows_failed > 0) {
                (true, true) => Some(
                    "No se pudieron borrar algunos audios ni algunas entradas del historial; revisá los permisos. Las entradas cuyo audio no se borró se conservan.",
                ),
                (true, false) if outcome.kept_rows > 0 => Some(
                    "No se pudieron borrar algunos audios; revisá los permisos de la carpeta de grabaciones. Sus entradas se conservan en el historial.",
                ),
                (true, false) => Some(
                    "No se pudieron borrar algunos audios; revisá los permisos de la carpeta de grabaciones.",
                ),
                (false, true) => Some("No se pudieron borrar algunas entradas del historial."),
                (false, false) => None,
            };
            if let Some(notice) = notice {
                let _ = self.events.send(DriverEvent::Notice(notice.into()));
            }
        }
        self.refresh_audio_usage();
    }

    /// Deletes every planned row in one transaction (S4) and refreshes the
    /// history list (S6). Returns how many rows could not be deleted.
    fn delete_history_rows(&mut self, ids: &[i64]) -> usize {
        if ids.is_empty() {
            return 0;
        }
        let Some(history) = &self.history else {
            warn!(
                planned = ids.len(),
                "el historial no está disponible; no se borraron entradas"
            );
            return ids.len();
        };
        match history.delete_by_ids(ids) {
            Ok(deleted) => {
                info!(
                    deleted,
                    planned = ids.len(),
                    "entradas del historial borradas"
                );
                self.send_history();
                0
            }
            Err(err) => {
                warn!(error = %err, "no se pudieron borrar entradas del historial");
                ids.len()
            }
        }
    }

    fn save_history_text(&mut self, id: i64, text: &str) {
        let Some(history) = &self.history else {
            self.warn_history_unavailable();
            return;
        };
        match history.update_text(id, text) {
            // S12: refresh the UI list so re-viewing or copying uses the edit.
            Ok(true) => self.send_history(),
            Ok(false) => warn!(id, "la entrada del historial ya no existe"),
            Err(err) => {
                warn!(id, error = %err, "no se pudo actualizar el historial");
                let _ = self.events.send(DriverEvent::Notice(
                    "No se pudo actualizar el historial.".into(),
                ));
            }
        }
    }

    fn warn_history_unavailable(&self) {
        warn!("el historial no está disponible");
        let _ = self.events.send(DriverEvent::Notice(
            "El historial no está disponible; el dictado no quedó guardado.".into(),
        ));
    }

    /// S10: how many entries each range of the delete modal would remove. It
    /// uses [`Self::history_plan`], the very plan the deletion applies, so the
    /// «Borrar N entradas» count never promises something the cleanup keeps.
    fn history_cleanup_preview(&self, items: &[HistoryItem]) -> HistoryCleanupCounts {
        let count = |cleanup| self.history_plan(items, cleanup).0.len();
        HistoryCleanupCounts {
            older_than_1_day: count(HistoryCleanup::OlderThanDays(1)),
            older_than_7_days: count(HistoryCleanup::OlderThanDays(7)),
            older_than_30_days: count(HistoryCleanup::OlderThanDays(30)),
            everything: count(HistoryCleanup::Everything),
        }
    }

    /// Sends the full history, newest first (S12), and the delete preview (S10).
    fn send_history(&mut self) {
        if self.history.is_none() {
            self.publish_history(&[]);
            return;
        }
        match self.history_items() {
            Ok(items) => self.publish_history(&items),
            Err(_) => self.warn_history_unreadable(),
        }
    }

    /// Sends the list, the audios it references that no longer exist and the
    /// delete-modal preview. R3-004: the existence check runs here, once per
    /// history change, so the window never touches the disk while drawing.
    fn publish_history(&mut self, items: &[HistoryItem]) {
        let missing = items
            .iter()
            .filter(|item| !item.audio_path.exists())
            .map(|item| item.audio_path.clone())
            .collect();
        let preview = self.history_cleanup_preview(items);
        let _ = self.events.send(DriverEvent::History(items.to_vec()));
        let _ = self.events.send(DriverEvent::MissingAudio(missing));
        let _ = self
            .events
            .send(DriverEvent::HistoryCleanupPreview(preview));
    }

    fn warn_history_unreadable(&self) {
        let _ = self
            .events
            .send(DriverEvent::Notice("No se pudo leer el historial.".into()));
    }

    /// S13: lists the microphones the selector can offer (sinks filtered out).
    fn send_devices(&mut self) {
        match list_input_devices() {
            Ok(devices) => {
                let devices = devices
                    .into_iter()
                    .map(|device| MicrophoneInfo {
                        id: device.id,
                        name: device.name,
                        is_default: device.is_default,
                    })
                    .collect();
                let _ = self.events.send(DriverEvent::Devices(devices));
            }
            Err(err) => {
                warn!(error = %err, "no se pudieron listar los micrófonos");
                let _ = self.events.send(DriverEvent::Notice(err.to_string()));
            }
        }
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
                Worker::Notice(notice) => {
                    let _ = self.events.send(DriverEvent::Notice(notice));
                }
                Worker::Loaded => {
                    if self.reload_model {
                        // A newer acceleration setting arrived meanwhile.
                        self.reload_model = false;
                        *model_slot(&self.model) = None;
                        self.start_model_load();
                    } else {
                        self.set_model_status(ModelStatus::Ready);
                        self.apply(Input::ModelLoaded);
                    }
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
                Worker::Cleanup(outcome) => self.handle_cleanup_done(outcome),
            }
        }
        self.try_reload_model();
    }

    /// S20: drops the loaded model and loads it again with the new backend.
    fn try_reload_model(&mut self) {
        if !self.reload_model || self.loading.load(Ordering::SeqCst) {
            return;
        }
        if self.downloading.load(Ordering::SeqCst) {
            return;
        }
        if model_slot(&self.model).is_none()
            && matches!(self.session.state(), DictationState::Transcribing { .. })
        {
            // Still in use by a transcription worker; retried when it returns.
            return;
        }
        self.reload_model = false;
        *model_slot(&self.model) = None;
        info!("recargando el modelo con la nueva aceleración");
        self.start_model_load();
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
            Effect::TranscriptionReady => self.on_transcription_ready(),
        }
    }

    fn start_recording(&mut self) {
        if !matches!(self.session.state(), DictationState::Recording) {
            return;
        }
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
        let path = self.paths.new_recording_path(&stamp);
        let (events_tx, events_rx) = flume::unbounded();
        // S13: the chosen microphone applies to the next recording; the system
        // default is the fallback when the chosen one is unplugged.
        let choice = self
            .settings
            .microphone
            .clone()
            .map_or(DeviceChoice::SystemDefault, DeviceChoice::Id);
        match Recorder::start(Box::new(MicSource::new(choice)), &path, events_tx) {
            Ok(recorder) => {
                self.recording_path = Some(path.clone());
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

    /// S21: a microphone chosen while recording reaches the running capture;
    /// any other time the change only applies to the next recording (S13).
    fn switch_active_microphone(&mut self, microphone: Option<String>) {
        if !matches!(
            self.session.state(),
            DictationState::Recording | DictationState::Reconnecting
        ) {
            return;
        }
        let Some(mut recorder) = self.recorder.take() else {
            return;
        };
        let choice = microphone.map_or(DeviceChoice::SystemDefault, DeviceChoice::Id);
        let result = recorder.switch_device(choice);
        self.recorder = Some(recorder);
        let was_reconnecting = matches!(self.session.state(), DictationState::Reconnecting);
        match result {
            Ok(device) => {
                info!(device = %device, "micrófono cambiado sin cortar la grabación");
                if was_reconnecting {
                    self.apply(Input::DeviceRecovered);
                }
                let _ = self.events.send(DriverEvent::Notice(format!(
                    "Micrófono cambiado a {device}. La grabación continúa."
                )));
            }
            Err(err) => {
                // S21: the previous device keeps recording; the user must see why.
                warn!(error = ?err, "no se pudo cambiar de micrófono; sigo con el anterior");
                let _ = self.events.send(DriverEvent::Notice(format!(
                    "No se pudo cambiar de micrófono: {err}. La grabación continúa con el anterior."
                )));
            }
        }
    }

    fn stop_recording(&mut self) {
        self.recording_started = None;
        self.recording_path = None;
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
                self.last_duration = Some(summary.duration);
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
        self.recording_path = None;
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
        let language = self.settings.language.whisper_code();
        let spawned = thread::Builder::new()
            .name("eco-transcribe".into())
            .spawn(move || transcribe_worker(wav, language, model, workers));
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
        // Any pending reload is satisfied by this load (it uses the current setting).
        self.reload_model = false;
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
        // S20: Automatic tries the GPU and falls back to the CPU with a notice;
        // explicit CPU/GPU choices are honored as-is.
        let plan = plan_backends(self.settings.acceleration, eco_transcribe::GPU_BUILT);
        let spawned = thread::Builder::new()
            .name("eco-model".into())
            .spawn(move || {
                // A GPU-only request in a build without GPU support never runs a GPU
                // attempt, but the user still needs to see why (S20/S14).
                if !plan.has_fallback()
                    && let Some(notice) = &plan.fallback_notice
                {
                    let _ = workers.send(Worker::Notice(notice.clone()));
                }
                let mut last_error = None;
                for (index, choice) in plan.order.iter().enumerate() {
                    let backend = match choice {
                        BackendChoice::Cpu => Backend::Cpu,
                        BackendChoice::Gpu => Backend::Gpu,
                    };
                    info!("Cargando modelo… ({backend:?})");
                    match Transcriber::load(&whisper, &vad, backend) {
                        Ok(transcriber) => {
                            *model_slot(&model) = Some(transcriber);
                            loading.store(false, Ordering::SeqCst);
                            let _ = workers.send(Worker::Loaded);
                            return;
                        }
                        Err(err) => {
                            warn!(error = %err, ?backend, "no se pudo cargar el modelo");
                            last_error = Some(transcribe_user_error(&err));
                            if index + 1 < plan.order.len()
                                && let Some(notice) = &plan.fallback_notice
                            {
                                let _ = workers.send(Worker::Notice(notice.clone()));
                            }
                        }
                    }
                }
                loading.store(false, Ordering::SeqCst);
                if let Some(error) = last_error {
                    let _ = workers.send(Worker::LoadFailed(error));
                } else {
                    let _ = workers.send(Worker::LoadFailed(UserError::ModelLoad(
                        "no se eligió ningún backend".into(),
                    )));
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

    /// S12/S15: stores the dictation in the history and lets the headless
    /// instance print it. Nothing here stops a recording on silence (S2).
    fn on_transcription_ready(&mut self) {
        self.save_history();
        self.announce_transcript();
    }

    fn save_history(&mut self) {
        let text = match self.session.state() {
            DictationState::Ready { text } => text.clone(),
            _ => return,
        };
        let Some(audio_path) = self.last_audio.clone() else {
            warn!("no hay grabación para guardar en el historial");
            return;
        };
        let entry = NewEntry {
            created_at: chrono::Local::now().to_rfc3339(),
            duration: self.last_duration.unwrap_or_default(),
            audio_path,
            text,
        };
        let Some(history) = &self.history else {
            self.warn_history_unavailable();
            return;
        };
        match history.insert(&entry) {
            Ok(id) => {
                info!(id, "dictado guardado en el historial");
                let _ = self.events.send(DriverEvent::HistorySaved(id));
                // R4-001: one history read feeds the list, «Audios: N» (S6)
                // and the second automatic cleanup moment (S5), instead of one
                // full read for each of them.
                let items = self.history_items();
                match &items {
                    Ok(items) => self.publish_history(items),
                    Err(_) => self.warn_history_unreadable(),
                }
                self.automatic_maintenance(items);
            }
            Err(err) => {
                warn!(error = %err, "no se pudo guardar el dictado en el historial");
                let _ = self.events.send(DriverEvent::Notice(
                    "No se pudo guardar el dictado en el historial.".into(),
                ));
            }
        }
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
    language: Option<&'static str>,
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
    let result = transcriber.transcribe(
        &samples,
        language,
        &CancelToken::default(),
        move |progress| {
            let percent = match progress {
                Progress::DetectingSpeech => 0,
                Progress::Transcribing(percent) => percent,
            };
            let _ = progress_workers.send(Worker::Input(Input::Progress(percent)));
        },
    );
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

/// Local date written in the history entry (the offset it was saved with).
///
/// Using the entry's own offset keeps the recording date stable even if the
/// machine's timezone changed after the dictation.
fn local_date(created_at: &str) -> Option<LocalDate> {
    let parsed = chrono::DateTime::parse_from_rfc3339(created_at).ok()?;
    let date = parsed.date_naive();
    Some(LocalDate {
        year: date.year(),
        month: date.month(),
        day: date.day(),
    })
}

/// S7/R1-001: a history path may only be cleaned when it sits directly in the
/// recordings folder, both as stored and once its folder is resolved. The
/// final component is never followed: a symlink there is rejected, even when
/// it dangles outside. A missing final component is allowed because
/// `NotFound` counts as already deleted (S9).
fn audio_path_inside_recordings(root: &Path, canonical_root: &Path, path: &Path) -> bool {
    if path
        .components()
        .any(|component| component == Component::ParentDir)
    {
        return false;
    }
    // Recordings are written directly into the folder: the stored path's own
    // folder must be exactly `root`, so no outside path or symlinked
    // subfolder can be redirected between this check and the deletion.
    let Some(parent) = path.parent() else {
        return false;
    };
    if parent != root {
        return false;
    }
    let canonical_parent = match parent.canonicalize() {
        Ok(canonical) => canonical,
        Err(err) => {
            debug!(
                path = %parent.display(),
                error = %err,
                "la carpeta del audio no se pudo resolver; no se limpia"
            );
            return false;
        }
    };
    if canonical_parent != canonical_root {
        return false;
    }
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => !metadata.file_type().is_symlink() && metadata.is_file(),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => true,
        Err(err) => {
            debug!(
                path = %path.display(),
                error = %err,
                "audio no revisable; no se limpia"
            );
            false
        }
    }
}

/// Today in the machine's local timezone (S3).
fn local_today() -> LocalDate {
    let date = chrono::Local::now().date_naive();
    LocalDate {
        year: date.year(),
        month: date.month(),
        day: date.day(),
    }
}

/// Deletes the planned files, tolerating ones that are already gone (S9).
fn delete_planned(plan: &CleanupPlan) -> (usize, usize, u64) {
    let mut deleted = 0;
    let mut failed = 0;
    let mut deleted_bytes = 0_u64;
    for audio in &plan.audios {
        // A missing file has no size; trying to remove it below decides whether
        // it counts as already deleted.
        let size = std::fs::metadata(&audio.path)
            .map(|metadata| metadata.len())
            .unwrap_or(0);
        match std::fs::remove_file(&audio.path) {
            Ok(()) => {
                deleted += 1;
                deleted_bytes += size;
                debug!(path = %audio.path.display(), "audio borrado");
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                deleted += 1;
                debug!(path = %audio.path.display(), "el audio ya no existía");
            }
            Err(err) => {
                failed += 1;
                warn!(
                    path = %audio.path.display(),
                    error = %err,
                    "no se pudo borrar el audio"
                );
            }
        }
    }
    (deleted, failed, deleted_bytes)
}

/// Rows that may be deleted after a cleanup: a row whose planned audio still
/// exists or cannot even be inspected stays for a later retry; audio that was not
/// planned (kept on purpose) or is already gone does not hold its row back.
fn rows_whose_audio_is_gone(rows: &[(i64, PathBuf)], plan: &CleanupPlan) -> Vec<i64> {
    rows.iter()
        .filter(|(_, path)| {
            let planned = plan.audios.iter().any(|audio| &audio.path == path);
            let gone = matches!(std::fs::symlink_metadata(path), Err(err) if err.kind() == std::io::ErrorKind::NotFound);
            !planned || gone
        })
        .map(|(id, _)| *id)
        .collect()
}

/// Runs cleanups one at a time so two never race on the same files (S5).
fn cleanup_worker(requests: Receiver<CleanupRequest>, workers: Sender<Worker>) {
    while let Ok(request) = requests.recv() {
        let (deleted, failed, deleted_bytes) = delete_planned(&request.plan);
        let planned_rows = request.history_ids.len();
        let history_ids = if request.history_rows.is_empty() {
            request.history_ids
        } else {
            rows_whose_audio_is_gone(&request.history_rows, &request.plan)
        };
        let kept_rows = planned_rows.saturating_sub(history_ids.len());
        let outcome = CleanupOutcome {
            manual: request.manual,
            deleted,
            failed,
            deleted_bytes,
            history_ids,
            kept_rows,
        };
        if workers.send(Worker::Cleanup(outcome)).is_err() {
            break;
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
        | CaptureError::DeviceNotFound(_)
        | CaptureError::NotSwitchable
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
    use eco_capture::{AudioSource, SourceEvent, StreamFormat};
    use eco_core::{AudioRetention, DeletableAudio};

    use super::*;

    /// A stand-in microphone that logs switch requests and never touches
    /// hardware, so the driver can be exercised in isolation (S21).
    struct FakeMic {
        switches: Arc<Mutex<Vec<DeviceChoice>>>,
        fail_switches: bool,
        sender: Option<Sender<SourceEvent>>,
    }

    impl AudioSource for FakeMic {
        fn name(&self) -> String {
            "mic de prueba".into()
        }

        fn start(&mut self, events: Sender<SourceEvent>) -> Result<StreamFormat, CaptureError> {
            self.sender = Some(events);
            Ok(StreamFormat {
                sample_rate: 16_000,
                channels: 1,
            })
        }

        fn stop(&mut self) {
            self.sender = None;
        }

        fn switch_device(&mut self, choice: DeviceChoice) -> Result<String, CaptureError> {
            self.switches.lock().expect("switches").push(choice);
            if self.fail_switches {
                Err(CaptureError::DeviceNotFound("pipewire:roto".into()))
            } else {
                Ok("mic nuevo".into())
            }
        }
    }

    /// A driver with isolated folders (outside the worktree) and no model.
    struct Harness {
        driver: Driver,
        events: Receiver<DriverEvent>,
        switches: Arc<Mutex<Vec<DeviceChoice>>>,
        dir: PathBuf,
    }

    impl Harness {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("eco-s21-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("carpeta temporal");
            let paths = AppPaths::from_roots(&dir.join("data"), &dir.join("config"), None);
            paths.ensure_dirs().expect("carpetas de Eco");
            let (_commands, command_rx) = flume::unbounded();
            let (events, event_rx) = flume::unbounded();
            let (workers, worker_rx) = flume::unbounded();
            let (cleanup, _cleanup_rx) = flume::unbounded();
            let driver = Driver {
                session: Session::new(),
                paths,
                commands: command_rx,
                events,
                workers,
                worker_rx,
                model: Arc::new(Mutex::new(None)),
                loading: Arc::new(AtomicBool::new(false)),
                downloading: Arc::new(AtomicBool::new(false)),
                model_status: ModelStatus::Checking,
                settings: Settings::default(),
                history: None,
                recorder: None,
                recorder_events: None,
                recording_path: None,
                cleanup,
                last_audio: None,
                last_duration: None,
                reload_model: false,
                mode: DriverMode::Ui,
                recording_started: None,
                last_tick: Instant::now(),
                history_reads: std::cell::Cell::new(0),
            };
            Self {
                driver,
                events: event_rx,
                switches: Arc::new(Mutex::new(Vec::new())),
                dir,
            }
        }

        /// Puts the session in `Recording` without executing its effects, then
        /// records with the fake microphone.
        fn recording(&mut self, fail_switches: bool) {
            self.driver.session.handle(Input::Toggle);
            let mic = FakeMic {
                switches: Arc::clone(&self.switches),
                fail_switches,
                sender: None,
            };
            let (tx, rx) = flume::unbounded();
            let wav = self.driver.paths.new_recording_path("prueba");
            let recorder = Recorder::start(Box::new(mic), &wav, tx).expect("grabadora");
            self.driver.recorder = Some(recorder);
            self.driver.recorder_events = Some(rx);
        }

        fn switch_requested(&self) -> Vec<DeviceChoice> {
            self.switches.lock().expect("switches").clone()
        }

        fn saved_microphone(&self) -> Option<String> {
            Settings::load(&self.driver.paths.settings_file)
                .settings
                .microphone
        }

        fn notices(&self) -> Vec<String> {
            self.events
                .try_iter()
                .filter_map(|event| match event {
                    DriverEvent::Notice(message) => Some(message),
                    _ => None,
                })
                .collect()
        }

        /// Stops the recording and removes the scratch folder outside the worktree.
        fn finish(self) {
            let Self { driver, dir, .. } = self;
            drop(driver);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn a_microphone_change_while_recording_reaches_the_active_recorder() {
        let mut h = Harness::new("recording");
        h.recording(false);

        h.driver.handle_command(DriverCommand::SetMicrophone(Some(
            "pipewire:usb-mic".into(),
        )));

        assert_eq!(
            h.switch_requested(),
            vec![DeviceChoice::Id("pipewire:usb-mic".into())]
        );
        assert_eq!(h.saved_microphone().as_deref(), Some("pipewire:usb-mic"));
        assert_eq!(h.driver.session.state(), &DictationState::Recording);
        let notices = h.notices();
        assert_eq!(
            notices,
            vec!["Micrófono cambiado a mic nuevo. La grabación continúa.".to_string()]
        );
        h.finish();
    }

    #[test]
    fn a_microphone_change_while_idle_only_persists_the_setting() {
        let mut h = Harness::new("idle");

        h.driver.handle_command(DriverCommand::SetMicrophone(Some(
            "pipewire:usb-mic".into(),
        )));

        assert!(
            h.switch_requested().is_empty(),
            "no hay grabación que cambiar"
        );
        assert_eq!(h.saved_microphone().as_deref(), Some("pipewire:usb-mic"));
        assert_eq!(h.driver.session.state(), &DictationState::Idle);
        assert!(h.notices().is_empty());
        h.finish();
    }

    #[test]
    fn a_failed_microphone_change_keeps_recording_on_the_previous_device() {
        let mut h = Harness::new("failure");
        h.recording(true);

        h.driver
            .handle_command(DriverCommand::SetMicrophone(Some("pipewire:roto".into())));

        assert_eq!(h.driver.session.state(), &DictationState::Recording);
        assert_eq!(
            h.driver.recorder.as_ref().expect("grabadora").device_name(),
            "mic de prueba"
        );
        let notices = h.notices();
        assert_eq!(
            notices,
            vec![
                "No se pudo cambiar de micrófono: el micrófono elegido no está disponible. La grabación continúa con el anterior."
                    .to_string()
            ]
        );
        // El ajuste queda guardado: el próximo dictado lo intenta de nuevo.
        assert_eq!(h.saved_microphone().as_deref(), Some("pipewire:roto"));
        h.finish();
    }

    #[test]
    fn switching_microphone_while_reconnecting_returns_to_recording() {
        let mut h = Harness::new("reconnecting");
        h.recording(false);
        h.driver.session.handle(Input::DeviceLost);
        assert_eq!(h.driver.session.state(), &DictationState::Reconnecting);

        h.driver.handle_command(DriverCommand::SetMicrophone(Some(
            "pipewire:usb-mic".into(),
        )));

        assert_eq!(h.driver.session.state(), &DictationState::Recording);
        let notices = h.notices();
        assert!(
            notices.last().is_some_and(
                |notice| notice == "Micrófono cambiado a mic nuevo. La grabación continúa."
            ),
            "{notices:?}"
        );
        h.finish();
    }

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

    /// RFC 3339 timestamp for `days` whole days before the real local today, so
    /// the calendar-day tests never depend on the machine date.
    fn days_ago(days: i64) -> String {
        (chrono::Local::now() - chrono::Duration::days(days)).to_rfc3339()
    }

    fn insert_history(history: &History, path: &Path, created_at: &str, text: &str) -> i64 {
        history
            .insert(&NewEntry {
                created_at: created_at.into(),
                duration: Duration::ZERO,
                audio_path: path.to_path_buf(),
                text: text.into(),
            })
            .expect("insertar en el historial")
    }

    /// Authored scratch folder outside the worktree, removed when the test ends.
    struct Scratch {
        path: PathBuf,
    }

    impl Scratch {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("eco-cleanup-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("carpeta temporal");
            Self { path }
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn history_dates_use_the_offset_they_were_saved_with() {
        assert_eq!(
            local_date("2026-12-12T23:30:00-03:00"),
            Some(LocalDate {
                year: 2026,
                month: 12,
                day: 12
            })
        );
        assert_eq!(
            local_date("2026-12-13T00:30:00+09:00"),
            Some(LocalDate {
                year: 2026,
                month: 12,
                day: 13
            })
        );
        assert_eq!(local_date("ayer"), None);
    }

    #[test]
    fn deleting_planned_audios_tolerates_missing_and_reports_failures() {
        let scratch = Scratch::new("delete");
        let present = scratch.path.join("presente.wav");
        std::fs::write(&present, vec![0_u8; 1024]).expect("grabación de prueba");
        let missing = scratch.path.join("faltante.wav");
        let blocked = scratch.path.join("bloqueado.wav");
        std::fs::create_dir(&blocked).expect("directorio que no se puede borrar como archivo");
        let plan = CleanupPlan {
            audios: vec![
                DeletableAudio {
                    id: 1,
                    path: present.clone(),
                },
                DeletableAudio {
                    id: 2,
                    path: missing.clone(),
                },
                DeletableAudio {
                    id: 3,
                    path: blocked.clone(),
                },
            ],
        };

        let (deleted, failed, bytes) = delete_planned(&plan);

        assert_eq!((deleted, failed, bytes), (2, 1, 1024));
        assert!(!present.exists());
        assert!(!missing.exists());
        assert!(
            blocked.exists(),
            "un audio que no se pudo borrar queda para reintentar"
        );
    }

    #[test]
    fn a_failed_manual_cleanup_shows_a_spanish_notice() {
        let mut h = Harness::new("cleanup-notice");
        h.driver.handle_cleanup_done(CleanupOutcome {
            manual: true,
            deleted: 1,
            failed: 2,
            deleted_bytes: 0,
            history_ids: Vec::new(),
            kept_rows: 0,
        });
        // Review R3-001: the audio-only notice keeps its original wording.
        assert_eq!(
            h.notices(),
            vec!["No se pudieron borrar algunos audios; revisá los permisos de la carpeta de grabaciones.".to_string()]
        );
        h.finish();
    }

    /// Review R4-ORPHAN-STAT: only a missing file proves the audio is gone; a
    /// path that cannot even be inspected keeps its row.
    #[cfg(unix)]
    #[test]
    fn an_uninspectable_planned_audio_keeps_its_row() {
        use std::os::unix::fs::PermissionsExt;

        let h = Harness::new("history-uninspectable-audio");
        let locked = h.dir.join("bloqueada");
        std::fs::create_dir(&locked).expect("carpeta");
        let audio = locked.join("audio.wav");
        std::fs::write(&audio, b"wav").expect("audio");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000))
            .expect("quitar permisos");
        let plan = CleanupPlan {
            audios: vec![eco_core::DeletableAudio {
                id: 1,
                path: audio.clone(),
            }],
        };
        let kept = rows_whose_audio_is_gone(&[(1, audio)], &plan);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755))
            .expect("restaurar permisos");
        assert!(
            kept.is_empty(),
            "sin poder revisar el audio, la fila se conserva"
        );
        h.finish();
    }

    #[test]
    fn a_failed_automatic_cleanup_stays_silent() {
        let mut h = Harness::new("cleanup-silent");
        h.driver.handle_cleanup_done(CleanupOutcome {
            manual: false,
            deleted: 0,
            failed: 2,
            deleted_bytes: 0,
            history_ids: Vec::new(),
            kept_rows: 0,
        });
        assert!(h.notices().is_empty());
        h.finish();
    }

    #[test]
    fn the_manual_button_queues_every_deletable_audio_off_the_driver() {
        let mut h = Harness::new("manual-command");
        let history = History::open(&h.driver.paths.history_db).expect("abrir historial");
        let deletable = h.driver.paths.recordings_dir.join("borrable.wav");
        let in_progress = h.driver.paths.recordings_dir.join("en-curso.wav");
        let no_text = h.driver.paths.recordings_dir.join("sin-texto.wav");
        for (path, created_at, text) in [
            (
                deletable.clone(),
                "2020-01-01T10:00:00-03:00",
                "texto viejo",
            ),
            (in_progress.clone(), "2026-12-13T10:00:00-03:00", "en curso"),
            (no_text, "2020-01-01T10:00:00-03:00", ""),
        ] {
            history
                .insert(&NewEntry {
                    created_at: created_at.into(),
                    duration: Duration::ZERO,
                    audio_path: path,
                    text: text.into(),
                })
                .expect("insertar en el historial");
        }
        h.driver.history = Some(history);
        h.driver.recording_path = Some(in_progress);
        let (cleanup, cleanup_rx) = flume::unbounded();
        h.driver.cleanup = cleanup;

        h.driver.handle_command(DriverCommand::DeleteAudios);

        let request = cleanup_rx.try_recv().expect("limpieza encolada");
        assert!(request.manual);
        assert_eq!(request.plan.audios.len(), 1);
        assert_eq!(request.plan.audios[0].path, deletable);
        h.finish();
    }

    #[test]
    fn saving_a_dictation_queues_an_automatic_cleanup() {
        let mut h = Harness::new("auto-after-save");
        let history = History::open(&h.driver.paths.history_db).expect("abrir historial");
        let old = h.driver.paths.recordings_dir.join("viejo.wav");
        history
            .insert(&NewEntry {
                created_at: "2020-01-01T10:00:00-03:00".into(),
                duration: Duration::ZERO,
                audio_path: old.clone(),
                text: "texto viejo".into(),
            })
            .expect("insertar en el historial");
        h.driver.history = Some(history);
        h.driver.last_audio = Some(h.driver.paths.recordings_dir.join("hoy.wav"));
        h.driver.last_duration = Some(Duration::ZERO);
        h.driver.session.handle(Input::ModelLoaded);
        h.driver.session.handle(Input::Toggle);
        h.driver.session.handle(Input::Toggle);
        h.driver
            .session
            .handle(Input::TranscriptionFinished("texto nuevo".into()));
        let (cleanup, cleanup_rx) = flume::unbounded();
        h.driver.cleanup = cleanup;

        h.driver.save_history();

        let request = cleanup_rx.try_recv().expect("limpieza automática encolada");
        assert!(!request.manual);
        assert_eq!(request.plan.audios.len(), 1);
        assert_eq!(request.plan.audios[0].path, old);
        h.finish();
    }

    #[test]
    fn only_history_audios_inside_the_recordings_directory_are_planned() {
        let mut h = Harness::new("path-safety");
        let recordings = h.driver.paths.recordings_dir.clone();
        let inside = recordings.join("dentro.wav");
        std::fs::write(&inside, b"wav").expect("audio dentro");
        let missing_inside = recordings.join("falta.wav");
        let outside = h.dir.join("fuera.wav");
        std::fs::write(&outside, b"wav").expect("audio fuera");
        let traversing = recordings.join("..").join("fuera.wav");
        let directory = recordings.join("carpeta");
        std::fs::create_dir(&directory).expect("directorio dentro");
        let paths_to_store = [
            inside.clone(),
            missing_inside.clone(),
            outside,
            traversing,
            directory,
        ];

        let history = History::open(&h.driver.paths.history_db).expect("abrir historial");
        for (index, path) in paths_to_store.into_iter().enumerate() {
            history
                .insert(&NewEntry {
                    created_at: format!("2026-12-{:02}T10:00:00-03:00", index + 1),
                    duration: Duration::ZERO,
                    audio_path: path,
                    text: "texto".into(),
                })
                .expect("insertar en el historial");
        }
        h.driver.history = Some(history);

        let mut planned: Vec<PathBuf> = h
            .driver
            .audio_entries()
            .into_iter()
            .map(|entry| entry.path)
            .collect();
        planned.sort();
        let mut expected = vec![inside, missing_inside];
        expected.sort();
        assert_eq!(planned, expected);
        h.finish();
    }

    /// R4-001: one saved dictation reads the history once for the list, the
    /// «Audios: N» size and both automatic cleanups.
    #[test]
    fn saving_a_dictation_reads_the_history_once() {
        let mut h = Harness::new("one-read-after-save");
        let history = History::open(&h.driver.paths.history_db).expect("abrir historial");
        h.driver.history = Some(history);
        h.driver.settings.history_retention = HistoryRetention::ThirtyDays;
        let current = h.driver.paths.recordings_dir.join("hoy.wav");
        std::fs::write(&current, vec![0_u8; 16]).expect("audio de hoy");
        h.driver.last_audio = Some(current.clone());
        h.driver.last_duration = Some(Duration::ZERO);
        h.driver.session.handle(Input::ModelLoaded);
        h.driver.session.handle(Input::Toggle);
        h.driver.session.handle(Input::Toggle);
        h.driver
            .session
            .handle(Input::TranscriptionFinished("texto nuevo".into()));

        h.driver.save_history();

        assert_eq!(h.driver.history_reads.get(), 1);
        let events: Vec<DriverEvent> = h.events.try_iter().collect();
        let listed = events.iter().find_map(|event| match event {
            DriverEvent::History(items) => Some(items.len()),
            _ => None,
        });
        assert_eq!(listed, Some(1));
        assert!(
            events
                .iter()
                .any(|event| matches!(event, DriverEvent::AudioUsage { .. }))
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event, DriverEvent::HistoryCleanupPreview(_)))
        );
        assert!(current.exists(), "el audio recién guardado no se borra");
        h.finish();
    }

    /// R3-004: the driver says which history audios are gone, so the window
    /// shows «sin audio» without checking the disk while drawing.
    #[test]
    fn the_history_is_sent_with_the_audios_that_no_longer_exist() {
        let mut h = Harness::new("missing-audio");
        let history = History::open(&h.driver.paths.history_db).expect("abrir historial");
        let present = h.driver.paths.recordings_dir.join("presente.wav");
        let gone = h.driver.paths.recordings_dir.join("borrado.wav");
        std::fs::write(&present, b"wav").expect("audio presente");
        insert_history(&history, &present, &days_ago(0), "uno");
        insert_history(&history, &gone, &days_ago(0), "dos");
        h.driver.history = Some(history);

        h.driver.send_history();

        let missing = h.events.try_iter().find_map(|event| match event {
            DriverEvent::MissingAudio(paths) => Some(paths),
            _ => None,
        });
        assert_eq!(missing, Some(HashSet::from([gone])));
        h.finish();
    }

    /// R3-004: an audio-only cleanup deletes no row, so it must resend the
    /// history for «sin audio» to appear.
    #[test]
    fn deleting_audios_without_rows_resends_the_missing_audio() {
        let mut h = Harness::new("missing-after-cleanup");
        let history = History::open(&h.driver.paths.history_db).expect("abrir historial");
        let deleted = h.driver.paths.recordings_dir.join("viejo.wav");
        insert_history(&history, &deleted, &days_ago(40), "viejo");
        h.driver.history = Some(history);

        h.driver.handle_cleanup_done(CleanupOutcome {
            manual: false,
            deleted: 1,
            failed: 0,
            deleted_bytes: 3,
            history_ids: Vec::new(),
            kept_rows: 0,
        });

        let missing = h.events.try_iter().find_map(|event| match event {
            DriverEvent::MissingAudio(paths) => Some(paths),
            _ => None,
        });
        assert_eq!(missing, Some(HashSet::from([deleted])));
        h.finish();
    }

    /// R3-004: deleting the rows already resends the history; the audio
    /// refresh must not send it a second time.
    #[test]
    fn deleting_audio_and_the_row_resends_the_history_once() {
        let mut h = Harness::new("one-resend");
        let history = History::open(&h.driver.paths.history_db).expect("abrir historial");
        let gone = h.driver.paths.recordings_dir.join("viejo.wav");
        let id = insert_history(&history, &gone, &days_ago(40), "viejo");
        h.driver.history = Some(history);

        h.driver.handle_cleanup_done(CleanupOutcome {
            manual: false,
            deleted: 1,
            failed: 0,
            deleted_bytes: 3,
            history_ids: vec![id],
            kept_rows: 0,
        });

        let sent = h
            .events
            .try_iter()
            .filter(|event| matches!(event, DriverEvent::History(_)))
            .count();
        assert_eq!(sent, 1, "un reenvío, no dos");
        h.finish();
    }

    /// R3-004: nothing was deleted, so the list is not resent.
    #[test]
    fn a_failed_removal_sends_no_history() {
        let mut h = Harness::new("no-resend");
        let history = History::open(&h.driver.paths.history_db).expect("abrir historial");
        h.driver.history = Some(history);

        h.driver.handle_cleanup_done(CleanupOutcome {
            manual: true,
            deleted: 0,
            failed: 1,
            deleted_bytes: 0,
            history_ids: Vec::new(),
            kept_rows: 0,
        });

        let events: Vec<DriverEvent> = h.events.try_iter().collect();
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, DriverEvent::History(_)))
        );
        h.finish();
    }

    #[test]
    fn saving_a_dictation_refreshes_audio_usage_even_without_cleanup() {
        let mut h = Harness::new("usage-after-save");
        let history = History::open(&h.driver.paths.history_db).expect("abrir historial");
        h.driver.history = Some(history);
        let current = h.driver.paths.recordings_dir.join("hoy.wav");
        std::fs::write(&current, vec![0_u8; 2048]).expect("audio de hoy");
        h.driver.last_audio = Some(current);
        h.driver.last_duration = Some(Duration::ZERO);
        h.driver.session.handle(Input::ModelLoaded);
        h.driver.session.handle(Input::Toggle);
        h.driver.session.handle(Input::Toggle);
        h.driver
            .session
            .handle(Input::TranscriptionFinished("texto nuevo".into()));

        h.driver.save_history();

        let usage = h.events.try_iter().find_map(|event| match event {
            DriverEvent::AudioUsage { deletable_bytes } => Some(deletable_bytes),
            _ => None,
        });
        assert_eq!(usage, Some(2048));
        h.finish();
    }

    /// Review R1-001 (6116fa8): a stored path outside recordings/ whose folder
    /// is a symlink into recordings/ must be rejected, and so must a path in a
    /// subfolder: only files directly inside recordings/ are ever deleted.
    #[cfg(unix)]
    #[test]
    fn only_files_stored_directly_in_recordings_are_planned() {
        use std::os::unix::fs::symlink;

        let mut h = Harness::new("raw-path-safety");
        let recordings = h.driver.paths.recordings_dir.clone();
        let direct = recordings.join("directo.wav");
        std::fs::write(&direct, b"wav").expect("audio directo");
        let bridge = h.dir.join("puente");
        symlink(&recordings, &bridge).expect("enlace hacia recordings");
        let through_bridge = bridge.join("directo.wav");
        let subdir = recordings.join("sub");
        std::fs::create_dir(&subdir).expect("subcarpeta");
        let nested = subdir.join("anidado.wav");
        std::fs::write(&nested, b"wav").expect("audio anidado");

        let history = History::open(&h.driver.paths.history_db).expect("abrir historial");
        for (index, path) in [direct.clone(), through_bridge, nested]
            .into_iter()
            .enumerate()
        {
            history
                .insert(&NewEntry {
                    created_at: format!("2026-12-{:02}T10:00:00-03:00", index + 1),
                    duration: Duration::ZERO,
                    audio_path: path,
                    text: "texto".into(),
                })
                .expect("insertar en el historial");
        }
        h.driver.history = Some(history);

        let planned: Vec<PathBuf> = h
            .driver
            .audio_entries()
            .into_iter()
            .map(|entry| entry.path)
            .collect();
        assert_eq!(planned, vec![direct]);
        h.finish();
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_audio_paths_cannot_escape_the_recordings_directory() {
        use std::os::unix::fs::symlink;

        let mut h = Harness::new("symlink-safety");
        let recordings = h.driver.paths.recordings_dir.clone();
        let real = recordings.join("real.wav");
        std::fs::write(&real, b"wav").expect("audio real");
        let outside_target = h.dir.join("fuera.wav");
        std::fs::write(&outside_target, b"wav").expect("audio fuera");
        let link_to_outside = recordings.join("enlace.wav");
        symlink(&outside_target, &link_to_outside).expect("enlace al exterior");
        let dangling = recordings.join("roto.wav");
        symlink(h.dir.join("no-existe.wav"), &dangling).expect("enlace roto");
        let outside_dir = h.dir.join("afuera");
        std::fs::create_dir(&outside_dir).expect("carpeta fuera");
        let outside_file = outside_dir.join("otro.wav");
        std::fs::write(&outside_file, b"wav").expect("audio fuera de la carpeta");
        let link_dir = recordings.join("link-dir");
        symlink(&outside_dir, &link_dir).expect("enlace de carpeta");
        let through_dir = link_dir.join("otro.wav");

        let history = History::open(&h.driver.paths.history_db).expect("abrir historial");
        for (index, path) in [real.clone(), link_to_outside, dangling, through_dir]
            .into_iter()
            .enumerate()
        {
            history
                .insert(&NewEntry {
                    created_at: format!("2026-12-{:02}T10:00:00-03:00", index + 1),
                    duration: Duration::ZERO,
                    audio_path: path,
                    text: "texto".into(),
                })
                .expect("insertar en el historial");
        }
        h.driver.history = Some(history);

        let mut planned: Vec<PathBuf> = h
            .driver
            .audio_entries()
            .into_iter()
            .map(|entry| entry.path)
            .collect();
        planned.sort();
        assert_eq!(planned, vec![real]);
        h.finish();
    }

    #[test]
    fn an_unparsable_date_still_protects_a_shared_audio_path() {
        let mut h = Harness::new("unparsable-protects");
        let shared = h.driver.paths.recordings_dir.join("compartido.wav");
        std::fs::write(&shared, b"wav").expect("audio compartido");
        let history = History::open(&h.driver.paths.history_db).expect("abrir historial");
        for (created_at, text) in [
            ("2020-01-01T10:00:00-03:00", "texto viejo"),
            ("fecha ilegible", "texto roto"),
        ] {
            history
                .insert(&NewEntry {
                    created_at: created_at.into(),
                    duration: Duration::ZERO,
                    audio_path: shared.clone(),
                    text: text.into(),
                })
                .expect("insertar en el historial");
        }
        h.driver.history = Some(history);
        let (cleanup, cleanup_rx) = flume::unbounded();
        h.driver.cleanup = cleanup;

        h.driver.cleanup_now(CleanupMode::Automatic);
        assert!(
            cleanup_rx.try_recv().is_err(),
            "la fecha rota protege el audio"
        );
        h.driver.cleanup_now(CleanupMode::Manual);
        assert!(
            cleanup_rx.try_recv().is_err(),
            "la fecha rota protege el audio"
        );
        assert!(shared.exists());
        h.finish();
    }

    #[test]
    fn a_manual_request_always_refreshes_the_audio_usage() {
        let mut h = Harness::new("manual-usage-empty");
        h.driver.history =
            Some(History::open(&h.driver.paths.history_db).expect("abrir historial"));

        h.driver.handle_command(DriverCommand::DeleteAudios);

        let events: Vec<DriverEvent> = h.events.try_iter().collect();
        assert!(
            events
                .iter()
                .any(|event| matches!(event, DriverEvent::AudioUsage { .. }))
        );
        h.finish();
    }

    #[test]
    fn a_manual_cleanup_reports_an_unreviewable_recordings_folder() {
        let mut h = Harness::new("manual-canonicalize-failure");
        h.driver.paths.recordings_dir = h.dir.join("sin-grabaciones");
        h.driver.history =
            Some(History::open(&h.driver.paths.history_db).expect("abrir historial"));

        h.driver.handle_command(DriverCommand::DeleteAudios);

        let events: Vec<DriverEvent> = h.events.try_iter().collect();
        assert!(events.iter().any(|event| {
            matches!(
                event,
                DriverEvent::Notice(message) if message.contains("No se pudieron revisar los audios")
            )
        }));
        h.finish();
    }

    #[test]
    fn a_history_read_failure_makes_a_manual_cleanup_report() {
        let mut h = Harness::new("history-read-failure");
        let candidates = h
            .driver
            .audio_candidates_with(Err("no se pudo leer el historial".into()));
        assert_eq!(
            candidates.problem.as_deref(),
            Some("no se pudo leer el historial")
        );

        h.driver
            .cleanup_with_candidates(CleanupMode::Manual, candidates);

        let events: Vec<DriverEvent> = h.events.try_iter().collect();
        assert!(events.iter().any(|event| {
            matches!(
                event,
                DriverEvent::Notice(message) if message.contains("No se pudieron revisar los audios")
            )
        }));
        h.finish();
    }

    #[test]
    fn a_shared_path_with_a_text_less_row_is_never_planned_by_the_driver() {
        let mut h = Harness::new("shared-no-text");
        let shared = h.driver.paths.recordings_dir.join("compartido.wav");
        std::fs::write(&shared, b"wav").expect("audio compartido");
        let history = History::open(&h.driver.paths.history_db).expect("abrir historial");
        for text in ["texto", ""] {
            history
                .insert(&NewEntry {
                    created_at: "2020-01-01T10:00:00-03:00".into(),
                    duration: Duration::ZERO,
                    audio_path: shared.clone(),
                    text: text.into(),
                })
                .expect("insertar en el historial");
        }
        h.driver.history = Some(history);
        let (cleanup, cleanup_rx) = flume::unbounded();
        h.driver.cleanup = cleanup;

        h.driver.cleanup_now(CleanupMode::Manual);
        assert!(cleanup_rx.try_recv().is_err());
        h.driver.cleanup_now(CleanupMode::Automatic);
        assert!(cleanup_rx.try_recv().is_err());
        assert!(shared.exists());
        h.finish();
    }

    #[test]
    fn the_transcription_in_progress_audio_is_never_planned() {
        let mut h = Harness::new("protect-transcribing");
        let current = h.driver.paths.recordings_dir.join("en-curso.wav");
        let old = h.driver.paths.recordings_dir.join("viejo.wav");
        std::fs::write(&current, b"wav").expect("audio en curso");
        std::fs::write(&old, b"wav").expect("audio viejo");
        let history = History::open(&h.driver.paths.history_db).expect("abrir historial");
        for path in [old.clone(), current.clone()] {
            history
                .insert(&NewEntry {
                    created_at: "2020-01-01T10:00:00-03:00".into(),
                    duration: Duration::ZERO,
                    audio_path: path,
                    text: "texto".into(),
                })
                .expect("insertar en el historial");
        }
        h.driver.history = Some(history);
        h.driver.last_audio = Some(current.clone());
        h.driver.session.handle(Input::ModelLoaded);
        h.driver.session.handle(Input::Toggle);
        h.driver.session.handle(Input::Toggle);
        assert!(matches!(
            h.driver.session.state(),
            DictationState::Transcribing { .. }
        ));
        let (cleanup, cleanup_rx) = flume::unbounded();
        h.driver.cleanup = cleanup;

        h.driver.cleanup_now(CleanupMode::Manual);

        let request = cleanup_rx.try_recv().expect("limpieza encolada");
        assert_eq!(request.plan.audios.len(), 1);
        assert_eq!(request.plan.audios[0].path, old);
        assert!(current.exists());
        h.finish();
    }

    #[test]
    fn the_waiting_for_model_audio_is_never_planned() {
        let mut h = Harness::new("protect-waiting");
        let current = h.driver.paths.recordings_dir.join("en-espera.wav");
        let old = h.driver.paths.recordings_dir.join("viejo.wav");
        std::fs::write(&current, b"wav").expect("audio pendiente");
        std::fs::write(&old, b"wav").expect("audio viejo");
        let history = History::open(&h.driver.paths.history_db).expect("abrir historial");
        for path in [old.clone(), current.clone()] {
            history
                .insert(&NewEntry {
                    created_at: "2020-01-01T10:00:00-03:00".into(),
                    duration: Duration::ZERO,
                    audio_path: path,
                    text: "texto".into(),
                })
                .expect("insertar en el historial");
        }
        h.driver.history = Some(history);
        h.driver.last_audio = Some(current.clone());
        h.driver.session.handle(Input::Toggle);
        h.driver.session.handle(Input::Toggle);
        assert!(matches!(
            h.driver.session.state(),
            DictationState::WaitingForModel
        ));
        let (cleanup, cleanup_rx) = flume::unbounded();
        h.driver.cleanup = cleanup;

        h.driver.cleanup_now(CleanupMode::Manual);

        let request = cleanup_rx.try_recv().expect("limpieza encolada");
        assert_eq!(request.plan.audios.len(), 1);
        assert_eq!(request.plan.audios[0].path, old);
        assert!(current.exists());
        h.finish();
    }

    #[test]
    fn history_cleanup_deletes_rows_and_audios_together() {
        let mut h = Harness::new("history-delete-together");
        let old = h.driver.paths.recordings_dir.join("viejo.wav");
        let today_audio = h.driver.paths.recordings_dir.join("hoy.wav");
        std::fs::write(&old, vec![0_u8; 2048]).expect("audio viejo");
        std::fs::write(&today_audio, b"wav").expect("audio de hoy");
        let history = History::open(&h.driver.paths.history_db).expect("abrir historial");
        let old_id = insert_history(&history, &old, &days_ago(1), "viejo");
        let today_id = insert_history(&history, &today_audio, &days_ago(0), "hoy");
        h.driver.history = Some(history);
        let (cleanup, cleanup_rx) = flume::unbounded();
        h.driver.cleanup = cleanup;

        h.driver.cleanup_history(HistoryCleanup::OlderThanDays(1));

        let request = cleanup_rx.try_recv().expect("limpieza encolada");
        assert!(
            request.manual,
            "el botón del historial es una acción manual"
        );
        assert_eq!(request.history_ids, vec![old_id]);
        assert_eq!(request.plan.audios.len(), 1);
        assert_eq!(request.plan.audios[0].path, old);

        let (deleted, failed, bytes) = delete_planned(&request.plan);
        assert_eq!((deleted, failed, bytes), (1, 0, 2048));
        h.driver.handle_cleanup_done(CleanupOutcome {
            manual: true,
            deleted,
            failed,
            deleted_bytes: bytes,
            history_ids: request.history_ids,
            kept_rows: 0,
        });

        assert!(!old.exists(), "el audio viejo se borra con su fila");
        assert!(today_audio.exists(), "el audio de hoy se conserva");
        let history = h.driver.history.as_ref().expect("historial");
        assert!(history.get(old_id).expect("leer").is_none());
        assert!(history.get(today_id).expect("leer").is_some());
        let events: Vec<DriverEvent> = h.events.try_iter().collect();
        assert!(
            events.iter().any(|event| matches!(
                event,
                DriverEvent::History(items) if items.len() == 1 && items[0].id == today_id
            )),
            "la lista se refresca después de borrar (S6)"
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, DriverEvent::Notice(_))),
            "sin fallos no hay aviso"
        );
        h.finish();
    }

    #[test]
    fn the_driver_previews_how_many_entries_each_delete_range_removes() {
        // S10: el modal dice «Borrar N entradas» sin borrar nada; N sale del
        // mismo plan que usa el borrado real.
        let mut h = Harness::new("history-delete-preview");
        let recordings = h.driver.paths.recordings_dir.clone();
        let history = History::open(&h.driver.paths.history_db).expect("abrir historial");
        for (days, name) in [
            (0, "hoy.wav"),
            (2, "dos.wav"),
            (8, "ocho.wav"),
            (40, "cuarenta.wav"),
        ] {
            insert_history(&history, &recordings.join(name), &days_ago(days), name);
        }
        // Una fecha ilegible solo la borra «Todo» (S6).
        insert_history(
            &history,
            &recordings.join("ilegible.wav"),
            "ayer",
            "ilegible",
        );
        h.driver.history = Some(history);

        h.driver.send_history();

        let preview = h
            .events
            .try_iter()
            .find_map(|event| match event {
                DriverEvent::HistoryCleanupPreview(counts) => Some(counts),
                _ => None,
            })
            .expect("el driver cuenta las entradas antes de borrar");
        assert_eq!(
            preview,
            HistoryCleanupCounts {
                older_than_1_day: 3,
                older_than_7_days: 2,
                older_than_30_days: 1,
                everything: 5,
            }
        );
        let history = h.driver.history.as_ref().expect("historial");
        assert_eq!(
            history.list().expect("listar").len(),
            5,
            "contar no borra nada"
        );
        h.finish();
    }

    #[test]
    fn a_history_audio_outside_recordings_is_kept_but_its_row_is_deleted() {
        let mut h = Harness::new("history-outside-audio");
        let outside = h.dir.join("fuera.wav");
        std::fs::write(&outside, b"wav").expect("audio fuera");
        let history = History::open(&h.driver.paths.history_db).expect("abrir historial");
        let id = insert_history(&history, &outside, "2020-01-01T10:00:00-03:00", "viejo");
        h.driver.history = Some(history);
        let (cleanup, cleanup_rx) = flume::unbounded();
        h.driver.cleanup = cleanup;

        h.driver.cleanup_history(HistoryCleanup::OlderThanDays(1));

        let request = cleanup_rx.try_recv().expect("limpieza encolada");
        assert_eq!(request.history_ids, vec![id]);
        assert!(
            request.plan.audios.is_empty(),
            "un archivo fuera de recordings/ nunca se borra"
        );
        h.driver.handle_cleanup_done(CleanupOutcome {
            manual: true,
            deleted: 0,
            failed: 0,
            deleted_bytes: 0,
            history_ids: request.history_ids,
            kept_rows: 0,
        });

        assert!(outside.exists(), "el archivo fuera de la carpeta queda");
        let history = h.driver.history.as_ref().expect("historial");
        assert!(
            history.get(id).expect("leer").is_none(),
            "la fila se borra igual: la confirmación protege archivos, no el historial"
        );
        assert!(h.notices().is_empty());
        h.finish();
    }

    #[test]
    fn a_missing_history_audio_counts_as_deleted_with_its_row() {
        let mut h = Harness::new("history-missing-audio");
        let missing = h.driver.paths.recordings_dir.join("faltante.wav");
        let history = History::open(&h.driver.paths.history_db).expect("abrir historial");
        let id = insert_history(&history, &missing, "2020-01-01T10:00:00-03:00", "viejo");
        h.driver.history = Some(history);
        let (cleanup, cleanup_rx) = flume::unbounded();
        h.driver.cleanup = cleanup;

        h.driver.cleanup_history(HistoryCleanup::OlderThanDays(1));

        let request = cleanup_rx.try_recv().expect("limpieza encolada");
        assert_eq!(
            request.plan.audios.len(),
            1,
            "un audio ya borrado se planifica"
        );
        let (deleted, failed, bytes) = delete_planned(&request.plan);
        assert_eq!((deleted, failed, bytes), (1, 0, 0));
        h.driver.handle_cleanup_done(CleanupOutcome {
            manual: true,
            deleted,
            failed,
            deleted_bytes: bytes,
            history_ids: request.history_ids,
            kept_rows: 0,
        });

        let history = h.driver.history.as_ref().expect("historial");
        assert!(history.get(id).expect("leer").is_none());
        assert!(h.notices().is_empty());
        h.finish();
    }

    /// Review R1-F2/R4: a row whose planned audio could not be deleted stays,
    /// so its WAV is never orphaned; unplanned (kept on purpose) and already
    /// missing audio does not hold the row back.
    #[test]
    fn rows_are_deleted_only_when_their_planned_audio_is_gone() {
        let h = Harness::new("history-rows-follow-audio");
        let stuck = h.dir.join("no-se-pudo.wav");
        let gone = h.dir.join("borrado.wav");
        let outside = h.dir.join("fuera.wav");
        std::fs::write(&stuck, b"wav").expect("audio que no se pudo borrar");
        std::fs::write(&outside, b"wav").expect("audio fuera, no planificado");
        let plan = CleanupPlan {
            audios: [(1, &stuck), (2, &gone)]
                .into_iter()
                .map(|(id, path)| eco_core::DeletableAudio {
                    id,
                    path: path.clone(),
                })
                .collect(),
        };
        let rows = vec![(1, stuck.clone()), (2, gone.clone()), (3, outside.clone())];

        assert_eq!(rows_whose_audio_is_gone(&rows, &plan), vec![2, 3]);
        assert!(stuck.exists(), "el archivo que no se pudo borrar sigue ahí");
        h.finish();
    }

    #[test]
    fn a_failed_manual_history_cleanup_shows_a_spanish_notice() {
        let mut h = Harness::new("history-failure-notice");
        h.driver.handle_cleanup_done(CleanupOutcome {
            manual: true,
            deleted: 0,
            failed: 0,
            deleted_bytes: 0,
            history_ids: vec![42],
            kept_rows: 0,
        });
        assert!(
            h.notices()
                .iter()
                .any(|notice| notice.contains("entradas del historial")),
            "un fallo manual del historial muestra aviso en español (S6)"
        );
        h.finish();
    }

    #[test]
    fn a_failed_automatic_history_cleanup_stays_silent() {
        let mut h = Harness::new("history-failure-silent");
        h.driver.handle_cleanup_done(CleanupOutcome {
            manual: false,
            deleted: 0,
            failed: 0,
            deleted_bytes: 0,
            history_ids: vec![42],
            kept_rows: 0,
        });
        assert!(h.notices().is_empty());
        h.finish();
    }

    #[test]
    fn the_in_progress_audio_is_never_deleted_from_the_history() {
        let mut h = Harness::new("history-in-progress");
        let current = h.driver.paths.recordings_dir.join("en-curso.wav");
        let old = h.driver.paths.recordings_dir.join("viejo.wav");
        std::fs::write(&current, b"wav").expect("audio en curso");
        std::fs::write(&old, b"wav").expect("audio viejo");
        let history = History::open(&h.driver.paths.history_db).expect("abrir historial");
        let current_id =
            insert_history(&history, &current, "2020-01-01T10:00:00-03:00", "en curso");
        let old_id = insert_history(&history, &old, "2020-01-01T10:00:00-03:00", "viejo");
        h.driver.history = Some(history);
        h.driver.recording_path = Some(current.clone());
        let (cleanup, cleanup_rx) = flume::unbounded();
        h.driver.cleanup = cleanup;

        h.driver.cleanup_history(HistoryCleanup::Everything);

        let request = cleanup_rx.try_recv().expect("limpieza encolada");
        assert_eq!(request.history_ids, vec![old_id]);
        assert_ne!(request.history_ids, vec![current_id, old_id]);
        assert_eq!(request.plan.audios.len(), 1);
        assert_eq!(request.plan.audios[0].path, old);
        h.finish();
    }

    #[test]
    fn unparsable_dates_are_only_deleted_by_everything() {
        let mut h = Harness::new("history-unparsable");
        let broken = h.driver.paths.recordings_dir.join("roto.wav");
        let old = h.driver.paths.recordings_dir.join("viejo.wav");
        std::fs::write(&broken, b"wav").expect("audio roto");
        std::fs::write(&old, b"wav").expect("audio viejo");
        let history = History::open(&h.driver.paths.history_db).expect("abrir historial");
        let broken_id = insert_history(&history, &broken, "fecha ilegible", "roto");
        let old_id = insert_history(&history, &old, "2020-01-01T10:00:00-03:00", "viejo");
        h.driver.history = Some(history);
        let (cleanup, cleanup_rx) = flume::unbounded();
        h.driver.cleanup = cleanup;

        h.driver.cleanup_history(HistoryCleanup::OlderThanDays(1));
        let by_age = cleanup_rx.try_recv().expect("limpieza por edad");
        assert_eq!(by_age.history_ids, vec![old_id]);
        assert_eq!(by_age.plan.audios.len(), 1);
        assert_eq!(by_age.plan.audios[0].path, old);

        h.driver.cleanup_history(HistoryCleanup::Everything);
        let all = cleanup_rx.try_recv().expect("limpieza de todo");
        assert_eq!(all.history_ids, vec![broken_id, old_id]);
        assert_eq!(all.plan.audios.len(), 2);
        h.finish();
    }

    #[test]
    fn a_manual_history_cleanup_reports_an_unreviewable_recordings_folder() {
        let mut h = Harness::new("history-canonicalize-failure");
        h.driver.paths.recordings_dir = h.dir.join("sin-grabaciones");
        let history = History::open(&h.driver.paths.history_db).expect("abrir historial");
        let id = insert_history(
            &history,
            &h.dir.join("fuera.wav"),
            "2020-01-01T10:00:00-03:00",
            "viejo",
        );
        h.driver.history = Some(history);
        let (cleanup, cleanup_rx) = flume::unbounded();
        h.driver.cleanup = cleanup;

        h.driver.cleanup_history(HistoryCleanup::OlderThanDays(1));

        assert!(
            cleanup_rx.try_recv().is_err(),
            "sin poder revisar la carpeta no se borra ninguna fila (review R3-001/R4)"
        );
        let history = h.driver.history.as_ref().expect("historial");
        assert!(history.get(id).expect("leer").is_some());
        assert!(
            h.notices()
                .iter()
                .any(|notice| notice.contains("No se pudieron revisar los audios del historial")),
            "una acción manual avisa cuando no puede revisar los audios"
        );
        h.finish();
    }

    #[test]
    fn saving_a_dictation_queues_an_automatic_history_cleanup() {
        let mut h = Harness::new("history-auto-after-save");
        h.driver.settings.history_retention = HistoryRetention::OneDay;
        let old = h.driver.paths.recordings_dir.join("viejo.wav");
        std::fs::write(&old, b"wav").expect("audio viejo");
        let history = History::open(&h.driver.paths.history_db).expect("abrir historial");
        let old_id = insert_history(&history, &old, "2020-01-01T10:00:00-03:00", "viejo");
        h.driver.history = Some(history);
        h.driver.last_audio = Some(h.driver.paths.recordings_dir.join("hoy.wav"));
        h.driver.last_duration = Some(Duration::ZERO);
        h.driver.session.handle(Input::ModelLoaded);
        h.driver.session.handle(Input::Toggle);
        h.driver.session.handle(Input::Toggle);
        h.driver
            .session
            .handle(Input::TranscriptionFinished("texto nuevo".into()));
        let (cleanup, cleanup_rx) = flume::unbounded();
        h.driver.cleanup = cleanup;

        h.driver.save_history();

        let history_request = cleanup_rx
            .try_iter()
            .find(|request| !request.history_ids.is_empty())
            .expect("limpieza automática del historial encolada");
        assert!(!history_request.manual);
        assert_eq!(history_request.history_ids, vec![old_id]);
        assert_eq!(history_request.plan.audios.len(), 1);
        assert_eq!(history_request.plan.audios[0].path, old);
        h.finish();
    }

    #[test]
    fn changing_history_retention_persists_it() {
        let mut h = Harness::new("history-retention");
        h.driver.handle_command(DriverCommand::SetHistoryRetention(
            HistoryRetention::SevenDays,
        ));
        let saved = Settings::load(&h.driver.paths.settings_file).settings;
        assert_eq!(saved.history_retention, HistoryRetention::SevenDays);
        h.finish();
    }

    #[test]
    fn changing_retention_persists_it() {
        let mut h = Harness::new("retention");
        h.driver
            .handle_command(DriverCommand::SetRetention(AudioRetention::ThirtyDays));
        let saved = Settings::load(&h.driver.paths.settings_file).settings;
        assert_eq!(saved.audio_retention, AudioRetention::ThirtyDays);
        h.finish();
    }

    #[test]
    fn show_without_a_window_is_a_spanish_error() {
        // S10: `eco serve` answers `show` instead of panicking; the message is
        // shown by the second launch that could not open its own window.
        let (tx, _rx) = flume::unbounded();
        match ipc_dispatch(&tx, Request::Show) {
            Reply::Error { message } => assert!(
                message.contains("ventana"),
                "el error nombra la ventana ausente: {message}"
            ),
            other => panic!("se esperaba un error, se obtuvo: {other:?}"),
        }
    }

    #[test]
    fn changing_the_hotkey_persists_it_and_leaves_the_rest_alone() {
        // S2: «Ajustes» changes only the global shortcut; the other settings
        // keep their values on disk and in memory.
        let mut h = Harness::new("hotkey");
        h.driver.settings.auto_copy = true;
        h.driver.settings.audio_retention = AudioRetention::SevenDays;
        h.driver
            .settings
            .save(&h.driver.paths.settings_file)
            .expect("guardar ajustes");

        h.driver
            .handle_command(DriverCommand::SetHotkey("ctrl+shift+space".into()));

        let saved = Settings::load(&h.driver.paths.settings_file).settings;
        assert_eq!(saved.hotkey, "ctrl+shift+space");
        assert!(saved.auto_copy);
        assert_eq!(saved.audio_retention, AudioRetention::SevenDays);
        assert_eq!(h.driver.settings.hotkey, "ctrl+shift+space");
        h.finish();
    }
}
