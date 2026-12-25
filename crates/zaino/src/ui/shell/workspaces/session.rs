use gpui::prelude::FluentBuilder as _;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    Animation, AnimationExt as _, AnyElement, BoxShadow, Context, Div, Hsla,
    InteractiveElement as _, IntoElement as _, ParentElement as _, Role,
    StatefulInteractiveElement as _, Styled as _, WeakEntity, Window, div, list, px,
};
use zaino_protocol::{
    PermissionDecision, PermissionOptionDto, SessionArchiveParams, SessionDto,
    SessionEventEnvelope, SessionEventKind, SessionPermissionParams, SessionStateKind,
    SessionSubscribeParams, permission_text,
};

mod composer;
pub(super) mod island;
mod motion;
mod selecting;
mod timeline;
mod views;

use self::motion::{
    ColorTransition, DECK_FAN_DURATION, PERMISSION_BORDER_DURATION, PERMISSION_BUTTONS_DURATION,
    PLAN_COLOR_DURATION, TOOL_OUTPUT_DURATION,
};
use self::timeline::{
    Content, Permission, PermissionStatus, PreparedEvent, ResultKind, StepStatus, Timeline, Tool,
    ToolStatus,
};
use super::{Tab, ZainoShell};
use crate::theme::{ColorToken, colors, layout, unit};
use crate::ui::KeyboardControl as _;
use crate::ui::pixel_wave::PixelWave;
use crate::ui::selection::{Part, SelectableText, Selection};

const REPLAY_BATCH: usize = 128;

/// A Session can wait for a permission during an active turn or at the prompt.
fn waits_for_permission(state: SessionStateKind) -> bool {
    matches!(
        state,
        SessionStateKind::Running | SessionStateKind::WaitingForReply | SessionStateKind::NeedsYou
    )
}

struct RowRender<'a> {
    window: &'a mut Window,
    now: Instant,
    reduce: bool,
    row: u64,
    selection: Option<Selection>,
    painted: crate::ui::selection::Painted,
}

impl RowRender<'_> {
    /// The text at `part` of this row, as [`Content::parts`] lists it.
    fn text(&self, part: usize, shown: Part) -> SelectableText {
        SelectableText::new(self.row, part, shown, self.selection, self.painted.clone())
    }
}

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

/// Shows agent text in a place that has one line.
pub(super) fn one_line(text: &str) -> String {
    permission_text(text).replace('\n', "\\n")
}

pub(super) fn motion_enabled(window: &gpui::Window, cx: &gpui::App) -> bool {
    !cx.reduce_motion() && window.is_window_active() && window.is_visible()
}

#[derive(Default)]
pub(in crate::ui::shell) struct Sessions {
    views: views::Views,
    pending: Vec<PreparedEvent>,
    /// Live events that arrived before both Daemon lists applied.
    deferred: Vec<PreparedEvent>,
    pub(in crate::ui::shell) timelines: HashMap<String, Timeline>,
    answering: HashSet<(String, String)>,
    drafts: HashMap<String, composer::Draft>,
    pub(super) progress_pill: crate::ui::progress_pill::ProgressPillState,
    completion_workspace: Option<String>,
    degraded_completion_workspaces: HashSet<String>,
    island: island::Island,
    archiving: HashSet<String>,
    selecting: selecting::State,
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

    pub(in crate::ui::shell) fn draft_focus(&self, id: &str) -> Option<gpui::FocusHandle> {
        self.drafts.get(id).and_then(|draft| draft.focus.clone())
    }

    #[cfg(test)]
    pub(super) fn draft_text(&self, id: &str) -> Option<&str> {
        self.drafts.get(id).map(composer::Draft::text)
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
            .debug_selector(|| "session-meta".into())
            .w_full()
            .max_w(unit(660.0))
            .px(unit(20.0))
            .pt(unit(18.0))
            .pb(unit(8.0))
            .border_b_1()
            .border_color(colors::BORDER_FAINT.to_hsla())
            .text_size(unit(12.0))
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
                    .px(unit(8.0))
                    .py(unit(2.0))
                    .rounded(unit(7.0))
                    .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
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
                        shell.workspace_shell.model.remove_archived_session(&id);
                        shell.save_workspace_tabs();
                        shell.watch_selected_session(cx);
                        shell.report_shown_sessions();
                        shell.show_toast("Session archived", false, cx);
                    }
                    Ok(Err(err)) => shell.show_toast(err.to_string(), true, cx),
                    Err(err) => shell.show_toast(err.to_string(), true, cx),
                }
                shell.notify_island(cx);
                shell.publish_ticket_details(cx);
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

    pub(in crate::ui::shell) fn queue_session_event(
        &mut self,
        event: PreparedEvent,
        cx: &mut Context<Self>,
    ) {
        if !self.workspace_shell.model.lists_loaded() {
            self.workspace_shell.sessions.deferred.push(event);
            return;
        }
        let visible = self.visible_session_id() == Some(&event.session_id);
        let sessions = &mut self.workspace_shell.sessions;
        if visible
            // The root draws the Thinking overlay before a batched chunk reaches the
            // timeline, so the chunk that ends a thought takes the direct path.
            && !sessions
                .timelines
                .get(&event.session_id)
                .is_some_and(|timeline| timeline.thinking)
            && matches!(
                event.wire(),
                Some(SessionEventKind::AgentMessageChunk { .. })
            )
            && let Some(view) = &sessions.views.messages
        {
            if sessions.pending.is_empty() {
                gpui::App::notify(cx, view.entity_id());
            }
            sessions.pending.push(event);
        } else {
            self.flush_session_events(cx);
            self.session_event(event, cx);
            self.notify_island(cx);
            self.publish_ticket_details(cx);
            cx.notify();
        }
    }

    pub(in crate::ui::shell) fn flush_session_events(&mut self, cx: &mut Context<Self>) {
        let sessions = &mut self.workspace_shell.sessions;
        let pending = std::mem::take(&mut sessions.pending);
        if let Some(first) = pending.first()
            && pending
                .iter()
                .all(|event| event.session_id == first.session_id)
            && let Some(timeline) = sessions.timelines.get_mut(&first.session_id)
            && timeline.ingest_chunks(&pending)
        {
            return;
        }
        for event in pending {
            self.session_event(event, cx);
        }
    }

    /// Applies live events that arrived before the Daemon lists.
    pub(super) fn flush_deferred_session_events(&mut self, cx: &mut Context<Self>) {
        if !self.workspace_shell.model.lists_loaded() {
            return;
        }
        let deferred = std::mem::take(&mut self.workspace_shell.sessions.deferred);
        if deferred.is_empty() {
            return;
        }
        for event in deferred {
            self.session_event(event, cx);
        }
        self.notify_island(cx);
        self.publish_ticket_details(cx);
        cx.notify();
    }

    fn session_event(&mut self, envelope: PreparedEvent, cx: &mut Context<Self>) {
        let id = envelope.session_id.clone();
        if let Some(SessionEventKind::PromptSubmitted { text, prompt_id }) = envelope.wire()
            && let Some(draft) = self.workspace_shell.sessions.drafts.get_mut(&id)
        {
            draft.clear_if_confirmed(text, prompt_id.as_ref());
        }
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
                Some(SessionEventKind::TurnCompleted { stop_reason })
                    if stop_reason.eq_ignore_ascii_case("cancelled")
                        || stop_reason.eq_ignore_ascii_case("canceled") =>
                {
                    session
                        .progress
                        .as_mut()
                        .is_some_and(|progress| progress.step.take().is_some())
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
        let request = matches!(
            envelope.wire(),
            Some(SessionEventKind::PermissionRequested { .. })
        );
        let session_state = model
            .session(&id)
            .map(|session| (session.state, session.latest_seq));
        let waits = session_state.is_some_and(|(state, _)| waits_for_permission(state));
        let state_seq = session_state.map(|(_, seq)| seq);
        let stale_request = request && state_seq.is_some_and(|seq| !waits && seq >= envelope.seq);
        let background = !model.has_session_tab(&id);
        if background && let Some(session) = model.session(&id) {
            // A request blocks its Session, so each one counts. A result counts only
            // for a Session that the user opened in this run.
            let message = match envelope.wire() {
                Some(SessionEventKind::PermissionRequested { .. }) if !stale_request => {
                    Some("needs you")
                }
                Some(SessionEventKind::TurnCompleted { .. }) if model.opened_session(&id) => {
                    Some("finished")
                }
                _ => None,
            };
            if let Some(message) = message {
                let title = one_line(&super::session_title(session));
                self.show_toast(format!("{title} {message}"), false, cx);
            }
        }
        if request {
            self.workspace_shell
                .sessions
                .timelines
                .entry(id.clone())
                .or_insert_with(|| {
                    let mut timeline = Timeline::default();
                    if background {
                        // A live request is actionable without fetching the closed tab's history.
                        timeline.background = true;
                        timeline.seq = envelope.seq.saturating_sub(1);
                    }
                    timeline
                });
        }
        let (moment, needs_replay) = {
            let Some(timeline) = self.workspace_shell.sessions.timelines.get_mut(&id) else {
                return;
            };
            let moment = timeline.ingest(envelope);
            if let Some(state_seq) = state_seq.filter(|_| !waits) {
                timeline.expire_permissions_through(state_seq);
            }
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
        self.workspace_shell.sessions.deferred.clear();
        self.workspace_shell
            .sessions
            .degraded_completion_workspaces
            .clear();
        for draft in self.workspace_shell.sessions.drafts.values_mut() {
            draft.stop_completion();
        }
        for timeline in self.workspace_shell.sessions.timelines.values_mut() {
            timeline.subscribed = false;
            timeline.replay = None;
            timeline.commands.clear();
        }
    }

    pub(in crate::ui::shell) fn watch_selected_session(&mut self, cx: &mut Context<Self>) {
        self.watch_diff(cx);
        let shown = match self.workspace_shell.model.active() {
            Some(Tab::Session(id)) => Some(id.as_str()),
            _ => None,
        };
        self.workspace_shell.sessions.selecting.keep_only(shown);
        let model = &self.workspace_shell.model;
        let active = match model.active() {
            Some(Tab::Session(id)) => model.session(id),
            _ => None,
        };
        let sessions = &mut self.workspace_shell.sessions;
        sessions.timelines.retain(|id, timeline| {
            if model.has_session_tab(id) {
                timeline.reopen();
                return true;
            }
            if !timeline.background {
                timeline.release_history();
            }
            timeline.replay.is_some() || timeline.pending_permissions().next().is_some()
        });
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
        let mut expired = false;
        for (id, timeline) in &mut self.workspace_shell.sessions.timelines {
            if let Some(session) = model.session(id)
                && !waits_for_permission(session.state)
            {
                expired |= timeline.expire_permissions_through(session.latest_seq);
            }
        }
        if expired {
            self.notify_island(cx);
            cx.notify();
        }
        let model = &self.workspace_shell.model;
        let timelines = &self.workspace_shell.sessions.timelines;
        // A retained request without a subscription can have its answer in the unread history.
        let unread_or_needs_you: Vec<_> = model
            .workspaces()
            .iter()
            .flat_map(|workspace| model.sessions_in(&workspace.id))
            .filter(|session| {
                session.state == zaino_protocol::SessionStateKind::NeedsYou
                    || timelines
                        .get(&session.id)
                        .is_some_and(|timeline| timeline.background && !timeline.subscribed)
            })
            .map(|session| session.id.clone())
            .collect();
        for id in unread_or_needs_you {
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
        timeline.background = !self.workspace_shell.model.has_session_tab(id);
        if timeline.replay.is_some()
            || (timeline.subscribed && timeline.waiting.is_empty() && timeline.seq >= latest_seq)
        {
            return;
        }
        let previous_progress = self
            .workspace_shell
            .model
            .session(id)
            .and_then(|session| session.progress.clone());
        let generation = Arc::new(());
        timeline.replay = Some(generation.clone());
        let initial = !timeline.subscribed && timeline.seq == 0;
        let mut after_seq = Some(timeline.seq);
        let source = client.clone();
        let id = id.to_owned();
        let runtime = self.tokio_rt.clone();
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let result = loop {
                let params = SessionSubscribeParams {
                    session_id: id.clone(),
                    after_seq,
                };
                let page_client = client.clone();
                let request =
                    runtime.spawn(async move { page_client.session_subscribe(params).await });
                let reply = match request.await {
                    Ok(Ok(reply)) => reply,
                    Ok(Err(err)) => break Err(err.to_string()),
                    Err(err) => break Err(err.to_string()),
                };
                let has_more = reply.has_more;
                let last_seq = reply.events.last().map(|ev| ev.seq);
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
                        let Some(timeline) = shell.workspace_shell.sessions.timelines.get_mut(&id)
                        else {
                            return false;
                        };
                        if timeline
                            .replay
                            .as_ref()
                            .is_none_or(|current| !Arc::ptr_eq(&generation, current))
                        {
                            return false;
                        }
                        for event in batch {
                            let _moment = timeline.ingest(event);
                        }
                        shell.notify_island(cx);
                        cx.notify();
                        true
                    });
                    if !matches!(updated, Ok(true)) {
                        return;
                    }
                    if events.peek().is_some() || has_more {
                        // Let GPUI handle input between batches and pages of a long replay.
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
                if !has_more {
                    break Ok((reply.session, reply.effective_config));
                }
                let Some(next_seq) = last_seq else {
                    break Ok((reply.session, reply.effective_config));
                };
                if after_seq.is_some_and(|prev| next_seq <= prev) {
                    break Ok((reply.session, reply.effective_config));
                }
                after_seq = Some(next_seq);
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
                if timeline
                    .replay
                    .as_ref()
                    .is_none_or(|current| !Arc::ptr_eq(&generation, current))
                {
                    return;
                }
                timeline.replay = None;
                let mut newly_subscribed = false;
                match result {
                    Ok((session, config)) => {
                        if !waits_for_permission(session.state) {
                            timeline.expire_permissions_through(session.latest_seq);
                        }
                        if timeline.config != config {
                            timeline.config = config;
                            timeline.config_revision = timeline.config_revision.wrapping_add(1);
                        }
                        if initial {
                            // Give offscreen rows an estimate until the virtual list measures them.
                            timeline.list.reset_with_uniform_height(
                                timeline.rows.len(),
                                unit(50.).to_pixels(shell.applied_scale.rem_size()),
                            );
                        }
                        newly_subscribed = !timeline.subscribed;
                        timeline.subscribed = true;
                        let model = &mut shell.workspace_shell.model;
                        // Ticket progress can change while the same event sequence replays.
                        if model.session(&id).is_some_and(|current| {
                            current.latest_seq < session.latest_seq
                                || current.progress == previous_progress
                        }) {
                            model.refresh_session(session);
                        }
                    }
                    Err(err) => shell.show_toast(err, true, cx),
                }
                // A Session without a tab keeps only its unanswered requests.
                if let Some(timeline) = shell.workspace_shell.sessions.timelines.get_mut(&id)
                    && timeline.background
                {
                    timeline.release_history();
                }
                if newly_subscribed {
                    shell.report_shown_sessions();
                }
                shell.notify_island(cx);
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
                shell.notify_island(cx);
                shell.publish_ticket_details(cx);
                cx.notify();
            }));
        })
        .detach();
    }

    pub(in crate::ui::shell) fn remeasure_timelines(&self) {
        for timeline in self.workspace_shell.sessions.timelines.values() {
            timeline.list.remeasure_items(0..timeline.rows.len());
        }
    }

    pub(super) fn render_session_timeline(
        &self,
        session: &SessionDto,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        crate::ui::count_render!(crate::ui::redraw_budget::View::Session);
        let mut column = div()
            .debug_selector(|| "session-column".into())
            .flex()
            .flex_col()
            .flex_1()
            .min_h(unit(0.0))
            .w_full()
            .max_w(unit(660.0))
            .px(unit(20.0))
            .pt(unit(14.0))
            .pb(unit(4.0));
        if let Some(timeline) = self.workspace_shell.sessions.timelines.get(&session.id) {
            let id = session.id.clone();
            let weak = cx.weak_entity();
            column = column.child(
                div()
                    .id("session-timeline")
                    .debug_selector(|| "session-timeline".into())
                    .flex_1()
                    .min_h(unit(0.0))
                    .w_full()
                    .relative()
                    // Painted first: the rows of this frame record their texts anew.
                    .child({
                        let painted = self.workspace_shell.sessions.selecting.painted.clone();
                        gpui::canvas(|_, _, _| {}, move |_, (), _, _| painted.clear()).absolute()
                    })
                    .child(crate::ui::scrollbar::scrollbars_for(
                        "session-timeline",
                        crate::ui::scrollbar::ScrollSource::List(timeline.list.clone()),
                        list(timeline.list.clone(), move |index, window, cx| {
                            let now = cx.background_executor().now();
                            let reduce = !motion_enabled(window, cx);
                            let Some(shell) = weak.upgrade() else {
                                return div().into_any_element();
                            };
                            let shell = shell.read(cx);
                            let sessions = &shell.workspace_shell.sessions;
                            let row = &sessions.timelines[&id].rows[index];
                            shell.render_timeline_row(
                                &id,
                                index,
                                row,
                                &weak,
                                RowRender {
                                    window,
                                    now,
                                    reduce,
                                    row: row.id,
                                    selection: sessions.selecting.selection(&id),
                                    painted: sessions.selecting.painted.clone(),
                                },
                            )
                        })
                        .size_full(),
                    ))
                    .child(selecting::listener(
                        session.id.clone(),
                        timeline.list.clone(),
                        cx.weak_entity(),
                    )),
            );
            if timeline.thinking {
                column = column.child(
                    div()
                        .relative()
                        .pb(unit(14.0))
                        .flex()
                        .text_size(unit(12.0))
                        .line_height(gpui::relative(1.5))
                        .child(div().opacity(0.0).child("Thinking…"))
                        .child(
                            self.thinking_bounds
                                .measure()
                                .absolute()
                                .inset_0()
                                .size_full(),
                        ),
                );
            }
        }
        column
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "timeline row and card counts fit in f32 pixels"
    )]
    fn render_timeline_row(
        &self,
        id: &str,
        index: usize,
        row: &timeline::Row,
        shell: &WeakEntity<Self>,
        mut render: RowRender<'_>,
    ) -> AnyElement {
        let seq = row.seq;
        let fresh = row.fresh.replace(false);
        let (rise, rise_active) = row
            .rise
            .borrow_mut()
            .progress(fresh, render.now, render.reduce);
        if rise_active {
            crate::ui::next_motion_frame(render.window);
        }
        let toggle = |label: &'static str| {
            let id = id.to_owned();
            let shell = shell.clone();
            div()
                .id((label, seq))
                .debug_selector(move || format!("session-{label}-{seq}"))
                .keyboard_control()
                .cursor_pointer()
                .on_click(move |event, _, cx| {
                    drop(shell.update(cx, |shell, cx| {
                        if shell.click_selected_text(event) {
                            return;
                        }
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
                    .rounded(unit(14.0))
                    .bg(colors::USER_MESSAGE.to_hsla())
                    .px(unit(15.0))
                    .py(unit(10.0))
                    .line_height(gpui::relative(1.6))
                    .child(render.text(0, Part::new(text.clone()))),
            ),
            Content::ChildResult(text) => div().child(
                marked("child-result", seq)
                    .line_height(gpui::relative(1.6))
                    .text_color(colors::TEXT_2.to_hsla())
                    .child(render.text(0, Part::new(text.clone()))),
            ),
            Content::Agent(text) => {
                #[cfg(all(test, debug_assertions))]
                crate::ui::redraw_budget::MESSAGE_BYTES
                    .with(|bytes| bytes.set(bytes.get() + text.len()));
                let line = timeline::agent_line(text);
                div().child(
                    marked("agent", seq)
                        .line_height(gpui::relative(1.6))
                        .when(line.is_empty(), |row| row.h(unit(13.0 * 1.6)))
                        .child(render.text(0, Part::new(line.to_owned()))),
                )
            }
            Content::Permission(permission) => {
                self.render_permission(id, index, seq, permission, shell, &mut render)
            }
            Content::Plan(plan) => {
                let steps = &plan.steps;
                let done = steps
                    .iter()
                    .filter(|step| step.status == StepStatus::Done)
                    .count();
                let now = render.now;
                let reduce = render.reduce;
                let segment_colors = {
                    let mut bar = plan.bar.borrow_mut();
                    let mut segments = Vec::with_capacity(steps.len());
                    let mut active = false;
                    for (index, step) in steps.iter().enumerate() {
                        let target = step_bar_color(step.status);
                        if index >= bar.len() {
                            bar.push(ColorTransition::settled(target, PLAN_COLOR_DURATION));
                        }
                        let transition = &mut bar[index];
                        active = transition.retarget_at(target, now, reduce, PLAN_COLOR_DURATION)
                            || active;
                        segments.push(transition.color_at(now));
                    }
                    bar.truncate(steps.len());
                    if active {
                        crate::ui::next_motion_frame(render.window);
                    }
                    segments
                };
                div().child(
                    marked("plan", seq)
                        .rounded(unit(16.0))
                        .bg(colors::BG_CARD.to_hsla())
                        .border_1()
                        .border_color(colors::BORDER_CARD.to_hsla())
                        .px(unit(16.0))
                        .py(unit(14.0))
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .flex()
                                .justify_between()
                                .items_center()
                                .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child("Plan"))
                                .child(
                                    div()
                                        .text_color(colors::TEXT_3.to_hsla())
                                        .child(format!("{done}/{}", steps.len())),
                                ),
                        )
                        .child(
                            div().my(unit(8.0)).flex().gap(unit(3.0)).children(
                                segment_colors
                                    .into_iter()
                                    .enumerate()
                                    .map(|(index, color)| {
                                        div()
                                            .debug_selector(move || {
                                                format!("session-plan-segment-{seq}-{index}")
                                            })
                                            .h(unit(5.0))
                                            .flex_1()
                                            .rounded(unit(3.0))
                                            .bg(color)
                                    }),
                            ),
                        )
                        .children(steps.iter().map(|step| {
                            div()
                                .flex()
                                .items_center()
                                .gap(unit(10.0))
                                .h(unit(24.0))
                                .text_color(step_text_color(step.status).to_hsla())
                                .child(
                                    div()
                                        .size(unit(7.0))
                                        .flex_shrink_0()
                                        .rounded_full()
                                        .bg(step_dot_color(step.status).to_hsla()),
                                )
                                .child(step.text.clone())
                        })),
                )
            }
            Content::Tool(tool) => {
                let (output, output_active) = tool.output_anim.borrow_mut().value(
                    tool.expanded,
                    render.now,
                    render.reduce,
                    TOOL_OUTPUT_DURATION,
                );
                if output_active {
                    crate::ui::next_motion_frame(render.window);
                }
                let appearance = tool_appearance(&tool.status);
                let mut tool_row = div()
                    .font_family(self.fonts.mono.clone())
                    .text_size(unit(12.0))
                    .text_color(appearance.row.to_hsla());
                tool_row = tool_row.child(
                    toggle("tool")
                        .role(Role::Button)
                        .aria_label(tool_accessible_label(tool))
                        .aria_expanded(tool.expanded)
                        .px(unit(4.0))
                        .py(unit(2.0))
                        .rounded(unit(7.0))
                        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                        .child(render.text(0, tool.title_part())),
                );
                if output > 0.0 && !tool.output.is_empty() {
                    // The output parts follow the title part.
                    let mut part = 0;
                    let lines: usize = tool
                        .output
                        .iter()
                        .map(|text| text.lines().count().max(1))
                        .sum();
                    let content_height = 14.0 + 17.0 * lines as f32;
                    tool_row = tool_row.child(
                        marked("tool-output", seq)
                            .h(unit(content_height * output))
                            .overflow_hidden()
                            .child(
                                div()
                                    .mt(unit(6.0))
                                    .border_l(unit(2.0))
                                    .border_color(appearance.rule.to_hsla())
                                    .pl(unit(12.0))
                                    .py(unit(4.0))
                                    .text_size(unit(11.5))
                                    .line_height(unit(17.0))
                                    .text_color(appearance.output.to_hsla())
                                    .children(tool.output_lines().map(|line| {
                                        part += 1;
                                        div().child(render.text(part, Part::new(line.to_owned())))
                                    })),
                            ),
                    );
                }
                let mut part = if tool.expanded {
                    tool.output_lines().count()
                } else {
                    0
                };
                for (index, diff) in tool.diffs.iter().enumerate() {
                    let mut text = |shown: Part| {
                        part += 1;
                        render.text(part, shown)
                    };
                    tool_row = tool_row.child(
                        div()
                            .id(("diff", index))
                            .debug_selector(move || format!("session-diff-{seq}"))
                            .mt(unit(8.0))
                            .rounded(unit(14.0))
                            .bg(colors::BG_CARD.to_hsla())
                            .overflow_hidden()
                            .border_1()
                            .border_color(colors::BORDER_CARD.to_hsla())
                            .line_height(gpui::relative(1.8))
                            .text_color(colors::TEXT_2.to_hsla())
                            .child(
                                div()
                                    .px(unit(14.0))
                                    .py(unit(7.0))
                                    .bg(colors::BG_INPUT.to_hsla())
                                    .flex()
                                    .justify_between()
                                    .child(text(Part::new(diff.path.clone())))
                                    .child(format!("+{} −{}", diff.added, diff.removed)),
                            )
                            .when(diff.removed > 0, |el| {
                                el.child(
                                    div()
                                        .px(unit(14.0))
                                        .py(unit(3.0))
                                        .bg(colors::DIFF_REMOVED.to_hsla())
                                        .child(text(Part::new(diff.before.clone()))),
                                )
                            })
                            .when(diff.added > 0, |el| {
                                el.child(
                                    div()
                                        .px(unit(14.0))
                                        .py(unit(3.0))
                                        .bg(colors::DIFF_ADDED.to_hsla())
                                        .child(text(Part::new(diff.after.clone()))),
                                )
                            }),
                    );
                }
                tool_row
            }
            Content::Deck(deck) => {
                let (fan, fan_active) = deck.fan.borrow_mut().value(
                    deck.expanded,
                    render.now,
                    render.reduce,
                    DECK_FAN_DURATION,
                );
                if fan_active {
                    crate::ui::next_motion_frame(render.window);
                }
                let tools = &deck.tools;
                let stack = tools.len().min(3);
                let collapsed_height = 56.0 + 12.0 * stack.saturating_sub(1) as f32 + 2.0;
                let fanned_height = 56.0 + 64.0 * tools.len().saturating_sub(1) as f32 + 2.0;
                let height = collapsed_height + (fanned_height - collapsed_height) * fan;
                let count = if deck.expanded { tools.len() } else { stack };
                let mut deck_element = toggle("deck").relative().w_full().h(unit(height));
                for index in (0..count).rev() {
                    let inset = 16.0 * index as f32 * (1.0 - fan);
                    let top = (12.0 + (64.0 - 12.0) * fan) * index as f32;
                    let tool = &tools[index];
                    let selector = if deck.expanded && index == 0 {
                        format!("session-sub-agent-{seq}")
                    } else {
                        format!("session-sub-agent-card-{seq}-{index}")
                    };
                    let (state_label, state_color) = subagent_state(&tool.status);
                    let subtitle = tool.subtitle();
                    let card = div()
                        .id(gpui::SharedString::from(format!(
                            "sub-agent-card-{seq}-{index}"
                        )))
                        .debug_selector(move || selector.clone())
                        .absolute()
                        .top(unit(top))
                        .left(unit(inset))
                        .right(unit(inset))
                        .h(unit(56.0))
                        .rounded(unit(14.0))
                        .border_1()
                        .border_color(colors::BORDER_POPOVER.to_hsla())
                        .bg(colors::SUBAGENT_BG[index % 3].to_hsla())
                        .shadow(vec![BoxShadow {
                            color: Hsla {
                                h: 0.0,
                                s: 0.0,
                                l: 0.0,
                                a: 0.4,
                            },
                            offset: gpui::point(
                                px(0.0),
                                unit(10.0).to_pixels(render.window.rem_size()),
                            ),
                            blur_radius: unit(24.0).to_pixels(render.window.rem_size()),
                            spread_radius: px(0.0),
                            inset: false,
                        }])
                        .px(unit(16.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex_1()
                                .min_w(unit(0.0))
                                .flex()
                                .flex_col()
                                .gap(unit(2.0))
                                .child(
                                    div()
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .truncate()
                                        .child(tool.title.replace('\n', "\\n")),
                                )
                                .when_some(subtitle, |el, subtitle| {
                                    el.child(
                                        div()
                                            .font_family(self.fonts.mono.clone())
                                            .text_size(unit(11.0))
                                            .text_color(colors::TEXT_3.to_hsla())
                                            .truncate()
                                            .child(subtitle),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(unit(12.5))
                                .text_color(state_color.to_hsla())
                                .child(state_label),
                        );
                    deck_element = deck_element.child(card);
                }
                div().child(deck_element)
            }
        };
        div()
            .id(("timeline-row", index))
            .relative()
            .top(unit(8.0 * (1.0 - rise)))
            .opacity(rise)
            .w_full()
            .when(
                !matches!(&row.content, Content::Agent(text) if text.ends_with('\n')),
                |row| row.pb(unit(14.0)),
            )
            .text_size(unit(13.0))
            .line_height(gpui::relative(1.5))
            .text_color(colors::TEXT_BODY.to_hsla())
            .child(body)
            .into_any_element()
    }

    fn render_permission(
        &self,
        id: &str,
        index: usize,
        seq: u64,
        row: &Permission,
        shell: &WeakEntity<Self>,
        render: &mut RowRender<'_>,
    ) -> Div {
        let now = render.now;
        let reduce = render.reduce;
        let pending = self
            .workspace_shell
            .sessions
            .answering
            .contains(&(id.to_owned(), row.request_id.clone()));
        let border_token = permission_border(row.status, row.result.is_some());
        let border_color = {
            let mut border_anim = row.border_anim.borrow_mut();
            let anim = border_anim.get_or_insert_with(|| {
                ColorTransition::settled(border_token, PERMISSION_BORDER_DURATION)
            });
            let active = anim.retarget_at(border_token, now, reduce, PERMISSION_BORDER_DURATION);
            let color = anim.color_at(now);
            drop(border_anim);
            if active {
                crate::ui::next_motion_frame(render.window);
            }
            color
        };
        let actions_open = matches!(row.status, PermissionStatus::Pending) && !pending;
        let (actions, actions_active) = row.buttons_anim.borrow_mut().value(
            actions_open,
            now,
            reduce,
            PERMISSION_BUTTONS_DURATION,
        );
        if actions_active {
            crate::ui::next_motion_frame(render.window);
        }
        let mut card = div()
            .debug_selector(move || format!("session-permission-card-{seq}"))
            .flex()
            .flex_col()
            .px(unit(16.0))
            .py(unit(14.0))
            .rounded(unit(16.0))
            .border_1()
            .border_color(border_color)
            .bg(colors::PERMISSION_BG.to_hsla());
        let (title, expandable) = match row.status {
            PermissionStatus::Pending => ("Permission required".to_owned(), false),
            PermissionStatus::Answered(decision) => answered_permission_title_for(
                decision,
                row.progress.as_deref(),
                row.result.as_deref(),
                row.result_kind,
            ),
            PermissionStatus::Expired => ("Permission expired".to_owned(), false),
        };
        let selector_title = title.clone();
        let title_text = div()
            .debug_selector(move || format!("session-permission-title-{seq}-{selector_title}"))
            .flex_1()
            .min_w(unit(0.0))
            .truncate()
            .child(title);
        let title_line = div()
            .debug_selector(move || format!("session-permission-title-line-{seq}"))
            .flex()
            .flex_1()
            .min_w(unit(0.0))
            .child(title_text);
        let mut title_row = div().flex().items_center().justify_between().gap(unit(8.0));
        title_row = match row.status {
            PermissionStatus::Answered(_) => {
                let mut answered = marked("permission-answered", seq)
                    .flex()
                    .flex_1()
                    .min_w(unit(0.0))
                    .child(title_line);
                if expandable {
                    // A drag over the title opens nothing.
                    let id = id.to_owned();
                    let shell = shell.clone();
                    answered = answered.keyboard_control().cursor_pointer().on_click(
                        move |event, _, cx| {
                            drop(shell.update(cx, |shell, cx| {
                                if shell.click_selected_text(event) {
                                    return;
                                }
                                if let Some(timeline) =
                                    shell.workspace_shell.sessions.timelines.get_mut(&id)
                                {
                                    timeline.toggle(index);
                                    cx.notify();
                                }
                            }));
                        },
                    );
                }
                title_row.child(answered)
            }
            PermissionStatus::Expired => {
                title_row.child(marked("permission-expired", seq).child(title_line))
            }
            PermissionStatus::Pending => title_row.child(title_line),
        };
        if !row.policy_files.is_empty() {
            let policy_label = row
                .policy_files
                .iter()
                .map(AsRef::as_ref)
                .collect::<Vec<_>>()
                .join(", ");
            let policy_selector = format!("session-permission-policy-{seq}-{policy_label}");
            title_row = title_row.child(
                div()
                    .debug_selector(move || format!("session-permission-policy-{seq}"))
                    .flex_shrink_0()
                    .text_size(unit(11.0))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .font_family(self.fonts.mono.clone())
                    .child(
                        div()
                            .debug_selector(move || policy_selector.clone())
                            .child(policy_label),
                    ),
            );
        }
        card = card.child(title_row).child(
            div()
                .debug_selector(move || format!("session-permission-command-{seq}"))
                .mt(unit(8.0))
                .px(unit(12.0))
                .py(unit(9.0))
                .rounded(unit(9.0))
                .bg(colors::BG_WINDOW.to_hsla())
                .font_family(self.fonts.mono.clone())
                .text_size(unit(12.0))
                .text_color(colors::TEXT.to_hsla())
                .child(render.text(0, Part::new(row.title.clone()))),
        );
        if self
            .workspace_shell
            .model
            .session(id)
            .is_some_and(|session| session.policy_rules_unenforced)
        {
            card = card.child(
                div()
                    .debug_selector(move || format!("session-permission-policy-notice-{seq}"))
                    .mt(unit(8.0))
                    .text_size(unit(12.0))
                    .text_color(colors::WARNING.to_hsla())
                    .child("This Harness may skip some policy rules."),
            );
        }
        if row.result_expanded
            && let Some(result) = &row.result
        {
            card = card.child(
                div()
                    .debug_selector(move || format!("session-permission-result-{seq}"))
                    .mt(unit(6.0))
                    .border_l(unit(2.0))
                    .border_color(colors::TREE_LINE.to_hsla())
                    .pl(unit(12.0))
                    .py(unit(4.0))
                    .font_family(self.fonts.mono.clone())
                    .text_size(unit(11.5))
                    .line_height(unit(17.0))
                    .text_color(colors::TEXT_2.to_hsla())
                    .children((1..).zip(result.lines()).map(|(part, line)| {
                        div().child(render.text(part, Part::new(line.to_owned())))
                    })),
            );
        }
        if pending && matches!(row.status, PermissionStatus::Pending) {
            card = card.child(
                div()
                    .pt(unit(12.0))
                    .text_size(unit(12.0))
                    .text_color(colors::TEXT_3.to_hsla())
                    .child("Sending decision…"),
            );
        }
        if matches!(row.status, PermissionStatus::Pending) && actions > 0.0 {
            card = card.child(
                div()
                    .debug_selector(move || format!("session-permission-actions-{seq}"))
                    .h(unit(42.0 * actions))
                    .overflow_hidden()
                    .child(div().pt(unit(12.0)).flex().gap(unit(8.0)).children(
                        PERMISSION_BUTTONS.into_iter().filter_map(|button| {
                            let params =
                                permission_params(id, &row.request_id, &row.options, button)?;
                            let shell = shell.clone();
                            Some(
                                div()
                                    .id((button.action, seq))
                                    .debug_selector(move || {
                                        format!("session-{}-{seq}", button.action)
                                    })
                                    .keyboard_control()
                                    .cursor_pointer()
                                    .h(unit(30.0))
                                    .px(if button.decision == PermissionDecision::Allow {
                                        unit(14.0)
                                    } else {
                                        unit(12.0)
                                    })
                                    .flex()
                                    .items_center()
                                    .rounded(unit(layout::BUTTON_RADIUS))
                                    .when(button.decision == PermissionDecision::Allow, |el| {
                                        el.bg(colors::PRIMARY_BG.to_hsla())
                                            .text_color(colors::PRIMARY_FG.to_hsla())
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .hover(|style| {
                                                style.bg(colors::PRIMARY_HOVER.to_hsla())
                                            })
                                    })
                                    .when(button.decision == PermissionDecision::Deny, |el| {
                                        el.text_color(colors::TEXT_2.to_hsla())
                                            .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                                    })
                                    .child(button.label)
                                    .on_click(move |_, _, cx| {
                                        drop(shell.update(cx, |shell, cx| {
                                            shell.answer_permission(params.clone(), cx);
                                        }));
                                    }),
                            )
                        }),
                    )),
            );
        }
        card
    }
}

const SHORT_RESULT_CHARS: usize = 48;

fn permission_border(status: PermissionStatus, has_result: bool) -> ColorToken {
    match status {
        PermissionStatus::Pending => colors::PERMISSION_BORDER_PENDING,
        PermissionStatus::Answered(PermissionDecision::Allow) if has_result => {
            colors::PERMISSION_BORDER_DONE
        }
        PermissionStatus::Answered(_) | PermissionStatus::Expired => colors::TREE_LINE,
    }
}

#[cfg(test)]
fn answered_permission_title(
    decision: PermissionDecision,
    progress: Option<&str>,
    result: Option<&str>,
) -> (String, bool) {
    answered_permission_title_for(decision, progress, result, ResultKind::Success)
}

fn answered_permission_title_for(
    decision: PermissionDecision,
    progress: Option<&str>,
    result: Option<&str>,
    kind: ResultKind,
) -> (String, bool) {
    match decision {
        PermissionDecision::Deny => ("Denied · skipped".to_owned(), false),
        PermissionDecision::Allow => {
            if let Some(result) = result {
                let title = permission_result_title(short_result(result), kind);
                return (title, true);
            }
            match progress
                .map(str::trim)
                .filter(|progress| !progress.is_empty())
            {
                Some(progress) => (progress.to_owned(), false),
                None => ("Allowed".to_owned(), false),
            }
        }
    }
}

fn permission_result_title(short: Option<String>, kind: ResultKind) -> String {
    match kind {
        ResultKind::Success => short.map_or_else(
            || "Allowed".to_owned(),
            |short| format!("Allowed · {short}"),
        ),
        ResultKind::Failed => match short {
            Some(short)
                if short == "failed" || short.to_ascii_lowercase().starts_with("failed:") =>
            {
                format!("Allowed · {short}")
            }
            Some(short) => format!("Allowed · failed: {short}"),
            None => "Allowed · failed".to_owned(),
        },
        ResultKind::Cancelled => "Allowed · cancelled".to_owned(),
    }
}

fn short_result(result: &str) -> Option<String> {
    let trimmed = result.trim();
    if is_raw_json(trimmed) {
        return None;
    }
    let line = trimmed
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())?;
    if line.starts_with('{') || line.starts_with('[') || matches!(line, "}" | "]" | "{" | "[") {
        return None;
    }
    let count = line.chars().count();
    if count <= SHORT_RESULT_CHARS {
        return Some(line.to_owned());
    }
    let mut short: String = line.chars().take(SHORT_RESULT_CHARS - 1).collect();
    short.push('…');
    Some(short)
}

fn is_raw_json(text: &str) -> bool {
    (text.starts_with('{') && text.ends_with('}')) || (text.starts_with('[') && text.ends_with(']'))
}

fn marked(label: &'static str, seq: u64) -> gpui::Stateful<Div> {
    div()
        .id((label, seq))
        .debug_selector(move || format!("session-{label}-{seq}"))
}

fn step_bar_color(status: StepStatus) -> ColorToken {
    match status {
        StepStatus::Done => colors::SUCCESS,
        StepStatus::Current => colors::ACCENT,
        StepStatus::Pending => colors::TRACK_TICK,
    }
}

fn step_dot_color(status: StepStatus) -> ColorToken {
    match status {
        StepStatus::Done => colors::SUCCESS,
        StepStatus::Current => colors::ACCENT,
        StepStatus::Pending => colors::PLAN_DOT_PENDING,
    }
}

fn step_text_color(status: StepStatus) -> ColorToken {
    match status {
        StepStatus::Done => colors::TEXT_MUTED,
        StepStatus::Current | StepStatus::Pending => colors::TEXT_BODY,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ToolAppearance {
    row: ColorToken,
    output: ColorToken,
    rule: ColorToken,
}

fn tool_appearance(status: &ToolStatus) -> ToolAppearance {
    if status.is_failed() {
        ToolAppearance {
            row: colors::DANGER,
            output: colors::DANGER,
            rule: colors::DANGER,
        }
    } else {
        ToolAppearance {
            row: colors::TEXT_3,
            output: colors::TEXT_2,
            rule: colors::TREE_LINE,
        }
    }
}

fn tool_accessible_label(tool: &Tool) -> String {
    let mut label = tool.title.to_string();
    if tool.status.is_failed() {
        label.push_str(" · failed");
    }
    if let Some(ms) = tool.duration {
        label.push_str(" · ");
        label.push_str(&ms.to_string());
        label.push_str("ms");
    }
    label
}

fn subagent_state(status: &ToolStatus) -> (String, ColorToken) {
    match status {
        ToolStatus::InProgress => ("Running".to_owned(), colors::SUCCESS),
        ToolStatus::Completed => ("Done".to_owned(), colors::ACCENT_TEXT),
        ToolStatus::Failed => ("Failed".to_owned(), colors::DANGER),
        ToolStatus::Other(label) if !label.is_empty() => (label.to_string(), colors::TEXT_3),
        ToolStatus::Pending | ToolStatus::Other(_) => ("Queued".to_owned(), colors::TEXT_3),
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
impl ZainoShell {
    pub(crate) fn screenshot_expand_tool(&mut self, session_id: &str, cx: &mut Context<Self>) {
        if let Some(timeline) = self.workspace_shell.sessions.timelines.get_mut(session_id) {
            for index in 0..timeline.rows.len() {
                if let Content::Tool(tool) = &mut timeline.rows[index].content {
                    tool.expanded = true;
                    timeline.list.remeasure_items(index..index + 1);
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn screenshot_answer_permission(
        &mut self,
        session_id: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(timeline) = self.workspace_shell.sessions.timelines.get_mut(session_id) {
            for index in 0..timeline.rows.len() {
                if let Content::Permission(permission) = &mut timeline.rows[index].content {
                    permission.status = PermissionStatus::Answered(PermissionDecision::Allow);
                    permission.progress = None;
                    permission.result = Some("1 passed".into());
                    permission.result_kind = ResultKind::Success;
                    permission.result_expanded = true;
                    timeline.list.remeasure_items(index..index + 1);
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn screenshot_expand_deck(&mut self, session_id: &str, cx: &mut Context<Self>) {
        if let Some(timeline) = self.workspace_shell.sessions.timelines.get_mut(session_id) {
            for index in 0..timeline.rows.len() {
                if let Content::Deck(deck) = &mut timeline.rows[index].content {
                    deck.expanded = true;
                    timeline.list.remeasure_items(index..index + 1);
                }
            }
        }
        cx.notify();
    }
}

#[derive(Default)]
pub(crate) struct Thinking {
    observers: Option<Vec<gpui::Subscription>>,
}

impl Thinking {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn ensure_observers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.observers.is_some() {
            return;
        }
        let visibility = cx.observe_window_visibility(window, |_, _, _, cx| cx.notify());
        let activation = cx.observe_window_activation(window, |_, _, cx| cx.notify());
        self.observers = Some(vec![visibility, activation]);
    }
}

impl gpui::Render for Thinking {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        crate::ui::count_render!(crate::ui::redraw_budget::View::Thinking);
        self.ensure_observers(window, cx);
        let animate = motion_enabled(window, cx);
        let text = div()
            .id("session-thinking")
            .debug_selector(|| "session-thinking".into())
            .pb(unit(14.0))
            .flex()
            .line_height(gpui::relative(1.5))
            .text_size(unit(12.0))
            .text_color(colors::ACCENT_TEXT.to_hsla());
        if !animate {
            return text.child("Thinking…").into_any_element();
        }
        #[expect(
            clippy::disallowed_methods,
            reason = "the wave runs while the Session thinks. Only its own view renders, and Reduce motion or a hidden window stops it"
        )]
        let wave = Animation::new(Duration::from_millis(1200)).repeat();
        text.child(
            div()
                .flex()
                .with_animation("thinking-wave", wave, move |el, phase| {
                    el.children((0_u16..).zip("Thinking…".chars()).map(|(index, letter)| {
                        let letter_phase = (phase + 1.0 - f32::from(index) * 0.07 / 1.2).fract();
                        div()
                            .child(letter.to_string())
                            .opacity(0.3 + 0.7 * (1.0 - (letter_phase * 2.0 - 1.0).abs()))
                    }))
                }),
        )
        .into_any_element()
    }
}

impl ZainoShell {
    pub(in crate::ui::shell) fn render_thinking_overlay(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        // An offline page replaces the cached Session view without rendering it.
        if self.state.route != crate::model::NavRoute::Workspace || !self.connection.is_connected()
        {
            return None;
        }
        let id = self.visible_session_id()?;
        if !self.workspace_shell.sessions.timelines.get(id)?.thinking {
            return None;
        }
        let view = self
            .thinking
            .clone()
            .cached(crate::ui::animation_slot::fill())
            .into_any_element();
        let _ = cx;
        crate::ui::animation_slot::overlay(&self.thinking_bounds, || view)
    }
}

#[gpui::test]
fn thinking_frames_leave_parent_idle(app: &mut gpui::TestAppContext) {
    use gpui::AppContext as _;
    struct Host {
        thinking: gpui::Entity<Thinking>,
    }
    impl gpui::Render for Host {
        fn render(
            &mut self,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) -> impl gpui::IntoElement {
            div().child(self.thinking.clone())
        }
    }
    let (parent, mut view) = app.add_window_view(|_, cx| Host {
        thinking: cx.new(|_| Thinking::new()),
    });
    let view = &mut view;
    view.update(|window, _| window.activate_window());
    view.run_until_parked_with_frame();
    let notified = std::rc::Rc::new(std::cell::Cell::new(false));
    let flag = notified.clone();
    let _observer = view.update(|_, cx| cx.observe(&parent, move |_, _| flag.set(true)));
    assert!(view.update(gpui::Window::run_next_frame_callbacks) > 0);
    assert!(!notified.get(), "thinking frames notified the parent");
    view.update(|window, cx| {
        cx.set_reduce_motion(true);
        crate::ui::full_redraw(window);
    });
    view.run_until_parked_with_frame();
    view.update(gpui::Window::run_next_frame_callbacks);
    view.run_until_parked_with_frame();
    assert_eq!(view.update(gpui::Window::run_next_frame_callbacks), 0);
}

#[cfg(test)]
mod tests {
    use super::{
        PermissionStatus, ResultKind, ToolAppearance, answered_permission_title,
        answered_permission_title_for, colors, permission_border, short_result,
        tool_accessible_label, tool_appearance,
    };
    use zaino_protocol::PermissionDecision;

    #[test]
    fn failed_tool_rows_use_danger_and_other_statuses_keep_todays_colors() {
        assert_eq!(
            tool_appearance(&super::ToolStatus::Failed),
            ToolAppearance {
                row: colors::DANGER,
                output: colors::DANGER,
                rule: colors::DANGER,
            }
        );
        for status in [
            super::ToolStatus::default(),
            super::ToolStatus::Pending,
            super::ToolStatus::InProgress,
            super::ToolStatus::Completed,
            super::ToolStatus::Other("cancelled".into()),
        ] {
            assert_eq!(
                tool_appearance(&status),
                ToolAppearance {
                    row: colors::TEXT_3,
                    output: colors::TEXT_2,
                    rule: colors::TREE_LINE,
                },
                "{status:?}"
            );
        }

        let mut failed = super::Tool::default();
        failed.title = "cargo test".into();
        failed.status = super::ToolStatus::Failed;
        failed.duration = Some(42);
        assert_eq!(tool_accessible_label(&failed), "cargo test · failed · 42ms");
        let mut statusless = super::Tool::default();
        statusless.title = "cargo test".into();
        statusless.duration = Some(42);
        assert_eq!(tool_accessible_label(&statusless), "cargo test · 42ms");
    }

    #[test]
    fn permission_card_uses_its_surface_and_status_border_colours() {
        assert_eq!(colors::PERMISSION_BG.hex, 0x15_15_19);
        assert_eq!(
            permission_border(PermissionStatus::Pending, false),
            colors::PERMISSION_BORDER_PENDING
        );
        assert_eq!(
            permission_border(PermissionStatus::Answered(PermissionDecision::Allow), false),
            colors::TREE_LINE
        );
        assert_eq!(
            permission_border(PermissionStatus::Answered(PermissionDecision::Allow), true),
            colors::PERMISSION_BORDER_DONE
        );
        assert_eq!(
            permission_border(PermissionStatus::Answered(PermissionDecision::Deny), false),
            colors::TREE_LINE
        );
        assert_eq!(
            permission_border(PermissionStatus::Expired, false),
            colors::TREE_LINE
        );
    }

    #[test]
    fn permission_titles_stay_short_and_hide_raw_json() {
        assert_eq!(
            answered_permission_title(PermissionDecision::Deny, None, None),
            ("Denied · skipped".to_owned(), false)
        );
        assert_eq!(
            answered_permission_title(PermissionDecision::Allow, Some("Running tests…"), None),
            ("Running tests…".to_owned(), false)
        );
        assert_eq!(
            answered_permission_title(PermissionDecision::Allow, None, Some("1 passed")),
            ("Allowed · 1 passed".to_owned(), true)
        );
        assert_eq!(
            answered_permission_title(PermissionDecision::Allow, None, Some("{\"ok\":true}")),
            ("Allowed".to_owned(), true)
        );
        let long = "x".repeat(200);
        let (title, expandable) =
            answered_permission_title(PermissionDecision::Allow, None, Some(&long));
        assert!(expandable);
        assert!(title.chars().count() <= 64);
        assert_eq!(short_result("[1,2,3]"), None);
    }

    #[test]
    fn permission_result_titles_show_outcome_and_real_last_line() {
        assert_eq!(
            answered_permission_title_for(
                PermissionDecision::Allow,
                None,
                Some("{\n  \"session\": \"sess-1\"\n}"),
                ResultKind::Success,
            ),
            ("Allowed".to_owned(), true)
        );
        assert_eq!(
            short_result("compiling\n1 passed"),
            Some("1 passed".to_owned())
        );
        assert_eq!(
            answered_permission_title_for(
                PermissionDecision::Allow,
                None,
                Some("1 passed"),
                ResultKind::Failed,
            ),
            ("Allowed · failed: 1 passed".to_owned(), true)
        );
        assert_eq!(
            answered_permission_title_for(
                PermissionDecision::Allow,
                None,
                Some("failed: exit 1"),
                ResultKind::Failed,
            ),
            ("Allowed · failed: exit 1".to_owned(), true)
        );
        assert_eq!(
            answered_permission_title_for(
                PermissionDecision::Allow,
                None,
                Some("1 passed"),
                ResultKind::Cancelled,
            ),
            ("Allowed · cancelled".to_owned(), true)
        );
    }
}
