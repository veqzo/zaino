//! Reusable hold-to-delete dialog (`DESIGN.md` §4.12, §5.4 B).

use std::time::{Duration, Instant};

use gpui::{
    App, Bounds, Context, EventEmitter, FocusHandle, InteractiveElement as _, IntoElement,
    KeyDownEvent, KeyUpEvent, MouseButton, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, canvas, div, fill, point,
    px, relative, size,
};

use crate::assets::{FontFamilies, IconName};
use crate::motion::hold_delete::{
    HOLD_COLS, HOLD_ROWS, HOLD_WIDTH, HoldState, hold_cells, hold_label,
};
use crate::theme::{colors, unit};
use crate::ui::KeyboardControl as _;
use crate::ui::components::{Dialog, icon};

const DIALOG_WIDTH: f32 = 460.0;
const HEADER_GAP: f32 = 16.0;
const ICON_TILE: f32 = 44.0;
const ICON_TILE_RADIUS: f32 = 12.0;
const ICON_SIZE: f32 = 18.0;
const ITEM_ROW_HEIGHT: f32 = 52.0;
const ITEM_ROW_RADIUS: f32 = 12.0;
const ITEM_ROW_MARGIN_TOP: f32 = 20.0;
const ITEM_ROW_PADDING_X: f32 = 14.0;
const HOLD_BUTTON_HEIGHT: f32 = 60.0;
const HOLD_BUTTON_RADIUS: f32 = 14.0;
const HOLD_BUTTON_MARGIN_TOP: f32 = 16.0;
const HINT_HEIGHT: f32 = 30.0;
const HINT_MARGIN_TOP: f32 = 8.0;

/// Text and item shown by [`HoldDeleteDialog`].
pub struct HoldDeleteProps {
    /// Card title.
    pub title: SharedString,
    /// Explanation shown under the title.
    pub explanation: SharedString,
    /// Name of the item that will be deleted.
    pub item_name: SharedString,
    /// Git branch attached to the item.
    pub branch: SharedString,
}

/// Events emitted by [`HoldDeleteDialog`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldDeleteEvent {
    /// The 900 ms completion display ended and the host can drop the dialog.
    Closed,
    /// The developer closed the dialog without deleting.
    Dismissed,
}

impl EventEmitter<HoldDeleteEvent> for HoldDeleteDialog {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HoldInput {
    Mouse,
    Key,
}

type CompletionAction = Box<dyn FnOnce(&mut Window, &mut App)>;

/// Dialog that runs its completion action only after a full 1.6 s hold.
///
/// Holding the mouse button, Space or Enter fills the pixel bar in 1600 ms. Releasing
/// drains it in 350 ms. Escape during a hold, pointer exit and loss of window focus count as a release
/// (`DESIGN.md` §4.12, §5.4 B). The completion action runs once on completion, and the
/// dialog emits [`HoldDeleteEvent::Closed`] after the 900 ms completion display.
/// Escape without an active hold, and a press on the scrim, emit
/// [`HoldDeleteEvent::Dismissed`] and drop the completion action.
pub struct HoldDeleteDialog {
    props: HoldDeleteProps,
    fonts: FontFamilies,
    focus: FocusHandle,
    state: HoldState,
    input: Option<HoldInput>,
    last_tick: Option<Instant>,
    completion: Option<CompletionAction>,
    observers: Option<Vec<Subscription>>,
    initial_focus_done: bool,
    previous_focus: Option<FocusHandle>,
    frozen: Option<(f32, bool)>,
}

impl HoldDeleteDialog {
    /// Creates the dialog and focuses its hold button on the first paint.
    pub fn new(
        props: HoldDeleteProps,
        fonts: FontFamilies,
        on_complete: impl FnOnce(&mut Window, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            props,
            fonts,
            focus: cx.focus_handle().tab_stop(true),
            state: HoldState::idle(),
            input: None,
            last_tick: None,
            completion: Some(Box::new(on_complete)),
            observers: None,
            initial_focus_done: false,
            previous_focus: None,
            frozen: None,
        }
    }

    /// Freezes the visible state for deterministic headless screenshots.
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(crate) fn show_state_for_screenshot(
        &mut self,
        progress: f32,
        complete: bool,
        cx: &mut Context<Self>,
    ) {
        self.frozen = Some((progress.clamp(0.0, 1.0), complete));
        cx.notify();
    }

    fn ensure_observers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.observers.is_some() {
            return;
        }
        let activation = cx.observe_window_activation(window, |dialog, window, cx| {
            if !window.is_window_active() {
                dialog.release_hold(window, cx);
            }
        });
        let visibility = cx.observe_window_visibility(window, |_, _, _, cx| cx.notify());
        let blur = cx.on_blur(&self.focus, window, |dialog, window, cx| {
            dialog.release_hold(window, cx);
        });
        self.observers = Some(vec![activation, visibility, blur]);
    }

    fn advance_to(&mut self, now: Instant, window: &mut Window, cx: &mut Context<Self>) {
        let elapsed = self
            .last_tick
            .map_or(Duration::ZERO, |last| now.saturating_duration_since(last));
        self.last_tick = Some(now);
        if elapsed.is_zero() {
            return;
        }
        if self.frozen.is_some() {
            return;
        }
        let step = self.state.advance(elapsed);
        if step.completed {
            Self::schedule_completion(window, cx);
        }
        if step.closed {
            Self::schedule_closed(window, cx);
        }
    }

    fn schedule_completion(window: &Window, cx: &Context<Self>) {
        let weak = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            if let Ok(Some(action)) = weak.update(cx, |dialog, _cx| dialog.completion.take()) {
                action(window, cx);
            }
        });
    }

    fn schedule_closed(window: &Window, cx: &Context<Self>) {
        let weak = cx.weak_entity();
        window.on_next_frame(move |_window, cx| {
            drop(weak.update(cx, |_dialog, cx| cx.emit(HoldDeleteEvent::Closed)));
        });
    }

    fn press(&mut self, input: HoldInput, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.is_complete() || self.state.is_closed() || self.input.is_some() {
            return;
        }
        let now = cx.background_executor().now();
        self.advance_to(now, window, cx);
        self.input = Some(input);
        self.state.hold();
        self.last_tick = Some(now);
        cx.notify();
    }

    fn release_hold(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.input.is_none() && !self.state.is_active() {
            return;
        }
        let now = cx.background_executor().now();
        self.advance_to(now, window, cx);
        let had_input = self.input.take().is_some();
        let phase = self.state.phase();
        self.state.release();
        if had_input || self.state.phase() != phase {
            cx.notify();
        }
    }

    /// Handles Escape: releases an active hold, or else closes the dialog.
    pub(crate) fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.input.is_some() {
            self.release_hold(window, cx);
        } else {
            self.dismiss(window, cx);
        }
    }

    /// Closes the dialog without deleting. A completed hold cannot be undone.
    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.is_complete() || self.completion.take().is_none() {
            return;
        }
        self.input = None;
        if let Some(previous) = self.previous_focus.take() {
            window.focus(&previous, cx);
        }
        cx.emit(HoldDeleteEvent::Dismissed);
    }

    fn release_input(&mut self, input: HoldInput, window: &mut Window, cx: &mut Context<Self>) {
        if self.input == Some(input) {
            self.release_hold(window, cx);
        }
    }
}

fn cell_inside_rounded_bar(x: f32, y: f32, cell: f32) -> bool {
    if x < 0.0 || y < 0.0 || x + cell > HOLD_WIDTH || y + cell > HOLD_BUTTON_HEIGHT {
        return false;
    }
    let radius = HOLD_BUTTON_RADIUS
        .min(HOLD_WIDTH / 2.0)
        .min(HOLD_BUTTON_HEIGHT / 2.0);
    let right = x + cell;
    let bottom = y + cell;
    let top_left =
        x < radius && y < radius && (radius - x).powi(2) + (radius - y).powi(2) > radius * radius;
    let top_right = right > HOLD_WIDTH - radius
        && y < radius
        && (right - (HOLD_WIDTH - radius)).powi(2) + (radius - y).powi(2) > radius * radius;
    let bottom_left = x < radius
        && bottom > HOLD_BUTTON_HEIGHT - radius
        && (radius - x).powi(2) + (bottom - (HOLD_BUTTON_HEIGHT - radius)).powi(2)
            > radius * radius;
    let bottom_right = right > HOLD_WIDTH - radius
        && bottom > HOLD_BUTTON_HEIGHT - radius
        && (right - (HOLD_WIDTH - radius)).powi(2)
            + (bottom - (HOLD_BUTTON_HEIGHT - radius)).powi(2)
            > radius * radius;
    !(top_left || top_right || bottom_left || bottom_right)
}

impl HoldDeleteDialog {
    #[expect(
        clippy::cast_precision_loss,
        reason = "fixed 81x12 bar grid indices fit exactly in f32"
    )]
    fn hold_button(
        &self,
        progress: f32,
        label: String,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let reduce_motion = cx.reduce_motion();
        let bar_selector: &'static str = if reduce_motion {
            "hold-delete-bar-flat"
        } else {
            "hold-delete-bar-wave"
        };
        let cells = hold_cells(progress, reduce_motion);
        let mut lit = [false; HOLD_COLS * HOLD_ROWS];
        for cell in cells {
            if let Some(slot) = cell
                .row
                .checked_mul(HOLD_COLS)
                .and_then(|row| row.checked_add(cell.col))
                && let Some(slot) = lit.get_mut(slot)
            {
                *slot = true;
            }
        }
        let bar = canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                let scale = f32::from(bounds.size.width) / HOLD_WIDTH;
                let square = 4.0 * scale;
                for row in 0..HOLD_ROWS {
                    for col in 0..HOLD_COLS {
                        if col % 5 == 4 {
                            continue;
                        }
                        let logical_x = col as f32 * 5.0 + 1.0;
                        let logical_y = row as f32 * 5.0 + 1.0;
                        if !cell_inside_rounded_bar(logical_x, logical_y, 4.0) {
                            continue;
                        }
                        let origin =
                            bounds.origin + point(px(logical_x * scale), px(logical_y * scale));
                        let rect = Bounds::new(origin, size(px(square), px(square)));
                        let color = if lit[row * HOLD_COLS + col] {
                            colors::DANGER_HOLD.to_hsla()
                        } else {
                            colors::HOLD_BAR_TRACK.to_hsla()
                        };
                        window.paint_quad(fill(rect, color));
                    }
                }
            },
        )
        .size_full();

        div()
            .id("hold-delete-button")
            .debug_selector(|| "hold-delete-button".into())
            .track_focus(&self.focus)
            .keyboard_control()
            .relative()
            .flex_none()
            .w(unit(HOLD_WIDTH))
            .h(unit(HOLD_BUTTON_HEIGHT))
            .rounded(unit(HOLD_BUTTON_RADIUS))
            .bg(colors::BG_SELECTED.to_hsla())
            .overflow_hidden()
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|dialog, _, window, cx| {
                    dialog.press(HoldInput::Mouse, window, cx);
                    window.focus(&dialog.focus, cx);
                    cx.stop_propagation();
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|dialog, _, window, cx| {
                    dialog.release_input(HoldInput::Mouse, window, cx);
                    cx.stop_propagation();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|dialog, _, window, cx| {
                    dialog.release_input(HoldInput::Mouse, window, cx);
                }),
            )
            .on_hover(cx.listener(|dialog, hovered: &bool, window, cx| {
                if !*hovered {
                    dialog.release_input(HoldInput::Mouse, window, cx);
                }
            }))
            .on_key_down(cx.listener(|dialog, event: &KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "space" | "enter" if !event.is_held => {
                        window.prevent_default();
                        cx.stop_propagation();
                        dialog.press(HoldInput::Key, window, cx);
                    }
                    "escape" => {
                        cx.stop_propagation();
                        dialog.escape(window, cx);
                    }
                    _ => {}
                }
            }))
            .on_key_up(cx.listener(|dialog, event: &KeyUpEvent, window, cx| {
                if matches!(event.keystroke.key.as_str(), "space" | "enter") {
                    cx.stop_propagation();
                    dialog.release_input(HoldInput::Key, window, cx);
                }
            }))
            .child(
                div()
                    .debug_selector(move || bar_selector.into())
                    .absolute()
                    .inset_0()
                    .child(bar)
                    .child(
                        div()
                            .debug_selector(|| "hold-delete-label".into())
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(unit(15.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(colors::TEXT.to_hsla())
                            .child(label),
                    ),
            )
    }
}

impl Render for HoldDeleteDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::ui::count_render!(crate::ui::redraw_budget::View::HoldDelete);
        self.ensure_observers(window, cx);
        if !self.initial_focus_done {
            self.initial_focus_done = true;
            self.previous_focus = window.focused(cx);
            window.focus(&self.focus, cx);
        }
        let now = cx.background_executor().now();
        self.advance_to(now, window, cx);
        if self.state.is_closed() {
            return div().into_any_element();
        }
        let frozen = self.frozen;

        let (progress, complete, label) = match frozen {
            Some((progress, complete)) => (progress, complete, hold_label(progress, complete)),
            None => (
                self.state.progress(),
                self.state.is_complete(),
                self.state.label(),
            ),
        };
        let animate = frozen.is_none()
            && (self.state.is_active() || (self.state.is_complete() && !self.state.is_closed()));
        if animate && window.is_visible() {
            crate::ui::next_motion_frame(window);
        }

        let hold_button = self.hold_button(progress, label, cx);

        let header = div()
            .w_full()
            .flex()
            .gap(unit(HEADER_GAP))
            .child(
                div()
                    .debug_selector(|| "hold-delete-icon".into())
                    .size(unit(ICON_TILE))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(unit(ICON_TILE_RADIUS))
                    .bg(colors::DANGER_BG.to_hsla())
                    .border_1()
                    .border_color(colors::DANGER_BORDER.to_hsla())
                    .child(icon(IconName::Trash, colors::DANGER).size(unit(ICON_SIZE))),
            )
            .child(
                div()
                    .min_w(unit(0.0))
                    .flex_1()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .debug_selector(|| "hold-delete-title".into())
                            .text_size(unit(17.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(colors::TEXT.to_hsla())
                            .child(self.props.title.clone()),
                    )
                    .child(
                        div()
                            .debug_selector(|| "hold-delete-explanation".into())
                            .mt(unit(4.0))
                            .text_size(unit(13.0))
                            .line_height(relative(1.5))
                            .text_color(colors::TEXT_3.to_hsla())
                            .child(self.props.explanation.clone()),
                    ),
            );

        let item_row = div()
            .debug_selector(|| "hold-delete-item".into())
            .w_full()
            .h(unit(ITEM_ROW_HEIGHT))
            .mt(unit(ITEM_ROW_MARGIN_TOP))
            .px(unit(ITEM_ROW_PADDING_X))
            .flex()
            .items_center()
            .justify_between()
            .rounded(unit(ITEM_ROW_RADIUS))
            .border_1()
            .border_color(colors::BORDER_STRONG.to_hsla())
            .font_family(self.fonts.mono.clone())
            .font_features(crate::theme::mono_no_ligatures())
            .child(
                div()
                    .debug_selector(|| "hold-delete-name".into())
                    .min_w(unit(0.0))
                    .truncate()
                    .text_size(unit(13.0))
                    .text_color(colors::TEXT.to_hsla())
                    .child(self.props.item_name.clone()),
            )
            .child(
                div()
                    .debug_selector(|| "hold-delete-branch".into())
                    .flex_none()
                    .ml(unit(12.0))
                    .text_size(unit(11.5))
                    .text_color(colors::TEXT_3.to_hsla())
                    .child(self.props.branch.clone()),
            );

        let hint_text = if complete {
            String::new()
        } else {
            "Release to cancel".to_owned()
        };
        let hint = div()
            .debug_selector(|| "hold-delete-hint".into())
            .h(unit(HINT_HEIGHT))
            .mt(unit(HINT_MARGIN_TOP))
            .flex()
            .items_center()
            .justify_center()
            .text_size(unit(12.0))
            .text_color(colors::TEXT_3.to_hsla())
            .child(hint_text);

        let body = div()
            .debug_selector(|| "hold-delete-dialog".into())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .w_full()
            .flex()
            .flex_col()
            .child(header)
            .child(item_row)
            .child(div().mt(unit(HOLD_BUTTON_MARGIN_TOP)).child(hold_button))
            .child(hint);

        Dialog {
            id: "hold-delete",
            width: DIALOG_WIDTH,
            body,
            on_scrim: Some(Box::new(cx.listener(|dialog, _, window, cx| {
                dialog.dismiss(window, cx);
            }))),
        }
        .into_any_element()
    }
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::*;
    use crate::assets::FontFamilies;
    use crate::ui::test_frames::DrawnBounds as _;
    use gpui::TestBackgroundExecutorExt as _;
    use gpui::{
        AppContext as _, Bounds, Entity, KeyUpEvent, Modifiers, MouseButton, Pixels, PlatformInput,
        Render, Subscription, TestAppContext, VisualTestContext, div, px,
    };
    use std::cell::Cell;
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    struct Host {
        dialog: Entity<HoldDeleteDialog>,
        _closed: Subscription,
    }

    impl Render for Host {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().relative().size_full().child(self.dialog.clone())
        }
    }

    struct Fx {
        host: Entity<Host>,
        view: VisualTestContext,
        completed: Rc<Cell<usize>>,
        closed: Rc<Cell<usize>>,
    }

    impl Fx {
        fn open(app: &mut TestAppContext, reduce_motion: bool) -> Self {
            app.update(|cx| cx.set_reduce_motion(reduce_motion));
            let completed = Rc::new(Cell::new(0));
            let closed = Rc::new(Cell::new(0));
            let action_count = completed.clone();
            let closed_count = closed.clone();
            let (host, mut view) = app.add_window_view(|_, cx| {
                let fonts = FontFamilies {
                    ui: ".SystemUIFont".into(),
                    mono: ".SystemUIFont".into(),
                };
                let dialog = cx.new(|cx| {
                    HoldDeleteDialog::new(
                        HoldDeleteProps {
                            title: "Delete worktree".into(),
                            explanation:
                                "This removes zaino-wt-login and its 2 sessions. It can’t be undone."
                                    .into(),
                            item_name: "zaino-wt-login".into(),
                            branch: "feat/pkce-login".into(),
                        },
                        fonts,
                        move |_window, _cx| action_count.set(action_count.get() + 1),
                        cx,
                    )
                });
                let subscription =
                    cx.subscribe(&dialog, move |_host, _dialog, event: &HoldDeleteEvent, _cx| {
                        if matches!(event, HoldDeleteEvent::Closed) {
                            closed_count.set(closed_count.get() + 1);
                        }
                    });
                Host {
                    dialog,
                    _closed: subscription,
                }
            });
            let view = &mut view;
            Self {
                host,
                view: view.clone(),
                completed,
                closed,
            }
        }

        fn dialog(&self) -> Entity<HoldDeleteDialog> {
            self.host
                .read_with(&self.view, |host, _| host.dialog.clone())
        }

        fn progress(&mut self) -> f32 {
            self.dialog()
                .read_with(&self.view, |dialog, _| dialog.state.progress())
        }

        #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
        fn wait(&mut self, selector: &'static str) -> Bounds<Pixels> {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                self.view.run_until_parked_with_frame();
                if let Some(bounds) = self.view.drawn_bounds(selector) {
                    return bounds;
                }
                assert!(Instant::now() < deadline, "Missing {selector}");
                std::thread::yield_now();
            }
        }

        fn click_hold(&mut self) {
            let button = self.wait("hold-delete-button");
            self.view
                .simulate_mouse_down(button.center(), MouseButton::Left, Modifiers::default());
        }

        fn release_hold(&mut self) {
            let button = self.wait("hold-delete-button");
            self.view
                .simulate_mouse_up(button.center(), MouseButton::Left, Modifiers::default());
        }

        fn advance(&mut self, millis: u64) {
            self.view
                .background_executor()
                .advance_clock(Duration::from_millis(millis));
            self.view.update(|window, _| crate::ui::full_redraw(window));
            self.view.run_until_parked_with_frame();
        }

        fn drain_frame(&mut self) -> usize {
            let count = self.view.update(gpui::Window::run_next_frame_callbacks);
            self.view.run_until_parked_with_frame();
            count
        }

        #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
        fn settle_frames(&mut self) {
            let deadline = Instant::now() + Duration::from_secs(1);
            loop {
                if self.drain_frame() == 0 {
                    return;
                }
                assert!(Instant::now() < deadline, "frames stayed active");
            }
        }

        // A keystroke also releases its key. A hold needs the key down alone.
        fn press_key(&mut self, key: &'static str) {
            let Ok(keystroke) = gpui::Keystroke::parse(key) else {
                return;
            };
            self.view.simulate_event(gpui::KeyDownEvent {
                keystroke,
                is_held: false,
                prefer_character_input: false,
            });
        }

        fn release_key(&mut self, key: &'static str) {
            let Ok(keystroke) = gpui::Keystroke::parse(key) else {
                return;
            };
            self.view.update(|window, cx| {
                window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx);
            });
            self.view.run_until_parked_with_frame();
        }

        fn activate(&mut self) {
            self.view.update(|window, _| window.activate_window());
            self.view.run_until_parked_with_frame();
        }
    }

    #[gpui::test]
    fn hold_delete_release_shortly_before_end_drains_and_action_runs_once_on_completion(
        app: &mut TestAppContext,
    ) {
        let mut f = Fx::open(app, false);
        f.activate();
        let dialog = f.wait("hold-delete-dialog");
        assert_eq!(dialog.size.width, px(460.0));
        let button = f.wait("hold-delete-button");
        assert_eq!(
            (button.size.width, button.size.height),
            (px(406.0), px(60.0))
        );
        f.advance(220);
        f.settle_frames();

        f.click_hold();
        f.advance(1550);
        assert_eq!(f.completed.get(), 0);
        assert!(f.progress() > 0.95);
        f.release_hold();
        f.advance(400);
        assert_eq!(f.completed.get(), 0);
        assert!(f.progress().abs() <= f32::EPSILON);
        f.settle_frames();
        assert_eq!(f.drain_frame(), 0, "a drained hold requests no frames");

        f.click_hold();
        f.advance(1599);
        assert_eq!(f.completed.get(), 0);
        f.advance(1);
        assert!(f.drain_frame() > 0);
        assert_eq!(f.completed.get(), 1);
        f.release_hold();
        f.click_hold();
        f.advance(200);
        assert_eq!(f.completed.get(), 1, "the action runs once");

        f.advance(699);
        f.drain_frame();
        assert_eq!(f.closed.get(), 0);
        assert!(f.view.drawn_bounds("hold-delete-dialog").is_some());
        f.advance(1);
        assert!(f.view.drawn_bounds("hold-delete-dialog").is_none());
        f.drain_frame();
        assert_eq!(f.closed.get(), 1);
        f.settle_frames();
        assert_eq!(f.drain_frame(), 0, "a closed dialog requests no frames");
    }

    #[gpui::test]
    fn hold_delete_cancels_when_button_loses_focus(app: &mut TestAppContext) {
        let mut f = Fx::open(app, false);
        f.activate();
        f.wait("hold-delete-dialog");
        f.press_key("space");
        f.advance(800);
        assert!(f.progress() > 0.0);
        let other = f.view.update(|window, cx| {
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            focus
        });
        // The next frame tells the dialog that it lost focus.
        f.view.run_until_parked_with_frame();
        f.advance(1000);
        f.view.update(|window, _| assert!(other.is_focused(window)));
        f.drain_frame();
        assert_eq!(f.completed.get(), 0);
        assert!(f.progress().abs() <= f32::EPSILON);
    }

    #[gpui::test]
    fn hold_delete_supports_keyboard_and_treats_escape_and_focus_loss_as_release(
        app: &mut TestAppContext,
    ) {
        let mut f = Fx::open(app, false);
        f.activate();
        f.wait("hold-delete-dialog");
        f.advance(220);
        f.settle_frames();
        let focus = f
            .dialog()
            .read_with(&f.view, |dialog, _| dialog.focus.clone());
        f.view
            .update(|window, _| assert!(focus.is_focused(window), "hold button takes focus"));

        f.press_key("space");
        f.advance(800);
        assert!(f.progress() > 0.49 && f.progress() < 0.51);
        f.release_key("space");
        f.advance(400);
        assert!(f.progress().abs() <= f32::EPSILON);
        assert_eq!(f.completed.get(), 0);

        f.press_key("enter");
        f.advance(800);
        assert!(f.progress() > 0.49 && f.progress() < 0.51);
        f.press_key("escape");
        f.advance(400);
        assert!(f.progress().abs() <= f32::EPSILON);
        assert_eq!(f.completed.get(), 0);

        f.click_hold();
        f.advance(800);
        assert!(f.progress() > 0.49 && f.progress() < 0.51);
        f.view.deactivate_window();
        f.advance(400);
        assert!(f.progress().abs() <= f32::EPSILON);
        assert_eq!(f.completed.get(), 0);
        assert!(
            f.view.drawn_bounds("hold-delete-dialog").is_some(),
            "release keeps the dialog open"
        );
    }

    #[gpui::test]
    fn hold_delete_honors_reduce_motion_without_changing_the_hold_time(app: &mut TestAppContext) {
        let mut f = Fx::open(app, true);
        f.activate();
        f.wait("hold-delete-dialog");
        assert_eq!(
            f.drain_frame(),
            0,
            "Reduce motion jumps the dialog entrance to its end"
        );

        f.click_hold();
        f.wait("hold-delete-bar-flat");
        assert!(f.view.drawn_bounds("hold-delete-bar-wave").is_none());
        f.advance(1599);
        assert_eq!(f.completed.get(), 0);
        f.advance(1);
        assert!(f.drain_frame() > 0);
        assert_eq!(f.completed.get(), 1);
        f.release_hold();

        f.advance(899);
        f.drain_frame();
        assert_eq!(f.closed.get(), 0);
        f.advance(1);
        f.drain_frame();
        assert_eq!(f.closed.get(), 1);
        f.settle_frames();
        assert_eq!(f.drain_frame(), 0, "a closed dialog requests no frames");
    }

    #[gpui::test]
    fn hold_delete_fits_window_sizes_and_scales_with_rem(app: &mut TestAppContext) {
        let mut f = Fx::open(app, true);
        f.activate();
        for (width, height, base) in [
            (1280.0, 800.0, 16.0),
            (1024.0, 700.0, 16.0),
            (1920.0, 1080.0, 16.0),
            (1280.0, 800.0, 24.0),
        ] {
            f.view.simulate_resize(gpui::size(px(width), px(height)));
            f.view.update(|window, _| {
                window.set_rem_size(px(base));
                crate::ui::full_redraw(window);
            });
            f.view.run_until_parked_with_frame();
            let dialog = f.wait("hold-delete-dialog");
            let button = f.wait("hold-delete-button");
            let item = f.wait("hold-delete-item");
            assert_eq!(dialog.size.width, px(460.0 * base / 16.0));
            assert_eq!(button.size.width, px(406.0 * base / 16.0));
            assert_eq!(button.size.height, px(60.0 * base / 16.0));
            assert_eq!(item.size.height, px(52.0 * base / 16.0));
            assert!(
                dialog.left() >= px(0.0)
                    && dialog.top() >= px(0.0)
                    && dialog.right() <= px(width)
                    && dialog.bottom() <= px(height),
                "dialog fits {width}x{height}"
            );
            assert!(button.right() <= dialog.right());
            assert!(button.left() >= dialog.left());
        }
    }
}
