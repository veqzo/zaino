use super::*;
use crate::ui::text_input::composer_field;
use zaino_protocol::{SessionCreateParams, SessionPromptParams};

impl ZainoShell {
    pub(super) fn new_composer(
        &self,
        control: gpui::Stateful<Div>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let draft = &self.workspace_shell.new_session;
        let Some(focus) = &draft.prompt_focus else {
            return div();
        };
        let change = cx.weak_entity();
        let submit = cx.weak_entity();
        let field = composer_field(
            div()
                .id("new-prompt")
                .debug_selector(|| "new-prompt".into())
                .track_focus(focus)
                .w_full()
                .min_h(px(48.)),
            &draft.prompt,
            focus,
            window,
            cx,
            move |text, _, _, cx| {
                drop(change.update(cx, |shell, cx| {
                    let draft = &mut shell.workspace_shell.new_session;
                    text.clone_into(&mut draft.prompt);
                    draft.outcome = None;
                    cx.notify();
                }));
            },
            move |_, cx| {
                drop(submit.update(cx, Self::start_session));
            },
        );
        let policy = match draft.role.to_ascii_lowercase().as_str() {
            "reviewer" | "explorer" => "readonly-audit",
            _ => "standard-dev",
        };
        let enabled = !draft.prompt.trim().is_empty() && !draft.starting && !self.lineups.busy();
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(12.))
            .rounded(px(16.))
            .border_1()
            .border_color(colors::BORDER_STRONG.to_hsla())
            .bg(colors::BG_INPUT.to_hsla())
            .child(field)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        button("reference-file".into())
                            .child("+")
                            .on_click(cx.listener(|shell, _, window, cx| {
                                let draft = &mut shell.workspace_shell.new_session;
                                if !draft.prompt.is_empty() {
                                    draft.prompt.push(' ');
                                }
                                draft.prompt.push('@');
                                if let Some(focus) = &draft.prompt_focus {
                                    focus.focus(window, cx);
                                }
                                cx.notify();
                            })),
                    )
                    .child(control)
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(11.))
                            .text_color(colors::TEXT_MUTED.to_hsla())
                            .child(policy),
                    )
                    .child(
                        button("start-session".into())
                            .w(px(32.))
                            .justify_center()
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
                            .child(if draft.starting { "…" } else { "↑" })
                            .on_click(cx.listener(|shell, _, _, cx| shell.start_session(cx))),
                    ),
            )
    }

    fn start_session(&mut self, cx: &mut Context<Self>) {
        let draft = &self.workspace_shell.new_session;
        if draft.starting || draft.prompt.trim().is_empty() || self.lineups.busy() {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(workspace) = self.workspace_shell.model.current() else {
            return;
        };
        let Some(assignment) = self.active_lineup().and_then(|l| l.roles.get(&draft.role)) else {
            return;
        };
        let params = SessionCreateParams {
            workspace_id: workspace.to_owned(),
            role: Some(draft.role.clone()),
            harness: assignment.harness.clone(),
            model: (!draft.model.trim().is_empty()).then(|| draft.model.trim().to_owned()),
            title: None,
        };
        let text = draft.prompt.clone();
        let draft = &mut self.workspace_shell.new_session;
        draft.starting = true;
        draft.outcome = None;
        draft.menu = None;
        cx.notify();
        let request = self.tokio_rt.spawn(async move {
            let created = client
                .session_create(params)
                .await
                .map_err(|e| e.to_string())?;
            client
                .session_prompt(SessionPromptParams {
                    session_id: created.session.id,
                    text: text.clone(),
                    paths: Vec::new(),
                })
                .await
                .map_err(|e| format!("Session created. First message failed. {e}"))?;
            Ok::<_, String>(text)
        });
        cx.spawn(async move |this, cx| {
            let result = request.await.map_err(|e| e.to_string()).and_then(|r| r);
            drop(this.update(cx, |shell, cx| {
                let draft = &mut shell.workspace_shell.new_session;
                draft.starting = false;
                draft.outcome = Some(result.map(|sent| {
                    if draft.prompt == sent {
                        draft.prompt.clear();
                        draft.model.clear();
                    }
                }));
                cx.notify();
            }));
        })
        .detach();
    }
}
