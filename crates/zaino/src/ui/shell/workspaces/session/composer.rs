use std::time::Instant;

use gpui::{
    Context, Div, InteractiveElement as _, ParentElement as _, StatefulInteractiveElement as _,
    Styled as _, Window, div,
};
use zaino_protocol::{
    PromptId, PromptMode, SessionCancelParams, SessionDto, SessionPromptParams, SessionStateKind,
};

use super::ZainoShell;
use super::motion_enabled;
use super::timeline::HarnessCommand;
use crate::assets::IconName;
use crate::model::progress::SessionProgressView;
use crate::theme::{colors, unit};
use crate::ui::components::{Button, button as shared_button, context_chip, icon};
use crate::ui::{
    KeyboardControl as _, progress_pill,
    text_input::{ChangeOrigin, session_composer_field},
};

mod attachment;
mod completion;
mod dock;

use attachment::Attachment;

#[derive(Default)]
pub(super) struct Draft {
    pub(super) focus: Option<gpui::FocusHandle>,
    text: String,
    sending: bool,
    attachment: Attachment,
    queued: Vec<SessionPromptParams>,
    cancelling: bool,
    /// Client-generated ID for the current draft. Kept across retries of the
    /// same text and cleared when the text changes or the prompt is accepted.
    prompt_id: Option<PromptId>,
    /// True after a send ended with a timeout or lost connection, so a late
    /// `PromptSubmitted` event without a `prompt_id` can still clear the draft.
    delivery_unknown: bool,
    paths: Vec<zaino_protocol::PromptPath>,
    path_undo: Vec<Vec<zaino_protocol::PromptPath>>,
    path_redo: Vec<Vec<zaino_protocol::PromptPath>>,
    suggestions: Vec<completion::CompletionItem>,
    completion_selection: usize,
    completion_error: Option<String>,
    fragment: std::ops::Range<usize>,
    query: Option<tokio::task::AbortHandle>,
}

impl Draft {
    pub(super) fn stop_completion(&mut self) {
        if let Some(task) = self.query.take() {
            task.abort();
        }
        self.suggestions.clear();
        self.completion_selection = 0;
        self.completion_error = None;
    }

    pub(super) fn has_completion_menu(&self) -> bool {
        !self.suggestions.is_empty() || self.completion_error.is_some()
    }

    #[cfg(test)]
    pub(super) fn text(&self) -> &str {
        &self.text
    }

    pub(super) fn clear_sent(&mut self) {
        self.stop_completion();
        self.paths.clear();
        self.path_undo.clear();
        self.path_redo.clear();
        self.text.clear();
        self.attachment = Attachment::Empty;
        self.prompt_id = None;
        self.delivery_unknown = false;
        self.sending = false;
    }

    pub(super) fn clear_if_confirmed(&mut self, text: &str, prompt_id: Option<&PromptId>) {
        self.queued.retain(|item| {
            item.prompt_id.as_ref() != prompt_id
                || (prompt_id.is_none()
                    && zaino_protocol::upload::timeline_text(&item.text, &item.attachments) != text)
        });
        let same_id = prompt_id.is_some() && self.prompt_id.as_ref() == prompt_id;
        let legacy_match = prompt_id.is_none() && self.delivery_unknown;
        if (same_id || legacy_match)
            && zaino_protocol::upload::timeline_text(&self.text, &self.attachment.files()) == text
        {
            self.clear_sent();
        }
    }

    fn edit(&mut self, text: &str, caret: usize, origin: ChangeOrigin) {
        self.stop_completion();
        if text != self.text {
            self.prompt_id = None;
            self.delivery_unknown = false;
        }
        match origin {
            ChangeOrigin::Edit => {
                self.path_undo.push(self.paths.clone());
                self.path_redo.clear();
                self.adjust_paths(text);
            }
            ChangeOrigin::Undo => {
                let restored = self.path_undo.pop().unwrap_or_default();
                self.path_redo
                    .push(std::mem::replace(&mut self.paths, restored));
            }
            ChangeOrigin::Redo => {
                let restored = self.path_redo.pop().unwrap_or_default();
                self.path_undo
                    .push(std::mem::replace(&mut self.paths, restored));
            }
        }
        text.clone_into(&mut self.text);
        let before = &text[..caret];
        let start = before.trim_end_matches(|c: char| !c.is_whitespace()).len();
        self.fragment = start..caret;
    }

    // Keep links outside the edit, adjusting byte offsets after insertions.
    fn adjust_paths(&mut self, text: &str) {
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
        let field = Self::composer_field(&id, draft, focus, cx);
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
        let attach = Self::attachment_button(session, draft, window, cx);
        let choices = Self::follow_up_choices(active && enabled, session, draft, window, cx);
        dock.children(draft.queued.iter().map(queued_row))
            .child(context_row)
            .children(choices)
            .children(self.completion_menu(session, draft, window, cx))
            .child(
                dock::composer_surface(window).child(field).child(
                    div()
                        .flex()
                        .items_center()
                        .gap(unit(6.0))
                        .child(attach)
                        .child(self.render_session_selections(session, window, cx))
                        .child(div().flex_1())
                        .child(action),
                ),
            )
    }

    fn composer_field(
        id: &str,
        draft: &Draft,
        focus: &gpui::FocusHandle,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let change_shell = cx.weak_entity();
        let change_id = id.to_owned();
        let submit_shell = cx.weak_entity();
        let submit_id = id.to_owned();
        let dismiss_id = id.to_owned();
        let completion_id = id.to_owned();
        let focus_next_id = id.to_owned();
        session_composer_field(
            div()
                .id("session-composer")
                .on_action(cx.listener(
                    move |shell, _: &crate::ui::shell::FocusNext, window, cx| {
                        if !shell.accept_completion(&focus_next_id, window, cx) {
                            window.focus_next(cx);
                        }
                    },
                ))
                .capture_key_down(cx.listener(
                    move |shell, event: &gpui::KeyDownEvent, window, cx| {
                        let key = &event.keystroke;
                        if event.is_held && key.key == "enter" && !key.modifiers.shift {
                            cx.stop_propagation();
                            return;
                        }
                        if shell.handle_completion_key(&completion_id, key, window, cx) {
                            cx.stop_propagation();
                        }
                    },
                ))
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
            move |text, caret, origin, _, cx| {
                drop(change_shell.update(cx, |shell, cx| {
                    shell.edit_prompt_with_origin(&change_id, text, caret, origin, cx);
                }));
            },
            move |_, cx| {
                drop(submit_shell.update(cx, |shell, cx| shell.send_prompt(&submit_id, cx)));
            },
        )
    }

    fn follow_up_choices(
        show: bool,
        session: &SessionDto,
        draft: &Draft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !show {
            return None;
        }
        let has_image = draft.attachment.is_image();
        let mut row = div().flex().justify_end().gap(unit(6.0));
        for (selector, label, mode) in [
            ("session-steer", "Steer", PromptMode::Steer),
            ("session-queue", "Queue", PromptMode::Queue),
            ("session-interrupt", "Interrupt", PromptMode::Interrupt),
        ] {
            if mode == PromptMode::Steer && (!session.supports_steer || has_image) {
                continue;
            }
            let target = session.id.clone();
            row = row.child(
                shared_button(selector, Button::Quiet, true, window, cx)
                    .debug_selector(move || selector.into())
                    .child(label)
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        shell.send_with_mode(&target, mode, cx);
                    })),
            );
        }
        Some(row)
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
        let trigger_pill_el = {
            let now_secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
            let triggers_model = &self.triggers.read(cx).model;
            crate::ui::trigger_pill::summarize_session_triggers(
                triggers_model,
                &session.id,
                now_secs,
            )
            .map(|summary| {
                let mut wrapper = div().relative().child(
                    crate::ui::trigger_pill::render_trigger_pill(&summary).on_click(cx.listener(
                        |shell, _, _, cx| {
                            shell.trigger_pill_open = !shell.trigger_pill_open;
                            cx.notify();
                        },
                    )),
                );
                if self.trigger_pill_open {
                    let rows = crate::ui::trigger_pill::session_trigger_rows(
                        &self.triggers.read(cx).model,
                        &session.id,
                        now_secs,
                    );
                    let popover = crate::ui::trigger_pill::render_trigger_popover(
                        &rows,
                        cx,
                        |shell, kind, id, action, cx| {
                            shell
                                .triggers
                                .update(cx, |page, cx| page.run_action(kind, id, action, cx));
                        },
                        |shell, window, cx| {
                            shell.trigger_pill_open = false;
                            shell.activate_sidebar(crate::model::SidebarItem::Triggers, window, cx);
                        },
                    );
                    wrapper = wrapper.child(
                        crate::ui::layers::Layer::Popover.raise(
                            div()
                                .absolute()
                                .bottom(unit(36.0))
                                .left(unit(0.0))
                                .child(popover),
                        ),
                    );
                }
                wrapper
            })
        };
        div()
            .flex()
            .items_center()
            .gap(unit(8.0))
            .mb(unit(8.0))
            .children(self.branch_chip(session))
            .children(trigger_pill_el)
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

    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(in crate::ui::shell) fn edit_prompt(
        &mut self,
        id: &str,
        text: &str,
        caret: usize,
        cx: &mut Context<Self>,
    ) {
        self.edit_prompt_with_origin(id, text, caret, ChangeOrigin::Edit, cx);
    }

    pub(in crate::ui::shell) fn edit_prompt_with_origin(
        &mut self,
        id: &str,
        text: &str,
        caret: usize,
        origin: ChangeOrigin,
        cx: &mut Context<Self>,
    ) {
        let (fragment, resize) = {
            let Some(draft) = self.workspace_shell.sessions.drafts.get_mut(id) else {
                return;
            };
            let resize = draft.has_completion_menu()
                || draft.text.split('\n').take(5).count() != text.split('\n').take(5).count();
            draft.edit(text, caret, origin);
            (draft.fragment.clone(), resize)
        };
        self.notify_composer(resize, cx);
        self.refresh_completion(id, text, fragment, cx);
    }

    fn send_prompt(&mut self, id: &str, cx: &mut Context<Self>) {
        self.send_with_mode(id, PromptMode::Immediate, cx);
    }

    fn send_with_mode(&mut self, id: &str, mode: PromptMode, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(session) = self.workspace_shell.model.session(id) else {
            return;
        };
        let Some(draft) = self.workspace_shell.sessions.drafts.get_mut(id) else {
            return;
        };
        if session.archived
            || session.read_only
            || draft.sending
            || matches!(draft.attachment, Attachment::Uploading)
            || draft.text.trim().is_empty()
        {
            return;
        }
        let permission = session.state == SessionStateKind::NeedsYou
            || self
                .workspace_shell
                .sessions
                .timelines
                .get(id)
                .is_some_and(|timeline| timeline.pending_permissions().next().is_some());
        if mode == PromptMode::Immediate && (permission || turn_active(session.state)) {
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
            mode,
            session_id: id.clone(),
            text: sent.clone(),
            attachments: draft.attachment.files(),
            paths: draft.paths.clone(),
            prompt_id,
        };
        let pending =
            matches!(mode, PromptMode::Queue | PromptMode::Interrupt).then(|| params.clone());
        let request = self
            .tokio_rt
            .spawn(async move { client.session_prompt(params).await });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = request.await;
            drop(this.update(cx, |shell, cx| {
                if let Some(draft) = shell.workspace_shell.sessions.drafts.get_mut(&id) {
                    if let Some(item) = pending
                        && matches!(result, Ok(Ok(_)))
                        && draft.prompt_id == item.prompt_id
                    {
                        if mode == PromptMode::Interrupt {
                            draft.queued.insert(0, item);
                        } else {
                            draft.queued.push(item);
                        }
                    }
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
                if matches!(result, Ok(Ok(_)))
                    && let Some(draft) = shell.workspace_shell.sessions.drafts.get_mut(&id)
                {
                    draft.queued.clear();
                }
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

fn queued_row(item: &SessionPromptParams) -> Div {
    div()
        .debug_selector(|| "queued-prompt".into())
        .truncate()
        .text_size(unit(12.0))
        .text_color(colors::TEXT_MUTED.to_hsla())
        .child(format!(
            "Queued · {}",
            zaino_protocol::upload::timeline_text(&item.text, &item.attachments)
        ))
}

#[cfg(test)]
mod tests {
    use super::{Draft, PromptMode, SessionPromptParams};

    #[test]
    fn queued_attachment_without_id_clears_on_timeline_confirmation() {
        let mut draft = Draft::default();
        draft.queued.push(SessionPromptParams {
            mode: PromptMode::Queue,
            session_id: "session".into(),
            text: "review".into(),
            attachments: vec![zaino_protocol::upload::PromptAttachment {
                name: "notes.txt".into(),
                path: "upload".into(),
            }],
            paths: vec![],
            prompt_id: None,
        });
        draft.clear_if_confirmed("review", None);
        assert_eq!(draft.queued.len(), 1);
        draft.clear_if_confirmed("review\n\nAttached file: notes.txt", None);
        assert_eq!(draft.queued, Vec::<SessionPromptParams>::new());
    }
}
