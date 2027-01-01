use super::acp::AcpError;
use super::permissions::PendingPermissions;
use super::selections::{apply_advertisement, emit_selections};
use super::{
    ChildSlotGuard, MAX_CALLS, SessionEntry, SessionError, SessionManager, SessionRecord,
    StartSignals, StartedAgent, discovery, gh_write, history, now_epoch_ms, progress,
    record_and_emit, warn_missing_tools,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tokio::sync::Mutex;
use zaino_protocol::{SessionCreateParams, SessionDto, SessionEventKind, SessionStateKind};

impl SessionManager {
    /// Creates a Session in a Workspace, spawns its ACP Harness subprocess, and completes handshake.
    pub(crate) async fn create(
        self: &Arc<Self>,
        params: SessionCreateParams,
        signals: StartSignals,
    ) -> Result<SessionDto, SessionError> {
        let _workspace_lifecycle = tokio::select! {
            () = signals.stop.cancelled() => return Err(SessionError::StartCancelled),
            guard = self.workspaces.lifecycle.read() => guard,
        };
        self.create_with_parent(params, None, None, None, &signals)
            .await
    }

    async fn select_lineup(
        &self,
        params: &mut SessionCreateParams,
    ) -> Result<Option<String>, SessionError> {
        let paths = self.paths.clone();
        let requested_role = params.role.clone();
        let env_role = self.env_role.clone();
        let selection = tokio::task::spawn_blocking(move || {
            crate::lineup::select(&paths, requested_role, env_role.as_deref())
        })
        .await
        .map_err(|error| SessionError::Config(error.into()))?
        .map_err(SessionError::Config)?;
        let lineup_id = selection.map(|selection| {
            params.harness = selection.assignment.harness;
            params.model = params.model.take().or(selection.assignment.model);
            params.role = Some(selection.role);
            selection.id
        });
        Ok(lineup_id)
    }

    async fn start_session(
        agent: &StartedAgent,
        launch: &super::PreparedLaunch,
        cwd: &std::path::Path,
        model: Option<&str>,
        signals: &StartSignals,
    ) -> Result<(bool, String, serde_json::Value, bool), SessionError> {
        let acp = &agent.acp;
        let stop = &signals.stop;
        let handshake = async {
            let supports_load_session = acp.initialize().await?;
            let (agent_session_id, advertised) = acp
                .new_session(
                    cwd,
                    &launch.metadata,
                    launch.system_prompt.as_deref(),
                    &launch.mcp_servers,
                    model,
                )
                .await?;
            let missing = discovery::missing(agent.discovery.as_ref()).await;
            Ok::<_, AcpError>((supports_load_session, agent_session_id, advertised, missing))
        };
        tokio::select! {
            biased;
            () = stop.cancelled() => Err(SessionError::StartCancelled),
            result = handshake => result.map_err(SessionError::from),
        }
    }

    async fn initialize_choices(&self, record: &mut SessionRecord, advertised: &serde_json::Value) {
        apply_advertisement(record, advertised);
        let changed = self.cache_advertisement(record).await;
        self.save_catalogs_if_changed(changed).await;
    }

    fn emit_created(&self, record: &mut SessionRecord, missing_tools: bool) {
        record_and_emit(
            record,
            &self.notifications,
            SessionEventKind::StateChanged {
                state: SessionStateKind::Idle,
                reason: Some("created".to_owned()),
                error: None,
            },
        );
        if let Some(progress) = record.dto.progress.clone() {
            record_and_emit(
                record,
                &self.notifications,
                SessionEventKind::ProgressChanged { progress },
            );
        }
        if missing_tools {
            warn_missing_tools(record, &self.notifications);
        }
        if record.dto.model.is_some() || record.dto.mode.is_some() {
            emit_selections(record, &self.notifications);
        }
    }

    pub(crate) async fn create_with_parent(
        self: &Arc<Self>,
        mut params: SessionCreateParams,
        parent_id: Option<String>,
        slot: Option<ChildSlotGuard>,
        run: Option<super::Run>,
        signals: &StartSignals,
    ) -> Result<SessionDto, SessionError> {
        let stop = &signals.stop;
        tokio::select! {
            () = stop.cancelled() => return Err(SessionError::StartCancelled),
            loaded = self.wait_loaded() => loaded?,
        }
        let workspace = self.workspaces.get(&params.workspace_id)?;
        self.require_folder(&workspace.id).await?;
        let project = self.workspaces.project_name(&workspace.id)?;
        let remote = self.workspaces.github_remote(&workspace.id)?;
        let binding = branch_binding(
            workspace.branch.as_deref(),
            remote.as_ref().map(|r| r.repository.as_str()),
        );
        let lineup_id = self.select_lineup(&mut params).await?;
        let adapter = self.harnesses.resolve(&params.harness).ok_or_else(|| {
            SessionError::UnknownHarness {
                harness: params.harness.clone(),
            }
        })?;

        if run.is_some() && parent_id.is_none() && adapter.unattended_mode().is_none() {
            return Err(SessionError::UnattendedRefused(
                zaino_protocol::DenialReason::UnsafeHarness,
            ));
        }
        self.check_child_permissions(parent_id.as_deref(), run.as_ref(), adapter.as_ref())
            .await?;
        let cwd = PathBuf::from(&workspace.path);
        let seq_num = self.next_session_seq.fetch_add(1, Ordering::Relaxed);
        let session_id = format!("sess-{seq_num}");
        let mut launch = self
            .prepare_launch(Arc::clone(&adapter), &cwd, &session_id, params.role, None)
            .await?;
        if stop.is_cancelled() {
            return Err(SessionError::StartCancelled);
        }
        let harness = adapter.config_harness();
        let agent = StartedAgent::start(&mut launch, &cwd, harness, &self.discovery).await?;
        let acp = Arc::clone(&agent.acp);

        let started =
            Self::start_session(&agent, &launch, &cwd, params.model.as_deref(), signals).await;
        let (supports_load_session, agent_session_id, advertised, missing) = match started {
            Ok(started) => started,
            Err(err) => {
                // The config directory goes when `launch` drops, after its users.
                return Err(agent.abort_start(err).await);
            }
        };

        let now = now_epoch_ms();
        let dto = SessionDto {
            branch: workspace.branch,
            project,
            supports_steer: acp.supports_steer(harness),
            progress: binding.map(|binding| zaino_protocol::SessionProgress {
                binding: Some(binding),
                ..zaino_protocol::SessionProgress::default()
            }),
            id: session_id.clone(),
            workspace_id: workspace.id,
            harness: adapter.id().to_owned(),
            lineup_id,
            role: launch.role.take(),
            title: params.title,
            model: None,
            mode: None,
            state: SessionStateKind::Idle,
            error: None,
            read_only: false,
            read_only_reason: None,
            archived: false,
            policy_rules_unenforced: launch.policy_rules_unenforced.take().unwrap_or(false),
            latest_seq: 0,
            created_at_ms: now,
            updated_at_ms: now,
        };

        let mut record = SessionRecord {
            harness,
            parent_id,
            unattended: run.map(super::Unattended::new),
            pending_results: std::collections::VecDeque::new(),
            login_mode: launch.login_mode,
            orchestration: launch.orchestration,
            authorization: launch.authorization.take(),
            dto: dto.clone(),
            cwd,
            agent_session_id: Some(agent_session_id),
            supports_load_session,
            effective_config: launch.effective_config.take(),
            applied_policies: launch.applied_policies.take().unwrap_or_default(),
            history: history::History::new_session(),
            writes: history::Writes::default(),
            queue: std::collections::VecDeque::new(),
            active_turn: None,
            pending_permissions: PendingPermissions::default(),
            acp: Some(Arc::clone(&acp)),
            relay: None,
            config_options: HashMap::new(),
            selection_reports: HashMap::new(),
            observed: None,
            gh_writes: gh_write::Tracker::default(),
            archiving: false,
            store: self.store.clone(),
        };
        self.initialize_choices(&mut record, &advertised).await;
        let tree = if record.parent_id.is_some() {
            Some(self.tree.lock().await)
        } else {
            None
        };
        let mut sessions = self.sessions.write().await;
        // The last point where a cancel leaves no Session.
        if stop.is_cancelled() {
            drop(sessions);
            drop(tree);
            agent.abort().await;
            return Err(SessionError::StartCancelled);
        }
        if let Some(pid) = record.parent_id.as_ref()
            && !parent_is_live(&sessions, pid).await
        {
            drop(sessions);
            drop(tree);
            agent.abort().await;
            return Err(SessionError::Archived { id: pid.clone() });
        }
        record.relay = agent.relay;
        let in_rx = agent.in_rx;
        signals.publishing.cancel();
        self.emit_created(&mut record, missing);
        let final_dto = record.dto.clone();

        let entry = Arc::new(SessionEntry {
            attachments: Mutex::default(),
            calls: Arc::new(tokio::sync::Semaphore::new(MAX_CALLS)),
            cancel: tokio_util::sync::CancellationToken::new(),
            record: Mutex::new(record),
            lifecycle: Mutex::new(()),
        });
        sessions.insert(session_id.clone(), Arc::clone(&entry));
        if let Some(mut guard) = slot {
            guard.release();
        }
        drop(sessions);
        drop(tree);

        if final_dto.progress.is_some() {
            self.ticket_bindings_changed.notify_one();
        }
        self.spawn_incoming_pump(session_id, entry, acp, in_rx);
        launch.keep_config();
        Ok(final_dto)
    }
}

fn branch_binding(
    branch: Option<&str>,
    repository: Option<&str>,
) -> Option<zaino_protocol::TicketBinding> {
    branch.and_then(|branch| {
        progress::ticket_binding(branch, repository, zaino_protocol::BindingSource::Branch)
    })
}

async fn parent_is_live(
    sessions: &std::collections::BTreeMap<String, Arc<SessionEntry>>,
    parent_id: &str,
) -> bool {
    let Some(parent_entry) = sessions.get(parent_id) else {
        return false;
    };
    let parent_record = parent_entry.record.lock().await;
    !parent_record.dto.archived && !parent_record.archiving
}
