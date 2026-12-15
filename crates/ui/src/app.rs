//! The GPUI window: one dictation card with the three states of S7 plus the
//! settings and history panels of S11-S13/S20.
//!
//! Redraw policy: `cx.notify()` is called only when a driver event arrives or
//! the user acts. While recording the driver sends level/timer ticks at 10 Hz;
//! outside recording nothing redraws on its own. The "Copiado ✓" feedback uses
//! one timer that fires once after ~2 s and then stops (S9).

use std::sync::Arc;
use std::time::Duration;

use eco_core::{DictationState, DriverCommand, DriverEvent, HistoryCleanup};
use flume::{Receiver, Sender};
use gpui::prelude::*;
use gpui::{
    App, AsyncApp, Bounds, Context, Entity, FocusHandle, Focusable, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseUpEvent, Pixels, Task, Window, WindowBounds, WindowHandle, WindowOptions,
    div, px, rgb, size,
};

use tracing::{error, info, warn};

use crate::editor::TextEditor;
use crate::platform::{Clipboard, Notifier, clipboard, notifier};
use crate::presenter::{
    Action, HistoryDelete, Panel, Presentation, SettingsValue, Tone, UiState, UiSection,
    history_view, present, settings_view,
};
use crate::tray::{TrayHandle, UiCommand};

/// How long the button shows "Copiado ✓" (S9).
const COPY_FEEDBACK: Duration = Duration::from_secs(2);

/// Height of the internal top bar and size of its three window controls (S8).
const TITLE_BAR_HEIGHT: f32 = 38.;
const TITLE_BAR_BUTTON_SIZE: f32 = 30.;

/// Channels connecting the window with the dictation driver.
pub struct UiChannels {
    pub events: Receiver<DriverEvent>,
    pub commands: Sender<DriverCommand>,
    /// Whether this build has CUDA support; decides if "Aceleración" is shown.
    pub cuda: bool,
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
    cuda: bool,
    tray: Option<TrayHandle>,
}

/// Height reserved for the timer and level meter or the progress bar.
const ACTIVITY_HEIGHT: f32 = 44.;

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
        cuda,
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
                        cuda,
                        tray: tray.clone(),
                    },
                    cx,
                )
            });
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

/// Options of the dictation window: size, title and the Wayland `app_id` (S6).
fn window_options(bounds: Bounds<Pixels>) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(gpui::TitlebarOptions {
            title: Some("Eco — Dictado".into()),
            ..Default::default()
        }),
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
    commands: Sender<DriverCommand>,
    cuda: bool,
    clipboard: Arc<dyn Clipboard>,
    notifier: Arc<dyn Notifier>,
    /// History entry being edited in the panel; edits are saved back (S12).
    history_id: Option<i64>,
    /// One-shot timer that clears the "Copiado ✓" feedback.
    copy_feedback: Option<Task<()>>,
    /// S4: first click on «Todo» arms the destructive button for a second click.
    history_confirm_all: bool,
    /// S2/S3: the top-bar indicator, kept in step with the dictation state.
    tray: Option<TrayHandle>,
    _events: Task<()>,
}

impl DictationView {
    fn new(channels: ViewChannels, cx: &mut Context<Self>) -> Self {
        // Load the price list and the history in the background: these commands
        // are answered with events, so the first paint stays instant.
        let _ = channels.commands.send(DriverCommand::LoadDevices);
        let _ = channels.commands.send(DriverCommand::LoadHistory);
        let editor = cx.new(EditorView::new);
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
            commands: channels.commands,
            cuda: channels.cuda,
            clipboard: clipboard(),
            notifier: notifier(),
            history_id: None,
            copy_feedback: None,
            history_confirm_all: false,
            tray: channels.tray,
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
                    self.state.transcript_open = false;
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
                self.state.level = level;
            }
            DriverEvent::Model(status) => self.state.model = status,
            DriverEvent::Notice(message) => self.state.notice = Some(message),
            DriverEvent::History(items) => self.state.history = items,
            DriverEvent::HistorySaved(id) => self.history_id = Some(id),
            DriverEvent::Devices(devices) => self.state.devices = devices,
            DriverEvent::Settings(settings) => self.state.settings = settings,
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

    fn toggle_transcript(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.transcript_open {
            self.save_current_edit(cx);
        }
        self.state.transcript_open = !self.state.transcript_open;
        if !self.state.transcript_open {
            self.state.history_editing = false;
            self.history_id = None;
        }
        info!(open = self.state.transcript_open, "panel de transcripción");
        if self.state.transcript_open {
            let focus = self.editor.read(cx).focus_handle.clone();
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    fn toggle_settings(&mut self) {
        self.history_confirm_all = false;
        self.state.toggle_panel(Panel::Settings);
        if self.state.settings_open {
            self.load_panel(Panel::Settings);
        }
        info!(open = self.state.settings_open, "panel de ajustes");
    }

    fn toggle_history(&mut self) {
        self.state.toggle_panel(Panel::History);
        // Closing (or reopening) the panel cancels a pending «Todo» confirmation.
        self.history_confirm_all = false;
        if self.state.history_open {
            self.load_panel(Panel::History);
        }
        info!(open = self.state.history_open, "panel de historial");
    }

    /// Asks the driver for the data a panel shows when it opens.
    fn load_panel(&self, panel: Panel) {
        match panel {
            Panel::Settings => {
                let _ = self.commands.send(DriverCommand::LoadDevices);
                let _ = self.commands.send(DriverCommand::LoadAudioUsage);
            }
            Panel::History => {
                let _ = self.commands.send(DriverCommand::LoadHistory);
            }
        }
    }

    /// S4: opens a section without toggling it, used by the tray menu.
    fn open_section(&mut self, section: UiSection, cx: &mut Context<Self>) {
        self.state.open_section(section);
        // Opening a section cancels a pending «Todo» confirmation (S4).
        self.history_confirm_all = false;
        match section {
            UiSection::Transcript => info!("la bandeja abrió la transcripción"),
            UiSection::History => {
                self.load_panel(Panel::History);
                info!("la bandeja abrió el historial");
            }
            UiSection::Settings => {
                self.load_panel(Panel::Settings);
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

    /// S4: «Todo» needs a second click on the same button, because it would
    /// wipe every entry and its audio; the age buttons act at once.
    fn delete_history(&mut self, action: HistoryDelete, cx: &mut Context<Self>) {
        let cleanup = match action {
            HistoryDelete::OlderThan(days) => {
                self.history_confirm_all = false;
                HistoryCleanup::OlderThanDays(days)
            }
            HistoryDelete::All => {
                if !self.history_confirm_all {
                    self.history_confirm_all = true;
                    info!("confirmación pendiente para borrar todo el historial");
                    cx.notify();
                    return;
                }
                self.history_confirm_all = false;
                HistoryCleanup::Everything
            }
        };
        info!(?cleanup, "limpieza del historial pedida");
        let _ = self.commands.send(DriverCommand::DeleteHistory(cleanup));
        cx.notify();
    }

    fn apply_settings(&mut self, value: SettingsValue) {
        self.history_confirm_all = false;
        let command = match value {
            SettingsValue::AutoCopy(enabled) => DriverCommand::SetAutoCopy(enabled),
            SettingsValue::Microphone(id) => DriverCommand::SetMicrophone(id),
            SettingsValue::Acceleration(acceleration) => DriverCommand::SetAcceleration(acceleration),
            SettingsValue::Language(language) => DriverCommand::SetLanguage(language),
            SettingsValue::Retention(retention) => DriverCommand::SetRetention(retention),
            SettingsValue::HistoryRetention(retention) => {
                DriverCommand::SetHistoryRetention(retention)
            }
        };
        info!(?command, "cambio de ajustes");
        let _ = self.commands.send(command);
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

    /// S9: copies the edited text and shows "Copiado ✓" for ~2 s.
    fn copy(&mut self, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).editor.text().to_string();
        info!(
            chars = text.chars().count(),
            "copiando la transcripción editada"
        );
        match self.clipboard.set_text(&text) {
            Ok(()) => self.show_copy_feedback(cx),
            Err(err) => {
                warn!(error = %err, "no se pudo copiar");
                self.state.notice = Some(err);
            }
        }
        // S9: repaint so "Copiado ✓" and clipboard errors are visible.
        cx.notify();
        self.save_current_edit(cx);
    }

    fn copy_history_entry(&mut self, id: i64, cx: &mut Context<Self>) {
        // Any action other than the second «Todo» click cancels its confirmation.
        self.history_confirm_all = false;
        let Some(item) = self.state.history.iter().find(|item| item.id == id) else {
            return;
        };
        let text = item.text.clone();
        match self.clipboard.set_text(&text) {
            Ok(()) => self.show_copy_feedback(cx),
            Err(err) => {
                warn!(error = %err, "no se pudo copiar la entrada del historial");
                self.state.notice = Some(err);
            }
        }
    }

    fn view_history_entry(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        self.history_confirm_all = false;
        // Keep the edits of the entry that was open before switching (S12).
        self.save_current_edit(cx);
        let Some(item) = self.state.history.iter().find(|item| item.id == id) else {
            return;
        };
        let text = item.text.clone();
        self.editor.update(cx, |editor, cx| {
            editor.editor.set_text(text);
            cx.notify();
        });
        self.history_id = Some(id);
        self.state.transcript_open = true;
        self.state.history_editing = true;
        let focus = self.editor.read(cx).focus_handle.clone();
        window.focus(&focus, cx);
        cx.notify();
    }

    /// Starts the single 2 s timer; no continuous redraws (S9).
    fn show_copy_feedback(&mut self, cx: &mut Context<Self>) {
        self.state.copied = true;
        self.copy_feedback = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPY_FEEDBACK).await;
            let _ = this.update(cx, |view, cx| {
                view.state.copied = false;
                cx.notify();
            });
        }));
    }

    fn perform(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        self.history_confirm_all = false;
        match action {
            Action::Grab | Action::Stop => self.toggle(),
            Action::Retry => self.retry(),
            Action::Dismiss => self.dismiss(),
            Action::DownloadModels => self.download_models(),
            Action::ShowTranscript | Action::HideTranscript => self.toggle_transcript(window, cx),
            Action::Copy => self.copy(cx),
            Action::ToggleSettings => self.toggle_settings(),
            Action::ToggleHistory => self.toggle_history(),
        }
    }
}

impl Render for DictationView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = present(&self.state);
        // S8: the top bar is the first child and spans the full width flush with
        // the top edge, so the padding lives in the content below it: no dead
        // strip above the bar, and the bar itself is a drag target.
        let mut content = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_3()
            .px_6()
            .pb_6()
            .pt_4()
            .child(self.header(&view));

        if let Some(error) = &view.error {
            content = content.child(self.error_box(error));
        }
        if view.download_visible {
            content = content.child(self.model_box(&view));
        }
        if let Some(message) = &view.message {
            content = content.child(
                div()
                    .text_sm()
                    .text_color(rgb(0xb8b8b8))
                    .child(message.clone()),
            );
        }

        // Fixed-height slot for the timer and level meter or the progress bar,
        // so starting or stopping a recording never moves the panels below.
        let mut activity = div()
            .flex_none()
            .h(px(ACTIVITY_HEIGHT))
            .flex()
            .flex_col()
            .justify_center();
        if let Some(timer) = &view.timer {
            activity = activity.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_4()
                    .child(
                        div()
                            .text_3xl()
                            .font_family("monospace")
                            .child(timer.clone()),
                    )
                    .child(self.level_meter(view.level.unwrap_or(0.0))),
            );
        } else if let Some(progress) = view.progress {
            activity = activity.child(self.progress_bar(progress, rgb(0x8ab4f8)));
        }
        content = content.child(activity).child(self.actions(&view, cx));

        // Settings, history and transcript share the rest of the window and
        // scroll when they do not fit.
        let mut body = div()
            .id("eco-body")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_3();
        if self.state.settings_open {
            body = body.child(div().flex_none().child(self.settings_panel(cx)));
        }
        if self.state.history_open {
            body = body.child(div().flex_none().child(self.history_panel(cx)));
        }
        if view.transcript_visible {
            body = body.child(div().flex_none().child(self.transcript_panel(cx)));
        }

        let content = content.child(body);
        // The bar is built last because its buttons borrow the context.
        let top_bar = self.top_bar(window, cx);
        div()
            .id("eco-dictation")
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x1e1f22))
            .text_color(rgb(0xe6e6e6))
            .font_family("sans-serif")
            .child(top_bar)
            .child(content)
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

    /// Text glyph: the UI draws no icons. «Restaurar» shows while maximized.
    fn glyph(self, maximized: bool) -> &'static str {
        match self {
            Self::Minimize => "—",
            Self::Maximize if maximized => "❐",
            Self::Maximize => "▢",
            Self::Close => "✕",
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
    /// S8: Eco draws its own title bar. GNOME on Wayland draws no system title
    /// bar for a GPUI window (and `TitlebarOptions` is a no-op on Linux), so
    /// this full-width strip is the window's only chrome: the label on the left
    /// and minimize, maximize/restore and close on the right.
    fn top_bar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let maximized = window.is_maximized();
        let mut controls = div().flex().flex_row().items_center().gap_1();
        for button in TitleBarButton::ALL {
            controls = controls.child(self.title_bar_button(button, maximized, cx));
        }
        div()
            .id("barra-superior")
            .flex_none()
            .w_full()
            .h(px(TITLE_BAR_HEIGHT))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .px_3()
            .bg(rgb(0x191a1d))
            .border_b_1()
            .border_color(rgb(0x2b2d31))
            // S8/L14: anywhere outside the buttons drags the window. The move
            // needs the press serial, so it starts inside the mouse-down event.
            .on_mouse_down(MouseButton::Left, |event, window, _cx| {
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
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(0x8a8a8a))
                    .child("Eco · dictado local"),
            )
            .child(controls)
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
        let element = div()
            .id(button.id())
            .flex_none()
            .size(px(TITLE_BAR_BUTTON_SIZE))
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .text_color(rgb(0xb8b8b8))
            .cursor_pointer()
            .hover(move |style| style.bg(hover_background).text_color(hover_text))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(button.glyph(maximized));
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
            TitleBarButton::Close => {
                element.on_mouse_up(MouseButton::Left, |_, window, _| window.remove_window())
            }
        }
    }

    fn header(&self, view: &Presentation) -> impl IntoElement {
        let (dot, dot_color) = match view.tone {
            Tone::Idle => ("○", rgb(0x8a8a8a)),
            Tone::Recording => ("●", rgb(0xe5484d)),
            Tone::Working => ("◌", rgb(0xf5a623)),
            Tone::Ready => ("✓", rgb(0x3fb950)),
            Tone::Error => ("!", rgb(0xe5484d)),
        };
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            // S8: the status header stays draggable too, like the bar above it.
            .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .child(div().text_2xl().text_color(dot_color).child(dot))
                    .child(
                        div()
                            .text_2xl()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(view.status.clone()),
                    ),
            )
    }

    fn level_meter(&self, level: f32) -> impl IntoElement {
        let width = 320.0 * level.clamp(0.0, 1.0);
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .child(
                div()
                    .w(px(320.))
                    .h(px(10.))
                    .rounded_full()
                    .bg(rgb(0x33363b))
                    .child(
                        div()
                            .w(px(width))
                            .h(px(10.))
                            .rounded_full()
                            .bg(rgb(0x3fb950)),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(0x8a8a8a))
                    .child("nivel del micrófono"),
            )
    }

    fn progress_bar(&self, percent: u8, color: gpui::Rgba) -> impl IntoElement {
        let width = 560.0 * (percent.min(100) as f32 / 100.0);
        div()
            .w_full()
            .h(px(10.))
            .rounded_full()
            .bg(rgb(0x33363b))
            .child(div().w(px(width)).h(px(10.)).rounded_full().bg(color))
    }

    fn error_box(&self, error: &str) -> impl IntoElement {
        div()
            .rounded_md()
            .border_1()
            .border_color(rgb(0x7a2b2b))
            .bg(rgb(0x3a2020))
            .p_4()
            .child(div().text_color(rgb(0xffb4b4)).child(error.to_string()))
    }

    fn model_box(&self, view: &Presentation) -> impl IntoElement {
        let mut box_ = div()
            .rounded_md()
            .border_1()
            .border_color(rgb(0x5c4a1a))
            .bg(rgb(0x2f2a1a))
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_color(rgb(0xf5d36b))
                    .child("Modelos de transcripción (~1,6 GB, se verifican con SHA-256)."),
            );
        if let Some(percent) = view.download_percent {
            box_ = box_.child(self.progress_bar(percent, rgb(0xf5a623)));
        }
        box_
    }

    fn actions(&self, view: &Presentation, cx: &mut Context<Self>) -> impl IntoElement {
        let mut row = div().flex().flex_row().flex_wrap().gap_3();
        for action in &view.actions {
            let (label, background) = match action {
                Action::Grab => ("Grabar".to_string(), rgb(0x2f7d46)),
                Action::Stop => ("Detener".to_string(), rgb(0xb3261e)),
                Action::ShowTranscript => ("Ver transcripción".to_string(), rgb(0x33363b)),
                Action::HideTranscript => ("Ocultar transcripción".to_string(), rgb(0x33363b)),
                Action::Copy => (
                    view.copy_label
                        .clone()
                        .unwrap_or_else(|| "Copiar".to_string()),
                    rgb(0x33363b),
                ),
                Action::Retry => ("Reintentar".to_string(), rgb(0x33363b)),
                Action::Dismiss => ("Entendido".to_string(), rgb(0x33363b)),
                Action::DownloadModels => ("Descargar modelos".to_string(), rgb(0x8a6d1a)),
                Action::ToggleSettings => ("Ajustes".to_string(), rgb(0x2b2d31)),
                Action::ToggleHistory => ("Historial".to_string(), rgb(0x2b2d31)),
            };
            let action = *action;
            row = row.child(button(
                format!("accion-{action:?}"),
                label,
                background,
                cx.listener(move |this, _: &MouseUpEvent, window, cx| {
                    this.perform(action, window, cx);
                }),
            ));
        }
        row
    }

    fn settings_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let view = settings_view(
            &self.state.settings,
            self.cuda,
            &self.state.devices,
            self.state.audio_usage,
        );
        let mut panel = div()
            .id("settings-panel")
            .flex()
            .flex_col()
            .gap_3()
            .rounded_md()
            .border_1()
            .border_color(rgb(0x44474d))
            .bg(rgb(0x24262a))
            .p_4()
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(0xb8b8b8))
                    .child("Ajustes"),
            );
        if view.microphone_missing {
            panel = panel.child(
                div()
                    .text_sm()
                    .text_color(rgb(0xf5d36b))
                    .child("El micrófono elegido no está conectado; se usará el del sistema."),
            );
        }
        for (row_index, row) in view.rows.into_iter().enumerate() {
            let mut choices = div().flex().flex_row().flex_wrap().gap_2();
            for choice in row.choices {
                let selected = choice.selected;
                let value = choice.value;
                choices = choices.child(button(
                    format!("ajuste-{row_index}-{}", choice.label),
                    choice.label,
                    if selected {
                        rgb(0x2f7d46)
                    } else {
                        rgb(0x33363b)
                    },
                    cx.listener(move |this, _: &MouseUpEvent, _window, cx| {
                        this.apply_settings(value.clone());
                        cx.notify();
                    }),
                ));
            }
            panel = panel.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_3()
                            .child(div().child(row.label))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(0x8ab4f8))
                                    .child(row.value),
                            ),
                    )
                    .child(choices),
            );
        }
        panel = panel.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_3()
                .child(button(
                    "borrar-audios".to_string(),
                    "Borrar audios ahora".to_string(),
                    rgb(0xb3261e),
                    cx.listener(|this, _: &MouseUpEvent, _window, _cx| {
                        let _ = this.commands.send(DriverCommand::DeleteAudios);
                    }),
                ))
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(0x8a8a8a))
                        .child(view.audio_size),
                ),
        );
        panel
    }

    fn history_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let view = history_view(
            true,
            &self.state.history,
            |path| path.exists(),
            self.history_confirm_all,
        );
        let mut panel = div()
            .id("history-panel")
            .flex()
            .flex_col()
            .gap_2()
            .rounded_md()
            .border_1()
            .border_color(rgb(0x44474d))
            .bg(rgb(0x24262a))
            .p_4()
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(0xb8b8b8))
                    .child("Historial (más reciente primero)"),
            );
        if view.rows.is_empty() {
            panel = panel.child(
                div()
                    .text_sm()
                    .text_color(rgb(0x8a8a8a))
                    .child("Todavía no hay dictados guardados."),
            );
            return panel;
        }
        let mut delete_row = div()
            .flex()
            .flex_row()
            .items_center()
            .flex_wrap()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(0xb8b8b8))
                    .child(view.delete_label),
            );
        for delete_button in view.delete_buttons {
            let action = delete_button.action;
            delete_row = delete_row.child(button(
                format!("historial-borrar-{action:?}"),
                delete_button.label,
                if matches!(action, HistoryDelete::All) {
                    rgb(0xb3261e)
                } else {
                    rgb(0x33363b)
                },
                cx.listener(move |this, _: &MouseUpEvent, _window, cx| {
                    this.delete_history(action, cx);
                }),
            ));
        }
        panel = panel.child(delete_row);
        for row in view.rows {
            let id = row.id;
            let row_element = div()
                .flex()
                .flex_row()
                .items_center()
                .gap_3()
                .text_sm()
                .child(
                    div()
                        .flex_none()
                        .w(px(120.))
                        .font_family("monospace")
                        .child(row.date),
                )
                .child(div().flex_none().w(px(48.)).child(row.duration))
                .child(
                    div()
                        .flex_none()
                        .w(px(64.))
                        .text_color(rgb(0x8a8a8a))
                        .child(row.audio),
                )
                // The preview takes what is left and shrinks with the window, so
                // the buttons stay inside the panel; long text ends in an ellipsis.
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(row.preview),
                )
                .child(button(
                    format!("historial-ver-{id}"),
                    "Ver".to_string(),
                    rgb(0x33363b),
                    cx.listener(move |this, _: &MouseUpEvent, window, cx| {
                        this.view_history_entry(id, window, cx);
                    }),
                ))
                .child(button(
                    format!("historial-copiar-{id}"),
                    "Copiar".to_string(),
                    rgb(0x33363b),
                    cx.listener(move |this, _: &MouseUpEvent, _window, cx| {
                        this.copy_history_entry(id, cx);
                        cx.notify();
                    }),
                ));
            panel = panel.child(row_element);
        }
        panel
    }

    fn transcript_panel(&self, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("transcript-panel")
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(0xb8b8b8))
                    .child("Corregí el texto antes de copiarlo."),
            )
            .child(
                div()
                    .id("transcript-editor")
                    .w_full()
                    .max_h(px(220.))
                    .overflow_y_scroll()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(0x44474d))
                    .bg(rgb(0x151619))
                    .p_3()
                    .child(self.editor.clone()),
            )
    }
}

/// Small flat button used by the settings and history panels.
fn button(
    id: String,
    label: String,
    background: gpui::Rgba,
    on_click: impl Fn(&MouseUpEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex_none()
        .px_3()
        .py_1()
        .rounded_md()
        .bg(background)
        .text_color(rgb(0xffffff))
        .cursor_pointer()
        .hover(|style| style.opacity(0.85))
        .on_mouse_up(MouseButton::Left, on_click)
        .child(label)
}

/// Minimal multiline editor on plain gpui (gpui-component is incompatible).
struct EditorView {
    editor: TextEditor,
    focus_handle: FocusHandle,
}

impl EditorView {
    fn new(cx: &mut Context<Self>) -> Self {
        Self {
            editor: TextEditor::new(),
            focus_handle: cx.focus_handle(),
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
        _event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_handle.focus(window, cx);
        cx.notify();
    }
}

impl Focusable for EditorView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for EditorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus_handle.is_focused(window);
        let (cursor_line, cursor_column) = self.editor.line_column();
        let mut lines_column = div()
            .flex()
            .flex_col()
            .font_family("monospace")
            .text_size(px(15.));
        let text = self.editor.text();
        let lines: Vec<&str> = text.split('\n').collect();
        if text.is_empty() {
            lines_column = lines_column.child(
                div()
                    .text_color(rgb(0x8a8a8a))
                    .child("Escribí o pegá la transcripción…"),
            );
        }
        for (index, content) in lines.iter().enumerate() {
            if focused && index == cursor_line {
                let chars: Vec<char> = content.chars().collect();
                let split = cursor_column.min(chars.len());
                let before: String = chars[..split].iter().collect();
                let after: String = chars[split..].iter().collect();
                lines_column = lines_column.child(
                    div()
                        .flex()
                        .flex_row()
                        .child(div().child(before))
                        .child(div().w(px(2.)).h(px(18.)).bg(rgb(0x8ab4f8)))
                        .child(div().child(after)),
                );
            } else {
                lines_column = lines_column.child(div().child((*content).to_string()));
            }
        }
        div()
            .id("transcript-editor-content")
            .track_focus(&self.focus_handle)
            .cursor(gpui::CursorStyle::IBeam)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .child(lines_column)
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
        let ids: Vec<&str> = TitleBarButton::ALL.iter().map(|button| button.id()).collect();
        assert_eq!(ids, ["barra-minimizar", "barra-maximizar", "barra-cerrar"]);
    }

    #[test]
    fn the_maximize_button_shows_a_restore_glyph_when_the_window_is_maximized() {
        // S8: «restore» reads as a second, offset square next to the single one.
        assert_eq!(TitleBarButton::Maximize.glyph(false), "▢");
        assert_eq!(TitleBarButton::Maximize.glyph(true), "❐");
        // The other two keep their glyph in both states.
        assert_eq!(TitleBarButton::Minimize.glyph(false), "—");
        assert_eq!(TitleBarButton::Minimize.glyph(true), "—");
        assert_eq!(TitleBarButton::Close.glyph(false), "✕");
        assert_eq!(TitleBarButton::Close.glyph(true), "✕");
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
