//! Loading recordings and converting them to Whisper's input format.

use std::path::Path;

use crate::TranscribeError;

/// Reads a WAV (float or integer PCM) and returns 16 kHz mono `f32` samples.
///
/// New recordings are already mono 16 kHz 16-bit (S3), so they are returned as
/// they are; older float files (stereo 48 kHz) are downmixed and resampled.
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
    let samples =
        samples.map_err(|e| TranscribeError::Audio(format!("{}: {e}", path.display())))?;
    if spec.channels == 1 && spec.sample_rate == eco_dsp::WHISPER_SAMPLE_RATE {
        return Ok(samples);
    }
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
                hound::SampleFormat::Int => {
                    w.write_sample((value * 32767.0) as i16).expect("write")
                }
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
        assert!(
            (out.len() as i64 - 16_000).abs() <= 2,
            "len = {}",
            out.len()
        );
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
    fn new_format_is_read_unchanged_without_resampling() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("c.wav");
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let written = [
            0_i16, 8_192, -8_192, 16_384, -16_384, 32_767, -32_768, 1, -1,
        ];
        let mut w = hound::WavWriter::create(&path, spec).expect("create");
        for sample in written {
            w.write_sample(sample).expect("write");
        }
        w.finalize().expect("finalize");

        let out = load_for_whisper(&path).expect("load");
        let decoded: Vec<f32> = written.iter().map(|s| f32::from(*s) / 32_768.0).collect();
        assert_eq!(
            out, decoded,
            "el formato nuevo se lee tal cual, sin remuestrear"
        );
        // Same values the generic conversion path returns for this input, so
        // recordings made before S3 keep loading exactly as they did.
        let generic = eco_dsp::to_whisper_input(&decoded, 1, 16_000).expect("convert");
        assert_eq!(
            out, generic,
            "el atajo no cambia el resultado de la conversión"
        );
    }

    #[test]
    fn missing_file_is_an_audio_error() {
        let err = load_for_whisper(Path::new("/nonexistent/eco.wav")).expect_err("must fail");
        assert!(matches!(err, TranscribeError::Audio(_)));
    }
}
