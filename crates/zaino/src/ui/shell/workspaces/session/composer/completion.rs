use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CommandCompletion {
    name: String,
    source: String,
    description: Option<String>,
}

pub(super) enum CompletionItem {
    Path(zaino_protocol::PathCompletion),
    Command(CommandCompletion),
}

impl ZainoShell {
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
        if draft.suggestions.is_empty() {
            return None;
        }
        let is_path_menu = matches!(draft.suggestions.first(), Some(CompletionItem::Path(_)));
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
        for (i, item) in draft.suggestions.iter().enumerate() {
            let id = session.id.clone();
            match item {
                CompletionItem::Path(item) => {
                    let path = item.path.clone();
                    let label = match item.kind {
                        zaino_protocol::PathKind::File => path.clone(),
                        zaino_protocol::PathKind::Directory => format!("{path}/"),
                    };
                    menu = menu.child(
                        div()
                            .id(("path", i))
                            .debug_selector(|| format!("completion-{path}"))
                            .keyboard_control()
                            .cursor_pointer()
                            .rounded(unit(8.))
                            .px(unit(8.))
                            .py(unit(5.))
                            .text_size(unit(12.))
                            .hover(|s| s.bg(colors::BG_HOVER.to_hsla()))
                            .child(label)
                            .on_click(cx.listener(move |shell, _, window, cx| {
                                shell.insert_path_completion(&id, &path, window, cx);
                            })),
                    );
                }
                CompletionItem::Command(cmd) => {
                    let name = cmd.name.clone();
                    let source = cmd.source.clone();
                    let insert = format!("/{name}");
                    let selector_name = insert.clone();
                    let selector_source = format!("completion-source-/{name}-{source}");
                    menu = menu.child(
                        div()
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
                            .gap(unit(12.))
                            .hover(|s| s.bg(colors::BG_HOVER.to_hsla()))
                            .child(insert.clone())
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
