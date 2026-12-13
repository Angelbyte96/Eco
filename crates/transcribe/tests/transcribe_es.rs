//! End-to-end transcription of a short Spanish sample.
//!
//! Needs the real models, so it is ignored by default. Run it with:
//!
//! ```sh
//! eco models download
//! cargo test -p eco-transcribe --release -- --ignored
//! ```
//!
//! Models are read from `$ECO_MODELS_DIR` or `~/.local/share/eco/models`.

use std::path::{Path, PathBuf};

use eco_transcribe::{Backend, CancelToken, SILERO_VAD, Transcriber, WHISPER_LARGE_V3_TURBO, audio, models};

fn models_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("ECO_MODELS_DIR") {
        return PathBuf::from(dir);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    home.join(".local/share/eco/models")
}

/// Lowercases and strips punctuation and accents so the assertion is about
/// words, not formatting choices Whisper may vary.
fn normalize(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            'á' | 'Á' => 'a',
            'é' | 'É' => 'e',
            'í' | 'Í' => 'i',
            'ó' | 'Ó' => 'o',
            'ú' | 'Ú' | 'ü' | 'Ü' => 'u',
            c if c.is_alphanumeric() || c.is_whitespace() => c,
            _ => ' ',
        })
        .collect::<String>()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
#[ignore = "requiere los modelos descargados (eco models download)"]
fn transcribes_spanish_sample_with_long_pause() {
    let dir = models_dir();
    let mut transcriber = Transcriber::load(
        &models::model_path(&dir, &WHISPER_LARGE_V3_TURBO),
        &models::model_path(&dir, &SILERO_VAD),
        Backend::preferred(),
    )
    .expect("load models");

    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/es-muestra.wav");
    let speech = audio::load_for_whisper(&fixture).expect("load fixture");

    // Insert an 8 s thinking pause in the middle: VAD must drop it and Whisper
    // must not hallucinate text over it.
    let half = speech.len() / 2;
    let mut samples = speech[..half].to_vec();
    samples.extend(std::iter::repeat_n(0.0_f32, 8 * 16_000));
    samples.extend_from_slice(&speech[half..]);

    let transcript = transcriber
        .transcribe(&samples, &CancelToken::default(), |_| {})
        .expect("transcribe");
    let text = normalize(&transcript.text);
    println!("transcripción: {}", transcript.text);

    let expected = normalize(include_str!("fixtures/es-muestra.txt"));
    let expected_words: Vec<&str> = expected.split_whitespace().collect();
    let hits = expected_words.iter().filter(|w| text.contains(**w)).count();
    assert!(
        hits * 10 >= expected_words.len() * 8,
        "se reconocieron {hits}/{} palabras: «{text}»",
        expected_words.len()
    );
    assert!(
        transcript.speech < transcript.audio,
        "VAD should drop the silent pause"
    );
}
