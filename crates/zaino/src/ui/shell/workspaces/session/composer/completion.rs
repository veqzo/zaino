use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CommandCompletion {
    name: String,
    source: String,
    description: Option<String>,
}

#[derive(Clone)]
pub(super) enum CompletionItem {
    Path(zaino_protocol::PathCompletion),
    Command(CommandCompletion),
}

enum CompletionKey {
    Dismiss,
    Move,
    Insert(CompletionItem),
}

impl ZainoShell {
    pub(super) fn refresh_completion(
        &mut self,
        id: &str,
        text: &str,
        fragment: std::ops::Range<usize>,
        cx: &mut Context<Self>,
    ) {
        if let Some(query) = text[fragment.clone()].strip_prefix('/') {
            let Some(session) = self.workspace_shell.model.session(id) else {
                return;
            };
            let harness_commands = if self.connection.is_connected() {
                self.workspace_shell
                    .sessions
                    .timelines
                    .get(id)
                    .map_or([].as_slice(), |timeline| timeline.commands.as_slice())
            } else {
                &[]
            };
            let harness_label = super::super::harness_display_name(&session.harness);
            let suggestions = matching_commands(query, harness_commands, harness_label)
                .into_iter()
                .map(CompletionItem::Command)
                .collect();
            if let Some(draft) = self.workspace_shell.sessions.drafts.get_mut(id) {
                draft.suggestions = suggestions;
                draft.completion_selection = 0;
                draft.completion_error = None;
                self.notify_composer(true, cx);
            }
            return;
        }
        let Some(query) = text[fragment].strip_prefix('@') else {
            return;
        };
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(session) = self.workspace_shell.model.session(id) else {
            return;
        };
        self.workspace_shell.sessions.completion_workspace = Some(session.workspace_id.clone());
        let params = zaino_protocol::CompletePathsParams {
            workspace_id: session.workspace_id.clone(),
            query: Some(query.into()),
        };
        let task = self.tokio_rt.spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(80)).await;
            client.complete_paths(params).await
        });
        let Some(draft) = self.workspace_shell.sessions.drafts.get_mut(id) else {
            return;
        };
        draft.query = Some(task.abort_handle());
        let id = id.to_owned();
        cx.spawn(async move |this, cx| {
            let task_id = task.id();
            let result = task.await;
            drop(this.update(cx, |shell, cx| {
                let Some(draft) = shell.workspace_shell.sessions.drafts.get_mut(&id) else {
                    return;
                };
                if draft
                    .query
                    .as_ref()
                    .is_none_or(|handle| handle.id() != task_id)
                {
                    return;
                }
                match result {
                    Ok(Ok(reply)) => {
                        draft.suggestions =
                            reply.paths.into_iter().map(CompletionItem::Path).collect();
                        draft.completion_selection = 0;
                        draft.completion_error = None;
                    }
                    Ok(Err(error)) => {
                        draft.suggestions.clear();
                        draft.completion_selection = 0;
                        draft.completion_error = Some(error.to_string());
                    }
                    Err(error) => {
                        draft.suggestions.clear();
                        draft.completion_selection = 0;
                        draft.completion_error = Some(error.to_string());
                    }
                }
                shell.notify_composer(true, cx);
            }));
        })
        .detach();
    }

    pub(super) fn dismiss_completion(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.workspace_shell.sessions.drafts.get_mut(id)
            && draft.has_completion_menu()
        {
            draft.stop_completion();
            if let Some(focus) = &draft.focus {
                window.focus(focus, cx);
                // Keeps focus in the composer; the clicked element still gets the click.
                window.prevent_default();
            }
            cx.notify();
        }
    }

    pub(super) fn handle_completion_key(
        &mut self,
        id: &str,
        key: &gpui::Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let modifiers = key.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform {
            return false;
        }
        let effect = {
            let Some(draft) = self.workspace_shell.sessions.drafts.get_mut(id) else {
                return false;
            };
            if !draft.has_completion_menu() {
                return false;
            }
            match key.key.as_str() {
                "escape" => Some(CompletionKey::Dismiss),
                "up" | "down" if !draft.suggestions.is_empty() => {
                    let count = draft.suggestions.len();
                    let delta = if key.key == "down" { 1 } else { count - 1 };
                    draft.completion_selection = (draft.completion_selection + delta) % count;
                    Some(CompletionKey::Move)
                }
                "enter" | "tab" if !modifiers.shift && !draft.suggestions.is_empty() => {
                    let selected = draft.completion_selection.min(draft.suggestions.len() - 1);
                    draft
                        .suggestions
                        .get(selected)
                        .cloned()
                        .map(CompletionKey::Insert)
                }
                _ => None,
            }
        };
        match effect {
            Some(CompletionKey::Dismiss) => {
                self.dismiss_completion(id, window, cx);
                true
            }
            Some(CompletionKey::Move) => {
                self.notify_composer(false, cx);
                true
            }
            Some(CompletionKey::Insert(item)) => {
                self.insert_completion(id, item, window, cx);
                true
            }
            None => false,
        }
    }

    pub(super) fn accept_completion(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let item = self
            .workspace_shell
            .sessions
            .drafts
            .get(id)
            .and_then(|draft| {
                let selected = draft
                    .completion_selection
                    .min(draft.suggestions.len().checked_sub(1)?);
                draft.suggestions.get(selected).cloned()
            });
        let Some(item) = item else {
            return false;
        };
        self.insert_completion(id, item, window, cx);
        true
    }

    fn insert_completion(
        &mut self,
        id: &str,
        item: CompletionItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match item {
            CompletionItem::Path(path) => {
                self.insert_path_completion(id, &path.path, window, cx);
            }
            CompletionItem::Command(command) => {
                let insert = format!("/{}", command.name);
                self.insert_command_completion(id, &insert, window, cx);
            }
        }
    }

    fn insert_path_completion(
        &mut self,
        id: &str,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((focus, fragment)) =
            self.workspace_shell
                .sessions
                .drafts
                .get_mut(id)
                .and_then(|draft| {
                    let focus = draft.focus.clone()?;
                    let fragment = draft.fragment.clone();
                    let start = fragment.start;
                    let mut text = draft.text.clone();
                    text.replace_range(fragment.clone(), path);
                    draft.edit(&text, start + path.len(), ChangeOrigin::Edit);
                    draft.paths.push(zaino_protocol::PromptPath {
                        start,
                        path: path.to_owned(),
                    });
                    draft.paths.sort_by_key(|p| p.start);
                    Some((focus, fragment))
                })
        else {
            return;
        };
        window.focus(&focus, cx);
        crate::ui::text_input::apply_owner_edit(&focus, fragment, path, window, cx);
        cx.notify();
    }

    fn insert_command_completion(
        &mut self,
        id: &str,
        insert: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((focus, fragment)) =
            self.workspace_shell
                .sessions
                .drafts
                .get_mut(id)
                .and_then(|draft| {
                    let focus = draft.focus.clone()?;
                    let fragment = draft.fragment.clone();
                    let start = fragment.start;
                    let mut text = draft.text.clone();
                    text.replace_range(fragment.clone(), insert);
                    draft.edit(&text, start + insert.len(), ChangeOrigin::Edit);
                    Some((focus, fragment))
                })
        else {
            return;
        };
        window.focus(&focus, cx);
        crate::ui::text_input::apply_owner_edit(&focus, fragment, insert, window, cx);
        cx.notify();
    }

    pub(super) fn completion_menu(
        &self,
        session: &SessionDto,
        draft: &Draft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Deferred> {
        let error = draft.completion_error.clone();
        if draft.suggestions.is_empty() && error.is_none() {
            return None;
        }
        let is_path_menu =
            error.is_some() || matches!(draft.suggestions.first(), Some(CompletionItem::Path(_)));
        if is_path_menu && !self.connection.is_connected() {
            return None;
        }
        let dismiss_id = session.id.clone();
        let mut menu = div()
            .id("path-menu")
            .on_mouse_down_out(cx.listener(move |shell, _, window, cx| {
                shell.dismiss_completion(&dismiss_id, window, cx);
            }))
            .overflow_y_scroll()
            .max_h(unit(180.))
            .p(crate::theme::unit(5.));
        if is_path_menu
            && self
                .workspace_shell
                .sessions
                .is_completion_degraded(&session.workspace_id)
        {
            menu = menu.child(
                div()
                    .debug_selector(|| "completion-degraded-notice".into())
                    .px(unit(8.))
                    .py(unit(4.))
                    .text_size(unit(11.))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child("File watch degraded; results refresh every 2 s."),
            );
        }
        if let Some(reason) = error {
            let selector = format!("completion-error-{reason}");
            menu = menu.child(
                div()
                    .debug_selector(move || selector.clone())
                    .px(unit(8.))
                    .py(unit(4.))
                    .text_size(unit(11.))
                    .text_color(colors::DANGER.to_hsla())
                    .child(reason),
            );
        }
        let selected = draft
            .completion_selection
            .min(draft.suggestions.len().saturating_sub(1));
        for (i, item) in draft.suggestions.iter().enumerate() {
            let id = session.id.clone();
            let is_selected = i == selected;
            match item {
                CompletionItem::Path(item) => {
                    let path = item.path.clone();
                    let label = match item.kind {
                        zaino_protocol::PathKind::File => path.clone(),
                        zaino_protocol::PathKind::Directory => format!("{path}/"),
                    };
                    let row = div()
                        .id(("path", i))
                        .debug_selector(|| format!("completion-{path}"))
                        .keyboard_control()
                        .cursor_pointer()
                        .rounded(unit(8.))
                        .px(unit(8.))
                        .py(unit(5.))
                        .text_size(unit(12.));
                    let row = if is_selected {
                        row.bg(colors::BG_SELECTED.to_hsla())
                    } else {
                        row.hover(|s| s.bg(colors::BG_HOVER.to_hsla()))
                    };
                    menu = menu.child(row.child(label).on_click(cx.listener(
                        move |shell, _, window, cx| {
                            shell.insert_path_completion(&id, &path, window, cx);
                        },
                    )));
                }
                CompletionItem::Command(cmd) => {
                    let name = cmd.name.clone();
                    let source = cmd.source.clone();
                    let insert = format!("/{name}");
                    let selector_name = insert.clone();
                    let selector_source = format!("completion-source-/{name}-{source}");
                    let row = div()
                        .id(("command", i))
                        .debug_selector(move || format!("completion-{selector_name}"))
                        .keyboard_control()
                        .cursor_pointer()
                        .rounded(unit(8.))
                        .px(unit(8.))
                        .py(unit(5.))
                        .text_size(unit(12.))
                        .flex()
                        .justify_between()
                        .items_center()
                        .gap(unit(12.));
                    let row = if is_selected {
                        row.bg(colors::BG_SELECTED.to_hsla())
                    } else {
                        row.hover(|s| s.bg(colors::BG_HOVER.to_hsla()))
                    };
                    menu = menu.child(
                        row.child(insert.clone())
                            .child(
                                div()
                                    .debug_selector(move || selector_source.clone())
                                    .text_size(unit(11.))
                                    .text_color(colors::TEXT_MUTED.to_hsla())
                                    .child(source),
                            )
                            .on_click(cx.listener(move |shell, _, window, cx| {
                                shell.insert_command_completion(&id, &insert, window, cx);
                            })),
                    );
                }
            }
        }
        let scroll = window
            .use_keyed_state("path-menu-scroll", cx, |_, _| gpui::ScrollHandle::new())
            .read(cx)
            .clone();
        Some(
            crate::ui::layers::Layer::Popover.raise(crate::ui::scrollbar::scrollbars_for(
                "path-menu",
                crate::ui::scrollbar::ScrollSource::Handle(scroll.clone()),
                crate::ui::components::Popover("completion-entry", menu.track_scroll(&scroll)),
            )),
        )
    }
}

pub(super) fn matching_commands(
    query: &str,
    harness_commands: &[HarnessCommand],
    harness_label: &str,
) -> Vec<CommandCompletion> {
    let filter = query.to_lowercase();
    harness_commands
        .iter()
        .filter(|cmd| cmd.name.to_lowercase().contains(&filter))
        .map(|cmd| CommandCompletion {
            name: cmd.name.clone(),
            source: harness_label.to_owned(),
            description: cmd.description.clone(),
        })
        .collect()
}
