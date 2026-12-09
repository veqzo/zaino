//! JSON-RPC 2.0 method dispatch and Phase 1 Daemon RPC handlers.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use zaino_config::{
    LocalSettings, MachineName, StoreSnapshot, estimate_tokens, load_store, validate_remote_url,
};
use zaino_harness::{FilePermissions, Harness};
use zaino_protocol::{
    ConfigAdoptParams, ConfigAdoptResult, ConfigCategoryKind, ConfigChangedNotification,
    ConfigImportFileParams, ConfigImportFileResult, ConfigListParams, ConfigListResult,
    ConfigReadParams, ConfigReadResult, ConfigRegenerateParams, ConfigRegenerateResult,
    DaemonCapabilities, DaemonRestartResult, DaemonStatusResult, DirectoriesSuggestParams,
    DirectoriesSuggestResult, DirectoryOrigin, DiscoveredSkillDto, EffectiveComputeParams,
    EffectiveComputeResult, EffectiveConfigRowDto, HarnessKind, InitializeParams, InitializeResult,
    ItemSourceDto, JSONRPC_VERSION, JsonRpcError, JsonRpcNotification, JsonRpcRequest,
    JsonRpcResponse, LoadTimingKind, METHOD_CONFIG_ADOPT, METHOD_CONFIG_IMPORT_FILE,
    METHOD_CONFIG_LIST, METHOD_CONFIG_READ, METHOD_CONFIG_REGENERATE, METHOD_DAEMON_RESTART,
    METHOD_DAEMON_STATUS, METHOD_DIRECTORIES_SUGGEST, METHOD_EFFECTIVE_COMPUTE, METHOD_INITIALIZE,
    METHOD_PACKAGES_ADD, METHOD_PACKAGES_CHECK_UPDATES, METHOD_PACKAGES_DISCOVER,
    METHOD_PACKAGES_LIST, METHOD_PACKAGES_REMOVE, METHOD_PACKAGES_UPDATE, METHOD_SETTINGS_GET,
    METHOD_SETTINGS_UPDATE, METHOD_SYNC_RUN, METHOD_SYNC_STATUS, NOTIFY_CONFIG_CHANGED,
    NOTIFY_PACKAGES_CHANGED, NOTIFY_SYNC_STATUS_CHANGED, PackageListItemDto, PackageSkillPatchDto,
    PackageUpdateCheckDto, PackageUpdateOutcomeDto, PackagesAddParams, PackagesAddResult,
    PackagesChangedNotification, PackagesCheckUpdatesResult, PackagesDiscoverParams,
    PackagesDiscoverResult, PackagesListResult, PackagesRemoveParams, PackagesRemoveResult,
    PackagesUpdateParams, PackagesUpdateResult, ProtocolVersion, SettingsGetResult,
    SettingsUpdateParams, StoreEntrySummary, SuggestedDirectory, SyncStatusChangedNotification,
    TokenEstimateDto, UpstreamStatusDto,
};

use crate::generate::atomic_write::write_bytes_atomic;
use crate::generate::run_generate;
use crate::identity::{
    load_local_settings, load_preferences, read_env_machine, resolve_machine_identity,
    save_local_settings, save_preferences,
};
use crate::package::{
    PackageAddOptions, PackageUpdateOptions, UpstreamStatus, add_package, discover_package,
    list_packages, remove_package, update_packages,
};
use crate::paths::{DaemonPaths, create_private_dir_all};
use crate::status::{
    ConfigCategory, EffectiveConfigReport, EffectiveConfigRequest, ItemSource, LiveMcpProber,
    LoadTiming, TokenEstimate, evaluate_effective_config,
};
use crate::sync::{run_sync, sync_status};

#[derive(Clone)]
pub(crate) struct ServerState {
    pub(crate) paths: DaemonPaths,
    pub(crate) notifications: broadcast::Sender<JsonRpcNotification>,
    pub(crate) shutdown: CancellationToken,
}

pub(crate) async fn dispatch_request(
    state: &ServerState,
    initialized: &mut bool,
    req: JsonRpcRequest,
) -> Option<JsonRpcResponse> {
    if req.jsonrpc != JSONRPC_VERSION || req.method.trim().is_empty() {
        return Some(JsonRpcResponse::err(
            req.id,
            JsonRpcError::invalid_request("invalid JSON-RPC 2.0 request envelope"),
        ));
    }

    // Notifications from client without `id` do not expect a response, except invalid requests.
    let id = req.id?;

    if req.method != METHOD_INITIALIZE && !*initialized {
        return Some(JsonRpcResponse::err(
            Some(id),
            JsonRpcError::not_initialized(),
        ));
    }

    let result = match req.method.as_str() {
        METHOD_INITIALIZE => handle_initialize(state, initialized, req.params).await,
        METHOD_DAEMON_STATUS => handle_daemon_status(state, req.params).await,
        METHOD_DAEMON_RESTART => handle_daemon_restart(state, req.params),
        METHOD_CONFIG_LIST => handle_config_list(state, req.params).await,
        METHOD_CONFIG_READ => handle_config_read(state, req.params).await,
        METHOD_CONFIG_ADOPT => handle_config_adopt(state, req.params).await,
        METHOD_CONFIG_REGENERATE => handle_config_regenerate(state, req.params).await,
        METHOD_CONFIG_IMPORT_FILE => handle_config_import_file(state, req.params).await,
        METHOD_EFFECTIVE_COMPUTE => handle_effective_compute(state, req.params).await,
        METHOD_DIRECTORIES_SUGGEST => handle_directories_suggest(state, req.params).await,
        METHOD_PACKAGES_LIST => handle_packages_list(state, req.params).await,
        METHOD_PACKAGES_DISCOVER => handle_packages_discover(state, req.params).await,
        METHOD_PACKAGES_ADD => handle_packages_add(state, req.params).await,
        METHOD_PACKAGES_CHECK_UPDATES => handle_packages_check_updates(state, req.params).await,
        METHOD_PACKAGES_UPDATE => handle_packages_update(state, req.params).await,
        METHOD_PACKAGES_REMOVE => handle_packages_remove(state, req.params).await,
        METHOD_SYNC_STATUS => handle_sync_status(state, req.params).await,
        METHOD_SYNC_RUN => handle_sync_run(state, req.params).await,
        METHOD_SETTINGS_GET => handle_settings_get(state, req.params).await,
        METHOD_SETTINGS_UPDATE => handle_settings_update(state, req.params).await,
        other => Err(JsonRpcError::method_not_found(other)),
    };

    Some(match result {
        Ok(val) => JsonRpcResponse::ok(id, val),
        Err(err) => JsonRpcResponse::err(Some(id), err),
    })
}

fn parse_params<T: DeserializeOwned>(params: Option<Value>) -> Result<T, JsonRpcError> {
    let val = params.unwrap_or(Value::Object(serde_json::Map::new()));
    serde_json::from_value(val).map_err(|err| JsonRpcError::invalid_params(err.to_string()))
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

async fn handle_initialize(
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

    let paths = state.paths.clone();
    let machine = run_blocking(move || Ok(resolve_optional_machine(&paths))).await?;
    *initialized = true;

    to_json(&InitializeResult {
        protocol_version: ProtocolVersion::CURRENT,
        daemon_version: env!("CARGO_PKG_VERSION").to_owned(),
        machine,
        capabilities: DaemonCapabilities {
            live_notifications: true,
            agent_config: true,
            skill_packages: true,
            store_sync: true,
            supported_harnesses: vec![HarnessKind::Claude, HarnessKind::Agy],
        },
    })
}

async fn handle_daemon_status(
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
            supported_harnesses: vec![HarnessKind::Claude, HarnessKind::Agy],
        })
    })
    .await?;
    to_json(&result)
}

fn handle_daemon_restart(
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

async fn handle_config_list(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: ConfigListParams = parse_params(params)?;
    let paths = state.paths.clone();
    let entries = run_blocking(move || {
        let snapshot = load_store(paths.store_root())
            .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        Ok(collect_store_entries(&snapshot, parsed.category))
    })
    .await?;
    to_json(&ConfigListResult { entries })
}

fn collect_store_entries(
    snapshot: &StoreSnapshot,
    filter: Option<ConfigCategoryKind>,
) -> Vec<StoreEntrySummary> {
    let mut entries = Vec::new();
    let wants = |cat: ConfigCategoryKind| filter.is_none_or(|f| f == cat);

    if wants(ConfigCategoryKind::Rules) {
        for r in &snapshot.markdown.rules {
            entries.push(StoreEntrySummary {
                path: r.store_path.clone(),
                category: ConfigCategoryKind::Rules,
                name: r.name.clone(),
                approx_tokens: Some(estimate_tokens(&r.doc.body)),
            });
        }
    }
    if wants(ConfigCategoryKind::Skills) {
        for s in &snapshot.markdown.skills {
            entries.push(StoreEntrySummary {
                path: s.store_path.clone(),
                category: ConfigCategoryKind::Skills,
                name: s.name.clone(),
                approx_tokens: Some(estimate_tokens(&s.doc.body)),
            });
        }
    }
    if wants(ConfigCategoryKind::Commands) {
        for c in &snapshot.markdown.commands {
            entries.push(StoreEntrySummary {
                path: c.store_path.clone(),
                category: ConfigCategoryKind::Commands,
                name: c.name.clone(),
                approx_tokens: Some(estimate_tokens(&c.doc.body)),
            });
        }
    }
    if wants(ConfigCategoryKind::Agents) {
        for a in &snapshot.markdown.agents {
            entries.push(StoreEntrySummary {
                path: a.store_path.clone(),
                category: ConfigCategoryKind::Agents,
                name: a.name.clone(),
                approx_tokens: Some(estimate_tokens(&a.doc.body)),
            });
        }
    }
    if wants(ConfigCategoryKind::Mcp) {
        for m in &snapshot.structured.mcp_servers {
            entries.push(StoreEntrySummary {
                path: m.store_path.clone(),
                category: ConfigCategoryKind::Mcp,
                name: m.name.clone(),
                approx_tokens: None,
            });
        }
    }
    if wants(ConfigCategoryKind::Roles) {
        for r in &snapshot.structured.roles {
            entries.push(StoreEntrySummary {
                path: r.store_path.clone(),
                category: ConfigCategoryKind::Roles,
                name: r.id.clone(),
                approx_tokens: None,
            });
        }
    }
    if wants(ConfigCategoryKind::Lineups) {
        for l in &snapshot.structured.lineups {
            entries.push(StoreEntrySummary {
                path: l.store_path.clone(),
                category: ConfigCategoryKind::Lineups,
                name: l.id.clone(),
                approx_tokens: None,
            });
        }
    }
    if wants(ConfigCategoryKind::Policy) {
        for p in &snapshot.structured.policies {
            entries.push(StoreEntrySummary {
                path: p.store_path.clone(),
                category: ConfigCategoryKind::Policy,
                name: p.id.clone(),
                approx_tokens: None,
            });
        }
        for h in &snapshot.structured.hooks {
            entries.push(StoreEntrySummary {
                path: h.store_path.clone(),
                category: ConfigCategoryKind::Policy,
                name: h.name.clone(),
                approx_tokens: None,
            });
        }
    }
    if wants(ConfigCategoryKind::Settings) && snapshot.structured.settings.is_some() {
        entries.push(StoreEntrySummary {
            path: "settings.toml".to_owned(),
            category: ConfigCategoryKind::Settings,
            name: "settings".to_owned(),
            approx_tokens: None,
        });
    }

    entries.sort_by(|a, b| a.path.cmp(&b.path));
    entries
}

async fn handle_config_read(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: ConfigReadParams = parse_required_params(params)?;
    let rel = validate_store_rel_path(&parsed.path)?;
    let paths = state.paths.clone();
    let result = run_blocking(move || {
        let store_root = paths.store_root().as_path();
        let target = store_root.join(&rel);
        let meta = std::fs::symlink_metadata(&target).map_err(|err| {
            JsonRpcError::domain_error(format!("failed to read `{}`: {err}", parsed.path))
        })?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(JsonRpcError::domain_error(format!(
                "`{}` is not a regular Store file",
                parsed.path
            )));
        }
        let content = std::fs::read_to_string(&target).map_err(|err| {
            JsonRpcError::domain_error(format!("failed to read `{}`: {err}", parsed.path))
        })?;
        Ok(ConfigReadResult {
            path: parsed.path,
            content,
        })
    })
    .await?;
    to_json(&result)
}

async fn handle_config_adopt(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: ConfigAdoptParams = parse_required_params(params)?;
    let bytes_written = import_file_into_store(
        &state.paths,
        &parsed.source_path,
        &parsed.store_path,
        parsed.overwrite,
    )
    .await?;

    emit_config_changed(
        &state.notifications,
        vec![parsed.store_path.clone()],
        "adopt",
    );
    to_json(&ConfigAdoptResult {
        store_path: parsed.store_path,
        bytes_written,
    })
}

async fn handle_config_import_file(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: ConfigImportFileParams = parse_required_params(params)?;
    let bytes_written = import_file_into_store(
        &state.paths,
        &parsed.source_path,
        &parsed.store_path,
        parsed.overwrite,
    )
    .await?;

    emit_config_changed(
        &state.notifications,
        vec![parsed.store_path.clone()],
        "import_file",
    );
    to_json(&ConfigImportFileResult {
        store_path: parsed.store_path,
        bytes_written,
    })
}

async fn import_file_into_store(
    paths: &DaemonPaths,
    source_path: &str,
    store_path: &str,
    overwrite: bool,
) -> Result<usize, JsonRpcError> {
    let rel = validate_store_rel_path(store_path)?;
    let src = PathBuf::from(source_path);
    if !src.is_absolute() {
        return Err(JsonRpcError::invalid_params(
            "source_path must be an absolute path",
        ));
    }
    let paths_clone = paths.clone();
    let store_path_owned = store_path.to_owned();
    run_blocking(move || {
        let src_meta = std::fs::symlink_metadata(&src).map_err(|err| {
            JsonRpcError::domain_error(format!("failed to inspect source: {err}"))
        })?;
        if !src_meta.is_file() {
            return Err(JsonRpcError::domain_error(
                "source_path must point to a regular file",
            ));
        }
        let content = std::fs::read(&src)
            .map_err(|err| JsonRpcError::domain_error(format!("failed to read source: {err}")))?;
        let dest = paths_clone.store_root().as_path().join(&rel);
        if dest.exists() && !overwrite {
            return Err(JsonRpcError::domain_error(format!(
                "Store file `{store_path_owned}` already exists"
            )));
        }
        if let Some(parent) = dest.parent() {
            create_private_dir_all(parent)
                .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        }
        write_bytes_atomic(&dest, &content, FilePermissions::Default)
            .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        Ok(content.len())
    })
    .await
}

fn validate_store_rel_path(raw: &str) -> Result<PathBuf, JsonRpcError> {
    if raw.is_empty() || raw.contains('\\') || raw.starts_with('/') {
        return Err(JsonRpcError::invalid_params(
            "store path must be a non-empty relative POSIX path",
        ));
    }
    let path = Path::new(raw);
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s == ".git" && out.as_os_str().is_empty() {
                    return Err(JsonRpcError::invalid_params(
                        "store path cannot target `.git`",
                    ));
                }
                out.push(seg);
            }
            _ => {
                return Err(JsonRpcError::invalid_params(
                    "store path cannot contain `.` or `..` or root prefixes",
                ));
            }
        }
    }
    if out.as_os_str().is_empty() {
        return Err(JsonRpcError::invalid_params("store path cannot be empty"));
    }
    Ok(out)
}

async fn handle_config_regenerate(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let _: ConfigRegenerateParams = parse_params(params)?;
    let paths = state.paths.clone();
    let result = run_blocking(move || {
        let machine = resolve_required_machine(&paths)?;
        let report = run_generate(&paths, &machine)
            .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        Ok(ConfigRegenerateResult {
            machine: report.machine.as_str().to_owned(),
            written_files: report
                .written_files
                .iter()
                .map(|p| p.display().to_string())
                .collect(),
            removed_files: report
                .removed_files
                .iter()
                .map(|p| p.display().to_string())
                .collect(),
            skipped_drifted: report
                .skipped_drifted
                .iter()
                .map(|p| p.display().to_string())
                .collect(),
            warnings: report.warnings.iter().map(ToString::to_string).collect(),
            entry_errors: report
                .entry_errors
                .iter()
                .map(ToString::to_string)
                .collect(),
        })
    })
    .await?;

    emit_config_changed(
        &state.notifications,
        result.written_files.clone(),
        "regenerate",
    );
    to_json(&result)
}

async fn handle_effective_compute(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: EffectiveComputeParams = parse_required_params(params)?;
    let paths = state.paths.clone();
    let result = run_blocking(move || {
        let machine = resolve_required_machine(&paths)?;
        let dir = PathBuf::from(&parsed.dir);
        let harness = match parsed.harness {
            HarnessKind::Claude => Harness::Claude,
            HarnessKind::Agy => Harness::Agy,
        };
        let prober = LiveMcpProber;
        let report = evaluate_effective_config(
            &paths,
            &machine,
            &EffectiveConfigRequest {
                dir: &dir,
                harness,
                role: parsed.role.as_deref(),
                probe_project_mcp: parsed.probe_project_mcp,
            },
            &prober,
        )
        .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        Ok(convert_effective_report(report))
    })
    .await?;
    to_json(&result)
}

fn convert_effective_report(report: EffectiveConfigReport) -> EffectiveComputeResult {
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

    let warnings = [
        report.harness_notice,
        report.role_notice,
        report.directory_issue,
    ]
    .into_iter()
    .flatten()
    .collect();

    EffectiveComputeResult {
        dir: report.dir.display().to_string(),
        harness: match report.harness {
            Harness::Claude => HarnessKind::Claude,
            Harness::Agy => HarnessKind::Agy,
        },
        machine: report.machine.as_str().to_owned(),
        role_id: report.role_id,
        role_name: report.role_name,
        harness_installed: report.harness_installed,
        rows,
        total_at_start_tokens: report.at_start_tokens,
        warnings,
    }
}

async fn handle_directories_suggest(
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

fn convert_upstream_status(status: UpstreamStatus) -> UpstreamStatusDto {
    match status {
        UpstreamStatus::UpToDate => UpstreamStatusDto::UpToDate,
        UpstreamStatus::UpdateAvailable { commit } => UpstreamStatusDto::UpdateAvailable { commit },
        UpstreamStatus::PinnedToCommit => UpstreamStatusDto::PinnedToCommit,
        UpstreamStatus::CheckFailed(reason) => UpstreamStatusDto::CheckFailed { reason },
    }
}

async fn handle_packages_list(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    reject_unexpected_params(params)?;
    let paths = state.paths.clone();
    let result = run_blocking(move || {
        let entries =
            list_packages(&paths).map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        let packages = entries
            .into_iter()
            .map(|entry| PackageListItemDto {
                name: entry.manifest.name.as_str().to_owned(),
                repo: entry.manifest.repo,
                git_ref: entry.manifest.git_ref,
                commit: entry.manifest.commit,
                license: entry.manifest.license,
                skills: entry.manifest.skills.into_iter().map(|s| s.name).collect(),
                patches: entry
                    .patches
                    .into_iter()
                    .map(|p| PackageSkillPatchDto {
                        skill: p.skill,
                        added: p.added,
                        removed: p.removed,
                        patch_path: p.patch_path,
                    })
                    .collect(),
                upstream: convert_upstream_status(entry.upstream),
            })
            .collect();
        Ok(PackagesListResult { packages })
    })
    .await?;
    to_json(&result)
}

async fn handle_packages_discover(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: PackagesDiscoverParams = parse_required_params(params)?;
    let paths = state.paths.clone();
    let result = run_blocking(move || {
        let report = discover_package(&paths, &parsed.repo, parsed.git_ref.as_deref())
            .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        Ok(PackagesDiscoverResult {
            repo: report.repo,
            commit: report.commit,
            skills: report
                .skills
                .into_iter()
                .map(|s| DiscoveredSkillDto {
                    name: s.name,
                    rel_path: s.rel_path,
                    license: s.license,
                })
                .collect(),
        })
    })
    .await?;
    to_json(&result)
}

async fn handle_packages_add(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: PackagesAddParams = parse_required_params(params)?;
    let paths = state.paths.clone();
    let result = run_blocking(move || {
        let report = add_package(
            &paths,
            &PackageAddOptions {
                repo: parsed.repo,
                git_ref: parsed.git_ref,
                skills: parsed.skills,
            },
        )
        .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        Ok(PackagesAddResult {
            name: report.manifest.name.as_str().to_owned(),
            commit: report.manifest.commit,
            skills: report.manifest.skills.into_iter().map(|s| s.name).collect(),
            notices_path: report.notices_path.display().to_string(),
        })
    })
    .await?;

    emit_packages_changed(&state.notifications, "add");
    to_json(&result)
}

async fn handle_packages_check_updates(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    reject_unexpected_params(params)?;
    let paths = state.paths.clone();
    let result = run_blocking(move || {
        let entries =
            list_packages(&paths).map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        let packages = entries
            .into_iter()
            .map(|entry| PackageUpdateCheckDto {
                name: entry.manifest.name.as_str().to_owned(),
                current_commit: entry.manifest.commit,
                upstream: convert_upstream_status(entry.upstream),
            })
            .collect();
        Ok(PackagesCheckUpdatesResult { packages })
    })
    .await?;
    to_json(&result)
}

async fn handle_packages_update(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: PackagesUpdateParams = parse_params(params)?;
    let paths = state.paths.clone();
    let result = run_blocking(move || {
        let report = update_packages(
            &paths,
            &PackageUpdateOptions {
                name: parsed.name,
                git_ref: parsed.git_ref,
                write_conflicts: parsed.write_conflicts,
            },
        )
        .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        let outcomes = report
            .outcomes
            .into_iter()
            .map(|o| PackageUpdateOutcomeDto {
                name: o.name.as_str().to_owned(),
                old_commit: o.old_commit,
                new_commit: o.new_commit,
                updated: o.updated,
                conflicts: o.conflicts,
            })
            .collect();
        Ok(PackagesUpdateResult { outcomes })
    })
    .await?;

    emit_packages_changed(&state.notifications, "update");
    to_json(&result)
}

async fn handle_packages_remove(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: PackagesRemoveParams = parse_required_params(params)?;
    let paths = state.paths.clone();
    let result = run_blocking(move || {
        let report = remove_package(&paths, &parsed.name)
            .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        Ok(PackagesRemoveResult {
            name: report.name.as_str().to_owned(),
            removed_skills: report.removed_skills,
        })
    })
    .await?;

    emit_packages_changed(&state.notifications, "remove");
    to_json(&result)
}

async fn handle_sync_status(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    reject_unexpected_params(params)?;
    let paths = state.paths.clone();
    let result = run_blocking(move || {
        sync_status(&paths).map_err(|err| JsonRpcError::domain_error(err.to_string()))
    })
    .await?;
    to_json(&result)
}

async fn handle_sync_run(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    reject_unexpected_params(params)?;
    let paths = state.paths.clone();
    let (result, status) = run_blocking(move || {
        let machine = resolve_required_machine(&paths)?;
        let res = run_sync(&paths, &machine)
            .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        let status =
            sync_status(&paths).map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        Ok((res, status))
    })
    .await?;

    emit_sync_status_changed(&state.notifications, status);
    emit_config_changed(&state.notifications, Vec::new(), "sync");
    to_json(&result)
}

async fn handle_settings_get(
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

async fn handle_settings_update(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: SettingsUpdateParams = parse_params(params)?;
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
                None => existing_local.and_then(|s| s.remote),
            };
            save_local_settings(&paths, &LocalSettings { machine, remote })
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
