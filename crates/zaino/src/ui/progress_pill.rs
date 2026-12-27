//! Session Progress pill in the composer context row (`DESIGN.md` §16.1, §16.3, §16.7).

use std::time::Instant;

use gpui::{
    AnyElement, Div, InteractiveElement as _, IntoElement as _, Length, ParentElement as _,
    Stateful, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use zaino_protocol::StepStatus;

use crate::assets::FontFamilies;
use crate::model::progress::{
    PlanSegments, ProgressView, SPEC_TITLE_FLEX_SHRINK, STALE_DOT_SIZE, STEP_TEXT_FLEX_SHRINK,
    SessionProgressView, SessionStateView, StepTextFade, StepView, TICKET_TITLE_FLEX_SHRINK,
    TicketPartView,
};
use crate::motion::{SegmentColorState, step_status_color};
use crate::theme::{colors, unit};
use crate::ui::relative_clock::TicketTime;

/// Segment width in the pill (`DESIGN.md` §16.3).
const SEGMENT_WIDTH: f32 = 6.0;
/// Segment height in the pill (`DESIGN.md` §16.3).
const SEGMENT_HEIGHT: f32 = 4.0;
/// Gap between segments in the pill (`DESIGN.md` §16.3).
const SEGMENT_GAP: f32 = 2.0;
/// Width of the single bar that replaces more than 12 segments: 12 * 6 + 11 * 2.
const BAR_WIDTH: f32 = 94.0;

/// Crossfade and segment colour transition state for the open Session's pill.
#[derive(Debug, Default)]
pub(crate) struct ProgressPillState {
    session: Option<String>,
    fade: Option<StepTextFade>,
    segments: SegmentColorState,
}

impl ProgressPillState {
    /// Updates the pill animation for `session_id` at `now`.
    pub(crate) fn prepare(
        &mut self,
        session_id: &str,
        view: &ProgressView,
        animate: bool,
        now: Instant,
    ) {
        if self.session.as_deref() != Some(session_id) || self.fade.is_none() {
            self.session = Some(session_id.to_owned());
            self.fade = Some(StepTextFade::new(!animate));
            self.segments.clear();
        } else if let Some(fade) = self.fade.as_mut() {
            fade.set_reduce_motion(!animate);
        }
        if let Some(fade) = self.fade.as_mut() {
            fade.update(view.step_text(), now);
        }
        match view {
            ProgressView::Step(step) => match &step.segments {
                PlanSegments::Segmented(statuses) => {
                    self.segments.prepare(session_id, statuses, animate, now);
                }
                PlanSegments::Bar { .. } => self.segments.clear(),
            },
            ProgressView::State(_) => self.segments.clear(),
        }
    }

    fn active_at(&self, now: Instant) -> bool {
        self.fade.as_ref().is_some_and(|fade| fade.active_at(now)) || self.segments.active_at(now)
    }

    fn segment_color(&self, index: usize, status: StepStatus, now: Instant) -> gpui::Rgba {
        self.segments.color_at(index, status, now)
    }

    fn phase_at(&self, now: Instant) -> f32 {
        self.fade.as_ref().map_or(1.0, |fade| fade.phase_at(now))
    }

    fn shown(&self) -> Option<&str> {
        self.fade.as_ref().and_then(StepTextFade::shown)
    }

    fn previous(&self) -> Option<&str> {
        self.fade.as_ref().and_then(StepTextFade::previous)
    }
}

/// Renders the Session Progress pill for the composer context row.
pub(crate) fn render_progress_pill(
    progress: &SessionProgressView,
    state: &ProgressPillState,
    time: &TicketTime,
    fonts: &FontFamilies,
    now: Instant,
    window: &Window,
) -> Stateful<Div> {
    let mut pill = crate::ui::components::context_chip("session-progress-pill")
        .debug_selector(|| "session-progress-pill".into())
        .flex_1()
        .min_w(unit(0.0));
    pill = pill.children(render_ticket_part(&progress.ticket, fonts, time));
    match &progress.step {
        ProgressView::Step(step) => {
            if state.active_at(now) && window.is_visible() {
                crate::ui::next_motion_frame(window);
            }
            let position_selector =
                format!("session-progress-position-{}-{}", step.position, step.count);
            pill = pill
                .child(render_segments(step, state, now))
                .child(
                    div()
                        .debug_selector(move || position_selector.clone())
                        .flex_shrink_0()
                        .font_family(fonts.mono.clone())
                        .font_features(crate::theme::mono_tabular_features())
                        .text_size(unit(11.0))
                        .text_color(colors::TEXT_MUTED.to_hsla())
                        .child(format!("{}/{}", step.position, step.count)),
                )
                .child(render_step_text(step, state, now));
        }
        ProgressView::State(session_state) => {
            pill = pill
                .child(
                    div()
                        .size(unit(6.0))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(session_state.color.to_hsla()),
                )
                .child(render_state_label(*session_state));
        }
    }
    pill
}

fn render_ticket_part(
    ticket: &TicketPartView,
    fonts: &FontFamilies,
    time: &TicketTime,
) -> Vec<AnyElement> {
    match ticket {
        TicketPartView::SessionTitle(title) => {
            let selector = format!("session-progress-ticket-title-{title}");
            vec![
                div()
                    .debug_selector(move || selector.clone())
                    .flex_basis(Length::Auto)
                    .flex_shrink(TICKET_TITLE_FLEX_SHRINK)
                    .min_w(px(0.0))
                    .truncate()
                    .text_color(colors::TEXT_2.to_hsla())
                    .child(title.clone())
                    .into_any_element(),
            ]
        }
        TicketPartView::NumberOnly {
            number,
            stale,
            stale_tooltip,
        } => {
            let mut part = vec![ticket_number(*number, fonts).into_any_element()];
            if *stale {
                part.push(stale_dot(stale_tooltip.as_deref(), time).into_any_element());
            }
            part
        }
        TicketPartView::Unavailable { number } => vec![
            ticket_number(*number, fonts).into_any_element(),
            div()
                .flex_shrink_0()
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child("·")
                .into_any_element(),
            div()
                .debug_selector(|| "session-progress-ticket-unavailable".into())
                .flex_shrink_0()
                .whitespace_nowrap()
                .text_color(colors::DANGER.to_hsla())
                .child("Ticket unavailable")
                .into_any_element(),
        ],
        TicketPartView::Bound {
            spec_title,
            number,
            title,
            counts,
            closed,
            stale,
            stale_tooltip,
        } => {
            let mut part = Vec::new();
            if let Some(spec_title) = spec_title {
                let selector = format!("session-progress-ticket-spec-{spec_title}");
                part.push(
                    div()
                        .debug_selector(move || selector.clone())
                        .flex_basis(Length::Auto)
                        .flex_shrink(SPEC_TITLE_FLEX_SHRINK)
                        .min_w(px(0.0))
                        .truncate()
                        .text_color(colors::TEXT_2.to_hsla())
                        .child(spec_title.clone())
                        .into_any_element(),
                );
                part.push(
                    div()
                        .flex_shrink_0()
                        .text_color(colors::TEXT_MUTED.to_hsla())
                        .child("›")
                        .into_any_element(),
                );
            }
            part.push(ticket_number(*number, fonts).into_any_element());
            if *stale {
                part.push(stale_dot(stale_tooltip.as_deref(), time).into_any_element());
            }
            let title_selector = format!("session-progress-ticket-title-{title}");
            part.push(
                div()
                    .debug_selector(move || title_selector.clone())
                    .flex_basis(Length::Auto)
                    .flex_shrink(TICKET_TITLE_FLEX_SHRINK)
                    .min_w(px(0.0))
                    .truncate()
                    .text_color(colors::TEXT_2.to_hsla())
                    .child(title.clone())
                    .into_any_element(),
            );
            if let Some(counts) = counts {
                let selector = format!(
                    "session-progress-ticket-counts-{}-{}",
                    counts.closed, counts.total
                );
                part.push(
                    div()
                        .debug_selector(move || selector.clone())
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .child(format!("· {}/{} done", counts.closed, counts.total))
                        .into_any_element(),
                );
            }
            if *closed {
                part.push(
                    div()
                        .debug_selector(|| "session-progress-ticket-closed".into())
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .text_size(unit(11.0))
                        .text_color(colors::TEXT_MUTED.to_hsla())
                        .child("· closed")
                        .into_any_element(),
                );
            }
            part
        }
    }
}

fn ticket_number(number: u64, fonts: &FontFamilies) -> Div {
    let selector = format!("session-progress-ticket-number-{number}");
    div()
        .debug_selector(move || selector.clone())
        .flex_shrink_0()
        .font_family(fonts.mono.clone())
        .font_features(crate::theme::mono_tabular_features())
        .text_size(unit(11.0))
        .text_color(colors::TEXT_MUTED.to_hsla())
        .child(format!("#{number}"))
}

fn stale_dot(tooltip: Option<&str>, time: &TicketTime) -> gpui::Stateful<Div> {
    let mut dot = div()
        .id("session-progress-ticket-stale")
        .debug_selector(|| "session-progress-ticket-stale".into())
        .size(unit(STALE_DOT_SIZE))
        .flex_shrink_0()
        .rounded_full()
        .bg(colors::WARNING.to_hsla());
    if let Some(tooltip) = tooltip {
        dot = dot.tooltip(time.tooltip(tooltip));
    }
    dot
}

fn render_segments(step: &StepView, state: &ProgressPillState, now: Instant) -> Div {
    match &step.segments {
        PlanSegments::Segmented(statuses) => div()
            .flex()
            .items_center()
            .gap(unit(SEGMENT_GAP))
            .flex_shrink_0()
            .children(statuses.iter().enumerate().map(|(index, status)| {
                let selector = format!("session-progress-segment-{index}-{}", status_name(*status));
                div()
                    .debug_selector(move || selector.clone())
                    .w(unit(SEGMENT_WIDTH))
                    .h(unit(SEGMENT_HEIGHT))
                    .rounded(unit(2.0))
                    .bg(state.segment_color(index, *status, now))
            })),
        PlanSegments::Bar { done, total } => {
            let mut bar = div()
                .debug_selector(|| "session-progress-bar".into())
                .flex()
                .flex_shrink_0()
                .w(unit(BAR_WIDTH))
                .h(unit(SEGMENT_HEIGHT))
                .rounded(unit(2.0))
                .overflow_hidden()
                .bg(colors::TRACK.to_hsla());
            if *total > 0 {
                let (done_fraction, current_fraction) = bar_fractions(*done, *total);
                if done_fraction > 0.0 {
                    bar = bar.child(
                        div()
                            .h_full()
                            .w(gpui::relative(done_fraction))
                            .bg(step_status_color(StepStatus::Done).to_hsla()),
                    );
                }
                if current_fraction > 0.0 {
                    bar = bar.child(
                        div()
                            .h_full()
                            .w(gpui::relative(current_fraction))
                            .bg(step_status_color(StepStatus::Current).to_hsla()),
                    );
                }
            }
            bar
        }
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "plan entry counts are small enough for the bar fractions"
)]
fn bar_fractions(done: usize, total: usize) -> (f32, f32) {
    let done_fraction = done as f32 / total as f32;
    let current_fraction = if done < total {
        1.0 / total as f32
    } else {
        0.0
    };
    (done_fraction, current_fraction)
}

fn render_step_text(step: &StepView, state: &ProgressPillState, now: Instant) -> Div {
    let phase = state.phase_at(now);
    let shown = state.shown().unwrap_or(step.text.as_str());
    let selector = format!("session-progress-step-{shown}");
    let mut container = div()
        .relative()
        .flex_basis(Length::Auto)
        .flex_grow(1.0)
        .flex_shrink(STEP_TEXT_FLEX_SHRINK)
        .min_w(px(0.0))
        .h(unit(16.0))
        .overflow_hidden()
        .text_size(unit(12.0))
        .text_color(colors::TEXT_2.to_hsla())
        .child(
            div()
                .debug_selector(move || selector.clone())
                .truncate()
                .opacity(phase)
                .child(shown.to_owned()),
        );
    if phase < 1.0
        && let Some(previous) = state.previous()
    {
        let selector = format!("session-progress-previous-{previous}");
        container = container.child(
            div()
                .debug_selector(move || selector.clone())
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .truncate()
                .opacity(1.0 - phase)
                .child(previous.to_owned()),
        );
    }
    container
}

fn render_state_label(state: SessionStateView) -> Div {
    let selector = format!("session-progress-state-{}", state.label);
    div()
        .debug_selector(move || selector.clone())
        .flex_basis(Length::Auto)
        .flex_grow(1.0)
        .flex_shrink(STEP_TEXT_FLEX_SHRINK)
        .min_w(px(0.0))
        .truncate()
        .child(state.label)
}

fn status_name(status: StepStatus) -> &'static str {
    match status {
        StepStatus::Done => "done",
        StepStatus::Current => "current",
        StepStatus::Rest => "rest",
    }
}
