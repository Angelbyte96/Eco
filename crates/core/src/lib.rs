//! UI-free application logic for Eco.
//!
//! The UI consumes this crate through the session state machine
//! ([`session::Session`]) and the events it produces. Nothing here touches
//! audio hardware, windows or the operating system directly.

pub mod cleanup;
pub mod driver;
pub mod error;
pub mod history_cleanup;
pub mod mode;
pub mod paths;
pub mod session;
pub mod settings;

pub use cleanup::{
    AudioEntry, CleanupMode, CleanupPlan, DeletableAudio, LocalDate, cleanup_plan, format_size,
};
pub use driver::{
    DriverCommand, DriverEvent, DriverMode, HistoryItem, MicrophoneInfo, ModelStatus, Snapshot,
};
pub use error::UserError;
pub use history_cleanup::{
    HistoryCleanup, HistoryCleanupCounts, HistoryCleanupPlan, HistoryEntry, history_cleanup_plan,
};
pub use mode::Mode;
pub use paths::AppPaths;
pub use session::{DictationState, Effect, Input, Notice, Session};
pub use settings::{
    Acceleration, AudioRetention, BackendChoice, BackendPlan, DEFAULT_HOTKEY, HistoryRetention,
    Language, LoadedSettings, Settings, SettingsError, plan_backends,
};

/// Application identifier used for data directories, the IPC socket and logs.
pub const APP_NAME: &str = "eco";
