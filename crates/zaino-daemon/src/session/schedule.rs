use super::{Run, SessionError, SessionManager, StartSignals};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use zaino_protocol::{
    DenialReason, RunOutcome, ScheduleCreate, ScheduleResult, SessionCreateParams,
    SessionListParams, SessionStateKind,
};

impl SessionManager {
    pub(crate) fn retained_limit(&self, id: &str) -> bool {
        let prefix = format!("schedule-{id}-");
        self.workspaces.list().map_or(true, |workspaces| {
            workspaces
                .iter()
                .filter(|w| {
                    w.managed_worktree
                        && w.name
                            .strip_prefix(&prefix)
                            .is_some_and(|at| at.parse::<i64>().is_ok())
                })
                .count()
                >= 5
        })
    }

    pub(crate) async fn schedule_harness(&self, config: &ScheduleCreate) -> Option<String> {
        self.workspaces.get(&config.workspace_id).ok()?;
        let paths = self.paths.clone();
        let role = config.role.clone();
        tokio::task::spawn_blocking(move || crate::lineup::select(&paths, Some(role), None))
            .await
            .ok()?
            .ok()?
            .map(|s| s.assignment.harness)
    }

    pub(crate) async fn run_schedule(
        self: &Arc<Self>,
        config: ScheduleCreate,
        run: Run,
        cancel: CancellationToken,
    ) -> (
        RunOutcome,
        Option<DenialReason>,
        Option<ScheduleResult>,
        bool,
    ) {
        if cancel.is_cancelled() {
            return (RunOutcome::Failed, None, None, true);
        }
        let Some(harness) = self.schedule_harness(&config).await else {
            return (RunOutcome::Failed, None, None, false);
        };
        if self
            .harnesses
            .resolve(&harness)
            .and_then(|a| a.unattended_mode())
            .is_none()
        {
            return (
                RunOutcome::Refused,
                Some(DenialReason::UnsafeHarness),
                None,
                false,
            );
        }
        let branch = format!("schedule-{}-{}", run.heartbeat, run.scheduled_at);
        let paths = self.paths.clone();
        let workspaces = self.workspaces.clone();
        let source = config.workspace_id.clone();
        let name = branch.clone();
        let worktree_cancel = cancel.clone();
        let lifecycle = self.workspaces.lifecycle.read().await;
        let created = tokio::task::spawn_blocking(move || {
            workspaces.create_worktree(
                paths.workspace_root()?,
                paths.programs(),
                &source,
                &name,
                true,
                &worktree_cancel,
            )
        })
        .await;
        let Ok(Ok(workspace)) = created else {
            return (RunOutcome::Failed, None, None, cancel.is_cancelled());
        };
        self.notifications.lists_changed();
        if cancel.is_cancelled() {
            return self
                .finish_schedule(
                    &config.workspace_id,
                    config.auto_archive,
                    workspace.id,
                    &branch,
                    None,
                    Err(SessionError::StartCancelled),
                    &cancel,
                )
                .await;
        }
        let params = SessionCreateParams {
            workspace_id: workspace.id.clone(),
            role: Some(config.role),
            harness: String::new(),
            model: None,
            title: None,
        };
        let signals = StartSignals {
            stop: cancel.clone(),
            publishing: CancellationToken::new(),
        };
        let session = self
            .create_with_parent(params, None, None, Some(run.clone()), &signals)
            .await;
        drop(lifecycle);
        let session_id = session.as_ref().ok().map(|s| s.id.clone());
        let result = match session {
            Ok(session) => {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => Err(SessionError::StartCancelled),
                    result = self.wake(&session.id, config.prompt, run) => result,
                }
            }
            Err(error) => Err(error),
        };
        self.finish_schedule(
            &config.workspace_id,
            config.auto_archive,
            workspace.id,
            &branch,
            session_id,
            result,
            &cancel,
        )
        .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Schedule completion needs source, cleanup flag, checkout, branch, optional Session, turn result, and cancellation token"
    )]
    async fn finish_schedule(
        &self,
        source: &str,
        auto_archive: bool,
        workspace_id: String,
        branch: &str,
        session_id: Option<String>,
        result: Result<zaino_protocol::SessionDto, SessionError>,
        cancel: &CancellationToken,
    ) -> (
        RunOutcome,
        Option<DenialReason>,
        Option<ScheduleResult>,
        bool,
    ) {
        let (mut outcome, mut reason) = match result {
            Ok(_) => (RunOutcome::Submitted, None),
            Err(SessionError::UnattendedRefused(reason)) => (RunOutcome::Refused, Some(reason)),
            Err(_) => (RunOutcome::Failed, None),
        };
        let mut events = self.notifications.subscribe();
        let was_cancelled;
        let archive = loop {
            let workspace_guard = self.workspaces.lifecycle.write().await;
            let tree_guard = self.tree.lock().await;
            let tree = match &session_id {
                Some(id) => self.session_tree(id).await,
                None => Vec::new(),
            };
            let entries = {
                let sessions = self.sessions.read().await;
                tree.iter()
                    .filter_map(|id| sessions.get(id).cloned())
                    .collect::<Vec<_>>()
            };
            let mut guards = Vec::new();
            for entry in &entries {
                guards.push(entry.lifecycle.lock().await);
            }
            // Block new MCP calls between the idle check and process shutdown.
            let cancelled = cancel.is_cancelled();
            let permits = if cancelled || !schedule_busy(&entries).await {
                entries
                    .iter()
                    .flat_map(|entry| (0..super::MAX_CALLS).map(move |_| entry.calls.try_acquire()))
                    .collect::<Result<Vec<_>, _>>()
                    .ok()
            } else {
                None
            };
            if permits.is_none() && !cancelled {
                drop(permits);
                drop(guards);
                drop(tree_guard);
                drop(workspace_guard);
                // A receipt can clear without a Session event.
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => {}
                    _ = tokio::time::timeout(std::time::Duration::from_secs(1), events.recv()) => {}
                }
                continue;
            }
            for entry in entries.iter().rev() {
                if stop_schedule_agent(entry).await && reason.is_none() {
                    outcome = RunOutcome::Refused;
                    reason = Some(DenialReason::InteractivePermissionRequired);
                }
            }
            was_cancelled = cancelled;
            break self
                .decide_archive(
                    source,
                    &workspace_id,
                    branch,
                    &tree,
                    auto_archive,
                    cancelled,
                    &mut outcome,
                    reason,
                )
                .await;
        };
        (
            outcome,
            reason,
            Some(ScheduleResult {
                workspace_id,
                session_id,
                archive: archive.into(),
            }),
            was_cancelled,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Archive decision inspects checkout, tree, cancellation, and run outcome together"
    )]
    async fn decide_archive(
        &self,
        source: &str,
        workspace_id: &str,
        branch: &str,
        tree: &[String],
        auto_archive: bool,
        cancelled: bool,
        outcome: &mut RunOutcome,
        reason: Option<DenialReason>,
    ) -> &'static str {
        if cancelled && reason.is_none() {
            *outcome = RunOutcome::Failed;
        }
        if !auto_archive {
            if cancelled {
                return "cancelled";
            }
            if matches!(*outcome, RunOutcome::Submitted) {
                return "disabled";
            }
        }
        match self
            .archive_schedule(source, workspace_id, branch, tree)
            .await
        {
            Ok(()) => "archived",
            Err(archive_error) => archive_error,
        }
    }

    async fn archive_schedule(
        &self,
        source: &str,
        id: &str,
        branch: &str,
        tree: &[String],
    ) -> Result<(), &'static str> {
        let sessions = self
            .list(SessionListParams {
                workspace_id: Some(id.into()),
                include_archived: false,
            })
            .await
            .map_err(|_| "Session lookup failed")?;
        if sessions.iter().any(|s| {
            !tree.contains(&s.id)
                || !matches!(s.state, SessionStateKind::Idle | SessionStateKind::Error)
        }) {
            return Err("Workspace in use");
        }
        let check = |remove| {
            let workspaces = self.workspaces.clone();
            let programs = self.paths.programs().clone();
            let (source, id, branch) = (source.to_owned(), id.to_owned(), branch.to_owned());
            tokio::task::spawn_blocking(move || {
                workspaces
                    .check_scheduled(&programs, &source, &id, &branch, remove)
                    .map_err(|error| archive_reason(&error))
            })
        };
        check(false).await.map_err(|_| "archive check failed")??;
        if let Some(id) = tree.first() {
            self.archive_tree(id, tree, true)
                .await
                .map_err(|_| "Session archive failed")?;
        }
        // Shutdown can change the checkout or commit more work.
        check(true).await.map_err(|_| "archive failed")??;
        self.notifications.lists_changed();
        Ok(())
    }
}

async fn stop_schedule_agent(entry: &super::SessionEntry) -> bool {
    let (acp, relay, denied) = {
        let mut record = entry.record.lock().await;
        (
            record.acp.take(),
            record.relay.take(),
            record.unattended.as_ref().is_some_and(|run| run.denied),
        )
    };
    if let Some(acp) = acp {
        acp.kill_and_reap().await;
    }
    if let Some(relay) = relay {
        relay.stop().await;
    }
    denied
}

pub(super) async fn schedule_busy(entries: &[Arc<super::SessionEntry>]) -> bool {
    for entry in entries {
        let record = entry.record.lock().await;
        if record.active_turn.is_some()
            || !record.pending_results.is_empty()
            || !record.queue.is_empty()
        {
            return true;
        }
    }
    false
}

fn archive_reason(error: &anyhow::Error) -> &'static str {
    let message = error.to_string();
    if message.contains("uncommitted") {
        "uncommitted changes"
    } else if message.contains("unmerged") {
        "unmerged commits"
    } else {
        "cannot verify checkout"
    }
}
