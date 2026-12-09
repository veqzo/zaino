//! Zaino native GPUI desktop Client binary.

use std::sync::Arc;

use gpui::{App, AppContext as _, Bounds, Size, WindowBounds, WindowOptions, px};
use zaino::assets::{BundledFonts, ZainoAssets, register_bundled_fonts};
use zaino::theme::layout;
use zaino::ui::ZainoShell;

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();

    tracing::info!(
        protocol_version = zaino::protocol_version().as_u32(),
        "starting zaino client"
    );

    let tokio_rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?,
    );

    // Read optional OFL font files before GPUI starts so no filesystem I/O runs on the UI thread.
    let bundled_fonts = BundledFonts::load();

    gpui_platform::application()
        .with_assets(ZainoAssets)
        .run(move |cx: &mut App| {
            let fonts = register_bundled_fonts(cx.text_system(), bundled_fonts);
            let rt = Arc::clone(&tokio_rt);
            let bounds = Bounds::centered(
                None,
                Size::new(
                    px(layout::WINDOW_DEFAULT_WIDTH),
                    px(layout::WINDOW_DEFAULT_HEIGHT),
                ),
                cx,
            );
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(Size::new(
                    px(layout::WINDOW_MIN_WIDTH),
                    px(layout::WINDOW_MIN_HEIGHT),
                )),
                ..WindowOptions::default()
            };

            cx.spawn(async move |cx| {
                let open_result = cx
                    .open_window(options, move |_, cx| {
                        cx.new(|cx| ZainoShell::new(Arc::clone(&rt), fonts.clone(), cx))
                    })
                    .await;
                if let Err(err) = open_result {
                    tracing::error!(error = %err, "failed to open Zaino window");
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
        });

    Ok(())
}
