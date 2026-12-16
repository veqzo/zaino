//! Daemon lifecycle, effective config, directory discovery, sync, and settings RPC handlers.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::Value;
use tokio_util::sync::CancellationToken;
use zaino_config::{LocalSettings, MachineName, validate_remote_url};
use zaino_harness::Harness;
use zaino_protocol::{
    ConfigCategoryKind, DaemonCapabilities, DaemonRestartResult, DaemonStatusResult,
    DirectoriesSuggestParams, DirectoriesSuggestResult, DirectoryOrigin, EffectiveComputeParams,
    EffectiveComputeResult, EffectiveConfigRowDto, HarnessKind, InitializeParams, InitializeResult,
    ItemSourceDto, JsonRpcError, LoadTimingKind, ProtocolVersion, SettingsGetResult,
    SettingsUpdateParams, SuggestedDirectory, TokenEstimateDto,
};

use crate::identity::{
    load_local_settings, load_preferences, resolve_machine_role, save_local_settings,
    save_preferences,
};
use crate::status::{
    ConfigCategory, EffectiveConfigReport, EffectiveConfigRequest, ItemSource, LoadTiming,
    RequestMcpProber, TokenEstimate, evaluate_effective_config,
};
use crate::sync::{SyncError, run_sync_rpc, sync_status};

use super::{
    ServerState, emit_config_changed, emit_sync_status_changed, parse_params,
    parse_required_params, reject_unexpected_params, resolve_optional_machine,
    resolve_required_machine, run_blocking, run_git_blocking, to_json,
};

pub(super) async fn handle_initialize(
    state: &ServerState,
    initialized: &mut bool,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: InitializeParams = parse_required_params(params)?;
    if parsed.protocol_version != ProtocolVersion::CURRENT {
        return Err(JsonRpcError::incompatible_version(
            parsed.protocol_version.as_u32(),
            ProtocolVersion::CURRENT.as_u32(),
        ));
    }
    let nonce = parsed
        .nonce
        .ok_or_else(|| JsonRpcError::invalid_params("missing initialize nonce"))?;

    let paths = state.paths.clone();
    let machine = run_blocking(move || Ok(resolve_optional_machine(&paths))).await?;
    *initialized = true;

    to_json(&InitializeResult {
        container: state.container_paths.is_some(),
        host_paths: state
            .container_paths
            .as_deref()
            .cloned()
            .unwrap_or_default(),
        protocol_version: ProtocolVersion::CURRENT,
        daemon_proof: Some(state.auth.daemon_proof(&nonce)),
        daemon_version: env!("CARGO_PKG_VERSION").to_owned(),
        machine,
        capabilities: DaemonCapabilities {
            live_notifications: true,
            agent_config: true,
            skill_packages: true,
            store_sync: true,
            sessions: true,
            lineups: true,
            usage: true,
            supported_harnesses: HarnessKind::ALL.to_vec(),
        },
    })
}

pub(super) async fn handle_daemon_status(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    reject_unexpected_params(params)?;
    let paths = state.paths.clone();
    let result = run_blocking(move || {
        let machine = resolve_optional_machine(&paths);
        let remote = load_local_settings(&paths)
            .map_err(|err| JsonRpcError::domain_error(err.to_string()))?
            .and_then(|s| s.remote);
        Ok(DaemonStatusResult {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            protocol_version: ProtocolVersion::CURRENT,
            machine,
            store_root: paths.store_root().as_path().display().to_string(),
            config_dir: paths.config_dir().display().to_string(),
            data_dir: paths.data_dir().display().to_string(),
            remote,
            supported_harnesses: HarnessKind::ALL.to_vec(),
        })
    })
    .await?;
    to_json(&result)
}

pub(super) fn handle_daemon_restart(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    reject_unexpected_params(params)?;
    let shutdown = state.shutdown.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        shutdown.cancel();
    });
    to_json(&DaemonRestartResult {
        accepted: true,
        message: "daemon shutdown scheduled for restart".to_owned(),
    })
}

pub(super) async fn handle_effective_compute(
    state: &ServerState,
    params: Option<Value>,
    cancellation: CancellationToken,
) -> Result<Value, JsonRpcError> {
    let parsed: EffectiveComputeParams = parse_required_params(params)?;
    let paths = state.paths.clone();
    let env_role = state.env_role.clone();
    let result = run_blocking(move || {
        let machine = resolve_required_machine(&paths)?;
        let dir = PathBuf::from(&parsed.dir);
        let harness = Harness::ALL
            .into_iter()
            .find(|harness| harness.as_str() == parsed.harness.as_str())
            .ok_or_else(|| {
                JsonRpcError::domain_error(format!(
                    "unsupported Harness: {}",
                    parsed.harness.as_str()
                ))
            })?;
        let machine_role = resolve_machine_role(&paths, env_role.as_deref())
            .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        let prober = RequestMcpProber(Some(&cancellation));
        let report = evaluate_effective_config(
            &paths,
            &machine,
            &EffectiveConfigRequest {
                dir: &dir,
                harness,
                role: parsed.role.as_deref(),
                machine_role: machine_role.as_ref(),
                probe_project_mcp: parsed.probe_project_mcp,
            },
            &prober,
        )
        .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        Ok(convert_effective_report(report, parsed.harness))
    })
    .await?;
    to_json(&result)
}

fn convert_effective_report(
    report: EffectiveConfigReport,
    harness: HarnessKind,
) -> EffectiveComputeResult {
    let rows = report
        .at_start_rows
        .into_iter()
        .chain(report.on_demand_rows)
        .map(|row| EffectiveConfigRowDto {
            name: row.name,
            path: row.path,
            category: match row.category {
                ConfigCategory::Rules => ConfigCategoryKind::Rules,
                ConfigCategory::Skills => ConfigCategoryKind::Skills,
                ConfigCategory::Mcp => ConfigCategoryKind::Mcp,
                ConfigCategory::Policy => ConfigCategoryKind::Policy,
            },
            timing: match row.timing {
                LoadTiming::AtStart => LoadTimingKind::AtStart,
                LoadTiming::OnDemand => LoadTimingKind::OnDemand,
            },
            source: match row.source {
                ItemSource::Zaino {
                    store_path,
                    drifted,
                    overridden_by_project,
                } => ItemSourceDto::Zaino {
                    store_path,
                    drifted,
                    overridden_by_project,
                },
                ItemSource::Project => ItemSourceDto::Project,
                ItemSource::Unmanaged => ItemSourceDto::Unmanaged,
                ItemSource::Leak { reason, hint } => ItemSourceDto::Leak { reason, hint },
            },
            tokens: match row.tokens {
                TokenEstimate::Exact(tokens) => TokenEstimateDto::Exact { tokens },
                TokenEstimate::Unknown { hint } => TokenEstimateDto::Unknown { hint },
            },
        })
        .collect();

    let warnings = [report.harness_notice, report.role_notice]
        .into_iter()
        .flatten()
        .collect();

    EffectiveComputeResult {
        dir: report.dir.display().to_string(),
        harness,
        machine: report.machine.as_str().to_owned(),
        role_id: report.role_id,
        role_name: report.role_name,
        harness_installed: report.harness_installed,
        directory_issue: report.directory_issue,
        rows,
        total_at_start_tokens: report.at_start_tokens,
        warnings,
    }
}

pub(super) async fn handle_directories_suggest(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: DirectoriesSuggestParams = parse_params(params)?;
    let paths = state.paths.clone();
    let result = run_blocking(move || {
        let prefs =
            load_preferences(&paths).map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        let roots = parsed.search_roots.unwrap_or(prefs.search_roots);
        let limit = parsed.limit.unwrap_or(50);

        let mut seen = BTreeSet::new();
        let mut suggestions = Vec::new();

        for recent in prefs.recent_directories {
            let path = PathBuf::from(&recent);
            if path.is_dir() && seen.insert(path.clone()) {
                suggestions.push(SuggestedDirectory {
                    name: dir_display_name(&path),
                    path: path.display().to_string(),
                    origin: DirectoryOrigin::Recent,
                });
            }
        }

        for root in roots {
            let root_path = PathBuf::from(root);
            if root_path.is_dir() {
                discover_git_repos(&root_path, 0, &mut seen, &mut suggestions, limit);
            }
            if suggestions.len() >= limit {
                break;
            }
        }

        suggestions.truncate(limit);
        Ok(DirectoriesSuggestResult {
            directories: suggestions,
        })
    })
    .await?;
    to_json(&result)
}

fn dir_display_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

fn discover_git_repos(
    dir: &Path,
    depth: usize,
    seen: &mut BTreeSet<PathBuf>,
    out: &mut Vec<SuggestedDirectory>,
    limit: usize,
) {
    if out.len() >= limit || depth > 3 {
        return;
    }
    if dir.join(".git").exists() {
        if seen.insert(dir.to_path_buf()) {
            out.push(SuggestedDirectory {
                name: dir_display_name(dir),
                path: dir.display().to_string(),
                origin: DirectoryOrigin::GitRepo,
            });
        }
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str.starts_with('.') || name_str == "node_modules" || name_str == "target" {
                return None;
            }
            path.is_dir().then_some(path)
        })
        .collect();
    children.sort();
    for child in children {
        if out.len() >= limit {
            break;
        }
        discover_git_repos(&child, depth + 1, seen, out, limit);
    }
}

pub(super) async fn handle_sync_status(
    state: &ServerState,
    params: Option<Value>,
    cancellation: CancellationToken,
) -> Result<Value, JsonRpcError> {
    reject_unexpected_params(params)?;
    let paths = state.paths.clone();
    let result = run_git_blocking(cancellation, move || {
        sync_status(&paths).map_err(|err| JsonRpcError::domain_error(err.to_string()))
    })
    .await?;
    to_json(&result)
}

pub(super) async fn handle_sync_run(
    state: &ServerState,
    params: Option<Value>,
    cancellation: CancellationToken,
) -> Result<Value, JsonRpcError> {
    reject_unexpected_params(params)?;
    let _guard = state.mutation_lock.lock().await;
    let paths = state.paths.clone();
    let env_role = state.env_role.clone();
    let (result, status) = run_git_blocking(cancellation, move || {
        let machine = resolve_required_machine(&paths)?;
        let res = run_sync_rpc(&paths, &machine, env_role.as_deref()).map_err(|err| match err {
            SyncError::RebaseConflict(conflict) => {
                let files: Vec<String> = conflict
                    .files
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect();
                JsonRpcError::sync_conflict(&files)
            }
            SyncError::RemoteUnreachable { remote, detail } => {
                JsonRpcError::sync_remote_unreachable(remote, detail)
            }
            other => JsonRpcError::domain_error(other.to_string()),
        })?;
        let status =
            sync_status(&paths).map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        Ok((res, status))
    })
    .await?;

    emit_sync_status_changed(&state.notifications, status);
    if result.committed || result.rebased {
        emit_config_changed(&state.notifications, Vec::new(), "sync");
    }
    to_json(&result)
}

pub(super) async fn handle_settings_get(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    reject_unexpected_params(params)?;
    let paths = state.paths.clone();
    let result = run_blocking(move || {
        let local = load_local_settings(&paths)
            .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        let prefs =
            load_preferences(&paths).map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        Ok(SettingsGetResult {
            machine: local.as_ref().map(|s| s.machine.as_str().to_owned()),
            remote: local.and_then(|s| s.remote),
            search_roots: prefs.search_roots,
            recent_directories: prefs.recent_directories,
        })
    })
    .await?;
    to_json(&result)
}

pub(super) async fn handle_settings_update(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: SettingsUpdateParams = parse_params(params)?;
    let _guard = state.mutation_lock.lock().await;
    let paths = state.paths.clone();
    let result = run_blocking(move || {
        let existing_local = load_local_settings(&paths)
            .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        let mut prefs =
            load_preferences(&paths).map_err(|err| JsonRpcError::domain_error(err.to_string()))?;

        if parsed.machine.is_some() || parsed.remote.is_some() {
            let machine = match parsed.machine {
                Some(raw) => MachineName::new(&raw)
                    .map_err(|err| JsonRpcError::invalid_params(err.to_string()))?,
                None => existing_local
                    .as_ref()
                    .map(|s| s.machine.clone())
                    .ok_or_else(|| {
                        JsonRpcError::domain_error(
                            "cannot update `remote` before `machine` is configured",
                        )
                    })?,
            };
            let remote = match parsed.remote {
                Some(Some(raw)) => Some(
                    validate_remote_url(&raw)
                        .map_err(|err| JsonRpcError::invalid_params(err.to_string()))?,
                ),
                Some(None) => None,
                None => existing_local
                    .as_ref()
                    .and_then(|settings| settings.remote.clone()),
            };
            let role = existing_local.and_then(|settings| settings.role);
            save_local_settings(
                &paths,
                &LocalSettings {
                    machine,
                    remote,
                    role,
                },
            )
            .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        }

        if let Some(roots) = parsed.search_roots {
            prefs.search_roots = roots;
        }
        if let Some(recent) = parsed.recent_directories {
            prefs.recent_directories = recent;
        }
        save_preferences(&paths, &prefs)
            .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;

        let final_local = load_local_settings(&paths)
            .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        Ok(SettingsGetResult {
            machine: final_local.as_ref().map(|s| s.machine.as_str().to_owned()),
            remote: final_local.and_then(|s| s.remote),
            search_roots: prefs.search_roots,
            recent_directories: prefs.recent_directories,
        })
    })
    .await?;
    to_json(&result)
}
