//! Generic ACP Session lifecycle, state machine, and event streaming.

pub(crate) mod acp;
pub(crate) mod adapter;
mod config;
mod creation;
mod credential_relay;
mod discovery;
pub(crate) mod gh_write;
pub(crate) mod github;
mod history;
pub(crate) mod images;
mod load;
mod model_catalog;
mod orchestration;
mod permissions;
pub(crate) mod program;
mod progress;
mod prompts;
mod schedule;
mod selections;
pub(crate) mod store;
#[cfg(test)]
mod tests;
pub(crate) mod ticket_cache;
mod turns;
mod unattended;
pub(crate) use unattended::Run;
use unattended::{PendingResult, Unattended};
pub(crate) mod upload;
mod wire;

use crate::notify::Notifier;
use crate::paths::DaemonPaths;
use crate::workspace::{WorkspaceError, WorkspaceManager};
use acp::{AcpClient, AcpError, AcpIncoming, SelectionKind};
use adapter::{HarnessRegistry, SessionHarnessAdapter};
use config::PreparedLaunch;
use credential_relay::{CredentialRelay, RELAY_RETRY};
use permissions::{PendingPermissions, PermissionRequest};
use selections::clear_live_selections;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::{SystemTime, UNIX_EPOCH};
use store::{PersistedSessionMeta, SessionDiskStore};
use thiserror::Error;
use tokio::sync::{Mutex, RwLock, mpsc, watch};
use wire::wire_session_event_notification;
pub(crate) use wire::{SESSION_WIRE_BUDGET, bound_session_for_wire, bound_sessions_for_wire};
use zaino_protocol::{
    AttentionKind, JsonRpcNotification, NOTIFY_SESSION_ATTENTION, PermissionDecision,
    SessionAttention, SessionDto, SessionEventEnvelope, SessionEventKind, SessionListParams,
    SessionStateKind,
};

/// Errors produced by Session lifecycle operations.
#[derive(Debug, Error)]
pub(crate) enum SessionError {
    #[error("Invalid attachment. Attach one file uploaded to this Session again.")]
    InvalidAttachment,
    #[error("The uploaded image changed or is unavailable. Attach the image again.")]
    ImageUnavailable,
    /// The Client cancelled the start or disconnected.
    #[error("Session start cancelled")]
    StartCancelled,
    /// The start did not finish within the Daemon limit.
    #[error("Session start timed out")]
    StartTimeout,
    /// Workspace lookup failed.
    #[error("{0}")]
    Workspace(#[from] WorkspaceError),
    /// Unattended execution cannot safely proceed.
    #[error("unattended approval refused")]
    UnattendedRefused(zaino_protocol::DenialReason),
    /// Requested Harness is not registered.
    #[error("unknown harness `{harness}`")]
    UnknownHarness {
        /// Requested Harness identifier.
        harness: String,
    },
    /// Session identifier was not found.
    #[error("session `{id}` not found")]
    NotFound {
        /// Requested Session ID.
        id: String,
    },
    /// Session is archived and cannot accept operations.
    #[error("session `{id}` is archived")]
    Archived {
        /// Session ID.
        id: String,
    },
    /// Session is read-only and cannot accept prompts.
    #[error("session `{id}` is read-only: {reason}")]
    ReadOnly {
        /// Session ID.
        id: String,
        /// Reason the Session is read-only.
        reason: String,
    },
    /// The event log cannot be read, so nothing can be added to it.
    #[error("session `{id}`: {detail}")]
    DamagedHistory {
        /// Session ID.
        id: String,
        /// What is wrong with the log.
        detail: String,
    },
    /// The event log could not be read this time. A later try can succeed.
    #[error("session `{id}`: cannot read the history: {source}")]
    UnreadableHistory {
        /// Session ID.
        id: String,
        /// Why the read failed.
        source: std::io::Error,
    },
    /// Session is busy with another turn.
    #[error("session `{id}` is busy ({state:?})")]
    Busy {
        /// Session ID.
        id: String,
        /// Current state.
        state: SessionStateKind,
    },
    /// No active turn to cancel.
    #[error("session `{id}` has no active turn to cancel")]
    NoActiveTurn {
        /// Session ID.
        id: String,
    },
    /// Requested permission ID was not found or already resolved.
    #[error("permission request `{request_id}` is not pending on session `{session_id}`")]
    PermissionNotFound {
        /// Session ID.
        session_id: String,
        /// Permission request ID.
        request_id: String,
    },
    /// No matching permission option was available.
    #[error("no matching permission option for decision {decision:?}")]
    NoMatchingPermissionOption {
        /// Requested decision.
        decision: PermissionDecision,
    },
    /// A model or mode can only be changed through a live ACP connection.
    #[error("session `{id}` has no running Harness")]
    NotRunning { id: String },
    /// The live Harness did not advertise a switch or the requested choice.
    #[error("Harness did not advertise the requested {0}")]
    SelectionNotAdvertised(&'static str),
    /// The Harness kept a different value than the requested selection.
    #[error("Harness reported {kind} `{reported}` for requested `{requested}`")]
    SelectionMismatch {
        kind: &'static str,
        requested: String,
        reported: String,
    },
    /// Underlying ACP transport error.
    #[error("{0}")]
    Acp(#[from] AcpError),
    /// The agent closed the startup connection and left diagnostics.
    #[error("{source}{stderr}")]
    StartupExit { source: AcpError, stderr: String },
    /// Session configuration could not be prepared or removed.
    #[error("Session config: {0}")]
    Config(#[source] anyhow::Error),
    /// Persisted Session metadata could not be loaded.
    #[error("Session list is not available: {detail}")]
    LoadFailed {
        /// What prevented the load.
        detail: String,
    },
}

#[derive(Default)]
struct ActiveTurn {
    id: u64,
    cancel_requested: bool,
    deferred_permissions: Vec<PermissionRequest>,
    /// Keeps Usage limits fresh while the turn runs.
    _usage_demand: Option<crate::usage::UsageDemand>,
}

impl ActiveTurn {
    fn cancel_deferred_permissions(&mut self) {
        for request in self.deferred_permissions.drain(..) {
            if let Err(err) = request.cancel() {
                tracing::debug!(?err, "failed to cancel deferred permission");
            }
        }
    }

    /// Returns true only for the first cancel of this turn, which starts the grace timer.
    fn request_cancel(&mut self) -> bool {
        if self.cancel_requested {
            return false;
        }
        self.cancel_requested = true;
        true
    }
}

struct SessionRecord {
    harness: Option<zaino_harness::Harness>,
    authorization: Option<String>,
    login_mode: zaino_harness::LoginMode,
    orchestration: bool,
    parent_id: Option<String>,
    pending_results: std::collections::VecDeque<PendingResult>,
    unattended: Option<Unattended>,
    dto: SessionDto,
    cwd: PathBuf,
    agent_session_id: Option<String>,
    supports_load_session: bool,
    effective_config: Option<zaino_protocol::SessionEffectiveConfig>,
    applied_policies: Vec<String>,
    history: history::History,
    writes: history::Writes,
    queue: std::collections::VecDeque<Arc<prompts::QueuedPrompt>>,
    active_turn: Option<ActiveTurn>,
    pending_permissions: PendingPermissions,
    acp: Option<Arc<AcpClient>>,
    /// Relays shared login links while `acp` runs.
    relay: Option<CredentialRelay>,
    config_options: HashMap<SelectionKind, String>,
    selection_reports: HashMap<SelectionKind, u64>,
    // While pinned, keep the latest signal for unpin.
    observed: Option<zaino_protocol::TicketBinding>,
    gh_writes: gh_write::Tracker,
    archiving: bool,
    store: SessionDiskStore,
}

impl SessionRecord {
    /// Answers every open permission request with `cancelled`.
    fn cancel_open_permissions(&mut self) {
        self.cancel_pending_permissions();
        if let Some(turn) = &mut self.active_turn {
            turn.cancel_deferred_permissions();
        }
    }

    /// Answers pending permission requests with `cancelled` before a turn boundary.
    fn cancel_pending_permissions(&mut self) {
        self.pending_permissions.cancel_all();
    }

    fn metadata(&self) -> PersistedSessionMeta {
        let mut dto = self.dto.clone();
        // Keep the binding in metadata. The event log supplies the Step on recovery.
        dto.progress = dto.progress.filter(|p| p.binding.is_some() || p.pinned);
        if let Some(progress) = &mut dto.progress {
            progress.step = None;
            progress.github = zaino_protocol::TicketSnapshot::default();
        }
        PersistedSessionMeta {
            observed: self.observed.clone(),
            dto,
            effective_config: self.effective_config.clone(),
            pending_results: self.pending_results.clone(),
            cwd: self.cwd.clone(),
            agent_session_id: self.agent_session_id.clone(),
            parent_id: self.parent_id.clone(),
            login_mode: self.login_mode,
            orchestration: self.orchestration,
            supports_load_session: self.supports_load_session,
            applied_policies: self.applied_policies.clone(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct PromptResource {
    pub(crate) selected: zaino_protocol::PromptPath,
    pub(crate) uri: reqwest::Url,
}

pub(crate) const MAX_CALLS: usize = 2;

pub(crate) struct SessionEntry {
    attachments: Mutex<Option<upload::Attachments>>,
    calls: Arc<tokio::sync::Semaphore>,
    cancel: tokio_util::sync::CancellationToken,
    record: Mutex<SessionRecord>,
    lifecycle: Mutex<()>,
}

pub(crate) struct ChildSlotGuard {
    sessions: Arc<SessionManager>,
    id: u64,
    released: bool,
}

impl ChildSlotGuard {
    fn release(&mut self) {
        if !self.released {
            self.released = true;
            self.sessions.release_child_slot(self.id);
        }
    }
}

impl Drop for ChildSlotGuard {
    fn drop(&mut self) {
        self.release();
    }
}

/// How the caller of a start follows and stops it.
#[derive(Default)]
pub(crate) struct StartSignals {
    /// Cancelled to stop a Session that is not published yet.
    pub(crate) stop: tokio_util::sync::CancellationToken,
    /// Cancelled just before the first event of the Session goes out.
    pub(crate) publishing: tokio_util::sync::CancellationToken,
}

/// Progress of the one-time load of persisted Session metadata.
#[derive(Clone, Debug)]
enum LoadState {
    Loading,
    Ready,
    Failed(String),
}

/// Manages active and persisted Sessions across Workspaces.
pub(crate) struct SessionManager {
    catalog_writer: Arc<Mutex<()>>,
    model_catalogs: Arc<Mutex<model_catalog::Catalogs>>,
    // Acquire after Workspace lifecycle and before any Session lifecycle.
    pub(crate) tree: Mutex<()>,
    pub(crate) discovery: discovery::Registry,
    reserved_children: std::sync::Mutex<HashMap<u64, String>>,
    next_reservation_seq: AtomicU64,
    endpoint: std::net::SocketAddr,
    sessions: RwLock<BTreeMap<String, Arc<SessionEntry>>>,
    github_enabled: tokio::sync::watch::Sender<bool>,
    ticket_requests: Mutex<ticket_cache::Requests>,
    ticket_bindings_changed: tokio::sync::Notify,
    pub(crate) denials: std::sync::OnceLock<
        tokio::sync::mpsc::UnboundedSender<(Run, zaino_protocol::DenialReason)>,
    >,
    result_ready: Arc<tokio::sync::Notify>,
    next_session_seq: AtomicU64,
    perm_epoch: String,
    next_perm_seq: AtomicU64,
    next_turn_seq: AtomicU64,
    load_state: watch::Sender<LoadState>,
    notifications: Notifier,
    harnesses: Arc<HarnessRegistry>,
    workspaces: Arc<WorkspaceManager>,
    usage: Arc<crate::usage::UsageManager>,
    store: SessionDiskStore,
    paths: DaemonPaths,
    env_role: Option<String>,
}

impl SessionManager {
    /// Creates an empty [`SessionManager`]. Call [`Self::load_persisted`] to load persisted Sessions.
    pub(crate) fn new(
        endpoint: std::net::SocketAddr,
        paths: DaemonPaths,
        env_role: Option<String>,
        notifications: Notifier,
        harnesses: Arc<HarnessRegistry>,
        workspaces: Arc<WorkspaceManager>,
        usage: Arc<crate::usage::UsageManager>,
    ) -> Result<Self, std::io::Error> {
        use base64::Engine as _;
        let mut epoch_bytes = [0u8; 16];
        getrandom::fill(&mut epoch_bytes).map_err(std::io::Error::other)?;
        let perm_epoch = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(epoch_bytes);
        Ok(Self {
            endpoint,
            catalog_writer: Arc::default(),
            model_catalogs: Arc::default(),
            sessions: RwLock::new(BTreeMap::new()),
            tree: Mutex::new(()),
            discovery: discovery::Registry::default(),
            reserved_children: std::sync::Mutex::new(HashMap::new()),
            next_reservation_seq: AtomicU64::new(1),
            github_enabled: tokio::sync::watch::Sender::new(
                crate::identity::load_preferences(&paths)
                    .map_err(std::io::Error::other)?
                    .show_github_tickets
                    .unwrap_or(true),
            ),
            ticket_requests: Mutex::default(),
            ticket_bindings_changed: tokio::sync::Notify::new(),
            denials: std::sync::OnceLock::new(),
            result_ready: Arc::default(),
            next_session_seq: AtomicU64::new(1),
            perm_epoch,
            next_perm_seq: AtomicU64::new(1),
            next_turn_seq: AtomicU64::new(1),
            load_state: watch::channel(LoadState::Loading).0,
            notifications,
            harnesses,
            workspaces,
            usage,
            store: SessionDiskStore::new(paths.data_dir()),
            paths,
            env_role,
        })
    }

    pub(crate) fn check_lineup_login(&self, id: &str) -> anyhow::Result<()> {
        self.harnesses
            .resolve(id)
            .ok_or_else(|| anyhow::anyhow!("unknown Harness"))?
            .check_login(&self.paths)
    }

    async fn prepare_launch(
        &self,
        adapter: Arc<dyn SessionHarnessAdapter>,
        cwd: &Path,
        session_id: &str,
        role: Option<String>,
        resume: Option<(bool, zaino_harness::LoginMode)>,
    ) -> Result<PreparedLaunch, SessionError> {
        let endpoint = self.endpoint;
        let paths = self.paths.clone();
        let cwd = cwd.to_owned();
        let root = self
            .store
            .config_dir(session_id)
            .map_err(|error| SessionError::Config(error.into()))?;
        let env_role = self.env_role.clone();
        tokio::task::spawn_blocking(move || {
            config::prepare(
                adapter.as_ref(),
                &paths,
                &cwd,
                &root,
                role,
                env_role.as_deref(),
                (resume, endpoint),
            )
        })
        .await
        .map_err(|error| SessionError::Config(error.into()))?
        .map_err(SessionError::Config)
    }

    /// Lists Sessions filtered by optional `workspace_id` and `include_archived`.
    pub(crate) async fn list(
        &self,
        params: SessionListParams,
    ) -> Result<Vec<SessionDto>, SessionError> {
        self.wait_loaded().await?;
        let entries: Vec<Arc<SessionEntry>> =
            self.sessions.read().await.values().cloned().collect();
        let mut out = Vec::new();
        for entry in entries {
            let guard = self.listed(&entry).await;
            if !params.include_archived && guard.dto.archived {
                continue;
            }
            if let Some(ref ws_id) = params.workspace_id
                && &guard.dto.workspace_id != ws_id
            {
                continue;
            }
            out.push(guard.presented());
        }
        out.sort_by(|a, b| compare_session_ids(&a.id, &b.id));
        Ok(out)
    }

    pub(crate) async fn get(&self, session_id: &str) -> Result<SessionDto, SessionError> {
        let entry = self.lookup(session_id).await?;
        Ok(self.listed(&entry).await.presented())
    }

    /// Refuses work in a Workspace whose folder is gone or holds another repository.
    async fn require_folder(&self, workspace_id: &str) -> Result<(), SessionError> {
        let workspaces = Arc::clone(&self.workspaces);
        let programs = self.paths.programs().clone();
        let id = workspace_id.to_owned();
        tokio::task::spawn_blocking(move || workspaces.check_folder(&programs, &id))
            .await
            .map_err(|error| SessionError::Config(error.into()))??;
        Ok(())
    }

    /// Archives a Session and kills + reaps its agent subprocess.
    pub(crate) async fn archive(&self, session_id: &str) -> Result<SessionDto, SessionError> {
        self.wait_loaded().await?;
        let _tree = self.tree.lock().await;
        let entries: Vec<_> = self.sessions.read().await.values().cloned().collect();
        let mut children = HashMap::<String, Vec<String>>::new();
        for entry in entries {
            let record = entry.record.lock().await;
            if !record.dto.archived
                && let Some(parent) = &record.parent_id
            {
                children
                    .entry(parent.clone())
                    .or_default()
                    .push(record.dto.id.clone());
            }
        }
        let mut tree = vec![session_id.to_owned()];
        let mut index = 0;
        while index < tree.len() {
            if let Some(ids) = children.remove(&tree[index]) {
                tree.extend(ids);
            }
            index += 1;
        }
        // Stop descendants first. A cleanup error must not leave siblings live.
        let mut failure = None;
        for id in tree.iter().skip(1).rev() {
            if let Err(error) = self.archive_one(id).await {
                failure = Some(error);
            }
        }
        let dto = self.archive_one(session_id).await?;
        failure.map_or(Ok(dto), Err)
    }

    async fn archive_one(&self, session_id: &str) -> Result<SessionDto, SessionError> {
        let entry = self.lookup(session_id).await?;
        // The archive appends an event, so the log must be readable or damaged.
        match self.loaded(&entry).await {
            Ok(_) | Err(SessionError::DamagedHistory { .. }) => {}
            Err(error) => return Err(error),
        }
        entry.cancel.cancel();
        let _lifecycle = entry.lifecycle.lock().await;
        let config_dir = self
            .store
            .config_dir(session_id)
            .map_err(|error| SessionError::Config(error.into()))?;
        let acp_to_kill = {
            let mut guard = entry.record.lock().await;
            guard.archiving = true;
            guard.dto.archived = true;
            guard.queue.clear();
            self.ticket_bindings_changed.notify_one();
            guard.cancel_open_permissions();
            guard.active_turn = None;
            clear_live_selections(&mut guard, &self.notifications);
            (guard.acp.take(), guard.relay.take())
        };

        if let Some(acp) = acp_to_kill.0 {
            acp.kill_and_reap().await;
        }
        // Finish relaying before the config directory is removed.
        if let Some(relay) = acp_to_kill.1 {
            relay.stop().await;
        }

        let paths = self.paths.clone();
        let attachments = entry.attachments.lock().await.take();
        let removed = tokio::task::spawn_blocking(move || {
            let config = config::archive(&paths, &config_dir);
            if let Some(dir) = attachments {
                dir.root.close()?;
            }
            config
        })
        .await;
        // A damaged log must not stop an archive. Only the metadata changes then.
        let mut guard = self.load(&entry).await;
        set_state(
            &mut guard,
            &self.notifications,
            SessionStateKind::Idle,
            Some("archived".to_owned()),
            None,
        );
        self.result_ready.notify_one();
        removed
            .map_err(|error| SessionError::Config(error.into()))?
            .map_err(SessionError::Config)?;
        Ok(guard.presented())
    }

    /// Kills and reaps all running ACP subprocesses (used on Daemon shutdown).
    pub(crate) async fn shutdown_all(&self) {
        if self.wait_loaded().await.is_err() {
            return;
        }
        let entries: Vec<Arc<SessionEntry>> =
            self.sessions.read().await.values().cloned().collect();
        for entry in entries {
            let _lifecycle = entry.lifecycle.lock().await;
            let (acp, relay) = {
                let mut guard = entry.record.lock().await;
                guard.archiving = true;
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
            // A stop ends the turn without an event.
            guard.cancel_open_permissions();
            guard.active_turn = None;
            guard.flush();
        }
    }

    async fn lookup(&self, session_id: &str) -> Result<Arc<SessionEntry>, SessionError> {
        self.wait_loaded().await?;
        self.sessions
            .read()
            .await
            .get(session_id)
            .cloned()
            .ok_or_else(|| SessionError::NotFound {
                id: session_id.to_owned(),
            })
    }
}

struct StartedAgent {
    acp: Arc<AcpClient>,
    relay: Option<CredentialRelay>,
    discovery: Option<discovery::Registration>,
    in_rx: mpsc::UnboundedReceiver<AcpIncoming>,
}

impl StartedAgent {
    async fn start(
        launch: &mut PreparedLaunch,
        cwd: &Path,
        harness: Option<zaino_harness::Harness>,
        registry: &discovery::Registry,
    ) -> Result<Self, SessionError> {
        // A refresh can happen during the handshake.
        let relay =
            CredentialRelay::start(std::mem::take(&mut launch.credential_links), RELAY_RETRY);
        let discovery = registry.register(launch.authorization.as_deref(), launch.orchestration);
        match AcpClient::spawn(
            &launch.spec,
            cwd,
            launch.secrets.take(),
            launch.authorization.as_deref(),
            harness,
        ) {
            Ok((acp, in_rx)) => Ok(Self {
                acp: Arc::new(acp),
                relay,
                discovery,
                in_rx,
            }),
            Err(err) => {
                if let Some(relay) = relay {
                    relay.stop().await;
                }
                Err(err.into())
            }
        }
    }

    async fn abort_start(self, error: SessionError) -> SessionError {
        let acp = Arc::clone(&self.acp);
        self.abort().await;
        match error {
            SessionError::Acp(source @ AcpError::Closed { .. }) => SessionError::StartupExit {
                source,
                stderr: acp.finish_stderr().await,
            },
            other => other,
        }
    }

    async fn abort(self) {
        self.acp.kill_and_reap().await;
        if let Some(relay) = self.relay {
            relay.stop().await;
        }
    }
}

fn set_state(
    record: &mut SessionRecord,
    notifications: &Notifier,
    state: SessionStateKind,
    reason: Option<String>,
    error: Option<String>,
) {
    // Each Session has one active turn. Its permission IDs expire with that turn.
    if matches!(state, SessionStateKind::Idle | SessionStateKind::Error) {
        record.cancel_pending_permissions();
    }
    let attention = match state {
        SessionStateKind::NeedsYou => Some(AttentionKind::NeedsYou),
        SessionStateKind::Error => Some(AttentionKind::Error),
        SessionStateKind::Idle if reason.as_deref() == Some("turn_completed") => {
            Some(AttentionKind::Completed)
        }
        _ => None,
    };
    if !record
        .unattended
        .as_ref()
        .is_some_and(|run| run.denied || run.limited)
        && record.dto.state != state
        && let Some(kind) = attention
    {
        let notice = SessionAttention {
            session_id: record.dto.id.clone(),
            seq: record.dto.latest_seq + 1,
            kind,
        };
        record.writes.outbox.push(JsonRpcNotification::new(
            NOTIFY_SESSION_ATTENTION,
            serde_json::json!(notice),
        ));
    }
    record.dto.state = state;
    record.dto.error.clone_from(&error);
    record_and_emit(
        record,
        notifications,
        SessionEventKind::StateChanged {
            state,
            reason,
            error,
        },
    );
}

fn compare_session_ids(a: &str, b: &str) -> std::cmp::Ordering {
    session_id_number(a)
        .cmp(&session_id_number(b))
        .then_with(|| a.cmp(b))
}

/// Returns the trailing decimal number of a Session ID, if it has one.
fn session_id_number(id: &str) -> Option<u64> {
    let start = id
        .rfind(|ch: char| !ch.is_ascii_digit())
        .map_or(0, |i| i + 1);
    if start == id.len() {
        return None;
    }
    id[start..].parse().ok()
}

/// Upper bound for Harness-supplied identifiers (permission request/option IDs,
/// tool call IDs, model/mode IDs) accepted at ingest.
pub(super) const MAX_HARNESS_ID_BYTES: usize = 256;
fn record_and_emit(record: &mut SessionRecord, notifications: &Notifier, event: SessionEventKind) {
    record.dto.latest_seq += 1;
    let now = now_epoch_ms();
    record.dto.updated_at_ms = now;
    let envelope = SessionEventEnvelope {
        session_id: record.dto.id.clone(),
        seq: record.dto.latest_seq,
        timestamp_ms: now,
        event,
    };
    if let Some(notification) = wire_session_event_notification(&envelope) {
        record.writes.outbox.push(notification);
    }
    record.stage(envelope);
    if !record.writes.holding {
        record.commit(notifications);
    }
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn warn_missing_tools(record: &mut SessionRecord, notifications: &Notifier) {
    warn_session(
        record,
        notifications,
        "Harness did not request the orchestration MCP tool list during startup. Orchestration tools may be unavailable.",
    );
}

fn warn_session(record: &mut SessionRecord, notifications: &Notifier, message: &str) {
    tracing::warn!(session_id = %record.dto.id, "{message}");
    record_and_emit(
        record,
        notifications,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({"sessionUpdate":"warning","message":message}),
        },
    );
}
