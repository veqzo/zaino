//! JSON-RPC 2.0 method dispatch and Phase 1 Daemon RPC handlers.

pub(super) mod completion;
mod config;
mod lineup;
mod packages;
mod rtk;
pub(super) mod session;
mod status;
pub(super) mod workspace;

use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use zaino_config::MachineName;
use zaino_protocol::{
    ConfigChangedNotification, DaemonAuth, DaemonShutdownResult, JSONRPC_VERSION, JsonRpcError,
    JsonRpcNotification, JsonRpcRequest, JsonRpcResponse, Method, NOTIFY_CONFIG_CHANGED,
    NOTIFY_PACKAGES_CHANGED, NOTIFY_SYNC_STATUS_CHANGED, PackagesChangedNotification,
    SyncStatusChangedNotification,
};

use crate::git::with_git_cancellation;
use crate::identity::{read_env_machine, resolve_machine_identity};
use crate::paths::DaemonPaths;
use crate::session::SessionManager;
use crate::workspace::WorkspaceManager;

use config::{
    handle_config_adopt, handle_config_adopt_into_source, handle_config_approve,
    handle_config_import_file, handle_config_list, handle_config_read, handle_config_regenerate,
};
use packages::{
    handle_packages_add, handle_packages_check_updates, handle_packages_discover,
    handle_packages_list, handle_packages_remove, handle_packages_update,
};
use session::{
    handle_session_archive, handle_session_cancel, handle_session_create, handle_session_get,
    handle_session_image_read, handle_session_list, handle_session_permission,
    handle_session_prompt, handle_session_set_mode, handle_session_set_model,
    handle_session_subscribe,
};
use status::{
    handle_daemon_restart, handle_daemon_status, handle_directories_suggest,
    handle_effective_compute, handle_initialize, handle_settings_get, handle_settings_update,
    handle_sync_run, handle_sync_status,
};
use workspace::{handle_workspace_add, handle_workspace_list};

#[derive(Clone)]
pub(crate) struct ServerState {
    pub(super) relay_peer: Option<super::relay::PairedPeer>,
    pub(super) connections: super::Connections,
    pub(super) uploads: Arc<Mutex<Vec<crate::session::upload::Transfer>>>,
    pub(super) completions: completion::Completions,
    pub(super) orchestration: Arc<super::orchestration::Tools>,
    pub(crate) container_paths: Option<Arc<std::collections::BTreeMap<String, String>>>,
    pub(super) heartbeats: super::heartbeat::Handle,
    pub(crate) usage: Arc<crate::usage::UsageManager>,
    pub(crate) auth: DaemonAuth,
    pub(crate) paths: DaemonPaths,
    pub(crate) env_role: Option<String>,
    pub(crate) notifications: crate::notify::Notifier,
    pub(crate) shutdown: CancellationToken,
    pub(crate) rtk_probes: Arc<tokio::sync::RwLock<()>>,
    pub(crate) mutation_lock: Arc<Mutex<()>>,
    pub(crate) workspace_jobs: Arc<workspace::WorkspaceJobs>,
    pub(crate) workspaces: Arc<WorkspaceManager>,
    pub(crate) sessions: Arc<SessionManager>,
}

#[derive(Clone, Default)]
pub(crate) struct ClientInfo {
    pub(super) capabilities: Option<zaino_protocol::ClientCapabilities>,
    pub(super) name: Option<String>,
}

#[expect(
    clippy::cognitive_complexity,
    reason = "The exhaustive method table keeps each RPC beside its handler for review"
)]
#[deny(clippy::wildcard_enum_match_arm)]
pub(crate) async fn dispatch_request(
    state: &ServerState,
    visibility: &crate::session::ticket_cache::Visibility,
    client: &mut ClientInfo,
    req: JsonRpcRequest,
    method: Option<Method>,
    cancellation: CancellationToken,
    publishing: &CancellationToken,
) -> Option<(JsonRpcResponse, bool)> {
    if req.jsonrpc != JSONRPC_VERSION || req.method.trim().is_empty() {
        return Some((
            JsonRpcResponse::err(
                req.id,
                JsonRpcError::invalid_request("invalid JSON-RPC 2.0 request envelope"),
            ),
            false,
        ));
    }

    // Notifications from client without `id` do not expect a response, except invalid requests.
    let id = req.id?;

    if method != Some(Method::Initialize) && client.capabilities.is_none() {
        return Some((
            JsonRpcResponse::err(Some(id), JsonRpcError::not_initialized()),
            false,
        ));
    }

    let Some(method) = method else {
        return Some((
            JsonRpcResponse::err(Some(id), JsonRpcError::method_not_found(&req.method)),
            false,
        ));
    };
    let result = match method {
        Method::Initialize => handle_initialize(state, client, req.params).await,
        Method::DaemonStatus => handle_daemon_status(state, req.params).await,
        Method::DaemonRestart => handle_daemon_restart(state, req.params),
        Method::DaemonShutdown => reject_unexpected_params(req.params)
            .and_then(|()| to_json(&DaemonShutdownResult { accepted: true })),
        Method::ConfigList => handle_config_list(state, req.params).await,
        Method::ConfigRead => handle_config_read(state, req.params).await,
        Method::ConfigAdopt => handle_config_adopt(state, req.params).await,
        Method::ConfigAdoptIntoSource => {
            handle_config_adopt_into_source(state, req.params, cancellation).await
        }
        Method::ConfigRegenerate => handle_config_regenerate(state, req.params).await,
        Method::ConfigApprove => handle_config_approve(state, req.params).await,
        Method::ConfigImportFile => handle_config_import_file(state, req.params).await,
        Method::EffectiveCompute => handle_effective_compute(state, req.params, cancellation).await,
        Method::DirectoriesSuggest => handle_directories_suggest(state, req.params).await,
        Method::PackagesList => handle_packages_list(state, req.params, cancellation).await,
        Method::PackagesDiscover => handle_packages_discover(state, req.params, cancellation).await,
        Method::PackagesAdd => handle_packages_add(state, req.params, cancellation).await,
        Method::PackagesCheckUpdates => {
            handle_packages_check_updates(state, req.params, cancellation).await
        }
        Method::PackagesUpdate => handle_packages_update(state, req.params, cancellation).await,
        Method::PackagesRemove => handle_packages_remove(state, req.params, cancellation).await,
        Method::SyncStatus => handle_sync_status(state, req.params, cancellation).await,
        Method::SyncRun => handle_sync_run(state, req.params, cancellation).await,
        Method::RelayManage => handle_relay(state, req.params).await,
        Method::SettingsGet => handle_settings_get(state, req.params).await,
        Method::SettingsUpdate => handle_settings_update(state, req.params).await,
        Method::WorkspaceAdd => handle_workspace_add(state, req.params).await,
        Method::CompletePaths => completion::complete(state, req.params, cancellation).await,
        Method::WorkspaceDiff | Method::WorkspaceFileDiff => {
            workspace::diff(
                state,
                req.params,
                method == Method::WorkspaceFileDiff,
                cancellation,
            )
            .await
        }
        Method::WorkspaceCreateWorktree => workspace::create_worktree(state, req.params),
        Method::WorkspaceArchive => workspace::archive(state, req.params, cancellation).await,
        Method::WorkspaceRunScript => {
            workspace::check_script(state, req.params, cancellation).await
        }
        Method::WorkspaceCancelOperation => workspace::cancel_operation(state, req.params),
        Method::WorkspaceList => handle_workspace_list(state, req.params).await,
        Method::LineupList => lineup::list(state, req.params).await,
        Method::LineupActivate => lineup::activate(state, req.params).await,
        Method::LineupUpdate => lineup::update(state, req.params).await,
        method @ (Method::HeartbeatUpdate | Method::ScheduleUpdate | Method::PrWatchUpdate) => {
            state
                .heartbeats
                .update(&state.sessions, method, req.params)
                .await
        }
        method @ (Method::PrWatchCreate | Method::HeartbeatCreate | Method::ScheduleCreate) => {
            state
                .heartbeats
                .create_trigger(&state.sessions, method, req.params, client.name.clone())
                .await
        }
        Method::ScheduleList
        | Method::SchedulePause
        | Method::ScheduleResume
        | Method::ScheduleDelete
        | Method::ScheduleHistory
        | Method::ScheduleRequestList
        | Method::ScheduleRequestApprove
        | Method::ScheduleRequestDeny
        | Method::PrWatchList
        | Method::HeartbeatList
        | Method::PrWatchPause
        | Method::HeartbeatPause
        | Method::PrWatchResume
        | Method::HeartbeatResume
        | Method::PrWatchDelete
        | Method::HeartbeatDelete
        | Method::PrWatchHistory
        | Method::HeartbeatHistory => state.heartbeats.request(method, req.params).await,
        Method::UsageGet => match reject_unexpected_params(req.params) {
            Ok(()) => to_json(&state.usage.get().await),
            Err(error) => Err(error),
        },
        Method::UsageRefresh => handle_usage_refresh(state, req.params, &cancellation).await,
        Method::RtkStatus | Method::RtkInstall | Method::RtkWire => {
            rtk::handle(state, &req.method, req.params, cancellation).await
        }
        Method::SessionCreate => {
            handle_session_create(state, req.params, cancellation, publishing).await
        }
        Method::SessionList => handle_session_list(state, req.params).await,
        Method::SessionGet => handle_session_get(state, req.params).await,
        Method::SessionPrompt => handle_session_prompt(state, req.params).await,
        Method::SessionCancel => handle_session_cancel(state, req.params).await,
        Method::SessionSetModel => handle_session_set_model(state, req.params).await,
        Method::SessionSetMode => handle_session_set_mode(state, req.params).await,
        Method::SessionPermission => handle_session_permission(state, req.params).await,
        Method::SessionArchive => handle_session_archive(state, req.params).await,
        Method::SessionProgressPin => session::pin(state, req.params, cancellation).await,
        Method::SessionProgressUnpin => session::unpin(state, req.params).await,
        Method::SessionProgressRefresh => session::refresh(state, req.params, cancellation).await,
        Method::SessionProgressShown => session::shown(state, visibility, req.params),
        Method::SessionSubscribe => {
            handle_session_subscribe(state, visibility, req.params, client.capabilities.as_ref())
                .await
        }
        Method::SessionImageRead => handle_session_image_read(state, req.params).await,
        Method::ClientFocus => {
            parse_required_params::<zaino_protocol::ClientFocusParams>(req.params)
                .map(|params| Value::Bool(params.focused))
        }
        Method::SessionUpload => state.sessions.upload(&state.uploads, req.params).await,
        Method::RequestCancel => Err(JsonRpcError::method_not_found(&req.method)),
    };

    let stop = result.is_ok() && method == Method::DaemonShutdown;
    let response = match result {
        Ok(val) => JsonRpcResponse::ok(id, val),
        Err(err) => JsonRpcResponse::err(Some(id), err),
    };
    Some((response, stop))
}

fn parse_params<T: DeserializeOwned>(params: Option<Value>) -> Result<T, JsonRpcError> {
    let val = params.unwrap_or(Value::Object(serde_json::Map::new()));
    serde_json::from_value(val).map_err(|err| JsonRpcError::invalid_params(err.to_string()))
}

async fn handle_relay(state: &ServerState, params: Option<Value>) -> Result<Value, JsonRpcError> {
    use zaino_protocol::relay::{RelayAction, RelaySettings};
    let action: RelayAction = parse_required_params(params)?;
    let dir = state.paths.data_dir().to_owned();
    run_blocking(move || {
        let list = || {
            super::relay::list(&dir).map_err(|error| JsonRpcError::domain_error(error.to_string()))
        };
        let mut clients = list()?;
        let uri = if matches!(action, RelayAction::List) {
            None
        } else {
            let uri = super::relay::request(&dir, action)
                .map_err(|error| JsonRpcError::domain_error(error.to_string()))?;
            if uri.is_none() {
                clients = list()?;
            }
            uri
        };
        to_json(&RelaySettings { clients, uri })
    })
    .await
}

async fn handle_usage_refresh(
    state: &ServerState,
    params: Option<Value>,
    cancellation: &CancellationToken,
) -> Result<Value, JsonRpcError> {
    let params: zaino_protocol::UsageRefreshParams = parse_required_params(params)?;
    to_json(&state.usage.refresh(params.harness, cancellation).await?)
}

pub(super) fn parse_required_params<T: DeserializeOwned>(
    params: Option<Value>,
) -> Result<T, JsonRpcError> {
    let Some(val) = params else {
        return Err(JsonRpcError::invalid_params("missing required params"));
    };
    serde_json::from_value(val).map_err(|err| JsonRpcError::invalid_params(err.to_string()))
}

pub(super) fn reject_unexpected_params(params: Option<Value>) -> Result<(), JsonRpcError> {
    match params {
        None | Some(Value::Null) => Ok(()),
        Some(Value::Object(map)) if map.is_empty() => Ok(()),
        Some(_) => Err(JsonRpcError::invalid_params(
            "method does not accept parameters",
        )),
    }
}

async fn run_blocking<F, T>(f: F) -> Result<T, JsonRpcError>
where
    F: FnOnce() -> Result<T, JsonRpcError> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|err| JsonRpcError::internal_error(format!("worker task failed: {err}")))?
}

async fn run_git_blocking<F, T>(cancellation: CancellationToken, f: F) -> Result<T, JsonRpcError>
where
    F: FnOnce() -> Result<T, JsonRpcError> + Send + 'static,
    T: Send + 'static,
{
    run_blocking(move || {
        if cancellation.is_cancelled() {
            return Err(JsonRpcError::domain_error("request cancelled"));
        }
        with_git_cancellation(Some(cancellation), f)
    })
    .await
}

fn resolve_optional_machine(paths: &DaemonPaths) -> Option<String> {
    let env_machine = read_env_machine().ok().flatten();
    resolve_machine_identity(paths, env_machine.as_deref())
        .ok()
        .map(|resolved| resolved.name.as_str().to_owned())
}

fn resolve_required_machine(paths: &DaemonPaths) -> Result<MachineName, JsonRpcError> {
    let env_machine =
        read_env_machine().map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
    resolve_machine_identity(paths, env_machine.as_deref())
        .map(|resolved| resolved.name)
        .map_err(|err| JsonRpcError::domain_error(err.to_string()))
}

fn to_json<T: serde::Serialize>(val: &T) -> Result<Value, JsonRpcError> {
    serde_json::to_value(val).map_err(|err| JsonRpcError::internal_error(err.to_string()))
}

fn emit_config_changed(tx: &crate::notify::Notifier, paths: Vec<String>, reason: &str) {
    if let Ok(payload) = serde_json::to_value(ConfigChangedNotification {
        paths,
        reason: reason.to_owned(),
    }) {
        drop(tx.send(JsonRpcNotification::new(NOTIFY_CONFIG_CHANGED, payload)));
    }
}

fn emit_packages_changed(tx: &crate::notify::Notifier, reason: &str) {
    if let Ok(payload) = serde_json::to_value(PackagesChangedNotification {
        reason: reason.to_owned(),
    }) {
        drop(tx.send(JsonRpcNotification::new(NOTIFY_PACKAGES_CHANGED, payload)));
    }
}

fn emit_sync_status_changed(
    tx: &crate::notify::Notifier,
    status: zaino_protocol::SyncStatusResult,
) {
    if let Ok(payload) = serde_json::to_value(SyncStatusChangedNotification { status }) {
        drop(tx.send(JsonRpcNotification::new(
            NOTIFY_SYNC_STATUS_CHANGED,
            payload,
        )));
    }
}
