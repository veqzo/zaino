use std::time::Instant;

use gpui::{
    Context, Div, InteractiveElement as _, ParentElement as _, StatefulInteractiveElement as _,
    Styled as _, Window, div,
};
use zaino_protocol::{
    PromptId, SessionCancelParams, SessionDto, SessionPromptParams, SessionStateKind,
};

use super::motion_enabled;
use super::timeline::HarnessCommand;
use super::{ZainoShell, harness_display_name};
use crate::assets::IconName;
use crate::model::progress::SessionProgressView;
use crate::theme::{colors, unit};
use crate::ui::components::{Button, button as shared_button, context_chip, icon};
use crate::ui::{KeyboardControl as _, progress_pill, text_input::session_composer_field};

mod dock;

#[derive(Clone, Debug, PartialEq, Eq)]
struct CommandCompletion {
    name: String,
    source: String,
    description: Option<String>,
}

enum CompletionItem {
    Path(zaino_protocol::PathCompletion),
    Command(CommandCompletion),
}

#[derive(Default)]
pub(super) struct Draft {
    pub(super) focus: Option<gpui::FocusHandle>,
    text: String,
    sending: bool,
    cancelling: bool,
    /// Client-generated ID for the current draft. Kept across retries of the
    /// same text and cleared when the text changes or the prompt is accepted.
    prompt_id: Option<PromptId>,
    /// True after a send ended with a timeout or lost connection, so a late
    /// `PromptSubmitted` event without a `prompt_id` can still clear the draft.
    delivery_unknown: bool,
    paths: Vec<zaino_protocol::PromptPath>,
    suggestions: Vec<CompletionItem>,
    fragment: std::ops::Range<usize>,
    query: Option<tokio::task::AbortHandle>,
}

impl Draft {
    pub(super) fn stop_completion(&mut self) {
        if let Some(task) = self.query.take() {
            task.abort();
        }
        self.suggestions.clear();
    }

    #[cfg(test)]
    pub(super) fn text(&self) -> &str {
        &self.text
    }

    pub(super) fn clear_sent(&mut self) {
        self.stop_completion();
        self.paths.clear();
        self.text.clear();
        self.prompt_id = None;
        self.delivery_unknown = false;
        self.sending = false;
    }

    pub(super) fn clear_if_confirmed(&mut self, text: &str, prompt_id: Option<&PromptId>) {
        let same_id = prompt_id.is_some() && self.prompt_id.as_ref() == prompt_id;
        let legacy_match = prompt_id.is_none() && self.delivery_unknown;
        if (same_id || legacy_match) && self.text == text {
            self.clear_sent();
        }
    }

    fn edit(&mut self, text: &str, caret: usize) {
        self.stop_completion();
        if text != self.text {
            self.prompt_id = None;
            self.delivery_unknown = false;
        }
        // Keep links outside the edit, adjusting byte offsets after insertions.
        let prefix = self
            .text
            .bytes()
            .zip(text.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        let suffix = self
            .text
            .bytes()
            .rev()
            .zip(text.bytes().rev())
            .take_while(|(a, b)| a == b)
            .count()
            .min(self.text.len().min(text.len()) - prefix);
        self.paths.retain_mut(|p| {
            if p.start + p.path.len() <= prefix {
                return true;
            }
            if p.start < self.text.len() - suffix {
                return false;
            }
            p.start = text.len() - (self.text.len() - p.start);
            true
        });
        text.clone_into(&mut self.text);
        let before = &text[..caret];
        let start = before.trim_end_matches(|c: char| !c.is_whitespace()).len();
        self.fragment = start..caret;
    }
}

impl Drop for Draft {
    fn drop(&mut self) {
        self.stop_completion();
    }
}

impl ZainoShell {
    pub(in crate::ui::shell) fn unsent_session_count(&self) -> usize {
        self.workspace_shell
            .sessions
            .drafts
            .values()
            .filter(|draft| !draft.sending && !draft.text.trim().is_empty())
            .count()
    }

    pub(in crate::ui::shell) fn offline_draft(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        now: Instant,
    ) -> Option<Div> {
        if self.state.route != crate::model::NavRoute::Workspace {
            return None;
        }
        let super::Tab::Session(id) = self.workspace_shell.model.active()?.clone() else {
            return None;
        };
        let session = SessionDto::clone(self.workspace_shell.model.session(&id)?);
        if session.read_only || session.archived {
            return None;
        }
        Some(self.render_composer(&session, window, cx, now))
    }

    pub(in crate::ui::shell::workspaces) fn render_composer(
        &mut self,
        session: &SessionDto,
        window: &mut Window,
        cx: &mut Context<Self>,
        now: Instant,
    ) -> Div {
        crate::ui::count_render!(crate::ui::redraw_budget::View::Composer);
        let dock = div()
            .w_full()
            .max_w(unit(660.0))
            .px(unit(20.0))
            .pb(unit(14.0));
        if session.read_only || session.archived {
            return dock.text_color(colors::TEXT_MUTED.to_hsla()).child(
                session
                    .read_only_reason
                    .as_deref()
                    .unwrap_or("This Session is read-only.")
                    .to_owned(),
            );
        }
        if !self.connection.is_connected() {
            let Some(draft) = self.workspace_shell.sessions.drafts.get(&session.id) else {
                return dock;
            };
            let Some(focus) = &draft.focus else {
                return dock;
            };
            return dock::disabled_composer(dock, &draft.text, focus, window);
        }
        let context_row = self.composer_context_row(session, window, cx, now);
        let Some(draft) = self.workspace_shell.sessions.drafts.get(&session.id) else {
            return dock;
        };
        let Some(focus) = &draft.focus else {
            return dock;
        };
        let active = turn_active(session.state);
        let id = session.id.clone();
        let change_shell = cx.weak_entity();
        let change_id = id.clone();
        let submit_shell = cx.weak_entity();
        let submit_id = id.clone();
        let dismiss_id = id.clone();
        let field = session_composer_field(
            div()
                .id("session-composer")
                .capture_key_down(|event, _, cx| {
                    if event.is_held
                        && event.keystroke.key == "enter"
                        && !event.keystroke.modifiers.shift
                    {
                        cx.stop_propagation();
                    }
                })
                .on_key_down(
                    cx.listener(move |shell, event: &gpui::KeyDownEvent, window, cx| {
                        if event.keystroke.key == "escape" {
                            shell.dismiss_completion(&dismiss_id, window, cx);
                            cx.stop_propagation();
                        }
                    }),
                )
                .debug_selector(|| "session-composer".into())
                .track_focus(focus)
                .w_full()
                .min_w(unit(0.0))
                .text_size(unit(13.0)),
            &draft.text,
            focus,
            move |text, caret, _, cx| {
                drop(change_shell.update(cx, |shell, cx| {
                    shell.edit_prompt(&change_id, text, caret, cx);
                }));
            },
            move |_, cx| {
                drop(submit_shell.update(cx, |shell, cx| shell.send_prompt(&submit_id, cx)));
            },
        );
        let cancelling = draft.cancelling;
        let enabled = !draft.sending && !draft.text.trim().is_empty();
        let action = if active {
            let mut button = shared_button("session-cancel", Button::Primary, true, window, cx)
                .debug_selector(|| "session-cancel".into())
                .size(unit(30.0))
                .rounded_full()
                .p(unit(0.0))
                .child(
                    div()
                        .debug_selector(|| "session-cancel-icon".into())
                        .size(unit(10.0))
                        .rounded(unit(2.0))
                        .bg(colors::PRIMARY_FG.to_hsla()),
                )
                .on_click(cx.listener(move |shell, _, _, cx| {
                    shell.cancel_turn(&id, cx);
                }));
            if cancelling {
                button = button.opacity(0.6);
            }
            button
        } else {
            let mut button = shared_button(
                "session-send",
                if enabled {
                    Button::Primary
                } else {
                    Button::Quiet
                },
                true,
                window,
                cx,
            )
            .debug_selector(|| "session-send".into())
            .size(unit(30.0))
            .rounded_full()
            .p(unit(0.0))
            .child(
                div().debug_selector(|| "session-send-icon".into()).child(
                    icon(
                        IconName::Send,
                        if enabled {
                            colors::PRIMARY_FG
                        } else {
                            colors::TEXT_MUTED
                        },
                    )
                    .size(unit(16.0)),
                ),
            )
            .on_click(cx.listener(move |shell, _, _, cx| {
                shell.send_prompt(&id, cx);
            }));
            if !enabled {
                button = button.bg(colors::BG_HOVER.to_hsla());
            }
            button
        };
        dock.child(context_row)
            .children(self.completion_menu(session, draft, window, cx))
            .child(
                dock::composer_surface(window).child(field).child(
                    div()
                        .flex()
                        .items_center()
                        .gap(unit(6.0))
                        .child(self.render_session_selections(session, window, cx))
                        .child(div().flex_1())
                        .child(action),
                ),
            )
    }

    fn composer_context_row(
        &mut self,
        session: &SessionDto,
        window: &Window,
        cx: &mut Context<Self>,
        now: Instant,
    ) -> Div {
        let title = session.title.clone().unwrap_or_else(|| session.id.clone());
        let view = SessionProgressView::from_session(
            session.progress.as_ref(),
            session.state,
            &title,
            self.clock.read(cx).millis(now),
            self.show_github_tickets(cx),
        );
        let animate = motion_enabled(window, cx);
        self.workspace_shell
            .sessions
            .progress_pill
            .prepare(&session.id, &view.step, animate, now);
        let pill = progress_pill::render_progress_pill(
            &view,
            &self.workspace_shell.sessions.progress_pill,
            &crate::ui::relative_clock::TicketTime(
                self.clock.clone(),
                session
                    .progress
                    .as_ref()
                    .and_then(|p| p.github.last_updated_ms),
            ),
            &self.fonts,
            now,
            window,
        );
        let pill = if view.shows_pill() {
            let open_id = session.id.clone();
            let clickable = view.ticket.has_binding() || view.step.has_step();
            let pill = if clickable {
                pill.cursor_pointer()
                    .keyboard_control()
                    .on_click(
                        cx.listener(move |shell, event: &gpui::ClickEvent, window, cx| {
                            shell.open_ticket_details(
                                &open_id,
                                crate::ui::views::ticket_details::TicketDetailsAnchor::Pill,
                                event.position(),
                                window,
                                cx,
                            );
                        }),
                    )
            } else {
                pill
            };
            Some(pill)
        } else {
            None
        };
        div()
            .flex()
            .items_center()
            .gap(unit(8.0))
            .mb(unit(8.0))
            .children(self.branch_chip(session))
            .children(pill)
            .children(self.diff_pill(cx))
    }

    fn branch_chip(&self, session: &SessionDto) -> Option<gpui::Stateful<Div>> {
        let workspace = self
            .workspace_shell
            .model
            .workspace(&session.workspace_id)?;
        let branch = workspace.branch.as_ref()?;
        let color = super::super::workspace_color(&workspace.id);
        let initial = workspace
            .name
            .chars()
            .next()
            .map_or_else(String::new, |ch| ch.to_uppercase().collect::<String>());
        Some(
            context_chip("composer-branch-chip")
                .debug_selector(|| "composer-branch-chip".into())
                .flex_shrink_0()
                .child(
                    div()
                        .size(unit(18.0))
                        .rounded(unit(6.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(unit(10.5))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .bg(gpui::Hsla { a: 0.15, ..color })
                        .text_color(color)
                        .child(initial),
                )
                .child(icon(IconName::Branch, colors::TEXT_MUTED).size(unit(12.0)))
                .child(
                    div()
                        .font_family(self.fonts.mono.clone())
                        .font_features(crate::theme::mono_no_ligatures())
                        .text_size(unit(11.5))
                        .text_color(colors::TEXT_2.to_hsla())
                        .child(branch.clone()),
                ),
        )
    }

    pub(in crate::ui::shell) fn edit_prompt(
        &mut self,
        id: &str,
        text: &str,
        caret: usize,
        cx: &mut Context<Self>,
    ) {
        let (fragment, resize) = {
            let Some(draft) = self.workspace_shell.sessions.drafts.get_mut(id) else {
                return;
            };
            let resize = !draft.suggestions.is_empty()
                || draft.text.split('\n').take(5).count() != text.split('\n').take(5).count();
            draft.edit(text, caret);
            (draft.fragment.clone(), resize)
        };
        self.notify_composer(resize, cx);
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
            let harness_label = harness_display_name(&session.harness);
            let suggestions = matching_commands(query, harness_commands, harness_label)
                .into_iter()
                .map(CompletionItem::Command)
                .collect();
            if let Some(draft) = self.workspace_shell.sessions.drafts.get_mut(id) {
                draft.suggestions = suggestions;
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
            let Ok(Ok(reply)) = task.await else { return };
            drop(this.update(cx, |shell, cx| {
                if let Some(draft) = shell.workspace_shell.sessions.drafts.get_mut(&id)
                    && draft
                        .query
                        .as_ref()
                        .is_some_and(|handle| handle.id() == task_id)
                {
                    draft.suggestions = reply.paths.into_iter().map(CompletionItem::Path).collect();
                    shell.notify_composer(true, cx);
                }
            }));
        })
        .detach();
    }

    fn dismiss_completion(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(draft) = self.workspace_shell.sessions.drafts.get_mut(id)
            && !draft.suggestions.is_empty()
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
    fn completion_menu(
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
                                if let Some(draft) =
                                    shell.workspace_shell.sessions.drafts.get_mut(&id)
                                {
                                    let start = draft.fragment.start;
                                    let mut text = draft.text.clone();
                                    text.replace_range(draft.fragment.clone(), &path);
                                    draft.edit(&text, start + path.len());
                                    draft.paths.push(zaino_protocol::PromptPath {
                                        start,
                                        path: path.clone(),
                                    });
                                    draft.paths.sort_by_key(|p| p.start);
                                    if let Some(focus) = &draft.focus {
                                        window.focus(focus, cx);
                                    }
                                    cx.notify();
                                }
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
                                if let Some(draft) =
                                    shell.workspace_shell.sessions.drafts.get_mut(&id)
                                {
                                    let start = draft.fragment.start;
                                    let mut text = draft.text.clone();
                                    text.replace_range(draft.fragment.clone(), &insert);
                                    draft.edit(&text, start + insert.len());
                                    if let Some(focus) = &draft.focus {
                                        window.focus(focus, cx);
                                    }
                                    cx.notify();
                                }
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

    fn send_prompt(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(session) = self.workspace_shell.model.session(id) else {
            return;
        };
        let Some(draft) = self.workspace_shell.sessions.drafts.get_mut(id) else {
            return;
        };
        if session.archived || session.read_only || draft.sending || draft.text.trim().is_empty() {
            return;
        }
        let permission = session.state == SessionStateKind::NeedsYou
            || self
                .workspace_shell
                .sessions
                .timelines
                .get(id)
                .is_some_and(|timeline| timeline.pending_permissions().next().is_some());
        if permission || turn_active(session.state) {
            let message = if permission {
                "Answer the permission request first."
            } else {
                "The agent is working. Send the message when it is done, or stop it."
            };
            self.show_toast(message, false, cx);
            return;
        }
        draft.stop_completion();
        draft.sending = true;
        draft.delivery_unknown = false;
        if draft.prompt_id.is_none() {
            draft.prompt_id = generate_prompt_id();
        }
        let prompt_id = draft.prompt_id.clone();
        let id = id.to_owned();
        let sent = draft.text.clone();
        let params = SessionPromptParams {
            session_id: id.clone(),
            text: sent.clone(),
            paths: draft.paths.clone(),
            prompt_id,
        };
        let request = self
            .tokio_rt
            .spawn(async move { client.session_prompt(params).await });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = request.await;
            drop(this.update(cx, |shell, cx| {
                if let Some(draft) = shell.workspace_shell.sessions.drafts.get_mut(&id) {
                    draft.sending = false;
                    match &result {
                        Ok(Ok(_)) if draft.text == sent => draft.clear_sent(),
                        Ok(Err(err)) if is_unknown_delivery(err) && draft.text == sent => {
                            draft.delivery_unknown = true;
                        }
                        _ => {}
                    }
                }
                match result {
                    Ok(Ok(reply)) => shell.workspace_shell.model.refresh_session(reply.session),
                    Ok(Err(err)) => shell.show_toast(prompt_error(err), true, cx),
                    Err(err) => shell.show_toast(err.to_string(), true, cx),
                }
                cx.notify();
            }));
        })
        .detach();
    }

    fn cancel_turn(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(session) = self.workspace_shell.model.session(id) else {
            return;
        };
        let Some(draft) = self.workspace_shell.sessions.drafts.get_mut(id) else {
            return;
        };
        if !turn_active(session.state) || draft.cancelling {
            return;
        }
        draft.cancelling = true;
        let id = id.to_owned();
        let params = SessionCancelParams {
            session_id: id.clone(),
        };
        let request = self
            .tokio_rt
            .spawn(async move { client.session_cancel(params).await });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = request.await;
            drop(this.update(cx, |shell, cx| {
                match result {
                    Ok(Ok(reply)) => shell.workspace_shell.model.refresh_session(reply.session),
                    Ok(Err(err)) => shell.show_toast(err.to_string(), true, cx),
                    Err(err) => shell.show_toast(err.to_string(), true, cx),
                }
                if let Some(draft) = shell.workspace_shell.sessions.drafts.get_mut(&id) {
                    draft.cancelling = false;
                }
                cx.notify();
            }));
        })
        .detach();
    }
}

fn generate_prompt_id() -> Option<PromptId> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut bytes = [0u8; 16];
    if let Err(err) = getrandom::fill(&mut bytes) {
        tracing::warn!(%err, "failed to generate prompt ID");
        return None;
    }
    let mut hex = String::with_capacity(32);
    for byte in bytes {
        hex.push(HEX[(byte >> 4) as usize] as char);
        hex.push(HEX[(byte & 0x0f) as usize] as char);
    }
    PromptId::new(hex)
}

fn is_unknown_delivery(error: &crate::daemon_client::DaemonClientError) -> bool {
    matches!(
        error,
        crate::daemon_client::DaemonClientError::Timeout { .. }
            | crate::daemon_client::DaemonClientError::Transport { .. }
    )
}

fn prompt_error(error: crate::daemon_client::DaemonClientError) -> String {
    match error {
        crate::daemon_client::DaemonClientError::RequestTooLarge { size, limit, .. } => {
            format!("The message is too large ({size} bytes; the limit is {limit} bytes).")
        }
        crate::daemon_client::DaemonClientError::Timeout { operation } => {
            match zaino_protocol::method_rule(&operation) {
                Some(rule) => format!(
                    "Timed out waiting for a reply. {}",
                    rule.repeat.timeout_message()
                ),
                None => "Timed out waiting for a reply.".to_owned(),
            }
        }
        crate::daemon_client::DaemonClientError::Transport { .. } => {
            "Connection lost before a reply arrived. The prompt may already be running. Check the Session before sending again.".to_owned()
        }
        other => other.to_string(),
    }
}

fn turn_active(state: SessionStateKind) -> bool {
    matches!(
        state,
        SessionStateKind::Running | SessionStateKind::WaitingForReply | SessionStateKind::NeedsYou
    )
}

fn matching_commands(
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
