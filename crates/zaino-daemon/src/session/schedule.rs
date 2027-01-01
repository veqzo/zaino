use super::{Run, SessionError, SessionManager, StartSignals};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use zaino_protocol::{
    DenialReason, RunOutcome, ScheduleCreate, ScheduleResult, SessionCreateParams,
    SessionListParams, SessionStateKind,
};

impl SessionManager {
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
    ) -> (RunOutcome, Option<DenialReason>, Option<ScheduleResult>) {
        let Some(harness) = self.schedule_harness(&config).await else {
            return (RunOutcome::Failed, None, None);
        };
        if self
            .harnesses
            .resolve(&harness)
            .and_then(|a| a.unattended_mode())
            .is_none()
        {
            return (RunOutcome::Refused, Some(DenialReason::UnsafeHarness), None);
        }
        let branch = format!("schedule-{}-{}", run.heartbeat, run.scheduled_at);
        let paths = self.paths.clone();
        let workspaces = self.workspaces.clone();
        let source = config.workspace_id.clone();
        let name = branch.clone();
        let lifecycle = self.workspaces.lifecycle.read().await;
        let created = tokio::task::spawn_blocking(move || {
            workspaces.create_worktree(
                paths.workspace_root()?,
                paths.programs(),
                &source,
                &name,
                true,
                &CancellationToken::new(),
            )
        })
        .await;
        let Ok(Ok(workspace)) = created else {
            return (RunOutcome::Failed, None, None);
        };
        self.notifications.lists_changed();
        let params = SessionCreateParams {
            workspace_id: workspace.id.clone(),
            role: Some(config.role),
            harness: String::new(),
            model: None,
            title: None,
        };
        let signals = StartSignals {
            stop: CancellationToken::new(),
            publishing: CancellationToken::new(),
        };
        let session = self
            .create_with_parent(params, None, None, Some(run.clone()), &signals)
            .await;
        drop(lifecycle);
        let session_id = session.as_ref().ok().map(|s| s.id.clone());
        let result = match session {
            Ok(session) => self.wake(&session.id, config.prompt, run).await,
            Err(error) => Err(error),
        };
        let (outcome, reason) = match result {
            Ok(session) => self.wait_for_schedule(&session.id).await,
            Err(SessionError::UnattendedRefused(reason)) => (RunOutcome::Refused, Some(reason)),
            Err(_) => (RunOutcome::Failed, None),
        };
        let archive = if config.auto_archive || !matches!(outcome, RunOutcome::Submitted) {
            match self
                .archive_schedule(
                    &config.workspace_id,
                    &workspace.id,
                    &branch,
                    session_id.as_deref(),
                )
                .await
            {
                Ok(()) => "archived",
                Err(reason) => reason,
            }
        } else {
            "disabled"
        };
        (
            outcome,
            reason,
            Some(ScheduleResult {
                workspace_id: workspace.id,
                session_id,
                archive: archive.into(),
            }),
        )
    }

    async fn wait_for_schedule(&self, id: &str) -> (RunOutcome, Option<DenialReason>) {
        let Ok(entry) = self.lookup(id).await else {
            return (RunOutcome::Failed, None);
        };
        let mut events = self.notifications.subscribe();
        loop {
            let record = entry.record.lock().await;
            if record.active_turn.is_none() {
                if record.unattended.as_ref().is_some_and(|run| run.denied) {
                    return (
                        RunOutcome::Refused,
                        Some(DenialReason::InteractivePermissionRequired),
                    );
                }
                return (RunOutcome::Submitted, None);
            }
            drop(record);
            if matches!(
                events.recv().await,
                Err(tokio::sync::broadcast::error::RecvError::Closed)
            ) {
                return (RunOutcome::Failed, None);
            }
        }
    }

    async fn archive_schedule(
        &self,
        source: &str,
        id: &str,
        branch: &str,
        session: Option<&str>,
    ) -> Result<(), &'static str> {
        let _guard = self.workspaces.lifecycle.write().await;
        let sessions = self
            .list(SessionListParams {
                workspace_id: Some(id.into()),
                include_archived: false,
            })
            .await
            .map_err(|_| "Session lookup failed")?;
        if sessions.iter().any(|s| {
            Some(s.id.as_str()) != session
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
        if let Some(id) = session {
            self.archive(id)
                .await
                .map_err(|_| "Session archive failed")?;
        }
        // Shutdown can change the checkout or commit more work.
        check(true).await.map_err(|_| "archive failed")??;
        self.notifications.lists_changed();
        Ok(())
    }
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
