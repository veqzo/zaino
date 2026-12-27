//! Ticket binding dialog and RPC handling.
use super::{
    Context, DaemonClientError, FocusHandle, SessionGetParams, Window, ZainoShell, colors,
};
use gpui::prelude::FluentBuilder as _;
use gpui::{InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _, div};

#[derive(Default)]
pub(super) struct PinView {
    dialog: Option<Dialog>,
}

struct Dialog {
    id: String,
    focus: FocusHandle,
    input: String,
    error: Option<&'static str>,
    pending: bool,
}

pub(super) enum Change {
    Pin(Option<String>),
    Unpin,
}

pub(super) struct PinRequest {
    pub(super) id: String,
    pub(super) ticket: String,
}
impl gpui::EventEmitter<PinRequest> for PinView {}

impl PinView {
    pub(super) fn is_open(&self) -> bool {
        self.dialog.is_some()
    }

    fn open(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let focus = cx.focus_handle().tab_stop(true);
        window.focus(&focus, cx);
        self.dialog = Some(Dialog {
            id: id.to_owned(),
            focus,
            input: String::new(),
            error: None,
            pending: false,
        });
        cx.notify();
    }

    pub(super) fn close(&mut self, cx: &mut Context<Self>) {
        if self.dialog.take().is_some() {
            cx.notify();
        }
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.dialog.as_mut().filter(|d| !d.pending) else {
            return;
        };
        let ticket = dialog.input.trim().to_owned();
        if zaino_protocol::parse_ticket_reference(&ticket).is_none() {
            dialog.error = Some("Enter #42, owner/repo#42 or a GitHub issue URL");
        } else {
            dialog.pending = true;
            cx.emit(PinRequest {
                id: dialog.id.clone(),
                ticket,
            });
        }
        cx.notify();
    }

    /// Ends the wait for a change of `id`. `Err` keeps the dialog open with the message.
    /// Returns whether the dialog was waiting for it.
    fn finish(
        &mut self,
        id: &str,
        result: Result<(), &'static str>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(dialog) = self.dialog.as_mut().filter(|d| d.id == id && d.pending) else {
            return false;
        };
        match result {
            Ok(()) => self.dialog = None,
            Err(message) => {
                dialog.pending = false;
                dialog.error = Some(message);
            }
        }
        cx.notify();
        true
    }
}

impl ZainoShell {
    pub(super) fn open_pin(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.pin_view
            .update(cx, |view, cx| view.open(id, window, cx));
    }

    pub(super) fn change_pin(&mut self, id: &str, change: Change, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let session_id = id.to_owned();
        let id = session_id.clone();
        let request = self.tokio_rt.spawn(async move {
            match change {
                Change::Pin(ticket) => {
                    client
                        .session_progress_pin(zaino_protocol::PinProgressParams {
                            session_id,
                            ticket,
                        })
                        .await
                }
                Change::Unpin => {
                    client
                        .session_progress_unpin(SessionGetParams { session_id })
                        .await
                }
            }
        });
        cx.spawn(async move |this, cx| {
            let result = request.await;
            drop(this.update(cx, |shell, cx| {
                match result {
                    Ok(Ok(reply)) => {
                        shell
                            .pin_view
                            .update(cx, |view, cx| view.finish(&id, Ok(()), cx));
                        shell.ticket_details.close();
                        if let Some(session) = shell.workspace_shell.model.session(&id) {
                            let mut session = zaino_protocol::SessionDto::clone(session);
                            session.progress = reply.progress;
                            shell.workspace_shell.model.refresh_session(session);
                        }
                    }
                    error => {
                        let message = if matches!(
                            error,
                            Ok(Err(DaemonClientError::Rpc {
                                code: zaino_protocol::UNKNOWN_TICKET,
                                ..
                            }))
                        ) {
                            "Unknown Ticket"
                        } else {
                            "Could not update Ticket"
                        };
                        let shown = shell
                            .pin_view
                            .update(cx, |view, cx| view.finish(&id, Err(message), cx));
                        if !shown {
                            shell.show_toast(message.to_owned(), true, cx);
                        }
                    }
                }
                shell.publish_ticket_details(cx);
                cx.notify();
            }));
        })
        .detach();
    }
}

impl PinView {
    fn dialog(&self, cx: &Context<Self>) -> Option<crate::ui::components::Dialog> {
        let d = self.dialog.as_ref()?;
        crate::ui::count_render!(crate::ui::redraw_budget::View::PinDialog);
        let view = cx.entity();
        let field = crate::ui::text_input::text_field(
            div()
                .id("ticket-pin-input")
                .debug_selector(|| "ticket-pin-input".into())
                .track_focus(&d.focus)
                .w_full()
                .h(crate::theme::unit(32.0))
                .px(crate::theme::unit(8.0))
                .flex()
                .items_center()
                .rounded(crate::theme::unit(6.0))
                .border_1()
                .border_color(colors::BORDER.to_hsla()),
            &d.input,
            "#42, owner/repo#42 or issue URL",
            &d.focus,
            move |text, _, cx| {
                let text = text.to_owned();
                view.update(cx, |view, cx| {
                    if let Some(d) = view.dialog.as_mut() {
                        text.clone_into(&mut d.input);
                        d.error = None;
                    }
                    cx.notify();
                });
            },
        );
        Some(crate::ui::components::Dialog {
            kind: crate::ui::components::DialogKind::Pin,
            cancel: Box::new(cx.listener(|view, (), _, cx| view.close(cx))),
            activation: crate::ui::components::Activation::Fields(vec![(
                d.focus.clone(),
                Box::new(cx.listener(|view, (), _, cx| view.submit(cx))),
            )]),
            width: 360.,
            on_scrim: None,
            body: div()
                .debug_selector(|| "ticket-pin-dialog".into())
                .flex()
                .flex_col()
                .gap(crate::theme::unit(8.))
                .text_size(crate::theme::unit(13.))
                .text_color(colors::TEXT.to_hsla())
                .child("Bind to Ticket…")
                .child(field)
                .when_some(d.error, |card, error| {
                    card.child(
                        div()
                            .debug_selector(move || {
                                if error == "Unknown Ticket" {
                                    "ticket-pin-unknown".into()
                                } else {
                                    "ticket-pin-error".into()
                                }
                            })
                            .text_color(colors::DANGER.to_hsla())
                            .child(error),
                    )
                }),
        })
    }
}

impl Render for PinView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dialog = self.dialog(cx).map(IntoElement::into_any_element);
        div().relative().size_full().children(dialog)
    }
}
