use super::acp::{AcpClient, AcpIncoming, AcpReply, SelectionKind, SelectionUpdate};
use super::permissions::{parse_acp_update, request_permission};
use super::selections::{clear_live_selections, update_selection};
use super::{
    PermissionRequest, SessionEntry, SessionError, SessionManager, SessionRecord, progress,
    record_and_emit, set_state,
};
use crate::notify::Notifier;
use serde_json::Value;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::mpsc;
use zaino_protocol::{SessionDto, SessionEventKind, SessionStateKind};

/// Time a cancelled turn has to end before the Daemon stops its Harness.
pub(super) const CANCEL_GRACE_TIME: Duration = Duration::from_secs(5);

/// Updates in one append. A batch stays far below the notification channel.
const MAX_BATCH: usize = 64;

fn cancel_permission_logged(reply: AcpReply, message: &str) {
    if let Err(err) = reply.cancel() {
        tracing::debug!(?err, "{message}");
    }
}

pub(super) async fn await_prompt<T>(
    prompt: impl Future<Output = T>,
    cancel: Option<Arc<tokio_util::sync::CancellationToken>>,
    manager: &std::sync::Weak<SessionManager>,
    entry: &Arc<SessionEntry>,
    turn_id: u64,
) -> (T, bool) {
    tokio::pin!(prompt);
    let mut cancelled = false;
    let result = if let Some(cancel) = cancel {
        // Poll the prompt first so cancellation cannot precede session/prompt.
        tokio::select! {
            biased;
            result = &mut prompt => result,
            () = cancel.cancelled() => {
                if let Some(manager) = manager.upgrade() {
                    cancelled = manager.cancel_turn(entry, turn_id).await;
                }
                prompt.await
            }
        }
    } else {
        prompt.await
    };

    (result, cancelled)
}

impl SessionManager {
    /// Answers open permission requests with `cancelled`, then sends `session/cancel`.
    ///
    /// The first cancel of a turn starts the [`CANCEL_GRACE_TIME`] timer. If the
    /// turn still runs when it expires, the Harness is stopped and the turn ends
    /// as cancelled.
    pub(crate) async fn cancel(
        self: &Arc<Self>,
        session_id: &str,
    ) -> Result<SessionDto, SessionError> {
        let entry = self.lookup(session_id).await?;
        let mut guard = entry.record.lock().await;
        guard.queue.clear();
        self.cancel_active(&entry, &mut guard, session_id)
    }

    async fn cancel_turn(self: &Arc<Self>, entry: &Arc<SessionEntry>, turn_id: u64) -> bool {
        let mut guard = entry.record.lock().await;
        if guard.active_turn.as_ref().map(|turn| turn.id) != Some(turn_id) {
            return false;
        }
        let id = guard.dto.id.clone();
        if let Err(error) = self.cancel_active(entry, &mut guard, &id) {
            tracing::warn!(?error, "Could not cancel trigger turn");
        }
        true
    }

    pub(super) fn cancel_active(
        self: &Arc<Self>,
        entry: &Arc<SessionEntry>,
        guard: &mut SessionRecord,
        session_id: &str,
    ) -> Result<SessionDto, SessionError> {
        let (dto, cancel_result, grace_turn) = {
            if guard.dto.archived {
                return Err(SessionError::Archived {
                    id: session_id.to_owned(),
                });
            }

            if !matches!(
                guard.dto.state,
                SessionStateKind::Running
                    | SessionStateKind::WaitingForReply
                    | SessionStateKind::NeedsYou
            ) {
                return Err(SessionError::NoActiveTurn {
                    id: session_id.to_owned(),
                });
            }
            let acp = guard
                .acp
                .clone()
                .ok_or_else(|| SessionError::NoActiveTurn {
                    id: session_id.to_owned(),
                })?;
            let agent_session_id =
                guard
                    .agent_session_id
                    .clone()
                    .ok_or_else(|| SessionError::NoActiveTurn {
                        id: session_id.to_owned(),
                    })?;
            guard.cancel_open_permissions();
            let cancel_result = acp.cancel(&agent_session_id);
            let grace_turn = if cancel_result.is_ok() {
                guard
                    .active_turn
                    .as_mut()
                    .and_then(|turn| turn.request_cancel().then_some(turn.id))
            } else {
                None
            };
            (guard.dto.clone(), cancel_result, grace_turn)
        };

        cancel_result?;
        if let Some(turn_id) = grace_turn {
            let entry = Arc::clone(entry);
            let manager = Arc::downgrade(self);
            let notifications = self.notifications.clone();
            let result_ready = Arc::clone(&self.result_ready);
            let deadline = tokio::time::Instant::now() + CANCEL_GRACE_TIME;
            tokio::spawn(async move {
                tokio::time::sleep_until(deadline).await;
                if !stop_harness_after_cancel_grace(&entry, turn_id, &notifications).await {
                    return;
                }
                result_ready.notify_one();
                if let Some(manager) = manager.upgrade() {
                    manager.drain_queue(entry);
                }
            });
        }
        Ok(dto)
    }

    async fn apply_update(
        &self,
        record: &mut SessionRecord,
        notice: &mut Option<zaino_harness::TurnFailure>,
        params: &Value,
    ) -> bool {
        if record.dto.archived {
            return false;
        }
        let update = &params["update"];
        if params["sessionId"].as_str() == record.agent_session_id.as_deref()
            && let Some(harness) = record.harness
            && let Some(signal) = harness.limit_signal(0, update)
        {
            let run = record.limit_origin(&self.notifications);
            self.usage.turn_limit(harness, signal, run).await;
        }
        if update["sessionUpdate"] == "config_option_update" {
            if params["sessionId"].as_str() == record.agent_session_id.as_deref()
                && update["configOptions"].is_array()
            {
                return self.apply_and_publish_advertisement(record, update).await;
            }
            return false;
        }
        if let Some((kind, id)) = SelectionKind::from_update(params) {
            if params.get("sessionId").and_then(Value::as_str) == record.agent_session_id.as_deref()
            {
                update_selection(record, &self.notifications, kind, id);
            }
            return false;
        }
        if record.dto.state == SessionStateKind::WaitingForReply {
            set_state(
                record,
                &self.notifications,
                SessionStateKind::Running,
                Some("agent_streaming".to_owned()),
                None,
            );
        }
        let event = parse_acp_update(params);
        if record.dto.state == SessionStateKind::Running
            && params["sessionId"].as_str() == record.agent_session_id.as_deref()
            && update["content"]["type"] == "text"
            && let SessionEventKind::AgentMessageChunk { text } = &event
            && let Some(harness) = record.harness
            && let Some(failure) = harness.turn_failure(text)
        {
            *notice = Some(failure);
        }
        let mut changed = progress::reduce(&mut record.dto.progress, &event);
        if matches!(
            update["sessionUpdate"].as_str(),
            Some("tool_call" | "tool_call_update")
        ) {
            changed |= self.observe_writes(record, update).await;
        }
        record_and_emit(record, &self.notifications, event);
        if changed {
            let progress = record.dto.progress.clone().unwrap_or_default();
            record_and_emit(
                record,
                &self.notifications,
                SessionEventKind::ProgressChanged { progress },
            );
        }
        false
    }

    async fn observe_writes(&self, record: &mut SessionRecord, update: &Value) -> bool {
        let mut changed = false;
        let remote = self
            .workspaces
            .github_remote(&record.dto.workspace_id)
            .ok()
            .flatten();
        let writes = record
            .gh_writes
            .observe(update, remote.as_ref().map(|r| r.repository.as_str()));
        if !writes.is_empty()
            && let Some(remote) = remote
        {
            self.ticket_writes(&remote.host, &writes).await;
        }
        for write in &writes {
            if record.dto.progress.as_ref().is_some_and(|p| p.pinned) {
                let mut signal = None;
                if progress::apply_gh_write(&mut signal, write) {
                    record.observed = signal.and_then(|p| p.binding);
                }
            } else {
                changed |= progress::apply_gh_write(&mut record.dto.progress, write);
            }
        }
        changed
    }

    pub(super) fn spawn_incoming_pump(
        self: &Arc<Self>,
        session_id: String,
        entry: Arc<SessionEntry>,
        acp: Arc<AcpClient>,
        mut in_rx: mpsc::UnboundedReceiver<AcpIncoming>,
    ) {
        let manager = Arc::clone(self);
        tokio::spawn(async move {
            manager
                .pump_messages(&entry, &acp, &mut in_rx, &session_id)
                .await;
        });
    }

    async fn pump_messages(
        self: &Arc<Self>,
        entry: &Arc<SessionEntry>,
        acp: &Arc<AcpClient>,
        in_rx: &mut mpsc::UnboundedReceiver<AcpIncoming>,
        session_id: &str,
    ) {
        let mut notice = None;
        let mut next = None;
        loop {
            let msg = match next.take() {
                Some(msg) => msg,
                None => match in_rx.recv().await {
                    Some(msg) => msg,
                    None => break,
                },
            };
            let (reply, params, in_turn) = match msg {
                AcpIncoming::Flush(done) => {
                    drop(done.send(notice.take()));
                    continue;
                }
                AcpIncoming::Update(params) => {
                    next = self
                        .commit_updates(entry, acp, in_rx, &mut notice, params)
                        .await;
                    continue;
                }
                AcpIncoming::SelectionChanged(change) => {
                    self.apply_selection(entry, acp, change).await;
                    continue;
                }
                AcpIncoming::Exited => {
                    self.handle_exit(entry, acp).await;
                    break;
                }
                AcpIncoming::PermissionRequest {
                    reply,
                    params,
                    in_turn,
                } => (reply, params, in_turn),
            };
            let perm_seq = self.next_perm_seq.fetch_add(1, Ordering::Relaxed);
            let request_id = format!("perm-{session_id}-{}-{perm_seq}", self.perm_epoch);
            let mut guard = entry.record.lock().await;
            if guard.dto.archived
                || !guard
                    .acp
                    .as_ref()
                    .is_some_and(|live| Arc::ptr_eq(live, acp))
            {
                cancel_permission_logged(reply, "failed to cancel permission for stopped Harness");
                continue;
            }
            if guard.unattended.is_some() {
                self.deny(
                    &mut guard,
                    zaino_protocol::DenialReason::InteractivePermissionRequired,
                );
                super::permissions::deny_unattended(reply, &params);
                continue;
            }
            if guard
                .active_turn
                .as_ref()
                .is_some_and(|turn| turn.cancel_requested)
            {
                cancel_permission_logged(reply, "failed to cancel permission after turn cancel");
                continue;
            }
            // A request sent just after the prompt response can beat the
            // task that publishes Idle. Publish it after the turn boundary.
            let request = PermissionRequest {
                request_id,
                reply,
                params,
            };
            if !in_turn && let Some(turn) = &mut guard.active_turn {
                turn.deferred_permissions.push(request);
            } else {
                request_permission(&mut guard, &self.notifications, request);
            }
        }
    }

    async fn commit_updates(
        self: &Arc<Self>,
        entry: &Arc<SessionEntry>,
        acp: &Arc<AcpClient>,
        in_rx: &mut mpsc::UnboundedReceiver<AcpIncoming>,
        notice: &mut Option<zaino_harness::TurnFailure>,
        mut params: Value,
    ) -> Option<AcpIncoming> {
        let mut next = None;
        let mut guard = entry.record.lock().await;
        if !guard
            .acp
            .as_ref()
            .is_some_and(|live| Arc::ptr_eq(live, acp))
        {
            return None;
        }
        // Updates that are already here go into one append.
        guard.writes.holding = true;
        let mut catalog_changed = false;
        for count in 1.. {
            catalog_changed |= self.apply_update(&mut guard, notice, &params).await;
            self.check_unattended_mode(entry, &mut guard);
            if count == MAX_BATCH {
                break;
            }
            match in_rx.try_recv() {
                Ok(AcpIncoming::Update(more)) => params = more,
                Ok(other) => {
                    next = Some(other);
                    break;
                }
                Err(_) => break,
            }
        }
        guard.writes.holding = false;
        guard.commit(&self.notifications);
        drop(guard);
        self.save_catalogs_if_changed(catalog_changed).await;
        next
    }

    fn check_unattended_mode(
        self: &Arc<Self>,
        entry: &Arc<SessionEntry>,
        guard: &mut SessionRecord,
    ) {
        if guard
            .active_turn
            .as_ref()
            .is_some_and(|turn| !turn.restoring_mode)
            && let Some(context) = &guard.unattended
            && match context.required.as_deref() {
                Some(required) => !guard.has_mode(required),
                None => guard.dto.mode.is_some(),
            }
        {
            self.deny(guard, zaino_protocol::DenialReason::ModeUnavailable);
            let id = guard.dto.id.clone();
            if self.cancel_active(entry, guard, &id).is_err() {
                tracing::warn!("Failed to cancel unattended turn after mode change");
            }
        }
    }

    async fn apply_selection(
        self: &Arc<Self>,
        entry: &Arc<SessionEntry>,
        acp: &Arc<AcpClient>,
        change: super::acp::SelectionChange,
    ) {
        let mut guard = entry.record.lock().await;
        if !guard
            .acp
            .as_ref()
            .is_some_and(|live| Arc::ptr_eq(live, acp))
        {
            return;
        }
        let mut catalog_changed = false;
        if !guard.dto.archived && !change.applied.is_closed() {
            catalog_changed = self
                .apply_selection_update(entry, &mut guard, change.update)
                .await;
            drop(change.applied.send(guard.dto.clone()));
        }
        drop(guard);
        self.save_catalogs_if_changed(catalog_changed).await;
    }

    pub(super) async fn apply_selection_update(
        self: &Arc<Self>,
        entry: &Arc<SessionEntry>,
        guard: &mut SessionRecord,
        update: SelectionUpdate,
    ) -> bool {
        let mut catalog_changed = false;
        match update {
            SelectionUpdate::Current {
                kind,
                requested,
                reported_before,
            } => {
                let current = guard.selection_reports.get(&kind).copied().unwrap_or(0);
                if current == reported_before {
                    update_selection(guard, &self.notifications, kind, &requested);
                }
            }
            SelectionUpdate::ConfigOptions(options) => {
                catalog_changed = self
                    .apply_and_publish_advertisement(
                        guard,
                        &serde_json::json!({"configOptions": options}),
                    )
                    .await;
            }
        }
        self.check_unattended_mode(entry, guard);
        catalog_changed
    }

    async fn handle_exit(&self, entry: &SessionEntry, acp: &Arc<AcpClient>) {
        let (status, stderr) = acp.wait_exit().await;
        let mut guard = entry.record.lock().await;
        if guard.archiving
            || guard.dto.archived
            || !guard
                .acp
                .as_ref()
                .is_some_and(|live| Arc::ptr_eq(live, acp))
        {
            return;
        }
        guard.acp = None;
        guard.cancel_open_permissions();
        guard.active_turn = None;
        let relay = guard.relay.take();
        clear_live_selections(&mut guard, &self.notifications);
        let exit_detail = match status {
            Some(st) => format!("agent exited with status {st}{stderr}"),
            None => "agent exited unexpectedly".to_owned(),
        };
        set_state(
            &mut guard,
            &self.notifications,
            SessionStateKind::Error,
            Some("agent_exited".to_owned()),
            Some(exit_detail),
        );
        while !guard.queue.is_empty() {
            self.fail_queued_prompt(&mut guard);
        }
        drop(guard);
        if let Some(relay) = relay {
            relay.stop().await;
        }
        // Closed can resolve before this pump clears the busy state.
        self.result_ready.notify_one();
    }
}

/// Stops a Harness whose cancelled turn did not end within the grace time.
///
/// Returns true when this call ended the turn. A turn that already ended, or a
/// Session that is archiving, is left alone.
async fn stop_harness_after_cancel_grace(
    entry: &Arc<SessionEntry>,
    turn_id: u64,
    notifications: &Notifier,
) -> bool {
    let _lifecycle = entry.lifecycle.lock().await;
    let (acp, relay) = {
        let mut guard = entry.record.lock().await;
        if guard.dto.archived || guard.archiving {
            return false;
        }
        let still_cancelling = guard
            .active_turn
            .as_ref()
            .is_some_and(|turn| turn.id == turn_id && turn.cancel_requested);
        if !still_cancelling {
            return false;
        }
        guard.cancel_open_permissions();
        guard.active_turn = None;
        (guard.acp.take(), guard.relay.take())
    };
    if let Some(acp) = acp {
        acp.kill_and_reap().await;
    }
    if let Some(relay) = relay {
        relay.stop().await;
    }

    let mut guard = entry.record.lock().await;
    if guard.dto.archived || guard.archiving {
        return false;
    }
    clear_live_selections(&mut guard, notifications);
    let completed = SessionEventKind::TurnCompleted {
        stop_reason: "cancelled".to_owned(),
    };
    let progress_changed = progress::reduce(&mut guard.dto.progress, &completed);
    record_and_emit(&mut guard, notifications, completed);
    if progress_changed {
        let progress = guard.dto.progress.clone().unwrap_or_default();
        record_and_emit(
            &mut guard,
            notifications,
            SessionEventKind::ProgressChanged { progress },
        );
    }
    set_state(
        &mut guard,
        notifications,
        SessionStateKind::Idle,
        Some("turn_cancelled".to_owned()),
        None,
    );
    true
}
