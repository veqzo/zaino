//! The Ticket details popover.
use std::sync::Arc;

use gpui::{
    Context, Entity, FocusHandle, InteractiveElement as _, IntoElement, ParentElement as _, Pixels,
    Point, Render, Styled as _, Subscription, WeakEntity, Window, div, px,
};

use super::{ZainoShell, ticket_pin};
use crate::model::progress::TicketDetailsView;
use crate::theme::{layout, unit};
use crate::ui::views::ticket_details::{
    TICKET_DETAILS_CHROME_ESTIMATE, TICKET_DETAILS_MIN_LIST_HEIGHT, TICKET_DETAILS_WIDTH,
    TicketDetailsAnchor, TicketDetailsSize, render_ticket_details,
};

/// What the open popover shows and where it opened.
#[derive(Clone, PartialEq)]
pub(super) struct TicketPopoverModel {
    first: FocusHandle,
    session_id: String,
    anchor: TicketDetailsAnchor,
    position: Point<Pixels>,
    details: TicketDetailsView,
    pinned: bool,
}

pub(super) struct TicketPopover {
    shell: WeakEntity<ZainoShell>,
    model: Option<Arc<Option<TicketPopoverModel>>>,
    observation: Option<Subscription>,
    segments: crate::motion::SegmentColorState,
}

impl TicketPopover {
    pub(super) fn new(shell: WeakEntity<ZainoShell>) -> Self {
        Self {
            shell,
            model: None,
            observation: None,
            segments: crate::motion::SegmentColorState::default(),
        }
    }

    pub(super) fn attach(
        &mut self,
        model: &Entity<Arc<Option<TicketPopoverModel>>>,
        cx: &mut Context<Self>,
    ) {
        self.model = Some(model.read(cx).clone());
        self.observation = Some(cx.observe(model, |view, model, cx| {
            view.model = Some(model.read(cx).clone());
            cx.notify();
        }));
    }

    fn overlay(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        let Some(model) = self
            .model
            .as_ref()
            .and_then(|m| m.as_ref().as_ref())
            .cloned()
        else {
            self.segments.clear();
            return None;
        };
        let now = cx.background_executor().now();
        let animate = !cx.reduce_motion() && window.is_window_active() && window.is_visible();
        if let Some(plan) = &model.details.plan {
            let statuses: Vec<zaino_protocol::StepStatus> =
                plan.entries.iter().map(|entry| entry.status).collect();
            self.segments
                .prepare(&model.session_id, &statuses, animate, now);
            if self.segments.active_at(now) && window.is_visible() {
                crate::ui::next_motion_frame(window);
            }
        } else {
            self.segments.clear();
        }
        crate::ui::count_render!(crate::ui::redraw_budget::View::TicketDetails);
        let refresh_id = model.session_id.clone();
        let pin_id = model.session_id.clone();
        let placement = placement(&model, window);
        let card = render_ticket_details(
            &model.details,
            TicketDetailsSize {
                max_height: px(placement.max_height),
                max_list_height: px(placement.max_list_height),
            },
            &self.segments,
            now,
            &model.first,
            cx,
            move |view: &mut Self, _, cx| {
                drop(
                    view.shell
                        .update(cx, |shell, cx| shell.refresh_ticket(&refresh_id, cx)),
                );
            },
            model.pinned,
            move |view: &mut Self, remove, window, cx| {
                drop(view.shell.update(cx, |shell, cx| {
                    shell.ticket_details.close();
                    shell.publish_ticket_details(cx);
                    if remove {
                        shell.change_pin(&pin_id, ticket_pin::Change::Unpin, cx);
                    } else {
                        shell.open_pin(&pin_id, window, cx);
                    }
                }));
            },
        );
        let shell = self.shell.clone();
        let mut column = div()
            .absolute()
            .left(px(placement.left))
            .top(px(placement.top))
            .w(px(placement.width))
            .h(px(placement.max_height))
            .flex()
            .flex_col();
        if placement.anchor_bottom {
            column = column.justify_end();
        }
        Some(
            div()
                .id("ticket-details-scrim")
                .debug_selector(|| "ticket-details-scrim".into())
                .absolute()
                .inset_0()
                .on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                    drop(shell.update(cx, |shell, cx| {
                        shell.ticket_details.dismiss(window, cx);
                        shell.publish_ticket_details(cx);
                        cx.notify();
                    }));
                })
                .child(column.child(crate::ui::components::Popover("ticket-entry", card))),
        )
    }
}

struct Placement {
    left: f32,
    top: f32,
    width: f32,
    max_height: f32,
    max_list_height: f32,
    anchor_bottom: bool,
}

/// Places the card inside the window and bounds its height.
fn placement(model: &TicketPopoverModel, window: &Window) -> Placement {
    let viewport = window.viewport_size();
    let scaled = |v| f32::from(unit(v).to_pixels(window.rem_size()));
    let width = scaled(TICKET_DETAILS_WIDTH);
    let margin = scaled(8.0);
    let max_left = (f32::from(viewport.width) - width - margin).max(margin);
    let raw = model.position;
    let (left, top, max_height, anchor_bottom) = match model.anchor {
        TicketDetailsAnchor::Pill => {
            let left = (f32::from(raw.x) - width / 2.0).clamp(margin, max_left);
            let bottom = (f32::from(raw.y) - scaled(8.0)).max(margin);
            (left, margin, (bottom - margin).max(0.0), true)
        }
        TicketDetailsAnchor::Sidebar => {
            let left = f32::from(raw.x)
                .max(scaled(layout::SIDEBAR_WIDTH) + scaled(8.0))
                .clamp(margin, max_left);
            let max_top = (f32::from(viewport.height) - margin - scaled(120.0)).max(margin);
            let top = (f32::from(raw.y) - scaled(16.0)).clamp(margin, max_top);
            let height = (f32::from(viewport.height) - top - margin).max(0.0);
            (left, top, height, false)
        }
    };
    let max_list_height = (max_height - scaled(TICKET_DETAILS_CHROME_ESTIMATE))
        .max(scaled(TICKET_DETAILS_MIN_LIST_HEIGHT));
    Placement {
        left,
        top,
        width,
        max_height,
        max_list_height,
        anchor_bottom,
    }
}

impl Render for TicketPopover {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let overlay = self.overlay(window, cx);
        div().relative().size_full().children(overlay)
    }
}

impl ZainoShell {
    fn ticket_popover_model(
        &self,
        show_github_tickets: bool,
        cx: &gpui::App,
    ) -> Option<TicketPopoverModel> {
        let now_ms = self.clock.read(cx).millis(cx.background_executor().now());
        let (first, session_id, anchor, position) = self.ticket_details.target()?;
        let session = self.workspace_shell.model.session(session_id)?;
        let progress = session.progress.as_ref();
        Some(TicketPopoverModel {
            first: first.clone(),
            session_id: session_id.to_owned(),
            anchor,
            position,
            details: TicketDetailsView::from_session(progress, now_ms, show_github_tickets)?,
            pinned: progress.is_some_and(|progress| progress.pinned),
        })
    }

    pub(super) fn publish_ticket_details(&mut self, cx: &mut Context<Self>) {
        let show_github_tickets = self.show_github_tickets(cx);
        let model = self.ticket_popover_model(show_github_tickets, cx);
        if model.is_none() {
            self.ticket_details.close();
        }
        self.view_models.ticket_details.replace(model);
        self.view_models.ticket_details.publish(cx);
    }
}
