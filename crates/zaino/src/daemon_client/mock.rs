//! In-memory mock [`DaemonClient`] for headless Client tests.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use tokio::sync::{broadcast, oneshot};
use zaino_protocol::{
    ConfigAdoptParams, ConfigAdoptResult, ConfigImportFileParams, ConfigImportFileResult,
    ConfigListParams, ConfigListResult, ConfigReadParams, ConfigReadResult, ConfigRegenerateParams,
    ConfigRegenerateResult, DOMAIN_ERROR, DaemonCapabilities, DaemonRestartResult,
    DaemonShutdownResult, DaemonStatusResult, DirectoriesSuggestParams, DirectoriesSuggestResult,
    EffectiveComputeParams, EffectiveComputeResult, HarnessKind, InitializeResult,
    PackagesAddParams, PackagesAddResult, PackagesCheckUpdatesResult, PackagesDiscoverParams,
    PackagesDiscoverResult, PackagesListResult, PackagesRemoveParams, PackagesRemoveResult,
    PackagesUpdateParams, PackagesUpdateResult, ProtocolVersion, RefreshProgressResult,
    SessionArchiveParams, SessionArchiveResult, SessionCancelParams, SessionCancelResult,
    SessionCreateParams, SessionCreateResult, SessionDto, SessionGetParams, SessionGetResult,
    SessionListParams, SessionListResult, SessionPermissionParams, SessionPermissionResult,
    SessionPromptParams, SessionPromptResult, SessionSetModeParams, SessionSetModeResult,
    SessionSetModelParams, SessionSetModelResult, SessionStateKind, SessionSubscribeParams,
    SessionSubscribeResult, SettingsGetResult, SettingsUpdateParams, ShownSessionsParams,
    StoreEntrySummary, SyncRunResult, SyncStatusResult, WorkspaceAddParams, WorkspaceAddResult,
    WorkspaceArchiveParams, WorkspaceChangedNotification, WorkspaceDto, WorkspaceListResult,
    WorkspaceOperation,
};

use zaino_protocol::{
    LineupActivateParams, LineupAssignmentDto, LineupListResult, LineupUpdateParams,
    UsageGetResult, UsageRefreshParams,
};

use super::{ClientFuture, DaemonClient, DaemonClientError, DaemonNotification};

#[derive(Debug, Clone, PartialEq)]
struct MockRpcError {
    message: String,
    data: Option<serde_json::Value>,
}

#[derive(Debug, Clone)]
enum MockSyncRun {
    Ok(SyncRunResult),
    Err {
        code: i32,
        message: String,
        data: Option<serde_json::Value>,
    },
}

type MockResponse<T> = Result<T, DaemonClientError>;

#[derive(Debug)]
struct ControlledResponses<T>(Mutex<VecDeque<oneshot::Receiver<MockResponse<T>>>>);

impl<T> ControlledResponses<T> {
    fn new() -> Self {
        Self(Mutex::new(VecDeque::new()))
    }

    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    fn hold(&self) -> oneshot::Sender<MockResponse<T>> {
        let (release, response) = oneshot::channel();
        self.0.lock().expect("mock lock").push_back(response);
        release
    }

    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    async fn next(&self) -> Option<MockResponse<T>> {
        let response = self.0.lock().expect("mock lock").pop_front()?;
        Some(response.await.unwrap_or_else(|_| {
            Err(DaemonClientError::Transport {
                detail: "controlled mock response dropped".to_owned(),
            })
        }))
    }
}

#[derive(Debug, Clone)]
struct MockWorkspaceConfirmation {
    common_dir: String,
    git_dir: String,
    matches_workspace: Option<zaino_protocol::MatchingWorkspaceRef>,
}

/// Deterministic in-memory mock implementing [`DaemonClient`].
type MockSessionImages = std::collections::BTreeMap<
    (String, String),
    Result<(zaino_protocol::ImageMediaType, Vec<u8>), String>,
>;

#[derive(Debug)]
pub struct MockDaemonClient {
    notifications: broadcast::Sender<DaemonNotification>,
    status: Mutex<DaemonStatusResult>,
    config_entries: Mutex<ConfigListResult>,
    config_contents: Mutex<HashMap<String, String>>,
    pub(crate) pending: Mutex<Vec<zaino_protocol::PendingApproval>>,
    adopt_calls: Mutex<Vec<ConfigAdoptParams>>,
    adopt_into_source_calls: Mutex<Vec<ConfigAdoptParams>>,
    regenerate_calls: Mutex<Vec<ConfigRegenerateParams>>,
    regenerate_result: Mutex<ConfigRegenerateResult>,
    import_calls: Mutex<Vec<ConfigImportFileParams>>,
    import_result: Mutex<ConfigImportFileResult>,
    effective_result: Mutex<EffectiveComputeResult>,
    effective_calls: Mutex<Vec<EffectiveComputeParams>>,
    suggestions: Mutex<DirectoriesSuggestResult>,
    workspace_paths: Mutex<Vec<String>>,
    fail_complete_paths: Mutex<Option<String>>,
    suggest_calls: AtomicUsize,
    sync_status: Mutex<SyncStatusResult>,
    sync_run: Mutex<MockSyncRun>,
    relay_revoked: AtomicBool,
    pub(crate) lose_revoke_confirmation: bool,
    settings: Mutex<SettingsGetResult>,
    last_settings_update: Mutex<Option<SettingsUpdateParams>>,
    fail_initialize: Mutex<Option<String>>,
    initialize_calls: AtomicUsize,
    packages: Mutex<PackagesListResult>,
    package_responses: ControlledResponses<PackagesListResult>,
    discover_result: Mutex<Result<PackagesDiscoverResult, String>>,
    discover_responses: ControlledResponses<PackagesDiscoverResult>,
    add_result: Mutex<PackagesAddResult>,
    check_updates_result: Mutex<Result<PackagesCheckUpdatesResult, MockRpcError>>,
    update_result: Mutex<Result<PackagesUpdateResult, MockRpcError>>,
    remove_result: Mutex<Result<PackagesRemoveResult, MockRpcError>>,
    add_calls: Mutex<Vec<PackagesAddParams>>,
    update_calls: Mutex<Vec<PackagesUpdateParams>>,
    remove_calls: Mutex<Vec<PackagesRemoveParams>>,
    check_updates_calls: Mutex<usize>,
    restart_accepted: Mutex<bool>,
    sync_status_calls: AtomicUsize,
    workspaces: Mutex<Vec<WorkspaceDto>>,
    workspace_add_calls: Mutex<Vec<WorkspaceAddParams>>,
    workspace_confirmations: Mutex<HashMap<String, MockWorkspaceConfirmation>>,
    workspace_add_responses: ControlledResponses<WorkspaceAddResult>,
    session_create_responses: ControlledResponses<SessionCreateResult>,
    session_prompt_responses: ControlledResponses<SessionPromptResult>,
    session_list_responses: ControlledResponses<SessionListResult>,
    workspace_archive_calls: Mutex<Vec<WorkspaceArchiveParams>>,
    workspace_archive_confirmations: Mutex<HashMap<String, String>>,
    workspace_archive_responses: ControlledResponses<()>,
    workspace_cancel_calls: Mutex<Vec<WorkspaceOperation>>,
    diffs: Mutex<Vec<zaino_protocol::FileDiff>>,
    fail_file_diff: Mutex<Option<String>>,
    pub(crate) install_calls: AtomicUsize,
    list_notifications: AtomicBool,
    list_calls: AtomicUsize,
    pub(crate) diff_calls: AtomicUsize,
    pub(crate) patch_calls: AtomicUsize,
    sessions: Mutex<Vec<SessionDto>>,
    session_create_error: Mutex<Option<MockRpcError>>,
    session_configs: Mutex<HashMap<String, zaino_protocol::SessionEffectiveConfig>>,
    session_events: Mutex<Vec<zaino_protocol::SessionEventEnvelope>>,
    session_permission_error: Mutex<Option<String>>,
    session_permission_calls: Mutex<Vec<SessionPermissionParams>>,
    session_prompt_calls: Mutex<Vec<SessionPromptParams>>,
    session_subscribe_pages: Mutex<VecDeque<SessionSubscribeResult>>,
    session_images: Mutex<MockSessionImages>,
    session_subscribe_calls: Mutex<Vec<SessionSubscribeParams>>,
    progress_refresh_calls: Mutex<Vec<SessionGetParams>>,
    focus_reports: Mutex<Vec<bool>>,
    progress_shown_calls: Mutex<Vec<Vec<String>>>,
    model_catalogs: Mutex<BTreeMap<String, Vec<String>>>,
    lineups: Mutex<LineupListResult>,
    lineup_refusal: Mutex<Option<String>>,
    pub(crate) unknown_ticket: AtomicBool,
    fail_usage: AtomicBool,
    rtk: Mutex<zaino_protocol::RtkStatus>,
    usage: Mutex<UsageGetResult>,
    usage_after_refresh: Mutex<UsageGetResult>,
    sync_run_calls: AtomicUsize,
    settings_update_calls: AtomicUsize,
    restart_calls: AtomicUsize,
    shutdown_calls: AtomicUsize,
    triggers: Mutex<MockTriggers>,
}

#[derive(Debug, Default)]
struct MockTriggers {
    next_id: u64,
    heartbeats: Vec<zaino_protocol::Heartbeat>,
    schedules: Vec<zaino_protocol::Schedule>,
    schedule_requests: Vec<zaino_protocol::ScheduleRequest>,
    pr_watches: Vec<zaino_protocol::PrWatch>,
    histories: HashMap<(super::TriggerKind, String), Vec<zaino_protocol::HeartbeatRun>>,
    history_gate: Option<Arc<tokio::sync::Notify>>,
    create_error: Option<String>,
    list_error: Option<String>,
    request_error: Option<String>,
}

impl MockTriggers {
    fn alloc_id(&mut self) -> String {
        self.next_id += 1;
        self.next_id.to_string()
    }
}

impl Default for MockDaemonClient {
    fn default() -> Self {
        Self::new()
    }
}

impl MockDaemonClient {
    /// Window activity reported by the Client.
    pub fn focus_reports(&self) -> Vec<bool> {
        self.focus_reports
            .lock()
            .map_or_else(|_| Vec::new(), |reports| reports.clone())
    }

    /// Replaces the Heartbeats returned by `heartbeat.list`.
    pub fn set_heartbeats(&self, items: Vec<zaino_protocol::Heartbeat>) {
        if let Ok(mut guard) = self.triggers.lock() {
            guard.heartbeats = items;
        }
    }

    /// Replaces the Schedules returned by `schedule.list`.
    pub fn set_schedules(&self, items: Vec<zaino_protocol::Schedule>) {
        if let Ok(mut guard) = self.triggers.lock() {
            guard.schedules = items;
        }
    }

    /// Replaces the pending Schedule requests returned by `schedule.request.list`.
    pub fn set_schedule_requests(&self, items: Vec<zaino_protocol::ScheduleRequest>) {
        if let Ok(mut guard) = self.triggers.lock() {
            guard.schedule_requests = items;
        }
    }

    /// Makes subsequent Schedule request approve/deny RPCs fail with the given message.
    pub fn set_schedule_request_error(&self, error: Option<String>) {
        if let Ok(mut guard) = self.triggers.lock() {
            guard.request_error = error;
        }
    }

    /// Replaces the PR Watches returned by `pr_watch.list`.
    pub fn set_pr_watches(&self, items: Vec<zaino_protocol::PrWatch>) {
        if let Ok(mut guard) = self.triggers.lock() {
            guard.pr_watches = items;
        }
    }

    /// Sets the run history returned for a trigger.
    pub fn set_trigger_history(
        &self,
        kind: super::TriggerKind,
        id: &str,
        history: Vec<zaino_protocol::HeartbeatRun>,
    ) {
        if let Ok(mut guard) = self.triggers.lock() {
            guard.histories.insert((kind, id.to_owned()), history);
        }
    }

    /// Delays `trigger_history` replies until the returned notifier is woken.
    pub fn delay_trigger_history(&self) -> Arc<tokio::sync::Notify> {
        let notify = Arc::new(tokio::sync::Notify::new());
        if let Ok(mut guard) = self.triggers.lock() {
            guard.history_gate = Some(notify.clone());
        }
        notify
    }

    /// Makes subsequent trigger creation RPCs fail with the given message.
    pub fn set_trigger_create_error(&self, error: Option<String>) {
        if let Ok(mut guard) = self.triggers.lock() {
            guard.create_error = error;
        }
    }

    /// Makes subsequent trigger list RPCs fail with the given message.
    pub fn set_trigger_list_error(&self, error: Option<String>) {
        if let Ok(mut guard) = self.triggers.lock() {
            guard.list_error = error;
        }
    }

    /// Creates a healthy mock client with empty Store entries and unconfigured sync.
    #[expect(
        clippy::too_many_lines,
        reason = "The mock fixture keeps the default response for each RPC next to its call history"
    )]
    pub fn new() -> Self {
        let (notifications, _) = broadcast::channel(32);
        Self {
            notifications,
            status: Mutex::new(DaemonStatusResult {
                version: "0.1.0-mock".to_owned(),
                protocol_version: ProtocolVersion::CURRENT,
                machine: Some("mock-machine".to_owned()),
                store_root: "/tmp/.zaino".to_owned(),
                config_dir: "/tmp/zaino-config".to_owned(),
                data_dir: "/tmp/zaino-data".to_owned(),
                remote: None,
                supported_harnesses: Vec::new(),
            }),
            config_entries: Mutex::new(ConfigListResult {
                entries: Vec::new(),
            }),
            config_contents: Mutex::new(HashMap::new()),
            pending: Mutex::default(),
            adopt_calls: Mutex::new(Vec::new()),
            adopt_into_source_calls: Mutex::new(Vec::new()),
            regenerate_calls: Mutex::new(Vec::new()),
            regenerate_result: Mutex::new(ConfigRegenerateResult {
                machine: "mock-machine".to_owned(),
                written_files: Vec::new(),
                removed_files: Vec::new(),
                skipped_drifted: Vec::new(),
                warnings: Vec::new(),
                entry_errors: Vec::new(),
                pending_approvals: Vec::new(),
            }),
            import_calls: Mutex::new(Vec::new()),
            import_result: Mutex::new(ConfigImportFileResult {
                store_path: "rules/imported.md".to_owned(),
                bytes_written: 0,
                skipped_secret_count: 0,
            }),
            effective_result: Mutex::new(EffectiveComputeResult {
                dir: "/tmp/project".to_owned(),
                harness: HarnessKind::DEFAULT,
                machine: "mock-machine".to_owned(),
                role_id: None,
                role_name: None,
                policy_id: None,
                harness_installed: true,
                directory_issue: None,
                rows: Vec::new(),
                total_at_start_tokens: 0,
                warnings: Vec::new(),
            }),
            effective_calls: Mutex::new(Vec::new()),
            workspace_paths: Mutex::default(),
            fail_complete_paths: Mutex::default(),
            suggestions: Mutex::new(DirectoriesSuggestResult {
                directories: Vec::new(),
            }),
            suggest_calls: AtomicUsize::new(0),
            sync_status: Mutex::new(SyncStatusResult {
                initialized: false,
                remote: None,
                branch: None,
                dirty: false,
                ahead: 0,
                behind: 0,
                state: "uninitialized".to_owned(),
            }),
            sync_run: Mutex::new(MockSyncRun::Ok(SyncRunResult {
                committed: false,
                rebased: false,
                pushed: false,
                generated_files: 0,
                pending_approvals: Vec::new(),
                message: "mock sync complete".to_owned(),
            })),
            relay_revoked: AtomicBool::new(false),
            lose_revoke_confirmation: false,
            settings: Mutex::new(SettingsGetResult {
                machine: Some("mock-machine".to_owned()),
                remote: None,
                search_roots: Vec::new(),
                show_github_tickets: true,
                recent_directories: Vec::new(),
            }),
            last_settings_update: Mutex::new(None),
            fail_initialize: Mutex::new(None),
            initialize_calls: AtomicUsize::new(0),
            packages: Mutex::new(PackagesListResult {
                packages: Vec::new(),
            }),
            package_responses: ControlledResponses::new(),
            discover_result: Mutex::new(Ok(PackagesDiscoverResult {
                repo: String::new(),
                commit: String::new(),
                skills: Vec::new(),
            })),
            discover_responses: ControlledResponses::new(),
            add_result: Mutex::new(PackagesAddResult {
                name: String::new(),
                commit: String::new(),
                skills: Vec::new(),
                notices_path: String::new(),
            }),
            check_updates_result: Mutex::new(Ok(PackagesCheckUpdatesResult {
                packages: Vec::new(),
            })),
            update_result: Mutex::new(Ok(PackagesUpdateResult {
                outcomes: Vec::new(),
            })),
            remove_result: Mutex::new(Ok(PackagesRemoveResult {
                name: String::new(),
                removed_skills: Vec::new(),
            })),
            add_calls: Mutex::new(Vec::new()),
            update_calls: Mutex::new(Vec::new()),
            remove_calls: Mutex::new(Vec::new()),
            check_updates_calls: Mutex::new(0),
            restart_accepted: Mutex::new(true),
            sync_status_calls: AtomicUsize::new(0),
            sync_run_calls: AtomicUsize::new(0),
            settings_update_calls: AtomicUsize::new(0),
            restart_calls: AtomicUsize::new(0),
            workspaces: Mutex::new(Vec::new()),
            workspace_add_calls: Mutex::new(Vec::new()),
            workspace_confirmations: Mutex::new(HashMap::new()),
            workspace_add_responses: ControlledResponses::new(),
            session_create_responses: ControlledResponses::new(),
            session_prompt_responses: ControlledResponses::new(),
            session_list_responses: ControlledResponses::new(),
            workspace_archive_calls: Mutex::new(Vec::new()),
            workspace_archive_confirmations: Mutex::new(HashMap::new()),
            workspace_archive_responses: ControlledResponses::new(),
            workspace_cancel_calls: Mutex::new(Vec::new()),
            diffs: Mutex::new(Vec::new()),
            fail_file_diff: Mutex::new(None),
            list_notifications: AtomicBool::new(false),
            list_calls: AtomicUsize::new(0),
            install_calls: AtomicUsize::new(0),
            diff_calls: AtomicUsize::new(0),
            patch_calls: AtomicUsize::new(0),
            sessions: Mutex::new(Vec::new()),
            session_create_error: Mutex::new(None),
            session_configs: Mutex::default(),
            session_events: Mutex::new(Vec::new()),
            session_permission_error: Mutex::new(None),
            session_permission_calls: Mutex::new(Vec::new()),
            session_prompt_calls: Mutex::new(Vec::new()),
            session_subscribe_pages: Mutex::default(),
            session_images: Mutex::default(),
            session_subscribe_calls: Mutex::new(Vec::new()),
            progress_refresh_calls: Mutex::new(Vec::new()),
            focus_reports: Mutex::new(Vec::new()),
            progress_shown_calls: Mutex::new(Vec::new()),
            model_catalogs: Mutex::new(BTreeMap::new()),
            lineups: Mutex::new(LineupListResult::default()),
            lineup_refusal: Mutex::new(None),
            unknown_ticket: AtomicBool::new(false),
            fail_usage: AtomicBool::new(false),
            rtk: Mutex::new(zaino_protocol::RtkStatus {
                other_tool: false,
                version: None,
                wired: false,
            }),
            usage: Mutex::new(UsageGetResult::default()),
            usage_after_refresh: Mutex::new(UsageGetResult::default()),
            triggers: Mutex::default(),
            shutdown_calls: AtomicUsize::new(0),
        }
    }

    /// Number of `initialize` handshake attempts so far.
    pub fn initialize_calls(&self) -> usize {
        self.initialize_calls.load(Ordering::SeqCst)
    }

    /// Configures `initialize` to fail with `reason` (useful for testing Offline / Retry).
    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    pub fn set_offline(&self, reason: Option<String>) {
        *self.fail_initialize.lock().expect("mock lock") = reason;
    }

    /// Supplies files for Workspace path completion.
    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    pub fn set_workspace_paths(&self, paths: Vec<String>) {
        *self.workspace_paths.lock().expect("mock lock") = paths;
    }

    /// Makes `complete.paths` fail with `reason`.
    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    pub fn set_complete_paths_error(&self, reason: Option<String>) {
        *self.fail_complete_paths.lock().expect("mock lock") = reason;
    }

    /// Marks the folder of a Workspace as gone or back.
    #[cfg(test)]
    pub fn set_workspace_missing(&self, id: &str, missing: bool) {
        for workspace in self.workspaces.lock().expect("mock lock").iter_mut() {
            if workspace.id == id {
                workspace.missing = missing;
            }
        }
    }

    /// Supplies one changed file and its patch, replacing any others.
    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    pub fn set_diff(&self, diff: zaino_protocol::FileDiff) {
        *self.diffs.lock().expect("mock lock") = vec![diff];
    }

    /// Supplies the changed files and their patches, replacing any others.
    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    pub fn set_diffs(&self, diffs: Vec<zaino_protocol::FileDiff>) {
        *self.diffs.lock().expect("mock lock") = diffs;
    }

    /// Makes `file.diff` calls fail with `reason`.
    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    pub fn set_diff_failure(&self, reason: Option<String>) {
        *self.fail_file_diff.lock().expect("mock lock") = reason;
    }

    /// Replaces the entries returned by `config.list`.
    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    pub fn set_config_entries(&self, entries: ConfigListResult) {
        *self.config_entries.lock().expect("mock lock") = entries;
    }

    /// Sets the content returned by `config.read` for `path`.
    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    pub fn set_file_content(&self, path: impl Into<String>, content: impl Into<String>) {
        drop(
            self.config_contents
                .lock()
                .expect("mock lock")
                .insert(path.into(), content.into()),
        );
    }

    /// Replaces the result returned by `config.regenerate`.
    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    pub fn set_regenerate_result(&self, result: ConfigRegenerateResult) {
        *self.regenerate_result.lock().expect("mock lock") = result;
    }

    /// Returns every `config.adopt` call received so far.
    pub fn adopt_calls(&self) -> Vec<ConfigAdoptParams> {
        self.adopt_calls
            .lock()
            .map_or_else(|_| Vec::new(), |guard| guard.clone())
    }

    /// Returns every write-back call received so far.
    pub fn adopt_into_source_calls(&self) -> Vec<ConfigAdoptParams> {
        self.adopt_into_source_calls
            .lock()
            .map_or_else(|_| Vec::new(), |calls| calls.clone())
    }

    /// Returns every `config.regenerate` call received so far.
    pub fn regenerate_calls(&self) -> Vec<ConfigRegenerateParams> {
        self.regenerate_calls
            .lock()
            .map_or_else(|_| Vec::new(), |guard| guard.clone())
    }

    /// Returns every `config.import_file` call received so far.
    pub fn import_calls(&self) -> Vec<ConfigImportFileParams> {
        self.import_calls
            .lock()
            .map_or_else(|_| Vec::new(), |guard| guard.clone())
    }

    /// Replaces the payload returned by `config.import_file`.
    pub fn set_import_result(&self, result: ConfigImportFileResult) {
        if let Ok(mut guard) = self.import_result.lock() {
            *guard = result;
        }
    }

    /// Replaces the payload returned by `effective.compute`.
    pub fn set_effective_result(&self, result: EffectiveComputeResult) {
        if let Ok(mut guard) = self.effective_result.lock() {
            *guard = result;
        }
    }

    /// Returns every `effective.compute` call received so far.
    pub fn effective_calls(&self) -> Vec<EffectiveComputeParams> {
        self.effective_calls
            .lock()
            .map_or_else(|_| Vec::new(), |guard| guard.clone())
    }

    /// Replaces the payload returned by `directories.suggest`.
    pub fn set_suggestions(&self, result: DirectoriesSuggestResult) {
        if let Ok(mut guard) = self.suggestions.lock() {
            *guard = result;
        }
    }

    /// Returns how many times `directories.suggest` was called.
    pub fn suggest_count(&self) -> usize {
        self.suggest_calls.load(Ordering::SeqCst)
    }

    /// Replaces the payload returned by `sync.status`.
    pub fn set_sync_status(&self, status: SyncStatusResult) {
        if let Ok(mut guard) = self.sync_status.lock() {
            *guard = status;
        }
    }

    /// Replaces the successful payload returned by `sync.run`.
    pub fn set_sync_run_ok(&self, result: SyncRunResult) {
        if let Ok(mut guard) = self.sync_run.lock() {
            *guard = MockSyncRun::Ok(result);
        }
    }

    /// Makes the next `session.permission` call fail with `message`.
    pub fn fail_next_permission(&self, message: impl Into<String>) {
        if let Ok(mut guard) = self.session_permission_error.lock() {
            *guard = Some(message.into());
        }
    }

    /// Returns all `session.permission` calls recorded by this mock.
    pub fn session_permission_calls(&self) -> Vec<SessionPermissionParams> {
        self.session_permission_calls
            .lock()
            .map_or_default(|guard| guard.clone())
    }

    /// Returns all `session.prompt` calls recorded by this mock.
    pub fn session_prompt_calls(&self) -> Vec<SessionPromptParams> {
        self.session_prompt_calls
            .lock()
            .map_or_default(|guard| guard.clone())
    }

    /// Makes `sync.run` return a JSON-RPC error with `code` and `message`.
    pub fn fail_sync_run(&self, code: i32, message: impl Into<String>) {
        if let Ok(mut guard) = self.sync_run.lock() {
            *guard = MockSyncRun::Err {
                code,
                message: message.into(),
                data: None,
            };
        }
    }

    /// Makes `sync.run` return the structured rebase-conflict error.
    pub fn fail_sync_run_conflict(&self, files: &[&str]) {
        if let Ok(mut guard) = self.sync_run.lock() {
            *guard = MockSyncRun::Err {
                code: zaino_protocol::SYNC_CONFLICT,
                message: "sync aborted due to rebase conflict".to_owned(),
                data: Some(serde_json::json!({ "files": files })),
            };
        }
    }

    /// Makes `sync.run` return the structured remote-unreachable error.
    pub fn fail_sync_run_remote(&self, remote: &str, detail: &str) {
        if let Ok(mut guard) = self.sync_run.lock() {
            *guard = MockSyncRun::Err {
                code: zaino_protocol::SYNC_REMOTE_UNREACHABLE,
                message: "git remote is unreachable".to_owned(),
                data: Some(serde_json::json!({
                    "remote": remote,
                    "detail": detail,
                })),
            };
        }
    }

    /// Replaces the payload returned by `daemon.status`.
    pub fn set_daemon_status(&self, status: DaemonStatusResult) {
        if let Ok(mut guard) = self.status.lock() {
            *guard = status;
        }
    }

    /// Sets whether `daemon.restart` reports `accepted`.
    pub fn set_restart_accepted(&self, accepted: bool) {
        if let Ok(mut guard) = self.restart_accepted.lock() {
            *guard = accepted;
        }
    }

    /// Replaces the payload returned by `settings.get`.
    pub fn set_settings(&self, settings: SettingsGetResult) {
        if let Ok(mut guard) = self.settings.lock() {
            *guard = settings;
        }
    }

    /// Returns the last `settings.update` parameters, if any.
    pub fn last_settings_update(&self) -> Option<SettingsUpdateParams> {
        self.last_settings_update
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
    }

    /// Returns the current Machine-local settings payload.
    pub fn settings(&self) -> Option<SettingsGetResult> {
        self.settings.lock().ok().map(|guard| guard.clone())
    }

    /// Returns how many times `sync.status` was called.
    pub fn sync_status_count(&self) -> usize {
        self.sync_status_calls.load(Ordering::SeqCst)
    }

    /// Returns how many times `sync.run` was called.
    pub fn sync_run_count(&self) -> usize {
        self.sync_run_calls.load(Ordering::SeqCst)
    }

    /// Returns how many times `settings.update` was called.
    pub fn settings_update_count(&self) -> usize {
        self.settings_update_calls.load(Ordering::SeqCst)
    }

    /// Returns how many times `daemon.restart` was called.
    pub fn restart_count(&self) -> usize {
        self.restart_calls.load(Ordering::SeqCst)
    }

    /// Returns how many times `daemon.shutdown` was called.
    pub fn shutdown_count(&self) -> usize {
        self.shutdown_calls.load(Ordering::SeqCst)
    }

    /// Replaces the mock Session list returned by `session.list`.
    #[cfg(test)]
    pub fn set_sessions(&self, sessions: Vec<SessionDto>) {
        *self.sessions.lock().expect("mock lock") = sessions;
    }

    /// Makes the next and later `session.create` calls fail with `message`.
    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    pub fn set_session_create_error(&self, message: impl Into<String>) {
        *self.session_create_error.lock().expect("mock lock") = Some(MockRpcError {
            message: message.into(),
            data: None,
        });
    }

    /// Clears a configured `session.create` failure.
    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    pub fn clear_session_create_error(&self) {
        *self.session_create_error.lock().expect("mock lock") = None;
    }

    /// Supplies the Session list model catalogs for a headless test.
    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    pub fn set_model_catalogs(&self, catalogs: BTreeMap<String, Vec<String>>) {
        *self.model_catalogs.lock().expect("mock lock") = catalogs;
    }

    /// Supplies Store Lineups and optional login refusal for a headless test.
    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    pub fn set_lineups(&self, result: LineupListResult, refusal: Option<String>) {
        *self.lineups.lock().expect("mock lock") = result;
        *self.lineup_refusal.lock().expect("mock lock") = refusal;
    }

    /// Publishes a new snapshot for the Usage RPC and sends the update notification.
    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    pub fn set_usage(&self, usage: UsageGetResult) {
        *self.usage.lock().expect("mock lock") = usage;
        self.emit_notification(DaemonNotification::UsageChanged);
    }

    /// Makes both Usage RPCs fail until the flag is cleared.
    pub fn set_usage_failure(&self, fail: bool) {
        self.fail_usage.store(fail, Ordering::SeqCst);
    }

    /// Sets the result returned by the mock Usage refresh.
    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    pub fn set_usage_after_refresh(&self, usage: UsageGetResult) {
        *self.usage_after_refresh.lock().expect("mock lock") = usage;
    }

    /// Emits a notification to all subscribers.
    pub fn emit_notification(&self, notification: DaemonNotification) {
        drop(self.notifications.send(notification));
    }

    /// Announces list changes like a current Daemon. Without this the mock is
    /// an older one. Call it before `initialize`.
    pub fn announce_list_changes(&self) {
        self.list_notifications.store(true, Ordering::SeqCst);
    }

    /// Number of `workspace.list` and `session.list` requests so far.
    pub fn list_calls(&self) -> usize {
        self.list_calls.load(Ordering::SeqCst)
    }

    /// Holds the next `session.list` response until the test sends one.
    pub fn hold_session_list(
        &self,
    ) -> oneshot::Sender<Result<SessionListResult, DaemonClientError>> {
        self.session_list_responses.hold()
    }

    /// Supplies the recorded launch config for a Session.
    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    pub fn record_session_config(
        &self,
        id: String,
        config: zaino_protocol::SessionEffectiveConfig,
    ) {
        self.session_configs
            .lock()
            .expect("mock lock")
            .insert(id, config);
    }

    /// Returns every `session.progress.refresh` call received so far.
    pub fn progress_refresh_calls(&self) -> Vec<SessionGetParams> {
        self.progress_refresh_calls
            .lock()
            .map_or_else(|_| Vec::new(), |guard| guard.clone())
    }

    /// Returns every `session.progress.shown` Session list received so far.
    pub fn progress_shown_calls(&self) -> Vec<Vec<String>> {
        self.progress_shown_calls
            .lock()
            .map_or_else(|_| Vec::new(), |guard| guard.clone())
    }

    /// Replaces a Session's Session Progress payload.
    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    pub fn set_session_progress(
        &self,
        id: &str,
        progress: Option<zaino_protocol::SessionProgress>,
    ) {
        if let Some(session) = self
            .sessions
            .lock()
            .expect("mock lock")
            .iter_mut()
            .find(|session| session.id == id)
        {
            session.progress = progress;
        }
    }

    /// Advertises steering for a live test Session.
    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    pub fn set_steering(&self, id: &str) {
        if let Some(session) = self
            .sessions
            .lock()
            .expect("mock lock")
            .iter_mut()
            .find(|session| session.id == id)
        {
            session.supports_steer = true;
        }
    }

    /// Replaces a Session's Daemon-reported state.
    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    pub fn set_session_state(&self, id: &str, state: SessionStateKind) {
        if let Some(session) = self
            .sessions
            .lock()
            .expect("mock lock")
            .iter_mut()
            .find(|session| session.id == id)
        {
            session.state = state;
        }
    }

    /// Replaces a Session's last updated time.
    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    pub fn set_session_updated_at_ms(&self, id: &str, updated_at_ms: u64) {
        if let Some(session) = self
            .sessions
            .lock()
            .expect("mock lock")
            .iter_mut()
            .find(|session| session.id == id)
        {
            session.updated_at_ms = updated_at_ms;
        }
    }

    /// Supplies persisted Session history without sending a live notification.
    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    pub fn record_session_event(&self, event: zaino_protocol::SessionEventEnvelope) {
        if let Some(session) = self
            .sessions
            .lock()
            .expect("mock lock")
            .iter_mut()
            .find(|session| session.id == event.session_id && session.latest_seq <= event.seq)
        {
            session.latest_seq = event.seq;
            match &event.event {
                zaino_protocol::SessionEventKind::ModelModeChanged { model, mode } => {
                    session.model.clone_from(model);
                    session.mode.clone_from(mode);
                }
                zaino_protocol::SessionEventKind::StateChanged { state, error, .. } => {
                    session.state = *state;
                    session.error.clone_from(error);
                }
                zaino_protocol::SessionEventKind::ProgressChanged { progress } => {
                    session.progress = Some(progress.clone());
                }
                _ => {}
            }
        }
        self.session_events.lock().expect("mock lock").push(event);
    }

    /// Replaces the next `session.subscribe` replies with scripted pages.
    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    pub fn set_session_subscribe_pages(&self, pages: Vec<SessionSubscribeResult>) {
        *self.session_subscribe_pages.lock().expect("mock lock") = VecDeque::from(pages);
    }

    pub fn set_session_image(
        &self,
        session_id: impl Into<String>,
        image_id: impl Into<String>,
        media_type: zaino_protocol::ImageMediaType,
        bytes: Vec<u8>,
    ) {
        self.session_images
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                (session_id.into(), image_id.into()),
                Ok((media_type, bytes)),
            );
    }

    pub fn set_session_image_error(
        &self,
        session_id: impl Into<String>,
        image_id: impl Into<String>,
        reason: impl Into<String>,
    ) {
        self.session_images
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert((session_id.into(), image_id.into()), Err(reason.into()));
    }

    /// Returns every `session.subscribe` call received so far.
    pub fn session_subscribe_calls(&self) -> Vec<SessionSubscribeParams> {
        self.session_subscribe_calls
            .lock()
            .map_or_else(|_| Vec::new(), |guard| guard.clone())
    }

    /// Replaces the `packages.list` result.
    pub fn set_packages(&self, packages: PackagesListResult) {
        if let Ok(mut guard) = self.packages.lock() {
            *guard = packages;
        }
    }

    /// Replaces the `config.list` skill entries used for token counts.
    pub fn set_skill_entries(&self, entries: Vec<StoreEntrySummary>) {
        if let Ok(mut guard) = self.config_entries.lock() {
            guard.entries = entries;
        }
    }

    /// Holds the next polled `packages.list` call until its response is sent.
    pub fn hold_packages_list(
        &self,
    ) -> oneshot::Sender<Result<PackagesListResult, DaemonClientError>> {
        self.package_responses.hold()
    }

    /// Holds the next polled `packages.discover` call until its response is sent.
    pub fn hold_packages_discover(
        &self,
    ) -> oneshot::Sender<Result<PackagesDiscoverResult, DaemonClientError>> {
        self.discover_responses.hold()
    }

    /// Sets the next `packages.discover` result.
    pub fn set_discover_result(&self, result: Result<PackagesDiscoverResult, String>) {
        if let Ok(mut guard) = self.discover_result.lock() {
            *guard = result;
        }
    }

    /// Sets the next `packages.add` result.
    pub fn set_add_result(&self, result: PackagesAddResult) {
        if let Ok(mut guard) = self.add_result.lock() {
            *guard = result;
        }
    }

    /// Sets the next `packages.check_updates` result.
    pub fn set_check_updates_result(&self, result: PackagesCheckUpdatesResult) {
        if let Ok(mut guard) = self.check_updates_result.lock() {
            *guard = Ok(result);
        }
    }

    /// Sets the next `packages.check_updates` error.
    pub fn set_check_updates_error(&self, message: impl Into<String>) {
        if let Ok(mut guard) = self.check_updates_result.lock() {
            *guard = Err(MockRpcError {
                message: message.into(),
                data: None,
            });
        }
    }

    /// Sets the next `packages.update` result.
    pub fn set_update_result(&self, result: PackagesUpdateResult) {
        if let Ok(mut guard) = self.update_result.lock() {
            *guard = Ok(result);
        }
    }

    /// Sets the next `packages.update` error with optional structured JSON-RPC data.
    pub fn set_update_error(&self, message: impl Into<String>, data: Option<serde_json::Value>) {
        if let Ok(mut guard) = self.update_result.lock() {
            *guard = Err(MockRpcError {
                message: message.into(),
                data,
            });
        }
    }

    /// Sets the next `packages.remove` result.
    pub fn set_remove_result(&self, result: PackagesRemoveResult) {
        if let Ok(mut guard) = self.remove_result.lock() {
            *guard = Ok(result);
        }
    }

    /// Sets the next `packages.remove` error.
    pub fn set_remove_error(&self, message: impl Into<String>) {
        if let Ok(mut guard) = self.remove_result.lock() {
            *guard = Err(MockRpcError {
                message: message.into(),
                data: None,
            });
        }
    }

    /// Returns the recorded `packages.add` calls.
    pub fn add_calls(&self) -> Vec<PackagesAddParams> {
        self.add_calls.lock().map_or_default(|guard| guard.clone())
    }

    /// Returns the recorded `packages.update` calls.
    pub fn update_calls(&self) -> Vec<PackagesUpdateParams> {
        self.update_calls
            .lock()
            .map_or_default(|guard| guard.clone())
    }

    /// Returns the recorded `packages.remove` calls.
    pub fn remove_calls(&self) -> Vec<PackagesRemoveParams> {
        self.remove_calls
            .lock()
            .map_or_default(|guard| guard.clone())
    }

    /// Returns how many `packages.check_updates` calls ran.
    pub fn check_updates_calls(&self) -> usize {
        self.check_updates_calls
            .lock()
            .map_or_default(|guard| *guard)
    }
}

fn selection_not_advertised(kind: &str) -> DaemonClientError {
    DaemonClientError::Rpc {
        code: DOMAIN_ERROR,
        message: format!("Harness did not advertise the requested {kind}"),
        data: None,
    }
}

impl MockDaemonClient {
    fn check_usage_failure(&self) -> MockResponse<()> {
        if self.fail_usage.load(Ordering::SeqCst) {
            return Err(DaemonClientError::Transport {
                detail: "mock Usage request failed".into(),
            });
        }
        Ok(())
    }

    fn select_session_choice(
        &self,
        session_id: &str,
        choice: &str,
        model: bool,
    ) -> MockResponse<SessionDto> {
        let lock_error = |_| DaemonClientError::Transport {
            detail: "mock lock poisoned".into(),
        };
        let mut sessions = self.sessions.lock().map_err(lock_error)?;
        let kind = if model { "model" } else { "mode" };
        let session = sessions
            .iter_mut()
            .find(|session| session.id == session_id)
            .ok_or_else(|| selection_not_advertised(kind))?;
        let selection = if model {
            &mut session.model
        } else {
            &mut session.mode
        };
        let selected = selection
            .as_mut()
            .filter(|selection| selection.available.iter().any(|option| option.id == choice))
            .ok_or_else(|| selection_not_advertised(kind))?;
        selected.current_id = choice.into();
        session.latest_seq += 1;
        Ok(session.clone())
    }

    /// Configures `path` to require linked-worktree confirmation for `(common_dir, git_dir)`.
    #[cfg(test)]
    pub fn require_workspace_confirmation(
        &self,
        path: impl Into<String>,
        common_dir: impl Into<String>,
        git_dir: impl Into<String>,
    ) {
        self.workspace_confirmations
            .lock()
            .expect("mock lock")
            .insert(
                path.into(),
                MockWorkspaceConfirmation {
                    common_dir: common_dir.into(),
                    git_dir: git_dir.into(),
                    matches_workspace: None,
                },
            );
    }

    /// Configures `path` to require linked-worktree confirmation with a matching registered Workspace.
    #[cfg(test)]
    pub fn require_workspace_confirmation_with_match(
        &self,
        path: impl Into<String>,
        common_dir: impl Into<String>,
        git_dir: impl Into<String>,
        matches_workspace: zaino_protocol::MatchingWorkspaceRef,
    ) {
        self.workspace_confirmations
            .lock()
            .expect("mock lock")
            .insert(
                path.into(),
                MockWorkspaceConfirmation {
                    common_dir: common_dir.into(),
                    git_dir: git_dir.into(),
                    matches_workspace: Some(matches_workspace),
                },
            );
    }

    /// Holds the next `workspace.add` response until the returned sender resolves.
    #[cfg(test)]
    pub fn hold_workspace_add(&self) -> oneshot::Sender<MockResponse<WorkspaceAddResult>> {
        self.workspace_add_responses.hold()
    }

    /// Holds the next `session.create` response until the returned sender resolves.
    #[cfg(test)]
    pub fn hold_session_create(&self) -> oneshot::Sender<MockResponse<SessionCreateResult>> {
        self.session_create_responses.hold()
    }

    /// Holds the next `session.prompt` response until the returned sender resolves.
    #[cfg(test)]
    pub fn hold_session_prompt(&self) -> oneshot::Sender<MockResponse<SessionPromptResult>> {
        self.session_prompt_responses.hold()
    }

    /// Returns all recorded `workspace.add` parameter payloads.
    #[cfg(test)]
    pub fn workspace_add_calls(&self) -> Vec<WorkspaceAddParams> {
        self.workspace_add_calls.lock().expect("mock lock").clone()
    }

    /// Adds a Daemon-managed worktree Workspace to the mock registry.
    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    pub fn add_managed_worktree(
        &self,
        path: impl Into<String>,
        name: impl Into<String>,
        branch: impl Into<String>,
    ) -> WorkspaceDto {
        let mut guard = self.workspaces.lock().expect("mock lock");
        let id = format!("ws-{}", guard.len() + 1);
        let workspace = WorkspaceDto {
            id,
            path: path.into(),
            name: name.into(),
            branch: Some(branch.into()),
            created_at_ms: 0,
            managed_worktree: true,
            missing: false,
        };
        guard.push(workspace.clone());
        workspace
    }

    /// Makes `workspace.archive` refuse `workspace_id` until the caller confirms with `force`.
    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    pub fn require_workspace_archive_confirmation(
        &self,
        workspace_id: impl Into<String>,
        reason: impl Into<String>,
    ) {
        self.workspace_archive_confirmations
            .lock()
            .expect("mock lock")
            .insert(workspace_id.into(), reason.into());
    }

    /// Holds the next `workspace.archive` response until the returned sender resolves.
    pub fn hold_workspace_archive(&self) -> oneshot::Sender<MockResponse<()>> {
        self.workspace_archive_responses.hold()
    }

    /// Returns all recorded `workspace.archive` parameter payloads.
    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    pub fn workspace_archive_calls(&self) -> Vec<WorkspaceArchiveParams> {
        self.workspace_archive_calls
            .lock()
            .expect("mock lock")
            .clone()
    }

    /// Returns all recorded `workspace.cancel_operation` parameter payloads.
    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    pub fn workspace_cancel_calls(&self) -> Vec<WorkspaceOperation> {
        self.workspace_cancel_calls
            .lock()
            .expect("mock lock")
            .clone()
    }

    /// Sets `policy_rules_unenforced` on a mock Session DTO.
    #[cfg(test)]
    pub fn set_session_policy_rules_unenforced(&self, session_id: &str, unenforced: bool) {
        if let Some(session) = self
            .sessions
            .lock()
            .expect("mock lock")
            .iter_mut()
            .find(|session| session.id == session_id)
        {
            session.policy_rules_unenforced = unenforced;
        }
    }
}

impl DaemonClient for MockDaemonClient {
    fn report_focus(&self, focused: bool) -> ClientFuture<'_, ()> {
        Box::pin(async move {
            if let Ok(mut reports) = self.focus_reports.lock() {
                reports.push(focused);
            }
            Ok(())
        })
    }

    fn initialize(&self) -> ClientFuture<'_, InitializeResult> {
        Box::pin(async move {
            self.initialize_calls.fetch_add(1, Ordering::SeqCst);
            if let Ok(guard) = self.fail_initialize.lock()
                && let Some(reason) = guard.as_ref()
            {
                return Err(DaemonClientError::Connect {
                    url: "ws://127.0.0.1:7432".to_owned(),
                    detail: reason.clone(),
                });
            }
            Ok(InitializeResult {
                container: false,
                host_paths: std::collections::BTreeMap::new(),
                protocol_version: ProtocolVersion::CURRENT,
                daemon_proof: None,
                daemon_version: "0.1.0-mock".to_owned(),
                machine: Some("mock-machine".to_owned()),
                capabilities: DaemonCapabilities {
                    live_notifications: true,
                    agent_config: true,
                    skill_packages: true,
                    store_sync: true,
                    sessions: true,
                    lineups: true,
                    usage: false,
                    list_notifications: self.list_notifications.load(Ordering::SeqCst),
                    agent_images: true,
                    rich_views: true,
                    supported_harnesses: Vec::new(),
                },
            })
        })
    }

    fn daemon_status(&self) -> ClientFuture<'_, DaemonStatusResult> {
        Box::pin(async move {
            let guard = self
                .status
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            Ok(guard.clone())
        })
    }

    fn daemon_restart(&self) -> ClientFuture<'_, DaemonRestartResult> {
        Box::pin(async move {
            self.restart_calls.fetch_add(1, Ordering::SeqCst);
            let accepted = self.restart_accepted.lock().is_ok_and(|guard| *guard);
            Ok(DaemonRestartResult {
                accepted,
                message: if accepted {
                    "mock restart accepted".to_owned()
                } else {
                    "mock restart rejected".to_owned()
                },
            })
        })
    }

    fn daemon_shutdown(&self) -> ClientFuture<'_, DaemonShutdownResult> {
        Box::pin(async move {
            self.shutdown_calls.fetch_add(1, Ordering::SeqCst);
            Ok(DaemonShutdownResult { accepted: true })
        })
    }

    fn config_list(&self, _params: ConfigListParams) -> ClientFuture<'_, ConfigListResult> {
        Box::pin(async move {
            let guard = self
                .config_entries
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            Ok(guard.clone())
        })
    }

    fn config_read(&self, params: ConfigReadParams) -> ClientFuture<'_, ConfigReadResult> {
        Box::pin(async move {
            let content = self
                .config_contents
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?
                .get(&params.path)
                .cloned()
                .unwrap_or_default();
            Ok(ConfigReadResult {
                path: params.path,
                content,
            })
        })
    }

    fn config_adopt(&self, params: ConfigAdoptParams) -> ClientFuture<'_, ConfigAdoptResult> {
        Box::pin(async move {
            self.adopt_calls
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?
                .push(params.clone());
            Ok(ConfigAdoptResult {
                store_path: params.store_path,
                bytes_written: 0,
                skipped_secret_count: 0,
            })
        })
    }

    fn config_adopt_into_source(
        &self,
        params: ConfigAdoptParams,
    ) -> ClientFuture<'_, ConfigAdoptResult> {
        Box::pin(async move {
            self.adopt_into_source_calls
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?
                .push(params.clone());
            Ok(ConfigAdoptResult {
                store_path: params.store_path,
                bytes_written: 0,
                skipped_secret_count: 0,
            })
        })
    }

    fn config_regenerate(
        &self,
        params: ConfigRegenerateParams,
    ) -> ClientFuture<'_, ConfigRegenerateResult> {
        Box::pin(async move {
            self.regenerate_calls
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?
                .push(params);
            let guard =
                self.regenerate_result
                    .lock()
                    .map_err(|_| DaemonClientError::Transport {
                        detail: "mock lock poisoned".to_owned(),
                    })?;
            Ok(guard.clone())
        })
    }

    fn config_import_file(
        &self,
        params: ConfigImportFileParams,
    ) -> ClientFuture<'_, ConfigImportFileResult> {
        Box::pin(async move {
            self.import_calls
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?
                .push(params);
            let guard = self
                .import_result
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            Ok(guard.clone())
        })
    }

    fn effective_compute(
        &self,
        params: EffectiveComputeParams,
    ) -> ClientFuture<'_, EffectiveComputeResult> {
        Box::pin(async move {
            self.effective_calls
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?
                .push(params);
            let guard = self
                .effective_result
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            Ok(guard.clone())
        })
    }

    fn directories_suggest(
        &self,
        _params: DirectoriesSuggestParams,
    ) -> ClientFuture<'_, DirectoriesSuggestResult> {
        Box::pin(async move {
            self.suggest_calls.fetch_add(1, Ordering::SeqCst);
            let guard = self
                .suggestions
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            Ok(guard.clone())
        })
    }

    fn sync_status(&self) -> ClientFuture<'_, SyncStatusResult> {
        Box::pin(async move {
            self.sync_status_calls.fetch_add(1, Ordering::SeqCst);
            let guard = self
                .sync_status
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            Ok(guard.clone())
        })
    }

    fn sync_run(&self) -> ClientFuture<'_, SyncRunResult> {
        Box::pin(async move {
            self.sync_run_calls.fetch_add(1, Ordering::SeqCst);
            let guard = self
                .sync_run
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            match guard.clone() {
                MockSyncRun::Ok(result) => Ok(result),
                MockSyncRun::Err {
                    code,
                    message,
                    data,
                } => Err(DaemonClientError::Rpc {
                    code,
                    message,
                    data,
                }),
            }
        })
    }

    fn relay_manage(
        &self,
        action: zaino_protocol::relay::RelayAction,
    ) -> ClientFuture<'_, zaino_protocol::relay::RelaySettings> {
        use zaino_protocol::relay::{PairedClient, RelayAction, RelaySettings};
        Box::pin(async move {
            let uri = match action {
                RelayAction::List => None,
                RelayAction::Pair => Some("zaino://synthetic-invitation".into()),
                RelayAction::Revoke { client } => {
                    self.relay_revoked
                        .store(client == "synthetic", Ordering::SeqCst);
                    if self.lose_revoke_confirmation {
                        return Err(DaemonClientError::Transport {
                            detail: "Relay confirmation missing".into(),
                        });
                    }
                    None
                }
            };
            let clients = if self.relay_revoked.load(Ordering::SeqCst) {
                vec![]
            } else {
                vec![PairedClient {
                    id: "synthetic".into(),
                    name: zaino_protocol::ClientName::new("Laptop"),
                }]
            };
            Ok(RelaySettings { clients, uri })
        })
    }

    fn settings_get(&self) -> ClientFuture<'_, SettingsGetResult> {
        Box::pin(async move {
            let guard = self
                .settings
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            Ok(guard.clone())
        })
    }

    fn settings_update(&self, params: SettingsUpdateParams) -> ClientFuture<'_, SettingsGetResult> {
        Box::pin(async move {
            self.settings_update_calls.fetch_add(1, Ordering::SeqCst);
            if let Ok(mut guard) = self.last_settings_update.lock() {
                *guard = Some(params.clone());
            }
            let mut guard = self
                .settings
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            if let Some(show) = params.show_github_tickets {
                guard.show_github_tickets = show;
            }
            if let Some(machine) = params.machine {
                guard.machine = Some(machine);
            }
            if let Some(remote) = params.remote {
                guard.remote = remote;
            }
            if let Some(search_roots) = params.search_roots {
                guard.search_roots = search_roots;
            }
            if let Some(recent_directories) = params.recent_directories {
                guard.recent_directories = recent_directories;
            }
            Ok(guard.clone())
        })
    }

    fn packages_list(&self) -> ClientFuture<'_, PackagesListResult> {
        Box::pin(async move {
            if let Some(response) = self.package_responses.next().await {
                return response;
            }
            let guard = self
                .packages
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            Ok(guard.clone())
        })
    }

    fn packages_discover(
        &self,
        _params: PackagesDiscoverParams,
    ) -> ClientFuture<'_, PackagesDiscoverResult> {
        Box::pin(async move {
            if let Some(response) = self.discover_responses.next().await {
                return response;
            }
            let guard = self
                .discover_result
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            match guard.as_ref() {
                Ok(result) => Ok(result.clone()),
                Err(message) => Err(DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: message.clone(),
                    data: None,
                }),
            }
        })
    }

    fn packages_add(&self, params: PackagesAddParams) -> ClientFuture<'_, PackagesAddResult> {
        Box::pin(async move {
            if let Ok(mut calls) = self.add_calls.lock() {
                calls.push(params);
            }
            let guard = self
                .add_result
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            Ok(guard.clone())
        })
    }

    fn packages_check_updates(&self) -> ClientFuture<'_, PackagesCheckUpdatesResult> {
        Box::pin(async move {
            if let Ok(mut calls) = self.check_updates_calls.lock() {
                *calls += 1;
            }
            let guard =
                self.check_updates_result
                    .lock()
                    .map_err(|_| DaemonClientError::Transport {
                        detail: "mock lock poisoned".to_owned(),
                    })?;
            match guard.as_ref() {
                Ok(result) => Ok(result.clone()),
                Err(err) => Err(DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: err.message.clone(),
                    data: err.data.clone(),
                }),
            }
        })
    }

    fn packages_update(
        &self,
        params: PackagesUpdateParams,
    ) -> ClientFuture<'_, PackagesUpdateResult> {
        Box::pin(async move {
            if let Ok(mut calls) = self.update_calls.lock() {
                calls.push(params);
            }
            let guard = self
                .update_result
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            match guard.as_ref() {
                Ok(result) => Ok(result.clone()),
                Err(err) => Err(DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: err.message.clone(),
                    data: err.data.clone(),
                }),
            }
        })
    }

    fn packages_remove(
        &self,
        params: PackagesRemoveParams,
    ) -> ClientFuture<'_, PackagesRemoveResult> {
        Box::pin(async move {
            if let Ok(mut calls) = self.remove_calls.lock() {
                calls.push(params);
            }
            let guard = self
                .remove_result
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            match guard.as_ref() {
                Ok(result) => Ok(result.clone()),
                Err(err) => Err(DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: err.message.clone(),
                    data: err.data.clone(),
                }),
            }
        })
    }

    fn subscribe_notifications(&self) -> broadcast::Receiver<DaemonNotification> {
        self.notifications.subscribe()
    }

    fn heartbeat_list(&self) -> ClientFuture<'_, Vec<zaino_protocol::Heartbeat>> {
        Box::pin(async move {
            let guard = self
                .triggers
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            if let Some(message) = &guard.list_error {
                return Err(DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: message.clone(),
                    data: None,
                });
            }
            Ok(guard.heartbeats.clone())
        })
    }

    fn heartbeat_create(
        &self,
        params: zaino_protocol::HeartbeatCreate,
    ) -> ClientFuture<'_, zaino_protocol::Heartbeat> {
        Box::pin(async move {
            let mut guard = self
                .triggers
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            if let Some(message) = &guard.create_error {
                return Err(DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: message.clone(),
                    data: None,
                });
            }
            let item = zaino_protocol::Heartbeat {
                id: guard.alloc_id(),
                config: params,
                next_run: Some(1_800_000_000),
                runs: 0,
                pause_reason: None,
                usage_wait: None,
                created_by: None,
                title: None,
                pr_state: None,
                last_error: None,
                last_run: None,
            };
            guard.heartbeats.push(item.clone());
            Ok(item)
        })
    }

    fn heartbeat_update(
        &self,
        params: zaino_protocol::TriggerUpdate<zaino_protocol::HeartbeatCreate>,
    ) -> ClientFuture<'_, zaino_protocol::Heartbeat> {
        Box::pin(async move {
            let mut guard = self
                .triggers
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            if let Some(message) = &guard.create_error {
                return Err(DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: message.clone(),
                    data: None,
                });
            }
            let item = guard
                .heartbeats
                .iter_mut()
                .find(|entry| entry.id == params.id)
                .ok_or_else(|| DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: format!("Heartbeat {} not found", params.id),
                    data: None,
                })?;
            item.config = params.config;
            Ok(item.clone())
        })
    }

    fn schedule_list(&self) -> ClientFuture<'_, Vec<zaino_protocol::Schedule>> {
        Box::pin(async move {
            let guard = self
                .triggers
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            if let Some(message) = &guard.list_error {
                return Err(DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: message.clone(),
                    data: None,
                });
            }
            Ok(guard.schedules.clone())
        })
    }

    fn schedule_create(
        &self,
        params: zaino_protocol::ScheduleCreate,
    ) -> ClientFuture<'_, zaino_protocol::Schedule> {
        Box::pin(async move {
            let mut guard = self
                .triggers
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            if let Some(message) = &guard.create_error {
                return Err(DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: message.clone(),
                    data: None,
                });
            }
            let item = zaino_protocol::Schedule {
                id: guard.alloc_id(),
                config: params,
                next_run: Some(1_800_000_000),
                runs: 0,
                pause_reason: None,
                usage_wait: None,
                created_by: None,
                title: None,
                pr_state: None,
                last_error: None,
                last_run: None,
            };
            guard.schedules.push(item.clone());
            Ok(item)
        })
    }

    fn schedule_update(
        &self,
        params: zaino_protocol::TriggerUpdate<zaino_protocol::ScheduleCreate>,
    ) -> ClientFuture<'_, zaino_protocol::Schedule> {
        Box::pin(async move {
            let mut guard = self
                .triggers
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            if let Some(message) = &guard.create_error {
                return Err(DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: message.clone(),
                    data: None,
                });
            }
            let item = guard
                .schedules
                .iter_mut()
                .find(|entry| entry.id == params.id)
                .ok_or_else(|| DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: format!("Schedule {} not found", params.id),
                    data: None,
                })?;
            item.config = params.config;
            Ok(item.clone())
        })
    }

    fn schedule_request_list(&self) -> ClientFuture<'_, Vec<zaino_protocol::ScheduleRequest>> {
        Box::pin(async move {
            let guard = self
                .triggers
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            if let Some(message) = &guard.list_error {
                return Err(DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: message.clone(),
                    data: None,
                });
            }
            Ok(guard.schedule_requests.clone())
        })
    }

    fn schedule_request_approve(
        &self,
        params: zaino_protocol::ScheduleRequestApprove,
    ) -> ClientFuture<'_, zaino_protocol::Schedule> {
        Box::pin(async move {
            let mut guard = self
                .triggers
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            if let Some(message) = &guard.request_error {
                return Err(DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: message.clone(),
                    data: None,
                });
            }
            let idx = guard
                .schedule_requests
                .iter()
                .position(|req| req.id == params.id)
                .ok_or_else(|| DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: "Schedule request not found".to_owned(),
                    data: None,
                })?;
            if guard.schedule_requests[idx].content_hash != params.content_hash {
                return Err(DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: "Schedule request content changed".to_owned(),
                    data: None,
                });
            }
            let req = guard.schedule_requests.remove(idx);
            let item = zaino_protocol::Schedule {
                id: guard.alloc_id(),
                config: req.config,
                next_run: Some(1_800_000_000),
                runs: 0,
                pause_reason: None,
                usage_wait: None,
                created_by: Some(req.requested_by),
                title: None,
                pr_state: None,
                last_error: None,
                last_run: None,
            };
            guard.schedules.push(item.clone());
            Ok(item)
        })
    }

    fn schedule_request_deny(&self, id: String) -> ClientFuture<'_, ()> {
        Box::pin(async move {
            let mut guard = self
                .triggers
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            if let Some(message) = &guard.request_error {
                return Err(DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: message.clone(),
                    data: None,
                });
            }
            guard.schedule_requests.retain(|req| req.id != id);
            Ok(())
        })
    }

    fn pr_watch_list(&self) -> ClientFuture<'_, Vec<zaino_protocol::PrWatch>> {
        Box::pin(async move {
            let guard = self
                .triggers
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            if let Some(message) = &guard.list_error {
                return Err(DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: message.clone(),
                    data: None,
                });
            }
            Ok(guard.pr_watches.clone())
        })
    }

    fn pr_watch_create(
        &self,
        params: zaino_protocol::PrWatchCreate,
    ) -> ClientFuture<'_, zaino_protocol::PrWatch> {
        Box::pin(async move {
            let mut guard = self
                .triggers
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            if let Some(message) = &guard.create_error {
                return Err(DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: message.clone(),
                    data: None,
                });
            }
            let item = zaino_protocol::PrWatch {
                id: guard.alloc_id(),
                config: params,
                next_run: Some(1_800_000_000),
                runs: 0,
                pause_reason: None,
                usage_wait: None,
                created_by: None,
                title: None,
                pr_state: None,
                last_error: None,
                last_run: None,
            };
            guard.pr_watches.push(item.clone());
            Ok(item)
        })
    }

    fn pr_watch_update(
        &self,
        params: zaino_protocol::TriggerUpdate<zaino_protocol::PrWatchCreate>,
    ) -> ClientFuture<'_, zaino_protocol::PrWatch> {
        Box::pin(async move {
            let mut guard = self
                .triggers
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            if let Some(message) = &guard.create_error {
                return Err(DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: message.clone(),
                    data: None,
                });
            }
            let item = guard
                .pr_watches
                .iter_mut()
                .find(|entry| entry.id == params.id)
                .ok_or_else(|| DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: format!("PR Watch {} not found", params.id),
                    data: None,
                })?;
            item.config = params.config;
            Ok(item.clone())
        })
    }

    fn trigger_action(
        &self,
        kind: super::TriggerKind,
        id: String,
        action: super::TriggerAction,
    ) -> ClientFuture<'_, ()> {
        use super::{TriggerAction, TriggerKind};
        Box::pin(async move {
            let mut guard = self
                .triggers
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            match (kind, action) {
                (TriggerKind::Heartbeat, TriggerAction::Delete) => {
                    guard.heartbeats.retain(|e| e.id != id);
                    guard.histories.remove(&(kind, id));
                }
                (TriggerKind::Schedule, TriggerAction::Delete) => {
                    guard.schedules.retain(|e| e.id != id);
                    guard.histories.remove(&(kind, id));
                }
                (TriggerKind::PrWatch, TriggerAction::Delete) => {
                    guard.pr_watches.retain(|e| e.id != id);
                    guard.histories.remove(&(kind, id));
                }
                (TriggerKind::Heartbeat, TriggerAction::Pause) => {
                    if let Some(e) = guard.heartbeats.iter_mut().find(|e| e.id == id) {
                        e.pause_reason = Some("manual".to_owned());
                    }
                }
                (TriggerKind::Heartbeat, TriggerAction::Resume) => {
                    if let Some(e) = guard.heartbeats.iter_mut().find(|e| e.id == id) {
                        e.pause_reason = None;
                    }
                }
                (TriggerKind::Schedule, TriggerAction::Pause) => {
                    if let Some(e) = guard.schedules.iter_mut().find(|e| e.id == id) {
                        e.pause_reason = Some("manual".to_owned());
                    }
                }
                (TriggerKind::Schedule, TriggerAction::Resume) => {
                    if let Some(e) = guard.schedules.iter_mut().find(|e| e.id == id) {
                        e.pause_reason = None;
                    }
                }
                (TriggerKind::PrWatch, TriggerAction::Pause) => {
                    if let Some(e) = guard.pr_watches.iter_mut().find(|e| e.id == id) {
                        e.pause_reason = Some("manual".to_owned());
                    }
                }
                (TriggerKind::PrWatch, TriggerAction::Resume) => {
                    if let Some(e) = guard.pr_watches.iter_mut().find(|e| e.id == id) {
                        e.pause_reason = None;
                    }
                }
            }
            Ok(())
        })
    }

    fn trigger_history(
        &self,
        kind: super::TriggerKind,
        id: String,
    ) -> ClientFuture<'_, Vec<zaino_protocol::HeartbeatRun>> {
        Box::pin(async move {
            let (gate, runs) = {
                let guard = self
                    .triggers
                    .lock()
                    .map_err(|_| DaemonClientError::Transport {
                        detail: "mock lock poisoned".to_owned(),
                    })?;
                (
                    guard.history_gate.clone(),
                    guard
                        .histories
                        .get(&(kind, id))
                        .cloned()
                        .unwrap_or_default(),
                )
            };
            if let Some(gate) = gate {
                gate.notified().await;
            }
            Ok(runs)
        })
    }

    fn workspace_add(&self, params: WorkspaceAddParams) -> ClientFuture<'_, WorkspaceAddResult> {
        Box::pin(async move {
            self.workspace_add_calls
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?
                .push(params.clone());
            if let Some(controlled) = self.workspace_add_responses.next().await {
                return controlled;
            }
            let confirmation = self
                .workspace_confirmations
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?
                .get(&params.path)
                .cloned();
            if let Some(confirm) = confirmation
                && params.confirmed_common_dir.as_deref() != Some(confirm.common_dir.as_str())
            {
                let reason = "This checkout is a linked worktree of another repository. Confirm its Git common directory to add it.".to_owned();
                let data =
                    serde_json::to_value(zaino_protocol::WorkspaceAddErrorData::ConfirmCommonDir {
                        common_dir: confirm.common_dir,
                        git_dir: confirm.git_dir,
                        path: params.path,
                        reason: reason.clone(),
                        matches_workspace: confirm.matches_workspace,
                    })
                    .ok();
                return Err(DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: reason,
                    data,
                });
            }
            let mut guard = self
                .workspaces
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            if let Some(existing) = guard.iter().find(|w| w.path == params.path).cloned() {
                return Ok(WorkspaceAddResult {
                    workspace: existing,
                });
            }
            let id = format!("ws-{}", guard.len() + 1);
            let name = std::path::Path::new(&params.path)
                .file_name()
                .map_or_else(|| params.path.clone(), |n| n.to_string_lossy().into_owned());
            let ws = WorkspaceDto {
                id,
                path: params.path,
                name,
                branch: Some("main".to_owned()),
                created_at_ms: 0,
                managed_worktree: false,
                missing: false,
            };
            guard.push(ws.clone());
            Ok(WorkspaceAddResult { workspace: ws })
        })
    }

    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    fn lineup_list(&self) -> ClientFuture<'_, LineupListResult> {
        Box::pin(async move { Ok(self.lineups.lock().expect("mock lock").clone()) })
    }

    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    fn approve(&self, ids: Vec<String>) -> ClientFuture<'_, zaino_protocol::ConfigApproveResult> {
        Box::pin(async move {
            let mut pending = self.pending.lock().expect("mock lock");
            if ids
                .iter()
                .any(|id| !pending.iter().any(|entry| &entry.id == id))
            {
                return Err(DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: "Unknown approval".into(),
                    data: None,
                });
            }
            pending.retain(|entry| !ids.contains(&entry.id));
            Ok(zaino_protocol::ConfigApproveResult {
                approved: ids.len(),
                pending_approvals: pending.clone(),
            })
        })
    }

    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    fn rtk(&self, action: super::RtkAction) -> ClientFuture<'_, zaino_protocol::RtkStatus> {
        Box::pin(async move {
            let mut status = self.rtk.lock().expect("mock lock");
            match action {
                super::RtkAction::Status => {}
                super::RtkAction::InstallConfirmed => {
                    self.install_calls.fetch_add(1, Ordering::SeqCst);
                    status.version = Some("rtk fixture".to_owned());
                }
                super::RtkAction::Wire => status.wired = true,
            }
            Ok(status.clone())
        })
    }

    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    fn usage_get(&self) -> ClientFuture<'_, UsageGetResult> {
        Box::pin(async move {
            self.check_usage_failure()?;
            Ok(self.usage.lock().expect("mock lock").clone())
        })
    }

    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    fn usage_refresh(&self, params: UsageRefreshParams) -> ClientFuture<'_, UsageGetResult> {
        Box::pin(async move {
            self.check_usage_failure()?;
            let mut observed = self.usage.lock().expect("mock lock");
            let after = self.usage_after_refresh.lock().expect("mock lock");
            let id = params.harness.as_str();
            if let Some(snapshot) = after.harnesses.get(id) {
                observed.harnesses.insert(id.into(), snapshot.clone());
            }
            Ok(observed.clone())
        })
    }

    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    fn lineup_activate(&self, params: LineupActivateParams) -> ClientFuture<'_, LineupListResult> {
        Box::pin(async move {
            let mut lineups = self.lineups.lock().expect("mock lock");
            let refusal = self.lineup_refusal.lock().expect("mock lock");
            if let Some(message) = refusal.as_deref() {
                return Err(DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: message.to_owned(),
                    data: None,
                });
            }
            if !lineups.lineups.iter().any(|lineup| lineup.id == params.id) {
                return Err(DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: "unknown Lineup".to_owned(),
                    data: None,
                });
            }
            lineups.active_id = Some(params.id);
            self.emit_notification(DaemonNotification::LineupChanged);
            Ok(lineups.clone())
        })
    }

    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    fn lineup_update(&self, params: LineupUpdateParams) -> ClientFuture<'_, LineupListResult> {
        Box::pin(async move {
            let result = {
                let mut lineups = self.lineups.lock().expect("mock lock");
                let Some(lineup) = lineups
                    .lineups
                    .iter_mut()
                    .find(|lineup| lineup.id == params.id)
                else {
                    return Err(DaemonClientError::Rpc {
                        code: DOMAIN_ERROR,
                        message: format!("unknown Lineup `{}`", params.id),
                        data: None,
                    });
                };
                let Some(assignment) = lineup.roles.get_mut(&params.role) else {
                    return Err(DaemonClientError::Rpc {
                        code: DOMAIN_ERROR,
                        message: format!("Lineup `{}` has no Role `{}`", params.id, params.role),
                        data: None,
                    });
                };
                *assignment = LineupAssignmentDto {
                    harness: params.harness.clone(),
                    model: params
                        .model
                        .as_deref()
                        .map(str::trim)
                        .filter(|model| !model.is_empty())
                        .map(str::to_owned),
                };
                lineups.clone()
            };
            self.emit_notification(DaemonNotification::ConfigChanged(
                zaino_protocol::ConfigChangedNotification {
                    paths: vec![format!("lineups/{}.toml", params.id)],
                    reason: "lineup.update".to_owned(),
                },
            ));
            Ok(result)
        })
    }

    fn workspace_diff(
        &self,
        _params: zaino_protocol::WorkspaceDiffParams,
    ) -> ClientFuture<'_, Vec<zaino_protocol::DiffFile>> {
        self.diff_calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            Ok(self
                .diffs
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".into(),
                })?
                .iter()
                .map(|d| d.file.clone())
                .collect())
        })
    }

    fn file_diff(
        &self,
        params: zaino_protocol::FileDiffParams,
    ) -> ClientFuture<'_, zaino_protocol::FileDiff> {
        self.patch_calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            if let Some(reason) = self
                .fail_file_diff
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".into(),
                })?
                .clone()
            {
                return Err(DaemonClientError::Transport { detail: reason });
            }
            self.diffs
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".into(),
                })?
                .iter()
                .find(|d| d.file.path == params.path)
                .map(|d| zaino_protocol::FileDiff {
                    file: d.file.clone(),
                    patch: d.patch.clone(),
                    sizes: d.sizes,
                })
                .ok_or_else(|| DaemonClientError::Transport {
                    detail: "missing patch".into(),
                })
        })
    }

    fn workspace_list(&self) -> ClientFuture<'_, WorkspaceListResult> {
        Box::pin(async move {
            self.list_calls.fetch_add(1, Ordering::SeqCst);
            let guard = self
                .workspaces
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            Ok(WorkspaceListResult {
                workspaces: guard.clone(),
            })
        })
    }

    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    fn workspace_archive(&self, params: WorkspaceArchiveParams) -> ClientFuture<'_, ()> {
        Box::pin(async move {
            self.workspace_archive_calls
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?
                .push(params.clone());
            if let Some(controlled) = self.workspace_archive_responses.next().await {
                return controlled;
            }
            let mut guard = self.workspaces.lock().expect("mock lock");
            let Some(index) = guard
                .iter()
                .position(|workspace| workspace.id == params.workspace_id)
            else {
                return Err(DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: format!("workspace `{}` not found", params.workspace_id),
                    data: None,
                });
            };
            if !guard[index].managed_worktree {
                return Err(DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: "workspace is not a Daemon-managed worktree".to_owned(),
                    data: None,
                });
            }
            if !params.force
                && let Some(reason) = self
                    .workspace_archive_confirmations
                    .lock()
                    .expect("mock lock")
                    .get(&params.workspace_id)
                    .cloned()
            {
                return Err(DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: reason,
                    data: None,
                });
            }
            let archived = guard.remove(index);
            drop(guard);
            for session in self.sessions.lock().expect("mock lock").iter_mut() {
                if session.workspace_id == archived.id {
                    session.archived = true;
                }
            }
            self.emit_notification(DaemonNotification::WorkspaceChanged(
                WorkspaceChangedNotification {
                    operation_id: None,
                    workspace_id: archived.id.clone(),
                    workspace: Some(archived),
                    archived: true,
                    error: None,
                },
            ));
            Ok(())
        })
    }

    fn workspace_cancel_operation(&self, params: WorkspaceOperation) -> ClientFuture<'_, ()> {
        Box::pin(async move {
            self.workspace_cancel_calls
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?
                .push(params);
            Ok(())
        })
    }

    fn session_create(&self, params: SessionCreateParams) -> ClientFuture<'_, SessionCreateResult> {
        Box::pin(async move {
            if let Some(controlled) = self.session_create_responses.next().await {
                return controlled;
            }
            let failure = self
                .session_create_error
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?
                .clone();
            if let Some(error) = failure {
                return Err(DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: error.message,
                    data: error.data,
                });
            }
            let mut guard = self
                .sessions
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            let id = format!("sess-{}", guard.len() + 1);
            let session = SessionDto {
                branch: None,
                project: None,
                supports_steer: false,
                progress: None,
                mode: None,
                id,
                workspace_id: params.workspace_id,
                harness: params.harness,
                lineup_id: None,
                model: params
                    .model
                    .map(|current_id| zaino_protocol::SessionSelection {
                        current_id,
                        current_name: None,
                        available: Vec::new(),
                    }),
                role: params.role,
                title: params.title,
                state: SessionStateKind::Idle,
                error: None,
                read_only: false,
                read_only_reason: None,
                archived: false,
                policy_rules_unenforced: false,
                latest_seq: 0,
                created_at_ms: 0,
                updated_at_ms: 0,
            };
            guard.push(session.clone());
            Ok(SessionCreateResult { session })
        })
    }

    fn session_list(&self, params: SessionListParams) -> ClientFuture<'_, SessionListResult> {
        Box::pin(async move {
            self.list_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(controlled) = self.session_list_responses.next().await {
                return controlled;
            }
            let guard = self
                .sessions
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            let sessions = guard
                .iter()
                .filter(|s| params.include_archived || !s.archived)
                .filter(|s| {
                    params
                        .workspace_id
                        .as_ref()
                        .is_none_or(|ws| ws == &s.workspace_id)
                })
                .cloned()
                .collect();
            let model_catalogs = self
                .model_catalogs
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?
                .clone();
            Ok(SessionListResult {
                sessions,
                model_catalogs,
            })
        })
    }

    fn session_get(&self, params: SessionGetParams) -> ClientFuture<'_, SessionGetResult> {
        Box::pin(async move {
            let guard = self
                .sessions
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            let session = guard
                .iter()
                .find(|s| s.id == params.session_id)
                .cloned()
                .ok_or_else(|| DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: format!("session `{}` not found", params.session_id),
                    data: None,
                })?;
            Ok(SessionGetResult { session })
        })
    }

    fn complete_paths(
        &self,
        params: zaino_protocol::CompletePathsParams,
    ) -> ClientFuture<'_, zaino_protocol::CompletePathsResult> {
        Box::pin(async move {
            if let Some(reason) = self
                .fail_complete_paths
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".into(),
                })?
                .clone()
            {
                return Err(DaemonClientError::Transport { detail: reason });
            }
            let paths = self
                .workspace_paths
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".into(),
                })?
                .iter()
                .filter(|path| {
                    params
                        .query
                        .as_ref()
                        .is_some_and(|query| path.contains(query))
                })
                .map(|path| zaino_protocol::PathCompletion {
                    path: path.clone(),
                    kind: zaino_protocol::PathKind::File,
                })
                .collect();
            Ok(zaino_protocol::CompletePathsResult { paths })
        })
    }

    fn session_upload(
        &self,
        chunk: zaino_protocol::upload::Chunk,
    ) -> ClientFuture<'_, zaino_protocol::upload::Receipt> {
        Box::pin(async move {
            use base64::Engine as _;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(chunk.data)
                .map_err(|e| DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: e.to_string(),
                    data: None,
                })?;
            assert!(bytes.len() <= 256 * 1024);
            Ok(zaino_protocol::upload::Receipt {
                path: (chunk.offset + bytes.len() == chunk.total)
                    .then(|| "/mock/attachment".to_owned()),
            })
        })
    }

    fn session_prompt(&self, params: SessionPromptParams) -> ClientFuture<'_, SessionPromptResult> {
        Box::pin(async move {
            if let Ok(mut calls) = self.session_prompt_calls.lock() {
                calls.push(params.clone());
            }
            if let Some(response) = self.session_prompt_responses.next().await {
                return response;
            }
            let mut guard = self
                .sessions
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            let session = guard
                .iter_mut()
                .find(|s| s.id == params.session_id)
                .ok_or_else(|| DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: format!("session `{}` not found", params.session_id),
                    data: None,
                })?;
            if params.mode != zaino_protocol::PromptMode::Immediate
                && matches!(
                    session.state,
                    SessionStateKind::Running
                        | SessionStateKind::WaitingForReply
                        | SessionStateKind::NeedsYou
                )
            {
                return Ok(SessionPromptResult {
                    session: session.clone(),
                });
            }
            session.state = SessionStateKind::WaitingForReply;
            session.latest_seq += 1;
            let event = zaino_protocol::SessionEventEnvelope {
                session_id: session.id.clone(),
                seq: session.latest_seq,
                timestamp_ms: 0,
                event: zaino_protocol::SessionEventKind::PromptSubmitted {
                    text: zaino_protocol::upload::timeline_text(&params.text, &params.attachments),
                    prompt_id: params.prompt_id,
                },
            };
            let session = session.clone();
            drop(guard);
            self.record_session_event(event.clone());
            self.emit_notification(DaemonNotification::SessionEvent(event));
            Ok(SessionPromptResult { session })
        })
    }

    fn session_cancel(&self, params: SessionCancelParams) -> ClientFuture<'_, SessionCancelResult> {
        Box::pin(async move {
            let mut guard = self
                .sessions
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            let session = guard
                .iter_mut()
                .find(|s| s.id == params.session_id)
                .ok_or_else(|| DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: format!("session `{}` not found", params.session_id),
                    data: None,
                })?;
            session.state = SessionStateKind::Idle;
            session.latest_seq += 1;
            if let Some(progress) = &mut session.progress {
                progress.step = None;
            }
            Ok(SessionCancelResult {
                session: session.clone(),
            })
        })
    }

    fn session_set_model(
        &self,
        params: SessionSetModelParams,
    ) -> ClientFuture<'_, SessionSetModelResult> {
        Box::pin(async move {
            self.select_session_choice(&params.session_id, &params.model_id, true)
                .map(|session| SessionSetModelResult { session })
        })
    }

    fn session_set_mode(
        &self,
        params: SessionSetModeParams,
    ) -> ClientFuture<'_, SessionSetModeResult> {
        Box::pin(async move {
            self.select_session_choice(&params.session_id, &params.mode_id, false)
                .map(|session| SessionSetModeResult { session })
        })
    }

    fn session_permission(
        &self,
        params: SessionPermissionParams,
    ) -> ClientFuture<'_, SessionPermissionResult> {
        Box::pin(async move {
            if let Ok(mut calls) = self.session_permission_calls.lock() {
                calls.push(params.clone());
            }
            if let Ok(mut error) = self.session_permission_error.lock()
                && let Some(message) = error.take()
            {
                return Err(DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message,
                    data: None,
                });
            }
            let mut guard = self
                .sessions
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            let session = guard
                .iter_mut()
                .find(|s| s.id == params.session_id)
                .ok_or_else(|| DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: format!("session `{}` not found", params.session_id),
                    data: None,
                })?;
            session.state = SessionStateKind::Running;
            Ok(SessionPermissionResult {
                session: session.clone(),
            })
        })
    }

    fn session_archive(
        &self,
        params: SessionArchiveParams,
    ) -> ClientFuture<'_, SessionArchiveResult> {
        Box::pin(async move {
            let mut guard = self
                .sessions
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            let session = guard
                .iter_mut()
                .find(|s| s.id == params.session_id)
                .ok_or_else(|| DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: format!("session `{}` not found", params.session_id),
                    data: None,
                })?;
            session.archived = true;
            session.state = SessionStateKind::Idle;
            Ok(SessionArchiveResult {
                session: session.clone(),
            })
        })
    }

    fn session_subscribe(
        &self,
        params: SessionSubscribeParams,
    ) -> ClientFuture<'_, SessionSubscribeResult> {
        Box::pin(async move {
            self.session_subscribe_calls
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?
                .push(params.clone());
            if let Some(page) = self
                .session_subscribe_pages
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?
                .pop_front()
            {
                return Ok(page);
            }
            let guard = self
                .sessions
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            let session = guard
                .iter()
                .find(|s| s.id == params.session_id)
                .cloned()
                .ok_or_else(|| DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: format!("session `{}` not found", params.session_id),
                    data: None,
                })?;
            let events: Vec<_> = self
                .session_events
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".into(),
                })?
                .iter()
                .filter(|event| {
                    event.session_id == params.session_id
                        && event.seq > params.after_seq.unwrap_or(0)
                })
                .cloned()
                .collect();
            let latest_seq = events.last().map_or(session.latest_seq, |event| event.seq);
            Ok(SessionSubscribeResult {
                effective_config: self
                    .session_configs
                    .lock()
                    .map_err(|_| DaemonClientError::Transport {
                        detail: "mock lock poisoned".into(),
                    })?
                    .get(&params.session_id)
                    .cloned(),
                session,
                events,
                latest_seq,
                has_more: false,
            })
        })
    }

    /// Set the manual Ticket binding.
    fn session_image_read(
        &self,
        params: zaino_protocol::SessionImageReadParams,
    ) -> ClientFuture<'_, zaino_protocol::SessionImageReadResult> {
        use base64::Engine as _;
        let entry = self
            .session_images
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&(params.session_id.clone(), params.image_id.clone()))
            .cloned();
        Box::pin(async move {
            // Mirror the WebSocket deadline so GPUI-only executors fail here too.
            drop(tokio::time::sleep(std::time::Duration::ZERO));
            let Some(entry) = entry else {
                return Err(DaemonClientError::Transport {
                    detail: "Image file not found.".to_owned(),
                });
            };
            let (media_type, bytes) =
                entry.map_err(|detail| DaemonClientError::Transport { detail })?;
            let total = bytes.len() as u64;
            let start = usize::try_from(params.offset)
                .unwrap_or(bytes.len())
                .min(bytes.len());
            let max_len = usize::try_from(params.length)
                .unwrap_or(zaino_protocol::MAX_IMAGE_CHUNK_BYTES)
                .min(zaino_protocol::MAX_IMAGE_CHUNK_BYTES);
            let end = start.saturating_add(max_len).min(bytes.len());
            let chunk = &bytes[start..end];
            Ok(zaino_protocol::SessionImageReadResult {
                image_id: params.image_id,
                name: format!("image.{}", media_type.extension()),
                media_type,
                byte_len: total,
                offset: params.offset,
                data_base64: base64::engine::general_purpose::STANDARD.encode(chunk),
                has_more: (end as u64) < total,
            })
        })
    }

    fn session_progress_pin(
        &self,
        params: zaino_protocol::PinProgressParams,
    ) -> ClientFuture<'_, RefreshProgressResult> {
        Box::pin(async move {
            if params.ticket.is_some() && self.unknown_ticket.load(Ordering::SeqCst) {
                return Err(DaemonClientError::Rpc {
                    code: zaino_protocol::UNKNOWN_TICKET,
                    message: "Unknown Ticket".into(),
                    data: None,
                });
            }
            let binding = params
                .ticket
                .as_deref()
                .and_then(zaino_protocol::parse_ticket_reference)
                .map(|(repo, number)| zaino_protocol::TicketBinding {
                    repo: repo.unwrap_or("octo/project").into(),
                    number,
                    source: zaino_protocol::BindingSource::Pin,
                });
            let progress = zaino_protocol::SessionProgress {
                binding,
                pinned: true,
                ..Default::default()
            };
            self.set_session_progress(&params.session_id, Some(progress.clone()));
            Ok(RefreshProgressResult {
                progress: Some(progress),
            })
        })
    }

    /// Remove the manual Ticket binding.
    fn session_progress_unpin(
        &self,
        params: SessionGetParams,
    ) -> ClientFuture<'_, RefreshProgressResult> {
        Box::pin(async move {
            let progress = zaino_protocol::SessionProgress::default();

            self.set_session_progress(&params.session_id, Some(progress.clone()));
            Ok(RefreshProgressResult {
                progress: Some(progress),
            })
        })
    }

    fn session_progress_refresh(
        &self,
        params: SessionGetParams,
    ) -> ClientFuture<'_, RefreshProgressResult> {
        Box::pin(async move {
            self.progress_refresh_calls
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?
                .push(params.clone());
            let progress = self
                .sessions
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?
                .iter()
                .find(|session| session.id == params.session_id)
                .and_then(|session| session.progress.clone());
            Ok(RefreshProgressResult { progress })
        })
    }

    fn session_progress_shown(&self, params: ShownSessionsParams) -> ClientFuture<'_, ()> {
        Box::pin(async move {
            self.progress_shown_calls
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?
                .push(params.session_ids);
            Ok(())
        })
    }
}
