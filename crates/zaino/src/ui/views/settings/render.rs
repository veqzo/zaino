use super::*;
use crate::ui::KeyboardControl as _;

impl Render for SettingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = div()
            .id("settings-scroll")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(self.render_daemon_card(cx))
            .child(self.render_workspaces_card(window, cx))
            .child(self.render_rtk_card(cx))
            .child(self.render_scripts(cx))
            .child(self.render_machine_card(window, cx))
            .child(self.render_sync_card(window, cx))
            .child(self.render_directories_card(window, cx))
            .child(self.render_editor_card(window, cx))
            .child(self.render_motion_card(cx))
            .child(self.render_session_progress_card(cx));

        let mut page = div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(24.0))
            .on_key_down(cx.listener(Self::handle_key_down))
            .child(
                div()
                    .text_size(px(22.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(colors::TEXT.to_hsla())
                    .child("Settings"),
            )
            .child(self.render_save_bar(cx))
            .child(content);

        if let Some(error) = self.model.error() {
            page = page.child(
                div()
                    .text_size(px(12.0))
                    .text_color(colors::DANGER.to_hsla())
                    .child(error.to_owned()),
            );
        }

        page
    }
}

impl SettingsPage {
    fn render_save_bar(&self, cx: &mut Context<Self>) -> Div {
        let mut bar = div()
            .flex()
            .items_center()
            .justify_between()
            .text_size(px(12.0))
            .text_color(colors::TEXT_3.to_hsla());
        if let Some(notice) = self.model.notice() {
            bar = bar.child(
                div()
                    .text_color(colors::SUCCESS.to_hsla())
                    .child(notice.to_owned()),
            );
        } else {
            bar = bar.child(div().child("Daemon settings stay on this Machine."));
        }
        bar.child(
            div()
                .id("settings-save")
                .px(px(12.0))
                .py(px(5.0))
                .rounded(px(7.0))
                .bg(colors::PRIMARY_BG.to_hsla())
                .text_color(colors::PRIMARY_FG.to_hsla())
                .font_weight(gpui::FontWeight::MEDIUM)
                .when(!self.model.daemon_fields_dirty(), |el| el.opacity(0.5))
                .when(
                    self.model.daemon_fields_dirty(),
                    crate::ui::KeyboardControl::keyboard_control,
                )
                .on_click(cx.listener(|this, _, _, cx| this.save_daemon(cx)))
                .child("Save changes"),
        )
    }

    fn render_daemon_card(&self, cx: &mut Context<Self>) -> Div {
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
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(div().size(px(6.0)).rounded_full().bg(dot))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(colors::TEXT_2.to_hsla())
                                .child(text),
                        ),
                )
                .child(
                    div()
                        .id("settings-restart")
                        .px(px(12.0))
                        .py(px(5.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(colors::BORDER.to_hsla())
                        .text_size(px(12.0))
                        .text_color(colors::TEXT_2.to_hsla())
                        .cursor_pointer()
                        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                        .keyboard_control()
                        .on_click(cx.listener(|this, _, _, cx| this.restart_daemon(cx)))
                        .child("Restart"),
                ),
        )
    }

    fn render_workspaces_card(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let mut view = card("Workspaces").child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(text_field(
                    "settings-new-workspace",
                    self.model.workspace_path(),
                    "Add a git repository…",
                    SettingsField::WorkspacePath,
                    &self.focus,
                    window,
                    cx,
                ))
                .child(
                    div()
                        .id("settings-add-workspace")
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(colors::BORDER.to_hsla())
                        .text_size(px(11.0))
                        .text_color(colors::TEXT_2.to_hsla())
                        .cursor_pointer()
                        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                        .keyboard_control()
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
                .gap(px(2.0))
                .font_family(layout::FONT_MONO)
                .text_size(px(11.0))
                .text_color(colors::TEXT_2.to_hsla());
            if let Some(matched) = lines.matches_workspace {
                details = details.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_color(colors::TEXT.to_hsla())
                        .child(matched),
                );
            }
            details = details
                .child(div().w_full().min_w_0().child(lines.path))
                .child(div().w_full().min_w_0().child(lines.common_dir));
            view = view.child(
                div()
                    .id("workspace-confirm-card")
                    .w_full()
                    .min_w_0()
                    .p(px(12.0))
                    .rounded(px(11.0))
                    .border_1()
                    .border_color(colors::NOTICE_BORDER.to_hsla())
                    .bg(colors::NOTICE_BG.to_hsla())
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(colors::TEXT.to_hsla())
                            .child("Confirm repository"),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(colors::TEXT_3.to_hsla())
                            .child("This checkout belongs to another repository. Add it only if you chose this path."),
                    )
                    .child(details)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("workspace-confirm-add")
                                    .px(px(10.0))
                                    .py(px(5.0))
                                    .rounded(px(7.0))
                                    .bg(colors::PRIMARY_BG.to_hsla())
                                    .text_size(px(11.0))
                                    .text_color(colors::PRIMARY_FG.to_hsla())
                                    .cursor_pointer()
                                    .hover(|style| style.bg(colors::PRIMARY_HOVER.to_hsla()))
                                    .keyboard_control()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.confirm_workspace_add(cx);
                                    }))
                                    .child("Add"),
                            )
                            .child(
                                div()
                                    .id("workspace-confirm-cancel")
                                    .px(px(8.0))
                                    .py(px(5.0))
                                    .rounded(px(7.0))
                                    .text_size(px(11.0))
                                    .text_color(colors::TEXT_3.to_hsla())
                                    .cursor_pointer()
                                    .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                                    .keyboard_control()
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

    fn render_scripts(&self, cx: &mut Context<Self>) -> Div {
        let button = |label: &'static str, index: usize, ids: Vec<String>| {
            div()
                .id((label, index))
                .px(px(12.))
                .py(px(5.))
                .rounded(px(7.))
                .border_1()
                .border_color(colors::BORDER.to_hsla())
                .cursor_pointer()
                .hover(|s| s.bg(colors::BG_HOVER.to_hsla()))
                .keyboard_control()
                .on_click(cx.listener(move |page, _, _, cx| page.review_scripts(ids.clone(), cx)))
                .child(label)
        };
        let mut view = card("Workspace scripts")
            .text_size(px(13.))
            .text_color(colors::TEXT_2.to_hsla())
            .child(button("Review pending scripts", 0, Vec::new()));
        if let Some(scripts) = &self.scripts {
            if scripts.is_empty() {
                return view.child("No scripts pending.");
            }
            view = view.child(
                "Approve only trusted checkouts. Commands can run other files in the checkout.",
            );
            for (index, script) in scripts.iter().enumerate() {
                let escaped_path = zaino_protocol::escape_terminal_text(&script.store_path);
                let selector_path = escaped_path.clone();
                let escaped_command = zaino_protocol::escape_terminal_text(&script.new);
                let selector_command = escaped_command.clone();
                view = view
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
                if let Some(warning) = script_checkout_path_warning(&script.new) {
                    view = view.child(
                        div()
                            .debug_selector(move || format!("settings-script-path-warning-{index}"))
                            .text_size(px(12.))
                            .text_color(colors::WARNING.to_hsla())
                            .child(warning),
                    );
                }
                view = view.child(button("Approve script", index, vec![script.id.clone()]));
            }
        }
        view
    }

    fn render_rtk_card(&self, cx: &mut Context<Self>) -> Div {
        let button = |label: &'static str| {
            div()
                .id(label)
                .px(px(12.))
                .py(px(5.))
                .rounded(px(7.))
                .border_1()
                .border_color(colors::BORDER.to_hsla())
                .cursor_pointer()
                .hover(|s| s.bg(colors::BG_HOVER.to_hsla()))
                .keyboard_control()
                .child(label)
        };
        let mut row = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .text_size(px(13.))
            .text_color(colors::TEXT_2.to_hsla());
        let refresh = button("Refresh RTK")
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
                        button("Confirm install").on_click(cx.listener(|page, _, _, cx| {
                            page.confirm_rtk_install(cx);
                        })),
                    )
                    .child(button("Cancel install").on_click(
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
                        button("Install RTK").on_click(cx.listener(|page, _, _, cx| {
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
                            row.child(button("Wire RTK").on_click(
                                cx.listener(|page, _, _, cx| page.run_rtk(RtkAction::Wire, cx)),
                            ))
                        },
                    )
                    .child(refresh),
            },
        };
        card("Rust Token Killer").child(row)
    }

    fn render_machine_card(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        card("Machine").child(self.edit_row(
            "settings-machine",
            "Machine name",
            self.model.machine(),
            "workstation",
            SettingsField::Machine,
            window,
            cx,
        ))
    }

    fn render_sync_card(&self, window: &Window, cx: &mut Context<Self>) -> Div {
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
                window,
                cx,
            ))
            .child(read_only_row("Branch", branch))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(read_only_row("Store path", &store))
                    .child(
                        div()
                            .id("settings-open-store")
                            .px(px(10.0))
                            .py(px(4.0))
                            .rounded(px(7.0))
                            .border_1()
                            .border_color(colors::BORDER.to_hsla())
                            .text_size(px(11.0))
                            .text_color(colors::TEXT_2.to_hsla())
                            .map(|button| match self.store_editor_disabled() {
                                Some(reason) => button
                                    .opacity(0.45)
                                    .tooltip(crate::ui::sync_row::sync_tooltip(reason.into())),
                                None => button
                                    .cursor_pointer()
                                    .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                                    .keyboard_control()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.open_store_in_editor(cx);
                                        cx.notify();
                                    })),
                            })
                            .child("Open in editor"),
                    ),
            )
    }

    fn render_directories_card(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let mut card = card("Directories");
        for (index, root) in self.model.search_roots().iter().enumerate() {
            let root = root.clone();
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .font_family(layout::FONT_MONO)
                            .text_size(px(11.0))
                            .text_color(colors::TEXT_2.to_hsla())
                            .child(root),
                    )
                    .child(
                        div()
                            .id(gpui::ElementId::named_usize("settings-remove-root", index))
                            .size(px(18.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(6.0))
                            .cursor_pointer()
                            .text_size(px(12.0))
                            .text_color(colors::TEXT_3.to_hsla())
                            .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                            .keyboard_control()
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
                .items_center()
                .gap(px(8.0))
                .child(text_field(
                    "settings-new-root",
                    self.model.new_root(),
                    "Add a search root…",
                    SettingsField::SearchRoot,
                    &self.focus,
                    window,
                    cx,
                ))
                .child(
                    div()
                        .id("settings-add-root")
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(colors::BORDER.to_hsla())
                        .text_size(px(11.0))
                        .text_color(colors::TEXT_2.to_hsla())
                        .cursor_pointer()
                        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                        .keyboard_control()
                        .on_click(cx.listener(|this, _, _, cx| this.add_root(cx)))
                        .child("Add root"),
                ),
        )
    }

    fn render_editor_card(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let mut card = card("Editor").child(
            div().flex().items_center().gap(px(6.0)).children(
                EditorPreset::ALL
                    .into_iter()
                    .enumerate()
                    .map(|(index, preset)| {
                        let active = self.model.editor_preset() == preset;
                        div()
                            .id(gpui::ElementId::named_usize("editor-preset", index))
                            .px(px(10.0))
                            .py(px(4.0))
                            .rounded(px(7.0))
                            .border_1()
                            .border_color(if active {
                                colors::ACCENT_BORDER.to_hsla()
                            } else {
                                colors::BORDER.to_hsla()
                            })
                            .bg(if active {
                                colors::ACCENT_PILL_BG.to_hsla()
                            } else {
                                colors::TRANSPARENT.to_hsla()
                            })
                            .text_size(px(11.0))
                            .text_color(if active {
                                colors::TEXT.to_hsla()
                            } else {
                                colors::TEXT_2.to_hsla()
                            })
                            .cursor_pointer()
                            .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                            .keyboard_control()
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
                    window,
                    cx,
                ))
                .child(self.edit_row(
                    "settings-remote-template",
                    "Remote template",
                    &self.model.client_settings().custom_remote_template,
                    "editor {host} {path}:{line}",
                    SettingsField::RemoteTemplate,
                    window,
                    cx,
                ));
        }
        card
    }

    fn render_motion_card(&self, cx: &mut Context<Self>) -> Div {
        let on = self.model.reduce_motion();
        card("Motion").child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(13.0))
                        .text_color(colors::TEXT_2.to_hsla())
                        .child("Reduce motion"),
                )
                .child(
                    div()
                        .id("settings-reduce-motion")
                        .w(px(28.0))
                        .h(px(16.0))
                        .rounded_full()
                        .bg(if on {
                            colors::ACCENT.to_hsla()
                        } else {
                            colors::BG_SEGMENT.to_hsla()
                        })
                        .cursor_pointer()
                        .keyboard_control()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.toggle_reduce_motion(cx);
                        }))
                        .child(
                            div()
                                .size(px(12.0))
                                .rounded_full()
                                .bg(colors::TEXT.to_hsla())
                                .mt(px(2.0))
                                .ml(px(if on { 14.0 } else { 2.0 })),
                        ),
                ),
        )
    }

    fn render_session_progress_card(&self, cx: &mut Context<Self>) -> Div {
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
                format!("settings-github-tickets-{index}"),
                format!("Show GitHub Tickets · {name}"),
                on,
                Some(page),
                cx,
            ));
        }
        card.child(Self::progress_switch(
            "settings-session-progress-sidebar".into(),
            "Show Session Progress in the sidebar".into(),
            self.model.show_session_progress_in_sidebar(),
            None,
            cx,
        ))
    }
    fn progress_switch(
        id: String,
        label: String,
        on: bool,
        target: Option<gpui::Entity<Self>>,
        cx: &mut Context<Self>,
    ) -> Div {
        let knob = format!("{id}-knob");
        div()
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(colors::TEXT_2.to_hsla())
                    .child(label),
            )
            .child(
                div()
                    .id(gpui::SharedString::from(id.clone()))
                    .debug_selector(move || id)
                    .w(px(28.0))
                    .h(px(16.0))
                    .rounded_full()
                    .bg(if on {
                        colors::ACCENT.to_hsla()
                    } else {
                        colors::BG_SEGMENT.to_hsla()
                    })
                    .cursor_pointer()
                    .keyboard_control()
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
                    }))
                    .child(
                        div()
                            .debug_selector(move || knob)
                            .size(px(12.0))
                            .rounded_full()
                            .bg(colors::TEXT.to_hsla())
                            .mt(px(2.0))
                            .ml(px(if on { 14.0 } else { 2.0 })),
                    ),
            )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "text field helper groups id, value, placeholder, field kind, focus handle, and render context"
    )]
    fn edit_row(
        &self,
        id: &'static str,
        label: &'static str,
        value: &str,
        placeholder: &'static str,
        field: SettingsField,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child(label),
            )
            .child(text_field(
                id,
                value,
                placeholder,
                field,
                &self.focus,
                window,
                cx,
            ))
    }
}

fn card(title: &'static str) -> Div {
    div()
        .w_full()
        .p(px(14.0))
        .rounded(px(16.0))
        .border_1()
        .border_color(colors::BORDER_CARD.to_hsla())
        .bg(colors::BG_CARD.to_hsla())
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .text_size(px(11.0))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(colors::TEXT_3.to_hsla())
                .child(title),
        )
}

fn read_only_row(label: &'static str, value: &str) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(10.0))
        .child(
            div()
                .w(px(90.0))
                .text_size(px(11.0))
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .text_size(px(12.0))
                .text_color(colors::TEXT_2.to_hsla())
                .child(value.to_owned()),
        )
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
    window: &Window,
    cx: &mut Context<SettingsPage>,
) -> impl IntoElement {
    let focus = focus.handle(field);
    let input = div()
        .id(id)
        .debug_selector(|| id.to_owned())
        .track_focus(focus)
        .flex_1()
        .px(px(10.0))
        .py(px(6.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(colors::BORDER.to_hsla())
        .bg(colors::BG_INPUT.to_hsla())
        .text_size(px(12.0))
        .min_w(px(0.0))
        .cursor_text();
    crate::ui::text_input::text_field(
        input,
        value,
        placeholder,
        focus,
        window,
        cx,
        cx.listener(move |view, text: &str, _, cx| view.set_text(field, text.to_owned(), cx)),
    )
}
