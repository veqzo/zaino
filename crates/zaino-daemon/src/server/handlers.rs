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
use tokio::sync::{Mutex, broadcast};
use tokio_util::sync::CancellationToken;
use zaino_config::MachineName;
use zaino_protocol::{
    ConfigChangedNotification, DaemonAuth, DaemonShutdownResult, JSONRPC_VERSION, JsonRpcError,
    JsonRpcNotification, JsonRpcRequest, JsonRpcResponse, METHOD_CONFIG_ADOPT,
    METHOD_CONFIG_ADOPT_INTO_SOURCE, METHOD_CONFIG_APPROVE, METHOD_CONFIG_IMPORT_FILE,
    METHOD_CONFIG_LIST, METHOD_CONFIG_READ, METHOD_CONFIG_REGENERATE, METHOD_DAEMON_RESTART,
    METHOD_DAEMON_SHUTDOWN, METHOD_DAEMON_STATUS, METHOD_DIRECTORIES_SUGGEST,
    METHOD_EFFECTIVE_COMPUTE, METHOD_INITIALIZE, METHOD_PACKAGES_ADD,
    METHOD_PACKAGES_CHECK_UPDATES, METHOD_PACKAGES_DISCOVER, METHOD_PACKAGES_LIST,
    METHOD_PACKAGES_REMOVE, METHOD_PACKAGES_UPDATE, METHOD_SESSION_ARCHIVE, METHOD_SESSION_CANCEL,
    METHOD_SESSION_CREATE, METHOD_SESSION_GET, METHOD_SESSION_LIST, METHOD_SESSION_PERMISSION,
    METHOD_SESSION_PROMPT, METHOD_SESSION_SET_MODE, METHOD_SESSION_SET_MODEL,
    METHOD_SESSION_SUBSCRIBE, METHOD_SETTINGS_GET, METHOD_SETTINGS_UPDATE, METHOD_SYNC_RUN,
    METHOD_SYNC_STATUS, METHOD_WORKSPACE_ADD, METHOD_WORKSPACE_LIST, NOTIFY_CONFIG_CHANGED,
    NOTIFY_PACKAGES_CHANGED, NOTIFY_SYNC_STATUS_CHANGED, PackagesChangedNotification,
    SyncStatusChangedNotification,
};
use zaino_protocol::{METHOD_LINEUP_ACTIVATE, METHOD_LINEUP_LIST};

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
    handle_session_list, handle_session_permission, handle_session_prompt, handle_session_set_mode,
    handle_session_set_model, handle_session_subscribe,
};
use status::{
    handle_daemon_restart, handle_daemon_status, handle_directories_suggest,
    handle_effective_compute, handle_initialize, handle_settings_get, handle_settings_update,
    handle_sync_run, handle_sync_status,
};
use workspace::{handle_workspace_add, handle_workspace_list};

#[derive(Clone)]
pub(crate) struct ServerState {
    pub(super) completions: completion::Completions,
    pub(super) orchestration: Arc<super::orchestration::Tools>,
    pub(crate) container_paths: Option<Arc<std::collections::BTreeMap<String, String>>>,
    pub(crate) usage: Arc<crate::usage::UsageManager>,
    pub(crate) auth: DaemonAuth,
    pub(crate) paths: DaemonPaths,
    pub(crate) env_role: Option<String>,
    pub(crate) notifications: broadcast::Sender<JsonRpcNotification>,
    pub(crate) shutdown: CancellationToken,
    pub(crate) rtk_probes: Arc<tokio::sync::RwLock<()>>,
    pub(crate) mutation_lock: Arc<Mutex<()>>,
    pub(crate) workspace_jobs: Arc<workspace::WorkspaceJobs>,
    pub(crate) workspaces: Arc<WorkspaceManager>,
    pub(crate) sessions: Arc<SessionManager>,
}

pub(crate) async fn dispatch_request(
    state: &ServerState,
    visibility: &crate::session::ticket_cache::Visibility,
    client: &mut Option<zaino_protocol::ClientCapabilities>,
    req: JsonRpcRequest,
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

    if req.method != METHOD_INITIALIZE && client.is_none() {
        return Some((
            JsonRpcResponse::err(Some(id), JsonRpcError::not_initialized()),
            false,
        ));
    }

    let result = match req.method.as_str() {
        METHOD_INITIALIZE => handle_initialize(state, client, req.params).await,
        METHOD_DAEMON_STATUS => handle_daemon_status(state, req.params).await,
        METHOD_DAEMON_RESTART => handle_daemon_restart(state, req.params),
        METHOD_DAEMON_SHUTDOWN => reject_unexpected_params(req.params)
            .and_then(|()| to_json(&DaemonShutdownResult { accepted: true })),
        METHOD_CONFIG_LIST => handle_config_list(state, req.params).await,
        METHOD_CONFIG_READ => handle_config_read(state, req.params).await,
        METHOD_CONFIG_ADOPT => handle_config_adopt(state, req.params).await,
        METHOD_CONFIG_ADOPT_INTO_SOURCE => {
            handle_config_adopt_into_source(state, req.params, cancellation).await
        }
        METHOD_CONFIG_REGENERATE => handle_config_regenerate(state, req.params).await,
        METHOD_CONFIG_APPROVE => handle_config_approve(state, req.params).await,
        METHOD_CONFIG_IMPORT_FILE => handle_config_import_file(state, req.params).await,
        METHOD_EFFECTIVE_COMPUTE => handle_effective_compute(state, req.params, cancellation).await,
        METHOD_DIRECTORIES_SUGGEST => handle_directories_suggest(state, req.params).await,
        METHOD_PACKAGES_LIST => handle_packages_list(state, req.params, cancellation).await,
        METHOD_PACKAGES_DISCOVER => handle_packages_discover(state, req.params, cancellation).await,
        METHOD_PACKAGES_ADD => handle_packages_add(state, req.params, cancellation).await,
        METHOD_PACKAGES_CHECK_UPDATES => {
            handle_packages_check_updates(state, req.params, cancellation).await
        }
        METHOD_PACKAGES_UPDATE => handle_packages_update(state, req.params, cancellation).await,
        METHOD_PACKAGES_REMOVE => handle_packages_remove(state, req.params, cancellation).await,
        METHOD_SYNC_STATUS => handle_sync_status(state, req.params, cancellation).await,
        METHOD_SYNC_RUN => handle_sync_run(state, req.params, cancellation).await,
        METHOD_SETTINGS_GET => handle_settings_get(state, req.params).await,
        METHOD_SETTINGS_UPDATE => handle_settings_update(state, req.params).await,
        METHOD_WORKSPACE_ADD => handle_workspace_add(state, req.params).await,
        zaino_protocol::METHOD_COMPLETE_PATHS => {
            completion::complete(state, req.params, cancellation).await
        }
        zaino_protocol::METHOD_WORKSPACE_DIFF | zaino_protocol::METHOD_WORKSPACE_FILE_DIFF => {
            workspace::diff(
                state,
                req.params,
                req.method == zaino_protocol::METHOD_WORKSPACE_FILE_DIFF,
                cancellation,
            )
            .await
        }
        zaino_protocol::METHOD_WORKSPACE_CREATE_WORKTREE => {
            workspace::create_worktree(state, req.params).await
        }
        zaino_protocol::METHOD_WORKSPACE_ARCHIVE => {
            workspace::archive(state, req.params, cancellation).await
        }
        zaino_protocol::METHOD_WORKSPACE_RUN_SCRIPT => {
            workspace::check_script(state, req.params, cancellation).await
        }
        zaino_protocol::METHOD_WORKSPACE_CANCEL_OPERATION => {
            workspace::cancel_operation(state, req.params).await
        }
        METHOD_WORKSPACE_LIST => handle_workspace_list(state, req.params).await,
        METHOD_LINEUP_LIST => lineup::list(state, req.params).await,
        METHOD_LINEUP_ACTIVATE => lineup::activate(state, req.params).await,
        zaino_protocol::METHOD_USAGE_GET => match reject_unexpected_params(req.params) {
            Ok(()) => to_json(&state.usage.get().await),
            Err(error) => Err(error),
        },
        zaino_protocol::METHOD_USAGE_REFRESH => {
            handle_usage_refresh(state, req.params, &cancellation).await
        }
        zaino_protocol::METHOD_RTK_STATUS
        | zaino_protocol::METHOD_RTK_INSTALL
        | zaino_protocol::METHOD_RTK_WIRE => {
            rtk::handle(state, &req.method, req.params, cancellation).await
        }
        METHOD_SESSION_CREATE => {
            handle_session_create(state, req.params, cancellation, publishing).await
        }
        METHOD_SESSION_LIST => handle_session_list(state, req.params).await,
        METHOD_SESSION_GET => handle_session_get(state, req.params).await,
        METHOD_SESSION_PROMPT => handle_session_prompt(state, req.params).await,
        METHOD_SESSION_CANCEL => handle_session_cancel(state, req.params).await,
        METHOD_SESSION_SET_MODEL => handle_session_set_model(state, req.params).await,
        METHOD_SESSION_SET_MODE => handle_session_set_mode(state, req.params).await,
        METHOD_SESSION_PERMISSION => handle_session_permission(state, req.params).await,
        METHOD_SESSION_ARCHIVE => handle_session_archive(state, req.params).await,
        zaino_protocol::METHOD_SESSION_PROGRESS_PIN => {
            session::pin(state, req.params, cancellation).await
        }
        zaino_protocol::METHOD_SESSION_PROGRESS_UNPIN => session::unpin(state, req.params).await,
        zaino_protocol::METHOD_SESSION_PROGRESS_REFRESH => {
            session::refresh(state, req.params, cancellation).await
        }
        zaino_protocol::METHOD_SESSION_PROGRESS_SHOWN => {
            session::shown(state, visibility, req.params)
        }
        METHOD_SESSION_SUBSCRIBE => {
            handle_session_subscribe(
                state,
                visibility,
                req.params,
                client.as_ref().is_some_and(|c| c.session_progress),
            )
            .await
        }
        other => Err(JsonRpcError::method_not_found(other)),
    };

    let stop = result.is_ok() && req.method == METHOD_DAEMON_SHUTDOWN;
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

async fn handle_usage_refresh(
    state: &ServerState,
    params: Option<Value>,
    cancellation: &CancellationToken,
) -> Result<Value, JsonRpcError> {
    let params: zaino_protocol::UsageRefreshParams = parse_required_params(params)?;
    to_json(&state.usage.refresh(params.harness, cancellation).await?)
}

fn parse_required_params<T: DeserializeOwned>(params: Option<Value>) -> Result<T, JsonRpcError> {
    let Some(val) = params else {
        return Err(JsonRpcError::invalid_params("missing required params"));
    };
    serde_json::from_value(val).map_err(|err| JsonRpcError::invalid_params(err.to_string()))
}

fn reject_unexpected_params(params: Option<Value>) -> Result<(), JsonRpcError> {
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

fn emit_config_changed(
    tx: &broadcast::Sender<JsonRpcNotification>,
    paths: Vec<String>,
    reason: &str,
) {
    if let Ok(payload) = serde_json::to_value(ConfigChangedNotification {
        paths,
        reason: reason.to_owned(),
    }) {
        drop(tx.send(JsonRpcNotification::new(NOTIFY_CONFIG_CHANGED, payload)));
    }
}

fn emit_packages_changed(tx: &broadcast::Sender<JsonRpcNotification>, reason: &str) {
    if let Ok(payload) = serde_json::to_value(PackagesChangedNotification {
        reason: reason.to_owned(),
    }) {
        drop(tx.send(JsonRpcNotification::new(NOTIFY_PACKAGES_CHANGED, payload)));
    }
}

fn emit_sync_status_changed(
    tx: &broadcast::Sender<JsonRpcNotification>,
    status: zaino_protocol::SyncStatusResult,
) {
    if let Ok(payload) = serde_json::to_value(SyncStatusChangedNotification { status }) {
        drop(tx.send(JsonRpcNotification::new(
            NOTIFY_SYNC_STATUS_CHANGED,
            payload,
        )));
    }
}
