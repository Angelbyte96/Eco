//! Standalone GPUI smoke window (feasibility check, not the Eco app).

use gpui::prelude::*;

fn main() {
    gpui_platform::application().run(|cx: &mut gpui::App| {
        cx.open_window(
            gpui::WindowOptions {
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("Eco (smoke)".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            |_, cx| cx.new(|_| Smoke),
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}

struct Smoke;

impl gpui::Render for Smoke {
    fn render(
        &mut self,
        _window: &mut gpui::Window,
        _cx: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        gpui::div()
            .size_full()
            .bg(gpui::rgb(0x1e1f22))
            .text_color(gpui::rgb(0xe6e6e6))
            .child("Eco")
    }
}
