//! Ticket binding dialog and RPC handling.
use super::{
    Context, DaemonClientError, FocusHandle, SessionGetParams, Window, ZainoShell, colors,
};
use gpui::prelude::FluentBuilder as _;
use gpui::{InteractiveElement as _, ParentElement as _, Styled as _, div, px};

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
        cx.notify();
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
        cx.notify();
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
                cx.notify();
            }));
        })
        .detach();
    }
    pub(super) fn render_pin(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        let d = self.pin_dialog.as_ref()?;
        let field = crate::ui::text_input::text_field(
            div()
                .id("ticket-pin-input")
                .debug_selector(|| "ticket-pin-input".into())
                .track_focus(&d.focus)
                .w_full()
                .h(px(32.0))
                .px(px(8.0))
                .flex()
                .items_center()
                .rounded(px(6.0))
                .border_1()
                .border_color(colors::BORDER.to_hsla()),
            &d.input,
            "#42, owner/repo#42 or issue URL",
            &d.focus,
            window,
            cx,
            cx.listener(|shell, text: &str, _, cx| {
                if let Some(d) = shell.pin_dialog.as_mut() {
                    text.clone_into(&mut d.input);
                    d.error = None;
                    cx.notify();
                }
            }),
        );
        Some(
            div()
                .id("ticket-pin")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .occlude()
                .child(
                    div()
                        .w(px(360.0))
                        .flex()
                        .flex_col()
                        .p(px(16.0))
                        .gap(px(8.0))
                        .rounded(px(12.0))
                        .bg(colors::BG_POPOVER.to_hsla())
                        .border_1()
                        .border_color(colors::BORDER.to_hsla())
                        .text_size(px(13.0))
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
                ),
        )
    }
}
