//! Lineup RPC handlers.

use std::collections::BTreeSet;

use serde_json::Value;
use zaino_config::{LineupEntry, load_lineups};
use zaino_harness::FilePermissions;
use zaino_protocol::{
    JsonRpcError, JsonRpcNotification, LineupActivateParams, LineupAssignmentDto, LineupDto,
    LineupListResult, LineupUpdateParams, NOTIFY_LINEUP_CHANGED,
};

use super::{
    ServerState, emit_config_changed, parse_required_params, reject_unexpected_params,
    resolve_optional_machine, run_blocking, to_json,
};
use crate::generate::atomic_write::write_bytes_atomic_nofollow;
use crate::import::{MAX_STORE_FILE_BYTES, read_bounded_bytes, refuse_store_symlinks};
use crate::lineup::{read_active, save_active};
use crate::paths::DaemonPaths;

const MAX_LINEUP_FIELD_BYTES: usize = 256;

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

fn bounded_field<'a>(label: &str, value: &'a str) -> Result<&'a str, JsonRpcError> {
    let value = value.trim();
    if value.is_empty() || value.len() > MAX_LINEUP_FIELD_BYTES {
        return Err(JsonRpcError::domain_error(format!(
            "Lineup {label} must be 1 to {MAX_LINEUP_FIELD_BYTES} bytes"
        )));
    }
    Ok(value)
}

fn set_string(table: &mut dyn toml_edit::TableLike, key: &str, value: &str) {
    let mut replacement = toml_edit::Value::from(value);
    if let Some(old) = table.get(key).and_then(toml_edit::Item::as_value) {
        *replacement.decor_mut() = old.decor().clone();
    }
    table.insert(key, toml_edit::Item::Value(replacement));
}

pub(super) async fn update(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let params: LineupUpdateParams = parse_required_params(params)?;
    let id = bounded_field("id", &params.id)?.to_owned();
    let role = bounded_field("role", &params.role)?.to_owned();
    let harness = bounded_field("harness", &params.harness)?.to_owned();
    let model = params
        .model
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| bounded_field("model", value).map(str::to_owned))
        .transpose()?;
    let paths = state.paths.clone();
    let mutation = state.mutation_lock.clone().lock_owned().await;
    let (result, changed_path) = run_blocking(move || {
        let _mutation = mutation;
        let lineups = load_lineups(paths.store_root())
            .map_err(|error| JsonRpcError::domain_error(error.to_string()))?;
        let entry = lineups
            .iter()
            .find(|lineup| lineup.id == id)
            .ok_or_else(|| JsonRpcError::domain_error(format!("unknown Lineup `{id}`")))?;
        if !entry.roles.contains_key(&role) {
            return Err(JsonRpcError::domain_error(format!(
                "Lineup `{id}` has no Role `{role}`"
            )));
        }
        let store_root = paths.store_root().as_path();
        let target = store_root.join(&entry.store_path);
        refuse_store_symlinks(store_root, &target)
            .map_err(|error| JsonRpcError::domain_error(error.to_string()))?;
        let raw = read_bounded_bytes(&target, MAX_STORE_FILE_BYTES)
            .map_err(|error| {
                JsonRpcError::domain_error(format!(
                    "failed to read `{}`: {error}",
                    entry.store_path
                ))
            })?
            .ok_or_else(|| {
                JsonRpcError::domain_error(format!(
                    "`{}` exceeds maximum file size of {MAX_STORE_FILE_BYTES} bytes",
                    entry.store_path
                ))
            })?;
        let raw = String::from_utf8(raw).map_err(|error| {
            JsonRpcError::domain_error(format!("`{}` is not UTF-8: {error}", entry.store_path))
        })?;
        let mut document: toml_edit::DocumentMut = raw.parse().map_err(|error| {
            JsonRpcError::domain_error(format!("invalid TOML in `{}`: {error}", entry.store_path))
        })?;
        let assignment = document
            .get_mut("roles")
            .and_then(toml_edit::Item::as_table_like_mut)
            .and_then(|roles| roles.get_mut(&role))
            .and_then(toml_edit::Item::as_table_like_mut)
            .ok_or_else(|| {
                JsonRpcError::domain_error(format!("invalid Role `{role}` in Lineup `{id}`"))
            })?;
        set_string(assignment, "harness", &harness);
        match &model {
            Some(model) => set_string(assignment, "model", model),
            None => {
                assignment.remove("model");
            }
        }
        let rendered = document.to_string();
        if rendered.len() as u64 > MAX_STORE_FILE_BYTES {
            return Err(JsonRpcError::domain_error(format!(
                "Lineup `{id}` exceeds maximum file size of {MAX_STORE_FILE_BYTES} bytes"
            )));
        }
        write_bytes_atomic_nofollow(&target, rendered.as_bytes(), FilePermissions::Default)
            .map_err(|error| {
                JsonRpcError::domain_error(format!(
                    "failed to write `{}`: {error}",
                    entry.store_path
                ))
            })?;
        let lineups = load_lineups(paths.store_root())
            .map_err(|error| JsonRpcError::domain_error(error.to_string()))?;
        let active =
            read_active(&paths).map_err(|error| JsonRpcError::domain_error(error.to_string()))?;
        let result = to_json(&response(&paths, active, lineups))?;
        Ok((result, entry.store_path.clone()))
    })
    .await?;
    emit_config_changed(&state.notifications, vec![changed_path], "lineup.update");
    Ok(result)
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
