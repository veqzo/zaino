//! Sidebar Sync row animation and tooltip (`DESIGN.md` §5.3, §15.3).

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Animation, AnimationExt as _, AnyView, AppContext as _, Context, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled as _, Subscription, Window, div,
};

use crate::motion::pulse::{DOT_DIAMETER, PULSE_PERIOD, pulse_frame};
use crate::theme::{ColorToken, colors, unit};

/// Isolated pulse-ring entity rendered behind a status dot (`DESIGN.md` §5.3).
pub(crate) struct PulseRing {
    debug_id: SharedString,
    active: bool,
    color: Hsla,
    observers: Option<Vec<Subscription>>,
}

impl PulseRing {
    /// Creates an idle pulse entity with a stable debug selector for its ring.
    pub fn new(debug_id: impl Into<SharedString>, color: ColorToken) -> Self {
        Self {
            debug_id: debug_id.into(),
            active: false,
            color: color.to_hsla(),
            observers: None,
        }
    }

    /// Shows or hides the pulse ring and updates the dot colour.
    pub fn configure(&mut self, active: bool, color: ColorToken, cx: &mut Context<Self>) {
        let color = color.to_hsla();
        if self.active != active || self.color != color {
            self.active = active;
            self.color = color;
            cx.notify();
        }
    }

    fn ensure_observers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.observers.is_some() {
            return;
        }
        let visibility = cx.observe_window_visibility(window, |_, _, _, cx| cx.notify());
        self.observers = Some(vec![visibility]);
    }
}

impl Render for PulseRing {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::ui::count_render!(crate::ui::redraw_budget::View::PulseRing);
        self.ensure_observers(window, cx);
        let dot = div().size(unit(DOT_DIAMETER)).rounded_full().bg(self.color);

        if !self.active || cx.reduce_motion() || !window.is_visible() {
            return dot.into_any_element();
        }

        let selector = self.debug_id.to_string();
        let animation_id = SharedString::from(format!("{}-ring", self.debug_id));
        let color = self.color;
        #[expect(
            clippy::disallowed_methods,
            reason = "the ring pulses while a Session runs. Only its own view renders, and Reduce motion or a hidden window stops it"
        )]
        let pulse = Animation::new(PULSE_PERIOD).repeat();
        div()
            .relative()
            .size(unit(DOT_DIAMETER))
            .child(dot)
            .child(
                div()
                    .debug_selector(move || selector.clone())
                    .absolute()
                    .top(unit(0.0))
                    .left(unit(0.0))
                    .size(unit(DOT_DIAMETER))
                    .rounded_full()
                    .border_1()
                    .border_color(color)
                    .with_animation(animation_id, pulse, move |el, phase| {
                        el.when_some(pulse_frame(phase), |el, frame| {
                            el.top(unit((DOT_DIAMETER - frame.diameter) / 2.0))
                                .left(unit((DOT_DIAMETER - frame.diameter) / 2.0))
                                .size(unit(frame.diameter))
                                .border_color(color.opacity(frame.opacity))
                        })
                    }),
            )
            .into_any_element()
    }
}

/// Tooltip view used for the git error on the "Remote not reachable" Sync row.
pub(crate) struct SyncTooltip {
    text: SharedString,
}

impl SyncTooltip {
    /// Creates a tooltip with the given text.
    pub fn new(text: impl Into<SharedString>) -> Self {
        Self { text: text.into() }
    }
}

impl Render for SyncTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let selector = format!("sync-tooltip-{}", self.text);
        div()
            .debug_selector(move || selector)
            .max_w(unit(320.0))
            .px(unit(10.0))
            .py(unit(6.0))
            .rounded(unit(7.0))
            .border_1()
            .border_color(colors::BORDER_POPOVER.to_hsla())
            .bg(colors::BG_POPOVER.to_hsla())
            .text_size(unit(11.0))
            .text_color(colors::TEXT_2.to_hsla())
            .child(self.text.clone())
    }
}

/// Builds the tooltip view for a Sync row.
pub(crate) fn sync_tooltip(
    reason: SharedString,
) -> impl Fn(&mut Window, &mut gpui::App) -> AnyView {
    move |_window, cx| cx.new(|_| SyncTooltip::new(reason.clone())).into()
}
