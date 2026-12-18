#![allow(clippy::expect_used)]
//! Independent verifier probes for S3: old recordings must still load.

use std::f32::consts::PI;
use std::path::Path;

use eco_transcribe::audio::load_for_whisper;

fn write_float_stereo_48k(path: &Path, seconds: f32, freq: f32) {
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 48_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(path, spec).expect("create");
    let frames = (48_000.0 * seconds) as usize;
    for i in 0..frames {
        let value = 0.5 * (2.0 * PI * freq * i as f32 / 48_000.0).sin();
        writer.write_sample(value).expect("left");
        writer.write_sample(value).expect("right");
    }
    writer.finalize().expect("finalize");
}

#[test]
fn s3_an_old_float_stereo_48k_recording_still_loads_as_16k_mono() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("viejo.wav");
    write_float_stereo_48k(&path, 1.0, 440.0);
    let samples = load_for_whisper(&path).expect("load old recording");
    assert!(
        (samples.len() as i64 - 16_000).abs() <= 2,
        "len = {}",
        samples.len()
    );
    let crossings = samples
        .windows(2)
        .filter(|w| (w[0] < 0.0) != (w[1] < 0.0))
        .count();
    assert!((870..=890).contains(&crossings), "crossings = {crossings}");
    let peak = samples.iter().fold(0.0_f32, |acc, s| acc.max(s.abs()));
    assert!((peak - 0.5).abs() < 0.05, "peak = {peak}");
}

#[test]
fn s3_a_new_int16_mono_16k_recording_loads_unchanged() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("nuevo.wav");
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 16_000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(&path, spec).expect("create");
    let written: Vec<i16> = vec![0, 16_384, -16_384, 32_767, -32_768];
    for sample in &written {
        writer.write_sample(*sample).expect("write");
    }
    writer.finalize().expect("finalize");
    let samples = load_for_whisper(&path).expect("load");
    assert_eq!(samples.len(), written.len());
    assert!((samples[1] - 0.5).abs() < 0.001);
    assert!((samples[3] - 1.0).abs() < 0.001);
    assert!((samples[4] + 1.0).abs() < 0.001);
}

#[test]
fn s3_a_missing_recording_is_reported() {
    assert!(load_for_whisper(Path::new("/no/existe/eco.wav")).is_err());
}
