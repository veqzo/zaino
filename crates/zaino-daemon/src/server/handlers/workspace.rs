//! Workspace RPC handlers (`workspace.add`, `workspace.list`).

use serde_json::Value;
use zaino_protocol::{JsonRpcError, WorkspaceAddParams, WorkspaceAddResult, WorkspaceListResult};

use super::{ServerState, parse_required_params, reject_unexpected_params, run_blocking, to_json};

pub(super) async fn handle_workspace_add(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: WorkspaceAddParams = parse_required_params(params)?;
    let workspaces = state.workspaces.clone();
    let programs = state.paths.programs().clone();
    let workspace = run_blocking(move || {
        workspaces
            .add(&programs, &parsed.path)
            .map_err(|err| JsonRpcError::domain_error(err.to_string()))
    })
    .await?;
    to_json(&WorkspaceAddResult { workspace })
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
