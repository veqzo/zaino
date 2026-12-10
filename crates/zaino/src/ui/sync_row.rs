//! Sidebar Sync row animation and tooltip (`DESIGN.md` §5.3, §15.3).

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Animation, AnimationExt as _, AnyView, AppContext as _, Context, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Window, div, px,
};

use crate::motion::pulse::{DOT_DIAMETER, PULSE_PERIOD, pulse_frame};
use crate::theme::colors;

/// Isolated pulse-ring entity rendered behind the Sync row status dot.
pub(crate) struct SyncPulseRing {
    syncing: bool,
}

impl SyncPulseRing {
    /// Creates an idle pulse entity.
    pub fn new() -> Self {
        Self { syncing: false }
    }

    /// Shows or hides the pulse ring.
    pub fn configure(&mut self, syncing: bool, cx: &mut Context<Self>) {
        if self.syncing != syncing {
            self.syncing = syncing;
            cx.notify();
        }
    }
}

impl Default for SyncPulseRing {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for SyncPulseRing {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dot = div()
            .size(px(DOT_DIAMETER))
            .rounded_full()
            .bg(colors::SUCCESS.to_hsla());

        if !self.syncing || cx.reduce_motion() {
            return dot.into_any_element();
        }

        div()
            .relative()
            .size(px(DOT_DIAMETER))
            .child(dot)
            .child(
                div()
                    .absolute()
                    .size(px(DOT_DIAMETER))
                    .rounded_full()
                    .border(px(1.0))
                    .border_color(colors::SUCCESS.to_hsla())
                    .with_animation(
                        "sync-pulse-ring",
                        Animation::new(PULSE_PERIOD).repeat(),
                        |el, phase| {
                            el.when_some(pulse_frame(phase), |el, frame| {
                                el.top(px((DOT_DIAMETER - frame.diameter) / 2.0))
                                    .left(px((DOT_DIAMETER - frame.diameter) / 2.0))
                                    .size(px(frame.diameter))
                                    .border_color(colors::SUCCESS.to_hsla().opacity(frame.opacity))
                            })
                        },
                    ),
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
        div()
            .max_w(px(320.0))
            .px(px(10.0))
            .py(px(6.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(colors::BORDER_POPOVER.to_hsla())
            .bg(colors::BG_POPOVER.to_hsla())
            .text_size(px(11.0))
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
