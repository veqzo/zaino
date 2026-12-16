use gpui::{
    Context, Div, InteractiveElement as _, ParentElement as _, StatefulInteractiveElement as _,
    Styled as _, Window, div, px,
};
use zaino_protocol::{SessionCancelParams, SessionDto, SessionPromptParams, SessionStateKind};

use super::ZainoShell;
use crate::theme::{colors, layout};
use crate::ui::{KeyboardControl as _, text_input::composer_field};

#[derive(Default)]
pub(super) struct Draft {
    pub(super) focus: Option<gpui::FocusHandle>,
    text: String,
    sending: bool,
    cancelling: bool,
}

impl ZainoShell {
    pub(in crate::ui::shell::workspaces) fn render_composer(
        &self,
        session: &SessionDto,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let dock = div().w_full().max_w(px(620.0)).px(px(20.0)).pb(px(14.0));
        if session.read_only || session.archived {
            return dock.text_color(colors::TEXT_MUTED.to_hsla()).child(
                session
                    .read_only_reason
                    .as_deref()
                    .unwrap_or("This Session is read-only.")
                    .to_owned(),
            );
        }
        let Some(draft) = self.workspace_shell.sessions.drafts.get(&session.id) else {
            return dock;
        };
        let Some(focus) = &draft.focus else {
            return dock;
        };
        let active = turn_active(session.state);
        let id = session.id.clone();
        let change_shell = cx.weak_entity();
        let change_id = id.clone();
        let submit_shell = cx.weak_entity();
        let submit_id = id.clone();
        let field = composer_field(
            div()
                .id("session-composer")
                .debug_selector(|| "session-composer".into())
                .track_focus(focus)
                .w_full()
                .min_w(px(0.0))
                .text_size(px(13.0)),
            &draft.text,
            focus,
            window,
            cx,
            move |text, _, cx| {
                drop(change_shell.update(cx, |shell, cx| {
                    if let Some(draft) = shell.workspace_shell.sessions.drafts.get_mut(&change_id) {
                        text.clone_into(&mut draft.text);
                        cx.notify();
                    }
                }));
            },
            move |_, cx| {
                drop(submit_shell.update(cx, |shell, cx| shell.send_prompt(&submit_id, cx)));
            },
        );
        let send = if active {
            let cancelling = draft.cancelling;
            div()
                .id("session-cancel")
                .debug_selector(|| "session-cancel".into())
                .child(if cancelling { "Stopping…" } else { "Stop" })
                .on_click(cx.listener(move |shell, _, _, cx| shell.cancel_turn(&id, cx)))
        } else {
            let enabled = !draft.sending && !draft.text.trim().is_empty();
            div()
                .id("session-send")
                .debug_selector(|| "session-send".into())
                .bg(if enabled {
                    colors::PRIMARY_BG
                } else {
                    colors::BG_HOVER
                }
                .to_hsla())
                .text_color(
                    if enabled {
                        colors::PRIMARY_FG
                    } else {
                        colors::TEXT_MUTED
                    }
                    .to_hsla(),
                )
                .child(if draft.sending { "Sending…" } else { "Send" })
                .on_click(cx.listener(move |shell, _, _, cx| shell.send_prompt(&id, cx)))
        };
        dock.child(
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .p(px(12.0))
                .rounded(px(16.0))
                .border_1()
                .border_color(colors::BORDER_STRONG.to_hsla())
                .bg(colors::BG_INPUT.to_hsla())
                .child(field)
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .items_center()
                        .child(self.render_session_selections(session, cx))
                        .children(self.diff_pill(cx))
                        .child(
                            send.keyboard_control()
                                .cursor_pointer()
                                .rounded(px(layout::BUTTON_RADIUS))
                                .px(px(10.0))
                                .py(px(6.0))
                                .text_size(px(12.0)),
                        ),
                ),
        )
    }

    fn send_prompt(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(session) = self.workspace_shell.model.session(id) else {
            return;
        };
        let Some(draft) = self.workspace_shell.sessions.drafts.get_mut(id) else {
            return;
        };
        if session.archived
            || session.read_only
            || turn_active(session.state)
            || draft.sending
            || draft.text.trim().is_empty()
        {
            return;
        }
        draft.sending = true;
        let id = id.to_owned();
        let sent = draft.text.clone();
        let params = SessionPromptParams {
            session_id: id.clone(),
            text: sent.clone(),
        };
        let request = self
            .tokio_rt
            .spawn(async move { client.session_prompt(params).await });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = request.await;
            drop(this.update(cx, |shell, cx| {
                if let Some(draft) = shell.workspace_shell.sessions.drafts.get_mut(&id) {
                    draft.sending = false;
                    if matches!(&result, Ok(Ok(_))) && draft.text == sent {
                        draft.text.clear();
                    }
                }
                match result {
                    Ok(Ok(reply)) => shell.workspace_shell.model.refresh_session(reply.session),
                    Ok(Err(err)) => shell.show_toast(err.to_string(), true, cx),
                    Err(err) => shell.show_toast(err.to_string(), true, cx),
                }
                cx.notify();
            }));
        })
        .detach();
    }

    fn cancel_turn(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(session) = self.workspace_shell.model.session(id) else {
            return;
        };
        let Some(draft) = self.workspace_shell.sessions.drafts.get_mut(id) else {
            return;
        };
        if !turn_active(session.state) || draft.cancelling {
            return;
        }
        draft.cancelling = true;
        let id = id.to_owned();
        let params = SessionCancelParams {
            session_id: id.clone(),
        };
        let request = self
            .tokio_rt
            .spawn(async move { client.session_cancel(params).await });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = request.await;
            drop(this.update(cx, |shell, cx| {
                match result {
                    Ok(Ok(reply)) => shell.workspace_shell.model.refresh_session(reply.session),
                    Ok(Err(err)) => shell.show_toast(err.to_string(), true, cx),
                    Err(err) => shell.show_toast(err.to_string(), true, cx),
                }
                if let Some(draft) = shell.workspace_shell.sessions.drafts.get_mut(&id) {
                    draft.cancelling = false;
                }
                cx.notify();
            }));
        })
        .detach();
    }
}

fn turn_active(state: SessionStateKind) -> bool {
    matches!(
        state,
        SessionStateKind::Running | SessionStateKind::WaitingForReply | SessionStateKind::NeedsYou
    )
}
