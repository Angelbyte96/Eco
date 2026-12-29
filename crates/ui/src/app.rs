//! The GPUI window: glass cards over a soft background, with the tabs
//! «Dictar», «Historial» and «Ajustes» in the top bar (rediseño S1-S5).
//!
//! Redraw policy: `cx.notify()` is called only when a driver event arrives or
//! the user acts. While recording the driver sends level/timer ticks at 10 Hz;
//! outside recording nothing redraws on its own. The copy check (rediseño S8)
//! plays one short animation and one timer clears it after ~1.5 s.

use std::sync::Arc;
use std::time::Duration;

use eco_core::{DictationState, DriverCommand, DriverEvent};
use flume::{Receiver, Sender};
use gpui::prelude::*;
use gpui::{
    Animation, AnimationExt, AnyElement, App, AsyncApp, Bounds, BoxShadow, Context, Div, Entity,
    FocusHandle, Focusable, FontWeight, Image, ImageFormat, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseUpEvent, Pixels, Rgba, Task, Window, WindowBounds, WindowControlArea,
    WindowHandle, WindowOptions, WrappedLine, canvas, div, fill, img, linear_color_stop,
    linear_gradient, point, px, relative, rgb, rgba, size, svg,
};

use tracing::{error, info, warn};

use crate::autostart::Autostart;
use crate::editor::TextEditor;
use crate::hotkey::Feedback;
use crate::platform::{Clipboard, Notifier, clipboard, notifier};
use crate::presenter::{
    Action, DeleteModalClick, HistoryDeleteRange, METER_BARS, Presentation, SettingsControl,
    SettingsGroup, SettingsRow, SettingsValue, Tab, Tone, UiSection, UiState, delete_modal_click,
    delete_modal_view, dropdown_after_press, format_history_date, format_mmss,
    history_copy_confirmed, history_view, meter_bars, modal_text_to_save, present, settings_chips,
    settings_view,
};
use crate::tray::{TrayHandle, UiCommand};

/// How long the «Copiar» button shows the check (rediseño S8).
const COPY_FEEDBACK: Duration = Duration::from_millis(1500);
/// Length of the check's pop-in animation (rediseño S8).
const COPY_CHECK_ANIMATION: Duration = Duration::from_millis(420);

/// Height of the internal top bar and size of its three window controls (S8).
const TITLE_BAR_HEIGHT: f32 = 52.;
const TITLE_BAR_BUTTON_SIZE: f32 = 30.;

/// Channels connecting the window with the dictation driver.
pub struct UiChannels {
    pub events: Receiver<DriverEvent>,
    pub commands: Sender<DriverCommand>,
    /// Whether this build can use the GPU; decides if "Aceleración" is shown.
    pub gpu: bool,
    /// Commands the tray sends to the main thread (S3/S4).
    pub ui_commands: Receiver<UiCommand>,
    /// The top-bar indicator, when the desktop has one (`None` keeps the
    /// window visible instead of leaving an invisible application).
    pub tray: Option<TrayHandle>,
}

/// The channels the window entity itself needs.
struct ViewChannels {
    events: Receiver<DriverEvent>,
    commands: Sender<DriverCommand>,
    gpu: bool,
    tray: Option<TrayHandle>,
}

/// Height reserved for the level meter or the progress bar, so the hero card
/// keeps its size when a recording starts or stops.
const ACTIVITY_HEIGHT: f32 = 30.;

/// Rediseño S1: the palette of the glass look, taken from the logo.
mod palette {
    use gpui::{Rgba, rgb, rgba};

    pub fn background() -> Rgba {
        rgb(0x080b0e)
    }
    pub fn text() -> Rgba {
        rgb(0xe8eaed)
    }
    pub fn muted() -> Rgba {
        rgb(0xa7adb4)
    }
    pub fn dim() -> Rgba {
        rgb(0x868d95)
    }
    /// Logo gradient: green to cyan.
    pub fn accent_green() -> Rgba {
        rgb(0x39ffb0)
    }
    pub fn accent() -> Rgba {
        rgb(0x3ee8ff)
    }
    pub fn recording() -> Rgba {
        rgb(0xff3b4e)
    }
    pub fn ready() -> Rgba {
        rgb(0x3fb950)
    }
    /// Translucent fills, from the faintest to the selected one.
    pub fn glass() -> Rgba {
        rgba(0xffffff0e)
    }
    pub fn glass_raised() -> Rgba {
        rgba(0xffffff18)
    }
    pub fn glass_selected() -> Rgba {
        rgba(0xffffff24)
    }
    pub fn line() -> Rgba {
        rgba(0xffffff1c)
    }
    pub fn line_strong() -> Rgba {
        rgba(0xffffff33)
    }
    /// Dark wells: the editor and the segmented controls.
    pub fn well() -> Rgba {
        rgba(0x00000047)
    }
    /// Rediseño S9: the modal card, darker than the glass so text reads well
    /// over the dimmed window.
    pub fn modal() -> Rgba {
        rgba(0x10161cf2)
    }
    /// Text on the bright gradient of the primary button and the switch.
    pub fn on_accent() -> Rgba {
        rgb(0x03201a)
    }
}

/// The microphone of the record button, drawn with the logo gradient.
const MIC_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64" width="96" height="96"><defs><linearGradient id="g" x1="0" y1="0" x2="64" y2="64" gradientUnits="userSpaceOnUse"><stop offset="0" stop-color="#39ffb0"/><stop offset="1" stop-color="#3ee8ff"/></linearGradient></defs><g fill="none" stroke="url(#g)" stroke-width="3.4" stroke-linecap="round"><rect x="23" y="9" width="18" height="27" rx="9"/><path d="M17 28v2a15 15 0 0 0 30 0v-2M32 45v7M25 53h14"/></g></svg>"##;

/// The neon logo shown next to the name in the top bar.
const LOGO_SVG: &[u8] = include_bytes!("../../../assets/eco.svg");

/// Rediseño S8: the check that replaces «Copiar» after a copy.
const CHECK_DARK_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="48" height="48"><path d="M5 12.5l4.5 4.5L19 7.5" fill="none" stroke="#03201a" stroke-width="3" stroke-linecap="round" stroke-linejoin="round"/></svg>"##;
const CHECK_ACCENT_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="48" height="48"><defs><linearGradient id="g" x1="0" y1="0" x2="24" y2="24" gradientUnits="userSpaceOnUse"><stop offset="0" stop-color="#39ffb0"/><stop offset="1" stop-color="#3ee8ff"/></linearGradient></defs><path d="M5 12.5l4.5 4.5L19 7.5" fill="none" stroke="url(#g)" stroke-width="3" stroke-linecap="round" stroke-linejoin="round"/></svg>"##;

/// Runs Eco's interface until the user quits (S4/S5).
///
/// No window is opened at startup: only the top-bar indicator appears, and the
/// window is created the first time a section is asked for. Closing it with
/// the X only drops it, because the application quits explicitly
/// (`QuitMode::Explicit`) when «Salir» or an IPC `quit` arrives. Without an
/// indicator the window shows at startup and closing it quits ([`quit_mode`]).
pub fn run(channels: UiChannels) -> anyhow::Result<()> {
    let UiChannels {
        events,
        commands,
        gpu,
        ui_commands,
        tray,
    } = channels;
    // S4: without a StatusNotifierItem Eco would be invisible, so the degraded
    // case keeps the window on screen.
    let start_hidden = tray.is_some();
    gpui_platform::application()
        .with_quit_mode(quit_mode(start_hidden))
        .run(move |cx: &mut App| {
            // S15: the models load in the background from startup, whether or
            // not a window is ever opened (it used to wait for the window).
            let _ = commands.send(DriverCommand::StartModelLoad);
            // S4: the view outlives its window, so driver events keep updating
            // the state (and the indicator) while the window is closed.
            let view = cx.new(|cx| {
                DictationView::new(
                    ViewChannels {
                        events,
                        commands: commands.clone(),
                        gpu,
                        tray: tray.clone(),
                    },
                    cx,
                )
            });
            // S7: the notification-area icon lives on this thread, so its
            // animation and state changes are applied by a foreground task.
            #[cfg(windows)]
            if tray.is_some() {
                cx.spawn(async move |cx| crate::tray::windows::drive(cx).await)
                    .detach();
            }
            let mut shell = Shell {
                view,
                window: None,
                commands,
                tray,
                ui_commands,
                start_hidden,
            };
            cx.spawn(async move |cx| {
                if !shell.start_hidden {
                    shell.present(cx).await;
                }
                while let Some(command) = shell.next_ui_command().await {
                    shell.handle(command, cx).await;
                }
            })
            .detach();
            cx.activate(true);
        });
    Ok(())
}

/// When the application quits on its own (S5).
///
/// With the indicator, closing the window only hides Eco and «Salir» quits it.
/// Without one, the window is the only way to reach Eco, so closing it quits
/// (as before the indicator) instead of leaving an unreachable process.
fn quit_mode(has_indicator: bool) -> gpui::QuitMode {
    if has_indicator {
        gpui::QuitMode::Explicit
    } else {
        gpui::QuitMode::LastWindowClosed
    }
}

/// Whether the system moves, maximizes and restores the window from the areas
/// Eco marks in its own top bar. On Windows GPUI only does it that way:
/// `start_window_move` does nothing there and `zoom_window` never restores.
const NATIVE_CAPTION: bool = cfg!(windows);

/// The title, and on Windows no system title bar: it would repeat the buttons
/// of Eco's own top bar.
fn titlebar_options(native_caption: bool) -> gpui::TitlebarOptions {
    gpui::TitlebarOptions {
        title: Some("Eco — Dictado".into()),
        appears_transparent: native_caption,
        ..Default::default()
    }
}

/// Options of the dictation window: size, title and the Wayland `app_id` (S6).
fn window_options(bounds: Bounds<Pixels>) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(titlebar_options(NATIVE_CAPTION)),
        // S8: GNOME Wayland draws no title bar for GPUI windows, so Eco asks for
        // client-side decorations everywhere and draws its own close button.
        window_decorations: Some(gpui::WindowDecorations::Client),
        // S6: the Wayland app_id must match the `eco.desktop` basename so GNOME
        // shows the neon icon in the window list.
        app_id: Some("eco".into()),
        ..Default::default()
    }
}

/// Main-thread state of the running application: the view, its window and the
/// commands coming from the indicator.
struct Shell {
    view: Entity<DictationView>,
    window: Option<WindowHandle<DictationView>>,
    commands: Sender<DriverCommand>,
    tray: Option<TrayHandle>,
    ui_commands: Receiver<UiCommand>,
    /// False only when there is no indicator to keep Eco reachable (S4).
    start_hidden: bool,
}

impl Shell {
    /// Waits for the next command from the tray menu (S3/S4).
    async fn next_ui_command(&self) -> Option<UiCommand> {
        self.ui_commands.recv_async().await.ok()
    }

    async fn handle(&mut self, command: UiCommand, cx: &mut AsyncApp) {
        if command == UiCommand::Quit {
            self.quit(cx);
            return;
        }
        let view = self.view.clone();
        view.update(cx, |view, cx| view.on_ui_command(command, cx));
        if command.presents_window() {
            self.present(cx).await;
        }
    }

    /// Opens the window on the section already selected in the view, or
    /// focuses the open one; the view keeps its state, so reopening shows the
    /// current dictation (S4/S5).
    async fn present(&mut self, cx: &mut AsyncApp) {
        if let Some(window) = self.window {
            // The X may have closed it since the handle was stored.
            let focused = window.update(cx, |_view, window, cx| {
                cx.notify();
                window.activate_window();
            });
            if focused.is_ok() {
                return;
            }
            self.window = None;
        }
        let view = self.view.clone();
        let opening = cx.update(|cx| {
            let bounds = Bounds::centered(None, size(px(680.), px(760.)), cx);
            cx.open_window(window_options(bounds), move |_window, _cx| view.clone())
        });
        match opening.await {
            Ok(window) => {
                self.window = Some(window);
                info!("ventana de Eco abierta");
            }
            Err(err) => error!(%err, "no se pudo abrir la ventana de Eco"),
        }
    }

    /// S5: «Salir» stops the dictation, the indicator and the application.
    fn quit(&mut self, cx: &mut AsyncApp) {
        info!("«Salir» desde la bandeja");
        let _ = self.commands.send(DriverCommand::Quit);
        if let Some(tray) = self.tray.take() {
            tray.shutdown();
        }
        cx.update(|cx| cx.quit());
    }
}

/// The dictation card.
struct DictationView {
    state: UiState,
    editor: Entity<EditorView>,
    /// Rediseño S9: the editor of the «Ver» modal, separate from «Dictar».
    modal_editor: Entity<EditorView>,
    /// Rediseño S9: the history entry open in the «Ver» modal.
    history_modal: Option<i64>,
    commands: Sender<DriverCommand>,
    gpu: bool,
    clipboard: Arc<dyn Clipboard>,
    notifier: Arc<dyn Notifier>,
    /// History entry being edited in the panel; edits are saved back (S12).
    history_id: Option<i64>,
    /// One-shot timer that clears the copy check.
    copy_feedback: Option<Task<()>>,
    /// Rediseño S8: counts copies so every copy replays the check animation.
    copy_count: u64,
    /// Rediseño S8: the history row whose «Copiar» shows the check.
    copied_entry: Option<i64>,
    /// S10: the delete modal is open and this range is selected; nothing is
    /// deleted until the confirm button is pressed.
    delete_modal: Option<HistoryDeleteRange>,
    /// S11: the settings row whose dropdown list is open, if any.
    open_dropdown: Option<usize>,
    /// S2: notice about the global shortcut, shown in «Ajustes». Stays empty
    /// off Windows, where the shortcut belongs to the desktop.
    hotkey_feedback: Feedback,
    /// S11: what «Iniciar con Windows» shows, read from the registry itself and
    /// refreshed after every change.
    autostart: Autostart,
    /// S11: why the last change of «Iniciar con Windows» failed, shown in
    /// «Ajustes»; a failure never closes the window.
    autostart_notice: Option<String>,
    /// S14: the box of the dropdown field, recorded while it is laid out, so a
    /// press on it is never mistaken for a press outside the open list.
    dropdown_field_area: TextArea,
    /// S12: the window button under the cursor, so its SVG shape can take the
    /// hover colour (an SVG does not inherit the button's text colour).
    hovered_control: Option<TitleBarButton>,
    /// S2/S3: the top-bar indicator, kept in step with the dictation state.
    tray: Option<TrayHandle>,
    /// Rediseño S3: images decoded once and reused on every frame.
    mic_icon: Arc<Image>,
    logo_icon: Arc<Image>,
    /// Rediseño S8: the copy check, dark on the gradient button and in the
    /// logo colours on the neutral ones.
    check_dark: Arc<Image>,
    check_accent: Arc<Image>,
    _events: Task<()>,
}

impl DictationView {
    fn new(channels: ViewChannels, cx: &mut Context<Self>) -> Self {
        // Load the price list and the history in the background: these commands
        // are answered with events, so the first paint stays instant.
        let _ = channels.commands.send(DriverCommand::LoadDevices);
        let _ = channels.commands.send(DriverCommand::LoadHistory);
        let editor = cx.new(EditorView::new);
        let modal_editor = cx.new(EditorView::new);
        let events = channels.events.clone();
        let task = cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv_async().await {
                let updated = this.update(cx, |view, cx| view.on_event(event, cx));
                if updated.is_err() {
                    break;
                }
            }
        });
        Self {
            state: UiState::default(),
            editor,
            modal_editor,
            history_modal: None,
            commands: channels.commands,
            gpu: channels.gpu,
            clipboard: clipboard(),
            notifier: notifier(),
            history_id: None,
            copy_feedback: None,
            copy_count: 0,
            copied_entry: None,
            delete_modal: None,
            open_dropdown: None,
            hotkey_feedback: Feedback::default(),
            autostart: crate::autostart::current(),
            autostart_notice: None,
            dropdown_field_area: TextArea::default(),
            hovered_control: None,
            tray: channels.tray,
            mic_icon: Arc::new(Image::from_bytes(ImageFormat::Svg, MIC_SVG.to_vec())),
            logo_icon: Arc::new(Image::from_bytes(ImageFormat::Svg, LOGO_SVG.to_vec())),
            check_dark: Arc::new(Image::from_bytes(ImageFormat::Svg, CHECK_DARK_SVG.to_vec())),
            check_accent: Arc::new(Image::from_bytes(
                ImageFormat::Svg,
                CHECK_ACCENT_SVG.to_vec(),
            )),
            _events: task,
        }
    }

    fn on_event(&mut self, event: DriverEvent, cx: &mut Context<Self>) {
        match event {
            DriverEvent::State(state) => {
                // S2: the icon follows every state change, with or without a window.
                if let Some(tray) = &self.tray {
                    tray.show(&state);
                }
                let leaves_ready = matches!(self.state.dictation, DictationState::Ready { .. });
                let leaves_history = self.state.history_editing;
                if (leaves_ready || leaves_history)
                    && !matches!(state, DictationState::Ready { .. })
                {
                    self.save_current_edit(cx);
                }
                if matches!(state, DictationState::Recording) {
                    self.state.elapsed = std::time::Duration::ZERO;
                    self.state.level = 0.0;
                    self.state.level_history.clear();
                    // Rediseño S2: a new recording brings the window back to «Dictar».
                    self.close_history_modal(cx);
                    self.delete_modal = None;
                    self.open_dropdown = None;
                    self.state.select_tab(Tab::Dictation);
                    self.state.history_editing = false;
                }
                if let DictationState::Ready { text } = &state {
                    self.editor.update(cx, |editor, cx| {
                        if editor.editor.text() != text {
                            editor.editor.set_text(text.clone());
                            cx.notify();
                        }
                    });
                    self.state.history_editing = false;
                    self.history_id = None;
                    self.state.copied = false;
                    if !text.is_empty() {
                        // S10: announce the result even when the window is hidden.
                        self.notifier.transcript_ready(text.clone());
                        // S11: optional automatic copy.
                        if self.state.settings.auto_copy
                            && let Err(err) = self.clipboard.set_text(text)
                        {
                            warn!(error = %err, "no se pudo copiar automáticamente");
                        }
                    }
                }
                self.state.dictation = state;
                self.state.notice = None;
            }
            DriverEvent::Recording { elapsed, level } => {
                self.state.elapsed = elapsed;
                self.state.push_level(level);
            }
            DriverEvent::Model(status) => self.state.model = status,
            DriverEvent::Notice(message) => self.state.notice = Some(message),
            DriverEvent::History(items) => self.state.history = items,
            DriverEvent::MissingAudio(paths) => self.state.missing_audio = paths,
            DriverEvent::HistoryCleanupPreview(counts) => self.state.cleanup_counts = counts,
            DriverEvent::HistorySaved(id) => self.history_id = Some(id),
            DriverEvent::Devices(devices) => self.state.devices = devices,
            DriverEvent::Settings(settings) => {
                self.state.settings = settings;
                // S2: Windows has no user shortcut for `eco toggle-dictado`, so
                // Eco registers the one the settings hold and follows every
                // change. A refused combination keeps the previous one working
                // and goes back to the settings, so `settings.json` never names
                // a shortcut that does not work.
                #[cfg(windows)]
                {
                    let outcome =
                        crate::hotkey::windows::sync(&self.commands, &self.state.settings.hotkey);
                    let restore = outcome.restore.clone();
                    self.hotkey_feedback
                        .after_sync(&self.state.settings.hotkey, outcome);
                    if let Some(restore) = restore {
                        let _ = self.commands.send(DriverCommand::SetHotkey(restore));
                    }
                }
            }
            DriverEvent::AudioUsage { deletable_bytes } => {
                self.state.audio_usage = Some(deletable_bytes);
            }
            DriverEvent::Stopped => {
                self.save_current_edit(cx);
                cx.quit();
                return;
            }
        }
        cx.notify();
    }

    fn toggle(&mut self) {
        let _ = self.commands.send(DriverCommand::Toggle);
    }

    fn retry(&mut self) {
        let _ = self.commands.send(DriverCommand::Retry);
    }

    fn dismiss(&mut self) {
        let _ = self.commands.send(DriverCommand::Dismiss);
    }

    fn download_models(&mut self) {
        let _ = self.commands.send(DriverCommand::DownloadModels);
    }

    /// Rediseño S2: a click on a tab of the top bar. «Historial» and «Ajustes»
    /// are only reachable while idle or ready, like the old buttons.
    fn select_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        if !present(&self.state).tabs_enabled && tab != Tab::Dictation {
            return;
        }
        // S10: changing tab closes the delete modal and deletes nothing.
        self.delete_modal = None;
        self.open_dropdown = None;
        self.close_history_modal(cx);
        if self.state.tab != tab {
            // S12: leaving «Dictar» keeps the edits of the open history entry,
            // as hiding the old transcript panel did.
            if self.state.tab == Tab::Dictation {
                self.save_current_edit(cx);
            }
            self.load_tab(tab);
        }
        self.state.select_tab(tab);
        info!(?tab, "pestaña elegida");
        cx.notify();
    }

    /// Asks the driver for the data a tab shows when it opens.
    fn load_tab(&self, tab: Tab) {
        match tab {
            Tab::Dictation => {}
            Tab::Settings => {
                let _ = self.commands.send(DriverCommand::LoadDevices);
                let _ = self.commands.send(DriverCommand::LoadAudioUsage);
            }
            Tab::History => {
                let _ = self.commands.send(DriverCommand::LoadHistory);
            }
        }
    }

    /// S4: opens a section without toggling it, used by the tray menu.
    fn open_section(&mut self, section: UiSection, cx: &mut Context<Self>) {
        // Rediseño S9: a tray line saves and closes the «Ver» modal like a tab.
        self.close_history_modal(cx);
        self.state.open_section(section);
        // S10: opening a section closes the delete modal and deletes nothing.
        self.delete_modal = None;
        self.open_dropdown = None;
        match section {
            UiSection::Transcript => info!("la bandeja abrió la transcripción"),
            UiSection::History => {
                self.load_tab(Tab::History);
                info!("la bandeja abrió el historial");
            }
            UiSection::Settings => {
                self.load_tab(Tab::Settings);
                info!("la bandeja abrió los ajustes");
            }
        }
        cx.notify();
    }

    /// S3/S4: a line of the tray menu. «Salir» is handled by [`Shell`], which
    /// also stops the indicator and quits the application.
    fn on_ui_command(&mut self, command: UiCommand, cx: &mut Context<Self>) {
        match command {
            UiCommand::OpenTranscript => self.open_section(UiSection::Transcript, cx),
            UiCommand::OpenHistory => self.open_section(UiSection::History, cx),
            UiCommand::OpenSettings => self.open_section(UiSection::Settings, cx),
            // S3: a double click keeps the selected section; `Shell` shows it.
            UiCommand::OpenWindow => {}
            UiCommand::Copy => self.copy(cx),
            UiCommand::Quit => {
                // Safety net: the driver answers a quit with DriverEvent::Stopped.
                self.save_current_edit(cx);
                let _ = self.commands.send(DriverCommand::Quit);
            }
        }
    }

    /// S10: «Borrar historial…» opens the confirmation modal over the list;
    /// nothing is deleted until the confirm button is pressed.
    fn open_delete_modal(&mut self, cx: &mut Context<Self>) {
        self.close_history_modal(cx);
        self.delete_modal = Some(HistoryDeleteRange::default());
        cx.notify();
    }

    /// S10: a click in the delete modal. Only «Borrar N entradas» sends the
    /// cleanup; choosing a range or cancelling leaves everything untouched.
    fn on_delete_click(&mut self, click: DeleteModalClick, cx: &mut Context<Self>) {
        let decision = delete_modal_click(self.delete_modal, &self.state.cleanup_counts, click);
        self.delete_modal = decision.open;
        if let Some(cleanup) = decision.cleanup {
            info!(?cleanup, "limpieza del historial confirmada");
            let _ = self.commands.send(DriverCommand::DeleteHistory(cleanup));
        }
        cx.notify();
    }

    fn apply_settings(&mut self, value: SettingsValue, cx: &mut Context<Self>) {
        // S11: «Iniciar con Windows» is not a `settings.json` value; the registry
        // value is written or removed here and its state is read back.
        if let SettingsValue::Autostart(enabled) = value {
            self.set_autostart(enabled, cx);
            return;
        }
        let command = match value {
            // S11: handled above, before any driver command.
            SettingsValue::Autostart(_) => return,
            SettingsValue::AutoCopy(enabled) => DriverCommand::SetAutoCopy(enabled),
            SettingsValue::Microphone(id) => DriverCommand::SetMicrophone(id),
            SettingsValue::Acceleration(acceleration) => {
                DriverCommand::SetAcceleration(acceleration)
            }
            SettingsValue::Language(language) => DriverCommand::SetLanguage(language),
            SettingsValue::Retention(retention) => DriverCommand::SetRetention(retention),
            SettingsValue::HistoryRetention(retention) => {
                DriverCommand::SetHistoryRetention(retention)
            }
            SettingsValue::Hotkey(hotkey) => DriverCommand::SetHotkey(hotkey),
        };
        info!(?command, "cambio de ajustes");
        let _ = self.commands.send(command);
    }

    /// S11: a press on «Iniciar con Windows». The registry is written or the
    /// value removed, and the switch then shows what the registry holds; a
    /// failure keeps the previous state and explains itself in «Ajustes».
    fn set_autostart(&mut self, enabled: bool, cx: &mut Context<Self>) {
        info!(enabled, "cambio de inicio con Windows");
        match crate::autostart::set(enabled) {
            Ok(()) => self.autostart_notice = None,
            Err(err) => {
                warn!(error = %err, "no se pudo cambiar el inicio con Windows");
                self.autostart_notice = Some(crate::autostart::failed_notice(&err));
            }
        }
        // The registry answers what the switch shows, never the setting we meant
        // to apply: a value Windows kept refusing reads back as off (S11).
        self.autostart = crate::autostart::current();
        cx.notify();
    }

    /// S12: writes the editor text back to the current history entry.
    fn save_current_edit(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.history_id else {
            return;
        };
        let text = self.editor.read(cx).editor.text().to_string();
        let _ = self
            .commands
            .send(DriverCommand::SaveHistoryText { id, text });
    }

    /// S9/rediseño S8: copies the edited text and shows the check for ~1.5 s.
    fn copy(&mut self, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).editor.text().to_string();
        info!(
            chars = text.chars().count(),
            "copiando la transcripción editada"
        );
        match self.clipboard.set_text(&text) {
            Ok(()) => {
                self.copied_entry = None;
                self.show_copy_feedback(cx);
            }
            Err(err) => {
                warn!(error = %err, "no se pudo copiar");
                self.state.notice = Some(err);
            }
        }
        // S9: repaint so the check and clipboard errors are visible.
        cx.notify();
        self.save_current_edit(cx);
    }

    fn copy_history_entry(&mut self, id: i64, cx: &mut Context<Self>) {
        let Some(item) = self.state.history.iter().find(|item| item.id == id) else {
            return;
        };
        let text = item.text.clone();
        match self.clipboard.set_text(&text) {
            Ok(()) => {
                self.copied_entry = Some(id);
                self.show_copy_feedback(cx);
            }
            Err(err) => {
                warn!(error = %err, "no se pudo copiar la entrada del historial");
                self.state.notice = Some(err);
            }
        }
    }

    /// Rediseño S9: «Ver» opens the entry in a modal over «Historial», with
    /// the full text ready to edit and copy.
    fn view_history_entry(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        // S10/S9: the two modals never share the screen.
        self.delete_modal = None;
        self.close_history_modal(cx);
        let Some(item) = self.state.history.iter().find(|item| item.id == id) else {
            return;
        };
        let text = item.text.clone();
        self.modal_editor.update(cx, |editor, cx| {
            editor.editor.set_text(text);
            cx.notify();
        });
        self.history_modal = Some(id);
        let focus = self.modal_editor.read(cx).focus_handle.clone();
        window.focus(&focus, cx);
        cx.notify();
    }

    /// Rediseño S9: saves the modal text when it changed (the history marks
    /// the entry «editado») and closes the modal.
    fn close_history_modal(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.history_modal.take() else {
            return;
        };
        self.save_modal_edit(id, cx);
        cx.notify();
    }

    /// Rediseño S9: sends the modal text to the history only when it differs
    /// from the stored one.
    fn save_modal_edit(&mut self, id: i64, cx: &mut Context<Self>) {
        let text = self.modal_editor.read(cx).editor.text().to_string();
        if let Some(text) = modal_text_to_save(&self.state.history, id, &text) {
            let _ = self
                .commands
                .send(DriverCommand::SaveHistoryText { id, text });
        }
    }

    /// Rediseño S8/S9: copies the modal text, shows the check and saves an edit.
    fn copy_history_modal(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.history_modal else {
            return;
        };
        let text = self.modal_editor.read(cx).editor.text().to_string();
        match self.clipboard.set_text(&text) {
            Ok(()) => {
                self.copied_entry = Some(id);
                self.show_copy_feedback(cx);
            }
            Err(err) => {
                warn!(error = %err, "no se pudo copiar la entrada del historial");
                self.state.notice = Some(err);
            }
        }
        self.save_modal_edit(id, cx);
        cx.notify();
    }

    /// Rediseño S9: the «Ver» modal; the backdrop blocks the list behind it.
    fn history_modal(&self, id: i64, cx: &mut Context<Self>) -> Option<AnyElement> {
        let item = self.state.history.iter().find(|item| item.id == id)?;
        let text_changed = self.modal_editor.read(cx).editor.text() != item.text.as_str();
        let mut title = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .child(div().font_weight(FontWeight::SEMIBOLD).child("Dictado"))
            .child(div().text_sm().text_color(palette::muted()).child(format!(
                "· {} · {}",
                format_history_date(&item.created_at),
                format_mmss(item.duration)
            )));
        if item.edited || text_changed {
            title = title.child(edited_mark());
        }
        let actions = div()
            .flex()
            .flex_row()
            .justify_end()
            .gap(px(8.))
            .mt(px(12.))
            .child(button(
                "historial-modal-cerrar".to_string(),
                "Cerrar".to_string(),
                ButtonKind::Neutral,
                false,
                cx.listener(|this, _: &MouseUpEvent, _window, cx| this.close_history_modal(cx)),
            ))
            .child(self.copy_button(
                "historial-modal-copiar".to_string(),
                history_copy_confirmed(self.copied_entry, self.state.copied, id),
                ButtonKind::Primary,
                false,
                cx.listener(|this, _: &MouseUpEvent, _window, cx| this.copy_history_modal(cx)),
            ));
        let card = glass_card()
            .id("historial-modal")
            .w_full()
            .max_w(px(560.))
            .bg(palette::modal())
            .px(px(18.))
            .py(px(16.))
            .child(title.mb(px(10.)))
            .child(
                div()
                    .id("historial-modal-editor")
                    .w_full()
                    .min_h(px(160.))
                    .max_h(px(320.))
                    .overflow_y_scroll()
                    .rounded(px(12.))
                    .border_1()
                    .border_color(palette::line())
                    .bg(palette::well())
                    .px(px(14.))
                    .py(px(12.))
                    .child(self.modal_editor.clone()),
            )
            .child(actions);
        Some(
            div()
                .id("historial-modal-fondo")
                .absolute()
                // Below the top bar: tabs and window buttons stay usable, and a
                // tab change saves and closes the modal.
                .top(px(TITLE_BAR_HEIGHT))
                .bottom_0()
                .left_0()
                .right_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .p(px(24.))
                .bg(rgba(0x00000099))
                .child(card)
                .into_any_element(),
        )
    }

    /// S10: the «Borrar historial…» modal. The ranges only choose; the confirm
    /// button names the count and is the only click that deletes anything.
    fn delete_modal_overlay(
        &self,
        selected: HistoryDeleteRange,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let view = delete_modal_view(selected, &self.state.cleanup_counts);
        let mut ranges = div().flex().flex_col().gap(px(2.)).mt(px(12.));
        for choice in view.ranges {
            let range = choice.range;
            let dot = div()
                .flex_none()
                .size(px(8.))
                .rounded_full()
                .bg(if choice.selected {
                    palette::accent()
                } else {
                    palette::line_strong()
                });
            let option = div()
                .id(format!("historial-borrar-rango-{range:?}"))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.))
                .h(px(32.))
                .px(px(10.))
                .rounded(px(8.))
                .cursor_pointer()
                .text_color(if choice.selected {
                    palette::text()
                } else {
                    palette::muted()
                })
                .hover(|style| style.bg(rgba(0xffffff0d)).text_color(palette::text()))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseUpEvent, _window, cx| {
                        this.on_delete_click(DeleteModalClick::Range(range), cx);
                    }),
                )
                .child(dot)
                .child(div().child(choice.label));
            ranges = ranges.child(if choice.selected {
                option.bg(palette::glass_selected())
            } else {
                option
            });
        }
        let confirm = if view.confirm_enabled {
            button(
                "historial-borrar-confirmar".to_string(),
                view.confirm_label.clone(),
                ButtonKind::Danger,
                false,
                cx.listener(|this, _: &MouseUpEvent, _window, cx| {
                    this.on_delete_click(DeleteModalClick::Confirm, cx);
                }),
            )
            .into_any_element()
        } else {
            // S10: with nothing to delete the button reads «Nada que borrar»
            // and cannot be pressed.
            div()
                .id("historial-borrar-confirmar")
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .h(px(36.))
                .px(px(16.))
                .rounded(px(10.))
                .border_1()
                .border_color(rgba(0xff6b6b40))
                .bg(rgba(0xff3b4e14))
                .text_color(rgba(0xffc9c980))
                .child(view.confirm_label.clone())
                .into_any_element()
        };
        let actions = div()
            .flex()
            .flex_row()
            .justify_end()
            .gap(px(8.))
            .mt(px(14.))
            .child(button(
                "historial-borrar-cancelar".to_string(),
                "Cancelar".to_string(),
                ButtonKind::Neutral,
                false,
                cx.listener(|this, _: &MouseUpEvent, _window, cx| {
                    this.on_delete_click(DeleteModalClick::Cancel, cx);
                }),
            ))
            .child(confirm);
        let card = glass_card()
            .id("historial-borrar")
            .w_full()
            .max_w(px(420.))
            .bg(palette::modal())
            .px(px(18.))
            .py(px(16.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(view.title.clone()),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(palette::muted())
                    .mt(px(4.))
                    .child("Elegí qué entradas borrar; sus audios se borran con ellas."),
            )
            .child(ranges)
            .child(actions);
        div()
            .id("historial-borrar-fondo")
            .absolute()
            .top(px(TITLE_BAR_HEIGHT))
            .bottom_0()
            .left_0()
            .right_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .p(px(24.))
            .bg(rgba(0x00000099))
            // S10: clicking outside closes the modal and deletes nothing.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                    this.on_delete_click(DeleteModalClick::Cancel, cx);
                }),
            )
            .child(card)
            .into_any_element()
    }

    /// Starts the single feedback timer; no continuous redraws (S9). The new
    /// `copy_count` gives the check a fresh id, so its animation plays again.
    fn show_copy_feedback(&mut self, cx: &mut Context<Self>) {
        self.state.copied = true;
        self.copy_count += 1;
        self.copy_feedback = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPY_FEEDBACK).await;
            let _ = this.update(cx, |view, cx| {
                view.state.copied = false;
                cx.notify();
            });
        }));
    }

    fn perform(&mut self, action: Action, cx: &mut Context<Self>) {
        match action {
            Action::Grab | Action::Stop => self.toggle(),
            Action::Retry => self.retry(),
            Action::Dismiss => self.dismiss(),
            Action::DownloadModels => self.download_models(),
            Action::Copy => self.copy(cx),
        }
    }
}

impl Render for DictationView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = present(&self.state);
        // Rediseño S2: one tab at a time, in a body that scrolls when it does not fit.
        let body = match view.tab {
            Tab::Dictation => self.dictation_tab(&view, cx),
            Tab::History => self.history_tab(cx),
            Tab::Settings => self.settings_tab(cx),
        };
        let main = div()
            .id("eco-body")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_y_scroll()
            .p(px(18.))
            .child(body);
        // The bar is built last because its buttons borrow the context.
        let top_bar = self.top_bar(&view, window, cx);
        div()
            .id("eco-dictation")
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(palette::background())
            .text_color(palette::text())
            .font_family("sans-serif")
            .child(background_scene())
            .child(
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(top_bar)
                    .child(main),
            )
            .children(
                self.history_modal
                    .filter(|_| view.tab == Tab::History && self.delete_modal.is_none())
                    .and_then(|id| self.history_modal(id, cx)),
            )
            // S10: the delete modal shares the History tab with «Ver»; only one
            // of the two is ever open.
            .children(
                self.delete_modal
                    .filter(|_| view.tab == Tab::History)
                    .map(|selected| self.delete_modal_overlay(selected, cx)),
            )
    }
}

/// Rediseño S9: the short «editado» mark of a changed history entry.
fn edited_mark() -> impl IntoElement {
    div()
        .flex_none()
        .px(px(6.))
        .rounded(px(6.))
        .border_1()
        .border_color(rgba(0x3ee8ff59))
        .text_xs()
        .text_color(palette::accent())
        .child("editado")
}

/// Rediseño S1: the soft background the glass sits on. GPUI cannot blur what
/// lies behind an element, so the light itself is soft: three blurred glows in
/// the logo colours. It is static, so it never causes a redraw.
fn background_scene() -> impl IntoElement {
    let glow = |left: f32, top: f32, color: u32| {
        div()
            .absolute()
            .left(relative(left))
            .top(relative(top))
            .size(px(8.))
            .rounded_full()
            .shadow(vec![BoxShadow {
                color: rgba(color).into(),
                offset: point(px(0.), px(0.)),
                blur_radius: px(260.),
                spread_radius: px(150.),
                inset: false,
            }])
    };
    div()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .child(glow(0.16, 0.10, 0x39ffb03d))
        .child(glow(0.88, 0.28, 0x3ee8ff36))
        .child(glow(0.46, 1.0, 0x2e5cff30))
}

/// Rediseño S1: a translucent card with a thin light border.
fn glass_card() -> Div {
    div()
        .flex()
        .flex_col()
        .rounded(px(18.))
        .border_1()
        .border_color(palette::line())
        .bg(palette::glass())
        .shadow(vec![BoxShadow {
            color: rgba(0x00000052).into(),
            offset: point(px(0.), px(12.)),
            blur_radius: px(32.),
            spread_radius: px(0.),
            inset: false,
        }])
}

/// The look of a button of the redesigned window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ButtonKind {
    /// Logo gradient with dark text: the main action of a card («Copiar»).
    Primary,
    Neutral,
    /// Destructive: «Todo», «Borrar audios ahora».
    Danger,
}

/// A button of the redesigned window; `small` is used inside lists.
fn button(
    id: String,
    label: String,
    kind: ButtonKind,
    small: bool,
    on_click: impl Fn(&MouseUpEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    button_with(id, label.into_any_element(), kind, small, on_click)
}

/// [`button`] with any content, such as the copy check (rediseño S8).
fn button_with(
    id: String,
    content: AnyElement,
    kind: ButtonKind,
    small: bool,
    on_click: impl Fn(&MouseUpEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<Div> {
    let element = div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .border_1()
        .cursor_pointer()
        .on_mouse_up(MouseButton::Left, on_click)
        .child(content);
    let element = if small {
        element.h(px(30.)).px(px(11.)).rounded(px(8.)).text_sm()
    } else {
        element.h(px(36.)).px(px(16.)).rounded(px(10.))
    };
    match kind {
        ButtonKind::Primary => element
            .border_color(rgba(0x00000000))
            .bg(accent_gradient())
            .text_color(palette::on_accent())
            .font_weight(FontWeight::SEMIBOLD)
            .hover(|style| style.opacity(0.9)),
        ButtonKind::Neutral => element
            .border_color(palette::line_strong())
            .bg(palette::glass_raised())
            .hover(|style| style.bg(palette::glass_selected())),
        ButtonKind::Danger => element
            .border_color(rgba(0xff6b6b73))
            .bg(rgba(0xff3b4e1f))
            .text_color(rgb(0xffc9c9))
            .hover(|style| style.bg(rgba(0xff3b4e38))),
    }
}

/// Ease-out with a small overshoot, so the copy check pops in (rediseño S8).
fn back_out(t: f32) -> f32 {
    const C1: f32 = 1.701_58;
    const C3: f32 = C1 + 1.;
    1. + C3 * (t - 1.).powi(3) + C1 * (t - 1.).powi(2)
}

/// The logo gradient, green to cyan, as a background.
fn accent_gradient() -> gpui::Background {
    linear_gradient(
        135.,
        linear_color_stop(palette::accent_green(), 0.),
        linear_color_stop(palette::accent(), 1.),
    )
}

/// The colour of the status dot of each tone.
fn tone_color(tone: Tone) -> Rgba {
    match tone {
        Tone::Idle => palette::dim(),
        Tone::Recording | Tone::Error => palette::recording(),
        Tone::Working => palette::accent(),
        Tone::Ready => palette::ready(),
    }
}

/// The three window controls of Eco's own top bar (S8).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TitleBarButton {
    Minimize,
    Maximize,
    Close,
}

impl TitleBarButton {
    /// Drawn in this order, like the title bar of any other program (S8/L14).
    const ALL: [Self; 3] = [Self::Minimize, Self::Maximize, Self::Close];

    fn id(self) -> &'static str {
        match self {
            Self::Minimize => "barra-minimizar",
            Self::Maximize => "barra-maximizar",
            Self::Close => "barra-cerrar",
        }
    }

    /// What the button is for the system, where [`NATIVE_CAPTION`] holds.
    fn area(self) -> WindowControlArea {
        match self {
            Self::Minimize => WindowControlArea::Min,
            Self::Maximize => WindowControlArea::Max,
            Self::Close => WindowControlArea::Close,
        }
    }

    /// S12: the shape drawn inside the button («Restaurar» while maximized).
    fn icon(self, maximized: bool) -> TitleBarIcon {
        match self {
            Self::Minimize => TitleBarIcon::Minimize,
            Self::Maximize if maximized => TitleBarIcon::Restore,
            Self::Maximize => TitleBarIcon::Maximize,
            Self::Close => TitleBarIcon::Close,
        }
    }

    /// Hover colours: only close turns red (#c42b1c), as the old ✕ did (S8).
    fn hover_colors(self) -> (gpui::Rgba, gpui::Rgba) {
        match self {
            Self::Close => (rgb(0xc42b1c), rgb(0xffffff)),
            _ => (rgb(0x33363b), rgb(0xe6e6e6)),
        }
    }
}

/// S12: the icons of the window controls, drawn as shapes instead of font
/// glyphs so the minimize line can sit low and the three look the same size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TitleBarIcon {
    Minimize,
    Maximize,
    Restore,
    Close,
}

impl TitleBarIcon {
    /// Every icon, so tests can keep the set consistent (S12).
    #[cfg(test)]
    const ALL: [Self; 4] = [Self::Minimize, Self::Maximize, Self::Restore, Self::Close];
    /// The square box every icon is drawn in.
    const BOX: f32 = 16.;
    /// Width and height the icons cover inside the box: the close X reads as
    /// big as the maximize square (S12).
    const EXTENT: f32 = 10.;
    /// Stroke width of the shapes, the same on every icon.
    const STROKE: f32 = 1.4;

    /// The pieces of the icon inside the shared box. Minimize is a low line,
    /// like the title bar of the other Wayland programs (S12).
    fn shapes(self) -> Vec<IconShape> {
        let left = (Self::BOX - Self::EXTENT) / 2.;
        let top = left;
        let right = left + Self::EXTENT;
        let bottom = top + Self::EXTENT;
        // Adwaita keeps the minimize line near the bottom of the icon box.
        let low = Self::BOX - 4.;
        match self {
            Self::Minimize => vec![IconShape::Line {
                from: (left, low),
                to: (right, low),
            }],
            Self::Maximize => vec![IconShape::Square {
                origin: (left, top),
                side: Self::EXTENT,
            }],
            // S12: the front square plus the two edges of the window behind it.
            Self::Restore => vec![
                IconShape::Square {
                    origin: (left, top + 2.),
                    side: Self::EXTENT - 2.,
                },
                IconShape::Line {
                    from: (left + 2., top),
                    to: (right, top),
                },
                IconShape::Line {
                    from: (right, top),
                    to: (right, bottom - 2.),
                },
            ],
            Self::Close => vec![
                IconShape::Line {
                    from: (left, top),
                    to: (right, bottom),
                },
                IconShape::Line {
                    from: (right, top),
                    to: (left, bottom),
                },
            ],
        }
    }

    /// (left, top, right, bottom) of everything the icon draws.
    #[cfg(test)]
    fn bounds(self) -> (f32, f32, f32, f32) {
        self.shapes().into_iter().map(IconShape::bounds).fold(
            (f32::MAX, f32::MAX, f32::MIN, f32::MIN),
            |(left, top, right, bottom), (x1, y1, x2, y2)| {
                (left.min(x1), top.min(y1), right.max(x2), bottom.max(y2))
            },
        )
    }

    /// The SVG the window paints with the button's colour (S12).
    fn svg(self) -> String {
        let stroke = Self::STROKE;
        let mut shapes = String::new();
        for shape in self.shapes() {
            match shape {
                IconShape::Line {
                    from: (x1, y1),
                    to: (x2, y2),
                } => shapes.push_str(&format!(
                    "<path d=\"M{x1:.1} {y1:.1}L{x2:.1} {y2:.1}\" fill=\"none\" stroke=\"#ffffff\" stroke-width=\"{stroke}\"/>"
                )),
                IconShape::Square {
                    origin: (x, y),
                    side,
                } => shapes.push_str(&format!(
                    "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{side:.1}\" height=\"{side:.1}\" fill=\"none\" stroke=\"#ffffff\" stroke-width=\"{stroke}\"/>"
                )),
            }
        }
        let box_ = Self::BOX;
        format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {box_} {box_}\" width=\"{box_}\" height=\"{box_}\">{shapes}</svg>"
        )
    }
}

/// S12: one piece of a window icon, in the shared box.
#[derive(Clone, Copy, Debug, PartialEq)]
enum IconShape {
    /// A straight segment.
    Line { from: (f32, f32), to: (f32, f32) },
    /// A square outline.
    Square { origin: (f32, f32), side: f32 },
}

impl IconShape {
    /// (left, top, right, bottom) this piece covers.
    #[cfg(test)]
    fn bounds(self) -> (f32, f32, f32, f32) {
        match self {
            Self::Line {
                from: (x1, y1),
                to: (x2, y2),
            } => (x1.min(x2), y1.min(y2), x1.max(x2), y1.max(y2)),
            Self::Square {
                origin: (x, y),
                side,
            } => (x, y, x + side, y + side),
        }
    }
}

/// What a left press on the bar does (S8): the second click maximizes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TitleBarPress {
    Move,
    ToggleMaximize,
}

fn title_bar_press(click_count: usize) -> TitleBarPress {
    if click_count >= 2 {
        TitleBarPress::ToggleMaximize
    } else {
        TitleBarPress::Move
    }
}

impl DictationView {
    /// S8 + rediseño S2: Eco draws its own title bar. GNOME on Wayland draws no
    /// system title bar for a GPUI window (and `TitlebarOptions` is a no-op on
    /// Linux), so this strip is the window's only chrome: the brand on the
    /// left, the tabs in the centre and minimize, maximize/restore and close on
    /// the right.
    fn top_bar(
        &self,
        view: &Presentation,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let maximized = window.is_maximized();
        let mut controls = div().flex().flex_row().items_center().gap(px(2.));
        for button in TitleBarButton::ALL {
            controls = controls.child(self.title_bar_button(button, maximized, cx));
        }
        let mut tabs = div()
            .flex_none()
            .flex()
            .flex_row()
            .gap(px(4.))
            .p(px(4.))
            .rounded(px(12.))
            .border_1()
            .border_color(palette::line())
            .bg(rgba(0xffffff0a));
        for tab in Tab::ALL {
            tabs = tabs.child(self.tab_button(tab, view, cx));
        }
        let brand = div()
            .flex_1()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(9.))
            .child(img(self.logo_icon.clone()).size(px(22.)))
            .child(div().font_weight(FontWeight::SEMIBOLD).child("Eco"))
            .child(
                div()
                    .text_xs()
                    .text_color(palette::dim())
                    .child("dictado local"),
            );
        div()
            .id("barra-superior")
            .flex_none()
            .w_full()
            .h(px(TITLE_BAR_HEIGHT))
            .flex()
            .flex_row()
            .items_center()
            .pl(px(16.))
            .pr(px(10.))
            .bg(rgba(0x080b0e59))
            .border_b_1()
            .border_color(palette::line())
            .map(|bar| {
                if NATIVE_CAPTION {
                    // The system drags and double-click maximizes here, as on
                    // any title bar.
                    return bar.window_control_area(WindowControlArea::Drag);
                }
                // S8/L14: anywhere outside the buttons drags the window. The move
                // needs the press serial, so it starts inside the mouse-down event.
                bar.on_mouse_down(MouseButton::Left, |event, window, _cx| {
                    match title_bar_press(event.click_count) {
                        TitleBarPress::Move => window.start_window_move(),
                        TitleBarPress::ToggleMaximize => {
                            // Same as the maximize button, glyph refresh included.
                            window.zoom_window();
                            window.refresh();
                        }
                    }
                })
                // Extra: the compositor's own window menu on a right click.
                .on_mouse_down(MouseButton::Right, |event, window, _cx| {
                    window.show_window_menu(event.position);
                })
            })
            .child(brand)
            .child(tabs)
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .child(controls),
            )
    }

    /// Rediseño S2: one tab of the bar. The press stops here so it never drags
    /// the window; «Historial» and «Ajustes» look dim and do nothing while a
    /// dictation is in progress.
    fn tab_button(
        &self,
        tab: Tab,
        view: &Presentation,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected = view.tab == tab;
        let enabled = view.tabs_enabled || tab == Tab::Dictation;
        let element = div()
            .id(match tab {
                Tab::Dictation => "pestana-dictar",
                Tab::History => "pestana-historial",
                Tab::Settings => "pestana-ajustes",
            })
            .h(px(32.))
            .px(px(16.))
            .flex()
            .items_center()
            .rounded(px(9.))
            .border_b_2()
            // Not part of the area that drags the window.
            .when(NATIVE_CAPTION, |tab| tab.occlude())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(tab.label());
        if selected {
            element
                .bg(palette::glass_selected())
                .border_color(palette::accent())
                .text_color(palette::text())
        } else if enabled {
            element
                .border_color(rgba(0x00000000))
                .text_color(palette::muted())
                .cursor_pointer()
                .hover(|style| style.bg(rgba(0xffffff0d)).text_color(palette::text()))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseUpEvent, _window, cx| {
                        this.select_tab(tab, cx)
                    }),
                )
        } else {
            element
                .border_color(rgba(0x00000000))
                .text_color(rgba(0x868d9580))
        }
    }

    /// One control of the bar (S8). The press stops here so the bar below never
    /// starts a window move, and the action runs on release.
    fn title_bar_button(
        &self,
        button: TitleBarButton,
        maximized: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (hover_background, hover_text) = button.hover_colors();
        let hovered = self.hovered_control == Some(button);
        let icon = button.icon(maximized).svg();
        let element = div()
            .id(button.id())
            .flex_none()
            .size(px(TITLE_BAR_BUTTON_SIZE))
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .cursor_pointer()
            .hover(move |style| style.bg(hover_background))
            .on_hover(cx.listener(move |this, is_hovered: &bool, _window, cx| {
                let next = if *is_hovered {
                    Some(button)
                } else if this.hovered_control == Some(button) {
                    None
                } else {
                    this.hovered_control
                };
                if this.hovered_control != next {
                    this.hovered_control = next;
                    cx.notify();
                }
            }))
            // `occlude` keeps the bar's drag area from covering the button.
            .when(NATIVE_CAPTION, |element| {
                element.occlude().window_control_area(button.area())
            })
            .child(
                svg()
                    .data(icon.as_bytes())
                    .size(px(TitleBarIcon::BOX))
                    .text_color(if hovered {
                        hover_text
                    } else {
                        palette::muted()
                    }),
            );
        if NATIVE_CAPTION && button == TitleBarButton::Maximize {
            // The system maximizes and restores; a handled press would stop it.
            return element;
        }
        let element = element.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        match button {
            TitleBarButton::Minimize => {
                element.on_mouse_up(MouseButton::Left, |_, window, _| window.minimize_window())
            }
            TitleBarButton::Maximize => element.on_mouse_up(
                MouseButton::Left,
                cx.listener(|_this, _: &MouseUpEvent, window, cx| {
                    window.zoom_window();
                    cx.notify();
                }),
            ),
            // S5: closing only drops the window; Eco stays in the top bar and
            // `Shell::present` reopens it from a menu section or a double click.
            TitleBarButton::Close => element.on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, window, cx| {
                    // Rediseño S9 (review R4-001): closing the window keeps the
                    // edit of an open «Ver» modal.
                    this.close_history_modal(cx);
                    // The view outlives the window: without this the ✕ stays
                    // lit when it opens again.
                    this.hovered_control = None;
                    window.remove_window();
                }),
            ),
        }
    }

    /// Rediseño S3: the «Dictar» tab — notices, the hero card with the record
    /// button and, when there is text, the «Transcripción» card.
    fn dictation_tab(&self, view: &Presentation, cx: &mut Context<Self>) -> AnyElement {
        let mut column = div().flex().flex_col().gap(px(14.));
        if let Some(error) = &view.error {
            column = column.child(error_box(error.clone()));
        }
        if view.download_visible {
            column = column.child(self.model_box(view));
        }
        if let Some(message) = &view.message {
            column = column.child(
                div()
                    .text_sm()
                    .text_color(palette::muted())
                    .child(message.clone()),
            );
        }
        column = column.child(self.hero(view, cx));
        if view.transcript_visible {
            column = column.child(self.transcript_card(view, cx));
        }
        column.into_any_element()
    }

    fn hero(&self, view: &Presentation, cx: &mut Context<Self>) -> impl IntoElement {
        let status = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .px(px(12.))
            .py(px(4.))
            .rounded_full()
            .border_1()
            .border_color(palette::line())
            .bg(rgba(0xffffff0f))
            .font_weight(FontWeight::SEMIBOLD)
            .child(div().size(px(9.)).rounded_full().bg(tone_color(view.tone)))
            .child(view.status.clone());

        let recording = view.has(Action::Stop);
        let mut activity = div()
            .flex_none()
            .h(px(ACTIVITY_HEIGHT))
            .w(px(360.))
            .flex()
            .items_center()
            .justify_center();
        activity = match view.progress {
            Some(percent) => activity.child(progress_bar(percent)),
            None => activity.child(level_meter(
                view.level.map(|_| meter_bars(&self.state.level_history)),
            )),
        };

        let mut others = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .justify_center()
            .gap(px(8.));
        for action in &view.actions {
            let (label, kind) = match action {
                Action::Retry => ("Reintentar", ButtonKind::Neutral),
                Action::Dismiss => ("Entendido", ButtonKind::Neutral),
                Action::DownloadModels => ("Descargar modelos", ButtonKind::Primary),
                // The record button and «Copiar» live elsewhere.
                Action::Grab | Action::Stop | Action::Copy => continue,
            };
            let action = *action;
            others = others.child(button(
                format!("accion-{action:?}"),
                label.to_string(),
                kind,
                false,
                cx.listener(move |this, _: &MouseUpEvent, _window, cx| this.perform(action, cx)),
            ));
        }

        let mut chips = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .justify_center()
            .gap(px(6.));
        for chip in settings_chips(&self.state.settings, self.gpu) {
            chips = chips.child(
                div()
                    .px(px(10.))
                    .py(px(3.))
                    .rounded_full()
                    .border_1()
                    .border_color(palette::line())
                    .bg(rgba(0xffffff0a))
                    .text_xs()
                    .text_color(palette::muted())
                    .child(chip),
            );
        }

        glass_card()
            .items_center()
            .gap(px(10.))
            .px(px(20.))
            .pt(px(22.))
            .pb(px(18.))
            .child(status)
            .child(self.record_button(view, cx))
            .child(
                div()
                    .text_sm()
                    .text_color(palette::muted())
                    .child(if recording { "Detener" } else { "Grabar" }),
            )
            .child(
                // S15: the timer is the live one while recording and the last
                // dictation's when quiet; only the latter carries its caption.
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(
                        div()
                            .text_size(px(30.))
                            .font_family("monospace")
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(
                                view.timer
                                    .clone()
                                    .unwrap_or_else(|| format_mmss(self.state.elapsed)),
                            ),
                    )
                    .children(view.timer_caption.clone().map(|caption| {
                        div().text_xs().text_color(palette::muted()).child(caption)
                    })),
            )
            .child(activity)
            .child(others)
            .child(chips)
    }

    /// Rediseño S3: the big round button. A gradient ring around a dark disc;
    /// red while recording, dimmed while Eco is busy and cannot record.
    fn record_button(&self, view: &Presentation, cx: &mut Context<Self>) -> impl IntoElement {
        let recording = view.has(Action::Stop);
        let available = recording || view.has(Action::Grab);
        let (ring, disc, glow) = if recording {
            (
                linear_gradient(
                    135.,
                    linear_color_stop(rgb(0xff7a88), 0.),
                    linear_color_stop(palette::recording(), 1.),
                ),
                rgb(0x1a0b0e),
                rgba(0xff3b4e73),
            )
        } else {
            (accent_gradient(), rgb(0x0b1512), rgba(0x3ee8ff47))
        };
        let element = div()
            .id("boton-grabar")
            .flex_none()
            .size(px(104.))
            .rounded_full()
            .p(px(1.5))
            .bg(ring)
            .shadow(vec![BoxShadow {
                color: glow.into(),
                offset: point(px(0.), px(0.)),
                blur_radius: px(28.),
                spread_radius: px(0.),
                inset: false,
            }])
            .child(
                div()
                    .size_full()
                    .rounded_full()
                    .bg(disc)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(img(self.mic_icon.clone()).size(px(44.))),
            );
        if available {
            let action = if recording {
                Action::Stop
            } else {
                Action::Grab
            };
            element
                .cursor_pointer()
                .hover(|style| style.opacity(0.92))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseUpEvent, _window, cx| {
                        this.perform(action, cx)
                    }),
                )
        } else {
            element.opacity(0.6)
        }
    }

    fn model_box(&self, view: &Presentation) -> impl IntoElement {
        let mut box_ = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(14.))
            .rounded(px(14.))
            .border_1()
            .border_color(rgba(0xf5c5426b))
            .bg(rgba(0xf5c5421a))
            .child(
                div()
                    .text_color(rgb(0xf5d36b))
                    .child("Modelos de transcripción (~1,6 GB, se verifican con SHA-256)."),
            );
        if let Some(percent) = view.download_percent {
            box_ = box_.child(progress_bar(percent));
        }
        box_
    }

    /// Rediseño S8: «Copiar», or only a check that pops in with a short
    /// animation while the copy feedback lasts. The button keeps its width.
    fn copy_button(
        &self,
        id: String,
        confirmed: bool,
        kind: ButtonKind,
        small: bool,
        on_click: impl Fn(&MouseUpEvent, &mut Window, &mut App) + 'static,
    ) -> impl IntoElement {
        let content = if confirmed {
            let icon = if kind == ButtonKind::Primary {
                self.check_dark.clone()
            } else {
                self.check_accent.clone()
            };
            let full = if small { 16. } else { 20. };
            img(icon)
                .size(px(full))
                .with_animation(
                    format!("{id}-check-{}", self.copy_count),
                    Animation::new(COPY_CHECK_ANIMATION).with_easing(back_out),
                    move |check, delta| {
                        check
                            .size(px(full * delta.max(0.2)))
                            .opacity(delta.clamp(0., 1.))
                    },
                )
                .into_any_element()
        } else {
            "Copiar".into_any_element()
        };
        button_with(id, content, kind, small, on_click).min_w(px(if small { 72. } else { 92. }))
    }

    /// Rediseño S3: the editor card, shown whenever there is text.
    fn transcript_card(&self, view: &Presentation, cx: &mut Context<Self>) -> impl IntoElement {
        let mut actions = div().flex().flex_row().gap(px(8.)).mt(px(12.));
        if view.has(Action::Copy) {
            actions = actions.child(self.copy_button(
                "accion-Copy".to_string(),
                view.copy_confirmed,
                ButtonKind::Primary,
                false,
                cx.listener(|this, _: &MouseUpEvent, _window, cx| this.perform(Action::Copy, cx)),
            ));
        }
        glass_card()
            .id("transcript-panel")
            .px(px(18.))
            .py(px(16.))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_baseline()
                    .justify_between()
                    .gap(px(12.))
                    .mb(px(10.))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Transcripción"),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(palette::muted())
                            .child("Corregí el texto antes de copiarlo."),
                    ),
            )
            .child(
                div()
                    .id("transcript-editor")
                    .w_full()
                    .min_h(px(118.))
                    .max_h(px(220.))
                    .overflow_y_scroll()
                    .rounded(px(12.))
                    .border_1()
                    .border_color(palette::line())
                    .bg(palette::well())
                    .px(px(14.))
                    .py(px(12.))
                    .child(self.editor.clone()),
            )
            .child(actions)
    }

    /// Rediseño S4: the «Historial» tab, one glass card with the list.
    fn history_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let view = history_view(true, &self.state.history, |path| {
            !self.state.missing_audio.contains(path)
        });
        let title = div()
            .flex()
            .flex_row()
            .items_baseline()
            .gap(px(6.))
            .child(div().font_weight(FontWeight::SEMIBOLD).child("Historial"))
            .child(
                div()
                    .text_sm()
                    .text_color(palette::muted())
                    .child("· más reciente primero"),
            );
        let mut header = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .child(title);
        let mut card = glass_card().id("history-panel").px(px(18.)).py(px(16.));
        if view.rows.is_empty() {
            return card
                .child(header)
                .child(
                    div()
                        .mt(px(12.))
                        .text_sm()
                        .text_color(palette::muted())
                        .child("Todavía no hay dictados guardados."),
                )
                .into_any_element();
        }
        // S10: one button; the confirmation modal carries the ranges and the
        // count, so the row no longer looks like a set of filters.
        header = header.child(button(
            "historial-borrar-abrir".to_string(),
            "Borrar historial…".to_string(),
            ButtonKind::Danger,
            true,
            cx.listener(|this, _: &MouseUpEvent, _window, cx| this.open_delete_modal(cx)),
        ));
        card = card.child(header);
        let mut list = div().flex().flex_col().mt(px(12.));
        for (index, row) in view.rows.into_iter().enumerate() {
            let id = row.id;
            let mut preview = div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .overflow_hidden();
            if !row.audio.is_empty() {
                preview = preview.child(
                    div()
                        .flex_none()
                        .px(px(6.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(palette::line())
                        .text_xs()
                        .text_color(palette::dim())
                        .child(row.audio),
                );
            }
            if !row.edited.is_empty() {
                preview = preview.child(edited_mark());
            }
            preview = preview.child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(row.preview),
            );
            let mut line = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(12.))
                .px(px(6.))
                .py(px(10.))
                .child(
                    div()
                        .flex_none()
                        .w(px(118.))
                        .text_sm()
                        .font_family("monospace")
                        .text_color(palette::muted())
                        .child(row.date),
                )
                .child(
                    div()
                        .flex_none()
                        .w(px(44.))
                        .text_sm()
                        .font_family("monospace")
                        .text_color(palette::dim())
                        .child(row.duration),
                )
                .child(preview)
                .child(button(
                    format!("historial-ver-{id}"),
                    "Ver".to_string(),
                    ButtonKind::Neutral,
                    true,
                    cx.listener(move |this, _: &MouseUpEvent, window, cx| {
                        this.view_history_entry(id, window, cx);
                    }),
                ))
                .child(self.copy_button(
                    format!("historial-copiar-{id}"),
                    history_copy_confirmed(self.copied_entry, self.state.copied, id),
                    ButtonKind::Neutral,
                    true,
                    cx.listener(move |this, _: &MouseUpEvent, _window, cx| {
                        this.copy_history_entry(id, cx);
                        cx.notify();
                    }),
                ));
            if index > 0 {
                line = line.border_t_1().border_color(palette::line());
            }
            list = list.child(line);
        }
        card.child(list).into_any_element()
    }

    /// Rediseño S5: the «Ajustes» tab, one glass card per group of settings.
    fn settings_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let view = settings_view(
            &self.state.settings,
            self.gpu,
            // S2: only Windows has a shortcut for Eco to register itself.
            cfg!(windows),
            // S11: only Windows starts Eco from the registry's Run key.
            self.autostart,
            &self.state.devices,
            self.state.audio_usage,
        );
        let mut column = div().id("settings-panel").flex().flex_col().gap(px(14.));
        // S2: why the shortcut did not change, right where it was chosen.
        if let Some(notice) = self.hotkey_feedback.text() {
            column = column.child(
                div()
                    .text_sm()
                    .text_color(rgb(0xf5d36b))
                    .child(notice.to_string()),
            );
        }
        // S11: the same line explains a Run value that could not be written and
        // the row that cannot be switched on without `eco-gui.exe`.
        for notice in [self.autostart_notice.clone(), view.autostart_notice.clone()]
            .into_iter()
            .flatten()
        {
            column = column.child(div().text_sm().text_color(rgb(0xf5d36b)).child(notice));
        }
        for group in SettingsGroup::ALL {
            let rows: Vec<(usize, &SettingsRow)> = view
                .rows
                .iter()
                .enumerate()
                .filter(|(_, row)| row.group == group)
                .collect();
            if rows.is_empty() {
                continue;
            }
            let mut card = glass_card().px(px(18.)).py(px(16.)).child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::dim())
                    .mb(px(4.))
                    .child(group.title().to_uppercase()),
            );
            if group == SettingsGroup::Dictation && view.microphone_missing {
                card =
                    card.child(
                        div().text_sm().text_color(rgb(0xf5d36b)).py(px(6.)).child(
                            "El micrófono elegido no está conectado; se usará el del sistema.",
                        ),
                    );
            }
            for (position, (row_index, row)) in rows.into_iter().enumerate() {
                card = card.child(self.settings_row(row_index, row, position > 0, cx));
            }
            if group == SettingsGroup::Storage {
                card = card.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(12.))
                        .mt(px(6.))
                        .pt(px(12.))
                        .border_t_1()
                        .border_color(palette::line())
                        .child(
                            div()
                                .text_sm()
                                .text_color(palette::muted())
                                .child(view.audio_size.clone()),
                        )
                        .child(button(
                            "borrar-audios".to_string(),
                            "Borrar audios ahora".to_string(),
                            ButtonKind::Danger,
                            true,
                            cx.listener(|this, _: &MouseUpEvent, _window, _cx| {
                                let _ = this.commands.send(DriverCommand::DeleteAudios);
                            }),
                        )),
                );
            }
            column = column.child(card);
        }
        column.into_any_element()
    }

    /// One setting: the name on the left and the control on the right. The
    /// microphone opens a list under the row (S11); the rest keep the switch
    /// for «Copiar automáticamente al terminar» or segmented choices (S5).
    fn settings_row(
        &self,
        row_index: usize,
        row: &SettingsRow,
        separated: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open =
            row.control == SettingsControl::Dropdown && self.open_dropdown == Some(row_index);
        let control = match row.control {
            SettingsControl::Switch => self.switch_control(row_index, row, cx),
            SettingsControl::Dropdown => self.dropdown_field(row_index, row, open, cx),
            SettingsControl::Segmented => self.segmented_control(row_index, row, cx),
        };
        let head = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(16.))
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .child(row.label.clone()),
            )
            .child(control);
        let mut element = div()
            .flex()
            .flex_col()
            .py(px(11.))
            .child(head)
            // S11: a press anywhere outside the open dropdown closes it (S14:
            // except on its own field, which toggles the list itself; otherwise
            // the close ran first and the field's click opened it again).
            .on_mouse_down_out(cx.listener(|this, event: &MouseDownEvent, _window, cx| {
                if this.press_on_dropdown_field(event.position) {
                    return;
                }
                if this.open_dropdown.take().is_some() {
                    cx.notify();
                }
            }));
        if open {
            element = element.child(self.dropdown_list(row_index, row, cx));
        }
        if separated {
            element = element.border_t_1().border_color(palette::line());
        }
        element.into_any_element()
    }

    /// S5: the two-state switch of «Copiar automáticamente al terminar» and of
    /// «Iniciar con Windows» (S11). A disabled row keeps the knob off and
    /// ignores presses, like the switch without a window executable.
    fn switch_control(
        &self,
        row_index: usize,
        row: &SettingsRow,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let on = row.switch_on();
        // The value the switch applies: the choice it is not showing right now.
        let next = row
            .choices
            .iter()
            .find(|choice| !choice.selected)
            .map(|choice| choice.value.clone());
        let knob = div().size(px(18.)).rounded_full().bg(if on {
            palette::on_accent()
        } else {
            rgb(0xcfd4d9)
        });
        let switch = div()
            .id(format!("ajuste-{row_index}-interruptor"))
            .flex_none()
            .w(px(46.))
            .h(px(26.))
            .p(px(3.))
            .rounded_full()
            .border_1()
            .flex()
            .flex_row()
            .items_center()
            .cursor_pointer();
        let switch = if row.enabled {
            switch.on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseUpEvent, _window, cx| {
                    if let Some(value) = next.clone() {
                        this.apply_settings(value, cx);
                    }
                    cx.notify();
                }),
            )
        } else {
            switch.opacity(0.4)
        };
        let switch = switch.child(knob);
        let switch = if on {
            switch
                .justify_end()
                .border_color(rgba(0x00000000))
                .bg(accent_gradient())
        } else {
            switch
                .justify_start()
                .border_color(palette::line_strong())
                .bg(rgba(0xffffff14))
        };
        switch.into_any_element()
    }

    /// S5: the choices side by side, one of them selected.
    fn segmented_control(
        &self,
        row_index: usize,
        row: &SettingsRow,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut segmented = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(2.))
            .p(px(3.))
            .rounded(px(10.))
            .border_1()
            .border_color(palette::line())
            .bg(rgba(0x00000040));
        for choice in &row.choices {
            let value = choice.value.clone();
            let option = div()
                .id(format!("ajuste-{row_index}-{}", choice.label))
                .h(px(30.))
                .px(px(12.))
                .flex()
                .items_center()
                .rounded(px(7.))
                .border_1()
                .cursor_pointer()
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseUpEvent, _window, cx| {
                        this.apply_settings(value.clone(), cx);
                        cx.notify();
                    }),
                )
                .child(choice.label.clone());
            segmented = segmented.child(if choice.selected {
                option
                    .bg(palette::glass_selected())
                    .border_color(rgba(0x3ee8ff8c))
                    .text_color(palette::text())
            } else {
                option
                    .border_color(rgba(0x00000000))
                    .text_color(palette::muted())
                    .hover(|style| style.text_color(palette::text()))
            });
        }
        segmented.into_any_element()
    }

    /// S11: the closed field of the microphone row, showing the device in use.
    fn dropdown_field(
        &self,
        row_index: usize,
        row: &SettingsRow,
        open: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let area = self.dropdown_field_area.clone();
        div()
            .id(format!("ajuste-{row_index}-desplegable"))
            .relative()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.))
            .h(px(32.))
            .px(px(12.))
            .rounded(px(10.))
            .border_1()
            .border_color(if open {
                rgba(0x3ee8ff8c)
            } else {
                palette::line()
            })
            .bg(if open {
                palette::glass_selected()
            } else {
                rgba(0x00000040)
            })
            .text_color(palette::text())
            .cursor_pointer()
            .hover(|style| style.border_color(palette::line_strong()))
            // S14: the press on the field decides by itself, so the list can
            // never be closed by the outside handler and reopened by this one.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                    this.toggle_dropdown(row_index, cx);
                }),
            )
            .child(div().child(row.value.clone()))
            .child(div().text_xs().text_color(palette::muted()).child(if open {
                "▴"
            } else {
                "▾"
            }))
            .child(
                // Records the field's box for the outside-press check; it draws
                // nothing and takes no room.
                canvas(
                    move |bounds, _window, _cx| area.set(Some(bounds)),
                    |_bounds, (), _window, _cx| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .into_any_element()
    }

    /// S11: every choice of the dropdown, the selected one marked; choosing a
    /// device applies it and closes the list.
    fn dropdown_list(
        &self,
        row_index: usize,
        row: &SettingsRow,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut list = div()
            .id(format!("ajuste-{row_index}-lista"))
            .flex()
            .flex_col()
            .gap(px(2.))
            .mt(px(8.))
            .p(px(4.))
            .rounded(px(12.))
            .border_1()
            .border_color(palette::line())
            .bg(rgba(0x121a20fa))
            .shadow(vec![BoxShadow {
                color: rgba(0x00000066).into(),
                offset: point(px(0.), px(8.)),
                blur_radius: px(20.),
                spread_radius: px(0.),
                inset: false,
            }]);
        for (index, choice) in row.choices.iter().enumerate() {
            let value = choice.value.clone();
            let option = div()
                .id(format!("ajuste-{row_index}-opcion-{index}"))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .h(px(32.))
                .px(px(10.))
                .rounded(px(8.))
                .cursor_pointer()
                .text_color(if choice.selected {
                    palette::text()
                } else {
                    palette::muted()
                })
                .hover(|style| style.bg(rgba(0xffffff0d)).text_color(palette::text()))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseUpEvent, _window, cx| {
                        this.choose_dropdown(value.clone(), cx);
                    }),
                )
                .child(div().child(choice.label.clone()));
            list = list.child(if choice.selected {
                option
                    .bg(palette::glass_selected())
                    .child(img(self.check_accent.clone()).size(px(14.)))
            } else {
                option
            });
        }
        list.into_any_element()
    }

    /// S11/S14: a press on the field opens the list of the row, or closes it
    /// when it was already open.
    fn toggle_dropdown(&mut self, row_index: usize, cx: &mut Context<Self>) {
        let next = dropdown_after_press(self.open_dropdown, row_index, true);
        if self.open_dropdown != next {
            self.open_dropdown = next;
            cx.notify();
        }
    }

    /// S14: whether a press landed on the dropdown field itself.
    fn press_on_dropdown_field(&self, position: gpui::Point<Pixels>) -> bool {
        self.dropdown_field_area
            .get()
            .is_some_and(|area| area.contains(&position))
    }

    /// S11: choosing an option applies it and closes the list.
    fn choose_dropdown(&mut self, value: SettingsValue, cx: &mut Context<Self>) {
        self.apply_settings(value, cx);
        self.open_dropdown = None;
        cx.notify();
    }
}

/// A translucent red box for errors, above the hero card.
fn error_box(text: String) -> impl IntoElement {
    div()
        .p(px(14.))
        .rounded(px(14.))
        .border_1()
        .border_color(rgba(0xff6b6b66))
        .bg(rgba(0xff3b4e1f))
        .text_color(rgb(0xffb4b4))
        .child(text)
}

/// Rediseño S3/S7: one bar per recent microphone reading (newest on the right)
/// while recording; flat and faint otherwise.
fn level_meter(bars: Option<Vec<f32>>) -> impl IntoElement {
    let mut meter = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(3.))
        .h(px(28.))
        .opacity(if bars.is_some() { 1.0 } else { 0.35 });
    let bars = bars.unwrap_or_else(|| vec![0.0; METER_BARS]);
    for bar in bars {
        meter = meter.child(
            div()
                .w(px(5.))
                .h(px(4. + 22. * bar))
                .rounded(px(3.))
                .bg(accent_gradient()),
        );
    }
    meter
}

/// A gradient progress bar that fills its slot.
fn progress_bar(percent: u8) -> impl IntoElement {
    div()
        .w_full()
        .h(px(8.))
        .rounded(px(6.))
        .bg(rgba(0xffffff14))
        .child(
            div()
                .h_full()
                .w(relative(f32::from(percent.min(100)) / 100.))
                .rounded(px(6.))
                .bg(accent_gradient()),
        )
}

/// Font and metrics of the editor text (S13). The caret is measured with the
/// same values, so the two always agree.
const EDITOR_FONT: &str = "sans-serif";
const EDITOR_TEXT_SIZE: f32 = 15.;
const EDITOR_LINE_HEIGHT: f32 = 23.;
/// Width of the drawn caret.
const CARET_WIDTH: f32 = 2.;

/// S13: the box the editor text occupies, recorded while it is laid out (no
/// redraw is requested for it); a click is turned into a text position with it.
type TextArea = std::rc::Rc<std::cell::Cell<Option<Bounds<Pixels>>>>;

/// Minimal multiline editor on plain gpui (gpui-component is incompatible).
struct EditorView {
    editor: TextEditor,
    focus_handle: FocusHandle,
    text_area: TextArea,
}

impl EditorView {
    fn new(cx: &mut Context<Self>) -> Self {
        Self {
            editor: TextEditor::new(),
            focus_handle: cx.focus_handle(),
            text_area: TextArea::default(),
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let control = keystroke.modifiers.control || keystroke.modifiers.platform;
        if control && keystroke.key == "v" {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                self.editor.insert_str(&text);
                cx.notify();
            }
            return;
        }
        match keystroke.key.as_str() {
            "enter" | "return" | "kp_enter" => self.editor.newline(),
            "backspace" => self.editor.backspace(),
            "delete" => self.editor.delete(),
            "left" => self.editor.move_left(),
            "right" => self.editor.move_right(),
            "up" => self.editor.move_up(),
            "down" => self.editor.move_down(),
            "home" => self.editor.move_home(),
            "end" => self.editor.move_end(),
            _ => {
                if let Some(text) = &keystroke.key_char
                    && !control
                    && !keystroke.modifiers.function
                {
                    self.editor.insert_str(text);
                }
            }
        }
        cx.notify();
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_handle.focus(window, cx);
        // S13: the caret goes where the click landed, so it is visible and the
        // typed text appears right there.
        if let Some(byte) = self.cursor_byte_at(event.position, window) {
            self.editor.set_cursor_byte(byte);
        }
        cx.notify();
    }

    /// S13: the byte index of the character under a click, using the same font
    /// and wrap width the text is drawn with.
    fn cursor_byte_at(&self, position: gpui::Point<Pixels>, window: &Window) -> Option<usize> {
        let area = self.text_area.get()?;
        let local = position - area.origin;
        if local.x < px(0.) || local.y < px(0.) {
            return None;
        }
        let text = self.editor.text();
        let line_starts = self.editor.line_start_bytes();
        let mut top = px(0.);
        for (index, line) in shaped_editor_lines(text, area.size.width, window)
            .iter()
            .enumerate()
        {
            let height = editor_line_height(line);
            if local.y < top + height {
                let offset = match line
                    .closest_index_for_position(local - point(px(0.), top), px(EDITOR_LINE_HEIGHT))
                {
                    Ok(offset) | Err(offset) => offset,
                };
                return Some(line_starts.get(index).copied().unwrap_or(0) + offset);
            }
            top += height;
        }
        None
    }
}

/// S13: the text shaped exactly as the editor draws it, so a pointer position
/// and a caret position can be mapped back and forth.
fn shaped_editor_lines(text: &str, width: Pixels, window: &Window) -> Vec<WrappedLine> {
    if text.is_empty() {
        return Vec::new();
    }
    window
        .text_system()
        .shape_text(
            text.to_string().into(),
            px(EDITOR_TEXT_SIZE),
            &[editor_text_run(text.len())],
            Some(width),
            None,
        )
        .map(|lines| lines.into_iter().collect())
        .unwrap_or_default()
}

/// The default run of the editor text: same family, size and line height as the
/// element that draws it.
fn editor_text_run(len: usize) -> gpui::TextRun {
    gpui::TextStyle {
        font_family: EDITOR_FONT.into(),
        font_size: px(EDITOR_TEXT_SIZE).into(),
        line_height: px(EDITOR_LINE_HEIGHT).into(),
        ..gpui::TextStyle::default()
    }
    .to_run(len)
}

/// How tall one logical line is, counting the rows it wraps into.
fn editor_line_height(line: &WrappedLine) -> Pixels {
    px(EDITOR_LINE_HEIGHT) * (line.wrap_boundaries().len() + 1) as f32
}

/// S13: the caret's rectangle, in window coordinates, at `cursor_byte`.
fn caret_bounds(
    text: &str,
    cursor_byte: usize,
    origin: gpui::Point<Pixels>,
    width: Pixels,
    window: &Window,
) -> Option<Bounds<Pixels>> {
    let mut top = px(0.);
    let mut start = 0;
    for line in &shaped_editor_lines(text, width, window) {
        let end = start + line.text.len();
        if cursor_byte <= end {
            let local = line.position_for_index(cursor_byte - start, px(EDITOR_LINE_HEIGHT))?;
            return Some(Bounds {
                origin: origin + point(local.x, top + local.y),
                size: size(px(CARET_WIDTH), px(EDITOR_LINE_HEIGHT)),
            });
        }
        start = end + 1;
        top += editor_line_height(line);
    }
    None
}

impl Focusable for EditorView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for EditorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus_handle.is_focused(window);
        let text = self.editor.text().to_string();
        let cursor_byte = self.editor.cursor_byte();
        let area = self.text_area.clone();
        // S13: the whole text is ONE wrapped element again. Splitting the caret
        // line into a flex row stopped it wrapping and pushed everything past
        // the card's edge.
        let mut content = div()
            .relative()
            .w_full()
            .font_family(EDITOR_FONT)
            .text_size(px(EDITOR_TEXT_SIZE))
            .line_height(px(EDITOR_LINE_HEIGHT))
            .child(
                // Records the text's box for clicks; its height is zero, so it
                // never moves the text.
                canvas(
                    move |bounds, _window, _cx| area.set(Some(bounds)),
                    |_bounds, (), _window, _cx| {},
                )
                .w_full()
                .h(px(0.)),
            );
        if text.is_empty() {
            content = content.child(
                div()
                    .text_color(rgb(0x8a8a8a))
                    .child("Escribí o pegá la transcripción…"),
            );
        } else {
            content = content.child(text.clone());
        }
        if focused && !text.is_empty() {
            let caret_text = text;
            content = content.child(
                canvas(
                    move |bounds, window, _cx| {
                        caret_bounds(
                            &caret_text,
                            cursor_byte,
                            bounds.origin,
                            bounds.size.width,
                            window,
                        )
                    },
                    |_bounds, caret: Option<Bounds<Pixels>>, window, _cx| {
                        if let Some(caret) = caret {
                            window.paint_quad(fill(caret, palette::accent()));
                        }
                    },
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            );
        }
        div()
            .id("transcript-editor-content")
            .track_focus(&self.focus_handle)
            .cursor(gpui::CursorStyle::IBeam)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .child(content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_the_window_quits_only_without_an_indicator() {
        assert_eq!(quit_mode(true), gpui::QuitMode::Explicit);
        assert_eq!(quit_mode(false), gpui::QuitMode::LastWindowClosed);
    }

    #[test]
    fn the_window_requests_client_side_decorations() {
        // S8: GNOME Wayland draws no title bar, so Eco asks for client-side
        // decorations everywhere and draws its own top bar with the window buttons.
        let bounds = Bounds::new(gpui::point(px(0.), px(0.)), size(px(680.), px(760.)));
        let options = window_options(bounds);
        assert!(matches!(
            options.window_decorations,
            Some(gpui::WindowDecorations::Client)
        ));
    }

    #[test]
    fn the_system_title_bar_is_hidden_only_where_eco_uses_native_areas() {
        // Windows draws its own title bar unless asked not to, which showed
        // every window button twice. Linux keeps the options it had.
        assert!(titlebar_options(true).appears_transparent);
        assert!(!titlebar_options(false).appears_transparent);
        assert_eq!(NATIVE_CAPTION, cfg!(windows));
        let bounds = Bounds::new(gpui::point(px(0.), px(0.)), size(px(680.), px(760.)));
        let titlebar = window_options(bounds).titlebar.unwrap_or_default();
        assert_eq!(titlebar.appears_transparent, cfg!(windows));
        assert_eq!(titlebar.title.as_deref(), Some("Eco — Dictado"));
    }

    #[test]
    fn each_window_button_is_marked_for_the_system() {
        assert_eq!(
            TitleBarButton::ALL.map(TitleBarButton::area),
            [
                WindowControlArea::Min,
                WindowControlArea::Max,
                WindowControlArea::Close
            ]
        );
    }

    #[test]
    fn the_top_bar_offers_minimize_maximize_and_close_in_that_order() {
        // S8 (L14): the three window controls sit in the bar in the usual order.
        assert_eq!(
            TitleBarButton::ALL,
            [
                TitleBarButton::Minimize,
                TitleBarButton::Maximize,
                TitleBarButton::Close
            ]
        );
        let ids: Vec<&str> = TitleBarButton::ALL
            .iter()
            .map(|button| button.id())
            .collect();
        assert_eq!(ids, ["barra-minimizar", "barra-maximizar", "barra-cerrar"]);
    }

    #[test]
    fn the_maximize_button_shows_a_restore_icon_when_the_window_is_maximized() {
        // S12: «restaurar» dibuja un segundo cuadro detrás del primero.
        assert_eq!(TitleBarButton::Maximize.icon(false), TitleBarIcon::Maximize);
        assert_eq!(TitleBarButton::Maximize.icon(true), TitleBarIcon::Restore);
        // The other two keep their icon in both states.
        assert_eq!(TitleBarButton::Minimize.icon(false), TitleBarIcon::Minimize);
        assert_eq!(TitleBarButton::Minimize.icon(true), TitleBarIcon::Minimize);
        assert_eq!(TitleBarButton::Close.icon(false), TitleBarIcon::Close);
        assert_eq!(TitleBarButton::Close.icon(true), TitleBarIcon::Close);
    }

    #[test]
    fn the_window_icons_are_shapes_in_one_svg_box() {
        // S12: ya no son glifos de fuente; los tres se dibujan como formas
        // dentro de la misma caja.
        for icon in TitleBarIcon::ALL {
            let svg = icon.svg();
            assert!(svg.starts_with("<svg"), "{icon:?}: {svg}");
            assert!(
                svg.contains(&format!(
                    "viewBox=\"0 0 {} {}\"",
                    TitleBarIcon::BOX,
                    TitleBarIcon::BOX
                )),
                "{icon:?}: {svg}"
            );
            assert!(
                !svg.contains("<text"),
                "{icon:?}: un glifo de fuente no es una forma"
            );
        }
        let svgs: Vec<String> = TitleBarIcon::ALL.iter().map(|icon| icon.svg()).collect();
        for (index, svg) in svgs.iter().enumerate() {
            assert!(
                !svgs[..index].contains(svg),
                "cada icono se dibuja distinto"
            );
        }
    }

    #[test]
    fn the_close_x_is_as_big_as_the_maximize_square_and_minimize_sits_low() {
        // S12: la X de cerrar mide lo mismo que el cuadro de maximizar, y la
        // línea de minimizar va hacia abajo como en las demás apps de Wayland.
        let size = |icon: TitleBarIcon| {
            let (left, top, right, bottom) = icon.bounds();
            (right - left, bottom - top)
        };
        assert_eq!(
            size(TitleBarIcon::Maximize),
            (TitleBarIcon::EXTENT, TitleBarIcon::EXTENT)
        );
        assert_eq!(
            size(TitleBarIcon::Close),
            size(TitleBarIcon::Maximize),
            "la X mide como el cuadro de maximizar"
        );
        assert_eq!(
            size(TitleBarIcon::Restore),
            size(TitleBarIcon::Maximize),
            "restaurar mide como el cuadro de maximizar"
        );
        assert_eq!(
            size(TitleBarIcon::Minimize).0,
            TitleBarIcon::EXTENT,
            "la línea de minimizar tiene el ancho de los demás"
        );
        let (_, _, _, minimize_bottom) = TitleBarIcon::Minimize.bounds();
        assert!(
            minimize_bottom > TitleBarIcon::BOX / 2.0,
            "la línea de minimizar va hacia abajo, no centrada"
        );
        for icon in TitleBarIcon::ALL {
            let (left, top, right, bottom) = icon.bounds();
            assert!(
                left >= 0.0
                    && top >= 0.0
                    && right <= TitleBarIcon::BOX
                    && bottom <= TitleBarIcon::BOX,
                "{icon:?} no se sale de la caja"
            );
        }
    }

    #[test]
    fn only_the_close_button_hovers_red() {
        // S8: close turns red (#c42b1c) like the old ✕; the other two only lighten.
        assert!(TitleBarButton::Close.hover_colors().0 == rgb(0xc42b1c));
        assert!(TitleBarButton::Close.hover_colors().1 == rgb(0xffffff));
        assert!(TitleBarButton::Minimize.hover_colors().0 == rgb(0x33363b));
        assert!(TitleBarButton::Maximize.hover_colors().0 == rgb(0x33363b));
    }

    #[test]
    fn a_single_press_on_the_top_bar_moves_the_window_and_a_double_click_maximizes_it() {
        // S8 (L14): pressing anywhere in the bar outside the buttons drags it.
        assert_eq!(title_bar_press(1), TitleBarPress::Move);
        assert_eq!(title_bar_press(2), TitleBarPress::ToggleMaximize);
        assert_eq!(title_bar_press(3), TitleBarPress::ToggleMaximize);
    }
}
