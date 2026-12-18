//! Voice activity detection: keep speech, drop silence.
//!
//! Whisper tends to hallucinate text ("Gracias por ver el video", repeated
//! phrases) over long silences. Dictation has long thinking pauses, so before
//! transcribing we run Silero VAD (via whisper.cpp), keep only the speech
//! spans and join them with a short gap of silence.
//!
//! The span arithmetic is pure and unit-tested; [`SileroVad`] only wraps the
//! model that produces the raw segments.

use std::path::Path;

use whisper_rs::{WhisperVadContext, WhisperVadContextParams, WhisperVadParams};

use crate::TranscribeError;

/// A half-open range of speech `[start, end)` in samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpeechSpan {
    pub start: usize,
    pub end: usize,
}

impl SpeechSpan {
    pub fn len(&self) -> usize {
        self.end.saturating_sub(self.start)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Tunables for turning raw VAD segments into the audio Whisper receives.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FilterConfig {
    /// Extra audio kept before and after each speech span, in seconds, so
    /// word edges are not clipped.
    pub pad_seconds: f32,
    /// Spans separated by less than this (after padding) are merged.
    pub merge_gap_seconds: f32,
    /// Silence inserted between kept spans so Whisper sees a boundary.
    pub joiner_seconds: f32,
}

impl Default for FilterConfig {
    fn default() -> Self {
        Self {
            pad_seconds: 0.2,
            merge_gap_seconds: 0.5,
            joiner_seconds: 0.3,
        }
    }
}

/// Converts segments in centiseconds (whisper.cpp's unit) to sample spans,
/// clamped to `total_samples` and with empty spans dropped.
pub fn spans_from_centiseconds(
    segments: &[(f32, f32)],
    sample_rate: u32,
    total_samples: usize,
) -> Vec<SpeechSpan> {
    let to_samples = |cs: f32| -> usize {
        let samples = (f64::from(cs.max(0.0)) / 100.0 * f64::from(sample_rate)).round();
        (samples as usize).min(total_samples)
    };
    segments
        .iter()
        .map(|&(start, end)| SpeechSpan {
            start: to_samples(start),
            end: to_samples(end),
        })
        .filter(|s| !s.is_empty())
        .collect()
}

/// Pads every span, clamps it to the clip and merges spans that overlap or
/// are closer than `merge_gap` samples. Input order does not matter.
pub fn merge_spans(
    spans: &[SpeechSpan],
    pad: usize,
    merge_gap: usize,
    total_samples: usize,
) -> Vec<SpeechSpan> {
    let mut padded: Vec<SpeechSpan> = spans
        .iter()
        .filter(|s| !s.is_empty())
        .map(|s| SpeechSpan {
            start: s.start.saturating_sub(pad),
            end: s.end.saturating_add(pad).min(total_samples),
        })
        .filter(|s| !s.is_empty())
        .collect();
    padded.sort_by_key(|s| s.start);

    let mut merged: Vec<SpeechSpan> = Vec::with_capacity(padded.len());
    for span in padded {
        match merged.last_mut() {
            Some(last) if span.start <= last.end.saturating_add(merge_gap) => {
                last.end = last.end.max(span.end);
            }
            _ => merged.push(span),
        }
    }
    merged
}

/// Length of the audio [`extract_speech`] produces for `spans`.
pub fn extracted_len(spans: &[SpeechSpan], joiner: usize) -> usize {
    spans.iter().map(SpeechSpan::len).sum::<usize>() + joiner * spans.len().saturating_sub(1)
}

/// Concatenates the samples of `spans`, separated by `joiner` samples of silence.
pub fn extract_speech(samples: &[f32], spans: &[SpeechSpan], joiner: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(extracted_len(spans, joiner));
    for (i, span) in spans.iter().enumerate() {
        if i > 0 {
            out.extend(std::iter::repeat_n(0.0, joiner));
        }
        let end = span.end.min(samples.len());
        let start = span.start.min(end);
        out.extend_from_slice(&samples[start..end]);
    }
    out
}

/// Number of samples `seconds` of audio take at `sample_rate`.
pub fn seconds_to_samples(seconds: f32, sample_rate: u32) -> usize {
    (f64::from(seconds.max(0.0)) * f64::from(sample_rate)).round() as usize
}

/// Padded, merged speech spans for a clip: exactly what gets transcribed.
pub fn speech_spans(
    total_samples: usize,
    segments: &[(f32, f32)],
    sample_rate: u32,
    config: &FilterConfig,
) -> Vec<SpeechSpan> {
    let spans = spans_from_centiseconds(segments, sample_rate, total_samples);
    merge_spans(
        &spans,
        seconds_to_samples(config.pad_seconds, sample_rate),
        seconds_to_samples(config.merge_gap_seconds, sample_rate),
        total_samples,
    )
}

/// Full filtering step: raw centisecond segments in, speech-only audio out.
pub fn filter_speech(
    samples: &[f32],
    segments: &[(f32, f32)],
    sample_rate: u32,
    config: &FilterConfig,
) -> Vec<f32> {
    let merged = speech_spans(samples.len(), segments, sample_rate, config);
    extract_speech(
        samples,
        &merged,
        seconds_to_samples(config.joiner_seconds, sample_rate),
    )
}

/// Splits spans longer than `limit` into consecutive pieces of at most `limit`
/// samples. Order is preserved and every sample stays in exactly one piece.
pub fn split_long_spans(spans: &[SpeechSpan], limit: usize) -> Vec<SpeechSpan> {
    let limit = limit.max(1);
    let mut out = Vec::with_capacity(spans.len());
    for span in spans {
        let mut start = span.start;
        while start < span.end {
            let end = start.saturating_add(limit).min(span.end);
            out.push(SpeechSpan { start, end });
            start = end;
        }
    }
    out
}

/// Groups speech spans into the audio handed to a single Whisper call.
///
/// Each chunk is a list of consecutive spans whose concatenation, including the
/// `joiner` silences, stays within `limit` samples; a span longer than `limit`
/// is split first. Chunks keep the input order, and no sample is lost or
/// duplicated, so transcribing every chunk in order covers the whole speech.
pub fn group_spans(spans: &[SpeechSpan], limit: usize, joiner: usize) -> Vec<Vec<SpeechSpan>> {
    let limit = limit.max(joiner.saturating_add(1));
    let mut chunks: Vec<Vec<SpeechSpan>> = Vec::new();
    let mut current: Vec<SpeechSpan> = Vec::new();
    let mut current_len = 0usize;
    for span in split_long_spans(spans, limit) {
        if current.is_empty() {
            current_len = span.len();
            current.push(span);
            continue;
        }
        let grown = current_len
            .saturating_add(joiner)
            .saturating_add(span.len());
        if grown > limit {
            chunks.push(std::mem::take(&mut current));
            current_len = span.len();
        } else {
            current_len = grown;
        }
        current.push(span);
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

/// Silero VAD model loaded through whisper.cpp.
pub struct SileroVad {
    ctx: WhisperVadContext,
}

impl SileroVad {
    pub fn load(model: &Path, n_threads: i32) -> Result<Self, TranscribeError> {
        let path = model
            .to_str()
            .filter(|p| !p.contains('\0'))
            .ok_or_else(|| {
                TranscribeError::ModelLoad(format!("ruta inválida: {}", model.display()))
            })?;
        let mut params = WhisperVadContextParams::new();
        params.set_n_threads(n_threads);
        // The VAD model is tiny; keeping it on CPU avoids competing with Whisper for VRAM.
        params.set_use_gpu(false);
        let ctx = WhisperVadContext::new(path, params)
            .map_err(|e| TranscribeError::ModelLoad(format!("VAD ({}): {e}", model.display())))?;
        Ok(Self { ctx })
    }

    /// Detects speech in 16 kHz mono audio and returns segments in centiseconds.
    pub fn detect(&mut self, samples: &[f32]) -> Result<Vec<(f32, f32)>, TranscribeError> {
        let mut params = WhisperVadParams::new();
        params.set_threshold(0.5);
        params.set_min_speech_duration(250);
        // Thinking pauses inside a sentence stay part of the same span.
        params.set_min_silence_duration(500);
        params.set_speech_pad(100);
        let segments = self
            .ctx
            .segments_from_samples(params, samples)
            .map_err(|e| TranscribeError::Vad(e.to_string()))?;
        Ok(segments.map(|s| (s.start, s.end)).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(start: usize, end: usize) -> SpeechSpan {
        SpeechSpan { start, end }
    }

    #[test]
    fn centiseconds_convert_and_clamp() {
        // 1.5 s → 2.0 s at 16 kHz; second segment overruns the clip.
        let spans = spans_from_centiseconds(&[(150.0, 200.0), (290.0, 400.0)], 16_000, 48_000);
        assert_eq!(spans, vec![span(24_000, 32_000), span(46_400, 48_000)]);
    }

    #[test]
    fn centiseconds_drop_empty_and_negative() {
        let spans = spans_from_centiseconds(&[(-5.0, 0.0), (10.0, 10.0)], 16_000, 16_000);
        assert!(spans.is_empty());
    }

    #[test]
    fn merge_pads_and_clamps_edges() {
        let merged = merge_spans(&[span(5, 20), span(90, 98)], 10, 0, 100);
        assert_eq!(merged, vec![span(0, 30), span(80, 100)]);
    }

    #[test]
    fn merge_joins_close_spans_and_sorts() {
        let merged = merge_spans(&[span(50, 60), span(0, 10), span(14, 20)], 0, 5, 100);
        assert_eq!(merged, vec![span(0, 20), span(50, 60)]);
    }

    #[test]
    fn merge_handles_overlap_and_containment() {
        let merged = merge_spans(&[span(0, 50), span(10, 20), span(40, 70)], 0, 0, 100);
        assert_eq!(merged, vec![span(0, 70)]);
    }

    #[test]
    fn extract_inserts_joiner_between_spans_only() {
        let samples: Vec<f32> = (0..10).map(|i| i as f32).collect();
        let out = extract_speech(&samples, &[span(1, 3), span(7, 9)], 2);
        assert_eq!(out, vec![1.0, 2.0, 0.0, 0.0, 7.0, 8.0]);
    }

    #[test]
    fn extract_with_no_speech_is_empty() {
        assert!(extract_speech(&[1.0; 100], &[], 5).is_empty());
    }

    #[test]
    fn filter_drops_long_silence() {
        // 10 s clip, speech at 1–2 s and 8–9 s, silence elsewhere.
        let rate = 16_000;
        let mut samples = vec![0.0_f32; 10 * rate as usize];
        for range in [
            rate as usize..2 * rate as usize,
            8 * rate as usize..9 * rate as usize,
        ] {
            for s in &mut samples[range] {
                *s = 0.5;
            }
        }
        let config = FilterConfig {
            pad_seconds: 0.1,
            merge_gap_seconds: 0.5,
            joiner_seconds: 0.3,
        };
        let out = filter_speech(&samples, &[(100.0, 200.0), (800.0, 900.0)], rate, &config);
        // Two 1.2 s padded spans + 0.3 s joiner = 2.7 s instead of 10 s.
        assert_eq!(out.len(), (2.7 * rate as f32).round() as usize);
        let speech = out.iter().filter(|s| **s == 0.5).count();
        assert_eq!(speech, 2 * rate as usize, "all speech samples are kept");
    }

    // --- chunk grouping: one Whisper call per chunk -----------------------

    fn flatten(chunks: &[Vec<SpeechSpan>]) -> Vec<SpeechSpan> {
        chunks.iter().flatten().copied().collect()
    }

    #[test]
    fn group_keeps_every_chunk_within_the_limit() {
        let spans = [span(0, 20), span(100, 120), span(200, 260), span(400, 410)];
        let chunks = group_spans(&spans, 50, 5);
        assert!(chunks.len() >= 2, "spans must not all fit in one chunk");
        for chunk in &chunks {
            assert!(extracted_len(chunk, 5) <= 50, "chunk too long: {chunk:?}");
        }
    }

    #[test]
    fn group_preserves_order_without_losing_or_duplicating_samples() {
        let spans = [span(0, 20), span(100, 120), span(200, 260), span(400, 410)];
        let chunks = group_spans(&spans, 50, 5);
        assert_eq!(flatten(&chunks), split_long_spans(&spans, 50));
        let before: usize = spans.iter().map(SpeechSpan::len).sum();
        let after: usize = flatten(&chunks).iter().map(SpeechSpan::len).sum();
        assert_eq!(before, after, "no sample is lost or duplicated");
    }

    #[test]
    fn group_splits_a_single_span_longer_than_the_limit() {
        let chunks = group_spans(&[span(0, 120)], 50, 5);
        assert_eq!(
            chunks,
            vec![vec![span(0, 50)], vec![span(50, 100)], vec![span(100, 120)]]
        );
        for chunk in &chunks {
            assert!(chunk.iter().all(|s| s.len() <= 50));
            assert!(extracted_len(chunk, 5) <= 50);
        }
    }

    #[test]
    fn group_counts_the_joiner_in_the_budget() {
        // 40 + 5 (joiner) + 40 = 85 > 80, so the second span starts a new chunk.
        let chunks = group_spans(&[span(0, 40), span(100, 140)], 80, 5);
        assert_eq!(chunks, vec![vec![span(0, 40)], vec![span(100, 140)]]);
        // Without the joiner both would fit.
        assert_eq!(group_spans(&[span(0, 40), span(100, 140)], 80, 0).len(), 1);
    }

    #[test]
    fn group_keeps_a_short_clip_in_one_chunk() {
        let chunks = group_spans(&[span(10, 30), span(60, 90)], 480_000, 4_800);
        assert_eq!(chunks.len(), 1);
        assert_eq!(extracted_len(&chunks[0], 4_800), 30 + 4_800 + 20);
    }

    #[test]
    fn group_of_no_speech_is_empty() {
        assert!(group_spans(&[], 480_000, 4_800).is_empty());
    }

    #[test]
    fn group_never_panics_on_a_degenerate_limit() {
        // A limit below the joiner still yields usable, ordered chunks.
        let chunks = group_spans(&[span(0, 4), span(10, 14)], 1, 8);
        assert_eq!(
            flatten(&chunks),
            split_long_spans(&[span(0, 4), span(10, 14)], 9)
        );
        assert!(chunks.iter().all(|c| extracted_len(c, 8) <= 9));
    }

    #[test]
    fn speech_spans_match_the_filtered_audio() {
        let rate = 16_000;
        let samples = vec![0.5_f32; 10 * rate as usize];
        let config = FilterConfig {
            pad_seconds: 0.1,
            merge_gap_seconds: 0.5,
            joiner_seconds: 0.3,
        };
        let spans = speech_spans(
            samples.len(),
            &[(100.0, 200.0), (800.0, 900.0)],
            rate,
            &config,
        );
        assert_eq!(spans, vec![span(14_400, 33_600), span(126_400, 145_600)]);
        assert_eq!(
            extracted_len(&spans, seconds_to_samples(0.3, rate)),
            filter_speech(&samples, &[(100.0, 200.0), (800.0, 900.0)], rate, &config).len()
        );
    }
}
