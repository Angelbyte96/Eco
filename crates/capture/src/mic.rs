//! Microphone capture through cpal, with automatic reconnection.

use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample};
use tracing::{debug, info, warn};

use crate::{AudioSource, CaptureError, SourceEvent, StreamFormat};

const RECONNECT_INTERVAL: Duration = Duration::from_millis(500);

/// Which input device to use.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum DeviceChoice {
    /// Follow the system default input.
    #[default]
    SystemDefault,
    /// A specific device by its stable cpal id; falls back to the default if absent.
    Id(String),
}

/// An input device as shown in the microphone selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputDevice {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

/// Lists the available input devices.
pub fn list_input_devices() -> Result<Vec<InputDevice>, CaptureError> {
    let host = cpal::default_host();
    let default_id = host
        .default_input_device()
        .and_then(|d| d.id().ok())
        .map(|id| id.to_string());
    let devices = host.input_devices().map_err(|e| CaptureError::from_cpal(&e))?;
    Ok(devices
        .filter_map(|device| {
            let id = device.id().ok()?.to_string();
            let name = device_name(&device);
            let is_default = default_id.as_deref() == Some(id.as_str());
            Some(InputDevice { id, name, is_default })
        })
        .collect())
}

fn device_name(device: &cpal::Device) -> String {
    device
        .description()
        .map(|d| d.name().to_string())
        .unwrap_or_else(|_| "Micrófono desconocido".to_string())
}

/// Microphone [`AudioSource`].
///
/// A supervisor thread owns the cpal stream. When the stream fails it emits
/// [`SourceEvent::Lost`], retries every 500 ms and, once a device answers,
/// emits [`SourceEvent::FormatChanged`] (if needed) and [`SourceEvent::Recovered`].
pub struct MicSource {
    choice: DeviceChoice,
    current_name: Arc<Mutex<String>>,
    worker: Option<Worker>,
}

struct Worker {
    stop: flume::Sender<()>,
    handle: JoinHandle<()>,
}

impl MicSource {
    pub fn new(choice: DeviceChoice) -> Self {
        Self {
            choice,
            current_name: Arc::new(Mutex::new(String::new())),
            worker: None,
        }
    }
}

impl AudioSource for MicSource {
    fn name(&self) -> String {
        self.current_name.lock().map(|n| n.clone()).unwrap_or_default()
    }

    fn start(&mut self, events: flume::Sender<SourceEvent>) -> Result<StreamFormat, CaptureError> {
        self.stop();
        let (ready_tx, ready_rx) = flume::bounded(1);
        let (stop_tx, stop_rx) = flume::bounded(1);
        let choice = self.choice.clone();
        let name = Arc::clone(&self.current_name);
        let handle = thread::Builder::new()
            .name("eco-mic".into())
            .spawn(move || supervise(&choice, &events, &ready_tx, &stop_rx, &name))
            .map_err(|e| CaptureError::Internal(e.to_string()))?;
        match ready_rx.recv() {
            Ok(Ok(format)) => {
                self.worker = Some(Worker { stop: stop_tx, handle });
                Ok(format)
            }
            Ok(Err(err)) => {
                let _ = handle.join();
                Err(err)
            }
            Err(_) => {
                let _ = handle.join();
                Err(CaptureError::Internal("el hilo del micrófono terminó inesperadamente".into()))
            }
        }
    }

    fn stop(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = worker.stop.send(());
            if worker.handle.join().is_err() {
                warn!("el hilo del micrófono terminó con pánico");
            }
        }
    }
}

impl Drop for MicSource {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Stream errors tagged with the generation of the stream that produced them.
type TaggedError = (u64, cpal::Error);

fn supervise(
    choice: &DeviceChoice,
    events: &flume::Sender<SourceEvent>,
    ready: &flume::Sender<Result<StreamFormat, CaptureError>>,
    stop: &flume::Receiver<()>,
    current_name: &Mutex<String>,
) {
    let host = cpal::default_host();
    info!(host = ?host.id(), "abriendo micrófono");
    let (err_tx, err_rx) = flume::unbounded::<TaggedError>();
    let mut generation = 0_u64;

    let (stream, format, name) = match open(&host, choice, events, &err_tx, generation) {
        Ok(opened) => opened,
        Err(err) => {
            let _ = ready.send(Err(err));
            return;
        }
    };
    set_name(current_name, &name);
    if let Err(err) = stream.play() {
        let _ = ready.send(Err(CaptureError::from_cpal(&err)));
        return;
    }
    let _ = ready.send(Ok(format));
    let mut session_format = format;
    let mut stream = Some(stream);

    loop {
        if stream.is_some() {
            enum Wake {
                Stop,
                Error(TaggedError),
            }
            let wake = flume::Selector::new()
                .recv(stop, |_| Wake::Stop)
                .recv(&err_rx, |r| match r {
                    Ok(tagged) => Wake::Error(tagged),
                    Err(_) => Wake::Stop,
                })
                .wait();
            match wake {
                Wake::Stop => break,
                Wake::Error((gen_of_err, err)) if gen_of_err == generation => {
                    if is_transient(&err) {
                        debug!(error = %err, "aviso del stream de audio");
                        continue;
                    }
                    warn!(error = %err, "se perdió el micrófono; reconectando");
                    stream = None;
                    let _ = events.send(SourceEvent::Lost(err.to_string()));
                }
                Wake::Error(_) => {} // late error from a stream already replaced
            }
        } else {
            match stop.recv_timeout(RECONNECT_INTERVAL) {
                Ok(()) | Err(flume::RecvTimeoutError::Disconnected) => break,
                Err(flume::RecvTimeoutError::Timeout) => {}
            }
            generation += 1;
            match open(&host, choice, events, &err_tx, generation) {
                Ok((new_stream, new_format, name)) => {
                    if new_format != session_format {
                        let _ = events.send(SourceEvent::FormatChanged(new_format));
                        session_format = new_format;
                    }
                    if let Err(err) = new_stream.play() {
                        debug!(error = %err, "el micrófono todavía no responde");
                        continue;
                    }
                    info!(device = %name, "micrófono reconectado");
                    set_name(current_name, &name);
                    let _ = events.send(SourceEvent::Recovered { device: name });
                    stream = Some(new_stream);
                }
                Err(err) => debug!(error = %err, "reintentando abrir el micrófono"),
            }
        }
    }
    drop(stream);
}

fn set_name(slot: &Mutex<String>, name: &str) {
    if let Ok(mut guard) = slot.lock() {
        name.clone_into(&mut guard);
    }
}

fn is_transient(err: &cpal::Error) -> bool {
    matches!(
        err.kind(),
        cpal::ErrorKind::Xrun | cpal::ErrorKind::DeviceChanged | cpal::ErrorKind::RealtimeDenied
    )
}

fn find_device(host: &cpal::Host, choice: &DeviceChoice) -> Result<cpal::Device, CaptureError> {
    if let DeviceChoice::Id(id) = choice {
        let found = id
            .parse::<cpal::DeviceId>()
            .ok()
            .and_then(|parsed| host.device_by_id(&parsed));
        match found {
            Some(device) => return Ok(device),
            None => warn!(%id, "micrófono elegido no disponible; uso el predeterminado"),
        }
    }
    host.default_input_device().ok_or(CaptureError::NoDevice)
}

fn open(
    host: &cpal::Host,
    choice: &DeviceChoice,
    events: &flume::Sender<SourceEvent>,
    err_tx: &flume::Sender<TaggedError>,
    generation: u64,
) -> Result<(cpal::Stream, StreamFormat, String), CaptureError> {
    let device = find_device(host, choice)?;
    let name = device_name(&device);
    let supported = device
        .default_input_config()
        .map_err(|e| CaptureError::from_cpal(&e))?;
    let config = supported.config();
    let format = StreamFormat {
        sample_rate: config.sample_rate,
        channels: config.channels,
    };
    let stream = match supported.sample_format() {
        SampleFormat::F32 => build::<f32>(&device, config, events, err_tx, generation),
        SampleFormat::F64 => build::<f64>(&device, config, events, err_tx, generation),
        SampleFormat::I8 => build::<i8>(&device, config, events, err_tx, generation),
        SampleFormat::I16 => build::<i16>(&device, config, events, err_tx, generation),
        SampleFormat::I32 => build::<i32>(&device, config, events, err_tx, generation),
        SampleFormat::U8 => build::<u8>(&device, config, events, err_tx, generation),
        SampleFormat::U16 => build::<u16>(&device, config, events, err_tx, generation),
        SampleFormat::U32 => build::<u32>(&device, config, events, err_tx, generation),
        other => return Err(CaptureError::UnsupportedFormat(format!("{other:?}"))),
    }
    .map_err(|e| CaptureError::from_cpal(&e))?;
    info!(device = %name, rate = format.sample_rate, channels = format.channels, "stream de micrófono listo");
    Ok((stream, format, name))
}

fn build<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    events: &flume::Sender<SourceEvent>,
    err_tx: &flume::Sender<TaggedError>,
    generation: u64,
) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let events = events.clone();
    let err_tx = err_tx.clone();
    device.build_input_stream::<T, _, _>(
        config,
        move |data: &[T], _info| {
            let samples: Vec<f32> = data.iter().map(|s| <f32 as Sample>::from_sample(*s)).collect();
            let _ = events.send(SourceEvent::Samples(samples));
        },
        move |err| {
            let _ = err_tx.send((generation, err));
        },
        None,
    )
}
