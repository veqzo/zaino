//! Zaino native GPUI desktop Client binary.

// Release builds use the Windows GUI subsystem so the Client does not open a console.
// Debug builds keep the console subsystem so tracing output stays visible in a terminal.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::sync::Arc;

use gpui::{App, AppContext as _, Bounds, Size, WindowBounds, WindowOptions, point, px};
use tracing_subscriber::filter::{LevelFilter, Targets};
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;
use zaino::assets::{BundledFonts, ZainoAssets, register_bundled_fonts};
use zaino::theme::layout;
use zaino::ui::ZainoShell;
use zaino::ui::shell::window_fit;

fn main() -> anyhow::Result<()> {
    // `Targets` reads the `target=level` form of `RUST_LOG` without a regex engine.
    let log_filter = std::env::var("RUST_LOG")
        .ok()
        .and_then(|value| value.parse::<Targets>().ok())
        .unwrap_or_else(|| Targets::new().with_default(LevelFilter::ERROR));
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
        .with(log_filter)
        .init();

    tracing::info!(
        protocol_version = zaino::protocol_version().as_u32(),
        "starting zaino client"
    );

    // The Client only waits for the Daemon, SSH and files, so two workers do,
    // as in the Daemon. The default is one for each processor.
    let tokio_rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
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
            let default_size = Size::new(
                px(layout::WINDOW_DEFAULT_WIDTH),
                px(layout::WINDOW_DEFAULT_HEIGHT),
            );
            let min_size = Size::new(px(layout::WINDOW_MIN_WIDTH), px(layout::WINDOW_MIN_HEIGHT));
            let display = cx.primary_display();
            let display_id = display.as_ref().map(|display| display.id());
            let work_area = display.map_or_else(
                || Bounds::new(point(px(0.0), px(0.0)), default_size),
                |display| display.visible_bounds(),
            );
            let fit = window_fit(work_area, default_size, min_size);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(fit.bounds)),
                // Native minimum: 640x480 logical pixels at every UI scale,
                // capped to the work area so a small screen still fits. GPUI
                // multiplies it by the display scale. The 1024x700 design
                // minimum cannot fit a 1920x1080 screen at 150 % display
                // scale, so below it the pages scroll instead.
                window_min_size: Some(fit.min_size),
                display_id,
                ..zaino::ui::title_bar::window_options()
            };

            cx.spawn(async move |cx| {
                let open_result = cx
                    .open_window(options, move |window, cx| {
                        let shell =
                            cx.new(|cx| ZainoShell::new(Arc::clone(&rt), fonts.clone(), cx));
                        ZainoShell::register_quit(&shell, cx);
                        ZainoShell::guard_window(&shell, window, cx);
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
