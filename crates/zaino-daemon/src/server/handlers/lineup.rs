//! Lineup RPC handlers.

use std::collections::BTreeSet;

use serde_json::Value;
use zaino_config::{LineupEntry, load_lineups};
use zaino_protocol::{
    JsonRpcError, JsonRpcNotification, LineupActivateParams, LineupAssignmentDto, LineupDto,
    LineupListResult, NOTIFY_LINEUP_CHANGED,
};

use super::{
    ServerState, parse_required_params, reject_unexpected_params, resolve_optional_machine,
    run_blocking, to_json,
};
use crate::lineup::{read_active, save_active};
use crate::paths::DaemonPaths;

fn response(
    paths: &DaemonPaths,
    active_id: Option<String>,
    lineups: Vec<LineupEntry>,
) -> LineupListResult {
    LineupListResult {
        machine: resolve_optional_machine(paths),
        active_id,
        lineups: lineups
            .into_iter()
            .map(|lineup| LineupDto {
                id: lineup.id,
                name: lineup.name,
                description: lineup.description,
                fallback: lineup.fallback,
                thresholds: lineup.thresholds,
                roles: lineup
                    .roles
                    .into_iter()
                    .map(|(role, assignment)| {
                        (
                            role,
                            LineupAssignmentDto {
                                harness: assignment.harness,
                                model: assignment.model,
                            },
                        )
                    })
                    .collect(),
            })
            .collect(),
    }
}

pub(super) async fn list(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    reject_unexpected_params(params)?;
    let paths = state.paths.clone();
    run_blocking(move || {
        let active =
            read_active(&paths).map_err(|error| JsonRpcError::domain_error(error.to_string()))?;
        let lineups = load_lineups(paths.store_root())
            .map_err(|error| JsonRpcError::domain_error(error.to_string()))?;
        to_json(&response(&paths, active, lineups))
    })
    .await
}

pub(super) async fn activate(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let params: LineupActivateParams = parse_required_params(params)?;
    let paths = state.paths.clone();
    let sessions = state.sessions.clone();
    let notifications = state.notifications.clone();
    let mutation = state.mutation_lock.clone().lock_owned().await;
    run_blocking(move || {
        let _mutation = mutation;
        let lineups = load_lineups(paths.store_root())
            .map_err(|error| JsonRpcError::domain_error(error.to_string()))?;
        let lineup = lineups
            .iter()
            .find(|lineup| lineup.id == params.id)
            .ok_or_else(|| JsonRpcError::domain_error(format!("unknown Lineup `{}`", params.id)))?;
        let harnesses: BTreeSet<_> = lineup
            .roles
            .values()
            .map(|role| role.harness.as_str())
            .collect();
        for harness in harnesses {
            sessions.check_lineup_login(harness).map_err(|error| {
                JsonRpcError::domain_error(format!(
                    "cannot activate `{}`: {harness}: {error:#}",
                    params.id
                ))
            })?;
        }
        let previous =
            read_active(&paths).map_err(|error| JsonRpcError::domain_error(error.to_string()))?;
        let changed = previous.as_deref() != Some(&params.id);
        let id = params.id;
        let result = to_json(&response(&paths, Some(id.clone()), lineups))?;
        if changed {
            save_active(&paths, id)
                .map_err(|error| JsonRpcError::domain_error(error.to_string()))?;
            drop(notifications.send(JsonRpcNotification::new(
                NOTIFY_LINEUP_CHANGED,
                result.clone(),
            )));
        }
        Ok(result)
    })
    .await
}
