use super::*;
impl SettingsPage {
    pub(super) fn render_scripts(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let title = self.target_title("Machine approvals", cx);
        let mut button = |label: &'static str, id: Option<String>| {
            // A replacement in the same row must not inherit a press in progress.
            let key =
                gpui::SharedString::from(format!("approval-{}", id.as_deref().unwrap_or("review")));
            button(key, Button::Bordered, true, window, cx)
                .on_click(cx.listener(move |page, _, _, cx| page.review_scripts(id.clone(), cx)))
                .child(label)
        };
        let mut view = card(title)
            .track_focus(&self.focus.approvals)
            .debug_selector(|| "settings-approvals".into())
            .text_size(unit(13.))
            .text_color(colors::TEXT_2.to_hsla())
            .child(button("Review pending approvals", None));
        if let Some(scripts) = &self.scripts {
            if scripts.is_empty() {
                return view.child("No pending approvals.");
            }
            view = view.child(
                "Approve only trusted checkouts. Commands can run other files in the checkout.",
            );
            for (index, script) in scripts.iter().enumerate() {
                use zaino_protocol::ApprovalKind;
                let kind = match script.kind {
                    ApprovalKind::Hook => "Hook",
                    ApprovalKind::McpServer => "MCP server",
                    ApprovalKind::GuardedSetting => "Guarded setting",
                    ApprovalKind::WorkspaceScript => "Workspace script",
                    ApprovalKind::Unknown if script.harness == "workspace" => "Workspace script",
                    ApprovalKind::Unknown => "Unknown kind",
                };
                let harness = zaino_protocol::escape_terminal_text(&script.harness);
                let escaped_path = zaino_protocol::escape_terminal_text(&script.store_path);
                let selector_path = escaped_path.clone();
                let escaped_command = zaino_protocol::escape_terminal_text(&script.new);
                let selector_command = escaped_command.clone();
                view = view
                    .child(
                        div()
                            .debug_selector(move || format!("approval-kind-{index}-{kind}"))
                            .child(format!("{kind} · {harness}")),
                    )
                    .child(
                        div()
                            .debug_selector(move || format!("settings-script-path-{selector_path}"))
                            .child(escaped_path),
                    )
                    .child(
                        div()
                            .debug_selector(move || {
                                format!("settings-script-command-{selector_command}")
                            })
                            .child(escaped_command),
                    );
                if script.harness == "workspace"
                    && let Some(warning) =
                        script_checkout_path_warning(&approval_command(&script.new))
                {
                    view = view.child(
                        div()
                            .debug_selector(move || format!("settings-script-path-warning-{index}"))
                            .text_size(unit(12.))
                            .text_color(colors::WARNING.to_hsla())
                            .child(warning),
                    );
                }
                if script.has_complete_preview() {
                    view = view.child(
                        button("Approve", Some(script.id.clone()))
                            .debug_selector(move || format!("settings-script-approve-{index}")),
                    );
                } else {
                    view = view.child(
                        div()
                            .debug_selector(move || format!("settings-script-incomplete-{index}"))
                            .text_color(colors::WARNING.to_hsla())
                            .child(
                                "The command is redacted or incomplete. Approval is unavailable.",
                            ),
                    );
                }
            }
        }
        view
    }
}
