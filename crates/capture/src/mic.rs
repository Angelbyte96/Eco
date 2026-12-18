//! Microphone capture through cpal, with automatic reconnection.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample};
use tracing::{debug, info, warn};

use crate::{AudioSource, CaptureError, SourceEvent, StreamFormat};

const RECONNECT_INTERVAL: Duration = Duration::from_millis(500);

/// How long [`MicSource::switch_device`] waits for the supervisor to answer.
/// Opening a device is bounded by the backend; this only prevents a deadlock.
const SWITCH_TIMEOUT: Duration = Duration::from_secs(10);

/// Generation value that matches no stream: used to silence every stream
/// for the instant of a live switch. Real generations start at 0 and only
/// grow by one, so they never reach it.
const NO_ACTIVE_STREAM: u64 = u64::MAX;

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

/// What kind of device the OS reports, reduced to what the selector needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceKind {
    Microphone,
    Headset,
    Speaker,
    Headphones,
    Earpiece,
    Other,
}

/// Stream directions a device reports, independent of the capture backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceDirection {
    Input,
    Output,
    Duplex,
}

/// What the backend knows about one enumerated device before filtering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceCandidate {
    pub id: String,
    pub name: String,
    pub kind: DeviceKind,
    pub direction: DeviceDirection,
    pub is_default: bool,
}

/// Filters the devices offered by the microphone selector (S13).
///
/// PipeWire lists sinks (system outputs) and their monitor sources among the
/// input devices, so they must be dropped: choosing one records the sound the
/// computer plays instead of the microphone. The system default goes first.
pub fn selectable_input_devices(candidates: Vec<DeviceCandidate>) -> Vec<InputDevice> {
    let mut devices: Vec<InputDevice> = candidates
        .into_iter()
        .filter(is_selectable)
        .map(|candidate| InputDevice {
            id: candidate.id,
            name: candidate.name,
            is_default: candidate.is_default,
        })
        .collect();
    // Stable sort: the default first, everything else keeps the backend order.
    devices.sort_by_key(|device| !device.is_default);
    devices
}

fn is_selectable(candidate: &DeviceCandidate) -> bool {
    if candidate.direction == DeviceDirection::Output {
        return false;
    }
    if matches!(
        candidate.kind,
        DeviceKind::Speaker | DeviceKind::Headphones | DeviceKind::Earpiece
    ) {
        return false;
    }
    // PipeWire node names are reliable even when the description lacks a type:
    // `sink_default`, `alsa_output.*`, monitor sources.
    const SINKS: [&str; 4] = ["sink", "monitor", "output", "altavoz"];
    let id = candidate.id.to_lowercase();
    let name = candidate.name.to_lowercase();
    !SINKS
        .iter()
        .any(|marker| id.contains(marker) || name.contains(marker))
}

/// Lists the available input devices, without sinks or monitors.
pub fn list_input_devices() -> Result<Vec<InputDevice>, CaptureError> {
    let host = cpal::default_host();
    let default_id = host
        .default_input_device()
        .and_then(|d| d.id().ok())
        .map(|id| id.to_string());
    let devices = host
        .input_devices()
        .map_err(|e| CaptureError::from_cpal(&e))?;
    let candidates = devices
        .filter_map(|device| {
            let id = device.id().ok()?.to_string();
            let name = device_name(&device);
            let description = device.description().ok();
            let kind = description
                .as_ref()
                .map_or(DeviceKind::Other, |d| device_kind(d.device_type()));
            let direction = description
                .as_ref()
                .map_or(DeviceDirection::Input, |d| device_direction(d.direction()));
            let is_default = default_id.as_deref() == Some(id.as_str());
            Some(DeviceCandidate {
                id,
                name,
                kind,
                direction,
                is_default,
            })
        })
        .collect();
    Ok(selectable_input_devices(candidates))
}

fn device_kind(kind: cpal::DeviceType) -> DeviceKind {
    match kind {
        cpal::DeviceType::Microphone => DeviceKind::Microphone,
        cpal::DeviceType::Headset | cpal::DeviceType::Handset => DeviceKind::Headset,
        cpal::DeviceType::Speaker => DeviceKind::Speaker,
        cpal::DeviceType::Headphones => DeviceKind::Headphones,
        cpal::DeviceType::Earpiece => DeviceKind::Earpiece,
        _ => DeviceKind::Other,
    }
}

fn device_direction(direction: cpal::DeviceDirection) -> DeviceDirection {
    match direction {
        cpal::DeviceDirection::Input => DeviceDirection::Input,
        cpal::DeviceDirection::Output => DeviceDirection::Output,
        cpal::DeviceDirection::Duplex => DeviceDirection::Duplex,
        _ => DeviceDirection::Input,
    }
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
    /// Requests for the supervisor; `Some` only while a stream is running.
    control: Option<flume::Sender<SwitchRequest>>,
    worker: Option<Worker>,
}

/// Asks the supervisor to move the running capture to another device (S21).
struct SwitchRequest {
    choice: DeviceChoice,
    reply: flume::Sender<Result<String, CaptureError>>,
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
            control: None,
            worker: None,
        }
    }
}

impl AudioSource for MicSource {
    fn name(&self) -> String {
        self.current_name
            .lock()
            .map(|n| n.clone())
            .unwrap_or_default()
    }

    fn start(&mut self, events: flume::Sender<SourceEvent>) -> Result<StreamFormat, CaptureError> {
        self.stop();
        let (ready_tx, ready_rx) = flume::bounded(1);
        let (stop_tx, stop_rx) = flume::bounded(1);
        let (control_tx, control_rx) = flume::unbounded();
        let choice = self.choice.clone();
        let name = Arc::clone(&self.current_name);
        let handle = thread::Builder::new()
            .name("eco-mic".into())
            .spawn(move || supervise(choice, &events, &ready_tx, &stop_rx, &control_rx, &name))
            .map_err(|e| CaptureError::Internal(e.to_string()))?;
        match ready_rx.recv() {
            Ok(Ok(format)) => {
                self.control = Some(control_tx);
                self.worker = Some(Worker {
                    stop: stop_tx,
                    handle,
                });
                Ok(format)
            }
            Ok(Err(err)) => {
                let _ = handle.join();
                Err(err)
            }
            Err(_) => {
                let _ = handle.join();
                Err(CaptureError::Internal(
                    "el hilo del micrófono terminó inesperadamente".into(),
                ))
            }
        }
    }

    fn stop(&mut self) {
        self.control = None;
        if let Some(worker) = self.worker.take() {
            let _ = worker.stop.send(());
            if worker.handle.join().is_err() {
                warn!("el hilo del micrófono terminó con pánico");
            }
        }
    }

    /// S21: moves the running capture to `choice` without stopping the session.
    ///
    /// The supervisor opens the new device while the old one keeps producing
    /// audio; only once it is ready does it swap the streams. A failure leaves
    /// the previous device recording and comes back as an error.
    fn switch_device(&mut self, choice: DeviceChoice) -> Result<String, CaptureError> {
        self.choice = choice.clone();
        let Some(control) = &self.control else {
            return Err(CaptureError::Internal(
                "el micrófono no está abierto".into(),
            ));
        };
        let (reply_tx, reply_rx) = flume::bounded(1);
        control
            .send(SwitchRequest {
                choice,
                reply: reply_tx,
            })
            .map_err(|_| CaptureError::Internal("el hilo del micrófono terminó".into()))?;
        match reply_rx.recv_timeout(SWITCH_TIMEOUT) {
            Ok(result) => result,
            Err(_) => Err(CaptureError::Internal(
                "el micrófono no respondió al cambio de dispositivo".into(),
            )),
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

/// Generation of the stream allowed to deliver audio. A stream that was
/// replaced (device lost or switched, S21) stops sending samples as soon as the
/// counter moves, so two devices never mix samples in the same WAV.
type ActiveStream = Arc<AtomicU64>;

/// What woke the supervisor up.
enum Wake {
    Stop,
    /// A stream reported an error.
    Error(TaggedError),
    /// The driver asked to move to another device (S21).
    Switch(SwitchRequest),
    /// The reconnect interval elapsed while the device is gone.
    Reconnect,
}

fn supervise(
    mut choice: DeviceChoice,
    events: &flume::Sender<SourceEvent>,
    ready: &flume::Sender<Result<StreamFormat, CaptureError>>,
    stop: &flume::Receiver<()>,
    control: &flume::Receiver<SwitchRequest>,
    current_name: &Mutex<String>,
) {
    let host = cpal::default_host();
    info!(host = ?host.id(), "abriendo micrófono");
    let (err_tx, err_rx) = flume::unbounded::<TaggedError>();
    let active: ActiveStream = Arc::new(AtomicU64::new(0));
    let mut generation = 0_u64;

    let (stream, format, name, device_id) =
        match open(&host, &choice, events, &err_tx, generation, &active) {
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
    let mut current_id = device_id;
    let mut stream = Some(stream);

    loop {
        let wake = if stream.is_some() {
            flume::Selector::new()
                .recv(stop, |_| Wake::Stop)
                .recv(&err_rx, |r| match r {
                    Ok(tagged) => Wake::Error(tagged),
                    Err(_) => Wake::Stop,
                })
                .recv(control, |r| match r {
                    Ok(request) => Wake::Switch(request),
                    Err(_) => Wake::Stop,
                })
                .wait()
        } else {
            // Reconnecting: wake up on stop/switch, or retry after the interval.
            match flume::Selector::new()
                .recv(stop, |_| Wake::Stop)
                .recv(control, |r| match r {
                    Ok(request) => Wake::Switch(request),
                    Err(_) => Wake::Stop,
                })
                .wait_timeout(RECONNECT_INTERVAL)
            {
                Ok(wake) => wake,
                Err(_) => Wake::Reconnect,
            }
        };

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
            Wake::Switch(request) => {
                match resolve_device(&host, &request.choice, false) {
                    // Picking the device that is already recording needs no swap.
                    Ok((_device, id, new_name)) if stream.is_some() && id == current_id => {
                        info!(device = %new_name, "el micrófono elegido ya está en uso");
                        let _ = request.reply.send(Ok(new_name));
                    }
                    Ok((device, id, new_name)) => {
                        let candidate = generation + 1;
                        match open_device(&device, events, &err_tx, candidate, &active) {
                            Ok((new_stream, new_format)) => {
                                // Start the new stream while the old one keeps
                                // recording: its samples are dropped by the
                                // generation guard until the swap, so a failed
                                // `play` leaves the old stream untouched.
                                match new_stream.play() {
                                    Ok(()) => {
                                        // Silence both streams for the swap so no
                                        // old-format sample follows the announcement
                                        // and no new-format sample precedes it.
                                        active.store(NO_ACTIVE_STREAM, Ordering::SeqCst);
                                        if new_format != session_format {
                                            let _ =
                                                events.send(SourceEvent::FormatChanged(new_format));
                                        }
                                        active.store(candidate, Ordering::SeqCst);
                                        generation = candidate;
                                        stream = Some(new_stream);
                                        info!(device = %new_name, "micrófono cambiado sin cortar la grabación");
                                        session_format = new_format;
                                        current_id = id;
                                        choice = request.choice.clone();
                                        set_name(current_name, &new_name);
                                        let _ = request.reply.send(Ok(new_name));
                                    }
                                    Err(err) => {
                                        // Drop the new stream; the old one never
                                        // stopped recording.
                                        drop(new_stream);
                                        warn!(error = %err, "el micrófono elegido no arrancó; sigo con el anterior");
                                        let _ =
                                            request.reply.send(Err(CaptureError::from_cpal(&err)));
                                    }
                                }
                            }
                            Err(err) => {
                                // The current stream is untouched: keep recording with it.
                                warn!(error = ?err, "no se pudo abrir el micrófono elegido; sigo con el anterior");
                                let _ = request.reply.send(Err(err));
                            }
                        }
                    }
                    Err(err) => {
                        // The device is not there. While connected the previous one
                        // keeps recording; while lost the new choice is the one the
                        // reconnect loop keeps trying (S3 + S21).
                        warn!(error = ?err, "el micrófono elegido no está disponible");
                        if stream.is_none() {
                            choice = request.choice.clone();
                        }
                        let _ = request.reply.send(Err(err));
                    }
                }
            }
            Wake::Reconnect => {
                generation += 1;
                match open(&host, &choice, events, &err_tx, generation, &active) {
                    Ok((new_stream, new_format, name, id)) => {
                        if new_format != session_format {
                            let _ = events.send(SourceEvent::FormatChanged(new_format));
                            session_format = new_format;
                        }
                        active.store(generation, Ordering::Relaxed);
                        if let Err(err) = new_stream.play() {
                            debug!(error = %err, "el micrófono todavía no responde");
                            continue;
                        }
                        info!(device = %name, "micrófono reconectado");
                        set_name(current_name, &name);
                        current_id = id;
                        let _ = events.send(SourceEvent::Recovered { device: name });
                        stream = Some(new_stream);
                    }
                    Err(err) => debug!(error = %err, "reintentando abrir el micrófono"),
                }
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

/// Finds the device for a choice.
///
/// `lenient` keeps the reconnection policy (fall back to the system default
/// when the saved device is gone). A live switch is strict, so the user is told
/// that the device they just picked is not available (S21).
fn resolve_device(
    host: &cpal::Host,
    choice: &DeviceChoice,
    lenient: bool,
) -> Result<(cpal::Device, String, String), CaptureError> {
    if let DeviceChoice::Id(id) = choice {
        // Compare the persisted id with the enumerated ids: `DeviceId` parsing
        // round-trips through the host name, which is fragile across cpal hosts.
        let found = host.devices().ok().and_then(|devices| {
            devices.into_iter().find(|device| {
                device
                    .id()
                    .is_ok_and(|device_id| device_id.to_string() == *id)
            })
        });
        match found {
            Some(device) => {
                let name = device_name(&device);
                return Ok((device, id.clone(), name));
            }
            None if lenient => warn!(
                %id,
                host = ?host.id(),
                "micrófono elegido no disponible; uso el predeterminado"
            ),
            None => return Err(CaptureError::DeviceNotFound(id.clone())),
        }
    }
    let device = host.default_input_device().ok_or(CaptureError::NoDevice)?;
    let id = device.id().map(|id| id.to_string()).unwrap_or_default();
    let name = device_name(&device);
    Ok((device, id, name))
}

fn open(
    host: &cpal::Host,
    choice: &DeviceChoice,
    events: &flume::Sender<SourceEvent>,
    err_tx: &flume::Sender<TaggedError>,
    generation: u64,
    active: &ActiveStream,
) -> Result<(cpal::Stream, StreamFormat, String, String), CaptureError> {
    let (device, id, name) = resolve_device(host, choice, true)?;
    let (stream, format) = open_device(&device, events, err_tx, generation, active)?;
    Ok((stream, format, name, id))
}

/// Builds (but does not start) an input stream on `device`.
fn open_device(
    device: &cpal::Device,
    events: &flume::Sender<SourceEvent>,
    err_tx: &flume::Sender<TaggedError>,
    generation: u64,
    active: &ActiveStream,
) -> Result<(cpal::Stream, StreamFormat), CaptureError> {
    let name = device_name(device);
    let supported = device
        .default_input_config()
        .map_err(|e| CaptureError::from_cpal(&e))?;
    let config = supported.config();
    let format = StreamFormat {
        sample_rate: config.sample_rate,
        channels: config.channels,
    };
    let stream = match supported.sample_format() {
        SampleFormat::F32 => build::<f32>(device, config, events, err_tx, generation, active),
        SampleFormat::F64 => build::<f64>(device, config, events, err_tx, generation, active),
        SampleFormat::I8 => build::<i8>(device, config, events, err_tx, generation, active),
        SampleFormat::I16 => build::<i16>(device, config, events, err_tx, generation, active),
        SampleFormat::I32 => build::<i32>(device, config, events, err_tx, generation, active),
        SampleFormat::U8 => build::<u8>(device, config, events, err_tx, generation, active),
        SampleFormat::U16 => build::<u16>(device, config, events, err_tx, generation, active),
        SampleFormat::U32 => build::<u32>(device, config, events, err_tx, generation, active),
        other => return Err(CaptureError::UnsupportedFormat(format!("{other:?}"))),
    }
    .map_err(|e| CaptureError::from_cpal(&e))?;
    info!(device = %name, rate = format.sample_rate, channels = format.channels, "stream de micrófono listo");
    Ok((stream, format))
}

/// Whether the stream of `generation` is the one allowed to deliver audio.
fn is_active(active: &AtomicU64, generation: u64) -> bool {
    active.load(Ordering::Relaxed) == generation
}

fn build<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    events: &flume::Sender<SourceEvent>,
    err_tx: &flume::Sender<TaggedError>,
    generation: u64,
    active: &ActiveStream,
) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let events = events.clone();
    let err_tx = err_tx.clone();
    let active = Arc::clone(active);
    device.build_input_stream::<T, _, _>(
        config,
        move |data: &[T], _info| {
            // A stream that was already replaced must not send audio any more.
            if !is_active(&active, generation) {
                return;
            }
            let samples: Vec<f32> = data
                .iter()
                .map(|s| <f32 as Sample>::from_sample(*s))
                .collect();
            let _ = events.send(SourceEvent::Samples(samples));
        },
        move |err| {
            let _ = err_tx.send((generation, err));
        },
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(
        id: &str,
        name: &str,
        kind: DeviceKind,
        direction: DeviceDirection,
    ) -> DeviceCandidate {
        DeviceCandidate {
            id: id.into(),
            name: name.into(),
            kind,
            direction,
            is_default: false,
        }
    }

    fn ids(devices: &[InputDevice]) -> Vec<&str> {
        devices.iter().map(|device| device.id.as_str()).collect()
    }

    #[test]
    fn only_the_active_stream_generation_may_deliver_audio() {
        // S21/S3: after a switch (or a reconnection) the stream that was
        // replaced stops feeding the recorder, so two devices never mix.
        let active = AtomicU64::new(0);
        assert!(is_active(&active, 0));
        assert!(!is_active(&active, 1));
        active.store(1, Ordering::Relaxed);
        assert!(is_active(&active, 1));
        assert!(!is_active(&active, 0));
    }

    #[test]
    fn sinks_and_monitors_are_not_offered_as_microphones() {
        let candidates = vec![
            candidate(
                "pipewire:sink_default",
                "default_sink",
                DeviceKind::Other,
                DeviceDirection::Duplex,
            ),
            candidate(
                "pipewire:alsa_output.usb-audio.analog-stereo",
                "Estéreo analógico",
                DeviceKind::Speaker,
                DeviceDirection::Duplex,
            ),
            candidate(
                "pipewire:alsa_output.hdmi-stereo",
                "HDMI 2",
                DeviceKind::Speaker,
                DeviceDirection::Output,
            ),
            candidate(
                "pipewire:alsa_input.monitor",
                "Monitor de la salida",
                DeviceKind::Other,
                DeviceDirection::Input,
            ),
            candidate(
                "pipewire:alsa_input.usb-mic",
                "HyperX QuadCast S",
                DeviceKind::Microphone,
                DeviceDirection::Input,
            ),
        ];
        let devices = selectable_input_devices(candidates);
        assert_eq!(ids(&devices), vec!["pipewire:alsa_input.usb-mic"]);
    }

    #[test]
    fn input_devices_are_kept_including_duplex_headsets() {
        let candidates = vec![
            candidate(
                "pipewire:alsa_input.usb-mic",
                "Micrófono USB",
                DeviceKind::Microphone,
                DeviceDirection::Input,
            ),
            candidate(
                "pipewire:bluez-headset",
                "Auriculares con micrófono",
                DeviceKind::Headset,
                DeviceDirection::Duplex,
            ),
            candidate(
                "pipewire:unknown-input",
                "Micrófono desconocido",
                DeviceKind::Other,
                DeviceDirection::Input,
            ),
        ];
        let devices = selectable_input_devices(candidates);
        assert_eq!(
            ids(&devices),
            vec![
                "pipewire:alsa_input.usb-mic",
                "pipewire:bluez-headset",
                "pipewire:unknown-input"
            ]
        );
    }

    #[test]
    fn the_system_default_is_listed_first() {
        let mut default = candidate(
            "pipewire:input_default",
            "default_input",
            DeviceKind::Other,
            DeviceDirection::Input,
        );
        default.is_default = true;
        let candidates = vec![
            candidate(
                "pipewire:alsa_input.usb-mic",
                "Micrófono USB",
                DeviceKind::Microphone,
                DeviceDirection::Input,
            ),
            default,
            candidate(
                "pipewire:alsa_input.internal",
                "Micrófono interno",
                DeviceKind::Microphone,
                DeviceDirection::Input,
            ),
        ];
        let devices = selectable_input_devices(candidates);
        assert_eq!(
            ids(&devices),
            vec![
                "pipewire:input_default",
                "pipewire:alsa_input.usb-mic",
                "pipewire:alsa_input.internal"
            ]
        );
        assert!(devices[0].is_default);
    }

    #[test]
    fn output_id_without_a_description_is_filtered_by_name() {
        let candidates = vec![
            candidate(
                "pipewire:alsa_output.pci-0000_08_00.4.iec958-stereo",
                "Estéreo digital (IEC958)",
                DeviceKind::Other,
                DeviceDirection::Input,
            ),
            candidate(
                "pipewire:alsa_input.usb-mic",
                "Micrófono USB",
                DeviceKind::Other,
                DeviceDirection::Input,
            ),
        ];
        assert_eq!(
            ids(&selectable_input_devices(candidates)),
            vec!["pipewire:alsa_input.usb-mic"]
        );
    }
}
