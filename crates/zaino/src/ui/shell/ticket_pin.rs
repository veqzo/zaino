//! Ticket binding dialog and RPC handling.
use super::{
    Context, DaemonClientError, FocusHandle, SessionGetParams, Window, ZainoShell, colors,
};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _, WeakEntity, div,
};

pub(super) struct PinView {
    owner: WeakEntity<ZainoShell>,
}

impl PinView {
    pub(super) fn new(owner: WeakEntity<ZainoShell>) -> Self {
        Self { owner }
    }
}

impl Render for PinView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dialog = self
            .owner
            .update(cx, |shell, cx| shell.render_pin(window, cx))
            .ok()
            .flatten()
            .map(IntoElement::into_any_element);
        div().relative().size_full().children(dialog)
    }
}

pub(super) struct Dialog {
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

impl ZainoShell {
    pub(super) fn notify_pin(&self, cx: &mut Context<Self>) {
        gpui::App::notify(cx, self.pin_view.entity_id());
    }

    pub(super) fn open_pin(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.pin_dialog = Some(Dialog {
            id: id.to_owned(),
            focus,
            input: String::new(),
            error: None,
            pending: false,
        });
        self.notify_pin(cx);
    }
    pub(super) fn pin_key(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(dialog) = self.pin_dialog.as_mut() else {
            return;
        };
        match key {
            "escape" => self.pin_dialog = None,
            "enter" if !dialog.pending => {
                let input = dialog.input.trim().to_owned();
                if zaino_protocol::parse_ticket_reference(&input).is_none() {
                    dialog.error = Some("Enter #42, owner/repo#42 or a GitHub issue URL");
                } else {
                    dialog.pending = true;
                    let id = dialog.id.clone();
                    self.change_pin(&id, Change::Pin(Some(input)), cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        self.notify_pin(cx);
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
                let dialog = shell
                    .pin_dialog
                    .as_mut()
                    .filter(|d| d.id == id && d.pending);
                match result {
                    Ok(Ok(reply)) => {
                        if dialog.is_some() {
                            shell.pin_dialog = None;
                        }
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
                        if let Some(d) = dialog {
                            d.pending = false;
                            d.error = Some(message);
                        } else {
                            shell.show_toast(message.to_owned(), true, cx);
                        }
                    }
                }
                shell.notify_pin(cx);
                shell.notify_ticket_details(cx);
                cx.notify();
            }));
        })
        .detach();
    }
    pub(super) fn render_pin(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<crate::ui::components::Dialog> {
        let d = self.pin_dialog.as_ref()?;
        crate::ui::count_render!(crate::ui::redraw_budget::View::PinDialog);
        let shell_entity = cx.entity();
        let view_id = self.pin_view.entity_id();
        let field = crate::ui::text_input::local_text_field(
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
            window,
            cx,
            move |cx| gpui::App::notify(cx, view_id),
            move |text, _, cx| {
                let text = text.to_owned();
                shell_entity.update(cx, |shell, _| {
                    if let Some(d) = shell.pin_dialog.as_mut() {
                        text.clone_into(&mut d.input);
                        d.error = None;
                    }
                });
                gpui::App::notify(cx, view_id);
            },
        );
        Some(crate::ui::components::Dialog {
            id: "ticket-pin",
            width: 360.,
            on_scrim: None,
            body: div()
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
