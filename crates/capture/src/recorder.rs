//! Lossless session recorder: one WAV at the source's initial native format.

use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use eco_dsp::StreamResampler;
use tracing::{error, info, warn};

use crate::{AudioSource, CaptureError, DeviceChoice, SourceEvent, StreamFormat};

/// Status changes reported while recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecorderEvent {
    DeviceLost(String),
    DeviceRecovered(String),
    /// Writing stopped (e.g. disk full). Audio written so far stays valid.
    Failed(CaptureError),
}

/// Result of a finished recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingSummary {
    pub path: PathBuf,
    pub format: StreamFormat,
    pub frames: u64,
    pub duration: Duration,
    pub reconnections: u32,
    /// Set when writing stopped early; the file still holds the audio up to that point.
    pub error: Option<CaptureError>,
}

struct Shared {
    level_bits: AtomicU32,
    frames: AtomicU64,
}

/// Records an [`AudioSource`] into a WAV file until [`Recorder::stop`].
///
/// The file keeps the source's initial native rate and channel count as
/// 32-bit float, so nothing is lost; derived formats (16 kHz mono for Whisper)
/// are computed from it later. If the device comes back with another format,
/// audio is converted to the session format so the file stays consistent.
pub struct Recorder {
    source: Box<dyn AudioSource>,
    writer: Option<JoinHandle<RecordingSummary>>,
    shared: Arc<Shared>,
    format: StreamFormat,
}

/// Flush the WAV header roughly every second so a crash leaves a playable file.
const FLUSH_EVERY_SECONDS: u64 = 1;

impl Recorder {
    pub fn start(
        mut source: Box<dyn AudioSource>,
        path: &Path,
        notify: flume::Sender<RecorderEvent>,
    ) -> Result<Self, CaptureError> {
        let (tx, rx) = flume::unbounded();
        let format = source.start(tx)?;
        let wav = match create_wav(path, format) {
            Ok(wav) => wav,
            Err(err) => {
                source.stop();
                return Err(err);
            }
        };
        let shared = Arc::new(Shared {
            level_bits: AtomicU32::new(0),
            frames: AtomicU64::new(0),
        });
        let writer_shared = Arc::clone(&shared);
        let path = path.to_path_buf();
        let spawned = thread::Builder::new()
            .name("eco-wav-writer".into())
            .spawn(move || write_loop(&rx, wav, path, format, &writer_shared, &notify));
        let writer = match spawned {
            Ok(handle) => handle,
            Err(err) => {
                source.stop();
                return Err(CaptureError::Internal(err.to_string()));
            }
        };
        info!(rate = format.sample_rate, channels = format.channels, "grabación iniciada");
        Ok(Self {
            source,
            writer: Some(writer),
            shared,
            format,
        })
    }

    /// Current input level in `[0, 1]` (the only value the UI polls live).
    pub fn level(&self) -> f32 {
        f32::from_bits(self.shared.level_bits.load(Ordering::Relaxed))
    }

    /// Recorded audio length so far.
    pub fn audio_duration(&self) -> Duration {
        frames_to_duration(self.shared.frames.load(Ordering::Relaxed), self.format.sample_rate)
    }

    pub fn format(&self) -> StreamFormat {
        self.format
    }

    pub fn device_name(&self) -> String {
        self.source.name()
    }

    /// Switches the running capture to another device (S21).
    ///
    /// Audio keeps flowing into the same WAV: the source announces the new
    /// format through [`SourceEvent::FormatChanged`] and the writer converts it
    /// to the session format, exactly like a reconnection (S3). On failure the
    /// previous device keeps recording and the error is returned.
    pub fn switch_device(&mut self, choice: DeviceChoice) -> Result<String, CaptureError> {
        self.source.switch_device(choice)
    }

    /// Stops capturing, writes the remaining audio and finalizes the file.
    pub fn stop(mut self) -> Result<RecordingSummary, CaptureError> {
        self.source.stop();
        match self.writer.take() {
            Some(handle) => handle
                .join()
                .map_err(|_| CaptureError::Internal("el hilo del archivo WAV terminó con pánico".into())),
            None => Err(CaptureError::Internal("la grabación ya estaba detenida".into())),
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.source.stop();
        if let Some(handle) = self.writer.take() {
            let _ = handle.join();
        }
    }
}

type WavWriter = hound::WavWriter<BufWriter<File>>;

fn create_wav(path: &Path, format: StreamFormat) -> Result<WavWriter, CaptureError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| CaptureError::from_io(&e))?;
    }
    let spec = hound::WavSpec {
        channels: format.channels,
        sample_rate: format.sample_rate,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    hound::WavWriter::create(path, spec).map_err(CaptureError::from_wav)
}

fn frames_to_duration(frames: u64, rate: u32) -> Duration {
    if rate == 0 {
        return Duration::ZERO;
    }
    Duration::from_secs_f64(frames as f64 / f64::from(rate))
}

/// Converts audio from a reconnected device back to the session format.
struct Converter {
    from: StreamFormat,
    resampler: Option<StreamResampler>,
}

impl Converter {
    fn new(from: StreamFormat, to: StreamFormat) -> Result<Self, CaptureError> {
        let resampler = if from.sample_rate == to.sample_rate {
            None
        } else {
            Some(
                StreamResampler::new(from.sample_rate, to.sample_rate, to.channels)
                    .map_err(|e| CaptureError::Internal(e.to_string()))?,
            )
        };
        Ok(Self { from, resampler })
    }

    fn push(&mut self, samples: &[f32], to: StreamFormat) -> Result<Vec<f32>, CaptureError> {
        let remapped = eco_dsp::remap_channels(samples, self.from.channels, to.channels);
        match &mut self.resampler {
            Some(rs) => rs.push(&remapped).map_err(|e| CaptureError::Internal(e.to_string())),
            None => Ok(remapped),
        }
    }

    fn flush(&mut self) -> Result<Vec<f32>, CaptureError> {
        match &mut self.resampler {
            Some(rs) => rs.flush().map_err(|e| CaptureError::Internal(e.to_string())),
            None => Ok(Vec::new()),
        }
    }
}

fn write_loop(
    rx: &flume::Receiver<SourceEvent>,
    mut wav: WavWriter,
    path: PathBuf,
    format: StreamFormat,
    shared: &Shared,
    notify: &flume::Sender<RecorderEvent>,
) -> RecordingSummary {
    let channels = u64::from(format.channels.max(1));
    let flush_every = u64::from(format.sample_rate) * FLUSH_EVERY_SECONDS;
    let mut frames = 0_u64;
    let mut since_flush = 0_u64;
    let mut reconnections = 0_u32;
    let mut converter: Option<Converter> = None;
    let mut failure: Option<CaptureError> = None;

    let write = |wav: &mut WavWriter, samples: &[f32], frames: &mut u64, since_flush: &mut u64| -> Result<(), CaptureError> {
        for &s in samples {
            wav.write_sample(s).map_err(CaptureError::from_wav)?;
        }
        let written = samples.len() as u64 / channels;
        *frames += written;
        *since_flush += written;
        shared.frames.store(*frames, Ordering::Relaxed);
        if *since_flush >= flush_every {
            wav.flush().map_err(CaptureError::from_wav)?;
            *since_flush = 0;
        }
        Ok(())
    };

    for event in rx.iter() {
        if failure.is_some() {
            continue; // keep draining so the source never blocks
        }
        let result = match event {
            SourceEvent::Samples(samples) => {
                shared
                    .level_bits
                    .store(eco_dsp::level(&samples).to_bits(), Ordering::Relaxed);
                let converted = match &mut converter {
                    Some(conv) => conv.push(&samples, format),
                    None => Ok(samples),
                };
                converted.and_then(|s| write(&mut wav, &s, &mut frames, &mut since_flush))
            }
            SourceEvent::FormatChanged(new_format) => {
                let tail = match converter.take() {
                    Some(mut conv) => conv.flush(),
                    None => Ok(Vec::new()),
                };
                tail.and_then(|t| write(&mut wav, &t, &mut frames, &mut since_flush))
                    .and_then(|()| {
                        if new_format != format {
                            warn!(?new_format, session = ?format, "el dispositivo cambió de formato; convierto al de la sesión");
                            converter = Some(Converter::new(new_format, format)?);
                        }
                        Ok(())
                    })
            }
            SourceEvent::Lost(reason) => {
                shared.level_bits.store(0, Ordering::Relaxed);
                let _ = notify.send(RecorderEvent::DeviceLost(reason));
                Ok(())
            }
            SourceEvent::Recovered { device } => {
                reconnections += 1;
                let _ = notify.send(RecorderEvent::DeviceRecovered(device));
                Ok(())
            }
        };
        if let Err(err) = result {
            error!(error = %err, "no se pudo seguir escribiendo el WAV");
            let _ = notify.send(RecorderEvent::Failed(err.clone()));
            failure = Some(err);
        }
    }

    if failure.is_none()
        && let Some(mut conv) = converter.take()
    {
        let tail = conv.flush();
        if let Err(err) = tail.and_then(|t| write(&mut wav, &t, &mut frames, &mut since_flush)) {
            failure = Some(err);
        }
    }
    if let Err(err) = wav.finalize() {
        let err = CaptureError::from_wav(err);
        error!(error = %err, "no se pudo cerrar el WAV");
        failure.get_or_insert(err);
    }
    shared.level_bits.store(0, Ordering::Relaxed);
    info!(frames, path = %path.display(), "grabación finalizada");
    RecordingSummary {
        path,
        format,
        frames,
        duration: frames_to_duration(frames, format.sample_rate),
        reconnections,
        error: failure,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// A source that delivers a fixed script of events and closes on `stop`.
    struct ScriptedSource {
        format: StreamFormat,
        script: Vec<SourceEvent>,
        sender: Option<flume::Sender<SourceEvent>>,
    }

    impl ScriptedSource {
        fn new(format: StreamFormat, script: Vec<SourceEvent>) -> Self {
            Self { format, script, sender: None }
        }
    }

    impl AudioSource for ScriptedSource {
        fn name(&self) -> String {
            "scripted".into()
        }
        fn start(&mut self, events: flume::Sender<SourceEvent>) -> Result<StreamFormat, CaptureError> {
            for event in self.script.drain(..) {
                events.send(event).expect("send");
            }
            self.sender = Some(events);
            Ok(self.format)
        }
        fn stop(&mut self) {
            self.sender = None;
        }
    }

    /// A stand-in microphone whose formats and switch outcomes the test scripts
    /// (S21). `start` hands the test a clone of the event sender so it can push
    /// audio from "the device" at the right moment.
    struct SwitchableSource {
        formats: Vec<StreamFormat>,
        switches: Arc<Mutex<Vec<DeviceChoice>>>,
        fail_switches: bool,
        sender: Option<flume::Sender<SourceEvent>>,
        shared: Arc<Mutex<Option<flume::Sender<SourceEvent>>>>,
        index: usize,
    }

    type SharedSender = Arc<Mutex<Option<flume::Sender<SourceEvent>>>>;

    impl SwitchableSource {
        fn new(
            fail_switches: bool,
            formats: Vec<StreamFormat>,
        ) -> (Self, Arc<Mutex<Vec<DeviceChoice>>>, SharedSender) {
            let switches = Arc::new(Mutex::new(Vec::new()));
            let shared: SharedSender = Arc::new(Mutex::new(None));
            let source = Self {
                formats,
                switches: Arc::clone(&switches),
                fail_switches,
                sender: None,
                shared: Arc::clone(&shared),
                index: 0,
            };
            (source, switches, shared)
        }

        fn format(&self) -> StreamFormat {
            self.formats[self.index]
        }

        fn emit(&self, event: SourceEvent) {
            if let Some(sender) = &self.sender {
                let _ = sender.send(event);
            }
        }
    }

    /// The test side of the fake device: pushes audio at the device's format.
    fn device(shared: &SharedSender) -> flume::Sender<SourceEvent> {
        shared
            .lock()
            .expect("shared")
            .clone()
            .expect("the source stored its sender on start")
    }

    impl AudioSource for SwitchableSource {
        fn name(&self) -> String {
            format!("mic-{}", self.index)
        }
        fn start(&mut self, events: flume::Sender<SourceEvent>) -> Result<StreamFormat, CaptureError> {
            if let Ok(mut slot) = self.shared.lock() {
                *slot = Some(events.clone());
            }
            self.sender = Some(events);
            Ok(self.format())
        }
        fn stop(&mut self) {
            self.sender = None;
            if let Ok(mut slot) = self.shared.lock() {
                *slot = None;
            }
        }
        fn switch_device(&mut self, choice: DeviceChoice) -> Result<String, CaptureError> {
            if let Ok(mut switches) = self.switches.lock() {
                switches.push(choice);
            }
            if self.fail_switches {
                return Err(CaptureError::NoDevice);
            }
            self.index = (self.index + 1).min(self.formats.len() - 1);
            self.emit(SourceEvent::FormatChanged(self.format()));
            Ok(self.name())
        }
    }

    struct FailingSource;

    impl AudioSource for FailingSource {
        fn name(&self) -> String {
            "none".into()
        }
        fn start(&mut self, _events: flume::Sender<SourceEvent>) -> Result<StreamFormat, CaptureError> {
            Err(CaptureError::NoDevice)
        }
        fn stop(&mut self) {}
    }

    fn read_wav(path: &Path) -> (hound::WavSpec, Vec<f32>) {
        let mut reader = hound::WavReader::open(path).expect("open wav");
        let spec = reader.spec();
        let samples = reader.samples::<f32>().map(|s| s.expect("sample")).collect();
        (spec, samples)
    }

    #[test]
    fn switching_device_mid_recording_keeps_one_file_and_every_frame() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("rec.wav");
        let session = StreamFormat { sample_rate: 48_000, channels: 2 };
        let (source, switches, shared) = SwitchableSource::new(false, vec![session, session]);
        let (tx, _rx) = flume::unbounded();
        let mut recorder = Recorder::start(Box::new(source), &path, tx).expect("start");
        let events = device(&shared);
        events.send(SourceEvent::Samples(vec![0.1; 48_000 * 2])).expect("pre-switch");

        let name = recorder
            .switch_device(DeviceChoice::Id("pipewire:usb-mic".into()))
            .expect("el cambio de micrófono funciona en vivo");
        assert_eq!(name, "mic-1");
        assert_eq!(recorder.device_name(), "mic-1");
        events.send(SourceEvent::Samples(vec![0.2; 48_000 * 2])).expect("post-switch");
        drop(events);

        let summary = recorder.stop().expect("stop");
        assert_eq!(
            switches.lock().expect("switches").clone(),
            vec![DeviceChoice::Id("pipewire:usb-mic".into())]
        );
        assert_eq!(summary.frames, 96_000, "un solo archivo con lo de antes y lo de después");
        assert_eq!(summary.error, None, "no se pierde audio al cambiar de dispositivo");
        let (spec, samples) = read_wav(&path);
        assert_eq!((spec.sample_rate, spec.channels), (48_000, 2));
        assert_eq!(samples.len(), 96_000 * 2);
        assert!(
            samples[..96_000].iter().all(|s| (*s - 0.1).abs() < 1e-6),
            "lo grabado antes del cambio queda intacto"
        );
        assert!(
            samples[96_000..].iter().all(|s| (*s - 0.2).abs() < 1e-6),
            "el audio del dispositivo nuevo llega al mismo archivo"
        );
    }

    #[test]
    fn switching_to_a_device_with_another_rate_and_channels_converts_to_the_session_format() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("rec.wav");
        let session = StreamFormat { sample_rate: 48_000, channels: 2 };
        let other = StreamFormat { sample_rate: 44_100, channels: 1 };
        let (source, _switches, shared) = SwitchableSource::new(false, vec![session, other]);
        let (tx, _rx) = flume::unbounded();
        let mut recorder = Recorder::start(Box::new(source), &path, tx).expect("start");
        let events = device(&shared);
        events.send(SourceEvent::Samples(vec![0.1; 48_000 * 2])).expect("pre-switch");

        recorder
            .switch_device(DeviceChoice::SystemDefault)
            .expect("cambio al predeterminado del sistema");
        events.send(SourceEvent::Samples(vec![0.3; 44_100])).expect("post-switch");
        drop(events);

        let summary = recorder.stop().expect("stop");
        assert_eq!(summary.frames, 96_000, "1 s + 1 s al formato de la sesión");
        let (spec, samples) = read_wav(&path);
        assert_eq!((spec.sample_rate, spec.channels), (48_000, 2));
        assert_eq!(samples.len(), 96_000 * 2);
        assert!(samples[..96_000].iter().all(|s| (*s - 0.1).abs() < 1e-6));
        let mid = samples[96_000 + 40_000];
        assert!((mid - 0.3).abs() < 0.01, "mid = {mid}");
    }

    #[test]
    fn a_failed_switch_keeps_the_previous_device_and_reports_the_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("rec.wav");
        let session = StreamFormat { sample_rate: 16_000, channels: 1 };
        let (source, _switches, shared) = SwitchableSource::new(true, vec![session]);
        let (tx, _rx) = flume::unbounded();
        let mut recorder = Recorder::start(Box::new(source), &path, tx).expect("start");
        let events = device(&shared);
        events.send(SourceEvent::Samples(vec![0.4; 16_000])).expect("pre-switch");

        let err = recorder
            .switch_device(DeviceChoice::Id("pipewire:roto".into()))
            .expect_err("el micrófono elegido no se pudo abrir");
        assert_eq!(err, CaptureError::NoDevice);
        assert_eq!(recorder.device_name(), "mic-0", "sigue con el dispositivo anterior");
        events.send(SourceEvent::Samples(vec![0.4; 8_000])).expect("sigue grabando");
        drop(events);

        let summary = recorder.stop().expect("stop");
        assert_eq!(summary.format, session);
        assert_eq!(summary.frames, 24_000, "el audio posterior al fallo no se pierde ni se convierte");
        let (spec, samples) = read_wav(&path);
        assert_eq!((spec.sample_rate, spec.channels), (16_000, 1));
        assert_eq!(samples.len(), 24_000);
        assert!(samples.iter().all(|s| (*s - 0.4).abs() < 1e-6));
    }

    #[test]
    fn writes_every_sample_losslessly_at_native_format() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("rec.wav");
        let format = StreamFormat { sample_rate: 48_000, channels: 2 };
        let chunk: Vec<f32> = (0..960).map(|i| (i as f32 / 960.0) - 0.5).collect();
        let source = ScriptedSource::new(
            format,
            vec![SourceEvent::Samples(chunk.clone()), SourceEvent::Samples(chunk.clone())],
        );
        let (tx, _rx) = flume::unbounded();
        let recorder = Recorder::start(Box::new(source), &path, tx).expect("start");
        let summary = recorder.stop().expect("stop");

        assert_eq!(summary.frames, 960);
        assert_eq!(summary.duration, Duration::from_millis(20));
        assert_eq!(summary.error, None);
        let (spec, samples) = read_wav(&path);
        assert_eq!(spec.sample_rate, 48_000);
        assert_eq!(spec.channels, 2);
        assert_eq!(spec.sample_format, hound::SampleFormat::Float);
        assert_eq!(samples, [chunk.clone(), chunk].concat());
    }

    #[test]
    fn reconnection_with_new_format_keeps_session_format_and_audio() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("rec.wav");
        let session = StreamFormat { sample_rate: 48_000, channels: 2 };
        let after = StreamFormat { sample_rate: 44_100, channels: 1 };
        let script = vec![
            SourceEvent::Samples(vec![0.1; 48_000 * 2]), // 1 s before the loss
            SourceEvent::Lost("desconectado".into()),
            SourceEvent::FormatChanged(after),
            SourceEvent::Recovered { device: "USB".into() },
            SourceEvent::Samples(vec![0.2; 44_100]), // 1 s after, mono 44.1 kHz
        ];
        let (tx, rx) = flume::unbounded();
        let recorder = Recorder::start(Box::new(ScriptedSource::new(session, script)), &path, tx)
            .expect("start");
        let summary = recorder.stop().expect("stop");

        assert_eq!(summary.reconnections, 1);
        assert_eq!(summary.frames, 96_000, "1 s + 1 s at 48 kHz");
        let events: Vec<_> = rx.drain().collect();
        assert_eq!(
            events,
            vec![
                RecorderEvent::DeviceLost("desconectado".into()),
                RecorderEvent::DeviceRecovered("USB".into()),
            ]
        );
        let (spec, samples) = read_wav(&path);
        assert_eq!((spec.sample_rate, spec.channels), (48_000, 2));
        assert_eq!(samples.len(), 96_000 * 2);
        assert!(samples[..96_000].iter().all(|s| (*s - 0.1).abs() < 1e-6), "pre-loss audio intact");
        // Steady-state of the resampled segment keeps the 0.2 level.
        let mid = samples[96_000 + 40_000];
        assert!((mid - 0.2).abs() < 0.01, "mid = {mid}");
    }

    #[test]
    fn level_reflects_last_chunk() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("rec.wav");
        let format = StreamFormat { sample_rate: 16_000, channels: 1 };
        let source = ScriptedSource::new(format, vec![SourceEvent::Samples(vec![1.0; 160])]);
        let (tx, _rx) = flume::unbounded();
        let recorder = Recorder::start(Box::new(source), &path, tx).expect("start");
        // Wait until the writer consumed the chunk.
        for _ in 0..200 {
            if recorder.audio_duration() > Duration::ZERO {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(recorder.level(), 1.0);
        recorder.stop().expect("stop");
    }

    #[test]
    fn source_failure_is_reported_and_no_file_is_created() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("rec.wav");
        let (tx, _rx) = flume::unbounded();
        let result = Recorder::start(Box::new(FailingSource), &path, tx);
        assert!(matches!(result, Err(CaptureError::NoDevice)));
        assert!(!path.exists());
    }

    #[test]
    fn storage_full_maps_to_disk_full() {
        let io = std::io::Error::from(std::io::ErrorKind::StorageFull);
        assert_eq!(CaptureError::from_io(&io), CaptureError::DiskFull);
        assert_eq!(CaptureError::from_wav(hound::Error::IoError(io)), CaptureError::DiskFull);
    }
}
