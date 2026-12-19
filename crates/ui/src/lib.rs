//! Eco's dictation window in GPUI.

pub mod app;
pub mod autostart;
pub mod editor;
pub mod hotkey;
pub mod platform;
pub mod presenter;
pub mod tray;

pub use app::{UiChannels, run};
