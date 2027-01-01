use super::adapter::HarnessRegistry;
use super::permissions::PendingPermissions;
use super::store::SessionDiskStore;
use super::{
    LoadState, MAX_CALLS, SessionEntry, SessionError, SessionManager, SessionRecord, config,
    gh_write, history,
};
use super::{progress, record_and_emit, set_state};
use crate::notify::Notifier;
use crate::paths::DaemonPaths;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tokio::sync::Mutex;
use zaino_protocol::{SessionEventEnvelope, SessionEventKind, SessionStateKind};

enum TurnTail {
    /// The log already ends with an idle, error or closed turn.
    Closed,
    /// A prompt or permission request has no end after it.
    Open,
    /// The turn ended or the log is empty, but its final state is not recorded.
    MissingIdle,
}

fn turn_tail(events: &[SessionEventEnvelope]) -> TurnTail {
    let mut open = false;
    let mut state = None;
    for envelope in events {
        match &envelope.event {
            SessionEventKind::PromptSubmitted { .. }
            | SessionEventKind::ChildResultSubmitted { .. }
            | SessionEventKind::PermissionRequested { .. } => open = true,
            SessionEventKind::TurnCompleted { .. } => open = false,
            SessionEventKind::StateChanged { state: next, .. } => {
                state = Some(*next);
                open = matches!(
                    next,
                    SessionStateKind::Running
                        | SessionStateKind::WaitingForReply
                        | SessionStateKind::NeedsYou
                );
            }
            _ => {}
        }
    }
    if open {
        TurnTail::Open
    } else if matches!(
        state,
        Some(SessionStateKind::Idle | SessionStateKind::Error)
    ) {
        TurnTail::Closed
    } else {
        TurnTail::MissingIdle
    }
}

pub(super) struct LoadedSessions {
    pub(super) sessions: BTreeMap<String, Arc<SessionEntry>>,
    max_seq_num: u64,
}

fn unpack_loaded_meta(
    loaded: Result<super::store::PersistedSessionMeta, super::store::DamagedSession>,
) -> (super::store::PersistedSessionMeta, Option<String>) {
    match loaded {
        Ok(meta) => (meta, None),
        Err(damaged) => {
            tracing::warn!(
                session_id = %damaged.id,
                path = %damaged.path.display(),
                error = %damaged.error,
                "cannot load Session metadata"
            );
            let detail = damaged.detail();
            (damaged.synthetic_meta(), Some(detail))
        }
    }
}

fn sweep_session_credential_links(
    store: &SessionDiskStore,
    paths: &DaemonPaths,
    id: &str,
    harness_id: &str,
) {
    if let Some(harness) = zaino_harness::Harness::from_id(harness_id)
        && let Err(error) = store
            .config_dir(id)
            .and_then(|root| config::sweep_credential_links(paths, harness, &root))
    {
        tracing::warn!(%error, session_id = %id, "failed to align Session login links");
    }
}

pub(super) fn load_persisted_sessions(
    store: &SessionDiskStore,
    paths: &DaemonPaths,
    harnesses: &HarnessRegistry,
    workspaces: &super::WorkspaceManager,
) -> std::io::Result<LoadedSessions> {
    let read_start = tokio::time::Instant::now();
    let loaded = store.load_all()?;
    let read_time = read_start.elapsed();
    let build_start = tokio::time::Instant::now();
    let count = loaded.len();
    let mut sessions = BTreeMap::new();
    let mut max_seq_num = 0_u64;

    for loaded in loaded {
        let (mut meta, damaged_detail) = unpack_loaded_meta(loaded);
        if meta.dto.project.is_none() {
            meta.dto.project = workspaces
                .project_name(&meta.dto.workspace_id)
                .map_err(std::io::Error::other)?;
        }
        if let Some(num) = meta
            .dto
            .id
            .strip_prefix("sess-")
            .and_then(|s| s.parse::<u64>().ok())
        {
            max_seq_num = max_seq_num.max(num);
        }
        let id = meta.dto.id.clone();
        if !meta.dto.archived {
            sweep_session_credential_links(store, paths, &id, &meta.dto.harness);
        }
        // A crash can leave the metadata of a running Session behind its log.
        let running = matches!(
            meta.dto.state,
            SessionStateKind::Running
                | SessionStateKind::WaitingForReply
                | SessionStateKind::NeedsYou
        );
        let harness = harnesses
            .resolve(&meta.dto.harness)
            .and_then(|adapter| adapter.config_harness());
        let mut record = SessionRecord {
            harness,
            authorization: None,
            login_mode: meta.login_mode,
            orchestration: meta.orchestration,
            parent_id: meta.parent_id,
            unattended: None,
            restore_mode: meta.restore_mode,
            pending_results: meta.pending_results,
            observed: meta.observed,
            dto: meta.dto,
            cwd: meta.cwd,
            agent_session_id: meta.agent_session_id,
            supports_load_session: meta.supports_load_session,
            effective_config: meta.effective_config,
            applied_policies: meta.applied_policies,
            history: damaged_detail
                .map_or_else(history::History::default, history::History::damaged_meta),
            writes: history::Writes::default(),
            queue: std::collections::VecDeque::new(),
            active_turn: None,
            pending_permissions: PendingPermissions::default(),
            acp: None,
            relay: None,
            config_options: HashMap::new(),
            selection_reports: HashMap::new(),
            gh_writes: gh_write::Tracker::default(),
            archiving: false,
            store: store.clone(),
        };
        if running {
            // No ACP subprocess runs yet.
            record.dto.state = SessionStateKind::Idle;
            let read = store.read_events(&id);
            // A failed read is on the record or in the log. The next one tries again.
            if let Ok(events) = record.apply_log(read) {
                record.recover_interrupted_turn(&events);
            }
        }
        super::selections::apply_mode_labels(&mut record);
        let entry = Arc::new(SessionEntry {
            attachments: Mutex::default(),
            calls: Arc::new(tokio::sync::Semaphore::new(MAX_CALLS)),
            cancel: tokio_util::sync::CancellationToken::new(),
            lifecycle: Mutex::new(()),
            record: Mutex::new(record),
        });
        sessions.insert(id, entry);
    }

    tracing::debug!(
        sessions = count,
        meta_read_ms = read_time.as_secs_f64() * 1000.0,
        build_ms = build_start.elapsed().as_secs_f64() * 1000.0,
        "loaded persisted Sessions"
    );
    Ok(LoadedSessions {
        sessions,
        max_seq_num,
    })
}

impl SessionManager {
    /// Loads persisted Session metadata on the blocking pool and publishes it.
    pub(crate) async fn load_persisted(&self) -> Result<(), std::io::Error> {
        let store = self.store.clone();
        let paths = self.paths.clone();
        let harnesses = Arc::clone(&self.harnesses);
        let workspaces = Arc::clone(&self.workspaces);
        let loaded = match tokio::task::spawn_blocking(move || {
            load_persisted_sessions(&store, &paths, &harnesses, &workspaces)
                .map(|sessions| (sessions, super::model_catalog::load(paths.data_dir())))
        })
        .await
        {
            Ok(result) => result,
            Err(error) => Err(std::io::Error::other(error)),
        };
        let (loaded, catalogs) = match loaded {
            Ok(loaded) => loaded,
            Err(error) => {
                self.load_state
                    .send_replace(LoadState::Failed(error.to_string()));
                return Err(error);
            }
        };
        *self.model_catalogs.lock().await = catalogs;
        *self.sessions.write().await = loaded.sessions;
        self.next_session_seq
            .store(loaded.max_seq_num + 1, Ordering::Relaxed);
        self.load_state.send_replace(LoadState::Ready);
        self.ticket_bindings_changed.notify_one();
        self.result_ready.notify_one();
        Ok(())
    }

    /// Accepts connections while the Session metadata loads. Requests that use
    /// Sessions wait for the load, so they never see an incomplete Session list.
    pub(super) async fn wait_loaded(&self) -> Result<(), SessionError> {
        let mut state = self.load_state.subscribe();
        let Ok(state) = state
            .wait_for(|state| !matches!(state, LoadState::Loading))
            .await
        else {
            return Err(SessionError::LoadFailed {
                detail: "Session load ended before it was ready".to_owned(),
            });
        };
        match &*state {
            LoadState::Ready => Ok(()),
            LoadState::Failed(detail) => Err(SessionError::LoadFailed {
                detail: detail.clone(),
            }),
            LoadState::Loading => Err(SessionError::LoadFailed {
                detail: "Session load is still running".to_owned(),
            }),
        }
    }
}

impl SessionRecord {
    /// Closes a turn that a Daemon crash left open so replay ends idle.
    fn recover_interrupted_turn(&mut self, events: &[SessionEventEnvelope]) {
        let notifier = Notifier::default();
        match turn_tail(events) {
            TurnTail::Closed => {}
            TurnTail::Open => {
                self.cancel_pending_permissions();
                let completed = SessionEventKind::TurnCompleted {
                    stop_reason: "cancelled".to_owned(),
                };
                let progress_changed = progress::reduce(&mut self.dto.progress, &completed);
                record_and_emit(self, &notifier, completed);
                if progress_changed {
                    let progress = self.dto.progress.clone().unwrap_or_default();
                    record_and_emit(
                        self,
                        &notifier,
                        SessionEventKind::ProgressChanged { progress },
                    );
                }
                set_state(
                    self,
                    &notifier,
                    SessionStateKind::Idle,
                    Some("turn_cancelled".to_owned()),
                    None,
                );
            }
            TurnTail::MissingIdle => set_state(
                self,
                &notifier,
                SessionStateKind::Idle,
                Some("recovered".to_owned()),
                None,
            ),
        }
    }
}
