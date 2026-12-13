//! OS integration for the window: clipboard and desktop notifications.
//!
//! Both live behind small traits so a Windows implementation can be added later
//! without touching the presenter, the driver or the window (S17). Only Linux is
//! implemented in Fase 1.

use std::sync::Arc;

mod clipboard;
mod notification;

pub use clipboard::{Clipboard, SystemClipboard};
pub use notification::{Notifier, SystemNotifier};

/// The clipboard used by the window and by notification actions.
pub fn clipboard() -> Arc<dyn Clipboard> {
    Arc::new(SystemClipboard)
}

/// The desktop notification service.
pub fn notifier() -> Arc<dyn Notifier> {
    Arc::new(SystemNotifier)
}
