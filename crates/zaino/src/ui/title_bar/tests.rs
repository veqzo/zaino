use crate::ui::test_frames::DrawnBounds as _;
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
) -> anyhow::Result<(AnyWindowHandle, VisualTestContext)> {
    let runtime = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?,
    );
    let client = Arc::new(MockDaemonClient::new());
    let init = client.initialize().await?;
    app.update(|cx| cx.set_global(os));
    let (_, mut view) = app.add_window_view(|_, cx| {
        let fonts = FontFamilies {
            ui: ".SystemUIFont".into(),
            mono: ".SystemUIFont".into(),
        };
        ZainoShell::new_with_client(runtime, fonts, client, init, cx)
    });
    let view = &mut view;
    let window = view.update(|window, _| window.window_handle());
    view.cx
        .platform()
        .window(window)
        .ok_or_else(|| anyhow::anyhow!("the test window is closed"))?
        .simulate_decorations_change(decorations);
    view.update(|window, _| crate::ui::full_redraw(window));
    view.run_until_parked_with_frame();
    Ok((window, view.clone()))
}

fn bounds(view: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    let found = view.drawn_bounds(selector);
    assert!(found.is_some(), "missing {selector}");
    found.unwrap_or_default()
}

fn width(view: &mut VisualTestContext) -> Pixels {
    view.update(|window, _| window.viewport_size().width)
}

#[gpui::test]
async fn linux_client_decorations_put_window_buttons_at_the_top_right(app: &mut TestAppContext) {
    let (_, mut view) = open(app, TitleBarOs::Linux, client_decorations())
        .await
        .unwrap();
    let view = &mut view;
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
    let (_, mut view) = open(app, TitleBarOs::Linux, Decorations::Server)
        .await
        .unwrap();
    let view = &mut view;
    for button in BUTTONS {
        assert!(view.drawn_bounds(button).is_none(), "{button}");
    }
    assert_eq!(bounds(view, "main-panel").top(), px(8.0));
}

#[gpui::test]
async fn macos_keeps_traffic_lights_clear_of_content(app: &mut TestAppContext) {
    let (_, mut view) = open(app, TitleBarOs::Macos, Decorations::Server)
        .await
        .unwrap();
    let view = &mut view;
    for button in BUTTONS {
        assert!(view.drawn_bounds(button).is_none(), "{button}");
    }
    assert!(bounds(view, "sidebar-brand").top() >= px(40.0));
    assert_eq!(bounds(view, "main-panel").top(), px(8.0));
}

#[gpui::test]
async fn window_buttons_follow_the_ui_scale(app: &mut TestAppContext) {
    let (_, mut view) = open(app, TitleBarOs::Windows, Decorations::Server)
        .await
        .unwrap();
    let view = &mut view;
    view.update(|window, _| {
        window.set_rem_size(px(24.0));
        crate::ui::full_redraw(window);
    });
    view.run_until_parked_with_frame();
    assert_eq!(
        bounds(view, "window-close").size,
        gpui::size(px(69.0), px(48.0))
    );
}

#[gpui::test]
async fn minimum_window_width_keeps_all_buttons_visible_at_150_percent_ui_scale(
    app: &mut TestAppContext,
) {
    let (_, mut view) = open(app, TitleBarOs::Linux, client_decorations())
        .await
        .unwrap();
    let view = &mut view;
    view.update(|window, _| window.set_rem_size(px(24.0)));
    view.simulate_resize(gpui::size(px(640.0), px(480.0)));
    view.update(|window, _| crate::ui::full_redraw(window));
    view.run_until_parked_with_frame();

    let [minimize, maximize, close] = BUTTONS.map(|button| bounds(view, button));
    let viewport = view.update(|window, _| window.viewport_size());
    assert_eq!(viewport, gpui::size(px(640.0), px(480.0)));
    assert_eq!(close.right(), viewport.width);
    for (name, button) in BUTTONS.into_iter().zip([minimize, maximize, close]) {
        assert_eq!(
            button.size,
            gpui::size(px(69.0), px(48.0)),
            "{name} at 150 % UI scale"
        );
        assert!(button.left() >= px(0.0), "{name} starts inside the window");
        assert!(
            button.right() <= viewport.width,
            "{name} ends inside the window"
        );
    }
    assert_eq!(maximize.right(), close.left());
    assert_eq!(minimize.right(), maximize.left());
    assert_eq!(bounds(view, "title-drag-strip").right(), minimize.left());
}

#[gpui::test]
async fn title_bar_buttons_keep_their_width_when_space_is_tight(app: &mut TestAppContext) {
    let (_, mut view) = open(app, TitleBarOs::Linux, client_decorations())
        .await
        .unwrap();
    let view = &mut view;
    // At 100 % UI scale the sidebar takes 244 px of a 380 px window.
    view.simulate_resize(gpui::size(px(380.0), px(480.0)));
    view.update(|window, _| crate::ui::full_redraw(window));
    view.run_until_parked_with_frame();

    let [minimize, maximize, close] = BUTTONS.map(|button| bounds(view, button));
    for (name, button) in BUTTONS.into_iter().zip([minimize, maximize, close]) {
        assert_eq!(button.size.width, px(46.0), "{name} keeps its width");
    }
}

const DRAG_AREAS: [&str; 3] = ["title-drag-strip", "title-drag-sidebar", "title-drag-tabs"];

fn click(view: &mut VisualTestContext, selector: &'static str) {
    let center = bounds(view, selector).center();
    view.simulate_click(center, Modifiers::default());
    // The click can close the window.
    view.cx.run_until_parked_with_frame();
}

fn press_enter(view: &mut VisualTestContext) {
    view.simulate_keystrokes("enter");
    view.run_until_parked_with_frame();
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
    let (window, mut view) = open(app, TitleBarOs::Linux, client_decorations())
        .await
        .unwrap();
    let view = &mut view;
    let shell = window.downcast::<ZainoShell>().unwrap().root(view).unwrap();
    view.cx.update(|cx| ZainoShell::register_quit(&shell, cx));
    click(view, "window-close");
    view.run_until_parked_with_frame();
    assert_eq!(open_windows(view), 0);
    assert!(view.cx.update(|cx| shell.read(cx).quitting));
}

#[gpui::test]
async fn windows_leaves_the_mouse_to_the_platform_and_serves_the_keyboard(
    app: &mut TestAppContext,
) {
    let (_, mut view) = open(app, TitleBarOs::Windows, Decorations::Server)
        .await
        .unwrap();
    let view = &mut view;
    click(view, "window-close");
    view.run_until_parked_with_frame();
    assert_eq!(open_windows(view), 1);

    // The click focused the close button. Leave it and come back with the keyboard.
    view.simulate_keystrokes("shift-tab tab");
    press_enter(view);
    assert_eq!(open_windows(view), 0);
}

#[gpui::test]
async fn drag_areas_cover_only_free_space(app: &mut TestAppContext) {
    let (_, mut view) = open(app, TitleBarOs::Linux, client_decorations())
        .await
        .unwrap();
    let view = &mut view;
    let [strip, sidebar, tabs] = DRAG_AREAS.map(|area| bounds(view, area));
    assert_eq!(strip.top(), px(0.0));
    assert_eq!(strip.right(), bounds(view, "window-minimize").left());
    assert_eq!(sidebar.top(), px(0.0));
    assert!(sidebar.bottom() <= bounds(view, "new-session-tab").top());
    assert!(tabs.top() >= strip.bottom());
}

#[gpui::test]
async fn system_decorations_get_no_drag_area(app: &mut TestAppContext) {
    let (_, mut view) = open(app, TitleBarOs::Linux, Decorations::Server)
        .await
        .unwrap();
    let view = &mut view;
    for area in DRAG_AREAS {
        assert!(view.drawn_bounds(area).is_none(), "{area}");
    }
}

#[gpui::test]
async fn windows_moves_and_maximizes_without_client_requests(app: &mut TestAppContext) {
    let (_, mut view) = open(app, TitleBarOs::Windows, Decorations::Server)
        .await
        .unwrap();
    let view = &mut view;
    drag(view, "title-drag-strip");
    double_click(view, "title-drag-strip");
    assert_eq!(moves(view), 0);
    assert!(!maximized(view));
}

/// Window moves the Client asked the platform for.
fn moves(view: &mut VisualTestContext) -> usize {
    view.platform_window().window_move_count()
}

fn maximized(view: &mut VisualTestContext) -> bool {
    view.update(|window, _| window.is_maximized())
}

#[gpui::test]
async fn dragging_a_free_area_moves_the_window_on_linux(app: &mut TestAppContext) {
    let (_, mut view) = open(app, TitleBarOs::Linux, client_decorations())
        .await
        .unwrap();
    let view = &mut view;
    drag(view, "title-drag-sidebar");
    assert_eq!(moves(view), 1);
}

#[gpui::test]
async fn double_click_on_a_free_area_maximizes_on_linux(app: &mut TestAppContext) {
    let (_, mut view) = open(app, TitleBarOs::Linux, client_decorations())
        .await
        .unwrap();
    let view = &mut view;
    assert!(!maximized(view));
    double_click(view, "title-drag-tabs");
    assert!(maximized(view));
}

#[gpui::test]
async fn dragging_a_free_area_moves_the_window_on_macos(app: &mut TestAppContext) {
    let (_, mut view) = open(app, TitleBarOs::Macos, Decorations::Server)
        .await
        .unwrap();
    let view = &mut view;
    drag(view, "title-drag-tabs");
    assert_eq!(moves(view), 1);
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
    let (_, mut view) = open(app, TitleBarOs::Linux, client_decorations())
        .await
        .unwrap();
    let view = &mut view;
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
    let (_, mut view) = open(app, TitleBarOs::Windows, Decorations::Server)
        .await
        .unwrap();
    let view = &mut view;
    for edge in RESIZE_EDGES {
        assert!(view.drawn_bounds(edge).is_none(), "{edge}");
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
    let (_, mut view) = open(app, TitleBarOs::Macos, Decorations::Server)
        .await
        .unwrap();
    let view = &mut view;
    view.update(|window, _| window.toggle_fullscreen());
    view.update(|window, _| crate::ui::full_redraw(window));
    view.run_until_parked_with_frame();
    assert!(view.drawn_bounds("title-drag-sidebar").is_none());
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
    let (_, mut view) = open(app, TitleBarOs::Linux, client_decorations())
        .await
        .unwrap();
    let view = &mut view;
    click(view, "nav-skill-packages");
    click(view, "packages-add");
    bounds(view, "add-package-title");
    click(view, "window-close");
    view.run_until_parked_with_frame();
    assert_eq!(open_windows(view), 0);
}

#[gpui::test]
async fn the_strip_still_moves_the_window_above_a_dialog(app: &mut TestAppContext) {
    let (_, mut view) = open(app, TitleBarOs::Linux, client_decorations())
        .await
        .unwrap();
    let view = &mut view;
    click(view, "nav-skill-packages");
    click(view, "packages-add");
    drag(view, "title-drag-strip");
    assert_eq!(moves(view), 1);
}
