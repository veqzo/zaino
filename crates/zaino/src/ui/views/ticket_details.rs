//! Ticket details popover (`DESIGN.md` §16.3, §16.4, §11).

use std::time::Instant;

use gpui::{
    Context, Div, FontWeight, InteractiveElement as _, MouseButton, ParentElement as _, Pixels,
    Point, Stateful, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use zaino_protocol::StepStatus;

use crate::model::progress::{PlanDetailsView, PlanEntryView, TicketDetails, TicketDetailsView};
use crate::motion::SegmentColorState;
use crate::theme::{ColorToken, colors, layout};
use crate::ui::KeyboardControl as _;

/// Width of the Ticket details popover (`DESIGN.md` §16.4).
pub(crate) const TICKET_DETAILS_WIDTH: f32 = 320.0;

/// Space kept for the card padding, Ticket rows and actions above the step list.
pub(crate) const TICKET_DETAILS_CHROME_ESTIMATE: f32 = 240.0;

/// Minimum height of the scrollable step list.
pub(crate) const TICKET_DETAILS_MIN_LIST_HEIGHT: f32 = 96.0;

/// Height bounds for the Ticket details card and its scrollable step list.
#[derive(Clone, Copy)]
pub(crate) struct TicketDetailsSize {
    /// Maximum height of the whole card.
    pub(crate) max_height: Pixels,
    /// Maximum height of the step list inside the card.
    pub(crate) max_list_height: Pixels,
}

/// Where the Ticket details popover was opened from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TicketDetailsAnchor {
    /// The composer Session Progress pill.
    Pill,
    /// A click on the selected sidebar Session row.
    Sidebar,
}

struct OpenTicketDetails {
    first: gpui::FocusHandle,
    previous: Option<gpui::FocusHandle>,
    session_id: String,
    anchor: TicketDetailsAnchor,
    position: Point<Pixels>,
}

/// Open state of the Ticket details popover.
#[derive(Default)]
pub(crate) struct TicketDetailsState {
    open: Option<OpenTicketDetails>,
}

impl TicketDetailsState {
    /// Opens the popover for `session_id` at the click position.
    pub(crate) fn open(
        &mut self,
        session_id: &str,
        anchor: TicketDetailsAnchor,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut gpui::App,
    ) {
        let previous = window.focused(cx);
        let first = cx.focus_handle().tab_stop(true);
        window.focus(&first, cx);
        self.open = Some(OpenTicketDetails {
            first,
            previous,
            session_id: session_id.to_owned(),
            anchor,
            position,
        });
    }

    pub(crate) fn dismiss(&mut self, window: &mut Window, cx: &mut gpui::App) {
        if let Some(previous) = self.open.take().and_then(|open| open.previous) {
            window.focus(&previous, cx);
        }
    }

    /// Closes the popover.
    pub(crate) fn close(&mut self) {
        self.open = None;
    }

    /// Returns `true` while the popover is open.
    pub(crate) fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// Returns the target Session, anchor and click position.
    pub(crate) fn target(
        &self,
    ) -> Option<(&gpui::FocusHandle, &str, TicketDetailsAnchor, Point<Pixels>)> {
        self.open.as_ref().map(|open| {
            (
                &open.first,
                open.session_id.as_str(),
                open.anchor,
                open.position,
            )
        })
    }
}

fn plan_section(
    plan: &PlanDetailsView,
    max_list_height: Pixels,
    segments: &SegmentColorState,
    now: Instant,
) -> Div {
    let position_selector = format!(
        "ticket-details-plan-position-{}-{}",
        plan.position, plan.count
    );
    let mut bar = div()
        .debug_selector(|| "ticket-details-plan-bar".into())
        .flex()
        .gap(crate::theme::unit(3.0))
        .w_full();
    for (index, entry) in plan.entries.iter().enumerate() {
        let selector = format!(
            "ticket-details-plan-segment-{index}-{}",
            status_name(entry.status)
        );
        bar = bar.child(
            div()
                .debug_selector(move || selector.clone())
                .h(crate::theme::unit(5.0))
                .flex_1()
                .rounded(crate::theme::unit(3.0))
                .bg(segments.color_at(index, entry.status, now)),
        );
    }

    let mut steps = div()
        .id("ticket-details-plan-steps")
        .debug_selector(|| "ticket-details-plan-steps".into())
        .max_h(max_list_height)
        .overflow_y_scroll()
        .flex()
        .flex_col();
    for (index, entry) in plan.entries.iter().enumerate() {
        steps = steps.child(plan_step_row(index, entry));
    }

    div()
        .debug_selector(|| "ticket-details-plan".into())
        .flex()
        .flex_col()
        .gap(crate::theme::unit(8.0))
        .child(
            div()
                .debug_selector(move || position_selector.clone())
                .text_size(crate::theme::unit(11.0))
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child(format!("{}/{}", plan.position, plan.count)),
        )
        .child(bar)
        .child(crate::ui::scrollbar::scrolled(
            "ticket-details-plan-steps",
            steps,
        ))
}

fn plan_step_row(index: usize, entry: &PlanEntryView) -> Div {
    let selector = format!(
        "ticket-details-plan-step-{index}-{}-{}",
        status_name(entry.status),
        entry.text
    );
    div()
        .debug_selector(move || selector.clone())
        .flex()
        .items_center()
        .gap(crate::theme::unit(10.0))
        .h(crate::theme::unit(24.0))
        .text_size(crate::theme::unit(12.0))
        .text_color(plan_text_color(entry.status).to_hsla())
        .child(
            div()
                .size(crate::theme::unit(7.0))
                .flex_shrink_0()
                .rounded_full()
                .bg(plan_dot_color(entry.status).to_hsla()),
        )
        .child(div().min_w(px(0.0)).truncate().child(entry.text.clone()))
}

fn ticket_rows(ticket: &TicketDetails, mut card: Stateful<Div>) -> Stateful<Div> {
    let header_selector = format!("ticket-details-header-{}", ticket.header);
    card = card.child(
        div()
            .debug_selector(move || header_selector.clone())
            .text_size(crate::theme::unit(13.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(
                if ticket.unavailable {
                    colors::DANGER
                } else {
                    colors::TEXT
                }
                .to_hsla(),
            )
            .truncate()
            .child(ticket.header.clone()),
    );
    if let Some(spec) = &ticket.spec {
        card = card.child(details_row(
            "Spec",
            spec.display_text(),
            "ticket-details-spec",
        ));
    }
    if let Some(state) = ticket.state {
        card = card.child(details_row(
            "State",
            state.to_owned(),
            "ticket-details-state",
        ));
    }
    card = card.child(details_row(
        "Bound by",
        ticket.bound_by.to_owned(),
        "ticket-details-bound-by",
    ));
    card = card.child(details_row(
        "Last updated",
        ticket.last_updated.clone(),
        "ticket-details-last-updated",
    ));
    if let Some(reason) = &ticket.failure_reason {
        let selector = format!("ticket-details-reason-{reason}");
        card = card.child(
            div()
                .debug_selector(move || selector.clone())
                .text_size(crate::theme::unit(11.5))
                .text_color(colors::WARNING.to_hsla())
                .child(reason.clone()),
        );
    }
    if let Some(recovery) = &ticket.recovery_step {
        let selector = format!("ticket-details-recovery-{recovery}");
        card = card.child(
            div()
                .debug_selector(move || selector.clone())
                .text_size(crate::theme::unit(11.5))
                .text_color(colors::TEXT_2.to_hsla())
                .child(recovery.clone()),
        );
    }
    card
}

fn action_button(
    id: &'static str,
    label: &'static str,
    focus: Option<&gpui::FocusHandle>,
) -> Stateful<Div> {
    let button = div()
        .id(id)
        .debug_selector(move || id.into())
        .flex()
        .items_center()
        .justify_center()
        .h(crate::theme::unit(28.0))
        .px(crate::theme::unit(10.0))
        .rounded(crate::theme::unit(layout::BUTTON_RADIUS))
        .border_1()
        .border_color(colors::BORDER.to_hsla())
        .text_size(crate::theme::unit(12.0))
        .text_color(colors::TEXT_2.to_hsla())
        .cursor_pointer()
        .keyboard_control()
        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
        .child(
            div()
                .debug_selector(move || format!("{id}-label"))
                .child(label),
        );
    if let Some(focus) = focus {
        button.track_focus(focus)
    } else {
        button
    }
}

/// Renders the Ticket details card, anchored by the caller.
#[expect(
    clippy::too_many_arguments,
    reason = "Passes view data, layout bounds, animation state and callbacks directly to the card builder"
)]
pub(crate) fn render_ticket_details<V: 'static>(
    view: &TicketDetailsView,
    size: TicketDetailsSize,
    segments: &SegmentColorState,
    now: Instant,
    first: &gpui::FocusHandle,
    cx: &mut Context<V>,
    on_refresh: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
    pinned: bool,
    on_pin: impl Fn(&mut V, bool, &mut Window, &mut Context<V>) + 'static,
) -> Stateful<Div> {
    let mut card = div()
        .id("ticket-details")
        .debug_selector(|| "ticket-details".into())
        .w(crate::theme::unit(TICKET_DETAILS_WIDTH))
        .max_h(size.max_height)
        .p(crate::theme::unit(12.))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|_, _, _, cx| cx.stop_propagation()),
        )
        .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
        .flex()
        .flex_col()
        .gap(crate::theme::unit(8.0));

    if let Some(plan) = &view.plan {
        card = card.child(plan_section(plan, size.max_list_height, segments, now));
    }
    if let Some(ticket) = &view.ticket {
        card = ticket_rows(ticket, card);
    }
    if !view.can_bind_ticket {
        return card.track_focus(first);
    }

    let mut actions = div()
        .flex()
        .items_center()
        .gap(crate::theme::unit(8.0))
        .pt(crate::theme::unit(4.0));
    if view.ticket.is_some() {
        actions = actions.child(
            action_button("ticket-details-refresh", "Refresh", Some(first)).on_click(cx.listener(
                move |this, _, window, cx| {
                    on_refresh(this, window, cx);
                },
            )),
        );
    }
    if let Some(open_url) = view
        .ticket
        .as_ref()
        .and_then(|ticket| ticket.ticket_url.clone())
    {
        actions = actions.child(
            action_button("ticket-details-open-github", "Open on GitHub", None).on_click(
                cx.listener(move |_this, _, _, cx| {
                    cx.open_url(&open_url);
                }),
            ),
        );
    }
    let change_focus = view.ticket.is_none().then_some(first);
    let mut pins = div().flex().gap(crate::theme::unit(8.0));
    let on_pin = std::rc::Rc::new(on_pin);
    for (remove, id, label, focus) in [
        (
            false,
            "ticket-details-change",
            "Change Ticket…",
            change_focus,
        ),
        (true, "ticket-details-unpin", "Remove pin", None),
    ] {
        if remove && !pinned {
            continue;
        }
        let callback = on_pin.clone();
        pins =
            pins.child(action_button(id, label, focus).on_click(
                cx.listener(move |this, _, window, cx| callback(this, remove, window, cx)),
            ));
    }
    card.child(actions).child(pins)
}

fn details_row(label: &'static str, value: String, selector: &'static str) -> Div {
    let value_selector = format!("{selector}-{value}");
    div()
        .flex()
        .items_start()
        .justify_between()
        .gap(crate::theme::unit(12.0))
        .text_size(crate::theme::unit(12.0))
        .child(
            div()
                .flex_shrink_0()
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child(label),
        )
        .child(
            div()
                .debug_selector(move || value_selector.clone())
                .min_w(px(0.0))
                .truncate()
                .text_color(colors::TEXT_2.to_hsla())
                .child(value),
        )
}

fn status_name(status: StepStatus) -> &'static str {
    match status {
        StepStatus::Done => "done",
        StepStatus::Current => "current",
        StepStatus::Rest => "rest",
    }
}

fn plan_dot_color(status: StepStatus) -> ColorToken {
    match status {
        StepStatus::Done => colors::SUCCESS,
        StepStatus::Current => colors::ACCENT,
        StepStatus::Rest => colors::PLAN_DOT_PENDING,
    }
}

fn plan_text_color(status: StepStatus) -> ColorToken {
    match status {
        StepStatus::Done => colors::TEXT_MUTED,
        StepStatus::Current | StepStatus::Rest => colors::TEXT_BODY,
    }
}
