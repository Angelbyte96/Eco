//! Live hardware check for the S21 microphone switch.
//!
//! Ignored by default because it needs two real input devices and takes a few
//! seconds of real time. The fake-source unit tests in `recorder` cover the
//! logic; this one proves the supervisor really swaps streams mid-recording:
//!
//! ```text
//! cargo test -p eco-capture --test live_switch -- --ignored --nocapture
//! ```
//!
//! It records about 4 seconds into a temporary WAV, switching devices twice
//! (to another microphone and back to the system default) and asking for a
//! device that does not exist. The file must stay one mono 16 kHz 16-bit
//! recording (S3), not one file per device. Nothing touches the user's own
//! recordings.

use std::thread::sleep;
use std::time::Duration;

use eco_capture::{
    CaptureError, DeviceChoice, MicSource, Recorder, RecorderEvent, list_input_devices,
};

/// Frame count of a WAV recording, read from the header only.
fn frames(path: &std::path::Path) -> Option<u64> {
    let reader = hound::WavReader::open(path).ok()?;
    // `len` counts interleaved samples, so divide by the channel count.
    let channels = u32::from(reader.spec().channels.max(1));
    Some(u64::from(reader.len() / channels))
}

#[test]
#[ignore = "requiere dos micrófonos reales y unos segundos de grabación"]
fn switching_microphones_live_keeps_one_recording() {
    let devices = list_input_devices().expect("listar micrófonos");
    if devices.len() < 2 {
        eprintln!("se necesitan dos micrófonos; hay {}", devices.len());
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("live-switch.wav");
    let (tx, rx) = flume::unbounded();
    let mut recorder = Recorder::start(
        Box::new(MicSource::new(DeviceChoice::SystemDefault)),
        &path,
        tx,
    )
    .expect("abrir el micrófono predeterminado");
    let first = recorder.device_name();
    eprintln!("grabando con «{first}» a {:?}", recorder.format());
    sleep(Duration::from_secs(1));

    let other = devices
        .iter()
        .find(|device| device.name != first)
        .expect("un micrófono distinto al primero");
    eprintln!("cambiando a «{}»", other.name);
    let switched = recorder
        .switch_device(DeviceChoice::Id(other.id.clone()))
        .expect("el cambio de micrófono en vivo funciona");
    assert_eq!(switched, other.name);
    assert_eq!(recorder.device_name(), other.name);
    sleep(Duration::from_secs(1));

    // A device that does not exist must be rejected without losing audio.
    let missing = recorder.switch_device(DeviceChoice::Id("pipewire:no-existe".into()));
    assert!(
        matches!(missing, Err(CaptureError::DeviceNotFound(_))),
        "un dispositivo inexistente debe fallar, no reemplazar el actual: {missing:?}"
    );
    assert_eq!(recorder.device_name(), other.name, "sigue con el anterior");
    sleep(Duration::from_secs(1));

    eprintln!("volviendo al predeterminado del sistema");
    recorder
        .switch_device(DeviceChoice::SystemDefault)
        .expect("volver al predeterminado del sistema");
    sleep(Duration::from_secs(1));

    let summary = recorder.stop().expect("cerrar la grabación");
    let size = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
    eprintln!(
        "guardado {} ({:.2} s, {} reconexiones, {} bytes)",
        summary.path.display(),
        summary.duration.as_secs_f64(),
        summary.reconnections,
        size
    );
    assert_eq!(
        summary.error, None,
        "no se pierde audio al cambiar de dispositivo"
    );
    assert!(
        summary.duration >= Duration::from_millis(3_000),
        "se grabaron {:?}, se esperaba al menos 3 s de audio continuo",
        summary.duration
    );
    let written = frames(&path).expect("leer el WAV grabado");
    assert_eq!(summary.frames, written, "el resumen cuenta lo escrito");
    let spec = hound::WavReader::open(&path)
        .expect("leer la cabecera del WAV grabado")
        .spec();
    assert_eq!(
        spec.channels, 1,
        "un solo archivo mono, aunque cambie el micrófono"
    );
    assert_eq!(spec.sample_rate, 16_000, "el archivo es de 16 kHz");
    assert_eq!(spec.bits_per_sample, 16, "el archivo es de 16 bits");
    assert_eq!(
        spec.sample_format,
        hound::SampleFormat::Int,
        "el archivo es PCM entero"
    );
    assert_eq!(
        summary.duration,
        Duration::from_secs_f64(written as f64 / 16_000.0),
        "la duración del resumen sigue la del archivo"
    );
    let events: Vec<RecorderEvent> = rx.drain().collect();
    assert!(
        events
            .iter()
            .all(|event| !matches!(event, RecorderEvent::Failed(_))),
        "{events:?}"
    );
}
