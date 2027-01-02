use super::acp::{AcpClient, AcpError, SelectionKind};
use super::permissions::request_permission;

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
use zaino_protocol::upload::{PromptAttachment, timeline_text};
use zaino_protocol::{SessionDto, SessionEventKind, SessionPromptParams, SessionStateKind};

pub(super) struct QueuedPrompt {
    attachments: Vec<PromptAttachment>,
    text: String,
    paths: Vec<PromptResource>,
    prompt_id: Option<zaino_protocol::PromptId>,
}

pub(super) enum PromptSource {
    Client {
        attachments: Vec<PromptAttachment>,
        paths: Vec<PromptResource>,
        prompt_id: Option<zaino_protocol::PromptId>,
        queued: Option<Arc<QueuedPrompt>>,
    },
    Parent(Option<super::Run>),
    Wake(super::Run),
    /// Intentionally non-forwarding: limits how far untrusted child text travels
    /// up the session tree and prevents parent-child reply loops.
    Child {
        session_id: String,
        turn: u64,
        run: Option<super::Run>,
    },
}

impl PromptSource {
    pub(super) fn run(&self) -> Option<&super::Run> {
        match self {
            PromptSource::Wake(run) => Some(run),
            PromptSource::Parent(run) | PromptSource::Child { run, .. } => run.as_ref(),
            PromptSource::Client { .. } => None,
        }
    }

    fn prompt_id(&self) -> Option<&zaino_protocol::PromptId> {
        match self {
            Self::Client { prompt_id, .. } => prompt_id.as_ref(),
            Self::Child { .. } | Self::Parent(_) | Self::Wake(_) => None,
        }
    }

    fn attachments(&self) -> &[PromptAttachment] {
        match self {
            Self::Client { attachments, .. } => attachments,
            Self::Child { .. } | Self::Parent(_) | Self::Wake(_) => &[],
        }
    }
}

fn is_first_prompt(source: &PromptSource, record: &super::SessionRecord) -> bool {
    !matches!(source, PromptSource::Child { .. })
        && record.dto.progress.as_ref().is_none_or(|p| {
            if p.pinned {
                record.observed.is_none()
            } else {
                p.binding.is_none()
            }
        })
        && !record.history.prompted()
}

fn apply_prompt_binding(
    record: &mut super::SessionRecord,
    binding: Option<zaino_protocol::TicketBinding>,
) -> bool {
    let pinned = record.dto.progress.as_ref().is_some_and(|p| p.pinned);
    let changed = binding.is_some() && !pinned;
    if let Some(binding) = binding {
        if pinned {
            record.observed = Some(binding);
        } else {
            record.dto.progress.get_or_insert_default().binding = Some(binding);
        }
    }
    changed
}

fn prompt_submitted_event(
    source: PromptSource,
    text: &str,
    paths: &mut Vec<PromptResource>,
) -> SessionEventKind {
    match source {
        PromptSource::Child {
            session_id, turn, ..
        } => SessionEventKind::ChildResultSubmitted {
            session_id,
            turn,
            text: text.to_owned(),
        },
        PromptSource::Client {
            paths: selected,
            attachments,
            prompt_id,
            ..
        } => {
            *paths = selected;
            SessionEventKind::PromptSubmitted {
                text: timeline_text(text, &attachments),
                prompt_id,
            }
        }
        PromptSource::Parent(_) | PromptSource::Wake(_) => SessionEventKind::PromptSubmitted {
            text: text.to_owned(),
            prompt_id: None,
        },
    }
}

fn check_admission(dto: &SessionDto, session_id: &str) -> Result<(), SessionError> {
    if dto.archived {
        return Err(SessionError::Archived {
            id: session_id.to_owned(),
        });
    }
    if dto.read_only {
        return Err(SessionError::ReadOnly {
            id: session_id.to_owned(),
            reason: dto
                .read_only_reason
                .clone()
                .unwrap_or_else(|| "session is read-only".to_owned()),
        });
    }
    if matches!(
        dto.state,
        SessionStateKind::Running | SessionStateKind::WaitingForReply | SessionStateKind::NeedsYou
    ) {
        return Err(SessionError::Busy {
            id: session_id.to_owned(),
            state: dto.state,
        });
    }
    Ok(())
}

struct PromptCompletion {
    turn_id: u64,
    forward: bool,
}

impl PromptCompletion {
    async fn publish(
        self,
        result: Result<String, AcpError>,
        entry_bg: &SessionEntry,
        notifications: &crate::notify::Notifier,
        usage: &crate::usage::UsageManager,
        result_ready: &tokio::sync::Notify,
    ) {
        let Self { turn_id, forward } = self;
        let _lifecycle = entry_bg.lifecycle.lock().await;
        SessionManager::restore_mode(entry_bg, Some(turn_id), notifications).await;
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
                    let receipt = match &guard.unattended {
                        Some(context) => super::PendingResult::Unattended {
                            seq,
                            run: context.run.clone(),
                        },
                        None => super::PendingResult::Interactive(seq),
                    };
                    guard.pending_results.push_back(receipt);
                }
                let completed = SessionEventKind::TurnCompleted { stop_reason };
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
                    if let (Some(limit), Some(harness)) = (limit, guard.harness) {
                        let run = guard.limit_origin(notifications);
                        usage.turn_limit(harness, limit, run).await;
                    }
                    set_state(
                        &mut guard,
                        notifications,
                        SessionStateKind::Error,
                        Some("prompt_failed".to_owned()),
                        Some(message),
                    );
                }
            }
        }
        if let Some(turn) = guard.active_turn.take() {
            for request in turn.deferred_permissions {
                request_permission(&mut guard, notifications, request);
            }
        }
        result_ready.notify_one();
    }
}

fn check_queue(
    guard: &super::SessionRecord,
    source: &PromptSource,
    session_id: &str,
) -> Result<(), SessionError> {
    if let PromptSource::Client {
        queued: Some(item), ..
    } = source
    {
        if !guard
            .queue
            .front()
            .is_some_and(|head| Arc::ptr_eq(head, item))
        {
            return Err(SessionError::NoActiveTurn {
                id: session_id.to_owned(),
            });
        }
    } else if !guard.queue.is_empty() {
        return Err(SessionError::Busy {
            id: session_id.to_owned(),
            state: guard.dto.state,
        });
    }

    Ok(())
}
impl SessionManager {
    async fn steer(&self, prompt: SessionPromptParams) -> Result<SessionDto, SessionError> {
        let SessionPromptParams {
            session_id,
            text,
            paths,
            attachments,
            prompt_id,
            mode: _,
        } = prompt;
        let session_id = session_id.as_str();
        let entry = self.lookup(session_id).await?;
        let _lifecycle = entry.lifecycle.lock().await;
        let (acp, agent_id) = {
            let record = self.loaded(&entry).await?;
            if !record.dto.supports_steer {
                return Err(SessionError::SelectionNotAdvertised("steering capability"));
            }
            if prompt_id
                .as_ref()
                .is_some_and(|id| record.history.seen_prompt_id(id))
            {
                return Ok(record.dto.clone());
            }
            if !paths.is_empty()
                || record.unattended.is_some()
                || record.dto.archived
                || record
                    .active_turn
                    .as_ref()
                    .is_none_or(|turn| turn.cancel_requested)
            {
                return Err(SessionError::Acp(AcpError::InvalidResponse {
                    method: "_session/steering",
                    detail: "Steer requires a running turn and plain text".into(),
                }));
            }
            record
                .acp
                .clone()
                .zip(record.agent_session_id.clone())
                .ok_or_else(|| SessionError::NotRunning {
                    id: session_id.to_owned(),
                })?
        };
        let attachment = entry.verify_attachment(&attachments, false).await?;
        if attachments
            .iter()
            .any(|a| zaino_protocol::upload::image_type(&a.name).is_some())
        {
            return Err(SessionError::Acp(AcpError::InvalidResponse {
                method: "_session/steering",
                detail: "Steer does not support image attachments. Use Queue or Interrupt instead."
                    .into(),
            }));
        }
        acp.steer(&agent_id, &text, attachment.map(|file| file.text))
            .await?;
        let mut record = entry.record.lock().await;
        record_and_emit(
            &mut record,
            &self.notifications,
            SessionEventKind::PromptSubmitted {
                text: timeline_text(&text, &attachments),
                prompt_id,
            },
        );
        Ok(record.dto.clone())
    }

    /// Submits a prompt to the Session, resuming via ACP `session/load` if needed.
    pub(crate) async fn prompt(
        self: &Arc<Self>,
        prompt: SessionPromptParams,
        paths: Vec<PromptResource>,
    ) -> Result<SessionDto, SessionError> {
        if prompt.mode == zaino_protocol::PromptMode::Steer {
            return self.steer(prompt).await;
        }
        let SessionPromptParams {
            session_id,
            text,
            attachments,
            prompt_id,
            mode,
            paths: _,
        } = prompt;
        let session_id = session_id.as_str();
        if mode != zaino_protocol::PromptMode::Immediate {
            let entry = self.lookup(session_id).await?;
            entry.verify_attachment(&attachments, false).await?;
            let mut record = self.loaded(&entry).await?;
            if record.active_turn.is_some() || !record.queue.is_empty() {
                if let Some(id) = &prompt_id
                    && (record.history.seen_prompt_id(id)
                        || record
                            .queue
                            .iter()
                            .any(|item| item.prompt_id.as_ref() == Some(id)))
                {
                    return Ok(record.dto.clone());
                }
                if record.queue.len() >= 32 {
                    return Err(SessionError::Busy {
                        id: session_id.to_owned(),
                        state: record.dto.state,
                    });
                }
                let item = Arc::new(QueuedPrompt {
                    attachments,
                    text,
                    paths,
                    prompt_id,
                });
                if mode == zaino_protocol::PromptMode::Interrupt && record.active_turn.is_some() {
                    self.cancel_active(&entry, &mut record, session_id)?;
                    record.queue.push_front(item);
                } else {
                    record.queue.push_back(item);
                }
                return Ok(record.dto.clone());
            }
        }
        self.submit(
            session_id,
            text,
            PromptSource::Client {
                attachments,
                paths,
                prompt_id,
                queued: None,
            },
        )
        .await
    }

    fn record_prompt(
        &self,
        guard: &mut super::SessionRecord,
        source: PromptSource,
        text: &str,
        paths: &mut Vec<PromptResource>,
    ) -> Result<(), SessionError> {
        let first_prompt = is_first_prompt(&source, guard);
        let binding = if first_prompt {
            let remote = self.workspaces.github_remote(&guard.dto.workspace_id)?;
            progress::ticket_binding(
                text,
                remote.as_ref().map(|r| r.repository.as_str()),
                zaino_protocol::BindingSource::FirstPrompt,
            )
        } else {
            None
        };
        let changed = apply_prompt_binding(guard, binding);
        let event = prompt_submitted_event(source, text, paths);
        record_and_emit(guard, &self.notifications, event);
        if changed {
            self.ticket_bindings_changed.notify_one();
            let progress = guard.dto.progress.clone().unwrap_or_default();
            record_and_emit(
                guard,
                &self.notifications,
                SessionEventKind::ProgressChanged { progress },
            );
        }
        guard.queue.pop_front();

        Ok(())
    }

    pub(super) async fn submit(
        self: &Arc<Self>,
        session_id: &str,
        text: String,
        source: PromptSource,
    ) -> Result<SessionDto, SessionError> {
        self.submit_inner(session_id, text, source, None)
            .await
            .map(|(dto, _)| dto)
    }

    pub(super) async fn submit_inner(
        self: &Arc<Self>,
        session_id: &str,
        text: String,
        source: PromptSource,
        cancel: Option<Arc<tokio_util::sync::CancellationToken>>,
    ) -> Result<(SessionDto, Option<tokio::task::JoinHandle<bool>>), SessionError> {
        let entry = self.lookup(session_id).await?;
        let prompt_id = source.prompt_id();
        // A damaged log or a missing folder refuses the prompt before a Harness starts.
        // A repeated prompt ID returns the current Session without starting a Harness.
        let workspace_id = {
            let guard = self.loaded(&entry).await?;
            if let Some(id) = prompt_id
                && guard.history.seen_prompt_id(id)
            {
                return Ok((guard.dto.clone(), None));
            }
            guard.dto.workspace_id.clone()
        };
        self.require_folder(&workspace_id).await?;
        let forward = matches!(source, PromptSource::Parent(_));
        let run = source.run();
        let attachment = entry.verify_attachment(source.attachments(), true).await?;
        let mut paths = Vec::new();
        let mut retried = false;
        let (dto_snapshot, turn_id, acp, agent_session_id) = loop {
            let _lifecycle = entry.lifecycle.lock().await;
            let (acp, agent_session_id) = self.ensure_live_agent(session_id, &entry, run).await?;
            let mode = self
                .prepare_mode(&entry, &acp, &agent_session_id, run)
                .await?;
            #[cfg(any(test, feature = "test-support"))]
            if let Err(err) = wait_for_test_admission_gate(self.paths.data_dir()).await {
                tracing::warn!(?err, "Session admission test gate failed");
            }
            let mut guard = self.loaded(&entry).await?;
            if let Some(id) = prompt_id
                && guard.history.seen_prompt_id(id)
            {
                return Ok((guard.dto.clone(), None));
            }
            check_admission(&guard.dto, session_id)?;
            check_queue(&guard, &source, session_id)?;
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

            self.verify_prompt_mode(&mut guard, mode, run.is_some())?;
            self.record_prompt(&mut guard, source, &text, &mut paths)?;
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
        let manager = Arc::downgrade(self);
        let usage = self.usage.clone();
        let task = tokio::spawn(async move {
            let prompt = acp.prompt(&agent_session_id, &text, &paths, attachment);
            let (result, cancelled) =
                super::turns::await_prompt(prompt, cancel, &manager, &entry_bg, turn_id).await;

            PromptCompletion { turn_id, forward }
                .publish(result, &entry_bg, &notifications, &usage, &result_ready)
                .await;

            if let Some(manager) = manager.upgrade() {
                manager.drain_queue(entry_bg);
            }
            cancelled
        });

        Ok((dto_snapshot, Some(task)))
    }

    pub(super) fn fail_queued_prompt(&self, record: &mut super::SessionRecord) {
        if let Some(item) = record.queue.pop_front() {
            record_and_emit(
                record,
                &self.notifications,
                SessionEventKind::QueuedPromptFailed {
                    text: timeline_text(&item.text, &item.attachments),
                    prompt_id: item.prompt_id.clone(),
                },
            );
        }
    }

    pub(super) fn drain_queue(self: &Arc<Self>, entry: Arc<SessionEntry>) {
        let manager = self.clone();
        tokio::spawn(async move { manager.run_queue(entry).await });
    }

    async fn run_queue(self: &Arc<Self>, entry: Arc<SessionEntry>) {
        let manager = self;
        loop {
            let (id, item) = {
                let record = entry.record.lock().await;
                if record.active_turn.is_some() || record.dto.archived {
                    return;
                }
                let Some(item) = record.queue.front() else {
                    return;
                };
                (record.dto.id.clone(), item.clone())
            };
            let source = PromptSource::Client {
                attachments: item.attachments.clone(),
                paths: item.paths.clone(),
                prompt_id: item.prompt_id.clone(),
                queued: Some(item.clone()),
            };
            if manager.submit(&id, item.text.clone(), source).await.is_ok() {
                return;
            }
            let mut record = entry.record.lock().await;
            if record
                .queue
                .front()
                .is_some_and(|head| Arc::ptr_eq(head, &item))
            {
                self.fail_queued_prompt(&mut record);
            }
        }
    }

    async fn ensure_live_agent(
        self: &Arc<Self>,
        session_id: &str,
        entry: &Arc<SessionEntry>,
        run: Option<&super::Run>,
    ) -> Result<(Arc<AcpClient>, String), SessionError> {
        let (harness_id, cwd, agent_session_id, role, enabled) = {
            let mut guard = entry.record.lock().await;
            check_admission(&guard.dto, session_id)?;
            Self::admit_permissions(&mut guard, run)?;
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
            Err(err) => return Err(agent.abort_start(err.into()).await),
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
            Err(err) => return Err(agent.abort_start(err.into()).await),
        };
        let stored_selections = stored_selections(&*entry.record.lock().await);
        let restore_warnings = match acp
            .restore_selections(&agent_session_id, &stored_selections, &mut advertised)
            .await
        {
            Ok(warnings) => warnings,
            Err(err) => return Err(agent.abort_start(err.into()).await),
        };
        launch.keep_config();
        let in_rx = agent.in_rx;
        let catalog_changed;
        {
            let mut guard = entry.record.lock().await;
            guard.authorization = launch.authorization.take();
            guard.dto.supports_steer = acp.supports_steer(guard.harness);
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
            catalog_changed = self
                .apply_and_publish_advertisement(&mut guard, &advertised)
                .await;
            for warning in &restore_warnings {
                warn_session(&mut guard, &self.notifications, warning);
            }
            guard.save_meta("failed to save resumed session metadata");
            guard.announce(&self.notifications);
        }
        self.save_catalogs_if_changed(catalog_changed).await;

        self.spawn_incoming_pump(
            session_id.to_owned(),
            Arc::clone(entry),
            Arc::clone(&acp),
            in_rx,
        );
        // The tool-discovery wait reports a warning only. Keep a cold resume
        // (and a pending child result) off the two-second timeout.
        if let Some(discovery) = agent.discovery {
            spawn_missing_tools_warning(Arc::clone(entry), self.notifications.clone(), discovery);
        }
        Ok((acp, agent_session_id))
    }
}

fn stored_selections(guard: &super::SessionRecord) -> Vec<(SelectionKind, String)> {
    let mut stored = Vec::new();
    if let Some(selection) = &guard.dto.model {
        stored.push((SelectionKind::Model, selection.current_id.clone()));
    }
    // A pending restore must go through strict prompt admission, not best-effort resume.
    if guard.restore_mode.is_none()
        && let Some(selection) = &guard.dto.mode
    {
        stored.push((SelectionKind::Mode, selection.current_id.clone()));
    }
    stored
}

fn spawn_missing_tools_warning(
    entry: Arc<SessionEntry>,
    notifications: crate::notify::Notifier,
    discovery: discovery::Registration,
) {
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
