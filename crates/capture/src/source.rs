//! The OS-agnostic capture trait.

use crate::{CaptureError, DeviceChoice};

/// Sample layout of a capture stream. Samples are always interleaved `f32`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamFormat {
    pub sample_rate: u32,
    pub channels: u16,
}

/// What a source delivers to its consumer, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum SourceEvent {
    /// Interleaved `f32` samples in the current [`StreamFormat`].
    Samples(Vec<f32>),
    /// Samples after this event use the new format (sent before them).
    FormatChanged(StreamFormat),
    /// The device stopped delivering audio; the source keeps trying to reconnect.
    Lost(String),
    /// Audio flows again, possibly from another device.
    Recovered { device: String },
}

/// A capture backend (microphone, system audio, ...).
///
/// `start` returns the initial format and then pushes [`SourceEvent`]s into
/// `events` from its own thread. `stop` must drop every clone of the sender
/// so the consumer sees the channel close once all audio is delivered.
pub trait AudioSource: Send {
    /// Human-readable name of the device in use.
    fn name(&self) -> String;
    fn start(&mut self, events: flume::Sender<SourceEvent>) -> Result<StreamFormat, CaptureError>;
    fn stop(&mut self);

    /// Moves a running capture to another device without ending the session (S21).
    ///
    /// Returns the name of the device now in use. When the new device cannot be
    /// opened the error is returned and the previous device keeps delivering
    /// audio, so nothing already written is lost. Backends that cannot change
    /// device while running keep the default implementation.
    fn switch_device(&mut self, choice: DeviceChoice) -> Result<String, CaptureError> {
        let _ = choice;
        Err(CaptureError::NotSwitchable)
    }
}
