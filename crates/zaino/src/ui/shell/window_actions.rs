//! The macOS window keys and the Window menu.
//!
//! macOS sends these keys to the application, not to the window, so the Client
//! binds them. Windows and Linux handle their window keys themselves.

use gpui::{App, KeyBinding, Menu, MenuItem, Window, actions};

actions!(zaino, [Minimize, Zoom, ToggleFullScreen]);

/// Binds the window keys and returns the Window menu. Set the menu after this
/// call: it takes the keys it shows from the bindings.
pub(super) fn register(cx: &mut App) -> Menu {
    // No context, so the keys also work in text fields, the palette and dialogs.
    cx.bind_keys([
        KeyBinding::new("cmd-m", Minimize, None),
        KeyBinding::new("ctrl-cmd-f", ToggleFullScreen, None),
    ]);
    cx.on_action(|_: &Minimize, cx| on_active_window(cx, Window::minimize_window));
    cx.on_action(|_: &Zoom, cx| on_active_window(cx, Window::zoom_window));
    cx.on_action(|_: &ToggleFullScreen, cx| on_active_window(cx, Window::toggle_fullscreen));
    // macOS treats the menu with this name as the application's window menu.
    // AppKit adds its own "Enter Full Screen" entry, so the menu must not add a
    // second one; the Ctrl+Cmd+F binding above still works without a menu entry.
    Menu::new("Window").items([
        MenuItem::action("Minimize", Minimize),
        MenuItem::action("Zoom", Zoom),
    ])
}

fn on_active_window(cx: &mut App, action: fn(&Window)) {
    // The action arrives while its window is borrowed, so run after the dispatch.
    cx.defer(move |cx| {
        if let Some(window) = cx.active_window()
            && let Err(err) = window.update(cx, |_, window, _| action(window))
        {
            tracing::warn!(%err, "Window action found no window");
        }
    });
}
