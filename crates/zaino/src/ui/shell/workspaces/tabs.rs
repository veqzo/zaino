use super::*;

fn tab_title(tab: &Tab, session: Option<&zaino_protocol::SessionDto>) -> String {
    match tab {
        Tab::Session(_) => session.map_or_else(|| "Session".into(), session_title),
        Tab::Diff { path, .. } => path.rsplit(['/', '\\']).next().unwrap_or(path).to_owned(),
        Tab::View { title, .. } => title.clone(),
        Tab::NewSession => "New session".into(),
    }
}

impl ZainoShell {
    pub(super) fn refresh_session_focus(
        &mut self,
        previous: &crate::model::workspaces::TabLayout,
        cx: &mut Context<Self>,
    ) {
        let ids: BTreeSet<String> = self
            .workspace_shell
            .model
            .workspaces()
            .iter()
            .flat_map(|ws| {
                self.workspace_shell
                    .model
                    .sessions_in(&ws.id)
                    .map(|session| session.id.clone())
            })
            .collect();
        self.workspace_shell
            .session_focus
            .retain(|id, _| ids.contains(id));
        for id in ids {
            self.workspace_shell
                .session_focus
                .entry(id)
                .or_insert_with(|| cx.focus_handle().tab_stop(true));
        }
        if previous != &self.workspace_shell.model.layout {
            self.save_workspace_tabs();
        }
    }

    fn tab_underline(&mut self, window: &mut Window, cx: &mut Context<Self>) -> (f32, f32) {
        let now = cx.background_executor().now();
        let workspace = &mut self.workspace_shell;
        let model = &workspace.model;
        let remembered = model.active();
        let active = remembered.filter(|_| self.state.route == NavRoute::Workspace);
        let underline = workspace.underline.get_or_insert_with(|| {
            Tween::settled(0.0, Duration::from_millis(120), self.state.reduce_motion)
        });
        underline.set_reduce_motion(self.state.reduce_motion);
        underline.retarget_at(f32::from(active.is_some()), now);
        let opacity = underline.value_at(now);
        if underline.active_at(now) {
            crate::ui::next_motion_frame(window);
        }
        let target = active.and_then(|tab| {
            let idx = model.tabs().iter().position(|item| item == tab)?;
            Some((model.current()?.to_owned(), idx))
        });
        let remembered_left = remembered.map_or(0.0, |tab| {
            model
                .tabs()
                .iter()
                .take_while(|item| *item != tab)
                .fold(0.0, |left, _| left + TAB_WIDTH)
        });
        let workspace_changed = target.as_ref().is_some_and(|(id, _)| {
            workspace
                .scroll_target
                .as_ref()
                .is_none_or(|(previous, _)| id != previous)
        });
        if workspace_changed {
            workspace.underline_position = None;
        }
        let position = workspace.underline_position.get_or_insert_with(|| {
            Tween::settled(
                remembered_left,
                Duration::from_millis(200),
                self.state.reduce_motion,
            )
        });
        position.set_reduce_motion(self.state.reduce_motion);
        position.retarget_at(remembered_left, now);
        let underline_left = TAB_INSET + position.value_at(now) - remembered_left;
        if opacity > 0.0 && position.active_at(now) {
            crate::ui::next_motion_frame(window);
        }
        if target != workspace.scroll_target {
            if let Some((_, idx)) = &target {
                workspace.tab_scroll.scroll_to_item(*idx);
            }
            workspace.scroll_target = target;
        }
        workspace
            .tab_active
            .set(workspace.scroll_target.as_ref().map(|(_, index)| *index));
        (opacity, underline_left)
    }

    pub(in crate::ui::shell) fn render_tabs(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        crate::ui::count_render!(crate::ui::redraw_budget::View::TabBar);
        let (opacity, underline_left) = self.tab_underline(window, cx);
        let workspace = &mut self.workspace_shell;
        let model = &workspace.model;
        let remembered = model.active();
        let active = remembered.filter(|_| self.state.route == NavRoute::Workspace);
        let mut strip = div()
            .id("workspace-tabs")
            .debug_selector(|| "workspace-tabs".into())
            .h_full()
            .flex()
            .overflow_x_scroll()
            .track_scroll(&workspace.tab_scroll);
        for (index, tab) in model.tabs().iter().enumerate() {
            let is_active = Some(tab) == active;
            let focus_tab = tab.clone();
            let close_tab = tab.clone();
            let session = tab.session_id().and_then(|id| model.session_record(id));
            let foreign = session.and_then(|session| {
                (Some(session.workspace_id.as_str()) != model.current())
                    .then(|| model.workspace(&session.workspace_id))
                    .flatten()
            });
            let title = tab_title(tab, session.map(|session| &**session));
            let mut label = div()
                .id(("tab-label", index))
                .debug_selector(|| format!("tab-label-{index}"))
                .keyboard_control()
                .flex_1()
                .min_w(px(0.0))
                .h_full()
                .flex()
                .flex_col()
                .justify_center()
                .cursor_pointer()
                .on_click(cx.listener(move |shell, _, _, cx| {
                    shell.change_workspace_tabs(cx, |model| model.open(focus_tab.clone()));
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(unit(7.0))
                        .children(matches!(tab, Tab::Diff { .. }).then(|| {
                            icon(
                                IconName::FileDiff,
                                if is_active {
                                    colors::TEXT
                                } else {
                                    colors::TEXT_2
                                },
                            )
                            .size(unit(12.0))
                            .flex_shrink_0()
                        }))
                        .child(div().min_w(px(0.0)).truncate().child(title)),
                )
                .children(foreign.map(|ws| {
                    div()
                        .truncate()
                        .text_size(unit(10.0))
                        .line_height(unit(13.0))
                        .font_family(self.fonts.mono.clone())
                        .font_features(crate::theme::mono_no_ligatures())
                        .text_color(workspace_color(&ws.id))
                        .child(ws.name.clone())
                }));
            if let Tab::Diff { path, .. } = tab {
                label = label
                    .font_family(self.fonts.mono.clone())
                    .font_features(crate::theme::mono_no_ligatures())
                    .text_size(unit(12.0))
                    .tooltip(sync_tooltip(path.clone().into()));
            }
            strip = strip.child(
                div()
                    .debug_selector(move || format!("tab-{index}"))
                    .relative()
                    .flex()
                    .items_center()
                    .gap(unit(4.0))
                    .w(unit(TAB_WIDTH))
                    .flex_shrink_0()
                    .px(unit(TAB_INSET))
                    .text_size(unit(13.0))
                    .text_color(
                        if is_active {
                            colors::TEXT
                        } else {
                            colors::TEXT_3
                        }
                        .to_hsla(),
                    )
                    .child(label)
                    .child(
                        div()
                            .id(("close-tab", index))
                            .debug_selector(|| format!("close-tab-{index}"))
                            .keyboard_control()
                            .cursor_pointer()
                            .px(unit(2.0))
                            .hover(|style| style.text_color(colors::TEXT.to_hsla()))
                            .on_click(cx.listener(move |shell, _, _, cx| {
                                if shell.workspace_shell.model.close(&close_tab) {
                                    shell.watch_selected_session(cx);
                                    shell.save_workspace_tabs();
                                    cx.notify();
                                }
                            }))
                            .child("×"),
                    )
                    .children((Some(tab) == remembered && opacity > 0.0).then(|| {
                        div()
                            .absolute()
                            .debug_selector(|| "tab-underline".into())
                            .bottom(px(0.0))
                            .left(unit(underline_left))
                            .w(unit(128.0))
                            .opacity(opacity)
                            .h(unit(2.0))
                            .bg(colors::TEXT.to_hsla())
                    })),
            );
        }
        let free_area = TitleBar::new(window, cx).drag_area("title-drag-tabs", window, cx);
        strip = strip.children(free_area.map(|area| area.flex_1().h_full()));
        div()
            .flex()
            .items_center()
            .border_b_1()
            .border_color(colors::BORDER_FAINT.to_hsla())
            .child(crate::ui::scrollbar::scrollbars_for(
                "workspace-tabs",
                crate::ui::scrollbar::ScrollSource::Handle(workspace.tab_scroll.clone()),
                TabViewport {
                    scroll: workspace.tab_scroll.clone(),
                    active: workspace.tab_active.clone(),
                    width: workspace.tab_viewport_width.clone(),
                    child: strip.flex_1().min_w_0().into_any_element(),
                },
            ))
            .child(self.panel_button(window, cx))
    }

    pub(super) fn render_selection_control(
        &self,
        session_id: &str,
        harness_icon: IconName,
        control: SelectionControl,
        selection: &SessionSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let menu = (session_id.to_owned(), control);
        let open = self.workspace_shell.selection_menu.as_ref() == Some(&menu);
        let label = control.label();
        let trigger =
            self.selection_trigger(session_id, harness_icon, control, selection, window, cx);
        let option_ids: Vec<String> = selection
            .available
            .iter()
            .map(|option| option.id.clone())
            .collect();
        let option_count = option_ids.len();
        let highlighted = self
            .workspace_shell
            .selection_index
            .min(option_count.saturating_sub(1));
        let key_session_id = session_id.to_owned();
        let mut anchor = div().relative().child(trigger).on_key_down(cx.listener(
            move |shell, event: &KeyDownEvent, window, cx| {
                if !open {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "escape" => {
                        shell.workspace_shell.selection_menu = None;
                        cx.notify();
                        cx.stop_propagation();
                        window.prevent_default();
                    }
                    "down" if option_count > 0 => {
                        let next = (highlighted + 1) % option_count;
                        shell.workspace_shell.selection_index = next;
                        shell.workspace_shell.selection_scroll.scroll_to_item(next);
                        cx.notify();
                        cx.stop_propagation();
                        window.prevent_default();
                    }
                    "up" if option_count > 0 => {
                        let previous = (highlighted + option_count - 1) % option_count;
                        shell.workspace_shell.selection_index = previous;
                        shell
                            .workspace_shell
                            .selection_scroll
                            .scroll_to_item(previous);
                        cx.notify();
                        cx.stop_propagation();
                        window.prevent_default();
                    }
                    "enter" | "space" => {
                        if let Some(id) = option_ids.get(highlighted).cloned() {
                            shell.workspace_shell.selection_menu = None;
                            shell.workspace_shell.selection_index = 0;
                            shell.switch_selection(key_session_id.clone(), control, id, cx);
                            if let Some(focus) =
                                shell.workspace_shell.sessions.draft_focus(&key_session_id)
                            {
                                window.focus(&focus, cx);
                            }
                            cx.stop_propagation();
                            window.prevent_default();
                        }
                    }
                    _ => {}
                }
            },
        ));
        if open {
            let list_name = format!("session-selection-options-{label}");
            let mut list = div()
                .id(gpui::SharedString::from(list_name.clone()))
                .flex()
                .flex_col()
                .gap(unit(1.0));
            for (index, option) in selection.available.iter().enumerate() {
                let id = option.id.clone();
                let name = option.name.clone();
                let current = option.id == selection.current_id;
                let selector = format!("session-option-{label}-{id}");
                let session_id = session_id.to_owned();
                list = list.child(
                    div()
                        .id(gpui::ElementId::named_usize(
                            match control {
                                SelectionControl::Model => "session-model-option",
                                SelectionControl::Mode => "session-mode-option",
                            },
                            index,
                        ))
                        .debug_selector(move || selector)
                        .keyboard_control()
                        .cursor_pointer()
                        .h(unit(30.0))
                        .px(unit(10.0))
                        .rounded(unit(8.0))
                        .flex()
                        .items_center()
                        .bg(if index == highlighted {
                            colors::BG_HOVER.to_hsla()
                        } else {
                            colors::TRANSPARENT.to_hsla()
                        })
                        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                        .child(if current { format!("✓ {name}") } else { name })
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            shell.switch_selection(session_id.clone(), control, id.clone(), cx);
                        })),
                );
            }
            let popover = div()
                .id(gpui::SharedString::from(format!(
                    "session-selection-{label}"
                )))
                .debug_selector(move || format!("session-selection-{label}"))
                .on_mouse_down_out(cx.listener(|shell, _, _, cx| {
                    if shell.workspace_shell.selection_menu.take().is_some() {
                        cx.notify();
                    }
                }))
                .absolute()
                .left(unit(0.0))
                .bottom(unit(34.0))
                .w(unit(220.0))
                .p(unit(5.0))
                .flex()
                .flex_col()
                .child(crate::ui::scrollbar::scrollbars_for(
                    list_name,
                    crate::ui::scrollbar::ScrollSource::Handle(
                        self.workspace_shell.selection_scroll.clone(),
                    ),
                    list.max_h(unit(220.0))
                        .overflow_y_scroll()
                        .track_scroll(&self.workspace_shell.selection_scroll),
                ));
            anchor = anchor.child(crate::ui::layers::Layer::Popover.raise(
                crate::ui::components::Popover(
                    match control {
                        SelectionControl::Model => "model-entry",
                        SelectionControl::Mode => "mode-entry",
                    },
                    popover,
                ),
            ));
        }
        anchor
    }

    fn selection_trigger(
        &self,
        session_id: &str,
        harness_icon: IconName,
        control: SelectionControl,
        selection: &SessionSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl gpui::IntoElement + use<> {
        let menu = (session_id.to_owned(), control);
        let open = self.workspace_shell.selection_menu.as_ref() == Some(&menu);
        let label = control.label();
        let current = Self::selection_display_name(selection);
        let current_selector = format!("session-current-{label}-{}", selection.current_id);
        let current_label_selector = format!("session-current-label-{current}");
        let mut button = shared_button(label, Button::Quiet, true, window, cx)
            .debug_selector(move || format!("session-select-{label}"))
            .h(unit(28.0))
            .px(unit(11.0))
            .rounded_full()
            .gap(unit(5.0));
        if control == SelectionControl::Model {
            button =
                button.child(div().debug_selector(|| "session-model-icon".into()).child(
                    crate::ui::components::icon(harness_icon, colors::TEXT_2).size(unit(12.0)),
                ));
        }
        button
            .child(
                div()
                    .id("current-choice")
                    .debug_selector(move || current_selector)
                    .child(
                        div()
                            .debug_selector(move || current_label_selector.clone())
                            .child(format!("{current} ▾")),
                    ),
            )
            .on_click(cx.listener(move |shell, _, _, cx| {
                shell.workspace_shell.selection_menu = (!open).then(|| menu.clone());
                shell.workspace_shell.selection_index = 0;
                shell.workspace_shell.selection_scroll = ScrollHandle::new();
                cx.notify();
            }))
    }
}
