//! Audio signal helpers shared by capture and transcription.
//!
//! Everything works on interleaved `f32` samples in the range `[-1.0, 1.0]`.

use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::audioadapter_buffers::owned::InterleavedOwned;
use rubato::{Fft, FixedSync, Resampler};

/// Sample rate expected by Whisper.
pub const WHISPER_SAMPLE_RATE: u32 = 16_000;

/// Frames per resampler chunk. Large enough for good FFT efficiency, small
/// enough to keep streaming latency negligible.
const CHUNK_FRAMES: usize = 1024;

#[derive(Debug, thiserror::Error)]
pub enum DspError {
    #[error("frecuencia de muestreo inválida: {0} Hz")]
    InvalidRate(u32),
    #[error("número de canales inválido: {0}")]
    InvalidChannels(u16),
    #[error("error del remuestreador: {0}")]
    Resampler(String),
}

fn resampler_error(err: impl std::fmt::Display) -> DspError {
    DspError::Resampler(err.to_string())
}

/// Averages all channels of each frame into one mono sample.
pub fn downmix_to_mono(interleaved: &[f32], channels: u16) -> Vec<f32> {
    let channels = usize::from(channels.max(1));
    if channels == 1 {
        return interleaved.to_vec();
    }
    interleaved
        .chunks_exact(channels)
        .map(|frame| frame.iter().sum::<f32>() / channels as f32)
        .collect()
}

/// Converts interleaved audio from `from` channels to `to` channels.
///
/// Downmixing averages; upmixing copies the mono mix into every channel.
pub fn remap_channels(interleaved: &[f32], from: u16, to: u16) -> Vec<f32> {
    if from == to {
        return interleaved.to_vec();
    }
    let mono = downmix_to_mono(interleaved, from);
    if to <= 1 {
        return mono;
    }
    let to = usize::from(to);
    let mut out = Vec::with_capacity(mono.len() * to);
    for sample in mono {
        out.extend(std::iter::repeat_n(sample, to));
    }
    out
}

/// Resamples a complete mono clip from `from_hz` to `to_hz`.
pub fn resample_mono(input: &[f32], from_hz: u32, to_hz: u32) -> Result<Vec<f32>, DspError> {
    validate_rate(from_hz)?;
    validate_rate(to_hz)?;
    if from_hz == to_hz || input.is_empty() {
        return Ok(input.to_vec());
    }
    let mut resampler = Fft::<f32>::new(
        from_hz as usize,
        to_hz as usize,
        CHUNK_FRAMES,
        1,
        FixedSync::Input,
    )
    .map_err(resampler_error)?;
    let adapter = InterleavedSlice::new(input, 1, input.len()).map_err(resampler_error)?;
    let output = resampler
        .process_all(&adapter, input.len(), None)
        .map_err(resampler_error)?;
    Ok(output.take_data())
}

/// Converts one `f32` sample in `[-1.0, 1.0]` to 16-bit PCM.
///
/// Out-of-range input is clamped instead of wrapping around, which would turn a
/// loud peak into a loud click of the opposite sign (S3). `NaN` becomes silence.
pub fn to_i16(sample: f32) -> i16 {
    let scaled = (sample * f32::from(i16::MAX)).round();
    scaled.clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16
}

/// Downmixes and resamples interleaved audio to 16 kHz mono for Whisper.
pub fn to_whisper_input(
    interleaved: &[f32],
    channels: u16,
    sample_rate: u32,
) -> Result<Vec<f32>, DspError> {
    if channels == 0 {
        return Err(DspError::InvalidChannels(channels));
    }
    let mono = downmix_to_mono(interleaved, channels);
    resample_mono(&mono, sample_rate, WHISPER_SAMPLE_RATE)
}

fn validate_rate(rate: u32) -> Result<(), DspError> {
    if rate == 0 {
        Err(DspError::InvalidRate(rate))
    } else {
        Ok(())
    }
}

/// Incremental resampler for interleaved audio arriving in arbitrary chunk sizes.
///
/// Used when a reconnected device runs at a different rate than the
/// recording session, so the session file keeps a single sample rate.
pub struct StreamResampler {
    resampler: Fft<f32>,
    channels: usize,
    ratio: f64,
    pending: Vec<f32>,
    delay_to_skip: usize,
    frames_in: u64,
    frames_out: u64,
}

impl StreamResampler {
    pub fn new(from_hz: u32, to_hz: u32, channels: u16) -> Result<Self, DspError> {
        validate_rate(from_hz)?;
        validate_rate(to_hz)?;
        if channels == 0 {
            return Err(DspError::InvalidChannels(channels));
        }
        let resampler = Fft::<f32>::new(
            from_hz as usize,
            to_hz as usize,
            CHUNK_FRAMES,
            usize::from(channels),
            FixedSync::Input,
        )
        .map_err(resampler_error)?;
        let delay_to_skip = resampler.output_delay();
        Ok(Self {
            resampler,
            channels: usize::from(channels),
            ratio: f64::from(to_hz) / f64::from(from_hz),
            pending: Vec::new(),
            delay_to_skip,
            frames_in: 0,
            frames_out: 0,
        })
    }

    /// Feeds samples and returns every output sample that is ready.
    pub fn push(&mut self, interleaved: &[f32]) -> Result<Vec<f32>, DspError> {
        self.frames_in += (interleaved.len() / self.channels) as u64;
        self.pending.extend_from_slice(interleaved);
        let mut out = Vec::new();
        loop {
            let needed = self.resampler.input_frames_next() * self.channels;
            if self.pending.len() < needed {
                break;
            }
            let chunk: Vec<f32> = self.pending.drain(..needed).collect();
            self.process_chunk(&chunk, &mut out)?;
        }
        Ok(out)
    }

    /// Flushes buffered input, padding with silence, and trims the result to
    /// the exact expected length.
    pub fn flush(&mut self) -> Result<Vec<f32>, DspError> {
        let expected_total = (self.frames_in as f64 * self.ratio).round() as u64;
        let mut out = Vec::new();
        let needed = self.resampler.input_frames_next() * self.channels;
        // Process padded chunks until the delay line has released everything.
        let mut guard = 0;
        while self.frames_out < expected_total && guard < 8 {
            let mut chunk = std::mem::take(&mut self.pending);
            chunk.resize(needed, 0.0);
            self.process_chunk(&chunk, &mut out)?;
            guard += 1;
        }
        let excess = self.frames_out.saturating_sub(expected_total) as usize;
        let keep = out.len().saturating_sub(excess * self.channels);
        out.truncate(keep);
        self.frames_out = self.frames_out.min(expected_total);
        Ok(out)
    }

    fn process_chunk(&mut self, chunk: &[f32], out: &mut Vec<f32>) -> Result<(), DspError> {
        let frames_in = chunk.len() / self.channels;
        let input =
            InterleavedSlice::new(chunk, self.channels, frames_in).map_err(resampler_error)?;
        let max_out = self.resampler.output_frames_max();
        let mut output = InterleavedOwned::<f32>::new(0.0, self.channels, max_out);
        let (_, produced) = self
            .resampler
            .process_into_buffer(&input, &mut output, None)
            .map_err(resampler_error)?;
        let mut data = output.take_data();
        data.truncate(produced * self.channels);
        let skip = self.delay_to_skip.min(produced);
        self.delay_to_skip -= skip;
        let usable = &data[skip * self.channels..];
        self.frames_out += (usable.len() / self.channels) as u64;
        out.extend_from_slice(usable);
        Ok(())
    }
}

/// Quietest peak the level meter shows, in dBFS (below it reads as silence).
const LEVEL_FLOOR_DB: f32 = -50.0;
/// Peak that fills the level meter, in dBFS.
const LEVEL_CEILING_DB: f32 = -6.0;

/// Normalized signal level in `[0.0, 1.0]`, mapping peak dBFS from -50 dB to -6 dB.
///
/// The range covers speech (about -40 dB quiet to -10 dB loud), so soft and loud
/// talking read clearly apart (rediseño S7).
pub fn level(samples: &[f32]) -> f32 {
    let peak = samples.iter().fold(0.0_f32, |acc, s| acc.max(s.abs()));
    if peak <= 0.0 {
        return 0.0;
    }
    let db = 20.0 * peak.log10();
    ((db - LEVEL_FLOOR_DB) / (LEVEL_CEILING_DB - LEVEL_FLOOR_DB)).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f32, rate: u32, seconds: f32) -> Vec<f32> {
        let n = (rate as f32 * seconds) as usize;
        (0..n)
            .map(|i| (2.0 * std::f32::consts::PI * freq * i as f32 / rate as f32).sin() * 0.5)
            .collect()
    }

    fn zero_crossings(samples: &[f32]) -> usize {
        samples
            .windows(2)
            .filter(|w| (w[0] < 0.0) != (w[1] < 0.0))
            .count()
    }

    #[test]
    fn downmix_averages_channels() {
        let stereo = [1.0, 0.0, 0.5, 0.5, -1.0, 1.0];
        assert_eq!(downmix_to_mono(&stereo, 2), vec![0.5, 0.5, 0.0]);
    }

    #[test]
    fn downmix_mono_is_identity() {
        let mono = [0.1, 0.2];
        assert_eq!(downmix_to_mono(&mono, 1), mono.to_vec());
    }

    #[test]
    fn remap_upmixes_mono_to_stereo() {
        assert_eq!(
            remap_channels(&[0.25, -0.5], 1, 2),
            vec![0.25, 0.25, -0.5, -0.5]
        );
    }

    #[test]
    fn resample_48k_to_16k_keeps_duration_and_pitch() {
        let input = sine(440.0, 48_000, 1.0);
        let out = resample_mono(&input, 48_000, 16_000).expect("resample");
        assert!(
            (out.len() as i64 - 16_000).abs() <= 2,
            "len = {}",
            out.len()
        );
        // A 440 Hz sine crosses zero ~880 times per second at any rate.
        let crossings = zero_crossings(&out);
        assert!((870..=890).contains(&crossings), "crossings = {crossings}");
    }

    #[test]
    fn resample_same_rate_is_identity() {
        let input = sine(100.0, 16_000, 0.1);
        assert_eq!(
            resample_mono(&input, 16_000, 16_000).expect("resample"),
            input
        );
    }

    #[test]
    fn resample_rejects_zero_rate() {
        assert!(matches!(
            resample_mono(&[0.0], 0, 16_000),
            Err(DspError::InvalidRate(0))
        ));
    }

    #[test]
    fn whisper_input_is_16k_mono() {
        let mono = sine(300.0, 44_100, 0.5);
        let stereo: Vec<f32> = mono.iter().flat_map(|s| [*s, *s]).collect();
        let out = to_whisper_input(&stereo, 2, 44_100).expect("convert");
        assert!((out.len() as i64 - 8_000).abs() <= 2, "len = {}", out.len());
    }

    #[test]
    fn stream_resampler_matches_expected_length_with_odd_chunks() {
        let input = sine(440.0, 44_100, 1.0);
        let mut rs = StreamResampler::new(44_100, 48_000, 1).expect("new");
        let mut out = Vec::new();
        for chunk in input.chunks(333) {
            out.extend(rs.push(chunk).expect("push"));
        }
        out.extend(rs.flush().expect("flush"));
        assert_eq!(out.len(), 48_000);
        let crossings = zero_crossings(&out);
        assert!((870..=890).contains(&crossings), "crossings = {crossings}");
    }

    #[test]
    fn to_i16_rounds_and_reaches_full_scale() {
        assert_eq!(to_i16(0.0), 0);
        assert_eq!(to_i16(1.0), i16::MAX);
        assert_eq!(to_i16(-1.0), -i16::MAX);
        assert_eq!(to_i16(0.5), 16_384);
        assert_eq!(to_i16(-0.5), -16_384);
    }

    #[test]
    fn to_i16_clamps_out_of_range_instead_of_wrapping() {
        assert_eq!(to_i16(2.0), i16::MAX);
        assert_eq!(to_i16(-2.0), i16::MIN);
        assert_eq!(to_i16(f32::INFINITY), i16::MAX);
        assert_eq!(to_i16(f32::NEG_INFINITY), i16::MIN);
        assert_eq!(to_i16(f32::NAN), 0);
    }

    #[test]
    fn level_maps_silence_and_full_scale() {
        assert_eq!(level(&[0.0; 64]), 0.0);
        assert_eq!(level(&[1.0, -1.0]), 1.0);
        let mid = level(&[0.031_622_8]); // -30 dBFS
        assert!((mid - 20.0 / 44.0).abs() < 0.01, "mid = {mid}");
    }

    #[test]
    fn level_spreads_quiet_and_loud_speech_apart() {
        // Rediseño S7: speech peaks (about -40 dB quiet to -10 dB loud) must give
        // clearly different readings; the floor is -50 dB and -6 dB is full.
        assert_eq!(level(&[0.003]), 0.0, "below -50 dBFS reads as silence");
        assert_eq!(level(&[0.6]), 1.0, "above -6 dBFS fills the meter");
        let quiet = level(&[0.01]); // -40 dBFS
        let loud = level(&[0.316_228]); // -10 dBFS
        assert!((quiet - 10.0 / 44.0).abs() < 0.01, "quiet = {quiet}");
        assert!((loud - 40.0 / 44.0).abs() < 0.01, "loud = {loud}");
    }
}
