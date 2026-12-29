use super::super::daemon::RelayEditorField;
use super::*;

fn format_last_seen(last_seen: Option<std::time::Instant>, now: std::time::Instant) -> String {
    let Some(time) = last_seen else {
        return "last seen unknown".to_owned();
    };
    let elapsed_ms =
        u64::try_from(now.saturating_duration_since(time).as_millis()).unwrap_or(u64::MAX);
    let age = crate::model::progress::sidebar_activity_age(0, elapsed_ms);
    if age == "now" {
        "last seen just now".to_owned()
    } else {
        format!("last seen {age} ago")
    }
}

fn format_workspace_count(count: usize) -> String {
    if count == 1 {
        "1 Workspace".to_owned()
    } else {
        format!("{count} Workspaces")
    }
}

impl SettingsPage {
    pub(super) fn render_daemons_section(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        div()
            .flex()
            .flex_col()
            .gap(unit(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(unit(12.))
                    .child(
                        div()
                            .text_size(unit(16.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(colors::TEXT.to_hsla())
                            .child("Daemons"),
                    )
                    .child(
                        button("settings-add-daemon", Button::Primary, true, window, cx)
                            .debug_selector(|| "settings-add-daemon".into())
                            .on_click(cx.listener(|page, _, window, cx| {
                                page.open_add_daemon_dialog(window, cx);
                            }))
                            .child("Add Daemon"),
                    ),
            )
            .child(div().flex().flex_col().children(self.daemon_rows(cx)))
    }

    pub(super) fn daemon_rows(&self, cx: &Context<Self>) -> Vec<gpui::Stateful<Div>> {
        let now = cx.background_executor().now();
        let selected_index = self.connections.as_ref().map(|g| g.read(cx).selected());
        self.each_page(cx, |index, name, page| {
            let offline = self.offline(index, cx).is_some();
            let (color, subtitle, count) = if offline {
                (
                    colors::IDLE,
                    format_last_seen(page.last_seen, now),
                    "Offline".to_owned(),
                )
            } else {
                let transport = if index == 0 {
                    "This computer"
                } else if page
                    .daemon
                    .0
                    .as_deref()
                    .is_some_and(|id| id.starts_with("relay:"))
                {
                    "Relay"
                } else {
                    "SSH"
                };
                let version = page.model.daemon_status().map_or_else(
                    || "Connecting…".into(),
                    |status| format!("{transport} · v{}", status.version),
                );
                (
                    colors::SUCCESS,
                    version,
                    format_workspace_count(page.model.workspaces().len()),
                )
            };
            let show_use = selected_index.is_some_and(|selected| selected != index);
            let target_focus = page.focus.daemons.clone();
            let open = div()
                .id(gpui::ElementId::named_usize("daemon-row", index))
                .flex_1()
                .min_w(unit(0.))
                .keyboard_control()
                .role(gpui::Role::Button)
                .aria_label(format!("Open {name}"))
                .debug_selector(move || format!("settings-daemon-{index}"))
                .flex()
                .items_center()
                .h(unit(62.))
                .gap(unit(10.))
                .cursor_pointer()
                .text_size(unit(13.))
                .text_color(colors::TEXT_2.to_hsla())
                .on_click(cx.listener(move |page, _, window, cx| {
                    page.section = Section::Daemon(index);
                    window.focus(&page.focus.daemons, cx);
                    cx.notify();
                }))
                .child(div().size(unit(7.)).rounded_full().bg(color.to_hsla()))
                .child(
                    div()
                        .flex_1()
                        .child(
                            div()
                                .text_color(colors::TEXT.to_hsla())
                                .child(name.to_owned()),
                        )
                        .child(
                            div()
                                .text_size(unit(12.))
                                .text_color(colors::TEXT_MUTED.to_hsla())
                                .child(subtitle),
                        ),
                )
                .child(count)
                .child("›");
            div()
                .id(gpui::ElementId::named_usize("daemon-entry", index))
                .flex()
                .items_center()
                .gap(unit(10.))
                .border_b_1()
                .border_color(colors::BORDER_FAINT.to_hsla())
                .text_size(unit(13.))
                .text_color(colors::TEXT_2.to_hsla())
                .child(open)
                .when(show_use, |row| {
                    row.when_some(self.connections.clone(), |row, group| {
                        row.child(
                            div()
                                .id(gpui::ElementId::named_usize("daemon-select", index))
                                .cursor_pointer()
                                .keyboard_control()
                                .role(gpui::Role::Button)
                                .aria_label(format!("Use {name}"))
                                .debug_selector(move || format!("daemon-select-{index}"))
                                .px(unit(8.))
                                .py(unit(6.))
                                .rounded(unit(8.))
                                .bg(colors::BG_SELECTED.to_hsla())
                                .on_click(move |_, window, cx| {
                                    cx.stop_propagation();
                                    group.update(cx, |group, cx| group.select(index, cx));
                                    if group.read(cx).selected() == index {
                                        window.focus(&target_focus, cx);
                                    }
                                })
                                .child("Use"),
                        )
                    })
                })
        })
    }
    pub(super) fn detail(&self, index: usize, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let body = div()
            .flex()
            .flex_col()
            .gap(unit(12.))
            .on_key_down(cx.listener(Self::handle_key_down));
        let remove = (index > 0).then(|| self.remove_button(index, window, cx));
        if let Some(reason) = self.offline(index, cx) {
            return body.child(
                card("Offline").child(reason).child(
                    div()
                        .flex()
                        .items_center()
                        .gap(unit(8.))
                        .child(
                            button("settings-reconnect", Button::Bordered, true, window, cx)
                                .debug_selector(|| "settings-reconnect".into())
                                .on_click(cx.listener(move |page, _, _, cx| {
                                    if let Some(group) = &page.connections {
                                        group.update(cx, |group, cx| group.reconnect_at(index, cx));
                                    }
                                }))
                                .child("Reconnect"),
                        )
                        .children(remove),
                ),
            );
        }
        let mut body = body
            .child(self.render_daemon_card(index, window, cx))
            .child(self.render_machine_card(window, cx))
            .child(self.relay_card(window, cx))
            .child(self.render_sync_card(window, cx));
        if let Some(editor) = self.render_relay_editor_card(window, cx) {
            body = body.child(editor);
        }
        body.child(self.render_directories_card(window, cx))
            .child(self.render_rtk_card(window, cx))
    }

    fn remove_button(
        &self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let destination = self.daemon.0.clone().unwrap_or_default();
        let name = self.connections.as_ref().map_or_else(
            || "Daemon".to_owned(),
            |g| g.read(cx).name(index).to_owned(),
        );
        button("settings-remove-daemon", Button::Bordered, true, window, cx)
            .role(gpui::Role::Button)
            .aria_label(format!("Remove {name}"))
            .debug_selector(|| "settings-remove-daemon".into())
            .text_color(colors::DANGER.to_hsla())
            .on_click(cx.listener(move |page, _, _, cx| {
                page.request_remove_daemon(destination.clone(), name.clone(), cx);
            }))
            .child("Remove")
    }

    pub(super) fn render_daemon_card(
        &self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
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
        let remove = (index > 0).then(|| self.remove_button(index, window, cx));
        card("Daemon").child(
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
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(unit(8.))
                        .child(
                            button("settings-restart", Button::Bordered, true, window, cx)
                                .debug_selector(|| "settings-restart".into())
                                .on_click(cx.listener(|_, _, _, cx| {
                                    cx.emit(SettingsEvent::RestartRequested);
                                }))
                                .child("Restart"),
                        )
                        .children(remove),
                ),
        )
    }

    pub(super) fn render_rtk_card(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let mut button = |label: &'static str, cx: &mut Context<Self>| {
            button(label, Button::Bordered, true, window, cx)
                .debug_selector(move || label.into())
                .child(label)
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

    pub(super) fn render_machine_card(&self, _: &mut Window, cx: &mut Context<Self>) -> Div {
        card("Machine").child(self.edit_row(
            "settings-machine",
            "Machine name",
            self.model.machine(),
            "workstation",
            SettingsField::Machine,
            cx,
        ))
    }

    pub(super) fn render_sync_card(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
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
                read_only_row(
                    "Last sync",
                    &self.connections.as_ref().map_or_else(
                        || "Unknown".into(),
                        |group| group.read(cx).last_sync(&self.daemon, cx),
                    ),
                )
                .debug_selector(|| "settings-last-sync".into()),
            )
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

    pub(super) fn render_relay_editor_card(
        &self,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let display = self.relay_editor_display()?;
        let ssh_page = cx.entity();
        let url_page = cx.entity();
        let mut card = card("Open in editor")
            .child(relay_editor_input(
                "settings-relay-ssh-destination",
                "SSH destination",
                &display.ssh_destination,
                "me@build-server",
                &self.focus.relay_ssh_destination,
                move |text, _, cx| {
                    let text = text.to_owned();
                    ssh_page.update(cx, |page, cx| {
                        page.set_relay_editor_field(RelayEditorField::SshDestination, text, cx);
                    });
                },
            ))
            .child(relay_editor_input(
                "settings-relay-editor-url",
                "Remote editor URL template",
                &display.editor_url_template,
                "https://vscode.dev/tunnel/name{path}",
                &self.focus.relay_editor_url,
                move |text, _, cx| {
                    let text = text.to_owned();
                    url_page.update(cx, |page, cx| {
                        page.set_relay_editor_field(RelayEditorField::UrlTemplate, text, cx);
                    });
                },
            ));
        if let Some(error) = display.error {
            card = card.child(
                div()
                    .debug_selector(|| "settings-relay-editor-error".into())
                    .text_size(unit(12.))
                    .text_color(colors::DANGER.to_hsla())
                    .child(error),
            );
        }
        Some(card)
    }

    pub(super) fn render_directories_card(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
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
}

fn relay_editor_input(
    id: &'static str,
    label: &'static str,
    value: &str,
    placeholder: &'static str,
    focus: &gpui::FocusHandle,
    change: impl Fn(&str, &mut Window, &mut gpui::App) + 'static,
) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(unit(4.))
        .child(
            div()
                .text_size(unit(11.))
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child(label),
        )
        .child(crate::ui::text_input::text_field(
            div()
                .id(id)
                .debug_selector(move || id.into())
                .track_focus(focus)
                .flex_1()
                .px(unit(10.))
                .py(unit(6.))
                .rounded(unit(8.))
                .border_1()
                .border_color(colors::BORDER.to_hsla())
                .bg(colors::BG_INPUT.to_hsla())
                .text_size(unit(12.))
                .min_w(unit(0.))
                .cursor_text(),
            value,
            placeholder,
            focus,
            change,
        ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn formats_workspace_count_singular_and_plural() {
        assert_eq!(format_workspace_count(0), "0 Workspaces");
        assert_eq!(format_workspace_count(1), "1 Workspace");
        assert_eq!(format_workspace_count(12), "12 Workspaces");
    }

    #[test]
    fn formats_last_seen_with_minutes_hours_and_days() {
        #[expect(
            clippy::disallowed_methods,
            reason = "Pure unit test without GPUI executor"
        )]
        let base = std::time::Instant::now();
        assert_eq!(format_last_seen(None, base), "last seen unknown");
        assert_eq!(format_last_seen(Some(base), base), "last seen just now");
        assert_eq!(
            format_last_seen(Some(base), base + Duration::from_mins(5)),
            "last seen 5m ago"
        );
        assert_eq!(
            format_last_seen(Some(base), base + Duration::from_hours(2)),
            "last seen 2h ago"
        );
        assert_eq!(
            format_last_seen(Some(base), base + Duration::from_hours(72)),
            "last seen 3d ago"
        );
    }
}
