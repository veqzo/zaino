//! The Client's own title bar (`DESIGN.md` §3 "Title bar").
//!
//! Windows: the window control areas make the platform do drag, double-click,
//! snapping and the three buttons. Linux and macOS: the Client asks for each
//! action itself. A desktop that keeps its own bar gets none of this.

use gpui::{
    App, ClickEvent, CursorStyle, Decorations, Deferred, Div, InteractiveElement as _, MouseButton,
    ParentElement as _, ResizeEdge, Stateful, StatefulInteractiveElement as _, Styled as _,
    TitlebarOptions, Window, WindowControlArea, WindowDecorations, WindowOptions, deferred, div,
    point, px,
};

use crate::assets::IconName;
use crate::theme::{colors, layout, unit};
use crate::ui::KeyboardControl as _;
use crate::ui::components::icon;

#[cfg(all(test, debug_assertions))]
mod tests;

/// Operating system whose title bar rules apply. Window tests set it as a global.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TitleBarOs {
    Linux,
    Macos,
    Windows,
}

impl gpui::Global for TitleBarOs {}

impl TitleBarOs {
    pub(crate) fn current(cx: &App) -> Self {
        cx.try_global::<Self>()
            .copied()
            .unwrap_or(if cfg!(target_os = "macos") {
                Self::Macos
            } else if cfg!(windows) {
                Self::Windows
            } else {
                Self::Linux
            })
    }
}

/// What the Client draws for the current window.
#[derive(Clone, Copy)]
pub(crate) struct TitleBar {
    os: TitleBarOs,
    /// The Client draws minimize, maximize and close.
    buttons: bool,
    /// The free areas move the window.
    draggable: bool,
    /// Height above the sidebar content that the traffic lights need.
    pub(crate) sidebar_inset: f32,
}

impl TitleBar {
    pub(crate) fn new(window: &Window, cx: &App) -> Self {
        let os = TitleBarOs::current(cx);
        let fullscreen = window.is_fullscreen();
        let draggable = !fullscreen
            && match os {
                TitleBarOs::Windows | TitleBarOs::Macos => true,
                TitleBarOs::Linux => {
                    matches!(window.window_decorations(), Decorations::Client { .. })
                }
            };
        let buttons = draggable && os != TitleBarOs::Macos;
        let sidebar_inset = if os == TitleBarOs::Macos && !fullscreen {
            layout::TRAFFIC_LIGHT_INSET
        } else {
            0.0
        };
        Self {
            os,
            buttons,
            draggable,
            sidebar_inset,
        }
    }

    /// Height that the button strip takes from the panels below it.
    pub(crate) fn strip_height(self) -> f32 {
        if self.buttons {
            layout::TITLE_BAR_HEIGHT - layout::MAIN_PANEL_MARGIN
        } else {
            0.0
        }
    }

    /// A free area that drags the window and maximizes it on a double-click.
    /// Use it only for a leaf element: the platform does not see what lies on top
    /// of it, unless that element occludes it.
    pub(crate) fn drag_area(
        self,
        id: &'static str,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Stateful<Div>> {
        if !self.draggable {
            return None;
        }
        let area = div()
            .id(id)
            .debug_selector(move || id.into())
            .window_control_area(WindowControlArea::Drag);
        let os = self.os;
        if os == TitleBarOs::Windows {
            return Some(area);
        }
        // Start the move on the first motion, so that a double-click still arrives.
        let armed = window.use_keyed_state(id, cx, |_, _| false);
        let (down, moved, up) = (armed.clone(), armed.clone(), armed);
        Some(
            area.on_mouse_down(MouseButton::Left, move |event, window, cx| {
                let double = event.click_count == 2;
                down.update(cx, |armed, _| *armed = !double);
                if double && os == TitleBarOs::Macos {
                    // Follows the system setting for a title bar double-click.
                    window.titlebar_double_click();
                } else if double {
                    window.zoom_window();
                }
            })
            .on_mouse_move(move |event, window, cx| {
                if event.pressed_button == Some(MouseButton::Left) && *moved.read(cx) {
                    moved.update(cx, |armed, _| *armed = false);
                    window.start_window_move();
                }
            })
            .on_mouse_up(MouseButton::Left, move |_, _, cx| {
                up.update(cx, |armed, _| *armed = false);
            }),
        )
    }

    /// Invisible handles on the window border. A Linux window without a system
    /// frame has no other way to resize with the pointer.
    pub(crate) fn resize_handles(self, window: &Window) -> Vec<Deferred> {
        if !(self.os == TitleBarOs::Linux && self.draggable) || window.is_maximized() {
            return Vec::new();
        }
        let edge = unit(layout::RESIZE_EDGE);
        let corner = unit(layout::RESIZE_CORNER);
        let strip = |id: &'static str, side: ResizeEdge| {
            let handle = div()
                .id(id)
                .debug_selector(move || id.into())
                .absolute()
                .occlude()
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cx.stop_propagation();
                    window.start_window_resize(side);
                });
            match side {
                ResizeEdge::Top => handle.top_0().left(corner).right(corner).h(edge),
                ResizeEdge::Bottom => handle.bottom_0().left(corner).right(corner).h(edge),
                ResizeEdge::Left => handle.left_0().top(corner).bottom(corner).w(edge),
                ResizeEdge::Right => handle.right_0().top(corner).bottom(corner).w(edge),
                ResizeEdge::TopLeft => handle.top_0().left_0().size(corner),
                ResizeEdge::TopRight => handle.top_0().right_0().size(corner),
                ResizeEdge::BottomLeft => handle.bottom_0().left_0().size(corner),
                ResizeEdge::BottomRight => handle.bottom_0().right_0().size(corner),
            }
        };
        [
            ("resize-top", ResizeEdge::Top, CursorStyle::ResizeUpDown),
            (
                "resize-bottom",
                ResizeEdge::Bottom,
                CursorStyle::ResizeUpDown,
            ),
            (
                "resize-left",
                ResizeEdge::Left,
                CursorStyle::ResizeLeftRight,
            ),
            (
                "resize-right",
                ResizeEdge::Right,
                CursorStyle::ResizeLeftRight,
            ),
            (
                "resize-top-left",
                ResizeEdge::TopLeft,
                CursorStyle::ResizeUpLeftDownRight,
            ),
            (
                "resize-top-right",
                ResizeEdge::TopRight,
                CursorStyle::ResizeUpRightDownLeft,
            ),
            (
                "resize-bottom-left",
                ResizeEdge::BottomLeft,
                CursorStyle::ResizeUpRightDownLeft,
            ),
            (
                "resize-bottom-right",
                ResizeEdge::BottomRight,
                CursorStyle::ResizeUpLeftDownRight,
            ),
        ]
        .map(|(id, side, cursor)| {
            // Above the dialogs, as a system frame is.
            deferred(strip(id, side).cursor(cursor))
                .with_priority(crate::ui::layers::FRAME_PRIORITY)
        })
        .into()
    }

    /// The area right of the sidebar, with the button strip above it if needed.
    pub(crate) fn content(self, main: Div, right: Div, window: &mut Window, cx: &mut App) -> Div {
        let row = div()
            .flex_1()
            .min_h(unit(0.0))
            .flex()
            .child(main)
            .child(right);
        let column = div().flex_1().min_w(unit(0.0)).h_full().flex().flex_col();
        if !self.buttons {
            return column.child(row);
        }
        column
            .child(
                div()
                    .h(unit(layout::TITLE_BAR_HEIGHT))
                    .flex_shrink_0()
                    // A system bar stays usable while a dialog is open. So does this one.
                    .child(
                        deferred(
                            div()
                                .size_full()
                                .flex()
                                .children(
                                    self.drag_area("title-drag-strip", window, cx)
                                        .map(|area| area.flex_1().h_full()),
                                )
                                .child(self.button(
                                    "window-minimize",
                                    IconName::WindowMinimize,
                                    WindowControlArea::Min,
                                    |window| window.minimize_window(),
                                ))
                                .child(self.button(
                                    "window-maximize",
                                    IconName::WindowMaximize,
                                    WindowControlArea::Max,
                                    toggle_maximize,
                                ))
                                .child(self.button(
                                    "window-close",
                                    IconName::WindowClose,
                                    WindowControlArea::Close,
                                    Window::remove_window,
                                )),
                        )
                        .with_priority(crate::ui::layers::FRAME_PRIORITY),
                    ),
            )
            // The panels carry their own top margin. It overlaps the empty strip.
            .child(row.mt(unit(-layout::MAIN_PANEL_MARGIN)))
    }

    fn button(
        self,
        id: &'static str,
        name: IconName,
        area: WindowControlArea,
        action: fn(&mut Window),
    ) -> Stateful<Div> {
        let close = area == WindowControlArea::Close;
        div()
            .id(id)
            .debug_selector(move || id.into())
            .group(id)
            .w(unit(layout::WINDOW_BUTTON_WIDTH))
            .flex_shrink_0()
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .occlude()
            .window_control_area(area)
            .border(unit(layout::FOCUS_RING_WIDTH))
            .border_color(colors::TRANSPARENT.to_hsla())
            .hover(move |style| {
                style.bg(if close {
                    colors::WINDOW_CLOSE_HOVER.to_hsla()
                } else {
                    colors::BG_HOVER.to_hsla()
                })
            })
            .keyboard_control()
            .on_click(move |event, window, cx| {
                let click = button_click(self.os, matches!(event, ClickEvent::Keyboard(_)));
                if click.stop_propagation {
                    cx.stop_propagation();
                }
                if click.action {
                    if close
                        && let Some(Some(owner)) = window.root::<crate::ui::shell::ZainoShell>()
                        && crate::ui::shell::ZainoShell::confirm_quit(&owner, cx)
                    {
                        return;
                    }
                    action(window);
                }
            })
            .child(
                icon(name, colors::TEXT_2)
                    .size(unit(16.0))
                    .group_hover(id, move |style| {
                        style.text_color(if close {
                            colors::WINDOW_CLOSE_ICON.to_hsla()
                        } else {
                            colors::TEXT.to_hsla()
                        })
                    }),
            )
    }
}

/// What the Client does with a title bar button click.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ButtonClick {
    /// Stop the click before deeper handlers see it.
    stop_propagation: bool,
    /// Run the button action in the Client.
    action: bool,
}

#[cfg(not(windows))]
fn toggle_maximize(window: &mut Window) {
    window.zoom_window();
}

#[cfg(windows)]
fn toggle_maximize(window: &mut Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::Win32(raw) = handle.as_raw() else {
        return;
    };
    // Only the active window on this UI thread can receive the keyboard click.
    let Some(hwnd) =
        winsafe::HWND::GetActiveWindow().filter(|h| h.ptr() as isize == raw.hwnd.get())
    else {
        return;
    };
    if let Err(error) = hwnd.ShowWindowAsync(windows_zoom_command(window.is_maximized())) {
        tracing::warn!(%error, "could not toggle the Client window");
    }
}

#[cfg(windows)]
fn windows_zoom_command(maximized: bool) -> winsafe::co::SW {
    // GPUI 0.3 zoom only maximized on Windows. The pinned commit toggles, but keep
    // this native path until a Windows run confirms the toggle.
    if maximized {
        winsafe::co::SW::SHOWNORMAL
    } else {
        winsafe::co::SW::SHOWMAXIMIZED
    }
}

/// Decides whether the Client handles a title bar button click, or leaves a
/// native mouse click on Windows to the platform. Windows can only act on the
/// click when the event still propagates.
fn button_click(os: TitleBarOs, keyboard: bool) -> ButtonClick {
    if os == TitleBarOs::Windows && !keyboard {
        ButtonClick {
            stop_propagation: false,
            action: false,
        }
    } else {
        ButtonClick {
            stop_propagation: true,
            action: true,
        }
    }
}

/// Window options that hand the title bar to the Client on each operating system.
pub fn window_options() -> WindowOptions {
    WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: Some("Zaino".into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(12.0), px(12.0))), // fixed-px: macOS native traffic light inset
        }),
        app_owns_titlebar_drag: true,
        window_decorations: Some(WindowDecorations::Client),
        ..WindowOptions::default()
    }
}
