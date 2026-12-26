use super::acp::{AcpClient, AcpError, SelectionKind};
use super::permissions::request_permission;

use super::selections::{apply_advertisement, emit_selections};
use super::{
    ActiveTurn, PromptResource, SessionEntry, SessionError, SessionManager, StartedAgent,
    discovery, progress, record_and_emit, set_state, warn_missing_tools, warn_session,
};
#[cfg(any(test, feature = "test-support"))]
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
#[cfg(any(test, feature = "test-support"))]
use std::time::Duration;
use zaino_protocol::{SessionDto, SessionEventKind, SessionStateKind};

pub(super) enum PromptSource {
    Client {
        paths: Vec<PromptResource>,
        prompt_id: Option<zaino_protocol::PromptId>,
    },
    Parent,
    /// Intentionally non-forwarding: limits how far untrusted child text travels
    /// up the session tree and prevents parent-child reply loops.
    Child {
        session_id: String,
        turn: u64,
    },
}

impl SessionManager {
    /// Submits a prompt to the Session, resuming via ACP `session/load` if needed.
    pub(crate) async fn prompt(
        self: &Arc<Self>,
        session_id: &str,
        text: String,
        paths: Vec<PromptResource>,
        prompt_id: Option<zaino_protocol::PromptId>,
    ) -> Result<SessionDto, SessionError> {
        self.submit(session_id, text, PromptSource::Client { paths, prompt_id })
            .await
    }

    pub(crate) async fn agent_prompt(
        self: &Arc<Self>,
        session_id: &str,
        text: String,
    ) -> Result<SessionDto, SessionError> {
        self.submit(session_id, text, PromptSource::Parent).await
    }

    pub(super) async fn submit(
        self: &Arc<Self>,
        session_id: &str,
        text: String,
        source: PromptSource,
    ) -> Result<SessionDto, SessionError> {
        let entry = self.lookup(session_id).await?;
        let prompt_id = match &source {
            PromptSource::Client { prompt_id, .. } => prompt_id.clone(),
            PromptSource::Parent | PromptSource::Child { .. } => None,
        };
        // A damaged log or a missing folder refuses the prompt before a Harness starts.
        // A repeated prompt ID returns the current Session without starting a Harness.
        let workspace_id = {
            let guard = self.loaded(&entry).await?;
            if let Some(id) = prompt_id.as_ref()
                && guard.history.seen_prompt_id(id)
            {
                return Ok(guard.dto.clone());
            }
            guard.dto.workspace_id.clone()
        };
        self.require_folder(&workspace_id).await?;
        let forward = matches!(source, PromptSource::Parent);
        let mut paths = Vec::new();
        let mut retried = false;
        let (dto_snapshot, turn_id, acp, agent_session_id) = loop {
            let (acp, agent_session_id) = self.ensure_live_agent(session_id, &entry).await?;
            #[cfg(any(test, feature = "test-support"))]
            if let Err(err) = wait_for_test_admission_gate(self.paths.data_dir()).await {
                tracing::warn!(?err, "Session admission test gate failed");
            }
            let mut guard = self.loaded(&entry).await?;
            if let Some(id) = prompt_id.as_ref()
                && guard.history.seen_prompt_id(id)
            {
                return Ok(guard.dto.clone());
            }
            if guard.dto.archived {
                return Err(SessionError::Archived {
                    id: session_id.to_owned(),
                });
            }
            if guard.dto.read_only {
                return Err(SessionError::ReadOnly {
                    id: session_id.to_owned(),
                    reason: guard
                        .dto
                        .read_only_reason
                        .clone()
                        .unwrap_or_else(|| "session is read-only".to_owned()),
                });
            }
            if matches!(
                guard.dto.state,
                SessionStateKind::Running
                    | SessionStateKind::WaitingForReply
                    | SessionStateKind::NeedsYou
            ) {
                return Err(SessionError::Busy {
                    id: session_id.to_owned(),
                    state: guard.dto.state,
                });
            }
            if !guard
                .acp
                .as_ref()
                .is_some_and(|live| Arc::ptr_eq(live, &acp))
            {
                // The checked Harness stopped before this lock. Never record a
                // prompt that no live client can carry; restart it once.
                drop(guard);
                if retried {
                    return Err(SessionError::NotRunning {
                        id: session_id.to_owned(),
                    });
                }
                retried = true;
                continue;
            }

            let first_prompt = !matches!(source, PromptSource::Child { .. })
                && guard.dto.progress.as_ref().is_none_or(|p| {
                    if p.pinned {
                        guard.observed.is_none()
                    } else {
                        p.binding.is_none()
                    }
                })
                && !guard.history.prompted();
            let binding = if first_prompt {
                let remote = self.workspaces.github_remote(&guard.dto.workspace_id)?;
                progress::ticket_binding(
                    &text,
                    remote.as_ref().map(|r| r.repository.as_str()),
                    zaino_protocol::BindingSource::FirstPrompt,
                )
            } else {
                None
            };
            let pinned = guard.dto.progress.as_ref().is_some_and(|p| p.pinned);
            let changed = binding.is_some() && !pinned;
            if let Some(binding) = binding {
                if pinned {
                    guard.observed = Some(binding);
                } else {
                    guard.dto.progress.get_or_insert_default().binding = Some(binding);
                }
            }
            record_and_emit(
                &mut guard,
                &self.notifications,
                match source {
                    PromptSource::Child { session_id, turn } => {
                        SessionEventKind::ChildResultSubmitted {
                            session_id,
                            turn,
                            text: text.clone(),
                        }
                    }
                    PromptSource::Client {
                        paths: selected,
                        prompt_id,
                    } => {
                        paths = selected;
                        SessionEventKind::PromptSubmitted {
                            text: text.clone(),
                            prompt_id,
                        }
                    }
                    PromptSource::Parent => SessionEventKind::PromptSubmitted {
                        text: text.clone(),
                        prompt_id: None,
                    },
                },
            );
            if changed {
                self.ticket_bindings_changed.notify_one();
                let progress = guard.dto.progress.clone().unwrap_or_default();
                record_and_emit(
                    &mut guard,
                    &self.notifications,
                    SessionEventKind::ProgressChanged { progress },
                );
            }
            let turn_id = self.next_turn_seq.fetch_add(1, Ordering::Relaxed);
            guard.active_turn = Some(ActiveTurn {
                id: turn_id,
                _usage_demand: Some(self.usage.demand()),
                ..ActiveTurn::default()
            });
            set_state(
                &mut guard,
                &self.notifications,
                SessionStateKind::WaitingForReply,
                Some("prompt_submitted".to_owned()),
                None,
            );
            break (guard.dto.clone(), turn_id, acp, agent_session_id);
        };

        let notifications = self.notifications.clone();
        let result_ready = self.result_ready.clone();
        let entry_bg = Arc::clone(&entry);
        let usage = self.usage.clone();
        tokio::spawn(async move {
            let result = acp.prompt(&agent_session_id, &text, &paths).await;
            let mut guard = entry_bg.record.lock().await;
            if guard.dto.archived
                || guard.dto.state == SessionStateKind::Error
                || guard
                    .active_turn
                    .as_ref()
                    .is_none_or(|turn| turn.id != turn_id)
            {
                return;
            }
            match result {
                Ok(stop_reason) => {
                    if forward && stop_reason != "cancelled" {
                        let seq = guard.dto.latest_seq + 1;
                        guard.pending_results.push_back(seq);
                    }
                    let completed = SessionEventKind::TurnCompleted { stop_reason };
                    let progress_changed = progress::reduce(&mut guard.dto.progress, &completed);
                    record_and_emit(&mut guard, &notifications, completed);
                    if progress_changed {
                        let progress = guard.dto.progress.clone().unwrap_or_default();
                        record_and_emit(
                            &mut guard,
                            &notifications,
                            SessionEventKind::ProgressChanged { progress },
                        );
                    }
                    set_state(
                        &mut guard,
                        &notifications,
                        SessionStateKind::Idle,
                        Some("turn_completed".to_owned()),
                        None,
                    );
                }
                Err(AcpError::Closed { .. }) => {
                    // Process exit / stdout EOF is reported by `AcpIncoming::Exited` with the ExitStatus.
                }
                Err(err) => {
                    if guard.dto.state != SessionStateKind::Error {
                        let message = err.to_string();
                        let limit = match err {
                            AcpError::Rpc { limit, .. } => limit.map(|value| *value),
                            AcpError::Turn(notice) => match *notice {
                                zaino_harness::TurnFailure::Limited(limit) => Some(limit),
                                zaino_harness::TurnFailure::Executor => None,
                            },
                            _ => None,
                        };
                        if let Some(limit) = limit
                            && let Some(harness) = guard.harness
                        {
                            usage.observe_limit(harness, limit).await;
                        }
                        set_state(
                            &mut guard,
                            &notifications,
                            SessionStateKind::Error,
                            Some("prompt_failed".to_owned()),
                            Some(message),
                        );
                    }
                }
            }
            if let Some(turn) = guard.active_turn.take() {
                for request in turn.deferred_permissions {
                    request_permission(&mut guard, &notifications, request);
                }
            }
            result_ready.notify_one();
        });

        Ok(dto_snapshot)
    }

    async fn ensure_live_agent(
        self: &Arc<Self>,
        session_id: &str,
        entry: &Arc<SessionEntry>,
    ) -> Result<(Arc<AcpClient>, String), SessionError> {
        let _lifecycle = entry.lifecycle.lock().await;
        let (harness_id, cwd, agent_session_id, role, enabled) = {
            let guard = entry.record.lock().await;
            if guard.dto.archived {
                return Err(SessionError::Archived {
                    id: session_id.to_owned(),
                });
            }
            if guard.dto.read_only {
                return Err(SessionError::ReadOnly {
                    id: session_id.to_owned(),
                    reason: guard
                        .dto
                        .read_only_reason
                        .clone()
                        .unwrap_or_else(|| "session is read-only".to_owned()),
                });
            }
            if matches!(
                guard.dto.state,
                SessionStateKind::Running
                    | SessionStateKind::WaitingForReply
                    | SessionStateKind::NeedsYou
            ) {
                return Err(SessionError::Busy {
                    id: session_id.to_owned(),
                    state: guard.dto.state,
                });
            }

            let Some(agent_session_id) = guard.agent_session_id.clone() else {
                return Err(SessionError::ReadOnly {
                    id: session_id.to_owned(),
                    reason: "missing agent session ID".to_owned(),
                });
            };

            if let Some(acp) = guard.acp.clone() {
                return Ok((acp, agent_session_id));
            }

            (
                guard.dto.harness.clone(),
                guard.cwd.clone(),
                agent_session_id,
                guard.dto.role.clone(),
                (guard.orchestration, guard.login_mode),
            )
        };

        let adapter =
            self.harnesses
                .resolve(&harness_id)
                .ok_or_else(|| SessionError::UnknownHarness {
                    harness: harness_id.clone(),
                })?;
        let harness = adapter.config_harness();
        let mut launch = self
            .prepare_launch(adapter, &cwd, session_id, role, Some(enabled))
            .await?;
        let agent = StartedAgent::start(&mut launch, &cwd, harness, &self.discovery).await?;
        let acp = Arc::clone(&agent.acp);

        let supports_load_session = match acp.initialize().await {
            Ok(supports) => supports,
            Err(err) => {
                agent.abort().await;
                return Err(err.into());
            }
        };

        if !supports_load_session {
            agent.abort().await;
            let reason = "agent does not support session/load".to_owned();
            let mut guard = entry.record.lock().await;
            guard.dto.read_only = true;
            guard.dto.read_only_reason = Some(reason.clone());
            guard.supports_load_session = false;
            guard.save_meta("failed to save read-only session metadata");
            guard.announce(&self.notifications);
            return Err(SessionError::ReadOnly {
                id: session_id.to_owned(),
                reason,
            });
        }

        let mut advertised = match acp
            .load_session(
                &agent_session_id,
                &cwd,
                &launch.metadata,
                launch.system_prompt.as_deref(),
                &launch.mcp_servers,
            )
            .await
        {
            Ok(advertised) => advertised,
            Err(err) => {
                agent.abort().await;
                return Err(err.into());
            }
        };
        let stored_selections = {
            let guard = entry.record.lock().await;
            let mut stored = Vec::new();
            if let Some(selection) = &guard.dto.model {
                stored.push((SelectionKind::Model, selection.current_id.clone()));
            }
            if let Some(selection) = &guard.dto.mode {
                stored.push((SelectionKind::Mode, selection.current_id.clone()));
            }
            stored
        };
        let restore_warnings = match acp
            .restore_selections(&agent_session_id, &stored_selections, &mut advertised)
            .await
        {
            Ok(warnings) => warnings,
            Err(err) => {
                agent.abort().await;
                return Err(err.into());
            }
        };
        launch.keep_config();
        let in_rx = agent.in_rx;
        {
            let mut guard = entry.record.lock().await;
            guard.authorization = launch.authorization.take();
            guard.acp = Some(Arc::clone(&acp));
            guard.relay = agent.relay;
            guard.supports_load_session = true;
            guard.archiving = false;
            guard.dto.error = None;
            if let Some(applied_policies) = launch.applied_policies.take() {
                guard.applied_policies = applied_policies;
                guard.effective_config = launch.effective_config.take();
                if let Some(unenforced) = launch.policy_rules_unenforced.take() {
                    guard.dto.policy_rules_unenforced = unenforced;
                }
            }
            if apply_advertisement(&mut guard, &advertised) {
                emit_selections(&mut guard, &self.notifications);
            }
            for warning in &restore_warnings {
                warn_session(&mut guard, &self.notifications, warning);
            }
            guard.save_meta("failed to save resumed session metadata");
            guard.announce(&self.notifications);
        }

        self.spawn_incoming_pump(
            session_id.to_owned(),
            Arc::clone(entry),
            Arc::clone(&acp),
            in_rx,
        );
        // The tool-discovery wait reports a warning only. Keep a cold resume
        // (and a pending child result) off the two-second timeout.
        if let Some(discovery) = agent.discovery {
            let notifications = self.notifications.clone();
            let entry = Arc::clone(entry);
            tokio::spawn(async move {
                if !discovery::missing(Some(&discovery)).await {
                    return;
                }
                let mut guard = entry.record.lock().await;
                if guard.dto.archived || guard.archiving {
                    return;
                }
                warn_missing_tools(&mut guard, &notifications);
            });
        }
        Ok((acp, agent_session_id))
    }
}

/// Pauses prompt admission between the live-agent check and the record lock
/// until the test writes the release file.
///
/// A test marks its data directory with `session-admission-gate`; other
/// directories do not wait.
#[cfg(any(test, feature = "test-support"))]
async fn wait_for_test_admission_gate(data_dir: &Path) -> std::io::Result<()> {
    let gate = data_dir.join("session-admission-gate");
    match std::fs::symlink_metadata(&gate) {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    }
    std::fs::write(data_dir.join("session-admission-entered"), b"")?;
    let release = data_dir.join("session-admission-release");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        match std::fs::symlink_metadata(&release) {
            Ok(_) => return Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}
