//! Loading recordings and converting them to Whisper's input format.

use std::path::Path;

use crate::TranscribeError;

/// Reads a WAV (float or integer PCM) and returns 16 kHz mono `f32` samples.
pub fn load_for_whisper(path: &Path) -> Result<Vec<f32>, TranscribeError> {
    let mut reader = hound::WavReader::open(path)
        .map_err(|e| TranscribeError::Audio(format!("{}: {e}", path.display())))?;
    let spec = reader.spec();
    let samples: Result<Vec<f32>, hound::Error> = match spec.sample_format {
        hound::SampleFormat::Float => reader.samples::<f32>().collect(),
        hound::SampleFormat::Int => {
            let scale = 1.0 / (1_i64 << (spec.bits_per_sample.clamp(1, 32) - 1)) as f32;
            reader
                .samples::<i32>()
                .map(|s| s.map(|v| v as f32 * scale))
                .collect()
        }
    };
    let samples = samples.map_err(|e| TranscribeError::Audio(format!("{}: {e}", path.display())))?;
    eco_dsp::to_whisper_input(&samples, spec.channels, spec.sample_rate)
        .map_err(|e| TranscribeError::Audio(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_wav(path: &Path, spec: hound::WavSpec, frames: usize, value: f32) {
        let mut w = hound::WavWriter::create(path, spec).expect("create");
        for _ in 0..frames * usize::from(spec.channels) {
            match spec.sample_format {
                hound::SampleFormat::Float => w.write_sample(value).expect("write"),
                hound::SampleFormat::Int => w.write_sample((value * 32767.0) as i16).expect("write"),
            }
        }
        w.finalize().expect("finalize");
    }

    #[test]
    fn float_stereo_48k_becomes_16k_mono() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("a.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 48_000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        write_wav(&path, spec, 48_000, 0.25);
        let out = load_for_whisper(&path).expect("load");
        assert!((out.len() as i64 - 16_000).abs() <= 2, "len = {}", out.len());
    }

    #[test]
    fn int16_mono_16k_is_scaled_to_unit_range() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("b.wav");
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        write_wav(&path, spec, 100, 0.5);
        let out = load_for_whisper(&path).expect("load");
        assert_eq!(out.len(), 100);
        assert!(out.iter().all(|s| (s - 0.5).abs() < 0.001));
    }

    #[test]
    fn missing_file_is_an_audio_error() {
        let err = load_for_whisper(Path::new("/nonexistent/eco.wav")).expect_err("must fail");
        assert!(matches!(err, TranscribeError::Audio(_)));
    }
}
