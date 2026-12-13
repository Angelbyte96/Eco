//! Placeholders for capture backends that are out of scope for phase 1.
//!
//! Both will implement [`crate::AudioSource`] so the session and recorder
//! code stay unchanged:
//!
//! - **System audio on Linux** (`eco-capture-linux`): a PipeWire stream
//!   connected to the default sink's monitor, delivering interleaved `f32`.
//! - **System audio on Windows** (`eco-capture-windows`): WASAPI loopback on
//!   the default render endpoint; the microphone keeps using `MicSource`.
//!
//! The "Entorno" mode will run one recorder per source to keep separate tracks.
