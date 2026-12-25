use super::*;
use crate::ui::text_input::composer_field_with_placeholder;
use zaino_protocol::{SessionCreateParams, SessionPromptParams};

/// Label used when an older Daemon does not report the resolved policy.
fn fallback_policy_id(role: &str) -> &'static str {
    match role.to_ascii_lowercase().as_str() {
        "reviewer" | "explorer" => "readonly-audit",
        _ => "standard-dev",
    }
}

fn model_from_error(error: &str) -> Option<&str> {
    let marker = "model `";
    let start = error.find(marker)? + marker.len();
    let rest = &error[start..];
    let end = rest.find('`')?;
    (!rest[..end].is_empty()).then(|| &rest[..end])
}

/// True only when the Harness rejected the model. A timeout or a crash during the same
/// call says nothing about the model.
fn is_unavailable_model_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    // The quoted method and `failed` are the Daemon's form of an RPC rejection.
    lower.contains("did not advertise model")
        || lower.contains("did not select model")
        || lower.contains("`session/set_model` failed (")
        || lower.contains("`session/set_config_option` failed (")
}

/// Explains an unavailable model with the model name and the developer's next step.
fn explain_start_error(error: String, model: Option<&str>, overridden: bool) -> String {
    if error.starts_with("Session created. First message failed.")
        || !is_unavailable_model_error(&error)
    {
        return error;
    }
    let model = model_from_error(&error)
        .or(model)
        .unwrap_or("the selected model")
        .to_owned();
    if overridden {
        format!(
            "Model `{model}` is not available. Choose another model, or clear the model field to use the Lineup default."
        )
    } else {
        format!(
            "Model `{model}` is not available. Choose another model or update the active Lineup."
        )
    }
}

impl ZainoShell {
    pub(super) fn new_composer(
        &self,
        control: gpui::Div,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let draft = &self.workspace_shell.new_session;
        let Some(focus) = &draft.prompt_focus else {
            return div();
        };
        let change = cx.weak_entity();
        let submit = cx.weak_entity();
        let field = composer_field_with_placeholder(
            div()
                .id("new-prompt")
                .debug_selector(|| "new-prompt".into())
                .track_focus(focus)
                .w_full()
                .min_h(unit(46.))
                .text_size(unit(14.)),
            &draft.prompt,
            "Describe the job for this session, or reference @files…",
            focus,
            move |text, _, _, cx| {
                drop(change.update(cx, |shell, cx| {
                    let draft = &mut shell.workspace_shell.new_session;
                    text.clone_into(&mut draft.prompt);
                    draft.dismiss_started_notice();
                    cx.notify();
                }));
            },
            move |_, cx| {
                drop(submit.update(cx, Self::start_session));
            },
        );
        let policy = match draft.pack.policy_id() {
            Some(policy) => policy.to_owned(),
            None if draft.pack.is_loading() => "…".to_owned(),
            None => fallback_policy_id(&draft.role).to_owned(),
        };
        let enabled = !draft.prompt.trim().is_empty() && !draft.starting && !self.lineups.busy();
        let pixels = |n: f32| unit(n).to_pixels(window.rem_size());
        let shadow = vec![gpui::BoxShadow {
            color: gpui::black().opacity(0.4),
            offset: gpui::point(gpui::Pixels::ZERO, pixels(14.)),
            blur_radius: pixels(34.),
            spread_radius: gpui::Pixels::ZERO,
            inset: false,
        }];
        let attach = div()
            .id("reference-file")
            .debug_selector(|| "reference-file".into())
            .keyboard_control()
            .cursor_pointer()
            .flex_none()
            .size(unit(28.))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .text_size(unit(16.))
            .text_color(colors::TEXT_2.to_hsla())
            .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
            .on_click(cx.listener(|shell, _, window, cx| {
                let draft = &mut shell.workspace_shell.new_session;
                draft.dismiss_started_notice();
                if !draft.prompt.is_empty() {
                    draft.prompt.push(' ');
                }
                draft.prompt.push('@');
                if let Some(focus) = &draft.prompt_focus {
                    focus.focus(window, cx);
                }
                cx.notify();
            }))
            .child("+");
        let mut start = div()
            .id("start-session")
            .debug_selector(|| "start-session".into())
            .keyboard_control()
            .cursor_pointer()
            .flex_none()
            .size(unit(32.))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .text_size(unit(14.))
            .font_weight(gpui::FontWeight::MEDIUM)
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
            .on_click(cx.listener(|shell, _, _, cx| shell.start_session(cx)))
            .child(if draft.starting { "…" } else { "↑" });
        if enabled {
            start = start.hover(|style| style.bg(colors::PRIMARY_HOVER.to_hsla()));
        }
        div()
            .debug_selector(|| "new-composer".into())
            .flex()
            .flex_col()
            .gap(unit(6.))
            .pt(unit(14.))
            .pr(unit(12.))
            .pb(unit(10.))
            .pl(unit(16.))
            .rounded(unit(18.))
            .border_1()
            .border_color(colors::BORDER_STRONG.to_hsla())
            .bg(colors::BG_INPUT.to_hsla())
            .shadow(shadow)
            .child(field)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(unit(6.))
                    .child(attach)
                    .child(control)
                    .child(
                        div()
                            .debug_selector(|| "new-policy".into())
                            .px(unit(6.))
                            .text_size(unit(12.))
                            .text_color(colors::TEXT_MUTED.to_hsla())
                            .child(
                                div()
                                    .debug_selector({
                                        let selector = format!("new-policy-{policy}");
                                        move || selector.clone()
                                    })
                                    .child(policy),
                            ),
                    )
                    .child(div().flex_1())
                    .child(start),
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
        let Some(inputs) = self.current_start_inputs() else {
            return;
        };
        let overridden = !inputs.model.trim().is_empty();
        let model = overridden
            .then(|| inputs.model.trim().to_owned())
            .or_else(|| inputs.default_model.clone());
        let params = SessionCreateParams {
            workspace_id: inputs.workspace.clone(),
            role: Some(inputs.role.clone()),
            harness: inputs.harness.clone(),
            model: overridden.then(|| inputs.model.trim().to_owned()),
            title: None,
        };
        let text = draft.prompt.clone();
        let draft = &mut self.workspace_shell.new_session;
        draft.starting = true;
        draft.outcome = None;
        draft.error_inputs = None;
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
                    prompt_id: None,
                })
                .await
                .map_err(|e| format!("Session created. First message failed. {e}"))?;
            Ok::<_, String>(text)
        });
        cx.spawn(async move |this, cx| {
            let result = request.await.map_err(|e| e.to_string()).and_then(|r| r);
            drop(this.update(cx, |shell, cx| {
                let current = shell.current_start_inputs();
                let draft = &mut shell.workspace_shell.new_session;
                draft.starting = false;
                match result {
                    Ok(sent) => {
                        draft.outcome = Some(Ok(()));
                        draft.error_inputs = None;
                        if draft.prompt == sent {
                            draft.prompt.clear();
                            draft.model.clear();
                        }
                    }
                    Err(error) => {
                        tracing::warn!(error = %error, "failed to start Session");
                        let explained = explain_start_error(error, model.as_deref(), overridden);
                        if current.as_ref() == Some(&inputs) {
                            draft.outcome = Some(Err(explained));
                            draft.error_inputs = Some(inputs);
                        } else {
                            draft.outcome = None;
                            draft.error_inputs = None;
                        }
                    }
                }
                cx.notify();
            }));
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::explain_start_error;

    #[test]
    fn only_a_rejected_model_is_explained() {
        let explain = |error: &str| explain_start_error(error.to_owned(), Some("large"), false);
        for rejected in [
            "invalid ACP `session/new` response: Harness did not advertise model `large`",
            "invalid ACP `session/set_model` response: Harness did not select model `large`",
            "ACP `session/set_model` failed (-32602): invalid params",
            "ACP `session/set_config_option` failed (-32603): no such value",
        ] {
            assert!(
                explain(rejected).starts_with("Model `large` is not available."),
                "{rejected}"
            );
        }
        for other in [
            "ACP `session/set_model` timed out after 30s",
            "ACP agent closed before responding to `session/set_model`",
            "ACP `session/set_config_option` timed out after 30s",
            "ACP agent closed before responding to `session/set_config_option`",
            "failed to spawn ACP agent `model-server`: program not available",
        ] {
            assert_eq!(explain(other), other);
        }
    }
}
