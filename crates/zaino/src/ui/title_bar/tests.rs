use std::sync::Arc;

use gpui::{
    AnyWindowHandle, AssetSource as _, Bounds, Decorations, Modifiers, MouseButton, MouseDownEvent,
    Pixels, TestAppContext, Tiling, VisualTestContext, WindowDecorations, point, px,
};

use super::TitleBarOs;
use crate::assets::{FontFamilies, ZainoAssets};
use crate::daemon_client::{DaemonClient as _, MockDaemonClient};
use crate::ui::ZainoShell;

const BUTTONS: [&str; 3] = ["window-minimize", "window-maximize", "window-close"];

fn client_decorations() -> Decorations {
    Decorations::Client {
        tiling: Tiling::default(),
    }
}

async fn open(
    app: &mut TestAppContext,
    os: TitleBarOs,
    decorations: Decorations,
) -> anyhow::Result<(AnyWindowHandle, &mut VisualTestContext)> {
    let runtime = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?,
    );
    let client = Arc::new(MockDaemonClient::new());
    let init = client.initialize().await?;
    app.update(|cx| cx.set_global(os));
    let (_, view) = app.add_window_view(|_, cx| {
        let fonts = FontFamilies {
            ui: ".SystemUIFont".into(),
            mono: ".SystemUIFont".into(),
        };
        ZainoShell::new_with_client(runtime, fonts, client, init, cx)
    });
    let window = view.update(|window, _| window.window_handle());
    view.cx
        .simulate_window_decorations_change(window, decorations);
    view.update(|window, _| window.refresh());
    view.run_until_parked();
    Ok((window, view))
}

fn bounds(view: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    let found = view.debug_bounds(selector);
    assert!(found.is_some(), "missing {selector}");
    found.unwrap_or_default()
}

fn width(view: &mut VisualTestContext) -> Pixels {
    view.update(|window, _| window.viewport_size().width)
}

#[gpui::test]
async fn linux_client_decorations_put_window_buttons_at_the_top_right(app: &mut TestAppContext) {
    let (_, view) = open(app, TitleBarOs::Linux, client_decorations())
        .await
        .unwrap();
    let [minimize, maximize, close] = BUTTONS.map(|button| bounds(view, button));
    assert_eq!(close.top(), px(0.0));
    assert_eq!(close.right(), width(view));
    assert_eq!(close.size, gpui::size(px(46.0), px(32.0)));
    assert_eq!(maximize.right(), close.left());
    assert_eq!(minimize.right(), maximize.left());
    assert_eq!(bounds(view, "main-panel").top(), px(32.0));
}

#[gpui::test]
async fn a_desktop_that_forces_its_own_bar_gets_no_second_bar(app: &mut TestAppContext) {
    let (_, view) = open(app, TitleBarOs::Linux, Decorations::Server)
        .await
        .unwrap();
    for button in BUTTONS {
        assert!(view.debug_bounds(button).is_none(), "{button}");
    }
    assert_eq!(bounds(view, "main-panel").top(), px(8.0));
}

#[gpui::test]
async fn macos_keeps_traffic_lights_clear_of_content(app: &mut TestAppContext) {
    let (_, view) = open(app, TitleBarOs::Macos, Decorations::Server)
        .await
        .unwrap();
    for button in BUTTONS {
        assert!(view.debug_bounds(button).is_none(), "{button}");
    }
    assert!(bounds(view, "sidebar-brand").top() >= px(40.0));
    assert_eq!(bounds(view, "main-panel").top(), px(8.0));
}

#[gpui::test]
async fn window_buttons_follow_the_ui_scale(app: &mut TestAppContext) {
    let (_, view) = open(app, TitleBarOs::Windows, Decorations::Server)
        .await
        .unwrap();
    view.update(|window, _| {
        window.set_rem_size(px(24.0));
        window.refresh();
    });
    view.run_until_parked();
    assert_eq!(
        bounds(view, "window-close").size,
        gpui::size(px(69.0), px(48.0))
    );
}

const DRAG_AREAS: [&str; 3] = ["title-drag-strip", "title-drag-sidebar", "title-drag-tabs"];

fn click(view: &mut VisualTestContext, selector: &'static str) {
    let center = bounds(view, selector).center();
    view.simulate_click(center, Modifiers::default());
}

fn press_enter(view: &mut VisualTestContext) {
    view.simulate_keystrokes("enter");
    view.update(|window, cx| {
        let keystroke = gpui::Keystroke::parse("enter").unwrap_or_default();
        window.dispatch_event(
            gpui::PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }),
            cx,
        );
    });
    view.run_until_parked();
}

fn open_windows(view: &mut VisualTestContext) -> usize {
    view.cx.update(|cx| cx.windows().len())
}

fn double_click(view: &mut VisualTestContext, selector: &'static str) {
    let position = bounds(view, selector).center();
    view.simulate_event(MouseDownEvent {
        position,
        button: MouseButton::Left,
        click_count: 2,
        ..Default::default()
    });
}

fn drag(view: &mut VisualTestContext, selector: &'static str) {
    let start = bounds(view, selector).center();
    view.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    view.simulate_mouse_move(
        start + point(px(4.0), px(0.0)),
        MouseButton::Left,
        Modifiers::default(),
    );
}

#[gpui::test]
async fn close_button_closes_the_window_and_starts_the_quit_flow(app: &mut TestAppContext) {
    let (window, view) = open(app, TitleBarOs::Linux, client_decorations())
        .await
        .unwrap();
    let shell = window.downcast::<ZainoShell>().unwrap().root(view).unwrap();
    view.cx.update(|cx| ZainoShell::register_quit(&shell, cx));
    click(view, "window-close");
    view.run_until_parked();
    assert_eq!(open_windows(view), 0);
    assert!(view.cx.update(|cx| shell.read(cx).quitting));
}

#[gpui::test]
async fn windows_leaves_the_mouse_to_the_platform_and_serves_the_keyboard(
    app: &mut TestAppContext,
) {
    let (_, view) = open(app, TitleBarOs::Windows, Decorations::Server)
        .await
        .unwrap();
    click(view, "window-close");
    view.run_until_parked();
    assert_eq!(open_windows(view), 1);

    // The click focused the close button. Leave it and come back with the keyboard.
    view.simulate_keystrokes("shift-tab tab");
    press_enter(view);
    assert_eq!(open_windows(view), 0);
}

#[gpui::test]
async fn drag_areas_cover_only_free_space(app: &mut TestAppContext) {
    let (_, view) = open(app, TitleBarOs::Linux, client_decorations())
        .await
        .unwrap();
    let [strip, sidebar, tabs] = DRAG_AREAS.map(|area| bounds(view, area));
    assert_eq!(strip.top(), px(0.0));
    assert_eq!(strip.right(), bounds(view, "window-minimize").left());
    assert_eq!(sidebar.top(), px(0.0));
    assert!(sidebar.bottom() <= bounds(view, "new-session-tab").top());
    assert!(tabs.top() >= strip.bottom());
}

#[gpui::test]
async fn system_decorations_get_no_drag_area(app: &mut TestAppContext) {
    let (_, view) = open(app, TitleBarOs::Linux, Decorations::Server)
        .await
        .unwrap();
    for area in DRAG_AREAS {
        assert!(view.debug_bounds(area).is_none(), "{area}");
    }
}

#[gpui::test]
async fn windows_moves_and_maximizes_without_client_requests(app: &mut TestAppContext) {
    let (_, view) = open(app, TitleBarOs::Windows, Decorations::Server)
        .await
        .unwrap();
    drag(view, "title-drag-strip");
    double_click(view, "title-drag-strip");
}

// The test window implements neither request, so its panic proves the Client made it.
#[gpui::test]
#[should_panic(expected = "not implemented")]
async fn dragging_a_free_area_moves_the_window_on_linux(app: &mut TestAppContext) {
    let (_, view) = open(app, TitleBarOs::Linux, client_decorations())
        .await
        .unwrap();
    drag(view, "title-drag-sidebar");
}

#[gpui::test]
#[should_panic(expected = "not implemented")]
async fn double_click_on_a_free_area_maximizes_on_linux(app: &mut TestAppContext) {
    let (_, view) = open(app, TitleBarOs::Linux, client_decorations())
        .await
        .unwrap();
    double_click(view, "title-drag-tabs");
}

#[gpui::test]
#[should_panic(expected = "not implemented")]
async fn dragging_a_free_area_moves_the_window_on_macos(app: &mut TestAppContext) {
    let (_, view) = open(app, TitleBarOs::Macos, Decorations::Server)
        .await
        .unwrap();
    drag(view, "title-drag-tabs");
}

const RESIZE_EDGES: [&str; 8] = [
    "resize-top",
    "resize-bottom",
    "resize-left",
    "resize-right",
    "resize-top-left",
    "resize-top-right",
    "resize-bottom-left",
    "resize-bottom-right",
];

#[gpui::test]
async fn linux_client_decorations_can_be_resized_at_every_edge(app: &mut TestAppContext) {
    let (_, view) = open(app, TitleBarOs::Linux, client_decorations())
        .await
        .unwrap();
    let [top, bottom, left, right, ..] = RESIZE_EDGES.map(|edge| bounds(view, edge));
    let viewport = view.update(|window, _| window.viewport_size());
    assert_eq!(top.top(), px(0.0));
    assert_eq!(bottom.bottom(), viewport.height);
    assert_eq!(left.left(), px(0.0));
    assert_eq!(right.right(), viewport.width);
    for edge in RESIZE_EDGES {
        bounds(view, edge);
    }
}

#[gpui::test]
async fn native_borders_get_no_client_resize_edges(app: &mut TestAppContext) {
    let (_, view) = open(app, TitleBarOs::Windows, Decorations::Server)
        .await
        .unwrap();
    for edge in RESIZE_EDGES {
        assert!(view.debug_bounds(edge).is_none(), "{edge}");
    }
}

#[cfg(windows)]
#[test]
fn keyboard_maximize_restores_a_maximized_window() {
    use winsafe::co::SW;

    assert_eq!(super::windows_zoom_command(false), SW::SHOWMAXIMIZED);
    assert_eq!(super::windows_zoom_command(true), SW::SHOWNORMAL);
}

#[test]
fn a_windows_mouse_click_reaches_the_platform_and_the_keyboard_stays_in_the_client() {
    let windows_mouse = super::button_click(TitleBarOs::Windows, false);
    assert!(!windows_mouse.stop_propagation);
    assert!(!windows_mouse.action);

    for os in [TitleBarOs::Windows, TitleBarOs::Linux, TitleBarOs::Macos] {
        let keyboard = super::button_click(os, true);
        assert!(keyboard.stop_propagation, "{os:?} keyboard");
        assert!(keyboard.action, "{os:?} keyboard");
    }

    for os in [TitleBarOs::Linux, TitleBarOs::Macos] {
        let mouse = super::button_click(os, false);
        assert!(mouse.stop_propagation, "{os:?} mouse");
        assert!(mouse.action, "{os:?} mouse");
    }
}

#[test]
fn the_native_window_hands_its_title_bar_to_the_client() {
    let options = super::window_options();
    let titlebar = options.titlebar.unwrap();
    assert!(titlebar.appears_transparent);
    assert!(titlebar.traffic_light_position.is_some());
    assert!(options.app_owns_titlebar_drag);
    assert_eq!(options.window_decorations, Some(WindowDecorations::Client));
}

#[gpui::test]
async fn full_screen_drops_the_bar_and_the_traffic_light_inset(app: &mut TestAppContext) {
    let (_, view) = open(app, TitleBarOs::Macos, Decorations::Server)
        .await
        .unwrap();
    view.update(|window, _| window.toggle_fullscreen());
    view.update(|window, _| window.refresh());
    view.run_until_parked();
    assert!(view.debug_bounds("title-drag-sidebar").is_none());
    assert!(bounds(view, "sidebar-brand").top() < px(28.0));
}

#[test]
fn the_window_button_icons_are_served() {
    for name in ["minimize", "maximize", "close"] {
        let path = format!("icons/window-{name}.svg");
        assert!(ZainoAssets.load(&path).unwrap().is_some(), "{path}");
    }
}

#[gpui::test]
async fn window_buttons_stay_usable_above_an_overlay(app: &mut TestAppContext) {
    let (_, view) = open(app, TitleBarOs::Linux, client_decorations())
        .await
        .unwrap();
    click(view, "nav-skill-packages");
    click(view, "packages-add");
    bounds(view, "add-package-title");
    click(view, "window-close");
    view.run_until_parked();
    assert_eq!(open_windows(view), 0);
}

#[gpui::test]
#[should_panic(expected = "not implemented")]
async fn the_strip_still_moves_the_window_above_a_dialog(app: &mut TestAppContext) {
    let (_, view) = open(app, TitleBarOs::Linux, client_decorations())
        .await
        .unwrap();
    click(view, "nav-skill-packages");
    click(view, "packages-add");
    drag(view, "title-drag-strip");
}
