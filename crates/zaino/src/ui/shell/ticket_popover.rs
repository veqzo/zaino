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
    TICKET_DETAILS_HEIGHT_ESTIMATE, TICKET_DETAILS_WIDTH, TicketDetailsAnchor,
    render_ticket_details,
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
}

impl TicketPopover {
    pub(super) fn new(shell: WeakEntity<ZainoShell>) -> Self {
        Self {
            shell,
            model: None,
            observation: None,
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
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        let model = self.model.as_ref()?.as_ref().as_ref()?;
        crate::ui::count_render!(crate::ui::redraw_budget::View::TicketDetails);
        let refresh_id = model.session_id.clone();
        let pin_id = model.session_id.clone();
        let card = render_ticket_details(
            &model.details,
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
        let (left, top) = position(model, window);
        let shell = self.shell.clone();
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
                .child(
                    div()
                        .absolute()
                        .left(px(left))
                        .top(px(top))
                        .child(crate::ui::components::Popover("ticket-entry", card)),
                ),
        )
    }
}

/// Left and top of the card, inside the window.
fn position(model: &TicketPopoverModel, window: &Window) -> (f32, f32) {
    let viewport = window.viewport_size();
    let scaled = |v| f32::from(unit(v).to_pixels(window.rem_size()));
    let width = scaled(TICKET_DETAILS_WIDTH);
    let height = scaled(TICKET_DETAILS_HEIGHT_ESTIMATE);
    let max_left = (f32::from(viewport.width) - width - scaled(8.0)).max(scaled(8.0));
    let max_top = (f32::from(viewport.height) - height - scaled(8.0)).max(scaled(8.0));
    let raw = model.position;
    let (left, top) = match model.anchor {
        TicketDetailsAnchor::Pill => (
            f32::from(raw.x) - width / 2.0,
            f32::from(raw.y) - height - scaled(8.0),
        ),
        TicketDetailsAnchor::Sidebar => (
            f32::from(raw.x).max(scaled(layout::SIDEBAR_WIDTH) + scaled(8.0)),
            f32::from(raw.y) - scaled(16.0),
        ),
    };
    (
        left.clamp(scaled(8.0), max_left),
        top.clamp(scaled(8.0), max_top),
    )
}

impl Render for TicketPopover {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let overlay = self.overlay(window, cx);
        div().relative().size_full().children(overlay)
    }
}

impl ZainoShell {
    fn ticket_popover_model(&self, cx: &gpui::App) -> Option<TicketPopoverModel> {
        let now_ms = self.clock.read(cx).millis(cx.background_executor().now());
        let (first, session_id, anchor, position) = self.ticket_details.target()?;
        let session = self.workspace_shell.model.session(session_id)?;
        let progress = session.progress.as_ref();
        Some(TicketPopoverModel {
            first: first.clone(),
            session_id: session_id.to_owned(),
            anchor,
            position,
            details: TicketDetailsView::from_session(progress, session.state, now_ms)?,
            pinned: progress.is_some_and(|progress| progress.pinned),
        })
    }

    pub(super) fn publish_ticket_details(&mut self, cx: &mut Context<Self>) {
        if !self.show_github_tickets(cx) {
            self.ticket_details.close();
        }
        let model = self.ticket_popover_model(cx);
        self.view_models.ticket_details.replace(model);
        self.view_models.ticket_details.publish(cx);
    }
}
