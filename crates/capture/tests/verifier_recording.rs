#![allow(clippy::expect_used)]
//! Independent verifier probes for S3: mono 16 kHz 16-bit WAV recordings.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eco_capture::{AudioSource, CaptureError, Recorder, SourceEvent, StreamFormat};

type Slot = Arc<Mutex<Option<flume::Sender<SourceEvent>>>>;

/// A fake microphone whose format and event script the probe controls.
struct ProbeSource {
    format: StreamFormat,
    script: Vec<SourceEvent>,
    slot: Slot,
    sender: Option<flume::Sender<SourceEvent>>,
}

impl ProbeSource {
    fn new(format: StreamFormat, script: Vec<SourceEvent>) -> (Self, Slot) {
        let slot: Slot = Arc::new(Mutex::new(None));
        (
            Self {
                format,
                script,
                slot: Arc::clone(&slot),
                sender: None,
            },
            slot,
        )
    }

    fn live(format: StreamFormat) -> (Self, Slot) {
        Self::new(format, Vec::new())
    }
}

impl AudioSource for ProbeSource {
    fn name(&self) -> String {
        "probe-mic".into()
    }

    fn start(&mut self, events: flume::Sender<SourceEvent>) -> Result<StreamFormat, CaptureError> {
        for event in self.script.drain(..) {
            events.send(event).expect("script");
        }
        if let Ok(mut slot) = self.slot.lock() {
            *slot = Some(events.clone());
        }
        self.sender = Some(events);
        Ok(self.format)
    }

    fn stop(&mut self) {
        self.sender = None;
        if let Ok(mut slot) = self.slot.lock() {
            *slot = None;
        }
    }
}

fn device(slot: &Slot) -> flume::Sender<SourceEvent> {
    slot.lock().expect("slot").clone().expect("sender")
}

fn read_wav(path: &Path) -> (hound::WavSpec, Vec<i16>) {
    let mut reader = hound::WavReader::open(path).expect("open wav");
    let spec = reader.spec();
    let samples = reader
        .samples::<i16>()
        .map(|s| s.expect("sample"))
        .collect();
    (spec, samples)
}

fn record(
    path: &Path,
    format: StreamFormat,
    script: Vec<SourceEvent>,
) -> eco_capture::RecordingSummary {
    let (source, _slot) = ProbeSource::new(format, script);
    let (tx, _rx) = flume::unbounded();
    let recorder = Recorder::start(Box::new(source), path, tx).expect("start");
    recorder.stop().expect("stop")
}

const STEREO_48K: StreamFormat = StreamFormat {
    sample_rate: 48_000,
    channels: 2,
};

#[test]
fn s3_header_is_mono_16k_16bit_int_and_the_duration_survives() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("dos-segundos.wav");
    let summary = record(
        &path,
        STEREO_48K,
        vec![SourceEvent::Samples(vec![0.25; 48_000 * 2 * 2])],
    );
    let (spec, samples) = read_wav(&path);
    assert_eq!(spec.sample_format, hound::SampleFormat::Int);
    assert_eq!(spec.channels, 1, "mono");
    assert_eq!(spec.sample_rate, 16_000, "16 kHz");
    assert_eq!(spec.bits_per_sample, 16, "16 bits");
    assert_eq!(summary.frames, 32_000);
    assert_eq!(summary.duration, Duration::from_secs(2));
    assert_eq!(
        samples.len() as u64,
        summary.frames,
        "file and summary agree"
    );
    let bytes = std::fs::metadata(&path).expect("metadata").len();
    assert_eq!(bytes, 44 + 2 * 32_000, "2 bytes per 16-bit sample");
    // ~115 MB per hour, not ~1.4 GB.
    let per_hour = bytes_per_hour(bytes, 2.0);
    assert_eq!(per_hour, 115_279_200, "~115 MB/h, not ~1,4 GB/h");
}

fn bytes_per_hour(bytes: u64, seconds: f64) -> u64 {
    (bytes as f64 * 3600.0 / seconds) as u64
}

#[test]
fn s3_odd_chunks_lose_nothing_and_the_tail_flushes_on_stop() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("cola.wav");
    // 65_760 frames at 48 kHz = 1,37 s → 21_920 frames at 16 kHz.
    let total = 65_760_usize;
    let chunk = vec![0.1_f32; 997 * 2];
    let mut script = Vec::new();
    let mut sent = 0_usize;
    while sent < total {
        let take = (total - sent).min(997);
        let mut samples = Vec::with_capacity(take * 2);
        for _ in 0..take * 2 {
            samples.push(chunk[samples.len() % chunk.len()]);
        }
        script.push(SourceEvent::Samples(samples));
        sent += take;
    }
    let summary = record(&path, STEREO_48K, script);
    let (_, samples) = read_wav(&path);
    assert_eq!(summary.frames, 21_920, "1,37 s at 16 kHz");
    assert_eq!(samples.len(), 21_920, "the resampler tail is not dropped");
}

#[test]
fn s3_a_live_format_change_keeps_one_file_and_both_segments() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("cambio.wav");
    let script = vec![
        SourceEvent::Samples(vec![0.1; 48_000 * 2]),
        SourceEvent::FormatChanged(StreamFormat {
            sample_rate: 44_100,
            channels: 1,
        }),
        SourceEvent::Samples(vec![0.3; 44_100]),
    ];
    let summary = record(&path, STEREO_48K, script);
    let (spec, samples) = read_wav(&path);
    assert_eq!(spec.channels, 1);
    assert_eq!(spec.sample_rate, 16_000);
    assert!(
        (summary.frames as i64 - 32_000).abs() <= 2,
        "1 s + 1 s → {} frames",
        summary.frames
    );
    assert_eq!(samples.len() as u64, summary.frames);
    let mean = |from: usize, to: usize| {
        let sum: f64 = samples[from..to].iter().map(|s| f64::from(*s)).sum();
        (sum / (to - from) as f64 / 32_767.0).abs()
    };
    assert!(
        (mean(1_000, 15_000) - 0.1).abs() < 0.01,
        "before the change"
    );
    assert!(
        (mean(17_000, 31_000) - 0.3).abs() < 0.01,
        "after the change"
    );
}

#[test]
fn s3_a_reconnection_keeps_one_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("reconexion.wav");
    let script = vec![
        SourceEvent::Samples(vec![0.1; 48_000 * 2]),
        SourceEvent::Lost("desconectado".into()),
        SourceEvent::FormatChanged(StreamFormat {
            sample_rate: 44_100,
            channels: 1,
        }),
        SourceEvent::Recovered {
            device: "USB".into(),
        },
        SourceEvent::Samples(vec![0.2; 44_100]),
    ];
    let summary = record(&path, STEREO_48K, script);
    assert_eq!(summary.reconnections, 1);
    assert_eq!(summary.error, None);
    let (spec, samples) = read_wav(&path);
    assert_eq!(spec.sample_rate, 16_000);
    assert!(
        (samples.len() as i64 - 32_000).abs() <= 2,
        "frames = {}",
        samples.len()
    );
    assert_eq!(samples.len() as u64, summary.frames);
}

#[test]
fn s3_a_long_stream_does_not_drift_in_duration() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("diez-segundos.wav");
    let mut script = Vec::new();
    for _ in 0..100 {
        script.push(SourceEvent::Samples(vec![0.1; 4_800 * 2]));
    }
    let summary = record(&path, STEREO_48K, script);
    let (_, samples) = read_wav(&path);
    assert!(
        (summary.frames as i64 - 160_000).abs() <= 2,
        "10 s → {} frames",
        summary.frames
    );
    assert_eq!(samples.len() as u64, summary.frames);
}

#[test]
fn s3_loud_input_is_clamped_instead_of_wrapping() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("picos.wav");
    let summary = record(
        &path,
        StreamFormat {
            sample_rate: 16_000,
            channels: 1,
        },
        vec![SourceEvent::Samples(vec![
            2.0,
            -2.0,
            1.0,
            -1.0,
            f32::NAN,
            0.0,
        ])],
    );
    let (_, samples) = read_wav(&path);
    assert_eq!(summary.error, None);
    // Clamped to the i16 range: -2.0 saturates at i16::MIN, never wraps to +.
    assert_eq!(samples, vec![32_767, -32_768, 32_767, -32_767, 0, 0]);
}

#[test]
fn s3_the_header_is_refreshed_while_recording_so_a_crash_leaves_a_playable_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("en-vivo.wav");
    let (source, slot) = ProbeSource::live(STEREO_48K);
    let (tx, _rx) = flume::unbounded();
    let recorder = Recorder::start(Box::new(source), &path, tx).expect("start");
    let events = device(&slot);
    for _ in 0..3 {
        events
            .send(SourceEvent::Samples(vec![0.2; 48_000 * 2]))
            .expect("push");
    }
    let mut waited = 0;
    while recorder.audio_duration() < Duration::from_secs(2) && waited < 2_000 {
        std::thread::sleep(Duration::from_millis(10));
        waited += 10;
    }
    assert!(recorder.audio_duration() >= Duration::from_secs(2));
    // Read the file as a player would, while the recorder is still running.
    let (spec, samples) = read_wav(&path);
    assert_eq!(spec.channels, 1);
    assert_eq!(spec.sample_rate, 16_000);
    assert_eq!(spec.bits_per_sample, 16);
    assert!(
        samples.len() >= 16_000,
        "the header already covers the flushed audio: {} samples",
        samples.len()
    );
    drop(events);
    let summary = recorder.stop().expect("stop");
    let (_, samples) = read_wav(&path);
    assert_eq!(samples.len() as u64, summary.frames);
    assert_eq!(summary.frames, 48_000, "3 s");
}

#[test]
fn s3_the_level_meter_still_follows_the_device_signal() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("nivel.wav");
    let (source, slot) = ProbeSource::live(STEREO_48K);
    let (tx, _rx) = flume::unbounded();
    let recorder = Recorder::start(Box::new(source), &path, tx).expect("start");
    device(&slot)
        .send(SourceEvent::Samples(vec![1.0; 48_000 * 2]))
        .expect("push");
    let mut waited = 0;
    while recorder.level() < 1.0 && waited < 2_000 {
        std::thread::sleep(Duration::from_millis(10));
        waited += 10;
    }
    assert_eq!(recorder.level(), 1.0);
    recorder.stop().expect("stop");
}

#[test]
fn s3_a_16k_mono_device_is_written_unchanged() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("directo.wav");
    let input: Vec<f32> = (0..1_000).map(|i| (i as f32 / 1_000.0) - 0.5).collect();
    let summary = record(
        &path,
        StreamFormat {
            sample_rate: 16_000,
            channels: 1,
        },
        vec![SourceEvent::Samples(input.clone())],
    );
    let (_, samples) = read_wav(&path);
    assert_eq!(summary.frames, 1_000);
    assert_eq!(samples.len(), 1_000);
    for (written, want) in samples.iter().zip(&input) {
        let expected = (want * 32_767.0).round();
        assert!((f32::from(*written) - expected).abs() <= 1.0);
    }
}

#[test]
fn s3_the_recording_path_is_created_on_demand() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path: PathBuf = dir.path().join("sub").join("nuevo.wav");
    let summary = record(
        &path,
        STEREO_48K,
        vec![SourceEvent::Samples(vec![0.0; 48_000 * 2])],
    );
    assert!(path.exists());
    assert_eq!(summary.frames, 16_000);
}
