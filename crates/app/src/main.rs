//! `eco`: local Spanish dictation.

use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use eco_capture::{DeviceChoice, MicSource, Recorder, RecorderEvent};
use eco_core::AppPaths;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(name = "eco", version, about = "Dictado y transcripción local en español")]
struct Cli {
    #[command(subcommand)]
    command: Command,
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
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")))
        .with_writer(std::io::stderr)
        .init();

    match Cli::parse().command {
        Command::Record { out, device } => record(out, device),
        Command::Devices => devices(),
    }
}

fn devices() -> Result<()> {
    let devices = eco_capture::list_input_devices().context("no se pudieron listar los micrófonos")?;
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
