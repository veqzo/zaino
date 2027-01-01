//! Workspace RPC handlers and background operation tracking.

use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use serde_json::Value;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use zaino_protocol::{
    JsonRpcError, JsonRpcNotification, NOTIFY_SCRIPT_OUTPUT, NOTIFY_WORKSPACE_CHANGED,
    ScriptOutputEvent, ScriptOutputNotification, SessionListParams, WorkspaceAddParams,
    WorkspaceAddResult, WorkspaceArchiveParams, WorkspaceChangedNotification,
    WorkspaceCreateWorktreeParams, WorkspaceDto, WorkspaceListResult, WorkspaceOperation,
    WorkspaceRunScriptParams, WorkspaceScript,
};

use super::{
    ServerState, parse_required_params, reject_unexpected_params, run_blocking, run_git_blocking,
    to_json,
};
use crate::workspace::script::run_script;

pub(super) async fn handle_workspace_add(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: WorkspaceAddParams = parse_required_params(params)?;
    let _lifecycle = state.workspaces.lifecycle.read().await;
    let workspaces = state.workspaces.clone();
    let programs = state.paths.programs().clone();
    let workspace = run_blocking(move || {
        workspaces
            .add(
                &programs,
                &parsed.path,
                parsed.confirmed_common_dir.as_deref(),
            )
            .map_err(|err| match err {
                crate::workspace::WorkspaceError::ConfirmCommonDir(details) => {
                    JsonRpcError::workspace_confirm_common_dir(
                        details.common_dir,
                        details.git_dir,
                        details.path,
                        details.reason,
                        details.matches_workspace,
                    )
                }
                other => JsonRpcError::domain_error(other.to_string()),
            })
    })
    .await?;
    to_json(&WorkspaceAddResult { workspace })
}

pub(super) async fn diff(
    state: &ServerState,
    params: Option<Value>,
    single: bool,
    cancellation: CancellationToken,
) -> Result<Value, JsonRpcError> {
    let (workspace_id, path) = if single {
        let parsed: zaino_protocol::FileDiffParams = parse_required_params(params)?;
        (parsed.workspace_id, Some(parsed.path))
    } else {
        let parsed: zaino_protocol::WorkspaceDiffParams = parse_required_params(params)?;
        (parsed.workspace_id, None)
    };
    let _lifecycle = state.workspaces.lifecycle.read().await;
    let workspace = state
        .workspaces
        .get(&workspace_id)
        .map_err(|e| JsonRpcError::domain_error(e.to_string()))?;
    let programs = state.paths.programs().clone();
    let workspaces = state.workspaces.clone();
    run_git_blocking(cancellation, move || {
        let changes = crate::workspace::diff::Changes::new(
            &programs,
            Path::new(&workspace.path),
            &workspaces.diff_cache,
        )
        .and_then(|changes| {
            Ok(if let Some(path) = path {
                serde_json::to_value(changes.patch(&path)?)?
            } else {
                serde_json::to_value(changes.files()?)?
            })
        })
        .map_err(|_| JsonRpcError::domain_error("Cannot load Workspace changes"))?;
        if serde_json::to_vec(&changes).map_or(true, |bytes| {
            bytes.len() > zaino_protocol::MAX_FRAME_SIZE_BYTES - 1024
        }) {
            return Err(JsonRpcError::domain_error("Diff exceeds message limit"));
        }
        Ok(changes)
    })
    .await
}

pub(super) async fn handle_workspace_list(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    reject_unexpected_params(params)?;
    let workspaces = state.workspaces.clone();
    let list = run_blocking(move || {
        workspaces
            .list()
            .map_err(|err| JsonRpcError::domain_error(err.to_string()))
    })
    .await?;
    to_json(&WorkspaceListResult { workspaces: list })
}

#[derive(Default)]
pub(crate) struct WorkspaceJobs {
    tracker: TaskTracker,
    tokens: Mutex<HashMap<String, CancellationToken>>,
    next_id: AtomicU64,
}

impl WorkspaceJobs {
    pub(crate) async fn shutdown(&self) {
        self.tracker.close();
        self.tracker.wait().await;
    }

    fn tokens(&self) -> MutexGuard<'_, HashMap<String, CancellationToken>> {
        self.tokens
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Registers a token until the returned guard is dropped.
    pub(crate) fn register_token(
        &self,
        id: String,
        token: CancellationToken,
    ) -> TokenRegistration<'_> {
        self.tokens().insert(id.clone(), token);
        TokenRegistration { jobs: self, id }
    }

    fn start<F: Future<Output = ()> + Send + 'static>(
        state: &ServerState,
        run: impl FnOnce(String, CancellationToken) -> F,
    ) -> Result<Value, JsonRpcError> {
        let jobs = &state.workspace_jobs;
        let sequence = jobs.next_id.fetch_add(1, Ordering::Relaxed);
        let id = format!("workspace-op-{sequence}");
        let receipt = to_json(&WorkspaceOperation {
            operation_id: id.clone(),
        })?;
        let token = state.shutdown.child_token();
        jobs.tokens().insert(id.clone(), token.clone());
        let job = run(id.clone(), token);
        let cleanup = jobs.clone();
        jobs.tracker.spawn(async move {
            job.await;
            cleanup.tokens().remove(&id);
        });
        Ok(receipt)
    }
}

/// Keeps a cancel token registered until the operation future is dropped or finishes.
pub(crate) struct TokenRegistration<'a> {
    jobs: &'a WorkspaceJobs,
    id: String,
}

impl Drop for TokenRegistration<'_> {
    fn drop(&mut self) {
        self.jobs.tokens().remove(&self.id);
    }
}

pub(super) fn create_worktree(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let params: WorkspaceCreateWorktreeParams = parse_required_params(params)?;
    let owned = state.clone();
    WorkspaceJobs::start(state, move |id, cancel| async move {
        let workspaces = owned.workspaces.clone();
        let paths = owned.paths.clone();
        let source = params.workspace_id.clone();
        let token = cancel.clone();
        let _lifecycle = owned.workspaces.lifecycle.read().await;
        let result = run_blocking(move || {
            let root = paths.workspace_root().map_err(domain_error)?;
            workspaces
                .create_worktree(
                    root,
                    paths.programs(),
                    &params.workspace_id,
                    &params.branch,
                    params.new_branch,
                    &token,
                )
                .map_err(|err| JsonRpcError::domain_error(format!("{err:#}")))
        })
        .await;
        let (workspace_id, workspace, error) = match result {
            Ok(workspace) => (workspace.id.clone(), Some(workspace), None),
            Err(error) => (source, None, Some(error.message)),
        };
        emit(
            &owned,
            NOTIFY_WORKSPACE_CHANGED,
            &WorkspaceChangedNotification {
                operation_id: Some(id.clone()),
                workspace_id,
                workspace: workspace.clone(),
                archived: false,
                error,
            },
        );
        if let Some(workspace) = workspace {
            run_workspace_script(owned.clone(), id, workspace, WorkspaceScript::Setup, cancel)
                .await;
        }
    })
}

pub(super) async fn archive(
    state: &ServerState,
    params: Option<Value>,
    cancellation: CancellationToken,
) -> Result<Value, JsonRpcError> {
    let parsed: WorkspaceArchiveParams = parse_required_params(params)?;
    archive_workspace(state, parsed, cancellation, None).await
}

fn check_confirmation(
    workspaces: &crate::workspace::WorkspaceManager,
    programs: &crate::programs::ProgramTable,
    id: &str,
    force: bool,
    confirmation: Option<&str>,
) -> Result<(), JsonRpcError> {
    let checked = workspaces.check_archive(programs, id, force);
    let message = match checked {
        Err(error) if !force && error.to_string().contains("confirmation required") => {
            error.to_string()
        }
        Err(error) => return Err(domain_error(error)),
        Ok(()) if force && confirmation.is_some() => {
            "Worktree changed since confirmation; confirmation required".to_owned()
        }
        Ok(()) => return Ok(()),
    };
    let revision = workspaces
        .archive_revision(programs, id)
        .map_err(domain_error)?;
    if force && confirmation == Some(&revision) {
        return Ok(());
    }
    let mut error = JsonRpcError::domain_error(message);
    error.data = Some(serde_json::json!({"confirmation": revision}));
    Err(error)
}

pub(in crate::server) async fn archive_workspace(
    state: &ServerState,
    parsed: WorkspaceArchiveParams,
    cancellation: CancellationToken,
    scope: Option<(zaino_protocol::SessionDto, Option<String>)>,
) -> Result<Value, JsonRpcError> {
    let lifecycle = tokio::select! {
        () = cancellation.cancelled() => return Err(JsonRpcError::domain_error("archive cancelled")),
        guard = state.workspaces.lifecycle.clone().write_owned() => guard,
    };
    let workspace = state
        .workspaces
        .get(&parsed.workspace_id)
        .map_err(domain_error)?;
    let workspaces = state.workspaces.clone();
    let programs = state.paths.programs().clone();
    let id = parsed.workspace_id.clone();
    let (caller, target) = scope.map_or((None, None), |(caller, target)| (Some(caller), target));
    let child = caller.is_some();
    let preflight = caller.clone();
    let confirmation = parsed.confirmation.clone();
    run_git_blocking(cancellation.clone(), move || match preflight {
        Some(caller) => workspaces
            .check_child(&programs, &caller, &id, parsed.force)
            .map_err(domain_error),
        None => check_confirmation(
            &workspaces,
            &programs,
            &id,
            parsed.force,
            confirmation.as_deref(),
        ),
    })
    .await?;
    if cancellation.is_cancelled() {
        return Err(JsonRpcError::domain_error("archive cancelled"));
    }

    // Once Session archival begins, finish the operation even if the caller disconnects.
    let owned = state.clone();
    state
        .workspace_jobs
        .tracker
        .spawn(async move {
            let _lifecycle = lifecycle;
            let sessions = owned
                .sessions
                .list(SessionListParams {
                    workspace_id: Some(parsed.workspace_id.clone()),
                    include_archived: true,
                })
                .await
                .map_err(domain_error)?;
            if child
                && sessions
                    .iter()
                    .any(|session| !session.archived && Some(&session.id) != target.as_ref())
            {
                return Err(JsonRpcError::domain_error(
                    "Workspace has an active Session",
                ));
            }
            let mut result = Value::Null;
            if let Some(id) = target {
                result =
                    serde_json::json!(owned.sessions.archive(&id).await.map_err(domain_error)?);
            }
            for session in sessions.into_iter().filter(|_| !child) {
                owned
                    .sessions
                    .archive(&session.id)
                    .await
                    .map_err(domain_error)?;
            }
            let workspaces = owned.workspaces.clone();
            let programs = owned.paths.programs().clone();
            let paths = owned.paths.clone();
            let archived_path = workspace.path.clone();
            run_blocking(move || {
                // A Harness can change HEAD or the checkout during shutdown.
                if let Some(caller) = caller {
                    workspaces
                        .check_child(&programs, &caller, &parsed.workspace_id, parsed.force)
                        .map_err(|error| {
                            JsonRpcError::domain_error(format!(
                                "Workspace archive incomplete after Session checks: {error:#}"
                            ))
                        })?;
                }
                if !child && parsed.force && parsed.confirmation.is_some() {
                    check_confirmation(
                        &workspaces,
                        &programs,
                        &parsed.workspace_id,
                        true,
                        parsed.confirmation.as_deref(),
                    )
                    .map_err(|mut error| {
                        error.message = format!(
                            "Sessions archived, worktree archive incomplete: {}",
                            error.message
                        );
                        error
                    })?;
                }
                workspaces
                    .remove_worktree(&programs, &parsed.workspace_id, parsed.force)
                    .map_err(|error| {
                        JsonRpcError::domain_error(format!(
                            "Sessions archived, worktree archive incomplete: {error:#}"
                        ))
                    })?;
                if let Err(error) =
                    crate::generate::approval::remove_workspace_pending(&paths, &archived_path)
                {
                    tracing::warn!(
                        ?error,
                        "could not remove pending Workspace script approvals"
                    );
                }
                Ok(())
            })
            .await?;
            emit(
                &owned,
                NOTIFY_WORKSPACE_CHANGED,
                &WorkspaceChangedNotification {
                    operation_id: None,
                    workspace_id: workspace.id.clone(),
                    workspace: Some(workspace),
                    archived: true,
                    error: None,
                },
            );
            Ok(result)
        })
        .await
        .map_err(domain_error)?
}

pub(super) async fn check_script(
    state: &ServerState,
    params: Option<Value>,
    cancellation: CancellationToken,
) -> Result<Value, JsonRpcError> {
    let params: WorkspaceRunScriptParams = parse_required_params(params)?;
    let lifecycle = tokio::select! {
        () = cancellation.cancelled() => return Err(JsonRpcError::domain_error("request cancelled")),
        guard = state.workspaces.lifecycle.clone().read_owned() => guard,
    };
    let workspace = state
        .workspaces
        .get(&params.workspace_id)
        .map_err(domain_error)?;
    let owned = state.clone();
    WorkspaceJobs::start(state, move |id, cancel| async move {
        let _lifecycle = lifecycle;
        run_workspace_script(owned, id, workspace, WorkspaceScript::Check, cancel).await;
    })
}

pub(super) fn cancel_operation(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let operation: WorkspaceOperation = parse_required_params(params)?;
    let tokens = state.workspace_jobs.tokens();
    let token = tokens
        .get(&operation.operation_id)
        .ok_or_else(|| JsonRpcError::domain_error("Workspace operation is no longer running"))?;
    token.cancel();
    Ok(Value::Null)
}

async fn run_workspace_script(
    state: ServerState,
    id: String,
    workspace: WorkspaceDto,
    script: WorkspaceScript,
    cancellation: CancellationToken,
) {
    let notifications = state.notifications.clone();
    let event_sender = move |event| {
        let payload = ScriptOutputNotification {
            operation_id: id.clone(),
            workspace_id: workspace.id.clone(),
            script,
            event,
        };
        if let Ok(value) = serde_json::to_value(payload) {
            drop(notifications.send(JsonRpcNotification::new(NOTIFY_SCRIPT_OUTPUT, value)));
        }
    };
    let path = workspace.path;
    let output = event_sender.clone();
    let result = tokio::task::spawn_blocking(move || {
        run_script(None, Path::new(&path), script, &cancellation, output)
    })
    .await;
    let event = match result {
        Ok(Ok(Some(exit_code))) => ScriptOutputEvent::Finished {
            exit_code: Some(exit_code),
            error: None,
        },
        Ok(Ok(None)) => return,
        Ok(Err(error)) => ScriptOutputEvent::Finished {
            exit_code: None,
            error: Some(format!("{error:#}")),
        },
        Err(error) => ScriptOutputEvent::Finished {
            exit_code: None,
            error: Some(error.to_string()),
        },
    };
    event_sender(event);
}

fn domain_error(error: impl std::fmt::Display) -> JsonRpcError {
    JsonRpcError::domain_error(error.to_string())
}

fn emit(state: &ServerState, method: &str, payload: &impl serde::Serialize) {
    if let Ok(payload) = serde_json::to_value(payload) {
        drop(
            state
                .notifications
                .send(JsonRpcNotification::new(method, payload)),
        );
    }
}
