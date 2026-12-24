//! The caret of the focused text field.
//!
//! The caret is a view of its own at the window root, outside the cached Client
//! content, so a blink renders no other view. The field reports where the caret
//! belongs while it paints. A timer toggles it only while that field has the
//! focus and the window is active and visible.

use std::{collections::HashMap, time::Duration};

use gpui::{
    App, AppContext as _, Bounds, ContentMask, Context, Deferred, Entity, Global, IntoElement,
    Pixels, Render, Styled as _, Subscription, Task, WeakFocusHandle, Window, WindowId, canvas,
    deferred, fill,
};

use crate::theme::colors;

/// The visible and hidden parts of one blink.
const LIT: Duration = Duration::from_millis(600);
const DARK: Duration = Duration::from_millis(400);

/// Above the palette, so that the caret of its field stays visible.
const PRIORITY: usize = 2;

#[derive(Default)]
struct Carets(HashMap<WindowId, Entity<Caret>>);

impl Global for Carets {}

struct Place {
    focus: WeakFocusHandle,
    bounds: Bounds<Pixels>,
    clip: Bounds<Pixels>,
}

pub(super) struct Caret {
    place: Option<Place>,
    lit: bool,
    timer: Option<Task<()>>,
    /// The next render comes from the timer.
    blinked: bool,
    _activation: Subscription,
    _visibility: Subscription,
}

impl Caret {
    pub(super) fn of(window: &mut Window, cx: &mut App) -> Entity<Self> {
        let id = window.window_handle().window_id();
        if let Some(caret) = cx.default_global::<Carets>().0.get(&id) {
            return caret.clone();
        }
        let caret = cx.new(|cx| Self {
            place: None,
            lit: true,
            timer: None,
            blinked: false,
            _activation: cx.observe_window_activation(window, |caret: &mut Self, window, cx| {
                caret.sync(window, cx);
            }),
            _visibility: cx.observe_window_visibility(window, |caret, _, window, cx| {
                caret.sync(window, cx);
                cx.notify();
            }),
        });
        cx.default_global::<Carets>().0.insert(id, caret.clone());
        caret
    }

    /// Records where the focused field shows its caret. A selection has none.
    pub(super) fn place(
        &mut self,
        focus: WeakFocusHandle,
        bounds: Option<Bounds<Pixels>>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.place = bounds.map(|bounds| Place {
            focus,
            bounds,
            clip: window.content_mask().bounds,
        });
        self.sync(window, cx);
    }

    /// Forgets the caret of a field that lost the focus.
    pub(super) fn leave(&mut self, focus: &WeakFocusHandle) {
        if self
            .place
            .as_ref()
            .is_some_and(|place| place.focus == *focus)
        {
            self.place = None;
            self.timer = None;
        }
    }

    /// Shows the caret at once and starts a new blink, after input.
    pub(super) fn restart(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.timer = None;
        self.sync(window, cx);
        cx.notify();
    }

    fn blinks(&self, window: &Window, cx: &App) -> bool {
        !cx.reduce_motion()
            && window.is_window_active()
            && window.is_visible()
            && self
                .place
                .as_ref()
                .and_then(|place| place.focus.upgrade())
                .is_some_and(|focus| focus.is_focused(window))
    }

    /// Starts or stops the timer to match the field and the window.
    fn sync(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.blinks(window, cx) {
            self.timer = None;
            self.lit = true;
        } else if self.timer.is_none() {
            self.lit = true;
            let executor = cx.background_executor().clone();
            self.timer = Some(cx.spawn_in(window, async move |caret, cx| {
                let mut wait = LIT;
                loop {
                    executor.timer(wait).await;
                    let Ok(lit) = caret.update_in(cx, |caret, window, cx| {
                        caret.lit = !caret.lit;
                        caret.blinked = true;
                        cx.notify();
                        let lit = caret.lit;
                        caret.sync(window, cx);
                        lit
                    }) else {
                        return;
                    };
                    wait = if lit { LIT } else { DARK };
                }
            }));
        }
    }

    fn paint(&self, window: &mut Window) {
        let Some(place) = &self.place else { return };
        if self.lit
            && window.is_window_active()
            && place
                .focus
                .upgrade()
                .is_some_and(|focus| focus.is_focused(window))
        {
            window.with_content_mask(Some(ContentMask { bounds: place.clip }), |window| {
                window.paint_quad(fill(place.bounds, colors::TEXT.to_hsla()));
            });
        }
    }

    #[cfg(test)]
    pub(super) fn state(&self) -> (bool, bool) {
        (self.lit, self.timer.is_some())
    }
}

impl Render for Caret {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.blinked) {
            crate::ui::count_render!(crate::ui::redraw_budget::View::Field);
        }
        let caret = cx.entity();
        canvas(
            |_, _, _| (),
            move |_, (), window, cx| caret.read(cx).paint(window),
        )
        .absolute()
    }
}

/// The caret layer. The window root draws it after its content.
pub(crate) fn caret_layer(window: &mut Window, cx: &mut App) -> Deferred {
    deferred(Caret::of(window, cx)).with_priority(PRIORITY)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui::{
        Context, FocusHandle, InteractiveElement as _, IntoElement, ParentElement as _, Render,
        TestAppContext, TestBackgroundExecutorExt as _, VisualTestContext, Window,
        WindowVisibility, div,
    };

    use super::{Caret, caret_layer};

    struct Host {
        field: FocusHandle,
        other: FocusHandle,
    }

    impl Render for Host {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .child(super::super::text_field(
                    div().id("field").track_focus(&self.field),
                    "text",
                    "",
                    &self.field,
                    |_, _, _| {},
                ))
                .child(div().id("other").track_focus(&self.other))
                .child(caret_layer(window, cx))
        }
    }

    /// Whether the caret is visible, and whether its timer runs.
    fn caret(view: &mut VisualTestContext) -> (bool, bool) {
        view.update(|window, cx| Caret::of(window, cx).read(cx).state())
    }

    fn advance(view: &mut VisualTestContext, millis: u64) {
        view.background_executor()
            .advance_clock(Duration::from_millis(millis));
        view.run_until_parked_with_frame();
    }

    fn focused_field(app: &mut TestAppContext) -> (FocusHandle, VisualTestContext) {
        let (host, mut view) = app.add_window_view(|_, cx| Host {
            field: cx.focus_handle(),
            other: cx.focus_handle(),
        });
        let (field, other) = view.update(|window, cx| {
            window.activate_window();
            let host = host.read(cx);
            (host.field.clone(), host.other.clone())
        });
        view.update(|window, cx| window.focus(&field, cx));
        view.run_until_parked_with_frame();
        (other, view.clone())
    }

    #[gpui::test]
    fn the_caret_blinks_and_input_shows_it_at_once(app: &mut TestAppContext) {
        let (_, mut view) = focused_field(app);
        let view = &mut view;
        assert_eq!(caret(view), (true, true));
        advance(view, 599);
        assert_eq!(caret(view), (true, true));
        advance(view, 1);
        assert_eq!(caret(view), (false, true));
        advance(view, 400);
        assert_eq!(caret(view), (true, true));
        advance(view, 600);
        view.simulate_keystrokes("left");
        assert_eq!(caret(view), (true, true));
        advance(view, 599);
        assert_eq!(caret(view), (true, true), "input starts a new blink");
    }

    #[gpui::test]
    fn the_timer_needs_focus_an_active_window_and_no_selection(app: &mut TestAppContext) {
        let (other, mut view) = focused_field(app);
        let view = &mut view;

        view.deactivate_window();
        view.run_until_parked_with_frame();
        assert!(!caret(view).1, "an inactive window has no caret timer");
        view.update(|window, _| window.activate_window());
        view.run_until_parked_with_frame();
        assert!(caret(view).1);

        view.simulate_visibility_change(WindowVisibility::Hidden);
        view.run_until_parked_with_frame();
        assert!(!caret(view).1, "a hidden window has no caret timer");
        view.simulate_visibility_change(WindowVisibility::Visible);
        view.run_until_parked_with_frame();
        assert!(caret(view).1);

        view.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-a"
        } else {
            "ctrl-a"
        });
        view.run_until_parked_with_frame();
        assert!(!caret(view).1, "a selection has no caret");
        view.simulate_keystrokes("right");
        view.run_until_parked_with_frame();
        assert!(caret(view).1);

        view.update(|window, cx| window.focus(&other, cx));
        view.run_until_parked_with_frame();
        assert!(!caret(view).1, "a field without focus has no caret timer");
    }

    #[gpui::test]
    fn reduce_motion_keeps_a_steady_caret(app: &mut TestAppContext) {
        app.update(|cx| cx.set_reduce_motion(true));
        let (_, mut view) = focused_field(app);
        let view = &mut view;
        assert_eq!(caret(view), (true, false));
    }
}
