use super::*;
use crate::ui::components::{Button, button, chip};
use crate::{theme::unit, ui::components::card};

impl Render for SettingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.approval_refresh.renders += 1;
        }
        if self.scripts.is_some() && self.client.is_some() && self.approval_refresh.timer.is_none()
        {
            // CLI approvals have no Daemon notification. Check the always-present
            // Machine field because the shell keeps hidden Settings pages alive.
            let page = cx.weak_entity();
            self.approval_refresh.timer = Some(window.spawn(cx, async move |cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(5)).await;
                    let active = cx.update(|window, cx| {
                        page.update(cx, |page, cx| {
                            if page.scripts.is_none() || !page.focus.machine.is_rendered(window) {
                                page.approval_refresh.timer = None;
                                return false;
                            }
                            page.review_scripts(None, cx);
                            true
                        })
                    });
                    if !matches!(active, Ok(Ok(true))) {
                        break;
                    }
                }
            }));
        }
        crate::ui::count_render!(crate::ui::redraw_budget::View::Settings);
        let cards = div()
            .debug_selector(|| "settings-content".into())
            .w_full()
            .flex()
            .flex_col()
            .gap(unit(12.0))
            .child(self.render_daemon_card(window, cx))
            .children(self.render_worktree_cards(window, cx))
            .child(self.render_machine_card(window, cx))
            .child(self.render_sync_card(window, cx))
            .child(self.render_directories_card(window, cx))
            .child(self.render_editor_card(window, cx))
            .child(self.render_appearance_card(window, cx))
            .child(self.render_motion_card(window, cx))
            .child(self.render_workspaces_card(window, cx))
            .children(self.render_script_card(window, cx))
            .child(self.render_rtk_card(window, cx))
            .child(self.render_scripts(window, cx))
            .child(self.render_session_progress_card(window, cx));
        let content = crate::ui::scrollbar::scrolled(
            "settings-scroll",
            div()
                .id("settings-scroll")
                .flex_1()
                .min_h(unit(0.0))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .child(cards),
        )
        .in_right_gutter();

        let mut page = div()
            .w_full()
            .max_w(unit(600.))
            .h_full()
            .flex()
            .flex_col()
            .gap(unit(10.0))
            .on_key_down(cx.listener(Self::handle_key_down))
            .child(
                div()
                    .text_size(unit(22.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(colors::TEXT.to_hsla())
                    .child("Settings"),
            )
            .child(self.render_save_bar(window, cx))
            .child(content);

        if let Some(error) = self.model.error() {
            let selector = format!("settings-error-{error}");
            page = page.child(
                div()
                    .debug_selector(move || selector.clone())
                    .text_size(unit(12.0))
                    .text_color(colors::DANGER.to_hsla())
                    .child(error.to_owned()),
            );
        }

        div()
            .debug_selector(|| "settings-panel".into())
            .size_full()
            .p(unit(24.))
            .flex()
            .justify_center()
            .child(page)
    }
}

impl SettingsPage {
    fn render_save_bar(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let mut bar = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(unit(8.0))
            .text_size(unit(12.0))
            .text_color(colors::TEXT_3.to_hsla());
        if let Some(notice) = self.model.notice() {
            let selector = format!("settings-notice-{notice}");
            bar = bar.child(
                div()
                    .debug_selector(move || selector.clone())
                    .flex_1()
                    .min_w(unit(0.0))
                    .truncate()
                    .text_color(colors::SUCCESS.to_hsla())
                    .child(notice.to_owned()),
            );
        } else {
            bar = bar.child(
                div()
                    .flex_1()
                    .min_w(unit(0.0))
                    .truncate()
                    .child("Daemon settings stay on this Machine."),
            );
        }
        bar.child(
            button(
                "settings-save",
                Button::Primary,
                self.model.daemon_fields_dirty(),
                window,
                cx,
            )
            .debug_selector(|| "settings-save".into())
            .on_click(cx.listener(|this, _, _, cx| this.save_daemon(cx)))
            .child("Save changes"),
        )
    }

    fn render_daemon_card(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let (dot, text) = match self.model.daemon_status() {
            Some(status) => (
                colors::SUCCESS.to_hsla(),
                format!(
                    "Connected · v{} · {}",
                    status.version,
                    status.machine.as_deref().unwrap_or("unconfigured")
                ),
            ),
            None => (
                colors::IDLE.to_hsla(),
                "Daemon status unavailable".to_owned(),
            ),
        };
        card("Daemon").children(self.connections.clone()).child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(unit(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(unit(0.0))
                        .flex()
                        .items_center()
                        .gap(unit(8.0))
                        .child(div().flex_none().size(unit(6.0)).rounded_full().bg(dot))
                        .child(
                            div()
                                .min_w(unit(0.0))
                                .truncate()
                                .text_size(unit(13.0))
                                .text_color(colors::TEXT_2.to_hsla())
                                .child(text),
                        ),
                )
                .child(
                    button("settings-restart", Button::Bordered, true, window, cx)
                        .debug_selector(|| "settings-restart".into())
                        .on_click(cx.listener(|this, _, _, cx| this.restart_daemon(cx)))
                        .child("Restart"),
                ),
        )
    }

    fn render_worktree_cards(&self, window: &mut Window, cx: &mut Context<Self>) -> Vec<Div> {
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

    fn render_script_card(&self, window: &mut Window, cx: &mut Context<Self>) -> Vec<Div> {
        self.script_runs
            .iter()
            .map(|run| self.render_script_run(run, window, cx))
            .collect()
    }

    fn render_script_run(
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

    fn render_workspaces_card(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let mut view = card("Workspaces").child(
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

    fn render_scripts(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let mut button = |label: &'static str, id: Option<String>| {
            // A replacement in the same row must not inherit a press in progress.
            let key =
                gpui::SharedString::from(format!("approval-{}", id.as_deref().unwrap_or("review")));
            button(key, Button::Bordered, true, window, cx)
                .on_click(cx.listener(move |page, _, _, cx| page.review_scripts(id.clone(), cx)))
                .child(label)
        };
        let mut view = card("Machine approvals")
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

    fn render_rtk_card(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let mut button = |label: &'static str, cx: &mut Context<Self>| {
            button(label, Button::Bordered, true, window, cx).child(label)
        };
        let mut row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(unit(8.))
            .text_size(unit(13.))
            .text_color(colors::TEXT_2.to_hsla());
        let refresh = button("Refresh RTK", cx)
            .on_click(cx.listener(|page, _, _, cx| page.run_rtk(RtkAction::Status, cx)));
        row = match &self.rtk {
            RtkView::Pending(text) => row.child(*text),
            RtkView::Failed(reason) => row
                .child(
                    div()
                        .text_color(colors::DANGER.to_hsla())
                        .child(reason.clone()),
                )
                .child(refresh),
            RtkView::Confirm => {
                row.child("Run the RTK installer on this Daemon?")
                    .child(
                        button("Confirm install", cx).on_click(cx.listener(|page, _, _, cx| {
                            page.confirm_rtk_install(cx);
                        })),
                    )
                    .child(button("Cancel install", cx).on_click(
                        cx.listener(|page, _, _, cx| page.run_rtk(RtkAction::Status, cx)),
                    ))
            }
            RtkView::Ready(status) if status.other_tool => row
                .child("Other tool named rtk on the Daemon PATH")
                .child(refresh),
            RtkView::Ready(status) => match &status.version {
                None => row
                    .child("Missing")
                    .child(
                        button("Install RTK", cx).on_click(cx.listener(|page, _, _, cx| {
                            page.request_rtk_install(cx);
                        })),
                    )
                    .child(refresh),
                Some(version) => row
                    .child(version.clone())
                    .when_else(
                        status.wired,
                        |row| row.child("Store hooks added. Check Machine approvals before use."),
                        |row| {
                            row.child(button("Wire RTK", cx).on_click(
                                cx.listener(|page, _, _, cx| page.run_rtk(RtkAction::Wire, cx)),
                            ))
                        },
                    )
                    .child(refresh),
            },
        };
        card("Rust Token Killer").child(row)
    }

    fn render_machine_card(&self, _: &mut Window, cx: &mut Context<Self>) -> Div {
        card("Machine").child(self.edit_row(
            "settings-machine",
            "Machine name",
            self.model.machine(),
            "workstation",
            SettingsField::Machine,
            cx,
        ))
    }

    fn render_sync_card(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let branch = self.model.branch().unwrap_or("unconfigured");
        let store = self
            .model
            .store_path()
            .map_or_else(|| "~/.zaino".to_owned(), str::to_owned);
        card("Sync")
            .child(self.edit_row(
                "settings-remote",
                "Remote",
                self.model.remote(),
                "git@example.com:zaino.git",
                SettingsField::Remote,
                cx,
            ))
            .child(read_only_row("Branch", branch))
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
                            .child(read_only_row("Store path", &store)),
                    )
                    .child(
                        button(
                            "settings-open-store",
                            Button::Bordered,
                            self.store_editor_disabled().is_none(),
                            window,
                            cx,
                        )
                        .map(|button| match self.store_editor_disabled() {
                            Some(reason) => {
                                button.tooltip(crate::ui::sync_row::sync_tooltip(reason.into()))
                            }
                            None => button.on_click(cx.listener(|this, _, _, cx| {
                                this.open_store_in_editor(cx);
                                cx.notify();
                            })),
                        })
                        .child("Open in editor"),
                    ),
            )
    }

    fn render_directories_card(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let mut card = card("Directories");
        for (index, root) in self.model.search_roots().iter().enumerate() {
            let root = root.clone();
            card = card.child(
                div()
                    .flex()
                    .w_full()
                    .min_w(unit(0.0))
                    .items_center()
                    .justify_between()
                    .gap(unit(8.0))
                    .child(
                        div()
                            .debug_selector(move || format!("settings-root-path-{index}"))
                            .flex_1()
                            .min_w(unit(0.0))
                            .truncate()
                            .font_family(layout::FONT_MONO)
                            .text_size(unit(11.0))
                            .text_color(colors::TEXT_2.to_hsla())
                            .child(root),
                    )
                    .child(
                        button(
                            gpui::ElementId::named_usize("settings-remove-root", index),
                            Button::Quiet,
                            true,
                            window,
                            cx,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.remove_root(index, cx);
                        }))
                        .child("×"),
                    ),
            );
        }
        card.child(
            div()
                .flex()
                .w_full()
                .min_w(unit(0.0))
                .items_center()
                .gap(unit(8.0))
                .child(text_field(
                    "settings-new-root",
                    self.model.new_root(),
                    "Add a search root…",
                    SettingsField::SearchRoot,
                    &self.focus,
                    cx,
                ))
                .child(
                    button("settings-add-root", Button::Bordered, true, window, cx)
                        .on_click(cx.listener(|this, _, _, cx| this.add_root(cx)))
                        .child("Add root"),
                ),
        )
    }

    fn render_editor_card(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let mut card = card("Editor").child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(unit(6.0))
                .children(
                    EditorPreset::ALL
                        .into_iter()
                        .enumerate()
                        .map(|(index, preset)| {
                            let active = self.model.editor_preset() == preset;
                            chip(
                                gpui::ElementId::named_usize("editor-preset", index),
                                active,
                                window,
                                cx,
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.choose_preset(preset, window, cx);
                            }))
                            .child(preset.label())
                        }),
                ),
        );
        if self.model.editor_preset() == EditorPreset::Custom {
            card = card
                .child(self.edit_row(
                    "settings-custom-template",
                    "Local template",
                    self.model.custom_template(),
                    "{path}:{line}",
                    SettingsField::CustomTemplate,
                    cx,
                ))
                .child(self.edit_row(
                    "settings-remote-template",
                    "Remote template",
                    &self.model.client_settings().custom_remote_template,
                    "editor {host} {path}:{line}",
                    SettingsField::RemoteTemplate,
                    cx,
                ));
        }
        card
    }

    fn render_appearance_card(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        card("Appearance").child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(unit(8.))
                .child(
                    div()
                        .text_size(unit(13.))
                        .text_color(colors::TEXT_2.to_hsla())
                        .child("UI scale"),
                )
                .children(
                    [
                        UiScale::Normal,
                        UiScale::Medium,
                        UiScale::Large,
                        UiScale::Largest,
                    ]
                    .into_iter()
                    .map(|scale| {
                        let percent = scale as u8;
                        chip(
                            gpui::ElementId::named_usize("ui-scale", usize::from(percent)),
                            self.ui_scale() == scale,
                            window,
                            cx,
                        )
                        .debug_selector(move || format!("ui-scale-{percent}"))
                        .on_click(cx.listener(move |this, _, _, cx| this.set_ui_scale(scale, cx)))
                        .child(format!("{percent}%"))
                    }),
                ),
        )
    }

    fn render_motion_card(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let on = self.model.reduce_motion();
        card("Motion").child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(unit(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(unit(0.0))
                        .text_size(unit(13.0))
                        .text_color(colors::TEXT_2.to_hsla())
                        .child("Reduce motion"),
                )
                .child(
                    crate::ui::components::switch("settings-reduce-motion".into(), on, window, cx)
                        .flex_none()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.toggle_reduce_motion(cx);
                        })),
                ),
        )
    }

    fn render_session_progress_card(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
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
            card = card.child(Self::progress_switch(
                window,
                format!("settings-github-tickets-{index}"),
                format!("Show GitHub Tickets · {name}"),
                on,
                Some(page),
                cx,
            ));
        }
        card.child(Self::progress_switch(
            window,
            "settings-session-progress-sidebar".into(),
            "Show Session Progress in the sidebar".into(),
            self.model.show_session_progress_in_sidebar(),
            None,
            cx,
        ))
    }
    fn progress_switch(
        window: &mut Window,
        id: String,
        label: String,
        on: bool,
        target: Option<gpui::Entity<Self>>,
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
                    .child(label),
            )
            .child(
                crate::ui::components::switch(id, on, window, cx)
                    .flex_none()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(page) = &target {
                            if page == &cx.entity() {
                                this.toggle_github_tickets(cx);
                            } else {
                                page.update(cx, Self::toggle_github_tickets);
                            }
                        } else {
                            this.toggle_show_session_progress_in_sidebar(cx);
                        }
                    })),
            )
    }

    fn edit_row(
        &self,
        id: &'static str,
        label: &'static str,
        value: &str,
        placeholder: &'static str,
        field: SettingsField,
        cx: &mut Context<Self>,
    ) -> Div {
        div()
            .flex()
            .flex_col()
            .gap(unit(4.0))
            .child(
                div()
                    .text_size(unit(11.0))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child(label),
            )
            .child(text_field(id, value, placeholder, field, &self.focus, cx))
    }
}

fn read_only_row(label: &'static str, value: &str) -> Div {
    div()
        .flex()
        .w_full()
        .min_w(unit(0.0))
        .items_center()
        .gap(unit(10.0))
        .child(
            div()
                .flex_none()
                .w(unit(90.0))
                .text_size(unit(11.0))
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .min_w(unit(0.0))
                .truncate()
                .text_size(unit(12.0))
                .text_color(colors::TEXT_2.to_hsla())
                .child(value.to_owned()),
        )
}

/// Splits script output into all lines but the last, and the last line, with
/// control characters escaped.
fn visible_script_output(output: &str) -> (String, String) {
    let mut lines: Vec<String> = output
        .strip_suffix('\n')
        .unwrap_or(output)
        .split('\n')
        .map(|line| {
            let line = line.strip_suffix('\r').unwrap_or(line);
            escape_terminal_text(&line.replace('\t', "    "))
        })
        .collect();
    let tail = lines.pop().unwrap_or_default();
    (lines.join("\n"), tail)
}

/// Returns the command behind an approval preview of a Workspace script.
///
/// The Daemon sends the command as a quoted debug string, with control characters as
/// escapes and runs of spaces as `\x20{n}`. Other text is returned as it is.
fn approval_command(shown: &str) -> String {
    let Some(mut rest) = shown
        .strip_prefix('"')
        .and_then(|text| text.strip_suffix('"'))
    else {
        return shown.to_owned();
    };
    let mut command = String::new();
    while let Some((plain, escape)) = rest.split_once('\\') {
        command.push_str(plain);
        let mut chars = escape.chars();
        let Some(kind) = chars.next() else {
            rest = "\\";
            break;
        };
        rest = chars.as_str();
        match kind {
            'n' => command.push('\n'),
            'r' => command.push('\r'),
            't' => command.push('\t'),
            '0' => command.push('\0'),
            '\\' | '"' | '\'' => command.push(kind),
            'x' | 'u' => {
                let prefix = if kind == 'x' { "20{" } else { "{" };
                let decoded = rest
                    .strip_prefix(prefix)
                    .and_then(|body| body.split_once('}'))
                    .and_then(|(digits, after)| {
                        let text = if kind == 'x' {
                            // Bounded by the 64 KiB size limit of `zaino.toml`.
                            " ".repeat(digits.parse::<usize>().ok()?.min(64 * 1024))
                        } else {
                            char::from_u32(u32::from_str_radix(digits, 16).ok()?)?.to_string()
                        };
                        Some((text, after))
                    });
                if let Some((text, after)) = decoded {
                    command.push_str(&text);
                    rest = after;
                } else {
                    command.push('\\');
                    command.push(kind);
                }
            }
            _ => {
                command.push('\\');
                command.push(kind);
            }
        }
    }
    command.push_str(rest);
    command
}

/// Script interpreters whose argument is a file inside the checkout.
const SCRIPT_INTERPRETERS: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "dash",
    "ksh",
    "fish",
    "pwsh",
    "powershell",
    "python",
    "python3",
    "py",
    "node",
    "nodejs",
    "deno",
    "bun",
    "ruby",
    "perl",
    "php",
];

/// Returns a short warning when `command` runs a file inside the checkout.
///
/// Heuristic: splits `command` on whitespace and strips surrounding quotes. It flags a
/// relative checkout path token with a path separator (`/` or `\`), such as
/// `./scripts/check.sh` or `scripts/check.sh`, and an interpreter command whose script
/// argument is a checkout-relative file without a separator, such as `bash check.sh` or
/// `python check.py`. Absolute paths (`/`, `\`, drive prefixes), home paths (`~`) and URLs
/// point outside the checkout and do not match. Bare tool invocations like `cargo test` do
/// not match.
fn script_checkout_path_warning(command: &str) -> Option<&'static str> {
    let tokens: Vec<&str> = command
        .split_whitespace()
        .map(|raw| raw.trim_matches(|ch| ch == '"' || ch == '\''))
        .filter(|token| !token.is_empty())
        .collect();
    let names_checkout_path = tokens.iter().any(|token| {
        !token.starts_with('-')
            && (token.contains('/') || token.contains('\\'))
            && is_checkout_relative(token)
    });
    let runs_checkout_script =
        interpreter_script_argument(&tokens).is_some_and(is_checkout_relative);
    (names_checkout_path || runs_checkout_script).then_some(
        "Warning: the file behind this command can be edited by an agent after approval.",
    )
}

/// Returns the script argument when `tokens` starts with an interpreter command.
fn interpreter_script_argument<'a>(tokens: &[&'a str]) -> Option<&'a str> {
    let program = program_name(tokens.first()?);
    let program = program
        .strip_suffix(".exe")
        .or_else(|| program.strip_suffix(".EXE"))
        .unwrap_or(program);
    if !SCRIPT_INTERPRETERS
        .iter()
        .any(|interpreter| program.eq_ignore_ascii_case(interpreter))
    {
        return None;
    }
    for token in tokens.iter().skip(1) {
        if token.starts_with('-') {
            // Inline code, module selection or encoded commands end the script-file search:
            // the body after these options is not a checkout script path.
            let flag = token.to_ascii_lowercase();
            if matches!(
                flag.as_str(),
                "-c" | "-e" | "-m" | "--eval" | "--command" | "-command" | "-encodedcommand"
            ) {
                return None;
            }
            continue;
        }
        return Some(token);
    }
    None
}

fn program_name(program: &str) -> &str {
    program.rsplit(['/', '\\']).next().unwrap_or(program)
}

/// Returns false for tokens that name a path outside the checkout or a URL.
fn is_checkout_relative(token: &str) -> bool {
    if token.starts_with('/')
        || token.starts_with('\\')
        || token.starts_with('~')
        || token.contains("://")
    {
        return false;
    }
    let mut chars = token.chars();
    if let (Some(first), Some(':')) = (chars.next(), chars.next())
        && first.is_ascii_alphabetic()
    {
        return false;
    }
    // A path that walks above its starting directory leaves the checkout.
    let mut depth = 0usize;
    for segment in token.split(['/', '\\']) {
        match segment {
            "" | "." => {}
            ".." => {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
            }
            _ => depth += 1,
        }
    }
    true
}

fn text_field(
    id: &'static str,
    value: &str,
    placeholder: &'static str,
    field: SettingsField,
    focus: &super::SettingsFocus,
    cx: &mut Context<SettingsPage>,
) -> impl IntoElement {
    let focus = focus.handle(field);
    let input = div()
        .id(id)
        .debug_selector(|| id.to_owned())
        .track_focus(focus)
        .flex_1()
        .px(unit(10.0))
        .py(unit(6.0))
        .rounded(unit(8.0))
        .border_1()
        .border_color(colors::BORDER.to_hsla())
        .bg(colors::BG_INPUT.to_hsla())
        .text_size(unit(12.0))
        .min_w(unit(0.0))
        .cursor_text();
    crate::ui::text_input::text_field(
        input,
        value,
        placeholder,
        focus,
        cx.listener(move |view, text: &str, _, cx| view.set_text(field, text.to_owned(), cx)),
    )
}

#[cfg(test)]
mod warning_tests {
    use super::{approval_command, script_checkout_path_warning, visible_script_output};

    // The Daemon sends `{command:?}` with runs of spaces marked.
    fn warns(shown: &str) -> bool {
        script_checkout_path_warning(&approval_command(shown)).is_some()
    }

    #[test]
    fn checkout_warning_reads_the_command_behind_the_escapes() {
        assert!(warns(r#""bash\x20{2}check.sh""#));
        assert!(warns(r#""python\x20{3}check.py""#));
        assert!(warns(r#"".\\scripts\\check.ps1""#));
        assert!(!warns(r#""cargo\x20{2}test""#));
        assert!(!warns(r#""echo\x20{2}ok""#));
        assert!(!warns(r#""cargo test\ncargo lint""#));
        assert_eq!(
            approval_command(r#""a \\x20{2} \u{202e}""#),
            "a \\x20{2} \u{202e}"
        );
    }

    #[test]
    fn script_output_keeps_lines_and_escapes_controls() {
        assert_eq!(
            visible_script_output("a\u{1b}[2J\r\nb\u{202e}\nc\n"),
            ("a\\u{1b}[2J\nb\\u{202e}".to_owned(), "c".to_owned())
        );
    }
}
