use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    Animation, AnimationExt as _, AnyElement, Context, Div, InteractiveElement as _,
    IntoElement as _, ParentElement as _, Styled as _, WeakEntity, Window, div, list,
};
use zaino_protocol::{
    PermissionDecision, PermissionOptionDto, SessionArchiveParams, SessionDto,
    SessionEventEnvelope, SessionEventKind, SessionPermissionParams, SessionStateKind,
    SessionSubscribeParams, permission_text,
};

pub(in crate::ui::shell) mod agent_images;
pub(super) mod agent_markdown;
mod composer;
pub(super) mod island;
mod motion;
mod permission_card;
mod rich_view;
mod selecting;
mod timeline;
mod tool_parsing;
mod views;
mod work_lines;
mod work_rows;

use self::timeline::{Content, PermissionStatus, PreparedEvent, Timeline};
use super::{Tab, ZainoShell};
use crate::theme::{colors, unit};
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
    cx: &'a gpui::App,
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
    pub(in crate::ui::shell) images: agent_images::AgentImageCache,
    answering: HashSet<(String, String)>,
    permission_errors: HashMap<(String, String), String>,
    card_allow_guard: island::AllowGuard,
    pub(super) composer_height: std::rc::Rc<std::cell::Cell<Option<gpui::Pixels>>>,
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

    pub(in crate::ui::shell) fn subscribed_ids(&self, model: &super::Workspaces) -> Vec<String> {
        self.timelines
            .iter()
            .filter(|(id, timeline)| timeline.subscribed && model.session(id).is_some())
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

    #[cfg(test)]
    pub(super) fn has_permission_error(&self, session_id: &str, request_id: &str) -> bool {
        self.permission_errors
            .contains_key(&(session_id.to_owned(), request_id.to_owned()))
    }

    fn retain_pending_permission_errors(&mut self) {
        if self.permission_errors.is_empty() {
            return;
        }
        let timelines = &self.timelines;
        self.permission_errors
            .retain(|(session_id, request_id), _| {
                timelines
                    .get(session_id)
                    .is_some_and(|timeline| timeline.is_permission_pending(request_id))
            });
    }
}

pub(super) fn harness_display_name(harness: &str) -> &str {
    zaino_protocol::HarnessKind::ALL
        .into_iter()
        .find(|kind| kind.as_str() == harness)
        .map_or(harness, |kind| kind.display_name())
}

impl ZainoShell {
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
                    Ok(Ok(result)) => {
                        sessions.timelines.remove(&id);
                        sessions.images.retain_sessions(|key| key != id);
                        sessions.drafts.remove(&id);
                        sessions.retain_pending_permission_errors();
                        shell.workspace_shell.model.archive_session(result.session);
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
        let visible = self.visible_session_id() == Some(&event.session_id)
            && self
                .workspace_shell
                .model
                .session(&event.session_id)
                .is_some();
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
            && sessions.timelines.contains_key(&event.session_id)
        {
            let session_id = event.session_id.clone();
            let parse_jobs = {
                let Some(timeline) = sessions.timelines.get_mut(&session_id) else {
                    return;
                };
                let _moment = timeline.ingest(event);
                timeline.take_agent_parse_jobs()
            };
            Self::spawn_agent_parse_jobs(&session_id, parse_jobs, cx);
        } else {
            self.flush_session_events(cx);
            self.session_event(event, cx);
            self.notify_island(cx);
            self.publish_ticket_details(cx);
            cx.notify();
        }
    }

    fn spawn_agent_parse_jobs(
        session_id: &str,
        jobs: Vec<timeline::AgentParseJob>,
        cx: &mut Context<Self>,
    ) {
        for job in jobs {
            let session_id = session_id.to_owned();
            let executor = cx.background_executor().clone();
            let generation = job.generation;
            let msg_id = job.msg_id;
            let request = job.request;
            cx.spawn(async move |this, cx| {
                let result = executor
                    .spawn(async move {
                        crate::model::agent_config::markdown_streaming::parse_tail_incremental(
                            request,
                        )
                    })
                    .await;
                drop(this.update(cx, |shell, cx| {
                    let Some(timeline) = shell
                        .workspace_shell
                        .sessions
                        .timelines
                        .get_mut(&session_id)
                    else {
                        return;
                    };
                    let (changed, next_job) =
                        timeline.apply_agent_parse_result(&generation, msg_id, result);
                    if let Some(next_job) = next_job {
                        Self::spawn_agent_parse_jobs(&session_id, vec![next_job], cx);
                    }
                    if changed {
                        shell.notify_messages(cx);
                    }
                }));
            })
            .detach();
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
            let session_id = first.session_id.clone();
            let jobs = timeline.take_agent_parse_jobs();
            Self::spawn_agent_parse_jobs(&session_id, jobs, cx);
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
        if self
            .workspace_shell
            .model
            .session_record(&envelope.session_id)
            .is_some_and(|session| session.archived)
        {
            return;
        }
        let id = envelope.session_id.clone();
        if let Some(SessionEventKind::AgentImageAttached {
            image_id,
            name,
            caption,
            media_type,
            width,
            height,
            ..
        }) = envelope.wire()
        {
            let row = agent_images::AgentImageRow {
                image_id: image_id.clone(),
                name: name.clone().into(),
                caption: caption.clone().map(Into::into),
                media_type: *media_type,
                width: *width,
                height: *height,
            };
            agent_images::request_image_load(self, id.clone(), &row, cx);
        }
        if let Some(
            SessionEventKind::PromptSubmitted { text, prompt_id }
            | SessionEventKind::QueuedPromptFailed { text, prompt_id },
        ) = envelope.wire()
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
        let (moment, needs_replay, parse_jobs) = {
            let Some(timeline) = self.workspace_shell.sessions.timelines.get_mut(&id) else {
                return;
            };
            let moment = timeline.ingest(envelope);
            if let Some(state_seq) = state_seq.filter(|_| !waits) {
                timeline.expire_permissions_through(state_seq);
            }
            let parse_jobs = timeline.take_agent_parse_jobs();
            (moment, !timeline.waiting.is_empty(), parse_jobs)
        };
        self.workspace_shell
            .sessions
            .retain_pending_permission_errors();
        if !parse_jobs.is_empty() {
            Self::spawn_agent_parse_jobs(&id, parse_jobs, cx);
        }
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
        if let Some(shown) = shown {
            self.workspace_shell
                .sessions
                .card_allow_guard
                .clear_if_other_session(shown);
        } else {
            self.workspace_shell.sessions.card_allow_guard.clear();
        }
        let model = &self.workspace_shell.model;
        let active = match model.active() {
            Some(Tab::Session(id)) => model.session(id),
            _ => None,
        };
        let sessions = &mut self.workspace_shell.sessions;
        sessions
            .images
            .retain_sessions(|id| model.session(id).is_some() || model.has_session_tab(id));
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
        sessions.retain_pending_permission_errors();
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
        if let Some(Tab::View { session, .. }) = self.workspace_shell.model.active() {
            let id = session.clone();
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
            self.workspace_shell
                .sessions
                .retain_pending_permission_errors();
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

    fn prune_permission_errors(&mut self) {
        self.workspace_shell
            .sessions
            .retain_pending_permission_errors();
    }

    pub(in crate::ui::shell) fn replay_session(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let latest_seq = self
            .workspace_shell
            .model
            .session_record(id)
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
            .session_record(id)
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
                        shell.ingest_replay_batch(&id, &source, &generation, batch, cx)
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
                let scale = shell.applied_scale;
                let Some(timeline) = shell.replay_timeline(&id, &source, &generation) else {
                    return;
                };
                timeline.replay = None;
                let mut newly_subscribed = false;
                match result {
                    Ok((session, config)) => {
                        if session.archived || !waits_for_permission(session.state) {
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
                                unit(50.).to_pixels(scale.rem_size()),
                            );
                        }
                        newly_subscribed = !timeline.subscribed;
                        timeline.subscribed = true;
                        let model = &mut shell.workspace_shell.model;
                        // Ticket progress can change while the same event sequence replays.
                        if model.session_record(&id).is_some_and(|current| {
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
                shell.prune_permission_errors();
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
        self.workspace_shell.sessions.permission_errors.remove(&key);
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
                        shell
                            .workspace_shell
                            .sessions
                            .permission_errors
                            .remove(&key);
                        if let Some(timeline) =
                            shell.workspace_shell.sessions.timelines.get_mut(&key.0)
                        {
                            timeline.resolve(&key.1, decision);
                        }
                        shell.workspace_shell.model.refresh_session(reply.session);
                    }
                    Ok(Err(err)) => {
                        let message = err.to_string();
                        shell
                            .workspace_shell
                            .sessions
                            .permission_errors
                            .insert(key.clone(), message.clone());
                        shell.show_toast(message, true, cx);
                    }
                    Err(err) => {
                        let message = err.to_string();
                        shell
                            .workspace_shell
                            .sessions
                            .permission_errors
                            .insert(key.clone(), message.clone());
                        shell.show_toast(message, true, cx);
                    }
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
                    .child(
                        crate::ui::scrollbar::scrollbars_for(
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
                                        cx,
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
                        )
                        .in_right_gutter(),
                    )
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

    fn ingest_replay_batch(
        &mut self,
        id: &str,
        source: &Arc<dyn crate::daemon_client::DaemonClient>,
        generation: &Arc<()>,
        batch: Vec<PreparedEvent>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(timeline) = self.replay_timeline(id, source, generation) else {
            return false;
        };
        let images_to_load: Vec<_> = batch
            .iter()
            .filter_map(|event| event.wire().and_then(image_row_from_event))
            .collect();
        for event in batch {
            let _moment = timeline.ingest(event);
        }
        let parse_jobs = timeline.take_agent_parse_jobs();
        Self::spawn_agent_parse_jobs(id, parse_jobs, cx);
        for row in &images_to_load {
            agent_images::request_image_load(self, id.to_owned(), row, cx);
        }
        self.prune_permission_errors();
        self.notify_island(cx);
        cx.notify();
        true
    }

    fn replay_timeline(
        &mut self,
        id: &str,
        source: &Arc<dyn crate::daemon_client::DaemonClient>,
        generation: &Arc<()>,
    ) -> Option<&mut Timeline> {
        if !self
            .client
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, source))
        {
            return None;
        }
        self.workspace_shell
            .sessions
            .timelines
            .get_mut(id)
            .filter(|timeline| {
                timeline
                    .replay
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(generation, current))
            })
    }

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
        let body = match &row.content {
            Content::User(text) => {
                let expanded = self
                    .workspace_shell
                    .sessions
                    .timelines
                    .get(id)
                    .is_some_and(|timeline| timeline.expanded_user.contains(&seq));
                Self::render_user_message(id, row.id, seq, text, expanded, shell, &render)
            }
            Content::QueuedFailure(text) => div().child(
                marked("queued-failure", seq)
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_color(colors::TEXT_MUTED.to_hsla())
                            .child("Queued message could not be sent"),
                    )
                    .child(render.text(0, Part::new(text.clone()))),
            ),
            Content::ChildResult(text) => div().child(
                marked("child-result", seq)
                    .line_height(gpui::relative(1.6))
                    .text_color(colors::TEXT_2.to_hsla())
                    .child(render.text(0, Part::new(text.clone()))),
            ),
            Content::AgentBlock(block_row) => {
                if matches!(
                    block_row.block.as_ref(),
                    crate::model::agent_config::markdown::MarkdownBlock::Paragraph(inlines)
                        if inlines.is_empty()
                ) {
                    return div().into_any_element();
                }
                self.render_agent_block(id, seq, block_row, shell, &render)
            }
            Content::View(view) => self.render_view(id, seq, view, shell, render.window, render.cx),
            Content::AgentImage(image_row) => {
                let cached = self
                    .workspace_shell
                    .sessions
                    .images
                    .get(id, &image_row.image_id);
                let visible = self.workspace_shell.sessions.images.visible.clone();
                let key = (id.to_owned(), image_row.image_id.clone());
                let missing = cached.is_none().then(|| (shell.clone(), image_row.clone()));
                // The list also measures off-screen rows. Only painted rows need a load.
                let track = gpui::canvas(
                    |_, _, _| {},
                    move |_, (), window, _| {
                        let id = key.0.clone();
                        visible.borrow_mut().insert(key);
                        let Some((shell, image)) = missing else {
                            return;
                        };
                        window.on_next_frame(move |_, cx| {
                            drop(shell.update(cx, |shell, cx| {
                                if shell.workspace_shell.model.session_record(&id).is_some() {
                                    agent_images::request_image_load(shell, id, &image, cx);
                                }
                            }));
                        });
                    },
                )
                .absolute()
                .size_full();
                div()
                    .relative()
                    .child(track)
                    .child(agent_images::render_inline_image(
                        id,
                        image_row,
                        cached,
                        render.reduce,
                        shell,
                    ))
            }
            Content::Permission(permission) => {
                if matches!(permission.status, PermissionStatus::Pending) {
                    return div().into_any_element();
                }
                self.render_permission_work_line(id, row.id, seq, permission, shell, &render)
            }
            Content::WorkGroup(group) => {
                let timeline = &self.workspace_shell.sessions.timelines[id];
                let ctx = work_rows::WorkRowContext {
                    id,
                    row_id: row.id,
                    list: &timeline.list,
                    shell,
                };
                self.work_group_row(ctx, seq, group, &timeline.opened_work, &mut render)
            }
        };
        let gap = match &row.content {
            Content::WorkGroup(_) | Content::Permission(_) => 4.0,
            Content::AgentBlock(block) => {
                let has_next_same_msg = self
                    .workspace_shell
                    .sessions
                    .timelines
                    .get(id)
                    .and_then(|timeline| timeline.rows.get(index + 1))
                    .is_some_and(|next| {
                        matches!(
                            &next.content,
                            Content::AgentBlock(next_block) if next_block.msg_id == block.msg_id
                        )
                    });
                if has_next_same_msg { 0.0 } else { 14.0 }
            }
            _ => 14.0,
        };
        div()
            .id(("timeline-row", index))
            .relative()
            .top(unit(8.0 * (1.0 - rise)))
            .opacity(rise)
            .w_full()
            .pb(unit(gap))
            .text_size(unit(13.0))
            .line_height(gpui::relative(1.5))
            .text_color(colors::TEXT_BODY.to_hsla())
            .child(body)
            .into_any_element()
    }

    pub(in crate::ui::shell) fn open_image_lightbox(
        &mut self,
        session_id: String,
        image: agent_images::AgentImageRow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        self.workspace_shell.sessions.images.lightbox = Some(agent_images::ImageLightbox {
            session_id,
            image,
            focus,
        });
        cx.notify();
    }

    pub(in crate::ui::shell) fn close_image_lightbox(&mut self, cx: &mut Context<Self>) {
        if self
            .workspace_shell
            .sessions
            .images
            .lightbox
            .take()
            .is_some()
        {
            cx.notify();
        }
    }

    pub(in crate::ui::shell) fn copy_lightbox_image(&mut self, cx: &mut Context<Self>) {
        let Some(lightbox) = &self.workspace_shell.sessions.images.lightbox else {
            return;
        };
        if let Some(agent_images::CachedImage::Loaded(loaded)) = self
            .workspace_shell
            .sessions
            .images
            .get(&lightbox.session_id, &lightbox.image.image_id)
        {
            agent_images::copy_image_to_clipboard(loaded, cx);
            self.show_toast("Image copied to clipboard.", false, cx);
        }
    }

    pub(in crate::ui::shell) fn save_lightbox_image(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(lightbox) = &self.workspace_shell.sessions.images.lightbox else {
            return;
        };
        let Some(agent_images::CachedImage::Loaded(loaded)) = self
            .workspace_shell
            .sessions
            .images
            .get(&lightbox.session_id, &lightbox.image.image_id)
        else {
            return;
        };
        let bytes = Arc::clone(&loaded.bytes);
        let default_name = lightbox.image.name.to_string();
        let dir = dirs_fallback();
        let prompt = cx.prompt_for_new_path(&dir, Some(&default_name));
        let _ = window;
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(dest))) = prompt.await else {
                return;
            };
            let write = cx
                .background_executor()
                .spawn(async move { crate::daemon_client::save_image_bytes(dest, &bytes) })
                .await;
            drop(this.update(cx, |shell, cx| match write {
                Ok(path) => {
                    shell.show_toast(format!("Saved image to {}", path.display()), false, cx);
                }
                Err(err) => {
                    shell.show_toast(format!("Failed to save image: {err}"), true, cx);
                }
            }));
        })
        .detach();
    }
}

fn image_row_from_event(event: &SessionEventKind) -> Option<agent_images::AgentImageRow> {
    let SessionEventKind::AgentImageAttached {
        image_id,
        name,
        caption,
        media_type,
        width,
        height,
        ..
    } = event
    else {
        return None;
    };
    Some(agent_images::AgentImageRow {
        image_id: image_id.clone(),
        name: name.clone().into(),
        caption: caption.clone().map(Into::into),
        media_type: *media_type,
        width: *width,
        height: *height,
    })
}

fn dirs_fallback() -> std::path::PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map_or_else(|| std::path::PathBuf::from("."), std::path::PathBuf::from)
}

fn marked(label: &'static str, seq: u64) -> gpui::Stateful<Div> {
    div()
        .id((label, seq))
        .debug_selector(move || format!("session-{label}-{seq}"))
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
impl ZainoShell {
    pub(crate) fn screenshot_expand_tool(&mut self, session_id: &str, cx: &mut Context<Self>) {
        if let Some(timeline) = self.workspace_shell.sessions.timelines.get_mut(session_id) {
            for index in 0..timeline.rows.len() {
                if let Content::WorkGroup(group) = &timeline.rows[index].content {
                    timeline.opened_work.insert(group.key.clone());
                    for tool in &group.tools {
                        timeline.opened_work.insert(format!("tool:{}", tool.id));
                    }
                    timeline.list.remeasure_items(index..index + 1);
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn screenshot_set_open_work(
        &mut self,
        session_id: &str,
        keys: &[&str],
        cx: &mut Context<Self>,
    ) {
        if let Some(timeline) = self.workspace_shell.sessions.timelines.get_mut(session_id) {
            timeline.opened_work.clear();
            for key in keys {
                timeline.opened_work.insert((*key).to_owned());
            }
            timeline.list.remeasure_items(0..timeline.rows.len());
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
                    permission.result_kind = timeline::ResultKind::Success;
                    permission.result_expanded = true;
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
