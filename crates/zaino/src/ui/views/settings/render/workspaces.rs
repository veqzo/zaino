use super::*;
impl SettingsPage {
    pub(super) fn render_worktree_cards(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Div> {
        self.model
            .workspaces()
            .iter()
            .filter(|workspace| workspace.managed_worktree)
            .map(|workspace| {
                let id = workspace.id.clone();
                let selector = format!("settings-worktree-{id}");
                let button_selector = format!("settings-archive-{id}");
                let progress_selector = format!("settings-archive-progress-{id}");
                let feedback_selector = format!("settings-archive-feedback-{id}");
                let click_id = id.clone();
                let busy = self.archive_busy;
                let feedback = self.archive_feedback(&id).map(str::to_owned);
                let archiving = busy
                    && self
                        .archive
                        .as_ref()
                        .is_some_and(|flow| flow.workspace_id == id);
                let mut card = div()
                    .debug_selector(move || selector.clone())
                    .w_full()
                    .p(unit(14.0))
                    .rounded(unit(16.0))
                    .border_1()
                    .border_color(colors::DANGER_BORDER.to_hsla())
                    .bg(colors::DANGER_BG.to_hsla())
                    .flex()
                    .flex_col()
                    .gap(unit(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(unit(12.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(unit(0.0))
                                    .flex()
                                    .flex_col()
                                    .gap(unit(2.0))
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(unit(13.0))
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(colors::TEXT.to_hsla())
                                            .child(escape_terminal_text(&workspace.name)),
                                    )
                                    .child(
                                        div()
                                            .text_size(unit(12.0))
                                            .text_color(colors::TEXT_3.to_hsla())
                                            .child("Delete this worktree and its sessions"),
                                    ),
                            )
                            .child(
                                button(
                                    gpui::SharedString::from(format!("settings-archive-{id}")),
                                    Button::Bordered,
                                    !busy,
                                    window,
                                    cx,
                                )
                                .debug_selector(move || button_selector.clone())
                                .border_color(colors::DANGER_BORDER.to_hsla())
                                .text_color(colors::DANGER.to_hsla())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.request_archive(&click_id, cx);
                                }))
                                .child("Delete…"),
                            ),
                    );
                if archiving {
                    card = card.child(
                        div()
                            .debug_selector(move || progress_selector.clone())
                            .text_size(unit(11.0))
                            .text_color(colors::TEXT_3.to_hsla())
                            .child("Archiving…"),
                    );
                }
                if let Some(feedback) = feedback {
                    card = card.child(
                        div()
                            .debug_selector(move || feedback_selector.clone())
                            .text_size(unit(11.0))
                            .line_height(unit(16.0))
                            .text_color(colors::DANGER.to_hsla())
                            .child(feedback),
                    );
                }
                card
            })
            .collect()
    }

    pub(super) fn render_script_card(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Div> {
        self.script_runs
            .iter()
            .map(|run| self.render_script_run(run, window, cx))
            .collect()
    }

    pub(super) fn render_script_run(
        &self,
        run: &ScriptRunView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let workspace_name = self
            .model
            .workspaces()
            .iter()
            .find(|workspace| workspace.id == run.workspace_id)
            .map_or_else(
                || run.workspace_id.clone(),
                |workspace| workspace.name.clone(),
            );
        let workspace_name = escape_terminal_text(&workspace_name);
        let operation = run.operation_id.clone();
        let cancel_operation = run.operation_id.clone();
        let script_label = match run.script {
            zaino_protocol::WorkspaceScript::Setup => "Setup",
            zaino_protocol::WorkspaceScript::Check => "Check",
        };
        let status = match &run.finished {
            Some(finished) => match (
                &finished.exit_code,
                finished.error.as_deref().map(escape_terminal_text),
            ) {
                (Some(code), None) => format!("Exit code {code}"),
                (Some(code), Some(error)) => format!("Exit code {code} · {error}"),
                (None, Some(error)) => format!("Stopped: {error}"),
                (None, None) => "Finished".to_owned(),
            },
            None if run.cancel_requested => "Cancelling…".to_owned(),
            None => "Running…".to_owned(),
        };
        let output_selector = "settings-script-output";
        let status_selector = "settings-script-status";
        let (head, tail) = if run.output.is_empty() {
            (String::new(), "(no output yet)".to_owned())
        } else {
            visible_script_output(&run.output)
        };
        let run_selector = format!("settings-script-run-{operation}");
        let cancel_selector = format!("settings-script-cancel-{operation}");
        let end_selector = format!("settings-script-output-end-{operation}");
        let scroll_name = gpui::SharedString::from(format!("settings-script-output-{operation}"));
        let output_box = div()
            .id(scroll_name.clone())
            .debug_selector(move || output_selector.into())
            .w_full()
            .max_h(unit(200.0))
            .overflow_y_scroll()
            .track_scroll(&run.scroll)
            .rounded(unit(8.0))
            .bg(colors::BG_WINDOW.to_hsla())
            .p(unit(10.0))
            .font_family(layout::FONT_MONO)
            .text_size(unit(11.0))
            .line_height(unit(16.0))
            .text_color(colors::TEXT_2.to_hsla())
            .when(!head.is_empty(), |output| output.child(head))
            .child(div().debug_selector(move || end_selector).child(tail));
        let finished = run.finished.is_some();
        let cancel_enabled = !finished && !run.cancel_requested;
        let body = div().debug_selector(move || run_selector).child(
            div()
                .debug_selector(|| "settings-script-card".into())
                .flex()
                .flex_col()
                .gap(unit(8.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(unit(10.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(unit(0.0))
                                .text_size(unit(12.0))
                                .text_color(colors::TEXT_2.to_hsla())
                                .child(format!("{script_label} · {workspace_name}")),
                        )
                        .child(
                            div()
                                .debug_selector(move || status_selector.into())
                                .text_size(unit(11.0))
                                .text_color(colors::TEXT_3.to_hsla())
                                .child(status.clone()),
                        )
                        .child(
                            div().debug_selector(move || cancel_selector).child(
                                button(
                                    gpui::SharedString::from(format!(
                                        "settings-script-cancel-{operation}"
                                    )),
                                    Button::Bordered,
                                    cancel_enabled,
                                    window,
                                    cx,
                                )
                                .debug_selector(|| "settings-script-cancel".into())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.cancel_script(&cancel_operation, cx);
                                }))
                                .child(if run.cancel_requested {
                                    "Cancelling…"
                                } else {
                                    "Cancel"
                                }),
                            ),
                        ),
                )
                .child(crate::ui::scrollbar::scrollbars_for(
                    scroll_name,
                    crate::ui::scrollbar::ScrollSource::Handle(run.scroll.clone()),
                    output_box,
                )),
        );
        let mut card = card("Workspace script").child(body);
        if let Some(error) = &run.cancel_error {
            card = card.child(
                div()
                    .text_size(unit(11.0))
                    .text_color(colors::DANGER.to_hsla())
                    .child(format!("Cancel failed: {}", escape_terminal_text(error))),
            );
        }
        card
    }

    pub(super) fn render_workspaces_card(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut view = card(self.target_title("Workspaces", cx)).child(
            div()
                .flex()
                .w_full()
                .min_w(unit(0.0))
                .items_center()
                .gap(unit(8.0))
                .child(text_field(
                    "settings-new-workspace",
                    self.model.workspace_path(),
                    "Add a git repository…",
                    SettingsField::WorkspacePath,
                    &self.focus,
                    cx,
                ))
                .child(
                    button("settings-add-workspace", Button::Bordered, true, window, cx)
                        .debug_selector(|| "settings-add-workspace".into())
                        .on_click(cx.listener(|this, _, _, cx| this.add_workspace(cx)))
                        .child("Add workspace"),
                ),
        );
        if let Some(pending) = &self.workspace_confirm {
            let lines = super::workspace_confirm_display_lines(pending);
            let mut details = div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(unit(2.0))
                .font_family(layout::FONT_MONO)
                .text_size(unit(11.0))
                .text_color(colors::TEXT_2.to_hsla());
            if let Some(matched) = lines.matches_workspace {
                details = details.child(
                    div()
                        .debug_selector(|| "workspace-confirm-match".into())
                        .w_full()
                        .min_w_0()
                        .truncate()
                        .text_color(colors::TEXT.to_hsla())
                        .child(matched),
                );
            }
            details = details
                .child(
                    div()
                        .debug_selector(|| "workspace-confirm-path".into())
                        .w_full()
                        .min_w_0()
                        .truncate()
                        .child(lines.path),
                )
                .child(
                    div()
                        .debug_selector(|| "workspace-confirm-common-dir".into())
                        .w_full()
                        .min_w_0()
                        .truncate()
                        .child(lines.common_dir),
                );
            view = view.child(
                div()
                    .id("workspace-confirm-card")
                    .debug_selector(|| "workspace-confirm-card".into())
                    .w_full()
                    .min_w_0()
                    .p(unit(12.0))
                    .rounded(unit(11.0))
                    .border_1()
                    .border_color(colors::NOTICE_BORDER.to_hsla())
                    .bg(colors::NOTICE_BG.to_hsla())
                    .flex()
                    .flex_col()
                    .gap(unit(8.0))
                    .child(
                        div()
                            .text_size(unit(12.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(colors::TEXT.to_hsla())
                            .child("Confirm repository"),
                    )
                    .child(
                        div()
                            .text_size(unit(11.0))
                            .text_color(colors::TEXT_3.to_hsla())
                            .child("This checkout belongs to another repository. Add it only if you chose this path."),
                    )
                    .child(details)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(unit(8.0))
                            .child(
                                button("workspace-confirm-add", Button::Primary, true, window, cx)
                                    .debug_selector(|| "workspace-confirm-add".into())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.confirm_workspace_add(cx);
                                    }))
                                    .child("Add"),
                            )
                            .child(
                                button("workspace-confirm-cancel", Button::Quiet, true, window, cx)
                                    .debug_selector(|| "workspace-confirm-cancel".into())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.cancel_workspace_confirm(cx);
                                    }))
                                    .child("Cancel"),
                            ),
                    ),
            );
        }
        view
    }

    pub(super) fn render_session_progress_card(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut card = card("Session Progress");
        let pages = self.connections.as_ref().map_or_else(
            || {
                self.client
                    .as_ref()
                    .map(|_| ("Local".to_owned(), cx.entity()))
                    .into_iter()
                    .collect()
            },
            |group| group.read(cx).connected_settings(cx),
        );
        for (index, (name, page)) in pages.into_iter().enumerate() {
            let on = if page == cx.entity() {
                self.show_github_tickets()
            } else {
                page.read(cx).show_github_tickets()
            };
            card = card.child(Self::github_tickets_switch(
                window,
                format!("settings-github-tickets-{index}"),
                format!("Show GitHub Tickets · {name}"),
                on,
                page,
                cx,
            ));
        }
        card
    }

    fn github_tickets_switch(
        window: &mut Window,
        id: String,
        label: String,
        on: bool,
        target: gpui::Entity<Self>,
        cx: &mut Context<Self>,
    ) -> Div {
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap(unit(8.0))
            .child(
                div()
                    .flex_1()
                    .min_w(unit(0.0))
                    .truncate()
                    .text_size(unit(13.0))
                    .text_color(colors::TEXT_2.to_hsla())
                    .child(label.clone()),
            )
            .child(
                crate::ui::components::switch(id, on, window, cx)
                    .role(gpui::Role::Switch)
                    .aria_label(label)
                    .aria_toggled(on.into())
                    .flex_none()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if target == cx.entity() {
                            this.toggle_github_tickets(cx);
                        } else {
                            target.update(cx, Self::toggle_github_tickets);
                        }
                    })),
            )
    }
}
