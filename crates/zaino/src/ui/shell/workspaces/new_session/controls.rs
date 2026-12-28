use super::*;

impl ZainoShell {
    pub(super) fn session_context(
        &mut self,
        workspace_focus: &FocusHandle,
        lineup_focus: &FocusHandle,
        label: &str,
        active_role: &str,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let active_menu = self.workspace_shell.new_session.menu;
        let model = &self.workspace_shell.model;
        let workspace = model.current().and_then(|id| model.workspace(id))?;
        let workspace_id = workspace.id.clone();
        let workspace_color = super::super::workspace_color(&workspace_id);
        let daemon = self
            .lineups
            .first_status()
            .and_then(|s| s.machine.as_deref())
            .or(self.daemon.0.as_deref())
            .unwrap_or("Local")
            .to_owned();
        let workspace_name = workspace.name.clone();
        let workspace_initial = workspace_name
            .chars()
            .next()
            .map_or_else(String::new, |ch| ch.to_uppercase().collect());
        let branch = workspace.branch.as_deref().unwrap_or("Detached").to_owned();
        let daemon_dot = daemon_status_color(&self.connection).to_hsla();
        let workspace_trigger = div()
            .id("new-workspace")
            .debug_selector(|| "new-workspace".into())
            .track_focus(workspace_focus)
            .keyboard_control()
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(unit(8.))
            .h(unit(30.))
            .px(unit(8.))
            .rounded(unit(8.))
            .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
            .text_size(unit(13.))
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(colors::TEXT.to_hsla())
            .on_click(cx.listener(|shell, _, window, cx| {
                shell.open_new_session_menu(Menu::Workspace, window, cx);
            }))
            .child(
                div()
                    .debug_selector(|| "new-workspace-tile".into())
                    .flex_none()
                    .size(unit(18.))
                    .rounded(unit(6.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(gpui::Hsla {
                        a: 0.15,
                        ..workspace_color
                    })
                    .text_size(unit(10.5))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(workspace_color)
                    .child(workspace_initial),
            )
            .child(format!("{workspace_name} ▾"));
        let workspace_popover = self.workspace_options(active_menu, cx);
        let (lineup_trigger, lineup_popover) =
            self.lineup_options(active_menu, lineup_focus, label, active_role, cx);
        let context = div()
            .relative()
            .flex()
            .items_center()
            .justify_between()
            .gap(unit(14.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(unit(14.))
                    .min_w(unit(0.))
                    .flex_1()
                    .child(
                        div()
                            .relative()
                            .flex_none()
                            .child(workspace_trigger)
                            .children(workspace_popover),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(unit(6.))
                            .text_color(colors::TEXT_3.to_hsla())
                            .child(
                                div()
                                    .debug_selector(|| "new-daemon-dot".into())
                                    .size(unit(6.))
                                    .rounded_full()
                                    .bg(daemon_dot),
                            )
                            .child(daemon),
                    )
                    .child(
                        div()
                            .debug_selector(|| "new-branch".into())
                            .flex_1()
                            .min_w(unit(0.))
                            .truncate()
                            .font_family(self.fonts.mono.clone())
                            .font_features(crate::theme::mono_no_ligatures())
                            .text_size(unit(12.))
                            .text_color(colors::TEXT_3.to_hsla())
                            .child(branch),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_none()
                    .child(lineup_trigger)
                    .children(lineup_popover),
            );
        Some(context)
    }

    fn workspace_options(
        &mut self,
        active_menu: Option<Menu>,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Deferred> {
        (active_menu == Some(Menu::Workspace)).then(|| {
            let workspaces: Vec<(String, String, String)> = self
                .workspace_shell
                .model
                .workspaces()
                .iter()
                .map(|workspace| {
                    let daemon = workspace
                        .daemon
                        .0
                        .clone()
                        .or_else(|| self.daemon_label.clone())
                        .unwrap_or_else(|| "local".into());
                    (workspace.id.clone(), workspace.name.clone(), daemon)
                })
                .collect();
            let mut options = div()
                .id("new-workspace-options")
                .flex()
                .flex_col()
                .gap(unit(1.));
            for (id, name, daemon) in workspaces {
                let option_selector = format!("choose-{id}");
                let option_focus = self.option_focus(Menu::Workspace, &id, cx);
                options = options.child(
                    div()
                        .id(option_selector.clone())
                        .debug_selector(move || option_selector.clone())
                        .track_focus(&option_focus)
                        .keyboard_control()
                        .cursor_pointer()
                        .h(unit(32.))
                        .px(unit(10.))
                        .rounded(unit(8.))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(unit(8.))
                        .text_size(unit(13.))
                        .text_color(colors::TEXT.to_hsla())
                        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                        .on_click(cx.listener(move |shell, _, window, cx| {
                            shell.workspace_shell.new_session.menu = None;
                            shell.workspace_shell.new_session.clear_status();
                            let id = id.clone();
                            let focus = shell.workspace_shell.new_session.workspace_focus.clone();
                            shell.change_workspace_tabs(cx, |model| {
                                model.select_workspace(&id) && model.open(Tab::NewSession)
                            });
                            if let Some(focus) = focus {
                                window.focus(&focus, cx);
                            }
                            cx.notify();
                        }))
                        .child(name)
                        .child(
                            div()
                                .text_size(unit(11.))
                                .text_color(colors::TEXT_MUTED.to_hsla())
                                .child(daemon),
                        ),
                );
            }
            let popover = div()
                .id("new-workspace-popover")
                .debug_selector(|| "new-workspace-popover".into())
                .on_mouse_down_out(cx.listener(|shell, _, _, cx| {
                    if shell.workspace_shell.new_session.menu == Some(Menu::Workspace) {
                        shell.workspace_shell.new_session.menu = None;
                        cx.notify();
                    }
                }))
                .absolute()
                .left(unit(0.))
                .top(unit(34.))
                .w(unit(240.))
                .p(unit(5.))
                .flex()
                .flex_col()
                .child(crate::ui::scrollbar::scrolled(
                    "new-workspace-options",
                    options.max_h(unit(220.)).overflow_y_scroll(),
                ));
            crate::ui::layers::Layer::Popover.raise(crate::ui::components::Popover(
                "new-workspace-entry",
                popover,
            ))
        })
    }

    fn lineup_options(
        &mut self,
        active_menu: Option<Menu>,
        lineup_focus: &FocusHandle,
        label: &str,
        active_role: &str,
        cx: &mut Context<Self>,
    ) -> (impl gpui::IntoElement + use<>, Option<gpui::Deferred>) {
        let lineup_trigger = div()
            .id("new-lineup")
            .debug_selector(|| "new-lineup".into())
            .track_focus(lineup_focus)
            .keyboard_control()
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(unit(4.))
            .h(unit(30.))
            .px(unit(8.))
            .rounded(unit(8.))
            .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
            .text_size(unit(13.))
            .text_color(colors::TEXT_2.to_hsla())
            .on_click(cx.listener(|shell, _, window, cx| {
                shell.open_new_session_menu(Menu::Lineup, window, cx);
            }))
            .child(format!("{label} ▾"));
        let lineup_options: Vec<(String, String, String)> = if active_menu == Some(Menu::Lineup) {
            self.lineups.first_status().map_or_default(|status| {
                status
                    .lineups
                    .iter()
                    .map(|lineup| {
                        (
                            lineup.id.clone(),
                            lineup.name.clone(),
                            lineup_subtitle(lineup, active_role),
                        )
                    })
                    .collect()
            })
        } else {
            Vec::new()
        };
        let lineup_popover = (active_menu == Some(Menu::Lineup)).then(|| {
            let options = lineup_options;
            let mut list = div()
                .id("new-lineup-options")
                .flex()
                .flex_col()
                .gap(unit(1.));
            for (id, name, subtitle) in options {
                let option_selector = format!("activate-{id}");
                let option_focus = self.option_focus(Menu::Lineup, &id, cx);
                list = list.child(
                    div()
                        .id(option_selector.clone())
                        .debug_selector(move || option_selector.clone())
                        .track_focus(&option_focus)
                        .keyboard_control()
                        .cursor_pointer()
                        .px(unit(10.))
                        .py(unit(6.))
                        .rounded(unit(8.))
                        .flex()
                        .flex_col()
                        .gap(unit(1.))
                        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                        .on_click(cx.listener(move |shell, _, window, cx| {
                            shell.workspace_shell.new_session.menu = None;
                            shell.workspace_shell.new_session.clear_status();
                            let id = id.clone();
                            let focus = shell.workspace_shell.new_session.lineup_focus.clone();
                            shell.update_lineups(Some(id), cx);
                            if let Some(focus) = focus {
                                window.focus(&focus, cx);
                            }
                            cx.notify();
                        }))
                        .child(
                            div()
                                .text_size(unit(13.))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(colors::TEXT.to_hsla())
                                .child(name),
                        )
                        .child(
                            div()
                                .text_size(unit(11.5))
                                .text_color(colors::TEXT_3.to_hsla())
                                .child(subtitle),
                        ),
                );
            }
            let popover = div()
                .id("new-lineup-popover")
                .debug_selector(|| "new-lineup-popover".into())
                .on_mouse_down_out(cx.listener(|shell, _, _, cx| {
                    if shell.workspace_shell.new_session.menu == Some(Menu::Lineup) {
                        shell.workspace_shell.new_session.menu = None;
                        cx.notify();
                    }
                }))
                .absolute()
                .right(unit(0.))
                .top(unit(34.))
                .w(unit(260.))
                .p(unit(5.))
                .flex()
                .flex_col()
                .child(crate::ui::scrollbar::scrolled(
                    "new-lineup-options",
                    list.max_h(unit(220.)).overflow_y_scroll(),
                ));
            crate::ui::layers::Layer::Popover
                .raise(crate::ui::components::Popover("new-lineup-entry", popover))
        });
        (lineup_trigger, lineup_popover)
    }

    pub(super) fn role_pills(
        role_names: &[String],
        active_role: &str,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut pills = div().flex().flex_wrap().gap(unit(6.));
        for role in role_names {
            let role = role.as_str();
            let selected = active_role == role;
            let icon_name = role_icon(role);
            let icon_selector = format!("role-icon-{role}");
            let mut label = role.to_owned();
            if let Some(first) = label.get_mut(..1) {
                first.make_ascii_uppercase();
            }
            let role = role.to_owned();
            let style = role_pill_style(selected);
            pills = pills.child(
                div()
                    .id(format!("role-{role}"))
                    .debug_selector({
                        let selector = format!("role-{role}");
                        move || selector.clone()
                    })
                    .keyboard_control()
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(unit(7.))
                    .h(unit(32.))
                    .px(unit(12.))
                    .rounded(unit(10.))
                    .border_1()
                    .border_color(style.border.to_hsla())
                    .bg(style.bg.to_hsla())
                    .text_size(unit(13.))
                    .text_color(style.text.to_hsla())
                    .when(!selected, |pill| {
                        pill.hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                    })
                    .child(
                        icon(icon_name, style.icon)
                            .debug_selector(move || icon_selector.clone())
                            .size(unit(14.)),
                    )
                    .child(label)
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        let draft = &mut shell.workspace_shell.new_session;
                        if draft.role != role {
                            draft.role.clone_from(&role);
                            draft.model.clear();
                            draft.menu = None;
                            draft.clear_status();
                            shell.sync_new_session(cx);
                            cx.notify();
                        }
                    })),
            );
        }
        pills
    }

    pub(super) fn policy_button(policy: &str, cx: &mut Context<Self>) -> Div {
        let selector = format!("new-policy-{policy}");
        let path = format!("policies/{policy}.toml");
        let label = format!("Policy: {policy}");
        div()
            .debug_selector(|| "new-policy".into())
            .flex_none()
            .child(
                div()
                    .id(selector.clone())
                    .debug_selector(move || selector.clone())
                    .keyboard_control()
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .h(unit(28.))
                    .px(unit(8.))
                    .rounded(unit(7.))
                    .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                    .text_size(unit(12.))
                    .text_color(colors::TEXT_3.to_hsla())
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        shell.open_store_file(&path, cx);
                    }))
                    .child(label),
            )
    }

    pub(super) fn model_composer(
        &mut self,
        harness: HarnessKind,
        assignment_model: Option<&str>,
        model_trigger_focus: &FocusHandle,
        focus: &FocusHandle,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let active_menu = self.workspace_shell.new_session.menu;
        let draft = &self.workspace_shell.new_session;
        let model = if draft.model.trim().is_empty() {
            assignment_model.unwrap_or("Default")
        } else {
            draft.model.trim()
        };
        let look = harness_look(harness);
        let control = div()
            .id(format!("new-model-{}-{model}", harness.as_str()))
            .debug_selector({
                let selector = format!("new-model-{}-{model}", harness.as_str());
                move || selector.clone()
            })
            .track_focus(model_trigger_focus)
            .keyboard_control()
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(unit(7.))
            .h(unit(28.))
            .px(unit(11.))
            .rounded_full()
            .bg(colors::BG_HOVER.to_hsla())
            .hover(|style| style.opacity(0.85))
            .text_size(unit(12.))
            .text_color(colors::TEXT_2.to_hsla())
            .on_click(cx.listener(|shell, _, window, cx| {
                shell.open_new_session_menu(Menu::Model, window, cx);
            }))
            .child(icon(look.icon, look.icon_color).size(unit(12.)))
            .child(format!("{} · {model} ▾", harness.display_name()));
        let model_popover = (active_menu == Some(Menu::Model)).then(|| {
            let shell = cx.weak_entity();
            let field = text_field(
                div()
                    .id("model-override")
                    .debug_selector(|| "model-override".into())
                    .track_focus(focus)
                    .flex()
                    .items_center()
                    .w_full()
                    .h(unit(30.))
                    .px(unit(8.))
                    .rounded(unit(7.))
                    .border_1()
                    .border_color(colors::BORDER.to_hsla())
                    .bg(colors::BG_INPUT.to_hsla())
                    .text_size(unit(12.)),
                &draft.model,
                "Model ID (empty for Lineup default)",
                focus,
                move |text, _, cx| {
                    drop(shell.update(cx, |shell, cx| {
                        let draft = &mut shell.workspace_shell.new_session;
                        text.clone_into(&mut draft.model);
                        draft.clear_status();
                        cx.notify();
                    }));
                },
            );
            let popover = div()
                .id("new-model-popover")
                .debug_selector(|| "new-model-popover".into())
                .on_mouse_down_out(cx.listener(|shell, _, _, cx| {
                    if shell.workspace_shell.new_session.menu == Some(Menu::Model) {
                        shell.workspace_shell.new_session.menu = None;
                        cx.notify();
                    }
                }))
                .absolute()
                .left(unit(0.))
                .top(unit(34.))
                .w(unit(240.))
                .p(unit(5.))
                .flex()
                .flex_col()
                .child(field)
                .children(crate::ui::components::model_choices(
                    "new-model-options",
                    self.workspace_shell.model.models_for(harness),
                    {
                        let shell = cx.weak_entity();
                        move |id, window, cx| {
                            drop(shell.update(cx, |shell, cx| {
                                let draft = &mut shell.workspace_shell.new_session;
                                id.clone_into(&mut draft.model);
                                draft.clear_status();
                                draft.menu = None;
                                if let Some(focus) = &draft.model_trigger_focus {
                                    window.focus(focus, cx);
                                }
                                cx.notify();
                            }));
                        }
                    },
                ));
            crate::ui::layers::Layer::Popover
                .raise(crate::ui::components::Popover("new-model-entry", popover))
        });
        let model_control = div()
            .relative()
            .flex_none()
            .child(control)
            .children(model_popover);
        self.new_composer(model_control, window, cx)
    }
}
