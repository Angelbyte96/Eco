//! `eco`: local Spanish dictation.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use eco_capture::{DeviceChoice, MicSource, Recorder, RecorderEvent};
use eco_core::AppPaths;
use eco_transcribe::models::{
    self, DownloadProgress, REQUIRED_MODELS, SILERO_VAD, WHISPER_LARGE_V3_TURBO,
};
use eco_transcribe::{Backend, CancelToken, Progress, TranscribeError, Transcriber, audio};
use tracing_subscriber::EnvFilter;

use eco_app::{desktop, serve, toggle, ui};

#[derive(Parser)]
#[command(
    name = "eco",
    version,
    about = "Dictado y transcripción local en español"
)]
struct Cli {
    /// Sin subcomando abre la ventana de dictado (igual que `eco ui`).
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Graba el micrófono a un WAV sin pérdida hasta que pulses Ctrl+C.
    Record {
        /// Archivo de salida (por defecto ~/.local/share/eco/recordings/dictado-<fecha>.wav).
        #[arg(short, long)]
        out: Option<PathBuf>,
        /// Id del micrófono (ver `eco devices`). Por defecto, el del sistema.
        #[arg(short, long)]
        device: Option<String>,
    },
    /// Lista los micrófonos disponibles.
    Devices,
    /// Transcribe un WAV al español (Whisper + detección de voz).
    Transcribe {
        /// Archivo WAV a transcribir.
        wav: PathBuf,
        /// Usa la CPU aunque esta compilación tenga GPU.
        #[arg(long)]
        cpu: bool,
    },
    /// Administra los modelos de transcripción.
    Models {
        #[command(subcommand)]
        action: ModelsAction,
    },
    /// Abre la ventana de dictado (por defecto si no se indica nada).
    Ui,
    /// Ejecuta la instancia sin interfaz que escucha por IPC (alternativa headless).
    Serve,
    /// Inicia o detiene un dictado; abre la ventana si no hay ninguna instancia.
    ToggleDictado,
    /// Instala el lanzador y el icono de Eco en el escritorio (menú de aplicaciones).
    InstallDesktop,
}

#[derive(Subcommand)]
enum ModelsAction {
    /// Descarga los modelos que falten y verifica su checksum.
    Download,
    /// Muestra qué modelos están instalados.
    Status,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    // `serve` is long-lived and writes to a log file: show its state changes by default.
    let default_filter = match cli.command {
        Some(Command::Serve | Command::Ui) | None => {
            "eco=info,eco_core=info,eco_capture=info,eco_transcribe=info,eco_ipc=info,eco_ui=info"
        }
        _ => "warn",
    };
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_filter)),
        )
        .with_writer(std::io::stderr)
        .init();

    match cli.command.unwrap_or(Command::Ui) {
        Command::Ui => ui::run(),
        Command::Record { out, device } => record(out, device),
        Command::Devices => devices(),
        Command::Transcribe { wav, cpu } => transcribe(&wav, cpu),
        Command::Models { action } => match action {
            ModelsAction::Download => models_download(),
            ModelsAction::Status => models_status(),
        },
        Command::Serve => serve::run(),
        Command::ToggleDictado => toggle::run(),
        Command::InstallDesktop => desktop::run(),
    }
}

fn models_dir() -> Result<PathBuf> {
    let paths = AppPaths::discover()?;
    paths.ensure_dirs()?;
    Ok(paths.models_dir)
}

fn models_status() -> Result<()> {
    let dir = models_dir()?;
    println!("Modelos en {}", dir.display());
    for spec in REQUIRED_MODELS {
        let mark = if models::is_installed(&dir, &spec) {
            "✓"
        } else {
            "✗ falta"
        };
        println!("  {mark} {} ({})", spec.label, spec.file_name);
    }
    Ok(())
}

fn models_download() -> Result<()> {
    let dir = models_dir()?;
    for spec in REQUIRED_MODELS {
        if models::is_installed(&dir, &spec) {
            eprintln!("✓ {} ya está instalado", spec.label);
            continue;
        }
        eprintln!(
            "↓ Descargando {} ({:.0} MB)…",
            spec.label,
            spec.size as f64 / 1e6
        );
        let mut on_progress = |p: DownloadProgress| {
            let filled = (p.fraction() * 30.0).round() as usize;
            eprint!(
                "\r  |{:<30}| {:5.1}%  {:.0}/{:.0} MB",
                "█".repeat(filled),
                p.fraction() * 100.0,
                p.downloaded as f64 / 1e6,
                p.total as f64 / 1e6
            );
            let _ = std::io::stderr().flush();
        };
        let result = models::ensure_model(&dir, &spec, &mut on_progress);
        eprintln!();
        let path = result.with_context(|| format!("no se pudo instalar {}", spec.label))?;
        eprintln!("✓ {} verificado en {}", spec.label, path.display());
    }
    Ok(())
}

/// Loads on `backend`; when the GPU cannot start, says so and uses the CPU, like
/// the window does. A missing model fails the same way on both, so it is not retried.
fn load_or_use_cpu<T>(
    backend: Backend,
    mut load: impl FnMut(Backend) -> Result<T, TranscribeError>,
) -> Result<T, TranscribeError> {
    match load(backend) {
        Err(err) if backend == Backend::Gpu && !matches!(err, TranscribeError::ModelMissing(_)) => {
            eprintln!("⚠ No se pudo iniciar la GPU; se usa la CPU. ({err})");
            load(Backend::Cpu)
        }
        result => result,
    }
}

fn transcribe(wav: &Path, cpu: bool) -> Result<()> {
    let dir = models_dir()?;
    let whisper = models::model_path(&dir, &WHISPER_LARGE_V3_TURBO);
    let vad = models::model_path(&dir, &SILERO_VAD);
    let backend = if cpu {
        Backend::Cpu
    } else {
        Backend::preferred()
    };

    eprintln!("Cargando modelo ({backend:?})…");
    let mut transcriber = load_or_use_cpu(backend, |backend| {
        Transcriber::load(&whisper, &vad, backend)
    })?;
    let samples = audio::load_for_whisper(wav)?;

    let cancel = CancelToken::default();
    let cancel_on_ctrlc = cancel.clone();
    ctrlc::set_handler(move || cancel_on_ctrlc.cancel())
        .context("no se pudo instalar el manejador de Ctrl+C")?;

    let transcript = transcriber.transcribe(&samples, Some("es"), &cancel, |p| {
        match p {
            Progress::DetectingSpeech => eprint!("\r  Detectando voz…"),
            Progress::Transcribing(pct) => eprint!("\r  Transcribiendo… {pct:3}%   "),
        }
        let _ = std::io::stderr().flush();
    })?;
    eprintln!();
    eprintln!(
        "✓ {:.1} s de audio, {:.1} s con voz, transcrito en {:.1} s",
        transcript.audio.as_secs_f64(),
        transcript.speech.as_secs_f64(),
        transcript.elapsed.as_secs_f64()
    );
    if transcript.text.is_empty() {
        eprintln!("(no se detectó voz)");
    } else {
        println!("{}", transcript.text);
    }
    Ok(())
}

fn devices() -> Result<()> {
    let devices =
        eco_capture::list_input_devices().context("no se pudieron listar los micrófonos")?;
    if devices.is_empty() {
        println!("No se encontró ningún micrófono.");
    }
    for d in devices {
        let mark = if d.is_default { "*" } else { " " };
        println!("{mark} {}\n    id: {}", d.name, d.id);
    }
    Ok(())
}

fn record(out: Option<PathBuf>, device: Option<String>) -> Result<()> {
    let path = match out {
        Some(path) => path,
        None => {
            let paths = AppPaths::discover()?;
            paths.ensure_dirs()?;
            let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
            paths.new_recording_path(&stamp)
        }
    };
    let choice = device.map_or(DeviceChoice::SystemDefault, DeviceChoice::Id);

    let (stop_tx, stop_rx) = flume::bounded::<()>(1);
    ctrlc::set_handler(move || {
        let _ = stop_tx.try_send(());
    })
    .context("no se pudo instalar el manejador de Ctrl+C")?;

    let (events_tx, events_rx) = flume::unbounded();
    let recorder = Recorder::start(Box::new(MicSource::new(choice)), &path, events_tx)
        .with_context(|| format!("no se pudo empezar a grabar en {}", path.display()))?;
    let format = recorder.format();
    eprintln!(
        "● Grabando con «{}» ({} Hz, {} canal(es)). Ctrl+C para detener.",
        recorder.device_name(),
        format.sample_rate,
        format.channels
    );

    let started = Instant::now();
    let mut status = String::from("ok");
    loop {
        if stop_rx.recv_timeout(Duration::from_millis(100)).is_ok() {
            break;
        }
        for event in events_rx.try_iter() {
            status = match event {
                RecorderEvent::DeviceLost(_) => "micrófono perdido, reconectando…".into(),
                RecorderEvent::DeviceRecovered(name) => format!("reconectado: {name}"),
                RecorderEvent::Failed(err) => format!("error: {err}"),
            };
        }
        let bar_len = (recorder.level() * 30.0).round() as usize;
        let bar = format!("{:<30}", "█".repeat(bar_len));
        let secs = started.elapsed().as_secs();
        eprint!("\r  {:02}:{:02} |{bar}| {status:<40}", secs / 60, secs % 60);
        let _ = std::io::stderr().flush();
    }
    eprintln!();

    let summary = recorder.stop()?;
    eprintln!(
        "✓ Guardado {} ({:.1} s de audio, {} reconexión(es))",
        summary.path.display(),
        summary.duration.as_secs_f64(),
        summary.reconnections
    );
    if let Some(err) = summary.error {
        eprintln!("⚠ La grabación se interrumpió: {err}. Lo grabado hasta ese punto se conservó.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failing_gpu(backend: Backend) -> Result<Backend, TranscribeError> {
        match backend {
            Backend::Gpu => Err(TranscribeError::ModelLoad("sin GPU".into())),
            Backend::Cpu => Ok(Backend::Cpu),
        }
    }

    #[test]
    fn a_gpu_that_cannot_start_falls_back_to_the_cpu() {
        let loaded = load_or_use_cpu(Backend::Gpu, failing_gpu);
        assert!(matches!(loaded, Ok(Backend::Cpu)));
    }

    #[test]
    fn a_missing_model_or_a_cpu_failure_is_not_retried() {
        let mut calls = 0;
        let missing: Result<(), _> = load_or_use_cpu(Backend::Gpu, |_| {
            calls += 1;
            Err(TranscribeError::ModelMissing("modelo.bin".into()))
        });
        assert!(matches!(missing, Err(TranscribeError::ModelMissing(_))));
        let cpu: Result<(), _> = load_or_use_cpu(Backend::Cpu, |_| {
            calls += 1;
            Err(TranscribeError::ModelLoad("corrupto".into()))
        });
        assert!(matches!(cpu, Err(TranscribeError::ModelLoad(_))));
        assert_eq!(calls, 2);
    }
}
