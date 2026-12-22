use gpui::prelude::FluentBuilder as _;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, AnyElement, Context, Div, InteractiveElement as _,
    IntoElement as _, ParentElement as _, StatefulInteractiveElement as _, Styled as _, WeakEntity,
    div, list, px,
};
use zaino_protocol::{
    PermissionDecision, PermissionOptionDto, SessionArchiveParams, SessionDto,
    SessionEventEnvelope, SessionEventKind, SessionPermissionParams, SessionSubscribeParams,
};

mod composer;
mod effective;
mod island;
mod timeline;

use self::timeline::{Content, Permission, PermissionStatus, PreparedEvent, StepStatus, Timeline};
use super::{Tab, ZainoShell};
use crate::theme::{colors, layout};
use crate::ui::KeyboardControl as _;
use crate::ui::pixel_wave::PixelWave;

const REPLAY_BATCH: usize = 128;

#[derive(Clone, Copy)]
pub(super) struct PermissionButton {
    pub(super) action: &'static str,
    pub(super) label: &'static str,
    pub(super) decision: PermissionDecision,
    option_kind: &'static str,
}

pub(super) const PERMISSION_BUTTONS: [PermissionButton; 2] = [
    PermissionButton {
        action: "allow",
        label: "Allow once",
        decision: PermissionDecision::Allow,
        option_kind: "allow_once",
    },
    PermissionButton {
        action: "deny",
        label: "Deny",
        decision: PermissionDecision::Deny,
        option_kind: "reject_once",
    },
];

pub(super) fn permission_params(
    session_id: &str,
    request_id: &str,
    options: &[PermissionOptionDto],
    button: PermissionButton,
) -> Option<SessionPermissionParams> {
    let option = options
        .iter()
        .find(|option| option.kind == button.option_kind)?;
    Some(SessionPermissionParams {
        session_id: session_id.to_owned(),
        request_id: request_id.to_owned(),
        decision: button.decision,
        option_id: Some(option.option_id.clone()),
    })
}

pub(super) fn motion_enabled(window: &gpui::Window, cx: &gpui::App) -> bool {
    !cx.reduce_motion() && window.is_window_active() && window.is_visible()
}

#[derive(Default)]
pub(in crate::ui::shell) struct Sessions {
    timelines: HashMap<String, Timeline>,
    answering: HashSet<(String, String)>,
    drafts: HashMap<String, composer::Draft>,
    pub(super) progress_pill: crate::ui::progress_pill::ProgressPillState,
    completion_workspace: Option<String>,
    degraded_completion_workspaces: HashSet<String>,
    island: island::Island,
    archiving: HashSet<String>,
}

impl Sessions {
    pub(in crate::ui::shell) fn mark_completion_degraded(&mut self, workspace_id: String) {
        self.degraded_completion_workspaces.insert(workspace_id);
    }

    pub(super) fn is_completion_degraded(&self, workspace_id: &str) -> bool {
        self.degraded_completion_workspaces.contains(workspace_id)
    }

    pub(in crate::ui::shell) fn subscribed_ids(&self) -> Vec<String> {
        self.timelines
            .iter()
            .filter(|(_, timeline)| timeline.subscribed)
            .map(|(id, _)| id.clone())
            .collect()
    }
}

pub(super) fn harness_display_name(harness: &str) -> &str {
    zaino_protocol::HarnessKind::ALL
        .into_iter()
        .find(|kind| kind.as_str() == harness)
        .map_or(harness, |kind| kind.display_name())
}

impl ZainoShell {
    pub(super) fn render_session_metadata(
        &self,
        session: &SessionDto,
        cx: &mut Context<Self>,
    ) -> Div {
        let model = &self.workspace_shell.model;
        let harness = harness_display_name(&session.harness);
        let metadata = model.workspace(&session.workspace_id).map_or_else(
            || harness.to_owned(),
            |workspace| match &workspace.branch {
                Some(branch) => format!("{} / {branch} · {harness}", workspace.name),
                None => format!("{} · {harness}", workspace.name),
            },
        );
        let id = session.id.clone();
        let archiving = self.workspace_shell.sessions.archiving.contains(&id);
        div()
            .w_full()
            .max_w(px(660.0))
            .px(px(20.0))
            .py(px(8.0))
            .border_b_1()
            .border_color(colors::BORDER_FAINT.to_hsla())
            .text_size(px(12.0))
            .text_color(colors::TEXT_3.to_hsla())
            .flex()
            .justify_between()
            .items_center()
            .child(div().truncate().child(metadata))
            .child(
                div()
                    .id("session-archive")
                    .debug_selector(|| "session-archive".into())
                    .keyboard_control()
                    .cursor_pointer()
                    .flex_shrink_0()
                    .px(px(8.0))
                    .py(px(4.0))
                    .child(if archiving { "Archiving…" } else { "Archive" })
                    .on_click(cx.listener(move |shell, _, _, cx| shell.archive_session(&id, cx))),
            )
    }

    pub(in crate::ui::shell) fn archive_session(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let id = id.to_owned();
        if !self.workspace_shell.sessions.archiving.insert(id.clone()) {
            return;
        }
        let params = SessionArchiveParams {
            session_id: id.clone(),
        };
        let request = self
            .tokio_rt
            .spawn(async move { client.session_archive(params).await });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = request.await;
            drop(this.update(cx, |shell, cx| {
                let sessions = &mut shell.workspace_shell.sessions;
                sessions.archiving.remove(&id);
                match result {
                    Ok(Ok(_)) => {
                        sessions.timelines.remove(&id);
                        sessions.drafts.remove(&id);
                        shell.sidebar_rows.remove(&id);
                        shell.sidebar_pulses.remove(&id);
                        shell.workspace_shell.model.remove_archived_session(&id);
                        shell.save_workspace_tabs();
                        shell.watch_selected_session(cx);
                        shell.report_shown_sessions();
                        shell.show_toast("Session archived", false, cx);
                    }
                    Ok(Err(err)) => shell.show_toast(err.to_string(), true, cx),
                    Err(err) => shell.show_toast(err.to_string(), true, cx),
                }
                cx.notify();
            }));
        })
        .detach();
    }

    pub(in crate::ui::shell) async fn prepare_session_event(
        event: SessionEventEnvelope,
        executor: &gpui::BackgroundExecutor,
    ) -> PreparedEvent {
        if matches!(&event.event, SessionEventKind::AgentUpdate { .. }) {
            executor
                .spawn(async move { PreparedEvent::from_wire(event) })
                .await
        } else {
            PreparedEvent::from_wire(event)
        }
    }

    pub(in crate::ui::shell) fn session_event(
        &mut self,
        envelope: PreparedEvent,
        cx: &mut Context<Self>,
    ) {
        let id = envelope.session_id.clone();
        let model = &mut self.workspace_shell.model;
        if let Some(session) = model
            .session(&id)
            .filter(|session| session.latest_seq < envelope.seq)
        {
            let mut session = SessionDto::clone(session);
            let changed = match envelope.wire() {
                Some(SessionEventKind::StateChanged { state, error, .. }) => {
                    session.state = *state;
                    session.error.clone_from(error);
                    true
                }
                Some(SessionEventKind::ModelModeChanged { model, mode }) => {
                    session.model.clone_from(model);
                    session.mode.clone_from(mode);
                    true
                }
                Some(SessionEventKind::ProgressChanged { progress }) => {
                    session.progress = Some(progress.clone());
                    true
                }
                _ => false,
            };
            if changed {
                session.latest_seq = envelope.seq;
                model.refresh_session(session);
            }
        }
        if matches!(
            envelope.wire(),
            Some(SessionEventKind::PermissionRequested { .. })
        ) {
            self.workspace_shell
                .sessions
                .timelines
                .entry(id.clone())
                .or_default();
        }
        let (moment, needs_replay) = {
            let Some(timeline) = self.workspace_shell.sessions.timelines.get_mut(&id) else {
                return;
            };
            let moment = timeline.ingest(envelope);
            (moment, !timeline.waiting.is_empty())
        };
        if needs_replay {
            self.replay_session(&id, cx);
        }
        if moment.is_some() && self.visible_session_id() == Some(id.as_str()) {
            self.pixel_wave.update(cx, PixelWave::start);
            cx.notify();
        }
    }

    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(crate) fn show_pixel_wave_at(&mut self, t: f32, cx: &mut Context<Self>) {
        self.pixel_wave.update(cx, |wave, cx| wave.show_at(t, cx));
    }

    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(crate) fn clear_pixel_wave(&mut self, cx: &mut Context<Self>) {
        self.pixel_wave.update(cx, PixelWave::clear);
    }

    fn visible_session_id(&self) -> Option<&str> {
        if self.state.route != crate::model::NavRoute::Workspace {
            return None;
        }
        match self.workspace_shell.model.active() {
            Some(Tab::Session(id)) => Some(id.as_str()),
            _ => None,
        }
    }

    pub(in crate::ui::shell) fn mark_completion_degraded(&mut self, workspace_id: String) {
        self.workspace_shell
            .sessions
            .mark_completion_degraded(workspace_id);
    }

    pub(in crate::ui::shell) fn reset_session_streams(&mut self) {
        self.workspace_shell.sessions.completion_workspace = None;
        self.workspace_shell
            .sessions
            .degraded_completion_workspaces
            .clear();
        for draft in self.workspace_shell.sessions.drafts.values_mut() {
            draft.stop_completion();
        }
        for timeline in self.workspace_shell.sessions.timelines.values_mut() {
            timeline.subscribed = false;
            timeline.replaying = false;
            timeline.commands.clear();
        }
    }

    pub(in crate::ui::shell) fn watch_selected_session(&mut self, cx: &mut Context<Self>) {
        self.watch_diff(cx);
        let model = &self.workspace_shell.model;
        let active = match model.active() {
            Some(Tab::Session(id)) => model.session(id),
            _ => None,
        };
        let sessions = &mut self.workspace_shell.sessions;
        for (id, draft) in &mut sessions.drafts {
            if active.is_none_or(|s| s.id != *id) {
                draft.stop_completion();
            }
        }
        if sessions.completion_workspace.as_ref() != active.map(|s| &s.workspace_id)
            && let Some(workspace_id) = sessions.completion_workspace.take()
            && let Some(client) = self.client.clone()
        {
            sessions
                .degraded_completion_workspaces
                .remove(&workspace_id);
            self.tokio_rt.spawn(async move {
                let params = zaino_protocol::CompletePathsParams {
                    workspace_id,
                    query: None,
                };
                if let Err(error) = client.complete_paths(params).await {
                    tracing::debug!(%error,"failed to release Workspace index");
                }
            });
        }
        self.sync_new_session(cx);
        if let Some(Tab::Session(id)) = self.workspace_shell.model.active() {
            let id = id.clone();
            self.workspace_shell
                .sessions
                .drafts
                .entry(id.clone())
                .or_default()
                .focus
                .get_or_insert_with(|| cx.focus_handle().tab_stop(true));
            self.replay_session(&id, cx);
        }
        let model = &self.workspace_shell.model;
        let needs_you: Vec<_> = model
            .workspaces()
            .iter()
            .flat_map(|workspace| model.sessions_in(&workspace.id))
            .filter(|session| session.state == zaino_protocol::SessionStateKind::NeedsYou)
            .map(|session| session.id.clone())
            .collect();
        for id in needs_you {
            self.replay_session(&id, cx);
        }
    }

    pub(in crate::ui::shell) fn replay_session(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let latest_seq = self
            .workspace_shell
            .model
            .session(id)
            .map_or(0, |session| session.latest_seq);
        let timeline = self
            .workspace_shell
            .sessions
            .timelines
            .entry(id.to_owned())
            .or_default();
        if timeline.replaying
            || (timeline.subscribed && timeline.waiting.is_empty() && timeline.seq >= latest_seq)
        {
            return;
        }
        timeline.replaying = true;
        let initial = !timeline.subscribed && timeline.seq == 0;
        let params = SessionSubscribeParams {
            session_id: id.to_owned(),
            after_seq: Some(timeline.seq),
        };
        let source = client.clone();
        let request = self
            .tokio_rt
            .spawn(async move { client.session_subscribe(params).await });
        let id = id.to_owned();
        let runtime = self.tokio_rt.clone();
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let result = match request.await {
                Ok(Ok(reply)) => {
                    let mut events = reply.events.into_iter().peekable();
                    while events.peek().is_some() {
                        let batch: Vec<_> = events.by_ref().take(REPLAY_BATCH).collect();
                        let batch = executor
                            .spawn(async move {
                                batch
                                    .into_iter()
                                    .map(PreparedEvent::replayed)
                                    .collect::<Vec<_>>()
                            })
                            .await;
                        let updated = this.update(cx, |shell, cx| {
                            if !shell
                                .client
                                .as_ref()
                                .is_some_and(|current| Arc::ptr_eq(current, &source))
                            {
                                return false;
                            }
                            let Some(timeline) =
                                shell.workspace_shell.sessions.timelines.get_mut(&id)
                            else {
                                return false;
                            };
                            for event in batch {
                                let _moment = timeline.ingest(event);
                            }
                            cx.notify();
                            true
                        });
                        if !matches!(updated, Ok(true)) {
                            return;
                        }
                        if events.peek().is_some() {
                            // Let GPUI handle input between batches of a long replay.
                            if runtime
                                .spawn(async {
                                    tokio::time::sleep(Duration::from_millis(1)).await;
                                })
                                .await
                                .is_err()
                            {
                                return;
                            }
                        }
                    }
                    Ok((reply.session, reply.effective_config))
                }
                Ok(Err(err)) => Err(err.to_string()),
                Err(err) => Err(err.to_string()),
            };
            drop(this.update(cx, |shell, cx| {
                if !shell
                    .client
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &source))
                {
                    return;
                }
                let Some(timeline) = shell.workspace_shell.sessions.timelines.get_mut(&id) else {
                    return;
                };
                timeline.replaying = false;
                let mut newly_subscribed = false;
                match result {
                    Ok((session, config)) => {
                        timeline.config = config;
                        if initial {
                            // Give offscreen rows an estimate until the virtual list measures them.
                            timeline
                                .list
                                .reset_with_uniform_height(timeline.rows.len(), px(50.0));
                        }
                        newly_subscribed = !timeline.subscribed;
                        timeline.subscribed = true;
                        shell.workspace_shell.model.refresh_session(session);
                    }
                    Err(err) => shell.show_toast(err, true, cx),
                }
                if newly_subscribed {
                    shell.report_shown_sessions();
                }
                cx.notify();
            }));
        })
        .detach();
    }

    fn answer_permission(&mut self, params: SessionPermissionParams, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let key = (params.session_id.clone(), params.request_id.clone());
        if !self.workspace_shell.sessions.answering.insert(key.clone()) {
            return;
        }
        let decision = params.decision;
        let request = self
            .tokio_rt
            .spawn(async move { client.session_permission(params).await });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = request.await;
            drop(this.update(cx, |shell, cx| {
                shell.workspace_shell.sessions.answering.remove(&key);
                match result {
                    Ok(Ok(reply)) => {
                        if let Some(timeline) =
                            shell.workspace_shell.sessions.timelines.get_mut(&key.0)
                        {
                            timeline.resolve(&key.1, decision);
                        }
                        shell.workspace_shell.model.refresh_session(reply.session);
                    }
                    Ok(Err(err)) => shell.show_toast(err.to_string(), true, cx),
                    Err(err) => shell.show_toast(err.to_string(), true, cx),
                }
                cx.notify();
            }));
        })
        .detach();
    }

    pub(super) fn render_session_timeline(
        &self,
        session: &SessionDto,
        cx: &Context<Self>,
        animate: bool,
    ) -> Div {
        let mut column = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .max_w(px(660.0));
        if let Some(timeline) = self.workspace_shell.sessions.timelines.get(&session.id) {
            let id = session.id.clone();
            let weak = cx.weak_entity();
            column = column.child(
                div()
                    .id("session-timeline")
                    .debug_selector(|| "session-timeline".into())
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .child(
                        list(timeline.list.clone(), move |index, _, cx| {
                            let Some(shell) = weak.upgrade() else {
                                return div().into_any_element();
                            };
                            let shell = shell.read(cx);
                            let row = &shell.workspace_shell.sessions.timelines[&id].rows[index];
                            shell.render_timeline_row(&id, index, row, &weak)
                        })
                        .size_full(),
                    ),
            );
            if timeline.thinking {
                column = column.child(thinking(animate));
            }
        }
        column
    }

    fn render_timeline_row(
        &self,
        id: &str,
        index: usize,
        row: &timeline::Row,
        shell: &WeakEntity<Self>,
    ) -> AnyElement {
        let seq = row.seq;
        let toggle = |label: &'static str| {
            let id = id.to_owned();
            let shell = shell.clone();
            div()
                .id((label, seq))
                .debug_selector(move || format!("session-{label}-{seq}"))
                .keyboard_control()
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    drop(shell.update(cx, |shell, cx| {
                        if let Some(timeline) =
                            shell.workspace_shell.sessions.timelines.get_mut(&id)
                        {
                            timeline.toggle(index);
                            cx.notify();
                        }
                    }));
                })
        };
        let body = match &row.content {
            Content::User(text) => div().flex().justify_end().child(
                marked("user", seq)
                    .max_w(gpui::relative(0.82))
                    .rounded(px(14.0))
                    .bg(colors::BG_HOVER.to_hsla())
                    .px(px(15.0))
                    .py(px(10.0))
                    .child(text.clone()),
            ),
            Content::ChildResult(text) => div().child(
                marked("child-result", seq)
                    .text_color(colors::TEXT_2.to_hsla())
                    .child(text.clone()),
            ),
            Content::Agent(text) => div().child(marked("agent", seq).child(text.clone())),
            Content::Permission(permission) => self.render_permission(id, seq, permission, shell),
            Content::Plan(steps) => {
                let done = steps
                    .iter()
                    .filter(|step| step.status == StepStatus::Done)
                    .count();
                div().child(
                    marked("plan", seq)
                        .rounded(px(16.0))
                        .bg(colors::BG_CARD.to_hsla())
                        .border_1()
                        .border_color(colors::BORDER_CARD.to_hsla())
                        .p(px(14.0))
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .justify_between()
                                .child("Plan")
                                .child(format!("{done}/{}", steps.len())),
                        )
                        .child(div().flex().gap(px(2.0)).children(steps.iter().map(|step| {
                            div()
                                .h(px(5.0))
                                .flex_1()
                                .rounded(px(2.0))
                                .bg(step_color(step.status))
                        })))
                        .children(steps.iter().map(|step| {
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .size(px(7.0))
                                        .flex_shrink_0()
                                        .rounded_full()
                                        .bg(step_color(step.status)),
                                )
                                .child(step.text.clone())
                        })),
                )
            }
            Content::Tool(tool) => div()
                .font_family(self.fonts.mono.clone())
                .text_size(px(12.0))
                .child(toggle("tool").child(
                    format!("{} {}{}", if tool.expanded { "▾" } else { "▸" },
                    tool.title, tool.duration.map_or_else(String::new, |ms| format!(" · {ms}ms"))),
                ))
                .children(tool.expanded.then(|| {
                    marked("tool-output", seq)
                        .mt(px(6.0))
                        .pl(px(10.0))
                        .border_l(px(2.0))
                        .border_color(colors::BORDER.to_hsla())
                        .children(tool.output.iter().map(|text| div().child(text.clone())))
                }))
                .children(tool.diffs.iter().enumerate().map(|(index, diff)| {
                    div()
                        .id(("diff", index))
                        .debug_selector(move || format!("session-diff-{seq}"))
                        .mt(px(8.0))
                        .rounded(px(16.0))
                        .bg(colors::BG_CARD.to_hsla())
                        .overflow_hidden()
                        .border_1()
                        .border_color(colors::BORDER_CARD.to_hsla())
                        .line_height(px(21.6))
                        .child(
                            div()
                                .px(px(12.0))
                                .py(px(6.0))
                                .flex()
                                .justify_between()
                                .child(diff.path.clone())
                                .child(format!("+{} −{}", diff.added, diff.removed)),
                        )
                        .when(diff.removed > 0, |el| {
                            el.child(
                                div()
                                    .px(px(12.0))
                                    .bg(colors::DIFF_REMOVED.to_hsla())
                                    .child(diff.before.clone()),
                            )
                        })
                        .when(diff.added > 0, |el| {
                            el.child(
                                div()
                                    .px(px(12.0))
                                    .bg(colors::DIFF_ADDED.to_hsla())
                                    .child(diff.after.clone()),
                            )
                        })
                })),
            Content::Deck(tools, expanded) => {
                let stack = tools.len().min(3);
                let mut deck = toggle("deck").relative().h(if *expanded {
                    px(64.0) * tools.len()
                } else {
                    px(56.0) + px(12.0) * stack.saturating_sub(1)
                });
                let count = if *expanded { tools.len() } else { stack };
                for index in (0..count).rev() {
                    let inset = if *expanded { px(0.0) } else { px(16.0) * index };
                    let top = px(if *expanded { 64.0 } else { 12.0 }) * index;
                    let tool = &tools[index];
                    let card = div()
                        .absolute()
                        .top(top)
                        .left(inset)
                        .right(inset)
                        .h(px(56.0))
                        .rounded(px(12.0))
                        .border_1()
                        .border_color(colors::BORDER_CARD.to_hsla())
                        .bg(colors::BG_CARD.to_hsla())
                        .px(px(12.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(if *expanded {
                            tool.title.clone()
                        } else {
                            format!("Sub-agents · {}", tools.len()).into()
                        })
                        .children(expanded.then(|| {
                            div()
                                .text_color(colors::TEXT_MUTED.to_hsla())
                                .child(tool.status.to_string())
                        }));
                    deck = deck.child(if *expanded && index == 0 {
                        marked("sub-agent", seq).child(card).into_any_element()
                    } else {
                        card.into_any_element()
                    });
                }
                div().child(deck)
            }
        };
        div()
            .id(("timeline-row", seq))
            .px(px(20.0))
            .pb(px(14.0))
            .text_size(px(13.0))
            .line_height(px(20.8))
            .text_color(colors::TEXT_BODY.to_hsla())
            .child(body)
            .into_any_element()
    }

    fn render_permission(
        &self,
        id: &str,
        seq: u64,
        row: &Permission,
        shell: &WeakEntity<Self>,
    ) -> Div {
        let pending = self
            .workspace_shell
            .sessions
            .answering
            .contains(&(id.to_owned(), row.request_id.clone()));
        let mut card = div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(14.0))
            .rounded(px(16.0))
            .border_1()
            .border_color(colors::ACCENT_BORDER.to_hsla())
            .bg(colors::BG_CARD.to_hsla());
        card = match row.status {
            PermissionStatus::Pending => card.child("Permission requested"),
            PermissionStatus::Answered(decision) => {
                let title = match decision {
                    PermissionDecision::Deny => "Denied · skipped".to_owned(),
                    PermissionDecision::Allow => match (&row.result, &row.progress) {
                        (Some(result), _) => format!("Allowed · {result}"),
                        (None, Some(progress)) => progress.to_string(),
                        (None, None) => "Allowed".to_owned(),
                    },
                };
                let selector_title = title.clone();
                card.child(
                    marked("permission-answered", seq).child(
                        div()
                            .debug_selector(move || {
                                format!("session-permission-title-{seq}-{selector_title}")
                            })
                            .child(title),
                    ),
                )
            }
            PermissionStatus::Expired => {
                card.child(marked("permission-expired", seq).child("Permission expired"))
            }
        };
        if !row.policy_files.is_empty() {
            let policy_label = row
                .policy_files
                .iter()
                .map(AsRef::as_ref)
                .collect::<Vec<_>>()
                .join(", ");
            card = card.child(
                div()
                    .debug_selector(move || format!("session-permission-policy-{seq}"))
                    .text_size(px(12.0))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .font_family(self.fonts.mono.clone())
                    .child(policy_label),
            );
        }
        if self
            .workspace_shell
            .model
            .session(id)
            .is_some_and(|session| session.policy_rules_unenforced)
        {
            card = card.child(
                div()
                    .debug_selector(move || format!("session-permission-policy-notice-{seq}"))
                    .text_size(px(12.0))
                    .text_color(colors::WARNING.to_hsla())
                    .child("This Harness may skip some policy rules."),
            );
        }
        card = card.child(
            div()
                .p(px(8.0))
                .rounded(px(8.0))
                .bg(colors::BG_WINDOW.to_hsla())
                .font_family(self.fonts.mono.clone())
                .child(row.title.clone()),
        );
        if pending && matches!(row.status, PermissionStatus::Pending) {
            card = card.child("Sending decision…");
        } else if matches!(row.status, PermissionStatus::Pending) {
            card = card.child(div().flex().gap(px(8.0)).children(
                PERMISSION_BUTTONS.into_iter().filter_map(|button| {
                    let params = permission_params(id, &row.request_id, &row.options, button)?;
                    let shell = shell.clone();
                    Some(
                        div()
                            .id((button.action, seq))
                            .debug_selector(move || format!("session-{}-{seq}", button.action))
                            .keyboard_control()
                            .cursor_pointer()
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(layout::BUTTON_RADIUS))
                            .when(button.decision == PermissionDecision::Allow, |el| {
                                el.bg(colors::PRIMARY_BG.to_hsla())
                                    .text_color(colors::PRIMARY_FG.to_hsla())
                            })
                            .child(button.label)
                            .on_click(move |_, _, cx| {
                                drop(shell.update(cx, |shell, cx| {
                                    shell.answer_permission(params.clone(), cx);
                                }));
                            }),
                    )
                }),
            ));
        }
        card
    }
}

fn marked(label: &'static str, seq: u64) -> gpui::Stateful<Div> {
    div()
        .id((label, seq))
        .debug_selector(move || format!("session-{label}-{seq}"))
}

fn step_color(status: StepStatus) -> gpui::Hsla {
    match status {
        StepStatus::Done => colors::SUCCESS,
        StepStatus::Current => colors::ACCENT,
        StepStatus::Pending => colors::TRACK,
    }
    .to_hsla()
}

fn thinking(animate: bool) -> AnyElement {
    let text = div()
        .id("session-thinking")
        .debug_selector(|| "session-thinking".into())
        .px(px(20.0))
        .pb(px(8.0))
        .flex()
        .text_size(px(12.0))
        .text_color(colors::TEXT_MUTED.to_hsla());
    if !animate {
        return text.child("Thinking…").into_any_element();
    }
    text.children((0_u16..).zip("Thinking…".chars()).map(|(index, letter)| {
        div().child(letter.to_string()).with_animation(
            ("thinking-letter", u64::from(index)),
            Animation::new(Duration::from_millis(1200)).repeat(),
            move |el, phase| {
                let phase = (phase + 1.0 - f32::from(index) * 0.07 / 1.2).fract();
                el.opacity(0.3 + 0.7 * (1.0 - (phase * 2.0 - 1.0).abs()))
            },
        )
    }))
    .into_any_element()
}
