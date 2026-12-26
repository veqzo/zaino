//! Ticket details popover (`DESIGN.md` §16.4, §11).

use gpui::{
    Context, Div, FontWeight, InteractiveElement as _, MouseButton, ParentElement as _, Pixels,
    Point, Stateful, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::model::progress::TicketDetailsView;
use crate::theme::{colors, layout};
use crate::ui::KeyboardControl as _;

/// Width of the Ticket details popover (`DESIGN.md` §16.4).
pub(crate) const TICKET_DETAILS_WIDTH: f32 = 320.0;

/// Estimated height used to place the popover above the composer pill.
pub(crate) const TICKET_DETAILS_HEIGHT_ESTIMATE: f32 = 336.0;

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

fn ticket_summary<V: 'static>(view: &TicketDetailsView, cx: &mut Context<V>) -> Stateful<Div> {
    let mut card = div()
        .id("ticket-details")
        .debug_selector(|| "ticket-details".into())
        .w(crate::theme::unit(TICKET_DETAILS_WIDTH))
        .p(crate::theme::unit(12.))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|_, _, _, cx| cx.stop_propagation()),
        )
        .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
        .flex()
        .flex_col()
        .gap(crate::theme::unit(8.0));

    let header_selector = format!("ticket-details-header-{}", view.header);
    card = card.child(
        div()
            .debug_selector(move || header_selector.clone())
            .text_size(crate::theme::unit(13.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(
                if view.unavailable {
                    colors::DANGER
                } else {
                    colors::TEXT
                }
                .to_hsla(),
            )
            .truncate()
            .child(view.header.clone()),
    );

    if let Some(spec) = &view.spec {
        card = card.child(details_row(
            "Spec",
            spec.display_text(),
            "ticket-details-spec",
        ));
    }
    if let Some(state) = view.state {
        card = card.child(details_row(
            "State",
            state.to_owned(),
            "ticket-details-state",
        ));
    }
    card = card.child(details_row(
        "Bound by",
        view.bound_by.to_owned(),
        "ticket-details-bound-by",
    ));
    card = card.child(details_row(
        "Step",
        view.step.clone(),
        "ticket-details-step",
    ));
    card = card.child(details_row(
        "Last updated",
        view.last_updated.clone(),
        "ticket-details-last-updated",
    ));

    if let Some(reason) = &view.failure_reason {
        let selector = format!("ticket-details-reason-{reason}");
        card = card.child(
            div()
                .debug_selector(move || selector.clone())
                .text_size(crate::theme::unit(11.5))
                .text_color(colors::WARNING.to_hsla())
                .child(reason.clone()),
        );
    }
    if let Some(recovery) = &view.recovery_step {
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

/// Renders the Ticket details card, anchored by the caller.
pub(crate) fn render_ticket_details<V: 'static>(
    view: &TicketDetailsView,
    first: &gpui::FocusHandle,
    cx: &mut Context<V>,
    on_refresh: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
    pinned: bool,
    on_pin: impl Fn(&mut V, bool, &mut Window, &mut Context<V>) + 'static,
) -> Stateful<Div> {
    let card = ticket_summary(view, cx);
    let mut actions = div()
        .flex()
        .items_center()
        .gap(crate::theme::unit(8.0))
        .pt(crate::theme::unit(4.0))
        .child(
            div()
                .id("ticket-details-refresh")
                .track_focus(first)
                .debug_selector(|| "ticket-details-refresh".into())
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
                .on_click(cx.listener(move |this, _, window, cx| {
                    on_refresh(this, window, cx);
                }))
                .child(
                    div()
                        .debug_selector(|| "ticket-details-refresh-label".into())
                        .child("Refresh"),
                ),
        );
    if let Some(open_url) = view.ticket_url.clone() {
        actions = actions.child(
            div()
                .id("ticket-details-open-github")
                .debug_selector(|| "ticket-details-open-github".into())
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
                .on_click(cx.listener(move |_this, _, _, cx| {
                    cx.open_url(&open_url);
                }))
                .child(
                    div()
                        .debug_selector(|| "ticket-details-open-github-label".into())
                        .child("Open on GitHub"),
                ),
        );
    }
    let mut pins = div().flex().gap(crate::theme::unit(8.0));
    let on_pin = std::rc::Rc::new(on_pin);
    for (remove, id, label) in [
        (false, "ticket-details-change", "Change Ticket…"),
        (true, "ticket-details-unpin", "Remove pin"),
    ] {
        if remove && !pinned {
            continue;
        }
        let callback = on_pin.clone();
        pins = pins.child(
            div()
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
                .hover(|s| s.bg(colors::BG_HOVER.to_hsla()))
                .on_click(
                    cx.listener(move |this, _, window, cx| callback(this, remove, window, cx)),
                )
                .child(
                    div()
                        .debug_selector(move || format!("{id}-label"))
                        .child(label),
                ),
        );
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
