//! The GPUI window: one dictation card with the three states of S7.
//!
//! Redraw policy: `cx.notify()` is called only when a driver event arrives.
//! While recording the driver sends level/timer ticks at 10 Hz; outside
//! recording nothing redraws on its own.

use eco_core::{DictationState, DriverCommand, DriverEvent};
use flume::{Receiver, Sender};
use gpui::prelude::*;
use gpui::{
    App, Bounds, ClipboardItem, Context, Entity, FocusHandle, Focusable, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseUpEvent, Task, Window, WindowBounds, WindowOptions, div, px, rgb, size,
};
use std::sync::{Arc, Mutex};

use tracing::{error, info};

use crate::editor::TextEditor;
use crate::presenter::{Action, Presentation, Tone, UiState, present};

/// Channels connecting the window with the dictation driver.
pub struct UiChannels {
    pub events: Receiver<DriverEvent>,
    pub commands: Sender<DriverCommand>,
}

/// Opens the dictation window and blocks until it is closed.
///
/// Returns an error when the window cannot be opened: the application quits
/// instead of lingering without a window while the caller still owns the IPC
/// socket and the driver.
pub fn run(channels: UiChannels) -> anyhow::Result<()> {
    let open_failure: Arc<Mutex<Option<String>>> = Arc::default();
    let failure_slot = Arc::clone(&open_failure);
    gpui_platform::application().run(move |cx: &mut App| {
        cx.on_window_closed(|cx, _window| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let bounds = Bounds::centered(None, size(px(640.), px(540.)), cx);
        let load_commands = channels.commands.clone();
        let opening = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("Eco — Dictado".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            |_window, cx| cx.new(|cx| DictationView::new(channels, cx)),
        );
        // S15: the model loads in the background once the window is on screen.
        cx.spawn(async move |cx| match opening.await {
            Ok(_) => {
                let _ = load_commands.send(DriverCommand::StartModelLoad);
            }
            Err(err) => {
                error!(%err, "no se pudo abrir la ventana de Eco");
                if let Ok(mut slot) = failure_slot.lock() {
                    *slot = Some(err.to_string());
                }
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        cx.activate(true);
    });
    let failure = open_failure.lock().ok().and_then(|mut slot| slot.take());
    match failure {
        Some(reason) => Err(anyhow::anyhow!("no se pudo abrir la ventana de Eco: {reason}")),
        None => Ok(()),
    }
}

/// The dictation card.
struct DictationView {
    state: UiState,
    editor: Entity<EditorView>,
    commands: Sender<DriverCommand>,
    _events: Task<()>,
}

impl DictationView {
    fn new(channels: UiChannels, cx: &mut Context<Self>) -> Self {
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
            _events: task,
        }
    }

    fn on_event(&mut self, event: DriverEvent, cx: &mut Context<Self>) {
        match event {
            DriverEvent::State(state) => {
                if matches!(state, DictationState::Recording) {
                    self.state.elapsed = std::time::Duration::ZERO;
                    self.state.level = 0.0;
                    self.state.transcript_open = false;
                }
                if let DictationState::Ready { text } = &state {
                    self.editor.update(cx, |editor, cx| {
                        if editor.editor.text() != text {
                            editor.editor.set_text(text.clone());
                            cx.notify();
                        }
                    });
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
            DriverEvent::Stopped => {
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
        self.state.transcript_open = !self.state.transcript_open;
        info!(open = self.state.transcript_open, "panel de transcripción");
        if self.state.transcript_open {
            let focus = self.editor.read(cx).focus_handle.clone();
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    /// S9's "Copiado ✓" feedback belongs to T5; this copies the edited text.
    fn copy(&mut self, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).editor.text().to_string();
        info!(
            chars = text.chars().count(),
            "copiando la transcripción editada"
        );
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        // TODO(T5): show "Copiado ✓" for ~2 s and write to the history.
    }

    fn perform(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            Action::Grab | Action::Stop => self.toggle(),
            Action::Retry => self.retry(),
            Action::Dismiss => self.dismiss(),
            Action::DownloadModels => self.download_models(),
            Action::ShowTranscript | Action::HideTranscript => self.toggle_transcript(window, cx),
            Action::Copy => self.copy(cx),
        }
    }
}

impl Render for DictationView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = present(&self.state);
        let mut root = div()
            .id("eco-dictation")
            .size_full()
            .flex()
            .flex_col()
            .gap_4()
            .p_6()
            .bg(rgb(0x1e1f22))
            .text_color(rgb(0xe6e6e6))
            .font_family("sans-serif")
            .child(self.header(&view));

        if let Some(error) = &view.error {
            root = root.child(self.error_box(error));
        }
        if view.download_visible {
            root = root.child(self.model_box(&view));
        }
        if let Some(message) = &view.message {
            root = root.child(
                div()
                    .text_sm()
                    .text_color(rgb(0xb8b8b8))
                    .child(message.clone()),
            );
        }

        if let Some(timer) = &view.timer {
            root = root.child(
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
        }

        if let Some(progress) = view.progress {
            root = root.child(self.progress_bar(progress, rgb(0x8ab4f8)));
        }

        root = root.child(self.actions(&view, cx));

        if view.transcript_visible {
            root = root.child(self.transcript_panel(cx));
        }

        root
    }
}

impl DictationView {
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
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(0x8a8a8a))
                    .child("Eco · dictado local"),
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
                Action::Grab => ("Grabar", rgb(0x2f7d46)),
                Action::Stop => ("Detener", rgb(0xb3261e)),
                Action::ShowTranscript => ("Ver transcripción", rgb(0x33363b)),
                Action::HideTranscript => ("Ocultar transcripción", rgb(0x33363b)),
                Action::Copy => ("Copiar", rgb(0x33363b)),
                Action::Retry => ("Reintentar", rgb(0x33363b)),
                Action::Dismiss => ("Entendido", rgb(0x33363b)),
                Action::DownloadModels => ("Descargar modelos", rgb(0x8a6d1a)),
            };
            let action = *action;
            row = row.child(
                div()
                    .id(format!("accion-{action:?}"))
                    .px_4()
                    .py_2()
                    .rounded_md()
                    .bg(background)
                    .text_color(rgb(0xffffff))
                    .cursor_pointer()
                    .hover(|style| style.opacity(0.85))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseUpEvent, window, cx| {
                            this.perform(action, window, cx);
                        }),
                    )
                    .child(label),
            );
        }
        row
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
