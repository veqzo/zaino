//! Zaino native GPUI desktop Client binary.

// Release builds use the Windows GUI subsystem so the Client does not open a console.
// Debug builds keep the console subsystem so tracing output stays visible in a terminal.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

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

    // Font files are embedded by build.rs; no filesystem I/O happens at startup.
    let bundled_fonts = BundledFonts::embedded();

    gpui_platform::application()
        .with_assets(ZainoAssets)
        .run(move |cx: &mut App| {
            let Ok(fonts) = register_bundled_fonts(cx.text_system(), bundled_fonts) else {
                tracing::error!("failed to register bundled fonts");
                cx.quit();
                return;
            };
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
                ..zaino::ui::title_bar::window_options()
            };

            cx.spawn(async move |cx| {
                let open_result = cx
                    .open_window(options, move |_, cx| {
                        let shell =
                            cx.new(|cx| ZainoShell::new(Arc::clone(&rt), fonts.clone(), cx));
                        ZainoShell::register_quit(&shell, cx);
                        shell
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
