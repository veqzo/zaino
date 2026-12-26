use super::*;
impl SettingsPage {
    pub(super) fn daemon_rows(&self, cx: &Context<Self>) -> Vec<gpui::Stateful<Div>> {
        let now = cx.background_executor().now();
        self.each_page(cx, |index, name, page| {
            let offline = self.offline(index, cx).is_some();
            let (color, subtitle, count) = if offline {
                let seen = page.last_seen.map_or_else(
                    || "last seen unknown".to_owned(),
                    |time| {
                        format!(
                            "last seen {}m ago",
                            now.saturating_duration_since(time).as_secs() / 60
                        )
                    },
                );
                (colors::IDLE, seen, "Offline".to_owned())
            } else {
                let transport = if index == 0 { "Local" } else { "SSH" };
                let version = page.model.daemon_status().map_or_else(
                    || "Connecting…".into(),
                    |status| format!("{transport} · v{}", status.version),
                );
                (
                    colors::SUCCESS,
                    version,
                    format!("{} Workspaces", page.model.workspaces().len()),
                )
            };
            div()
                .id(gpui::ElementId::named_usize("daemon-row", index))
                .debug_selector(move || format!("settings-daemon-{index}"))
                .flex()
                .items_center()
                .h(unit(62.))
                .gap(unit(10.))
                .cursor_pointer()
                .border_b_1()
                .border_color(colors::BORDER_FAINT.to_hsla())
                .text_size(unit(13.))
                .text_color(colors::TEXT_2.to_hsla())
                .on_click(cx.listener(move |page, _, _, cx| {
                    page.section = Section::Daemon(index);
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
                        .child(subtitle),
                )
                .child(count)
                .when_some(self.connections.clone(), |row, group| {
                    row.child(
                        div()
                            .id(gpui::ElementId::named_usize("daemon-select", index))
                            .debug_selector(move || format!("daemon-select-{index}"))
                            .px(unit(8.))
                            .py(unit(6.))
                            .rounded(unit(8.))
                            .bg(colors::BG_SELECTED.to_hsla())
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                group.update(cx, |group, cx| group.select(index, cx));
                            })
                            .child("Use"),
                    )
                })
                .child("›")
        })
    }
    pub(super) fn detail(&self, index: usize, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let body = div()
            .flex()
            .flex_col()
            .gap(unit(12.))
            .on_key_down(cx.listener(Self::handle_key_down));
        if let Some(reason) = self.offline(index, cx) {
            return body.child(
                card("Offline").child(reason).child(
                    button("settings-reconnect", Button::Bordered, true, window, cx)
                        .debug_selector(|| "settings-reconnect".into())
                        .on_click(cx.listener(move |page, _, _, cx| {
                            if let Some(group) = &page.connections {
                                group.update(cx, |group, cx| group.reconnect_at(index, cx));
                            }
                        }))
                        .child("Reconnect"),
                ),
            );
        }
        body.child(self.render_daemon_card(window, cx))
            .child(self.render_machine_card(window, cx))
            .child(self.render_sync_card(window, cx))
            .child(self.render_directories_card(window, cx))
            .child(self.render_rtk_card(window, cx))
    }

    pub(super) fn render_daemon_card(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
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
                    button("settings-restart", Button::Bordered, true, window, cx)
                        .debug_selector(|| "settings-restart".into())
                        .on_click(cx.listener(|this, _, _, cx| this.restart_daemon(cx)))
                        .child("Restart"),
                ),
        )
    }

    pub(super) fn render_rtk_card(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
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
