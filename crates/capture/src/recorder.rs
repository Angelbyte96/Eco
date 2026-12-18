//! Session recorder: one mono 16 kHz 16-bit WAV per dictation (S3).

use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use eco_dsp::{StreamResampler, to_i16};
use tracing::{error, info, warn};

use crate::{AudioSource, CaptureError, DeviceChoice, SourceEvent, StreamFormat};

/// Format every recording is written in: mono, 16 kHz, 16-bit PCM (S3).
///
/// This is exactly what Whisper consumes, so transcription reads a new file
/// without resampling. A minute weighs ~1,92 MB (~115 MB per hour) instead of
/// ~23 MB/min for the device's stereo 48 kHz float stream.
pub const SESSION_FORMAT: StreamFormat = StreamFormat {
    sample_rate: eco_dsp::WHISPER_SAMPLE_RATE,
    channels: 1,
};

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
    /// Format written to disk (always [`SESSION_FORMAT`]).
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
/// The file is always [`SESSION_FORMAT`]: mono, 16 kHz, 16-bit PCM. The device
/// keeps capturing at its own rate and channels, and every chunk is downmixed,
/// resampled to 16 kHz and clamped into 16 bits as it arrives, so the audio is
/// still written live (a crash loses nothing) and the header is refreshed about
/// every second. When the device comes back with another format (reconnection
/// or live microphone switch, S3/S21) the same conversion applies, so the file
/// stays one continuous mono 16 kHz recording.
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
        let converter = match Converter::new(format) {
            Ok(converter) => converter,
            Err(err) => {
                source.stop();
                return Err(err);
            }
        };
        let wav = match create_wav(path) {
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
            .spawn(move || write_loop(&rx, wav, path, converter, &writer_shared, &notify));
        let writer = match spawned {
            Ok(handle) => handle,
            Err(err) => {
                source.stop();
                return Err(CaptureError::Internal(err.to_string()));
            }
        };
        info!(
            rate = format.sample_rate,
            channels = format.channels,
            "grabación iniciada"
        );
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
        frames_to_duration(
            self.shared.frames.load(Ordering::Relaxed),
            SESSION_FORMAT.sample_rate,
        )
    }

    /// Format the microphone is delivering right now.
    ///
    /// It is not the file's format: the WAV is always [`SESSION_FORMAT`].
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
            Some(handle) => handle.join().map_err(|_| {
                CaptureError::Internal("el hilo del archivo WAV terminó con pánico".into())
            }),
            None => Err(CaptureError::Internal(
                "la grabación ya estaba detenida".into(),
            )),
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

fn create_wav(path: &Path) -> Result<WavWriter, CaptureError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| CaptureError::from_io(&e))?;
    }
    let spec = hound::WavSpec {
        channels: SESSION_FORMAT.channels,
        sample_rate: SESSION_FORMAT.sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    hound::WavWriter::create(path, spec).map_err(CaptureError::from_wav)
}

fn frames_to_duration(frames: u64, rate: u32) -> Duration {
    if rate == 0 {
        return Duration::ZERO;
    }
    Duration::from_secs_f64(frames as f64 / f64::from(rate))
}

/// Converts whatever a device delivers to the session format: mono 16 kHz.
///
/// Downmixing happens before resampling because the file has one channel; a
/// device that already delivers 16 kHz keeps only the downmix.
struct Converter {
    from: StreamFormat,
    resampler: Option<StreamResampler>,
}

impl Converter {
    fn new(from: StreamFormat) -> Result<Self, CaptureError> {
        let resampler = if from.sample_rate == SESSION_FORMAT.sample_rate {
            None
        } else {
            Some(
                StreamResampler::new(
                    from.sample_rate,
                    SESSION_FORMAT.sample_rate,
                    SESSION_FORMAT.channels,
                )
                .map_err(|e| CaptureError::Internal(e.to_string()))?,
            )
        };
        Ok(Self { from, resampler })
    }

    /// Format the device is delivering (the converter's input).
    fn input_format(&self) -> StreamFormat {
        self.from
    }

    /// Downmixes to mono and resamples to 16 kHz.
    fn push(&mut self, samples: &[f32]) -> Result<Vec<f32>, CaptureError> {
        let mono = eco_dsp::downmix_to_mono(samples, self.from.channels);
        match &mut self.resampler {
            Some(rs) => rs
                .push(&mono)
                .map_err(|e| CaptureError::Internal(e.to_string())),
            None => Ok(mono),
        }
    }

    /// Releases the resampler tail so the end of a segment is never lost.
    fn flush(&mut self) -> Result<Vec<f32>, CaptureError> {
        match &mut self.resampler {
            Some(rs) => rs
                .flush()
                .map_err(|e| CaptureError::Internal(e.to_string())),
            None => Ok(Vec::new()),
        }
    }
}

fn write_loop(
    rx: &flume::Receiver<SourceEvent>,
    mut wav: WavWriter,
    path: PathBuf,
    mut converter: Converter,
    shared: &Shared,
    notify: &flume::Sender<RecorderEvent>,
) -> RecordingSummary {
    let channels = u64::from(SESSION_FORMAT.channels);
    let flush_every = u64::from(SESSION_FORMAT.sample_rate) * FLUSH_EVERY_SECONDS;
    let mut frames = 0_u64;
    let mut since_flush = 0_u64;
    let mut reconnections = 0_u32;
    let mut failure: Option<CaptureError> = None;

    let write = |wav: &mut WavWriter,
                 samples: &[f32],
                 frames: &mut u64,
                 since_flush: &mut u64|
     -> Result<(), CaptureError> {
        for &s in samples {
            // Clamping keeps a loud peak in range instead of wrapping around (S3).
            wav.write_sample(to_i16(s))
                .map_err(CaptureError::from_wav)?;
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
                converter
                    .push(&samples)
                    .and_then(|mono| write(&mut wav, &mono, &mut frames, &mut since_flush))
            }
            SourceEvent::FormatChanged(new_format) => converter
                .flush()
                .and_then(|tail| write(&mut wav, &tail, &mut frames, &mut since_flush))
                .and_then(|()| {
                    if new_format != converter.input_format() {
                        warn!(
                            ?new_format,
                            session = ?SESSION_FORMAT,
                            "el dispositivo cambió de formato; lo convierto a mono 16 kHz"
                        );
                        converter = Converter::new(new_format)?;
                    }
                    Ok(())
                }),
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

    if failure.is_none() {
        // Flush the resampler tail: nothing captured at the end is dropped.
        if let Err(err) = converter
            .flush()
            .and_then(|tail| write(&mut wav, &tail, &mut frames, &mut since_flush))
        {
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
        format: SESSION_FORMAT,
        frames,
        duration: frames_to_duration(frames, SESSION_FORMAT.sample_rate),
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
            Self {
                format,
                script,
                sender: None,
            }
        }
    }

    impl AudioSource for ScriptedSource {
        fn name(&self) -> String {
            "scripted".into()
        }
        fn start(
            &mut self,
            events: flume::Sender<SourceEvent>,
        ) -> Result<StreamFormat, CaptureError> {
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
        fn start(
            &mut self,
            events: flume::Sender<SourceEvent>,
        ) -> Result<StreamFormat, CaptureError> {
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
        fn start(
            &mut self,
            _events: flume::Sender<SourceEvent>,
        ) -> Result<StreamFormat, CaptureError> {
            Err(CaptureError::NoDevice)
        }
        fn stop(&mut self) {}
    }

    /// Opens a recording: its header spec and its 16-bit samples.
    fn read_wav(path: &Path) -> (hound::WavSpec, Vec<i16>) {
        let mut reader = hound::WavReader::open(path).expect("open wav");
        let spec = reader.spec();
        assert_eq!(
            spec.sample_format,
            hound::SampleFormat::Int,
            "la grabación se escribe como PCM entero"
        );
        let samples = reader
            .samples::<i16>()
            .map(|s| s.expect("sample"))
            .collect();
        (spec, samples)
    }

    /// S3: every file is mono, 16 kHz, 16-bit PCM.
    fn assert_session_spec(spec: &hound::WavSpec) {
        assert_eq!(spec.channels, 1, "el archivo es mono");
        assert_eq!(spec.sample_rate, 16_000, "el archivo es de 16 kHz");
        assert_eq!(spec.bits_per_sample, 16, "el archivo es de 16 bits");
    }

    /// Amplitude expressed in 16-bit sample units.
    fn pcm(value: f32) -> f32 {
        value * f32::from(i16::MAX)
    }

    fn assert_all_near(samples: &[i16], value: f32, tolerance: f32, what: &str) {
        let expected = pcm(value);
        let bad = samples
            .iter()
            .enumerate()
            .find(|(_, s)| (f32::from(**s) - expected).abs() > tolerance);
        assert!(bad.is_none(), "{what}: {bad:?} no está cerca de {expected}");
    }

    #[test]
    fn one_second_of_48k_stereo_becomes_one_second_of_mono_16k_16bit() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("rec.wav");
        let device = StreamFormat {
            sample_rate: 48_000,
            channels: 2,
        };
        let source =
            ScriptedSource::new(device, vec![SourceEvent::Samples(vec![0.25; 48_000 * 2])]);
        let (tx, _rx) = flume::unbounded();
        let recorder = Recorder::start(Box::new(source), &path, tx).expect("start");
        let summary = recorder.stop().expect("stop");

        assert_eq!(summary.error, None);
        assert_eq!(
            summary.frames, 16_000,
            "1 s de entrada son 1 s en el archivo"
        );
        assert_eq!(
            summary.duration,
            Duration::from_secs(1),
            "la duración se conserva"
        );
        assert_eq!(
            summary.format,
            StreamFormat {
                sample_rate: 16_000,
                channels: 1
            }
        );
        let (spec, samples) = read_wav(&path);
        assert_session_spec(&spec);
        assert!(
            (samples.len() as i64 - 16_000).abs() <= 2,
            "frames = {}",
            samples.len()
        );
        assert_all_near(
            &samples[100..15_900],
            0.25,
            3.0,
            "la señal constante sobrevive",
        );
    }

    #[test]
    fn switching_device_mid_recording_keeps_one_file_and_every_frame() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("rec.wav");
        let session = StreamFormat {
            sample_rate: 48_000,
            channels: 2,
        };
        let (source, switches, shared) = SwitchableSource::new(false, vec![session, session]);
        let (tx, _rx) = flume::unbounded();
        let mut recorder = Recorder::start(Box::new(source), &path, tx).expect("start");
        let events = device(&shared);
        events
            .send(SourceEvent::Samples(vec![0.1; 48_000 * 2]))
            .expect("pre-switch");

        let name = recorder
            .switch_device(DeviceChoice::Id("pipewire:usb-mic".into()))
            .expect("el cambio de micrófono funciona en vivo");
        assert_eq!(name, "mic-1");
        assert_eq!(recorder.device_name(), "mic-1");
        events
            .send(SourceEvent::Samples(vec![0.2; 48_000 * 2]))
            .expect("post-switch");
        drop(events);

        let summary = recorder.stop().expect("stop");
        assert_eq!(
            switches.lock().expect("switches").clone(),
            vec![DeviceChoice::Id("pipewire:usb-mic".into())]
        );
        assert_eq!(
            summary.frames, 32_000,
            "un solo archivo con 1 s + 1 s de audio"
        );
        assert_eq!(
            summary.error, None,
            "no se pierde audio al cambiar de dispositivo"
        );
        let (spec, samples) = read_wav(&path);
        assert_session_spec(&spec);
        assert!(
            (samples.len() as i64 - 32_000).abs() <= 2,
            "frames = {}",
            samples.len()
        );
        assert_all_near(
            &samples[1_000..15_000],
            0.1,
            3.0,
            "lo grabado antes del cambio",
        );
        assert_all_near(
            &samples[17_000..31_000],
            0.2,
            3.0,
            "el audio del dispositivo nuevo",
        );
    }

    #[test]
    fn switching_to_a_device_with_another_rate_and_channels_keeps_one_mono_16k_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("rec.wav");
        let session = StreamFormat {
            sample_rate: 48_000,
            channels: 2,
        };
        let other = StreamFormat {
            sample_rate: 44_100,
            channels: 1,
        };
        let (source, _switches, shared) = SwitchableSource::new(false, vec![session, other]);
        let (tx, _rx) = flume::unbounded();
        let mut recorder = Recorder::start(Box::new(source), &path, tx).expect("start");
        let events = device(&shared);
        events
            .send(SourceEvent::Samples(vec![0.1; 48_000 * 2]))
            .expect("pre-switch");

        recorder
            .switch_device(DeviceChoice::SystemDefault)
            .expect("cambio al predeterminado del sistema");
        events
            .send(SourceEvent::Samples(vec![0.3; 44_100]))
            .expect("post-switch");
        drop(events);

        let summary = recorder.stop().expect("stop");
        assert_eq!(summary.frames, 32_000, "1 s a 48 kHz + 1 s a 44,1 kHz mono");
        let (spec, samples) = read_wav(&path);
        assert_session_spec(&spec);
        assert!(
            (samples.len() as i64 - 32_000).abs() <= 2,
            "frames = {}",
            samples.len()
        );
        assert_all_near(&samples[1_000..15_000], 0.1, 3.0, "antes del cambio");
        assert_all_near(&samples[17_000..31_000], 0.3, 3.0, "después del cambio");
    }

    #[test]
    fn a_failed_switch_keeps_the_previous_device_and_reports_the_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("rec.wav");
        let session = StreamFormat {
            sample_rate: 16_000,
            channels: 1,
        };
        let (source, _switches, shared) = SwitchableSource::new(true, vec![session]);
        let (tx, _rx) = flume::unbounded();
        let mut recorder = Recorder::start(Box::new(source), &path, tx).expect("start");
        let events = device(&shared);
        events
            .send(SourceEvent::Samples(vec![0.4; 16_000]))
            .expect("pre-switch");

        let err = recorder
            .switch_device(DeviceChoice::Id("pipewire:roto".into()))
            .expect_err("el micrófono elegido no se pudo abrir");
        assert_eq!(err, CaptureError::NoDevice);
        assert_eq!(
            recorder.device_name(),
            "mic-0",
            "sigue con el dispositivo anterior"
        );
        events
            .send(SourceEvent::Samples(vec![0.4; 8_000]))
            .expect("sigue grabando");
        drop(events);

        let summary = recorder.stop().expect("stop");
        assert_eq!(
            summary.format,
            StreamFormat {
                sample_rate: 16_000,
                channels: 1
            }
        );
        assert_eq!(
            summary.frames, 24_000,
            "el audio posterior al fallo no se pierde"
        );
        let (spec, samples) = read_wav(&path);
        assert_session_spec(&spec);
        assert_eq!(samples.len(), 24_000);
        assert_all_near(&samples, 0.4, 1.0, "todo lo grabado");
    }

    #[test]
    fn writes_a_16k_mono_device_without_resampling() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("rec.wav");
        let device = StreamFormat {
            sample_rate: 16_000,
            channels: 1,
        };
        let chunk: Vec<f32> = (0..960).map(|i| (i as f32 / 960.0) - 0.5).collect();
        let source = ScriptedSource::new(
            device,
            vec![
                SourceEvent::Samples(chunk.clone()),
                SourceEvent::Samples(chunk.clone()),
            ],
        );
        let (tx, _rx) = flume::unbounded();
        let recorder = Recorder::start(Box::new(source), &path, tx).expect("start");
        let summary = recorder.stop().expect("stop");

        assert_eq!(summary.frames, 1_920);
        assert_eq!(summary.duration, Duration::from_millis(120));
        assert_eq!(summary.error, None);
        let (spec, samples) = read_wav(&path);
        assert_session_spec(&spec);
        let expected: Vec<f32> = [chunk.clone(), chunk]
            .concat()
            .iter()
            .map(|s| pcm(*s))
            .collect();
        assert_eq!(
            samples.len(),
            expected.len(),
            "no se inventan ni se pierden muestras"
        );
        for (written, want) in samples.iter().zip(&expected) {
            assert!(
                (f32::from(*written) - want).abs() <= 1.0,
                "muestra {written} fuera de 1 LSB de {want}"
            );
        }
    }

    #[test]
    fn out_of_range_input_is_clamped_instead_of_wrapping() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("rec.wav");
        let device = StreamFormat {
            sample_rate: 16_000,
            channels: 1,
        };
        let source = ScriptedSource::new(
            device,
            vec![SourceEvent::Samples(vec![
                2.0, -2.0, 1.5, -1.5, 0.0, 1.0, -1.0,
            ])],
        );
        let (tx, _rx) = flume::unbounded();
        let recorder = Recorder::start(Box::new(source), &path, tx).expect("start");
        let summary = recorder.stop().expect("stop");

        assert_eq!(summary.error, None);
        let (spec, samples) = read_wav(&path);
        assert_session_spec(&spec);
        assert_eq!(
            samples,
            vec![32_767, -32_768, 32_767, -32_768, 0, 32_767, -32_767]
        );
    }

    #[test]
    fn one_minute_of_48k_stereo_weighs_about_two_megabytes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("rec.wav");
        let device = StreamFormat {
            sample_rate: 48_000,
            channels: 2,
        };
        let source = ScriptedSource::new(
            device,
            vec![SourceEvent::Samples(vec![0.1; 48_000 * 2 * 60])],
        );
        let (tx, _rx) = flume::unbounded();
        let recorder = Recorder::start(Box::new(source), &path, tx).expect("start");
        let summary = recorder.stop().expect("stop");

        assert_eq!(summary.error, None);
        assert_eq!(summary.frames, 960_000, "un minuto a 16 kHz");
        // 960_000 frames × 2 bytes + the 44-byte WAV header.
        let bytes = std::fs::metadata(&path).expect("metadata").len();
        assert_eq!(
            bytes, 1_920_044,
            "un minuto ocupa {bytes} bytes (≈1,92 MB/min, ≈115 MB/h)"
        );
    }

    #[test]
    fn reconnection_with_new_format_keeps_one_mono_16k_file_and_audio() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("rec.wav");
        let session = StreamFormat {
            sample_rate: 48_000,
            channels: 2,
        };
        let after = StreamFormat {
            sample_rate: 44_100,
            channels: 1,
        };
        let script = vec![
            SourceEvent::Samples(vec![0.1; 48_000 * 2]), // 1 s before the loss
            SourceEvent::Lost("desconectado".into()),
            SourceEvent::FormatChanged(after),
            SourceEvent::Recovered {
                device: "USB".into(),
            },
            SourceEvent::Samples(vec![0.2; 44_100]), // 1 s after, mono 44.1 kHz
        ];
        let (tx, rx) = flume::unbounded();
        let recorder = Recorder::start(Box::new(ScriptedSource::new(session, script)), &path, tx)
            .expect("start");
        let summary = recorder.stop().expect("stop");

        assert_eq!(summary.reconnections, 1);
        assert_eq!(summary.frames, 32_000, "1 s + 1 s a 16 kHz");
        let events: Vec<_> = rx.drain().collect();
        assert_eq!(
            events,
            vec![
                RecorderEvent::DeviceLost("desconectado".into()),
                RecorderEvent::DeviceRecovered("USB".into()),
            ]
        );
        let (spec, samples) = read_wav(&path);
        assert_session_spec(&spec);
        assert!(
            (samples.len() as i64 - 32_000).abs() <= 2,
            "frames = {}",
            samples.len()
        );
        assert_all_near(
            &samples[1_000..15_000],
            0.1,
            3.0,
            "audio antes de perder el micrófono",
        );
        assert_all_near(
            &samples[17_000..31_000],
            0.2,
            3.0,
            "audio después de reconectar",
        );
    }

    #[test]
    fn level_reflects_the_captured_signal_not_the_file_format() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("rec.wav");
        let device = StreamFormat {
            sample_rate: 48_000,
            channels: 2,
        };
        let source = ScriptedSource::new(device, vec![SourceEvent::Samples(vec![1.0; 48_000 * 2])]);
        let (tx, _rx) = flume::unbounded();
        let recorder = Recorder::start(Box::new(source), &path, tx).expect("start");
        // Wait until the writer consumed the chunk.
        for _ in 0..200 {
            if recorder.audio_duration() > Duration::ZERO {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(recorder.level(), 1.0, "el medidor sigue la señal capturada");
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
        assert_eq!(
            CaptureError::from_wav(hound::Error::IoError(io)),
            CaptureError::DiskFull
        );
    }
}
