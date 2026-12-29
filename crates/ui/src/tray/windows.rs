//! The notification-area icon on Windows (S7).
//!
//! It shows the same states and menu as the Linux indicator and reuses its pure
//! logic: [`menu_entries`], [`icon_svg`] and the [`IconClock`] that decides which
//! frame to draw and when to wake up.
//!
//! `tray-icon` needs a Win32 message pump on the thread that creates the icon,
//! and `TrayIcon` is `!Send`. GPUI already pumps messages on the main thread, so
//! the icon is created there ([`start`]) and kept in a thread-local. From then
//! on:
//!
//! - Menu and mouse events arrive on that same thread, inside the window
//!   procedure. The handlers only send on the existing channels (never block):
//!   `Grabar/Detener` goes to the driver, everything else to the window.
//! - State changes and animation frames are applied by [`drive`], a GPUI
//!   foreground task on the main thread that sleeps exactly as long as the
//!   [`IconClock`] says.
//! - [`TrayHandle`] stays `Send + Clone`: it only owns the sending side of the
//!   update channel, so the view and the driver threads can use it.

use std::cell::RefCell;
use std::pin::pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::{Duration, Instant};

use eco_core::{DictationState, DriverCommand};
use flume::{Receiver, RecvError, Sender};
use gpui::AsyncApp;
use tracing::{info, warn};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use super::{
    IconClock, IconKind, MenuAction, MenuEntry, TrayHandle, TrayUpdate, UiCommand, frame_count,
    icon_kind, icon_svg, menu_action, menu_entries, menu_id, menu_ui_command, render_rgba,
};

/// Side of the icons handed to Windows; the shell scales them to the DPI of the
/// notification area.
const ICON_SIZE: i32 = 32;

/// Tooltip shown when the pointer rests on the icon.
const TOOLTIP: &str = "Eco — dictado local";

thread_local! {
    /// The icon and its menu, owned by the main thread (`TrayIcon` is `!Send`).
    static INDICATOR: RefCell<Option<Indicator>> = const { RefCell::new(None) };
}

/// Creates the icon, its menu and the event handlers on the calling thread.
///
/// Returns `None` when Windows refuses the icon, so the caller keeps the window
/// visible instead of leaving an invisible application (S4).
pub(super) fn start(commands: Sender<DriverCommand>, ui: Sender<UiCommand>) -> Option<TrayHandle> {
    let (updates, update_rx) = flume::unbounded();
    let indicator = match Indicator::new(update_rx) {
        Ok(indicator) => indicator,
        Err(err) => {
            warn!(
                error = %err,
                "no se pudo crear el icono de la bandeja; la ventana queda visible"
            );
            return None;
        }
    };
    let icon_id = indicator.icon.id().clone();
    // Both handlers run on this thread inside the window procedure, so they only
    // send on channels.
    MenuEvent::set_event_handler(Some(Arc::new({
        let ui = ui.clone();
        move |event: MenuEvent| match menu_action(event.id().as_ref()) {
            Some(MenuAction::Toggle) => {
                let _ = commands.send(DriverCommand::Toggle);
            }
            Some(action) => {
                if let Some(command) = menu_ui_command(action) {
                    let _ = ui.send(command);
                }
            }
            None => {}
        }
    })));
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        // A left click opens the window (S3); the menu belongs to the right
        // click, and recording never starts from a click on the icon.
        if let TrayIconEvent::Click {
            id,
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = event
            && id == icon_id
        {
            let _ = ui.send(UiCommand::OpenWindow);
        }
    }));
    INDICATOR.with(|slot| *slot.borrow_mut() = Some(indicator));
    info!("icono de la bandeja creado");
    Some(TrayHandle { updates })
}

/// Drops the icon so Windows removes it from the notification area.
///
/// Only the thread that created it holds it; elsewhere there is nothing to do.
pub(super) fn remove_icon() {
    INDICATOR.with(|slot| drop(slot.borrow_mut().take()));
}

/// Applies state changes and animation frames until the icon is removed.
///
/// Runs as a GPUI foreground task, so every Win32 call happens on the main
/// thread. All the timing lives in [`IconClock`]; this only obeys it.
pub async fn drive(cx: &AsyncApp) {
    let Some(updates) = INDICATOR.with(|slot| slot.borrow().as_ref().map(|i| i.updates.clone()))
    else {
        return;
    };
    while let Some(wait) = with_indicator(|indicator| indicator.clock.wait(Instant::now())) {
        match next_update(&updates, wait, cx).await {
            Wake::Update(Ok(TrayUpdate::State(state))) => {
                if with_indicator(|indicator| indicator.show(state, Instant::now())).is_none() {
                    break;
                }
            }
            Wake::Update(Ok(TrayUpdate::Stop) | Err(RecvError::Disconnected)) => {
                remove_icon();
                break;
            }
            Wake::Timeout => {
                if with_indicator(|indicator| indicator.push(Instant::now())).is_none() {
                    break;
                }
            }
        }
    }
}

/// Runs `action` on the live indicator; `None` once it was removed.
fn with_indicator<T>(action: impl FnOnce(&mut Indicator) -> T) -> Option<T> {
    INDICATOR.with(|slot| slot.borrow_mut().as_mut().map(action))
}

/// Why [`drive`] woke up.
enum Wake {
    Update(Result<TrayUpdate, RecvError>),
    Timeout,
}

/// Waits for the next update, or for `wait` to pass (`None` waits for ever).
async fn next_update(
    updates: &Receiver<TrayUpdate>,
    wait: Option<Duration>,
    cx: &AsyncApp,
) -> Wake {
    let mut received = pin!(updates.recv_async());
    let Some(wait) = wait else {
        return Wake::Update(received.await);
    };
    let mut timer = pin!(cx.background_executor().timer(wait));
    std::future::poll_fn(|task| {
        // The update wins a tie, so a state change is never starved by frames.
        if let Poll::Ready(update) = received.as_mut().poll(task) {
            return Poll::Ready(Wake::Update(update));
        }
        if timer.as_mut().poll(task).is_ready() {
            return Poll::Ready(Wake::Timeout);
        }
        Poll::Pending
    })
    .await
}

/// The icon, its menu lines and the animation clock.
struct Indicator {
    icon: TrayIcon,
    /// Kept alive for the icon, which only holds the popup.
    _menu: Menu,
    /// Menu lines in order, so a state change can retitle and enable them.
    items: Vec<(MenuAction, MenuItem)>,
    clock: IconClock,
    images: Images,
    /// Receiving end of the handle's updates, cloned by [`drive`].
    updates: Receiver<TrayUpdate>,
    /// Only for the log: one line per shown icon, not per animation frame.
    logged: Option<IconKind>,
}

impl Indicator {
    fn new(updates: Receiver<TrayUpdate>) -> Result<Self, String> {
        let state = DictationState::Idle;
        let menu = Menu::new();
        let mut items = Vec::new();
        for entry in menu_entries(&state) {
            match entry {
                MenuEntry::Separator => menu
                    .append(&PredefinedMenuItem::separator())
                    .map_err(|err| err.to_string())?,
                MenuEntry::Item {
                    label,
                    enabled,
                    action,
                } => {
                    let item = MenuItem::with_id(menu_id(action), label, enabled, None);
                    menu.append(&item).map_err(|err| err.to_string())?;
                    items.push((action, item));
                }
            }
        }
        let images = Images::new(IconKind::Idle);
        let first = images.frame(0).ok_or("no se pudo dibujar el icono")?;
        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu.clone()))
            // The left click opens the window, so it must not open the menu.
            .with_menu_on_left_click(false)
            .with_tooltip(TOOLTIP)
            .with_icon(first)
            .build()
            .map_err(|err| err.to_string())?;
        Ok(Self {
            icon,
            _menu: menu,
            items,
            clock: IconClock::new(Instant::now()),
            images,
            updates,
            logged: None,
        })
    }

    /// Applies one dictation state: the menu follows it right away and the icon
    /// when the clock says so.
    fn show(&mut self, state: DictationState, now: Instant) {
        self.clock.on_state(icon_kind(&state), now);
        self.update_menu(&state);
        self.push(now);
    }

    /// Retitles and enables the menu lines for `state`.
    fn update_menu(&self, state: &DictationState) {
        let lines = menu_entries(state)
            .into_iter()
            .filter_map(|entry| match entry {
                MenuEntry::Item {
                    label,
                    enabled,
                    action,
                } => Some((action, label, enabled)),
                MenuEntry::Separator => None,
            });
        for ((action, label, enabled), (item_action, item)) in lines.zip(&self.items) {
            debug_assert_eq!(action, *item_action);
            item.set_text(label);
            item.set_enabled(enabled);
        }
    }

    /// Draws the frame the clock offers now, if any.
    fn push(&mut self, now: Instant) {
        let Some((kind, frame)) = self.clock.push(now) else {
            return;
        };
        if self.images.kind != kind {
            self.images = Images::new(kind);
        }
        let taken = match self.images.frame(frame) {
            Some(icon) => match self.icon.set_icon(Some(icon)) {
                Ok(()) => true,
                Err(err) => {
                    warn!(error = %err, "no se pudo actualizar el icono de la bandeja");
                    false
                }
            },
            None => false,
        };
        // A frame the shell did not take stays retryable instead of lost.
        self.clock.confirm(taken);
        if taken && self.logged != Some(kind) {
            info!(?kind, "icono de la bandeja");
        }
        if taken {
            self.logged = Some(kind);
        }
    }
}

/// The frames of one icon kind, rendered once.
struct Images {
    kind: IconKind,
    frames: Vec<Icon>,
}

impl Images {
    fn new(kind: IconKind) -> Self {
        let frames = (0..frame_count(kind))
            .filter_map(|frame| match render_icon(kind, frame) {
                Some(icon) => Some(icon),
                None => {
                    warn!(?kind, frame, "no se pudo dibujar el icono de la bandeja");
                    None
                }
            })
            .collect();
        Self { kind, frames }
    }

    fn frame(&self, index: usize) -> Option<Icon> {
        if self.frames.is_empty() {
            return None;
        }
        self.frames.get(index % self.frames.len()).cloned()
    }
}

/// Draws one frame of `kind` as a Windows icon.
fn render_icon(kind: IconKind, frame: usize) -> Option<Icon> {
    let rgba = render_rgba(&icon_svg(kind, frame), ICON_SIZE)?;
    Icon::from_rgba(rgba, ICON_SIZE as u32, ICON_SIZE as u32).ok()
}
