use super::acp::{AcpClient, AcpIncoming, SelectionKind, SelectionUpdate};
use super::permissions::{parse_acp_update, request_permission};
use super::selections::{
    apply_advertisement, clear_live_selections, emit_selections, update_selection,
};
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
const CANCEL_GRACE_TIME: Duration = Duration::from_secs(5);

/// Updates in one append. A batch stays far below the notification channel.
const MAX_BATCH: usize = 64;
impl SessionManager {
    /// Answers open permission requests with `cancelled`, then sends `session/cancel`.
    ///
    /// The first cancel of a turn starts the [`CANCEL_GRACE_TIME`] timer. If the
    /// turn still runs when it expires, the Harness is stopped and the turn ends
    /// as cancelled.
    pub(crate) async fn cancel(&self, session_id: &str) -> Result<SessionDto, SessionError> {
        let entry = self.lookup(session_id).await?;
        let (dto, cancel_result, grace_turn) = {
            let mut guard = entry.record.lock().await;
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
            let entry = Arc::clone(&entry);
            let notifications = self.notifications.clone();
            let result_ready = Arc::clone(&self.result_ready);
            let deadline = tokio::time::Instant::now() + CANCEL_GRACE_TIME;
            tokio::spawn(async move {
                tokio::time::sleep_until(deadline).await;
                if stop_harness_after_cancel_grace(&entry, turn_id, &notifications).await {
                    result_ready.notify_one();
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
    ) {
        if record.dto.archived {
            return;
        }
        let update = &params["update"];
        if params["sessionId"].as_str() == record.agent_session_id.as_deref()
            && let Some(harness) = record.harness
            && let Some(signal) = harness.limit_signal(0, update)
        {
            self.usage.observe_limit(harness, signal).await;
            return;
        }
        if update["sessionUpdate"] == "config_option_update" {
            if params["sessionId"].as_str() == record.agent_session_id.as_deref()
                && update["configOptions"].is_array()
                && apply_advertisement(record, update)
            {
                emit_selections(record, &self.notifications);
            }
            return;
        }
        if let Some((kind, id)) = SelectionKind::from_update(params) {
            if params.get("sessionId").and_then(Value::as_str) == record.agent_session_id.as_deref()
            {
                update_selection(record, &self.notifications, kind, id);
            }
            return;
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
                match msg {
                    AcpIncoming::Flush(done) => drop(done.send(notice.take())),
                    AcpIncoming::Update(mut params) => {
                        let mut guard = entry.record.lock().await;
                        if !guard
                            .acp
                            .as_ref()
                            .is_some_and(|live| Arc::ptr_eq(live, &acp))
                        {
                            continue;
                        }
                        // Updates that are already here go into one append.
                        guard.writes.holding = true;
                        for count in 1.. {
                            manager.apply_update(&mut guard, &mut notice, &params).await;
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
                        guard.commit(&manager.notifications);
                    }
                    AcpIncoming::SelectionChanged(change) => {
                        let mut guard = entry.record.lock().await;
                        if !guard
                            .acp
                            .as_ref()
                            .is_some_and(|live| Arc::ptr_eq(live, &acp))
                        {
                            continue;
                        }
                        if !guard.dto.archived {
                            match change.update {
                                SelectionUpdate::Current {
                                    kind,
                                    requested,
                                    reported_before,
                                } => {
                                    let current =
                                        guard.selection_reports.get(&kind).copied().unwrap_or(0);
                                    if current == reported_before {
                                        update_selection(
                                            &mut guard,
                                            &manager.notifications,
                                            kind,
                                            &requested,
                                        );
                                    }
                                }
                                SelectionUpdate::ConfigOptions(options) => {
                                    if apply_advertisement(
                                        &mut guard,
                                        &serde_json::json!({"configOptions": options}),
                                    ) {
                                        emit_selections(&mut guard, &manager.notifications);
                                    }
                                }
                            }
                            drop(change.applied.send(guard.dto.clone()));
                        }
                    }
                    AcpIncoming::PermissionRequest {
                        reply,
                        params,
                        in_turn,
                    } => {
                        let perm_seq = manager.next_perm_seq.fetch_add(1, Ordering::Relaxed);
                        let request_id =
                            format!("perm-{session_id}-{}-{perm_seq}", manager.perm_epoch);
                        let mut guard = entry.record.lock().await;
                        if guard.dto.archived
                            || !guard
                                .acp
                                .as_ref()
                                .is_some_and(|live| Arc::ptr_eq(live, &acp))
                        {
                            if let Err(err) = reply.cancel() {
                                tracing::debug!(
                                    ?err,
                                    "failed to cancel permission for stopped Harness"
                                );
                            }
                            continue;
                        }
                        if guard
                            .active_turn
                            .as_ref()
                            .is_some_and(|turn| turn.cancel_requested)
                        {
                            if let Err(err) = reply.cancel() {
                                tracing::debug!(
                                    ?err,
                                    "failed to cancel permission after turn cancel"
                                );
                            }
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
                            request_permission(&mut guard, &manager.notifications, request);
                        }
                    }
                    AcpIncoming::Exited => {
                        let (status, stderr) = acp.wait_exit().await;
                        let mut guard = entry.record.lock().await;
                        if guard.archiving
                            || guard.dto.archived
                            || !guard
                                .acp
                                .as_ref()
                                .is_some_and(|live| Arc::ptr_eq(live, &acp))
                        {
                            break;
                        }
                        guard.acp = None;
                        guard.cancel_open_permissions();
                        guard.active_turn = None;
                        let relay = guard.relay.take();
                        clear_live_selections(&mut guard, &manager.notifications);
                        let exit_detail = match status {
                            Some(st) => format!("agent exited with status {st}{stderr}"),
                            None => "agent exited unexpectedly".to_owned(),
                        };
                        set_state(
                            &mut guard,
                            &manager.notifications,
                            SessionStateKind::Error,
                            Some("agent_exited".to_owned()),
                            Some(exit_detail),
                        );
                        drop(guard);
                        if let Some(relay) = relay {
                            relay.stop().await;
                        }
                        // Closed can resolve before this pump clears the busy state.
                        manager.result_ready.notify_one();
                        break;
                    }
                }
            }
        });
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
