//! Audio capture for Eco.
//!
//! - [`AudioSource`] is the OS-agnostic trait every capture backend implements.
//! - [`MicSource`] captures a microphone through `cpal` (PipeWire on Linux when
//!   the `pipewire` feature is on, ALSA otherwise) and reconnects on its own.
//! - [`Recorder`] writes one lossless WAV per session at the device's native
//!   rate and exposes a live level meter.
//!
//! Planned backends live in their own crates behind the same trait:
//! `eco-capture-linux` (PipeWire monitor for system audio) and
//! `eco-capture-windows` (WASAPI loopback). See [`planned`].

mod error;
mod mic;
pub mod planned;
mod recorder;
mod source;

pub use error::CaptureError;
pub use mic::{
    DeviceCandidate, DeviceChoice, DeviceDirection, DeviceKind, InputDevice, MicSource,
    list_input_devices, selectable_input_devices,
};
pub use recorder::{Recorder, RecorderEvent, RecordingSummary};
pub use source::{AudioSource, SourceEvent, StreamFormat};
