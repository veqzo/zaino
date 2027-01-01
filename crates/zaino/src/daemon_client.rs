//! `DaemonClient` trait boundary, notification types, and WebSocket transport.

#[cfg(any(test, feature = "test-support"))]
pub mod mock;
pub(crate) mod ssh;
pub mod ws;

use std::future::Future;
use std::pin::Pin;

use thiserror::Error;
use tokio::sync::broadcast;
use zaino_protocol::{
    CompletePathsDegradedNotification, ConfigAdoptParams, ConfigAdoptResult,
    ConfigChangedNotification, ConfigImportFileParams, ConfigImportFileResult, ConfigListParams,
    ConfigListResult, ConfigReadParams, ConfigReadResult, ConfigRegenerateParams,
    ConfigRegenerateResult, DaemonRestartResult, DaemonShutdownResult, DaemonStatusResult,
    DirectoriesSuggestParams, DirectoriesSuggestResult, EffectiveComputeParams,
    EffectiveComputeResult, InitializeResult, PackagesAddParams, PackagesAddResult,
    PackagesChangedNotification, PackagesCheckUpdatesResult, PackagesDiscoverParams,
    PackagesDiscoverResult, PackagesListResult, PackagesRemoveParams, PackagesRemoveResult,
    PackagesUpdateParams, PackagesUpdateResult, RefreshProgressResult, SessionArchiveParams,
    SessionArchiveResult, SessionCancelParams, SessionCancelResult, SessionCreateParams,
    SessionCreateResult, SessionEventEnvelope, SessionGetParams, SessionGetResult,
    SessionListParams, SessionListResult, SessionPermissionParams, SessionPermissionResult,
    SessionPromptParams, SessionPromptResult, SessionSetModeParams, SessionSetModeResult,
    SessionSetModelParams, SessionSetModelResult, SessionSubscribeParams, SessionSubscribeResult,
    SettingsGetResult, SettingsUpdateParams, ShownSessionsParams, SyncRunResult,
    SyncStatusChangedNotification, SyncStatusResult, WorkspaceAddParams, WorkspaceAddResult,
    WorkspaceArchiveParams, WorkspaceChangedNotification, WorkspaceListResult,
};
/// Settings actions for the optional RTK executable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RtkAction {
    /// Read the version and Store state.
    Status,
    /// The user confirmed the install.
    InstallConfirmed,
    /// Add Store hooks.
    Wire,
}

/// Trigger kind managed by the Daemon trigger engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TriggerKind {
    /// Existing Session wake-up rule.
    Heartbeat,
    /// New Session in a managed worktree.
    Schedule,
    /// Batched GitHub PR review and check wake-ups.
    PrWatch,
}

impl TriggerKind {
    /// Human-readable plural heading for the trigger kind.
    pub const fn heading(self) -> &'static str {
        match self {
            Self::Heartbeat => "Heartbeats",
            Self::Schedule => "Schedules",
            Self::PrWatch => "PR Watches",
        }
    }

    /// Human-readable singular label for the trigger kind.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Heartbeat => "Heartbeat",
            Self::Schedule => "Schedule",
            Self::PrWatch => "PR Watch",
        }
    }
}

/// Lifecycle action on an existing trigger.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TriggerAction {
    /// Pause delivery until manually resumed.
    Pause,
    /// Resume a paused trigger.
    Resume,
    /// Delete the trigger permanently.
    Delete,
}
use zaino_protocol::{UsageGetResult, UsageRefreshParams};

use zaino_protocol::{LineupActivateParams, LineupListResult, LineupUpdateParams};

#[cfg(any(test, feature = "test-support"))]
pub use mock::MockDaemonClient;
pub use ws::{WsDaemonClient, read_auth_token};

/// Boxed future alias for [`DaemonClient`] async trait methods.
/// Persists verified image bytes to a user-selected path off the GPUI thread.
pub(crate) fn save_image_bytes(
    path: std::path::PathBuf,
    bytes: &[u8],
) -> std::io::Result<std::path::PathBuf> {
    std::fs::write(&path, bytes)?;
    Ok(path)
}

pub(crate) fn cancel_frame(id: i64) -> Result<zaino_protocol::Frame, DaemonClientError> {
    let params = serde_json::to_value(zaino_protocol::CancelRequestParams {
        id: zaino_protocol::RequestId::Number(id),
    })?;
    let notification =
        zaino_protocol::JsonRpcNotification::new(zaino_protocol::METHOD_REQUEST_CANCEL, params);
    zaino_protocol::Frame::encode(&notification, zaino_protocol::METHOD_REQUEST_CANCEL).map_err(
        |err| DaemonClientError::RequestTooLarge {
            method: err.method,
            size: err.bytes,
            limit: err.limit,
        },
    )
}

pub type ClientFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, DaemonClientError>> + Send + 'a>>;

/// Notifications forwarded by a [`DaemonClient`].
#[derive(Debug, Clone, PartialEq)]
pub enum DaemonNotification {
    /// Store or native config files changed (`config.changed`).
    ConfigChanged(ConfigChangedNotification),
    /// Store git sync status changed (`sync.status_changed`).
    SyncStatusChanged(SyncStatusChangedNotification),
    /// Installed Skill packages changed (`packages.changed`).
    PackagesChanged(PackagesChangedNotification),
    /// A Daemon committed an active Lineup change.
    LineupChanged,
    /// A Daemon updated its account Usage limits.
    UsageChanged,
    /// A Session produced a live sequenced event (`session.event`).
    SessionEvent(SessionEventEnvelope),
    /// Live Session transition, never replayed from history.
    Attention(zaino_protocol::SessionAttention),
    /// The Workspace list or the Session list changed (`lists.changed`).
    ListsChanged,
    /// A Workspace was created or archived, or creation failed (`workspace.changed`).
    WorkspaceChanged(WorkspaceChangedNotification),
    /// A Workspace script emitted output or finished (`script.output`).
    ScriptOutput(zaino_protocol::ScriptOutputNotification),
    /// A Workspace's file-completion watch entered degraded mode (`complete.paths.degraded`).
    CompletePathsDegraded(CompletePathsDegradedNotification),
    /// A Heartbeat, Schedule, or PR Watch was created (`trigger.created`).
    TriggerCreated(zaino_protocol::TriggerCreatedNotification),
    /// A trigger changed or a run started or ended.
    TriggerChanged(zaino_protocol::TriggerCreatedNotification),
    /// The WebSocket transport closed; the Client must enter the offline state.
    ConnectionClosed {
        /// Reason for the close (never contains auth tokens).
        reason: String,
    },
}

/// Errors returned by [`DaemonClient`] implementations.
#[derive(Debug, Error)]
pub enum DaemonClientError {
    /// The bounded outbound queue cannot accept another request.
    #[error("Daemon request queue is full")]
    QueueFull,
    /// Failed to read the Daemon auth token file.
    #[error("failed to read Daemon auth token `{path}`: {source}")]
    ReadToken {
        /// Token file path.
        path: String,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Auth token file was empty or whitespace-only.
    #[error("Daemon auth token file `{path}` is empty")]
    EmptyToken {
        /// Token file path.
        path: String,
    },
    /// Auth token file was accessible by group or other users.
    #[error("Daemon auth token file `{path}` has insecure permissions {mode:o}; expected 0600")]
    InsecureTokenPermissions {
        /// Token file path.
        path: String,
        /// Observed Unix permission bits.
        mode: u32,
    },
    /// Failed to construct the WebSocket request or complete the handshake.
    #[error("failed to connect to Daemon WebSocket `{url}`: {detail}")]
    Connect {
        /// Target WebSocket URL.
        url: String,
        /// Connection failure description.
        detail: String,
    },
    /// Failed to open the TCP connection to the Daemon.
    #[error("failed to connect to Daemon WebSocket `{url}`: {source}")]
    ConnectIo {
        /// Target WebSocket URL.
        url: String,
        /// Underlying TCP I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Could not create a fresh challenge for the Daemon.
    #[error("could not generate Daemon authentication nonce: {0}")]
    AuthNonce(getrandom::Error),
    /// The Daemon could not prove possession of the shared token.
    #[error("Daemon authentication failed: missing or invalid proof")]
    InvalidDaemonProof,
    /// The Relay handshake requires manual recovery.
    #[error("{0}")]
    RelayRefused(&'static str),
    /// The Daemon returned an unsupported protocol version.
    #[error("incompatible protocol versions: Client {expected}, Daemon {received}")]
    IncompatibleProtocolVersion {
        /// Protocol version in the Daemon response.
        received: u32,
        /// Protocol version required by the Client.
        expected: u32,
    },
    /// WebSocket connection or RPC call timed out.
    #[error("{}", timeout_message(.operation))]
    Timeout {
        /// Operation name.
        operation: String,
    },
    /// Client called a method that has no rule in the protocol table.
    #[error("unknown Daemon RPC method `{method}`")]
    UnknownMethod {
        /// RPC method name.
        method: String,
    },
    /// Underlying WebSocket transport closed or failed.
    #[error("Daemon WebSocket transport error: {detail}")]
    Transport {
        /// Transport error description.
        detail: String,
    },
    /// Failed to serialize or deserialize a JSON-RPC payload.
    #[error("Daemon protocol serialization error: {0}")]
    Codec(#[from] serde_json::Error),
    /// Daemon returned a JSON-RPC error object.
    #[error("Daemon RPC error ({code}): {message}")]
    Rpc {
        /// JSON-RPC error code.
        code: i32,
        /// JSON-RPC error message.
        message: String,
        /// Optional structured JSON-RPC error data.
        data: Option<serde_json::Value>,
    },
    /// Daemon returned an unexpected response envelope (missing `result`).
    #[error("Daemon RPC `{method}` returned neither result nor error")]
    MissingResult {
        /// Method name.
        method: String,
    },
    /// The encoded JSON request is larger than the WebSocket frame limit.
    #[error("request `{method}` is too large: {size} bytes exceeds the {limit} byte frame limit")]
    RequestTooLarge {
        /// RPC method name.
        method: String,
        /// Encoded JSON request size in bytes.
        size: usize,
        /// Maximum WebSocket frame size in bytes.
        limit: usize,
    },
}

fn timeout_message(operation: &str) -> String {
    match zaino_protocol::timeout_message(operation) {
        Some(note) => format!("Daemon RPC `{operation}` timed out. {note}"),
        None => format!("Daemon RPC `{operation}` timed out"),
    }
}

/// Async transport boundary between Zaino Client view models and `zaino-daemon`.
pub trait DaemonClient: Send + Sync {
    /// Reports whether the Client window has focus.
    fn report_focus(&self, focused: bool) -> ClientFuture<'_, ()>;

    /// Performs the `initialize` handshake and capability negotiation.
    fn initialize(&self) -> ClientFuture<'_, InitializeResult>;

    /// Fetches `daemon.status`.
    fn daemon_status(&self) -> ClientFuture<'_, DaemonStatusResult>;

    /// Requests a graceful `daemon.restart`.
    fn daemon_restart(&self) -> ClientFuture<'_, DaemonRestartResult>;

    /// Requests graceful Daemon shutdown.
    fn daemon_shutdown(&self) -> ClientFuture<'_, DaemonShutdownResult>;

    /// Lists Store entries via `config.list`.
    fn config_list(&self, params: ConfigListParams) -> ClientFuture<'_, ConfigListResult>;

    /// Reads a Store file via `config.read`.
    fn config_read(&self, params: ConfigReadParams) -> ClientFuture<'_, ConfigReadResult>;

    /// Adopts a native or Project file into the Store via `config.adopt`.
    fn config_adopt(&self, params: ConfigAdoptParams) -> ClientFuture<'_, ConfigAdoptResult>;

    /// Writes a native edit back to the Store source recorded by generation.
    fn config_adopt_into_source(
        &self,
        params: ConfigAdoptParams,
    ) -> ClientFuture<'_, ConfigAdoptResult>;

    /// Regenerates native Harness Agent config via `config.regenerate`.
    fn config_regenerate(
        &self,
        params: ConfigRegenerateParams,
    ) -> ClientFuture<'_, ConfigRegenerateResult>;

    /// Imports a single native file into the Store via `config.import_file`.
    fn config_import_file(
        &self,
        params: ConfigImportFileParams,
    ) -> ClientFuture<'_, ConfigImportFileResult>;

    /// Computes the Effective config for a directory, Harness, and Role via `effective.compute`.
    fn effective_compute(
        &self,
        params: EffectiveComputeParams,
    ) -> ClientFuture<'_, EffectiveComputeResult>;

    /// Suggests recent and discovered workspace directories via `directories.suggest`.
    fn directories_suggest(
        &self,
        params: DirectoriesSuggestParams,
    ) -> ClientFuture<'_, DirectoriesSuggestResult>;

    /// Inspects Store git sync status via `sync.status`.
    fn sync_status(&self) -> ClientFuture<'_, SyncStatusResult>;

    /// Runs Store git sync via `sync.run`.
    fn sync_run(&self) -> ClientFuture<'_, SyncRunResult>;

    /// Manage paired Relay Clients on this Daemon.
    fn relay_manage(
        &self,
        action: zaino_protocol::relay::RelayAction,
    ) -> ClientFuture<'_, zaino_protocol::relay::RelaySettings>;

    /// Reads Machine-local Daemon settings via `settings.get`.
    fn settings_get(&self) -> ClientFuture<'_, SettingsGetResult>;

    /// Updates Machine-local Daemon settings via `settings.update`.
    fn settings_update(&self, params: SettingsUpdateParams) -> ClientFuture<'_, SettingsGetResult>;

    /// Lists installed Skill packages via `packages.list`.
    fn packages_list(&self) -> ClientFuture<'_, PackagesListResult>;

    /// Discovers skills inside a repository via `packages.discover`.
    fn packages_discover(
        &self,
        params: PackagesDiscoverParams,
    ) -> ClientFuture<'_, PackagesDiscoverResult>;

    /// Installs a Skill package via `packages.add`.
    fn packages_add(&self, params: PackagesAddParams) -> ClientFuture<'_, PackagesAddResult>;

    /// Checks upstream updates via `packages.check_updates`.
    fn packages_check_updates(&self) -> ClientFuture<'_, PackagesCheckUpdatesResult>;

    /// Updates installed Skill packages via `packages.update`.
    fn packages_update(
        &self,
        params: PackagesUpdateParams,
    ) -> ClientFuture<'_, PackagesUpdateResult>;

    /// Removes an installed Skill package via `packages.remove`.
    fn packages_remove(
        &self,
        params: PackagesRemoveParams,
    ) -> ClientFuture<'_, PackagesRemoveResult>;

    /// Adds an existing git repository as a Workspace via `workspace.add`.
    fn workspace_add(&self, params: WorkspaceAddParams) -> ClientFuture<'_, WorkspaceAddResult>;

    /// Lists Lineups and the active selection.
    fn lineup_list(&self) -> ClientFuture<'_, LineupListResult>;

    /// Activates a Lineup on this Daemon.
    fn lineup_activate(&self, params: LineupActivateParams) -> ClientFuture<'_, LineupListResult>;

    /// Updates one Role assignment in a Store Lineup.
    fn lineup_update(&self, params: LineupUpdateParams) -> ClientFuture<'_, LineupListResult>;

    /// Review Machine commands or approve the selected IDs.
    fn approve(&self, ids: Vec<String>) -> ClientFuture<'_, zaino_protocol::ConfigApproveResult>;

    /// Probe, install or wire RTK on this Machine.
    fn rtk(&self, action: RtkAction) -> ClientFuture<'_, zaino_protocol::RtkStatus>;

    /// Gets the Daemon's most recent account Usage observations.
    fn usage_get(&self) -> ClientFuture<'_, UsageGetResult>;

    /// Requests a manual Usage refresh.
    fn usage_refresh(&self, params: UsageRefreshParams) -> ClientFuture<'_, UsageGetResult>;

    /// Lists changes against the merge base.
    fn workspace_diff(
        &self,
        params: zaino_protocol::WorkspaceDiffParams,
    ) -> ClientFuture<'_, Vec<zaino_protocol::DiffFile>>;
    /// Loads a unified patch.
    fn file_diff(
        &self,
        params: zaino_protocol::FileDiffParams,
    ) -> ClientFuture<'_, zaino_protocol::FileDiff>;

    /// Lists registered Workspaces via `workspace.list`.
    fn workspace_list(&self) -> ClientFuture<'_, WorkspaceListResult>;

    /// Archives a managed worktree Workspace via `workspace.archive`.
    fn workspace_archive(&self, params: WorkspaceArchiveParams) -> ClientFuture<'_, ()>;

    /// Cancels an accepted Workspace script operation via `workspace.cancel_operation`.
    fn workspace_cancel_operation(
        &self,
        params: zaino_protocol::WorkspaceOperation,
    ) -> ClientFuture<'_, ()>;

    /// Creates and starts a Session via `session.create`.
    fn session_create(&self, params: SessionCreateParams) -> ClientFuture<'_, SessionCreateResult>;

    /// Lists Sessions via `session.list`.
    fn session_list(&self, params: SessionListParams) -> ClientFuture<'_, SessionListResult>;

    /// Fetches a single Session via `session.get`.
    fn session_get(&self, params: SessionGetParams) -> ClientFuture<'_, SessionGetResult>;

    /// Search Workspace entries for the Message composer.
    fn complete_paths(
        &self,
        params: zaino_protocol::CompletePathsParams,
    ) -> ClientFuture<'_, zaino_protocol::CompletePathsResult>;

    /// Sends one attachment chunk.
    fn session_upload(
        &self,
        chunk: zaino_protocol::upload::Chunk,
    ) -> ClientFuture<'_, zaino_protocol::upload::Receipt>;

    /// Submits a prompt to a Session via `session.prompt`.
    fn session_prompt(&self, params: SessionPromptParams) -> ClientFuture<'_, SessionPromptResult>;

    /// Cancels an active turn in a Session via `session.cancel`.
    fn session_cancel(&self, params: SessionCancelParams) -> ClientFuture<'_, SessionCancelResult>;

    /// Switches the Session to an advertised model.
    fn session_set_model(
        &self,
        params: SessionSetModelParams,
    ) -> ClientFuture<'_, SessionSetModelResult>;

    /// Switches the Session to an advertised mode.
    fn session_set_mode(
        &self,
        params: SessionSetModeParams,
    ) -> ClientFuture<'_, SessionSetModeResult>;

    /// Answers a pending permission request via `session.permission`.
    fn session_permission(
        &self,
        params: SessionPermissionParams,
    ) -> ClientFuture<'_, SessionPermissionResult>;

    /// Archives a Session and terminates its agent process via `session.archive`.
    fn session_archive(
        &self,
        params: SessionArchiveParams,
    ) -> ClientFuture<'_, SessionArchiveResult>;

    /// Subscribes to a Session and replays missed events via `session.subscribe`.
    fn session_subscribe(
        &self,
        params: SessionSubscribeParams,
    ) -> ClientFuture<'_, SessionSubscribeResult>;

    /// Reads one chunk of an agent-attached image via `session.image.read`.
    fn session_image_read(
        &self,
        params: zaino_protocol::SessionImageReadParams,
    ) -> ClientFuture<'_, zaino_protocol::SessionImageReadResult> {
        let _ = params;
        Box::pin(async move {
            Err(DaemonClientError::Transport {
                detail: "session.image.read is not supported by this client".to_owned(),
            })
        })
    }

    /// Set the manual Ticket binding.
    fn session_progress_pin(
        &self,
        params: zaino_protocol::PinProgressParams,
    ) -> ClientFuture<'_, RefreshProgressResult>;
    /// Remove the manual Ticket binding.
    fn session_progress_unpin(
        &self,
        params: SessionGetParams,
    ) -> ClientFuture<'_, RefreshProgressResult>;
    /// Refreshes the bound Ticket via `session.progress.refresh`.
    fn session_progress_refresh(
        &self,
        params: SessionGetParams,
    ) -> ClientFuture<'_, RefreshProgressResult>;

    /// Reports the Sessions listed or subscribed by this Client via `session.progress.shown`.
    fn session_progress_shown(&self, params: ShownSessionsParams) -> ClientFuture<'_, ()>;

    /// Lists Heartbeats via `heartbeat.list`.
    fn heartbeat_list(&self) -> ClientFuture<'_, Vec<zaino_protocol::Heartbeat>>;

    /// Creates a Heartbeat via `heartbeat.create`.
    fn heartbeat_create(
        &self,
        params: zaino_protocol::HeartbeatCreate,
    ) -> ClientFuture<'_, zaino_protocol::Heartbeat>;

    /// Replaces a Heartbeat configuration via `heartbeat.update`.
    fn heartbeat_update(
        &self,
        params: zaino_protocol::TriggerUpdate<zaino_protocol::HeartbeatCreate>,
    ) -> ClientFuture<'_, zaino_protocol::Heartbeat>;

    /// Lists Schedules via `schedule.list`.
    fn schedule_list(&self) -> ClientFuture<'_, Vec<zaino_protocol::Schedule>>;

    /// Creates a Schedule via `schedule.create`.
    fn schedule_create(
        &self,
        params: zaino_protocol::ScheduleCreate,
    ) -> ClientFuture<'_, zaino_protocol::Schedule>;

    /// Replaces a Schedule configuration via `schedule.update`.
    fn schedule_update(
        &self,
        params: zaino_protocol::TriggerUpdate<zaino_protocol::ScheduleCreate>,
    ) -> ClientFuture<'_, zaino_protocol::Schedule>;

    /// Lists pending Schedule requests via `schedule.request.list`.
    fn schedule_request_list(&self) -> ClientFuture<'_, Vec<zaino_protocol::ScheduleRequest>>;

    /// Approves a pending Schedule request via `schedule.request.approve`.
    fn schedule_request_approve(
        &self,
        params: zaino_protocol::ScheduleRequestApprove,
    ) -> ClientFuture<'_, zaino_protocol::Schedule>;

    /// Denies a pending Schedule request via `schedule.request.deny`.
    fn schedule_request_deny(&self, id: String) -> ClientFuture<'_, ()>;

    /// Lists PR Watches via `pr_watch.list`.
    fn pr_watch_list(&self) -> ClientFuture<'_, Vec<zaino_protocol::PrWatch>>;

    /// Creates a PR Watch via `pr_watch.create`.
    fn pr_watch_create(
        &self,
        params: zaino_protocol::PrWatchCreate,
    ) -> ClientFuture<'_, zaino_protocol::PrWatch>;

    /// Replaces a PR Watch configuration via `pr_watch.update`.
    fn pr_watch_update(
        &self,
        params: zaino_protocol::TriggerUpdate<zaino_protocol::PrWatchCreate>,
    ) -> ClientFuture<'_, zaino_protocol::PrWatch>;

    /// Runs pause, resume, or delete on a trigger.
    fn trigger_action(
        &self,
        kind: TriggerKind,
        id: String,
        action: TriggerAction,
    ) -> ClientFuture<'_, ()>;

    /// Reads the run history for a trigger.
    fn trigger_history(
        &self,
        kind: TriggerKind,
        id: String,
    ) -> ClientFuture<'_, Vec<zaino_protocol::HeartbeatRun>>;

    /// Subscribes to live server-push notifications (`config.changed`, etc.).
    fn subscribe_notifications(&self) -> broadcast::Receiver<DaemonNotification>;
}
