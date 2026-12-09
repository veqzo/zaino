//! Zaino native GPUI desktop Client binary.

use gpui::{App, AppContext as _, Context, IntoElement, Render, Window, WindowOptions, div};

struct BootstrapView;

impl Render for BootstrapView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();

    tracing::info!(
        protocol_version = zaino::protocol_version().as_u32(),
        "starting zaino client"
    );

    gpui_platform::application().run(|cx: &mut App| {
        cx.spawn(async move |cx| {
            let open_result = cx
                .open_window(WindowOptions::default(), |_, cx| cx.new(|_| BootstrapView))
                .await;
            if let Err(err) = open_result {
                tracing::error!(error = %err, "failed to open Zaino window");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
    });
}
