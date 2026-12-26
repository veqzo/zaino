//! Store config listing, reading, adopting, importing, and regenerating RPC handlers.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use zaino_config::{StoreSnapshot, estimate_tokens, sha256_hex};
use zaino_harness::load_store;
use zaino_harness::{
    FilePermissions, Harness, NativeTarget, NativeTargetKind, classify_native_path,
};
use zaino_protocol::{
    ConfigAdoptParams, ConfigAdoptResult, ConfigApproveParams, ConfigCategoryKind,
    ConfigImportFileParams, ConfigImportFileResult, ConfigListParams, ConfigListResult,
    ConfigReadParams, ConfigReadResult, ConfigRegenerateParams, ConfigRegenerateResult,
    JsonRpcError, StoreEntrySummary, StoreRelativePath,
};

use crate::drift::{
    DriftedStoreTarget, adopt_manifest_slot, drifted_store_targets, one_to_one_store_path,
    record_adopted_path,
};
use crate::generate::{GenerateOptions, GenerateReport, load_manifest, run_generate_with_options};
use crate::identity::resolve_machine_role;
use crate::import::{
    ImportError, ImportReport, ImportSource, MAX_STORE_FILE_BYTES, NonInteractiveSecretPrompter,
    OverwriteMode, adopt_into_source, adopt_native_root, check_native_target,
    import_path_with_source_and_machine, is_store_link, read_bounded_bytes, refuse_store_symlinks,
    remove_store_file, resolve_adopt_machine, write_store_file,
};
use crate::package::{MAX_BLOB_BYTES, MAX_PACKAGE_BYTES};
use crate::paths::{DaemonPaths, display_path, paths_lexically_equal};

use super::{
    ServerState, emit_config_changed, parse_params, parse_required_params,
    resolve_required_machine, run_blocking, to_json,
};

mod import_file;
#[cfg(test)]
use import_file::{PreviewBeforeState, import_preview_fingerprint, preview_before_state};
mod preview;
pub(super) use import_file::handle_config_import_file;
use import_file::{changed_paths_from, preview_import, promote_import_preview, read_import_source};

use preview::{
    copy_store_for_preview, import_error_to_jsonrpc, preview_store_entries, read_preview_bytes,
    reanchor_preview_error, store_rel_string, store_relative_paths,
};

pub(super) async fn handle_config_list(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: ConfigListParams = parse_params(params)?;
    let paths = state.paths.clone();
    let entries = run_blocking(move || {
        let snapshot = load_store(paths.store_root())
            .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        let drift_targets = drifted_store_targets(&paths)
            .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        Ok(collect_store_entries(
            &snapshot,
            parsed.category,
            &drift_targets,
        ))
    })
    .await?;
    to_json(&ConfigListResult { entries })
}

fn store_entry(
    path: String,
    category: ConfigCategoryKind,
    name: String,
    approx_tokens: Option<usize>,
    drift_targets: &BTreeMap<String, DriftedStoreTarget>,
) -> StoreEntrySummary {
    let target = drift_targets.get(&path);
    let native_path = target.map(|target| display_path(&target.native_path));
    StoreEntrySummary {
        drifted: native_path.is_some(),
        native_path,
        one_to_one: target.is_some_and(|target| target.one_to_one),
        adopt_into_source: target.is_some_and(|target| target.adopt_into_source),
        path,
        category,
        name,
        approx_tokens,
    }
}

fn collect_store_entries(
    snapshot: &StoreSnapshot,
    filter: Option<ConfigCategoryKind>,
    drift_targets: &BTreeMap<String, DriftedStoreTarget>,
) -> Vec<StoreEntrySummary> {
    let mut entries = Vec::new();
    let wants = |cat: ConfigCategoryKind| filter.is_none_or(|f| f == cat);

    if wants(ConfigCategoryKind::Rules) {
        for r in &snapshot.markdown.rules {
            entries.push(store_entry(
                r.store_path.clone(),
                ConfigCategoryKind::Rules,
                r.name.clone(),
                Some(estimate_tokens(&r.doc.body)),
                drift_targets,
            ));
        }
    }
    if wants(ConfigCategoryKind::Skills) {
        for s in &snapshot.markdown.skills {
            entries.push(store_entry(
                s.store_path.clone(),
                ConfigCategoryKind::Skills,
                s.name.clone(),
                Some(estimate_tokens(&s.doc.body)),
                drift_targets,
            ));
        }
    }
    if wants(ConfigCategoryKind::Commands) {
        for c in &snapshot.markdown.commands {
            entries.push(store_entry(
                c.store_path.clone(),
                ConfigCategoryKind::Commands,
                c.name.clone(),
                Some(estimate_tokens(&c.doc.body)),
                drift_targets,
            ));
        }
    }
    if wants(ConfigCategoryKind::Agents) {
        for a in &snapshot.markdown.agents {
            entries.push(store_entry(
                a.store_path.clone(),
                ConfigCategoryKind::Agents,
                a.name.clone(),
                Some(estimate_tokens(&a.doc.body)),
                drift_targets,
            ));
        }
    }
    if wants(ConfigCategoryKind::Mcp) {
        for m in &snapshot.structured.mcp_servers {
            entries.push(store_entry(
                m.store_path.clone(),
                ConfigCategoryKind::Mcp,
                m.name.clone(),
                None,
                drift_targets,
            ));
        }
    }
    if wants(ConfigCategoryKind::Roles) {
        for r in &snapshot.structured.roles {
            entries.push(store_entry(
                r.store_path.clone(),
                ConfigCategoryKind::Roles,
                r.id.clone(),
                None,
                drift_targets,
            ));
        }
    }
    if wants(ConfigCategoryKind::Lineups) {
        for l in &snapshot.structured.lineups {
            entries.push(store_entry(
                l.store_path.clone(),
                ConfigCategoryKind::Lineups,
                l.id.clone(),
                None,
                drift_targets,
            ));
        }
    }
    if wants(ConfigCategoryKind::Policy) {
        for p in &snapshot.structured.policies {
            entries.push(store_entry(
                p.store_path.clone(),
                ConfigCategoryKind::Policy,
                p.id.clone(),
                None,
                drift_targets,
            ));
        }
        for h in &snapshot.structured.hooks {
            entries.push(store_entry(
                h.store_path.clone(),
                ConfigCategoryKind::Policy,
                h.name.clone(),
                None,
                drift_targets,
            ));
        }
    }
    if wants(ConfigCategoryKind::Settings) && snapshot.structured.settings.is_some() {
        entries.push(store_entry(
            "settings.toml".to_owned(),
            ConfigCategoryKind::Settings,
            "settings".to_owned(),
            None,
            drift_targets,
        ));
    }

    entries.sort_by(|a, b| a.path.cmp(&b.path));
    entries
}

pub(super) async fn handle_config_read(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: ConfigReadParams = parse_required_params(params)?;
    let paths = state.paths.clone();
    let result = run_blocking(move || {
        let rel = validate_store_rel_path(&parsed.path)?;
        let store = paths.store_root().as_path();
        let target = store.join(rel.as_str());
        refuse_store_symlinks(store, &target).map_err(import_error_to_jsonrpc)?;
        let meta = std::fs::symlink_metadata(&target).map_err(|err| {
            JsonRpcError::domain_error(format!("failed to read `{}`: {err}", parsed.path))
        })?;
        if is_store_link(&meta) || !meta.is_file() {
            return Err(JsonRpcError::domain_error(format!(
                "`{}` is not a regular Store file",
                parsed.path
            )));
        }
        let bytes = read_bounded_bytes(&target, MAX_STORE_FILE_BYTES)
            .map_err(|err| {
                JsonRpcError::domain_error(format!("failed to read `{}`: {err}", parsed.path))
            })?
            .ok_or_else(|| {
                JsonRpcError::domain_error(format!(
                    "`{}` exceeds maximum file size of {MAX_STORE_FILE_BYTES} bytes",
                    parsed.path
                ))
            })?;
        let content = String::from_utf8(bytes).map_err(|err| {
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

pub(super) async fn handle_config_adopt(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: ConfigAdoptParams = parse_required_params(params)?;
    let _guard = state.mutation_lock.lock().await;
    let paths = state.paths.clone();
    let source_path = parsed.source_path.clone();
    let store_path = parsed.store_path.clone();
    let outcome =
        run_blocking(move || Ok(adopt_into_store(&paths, &source_path, &store_path))).await?;

    match outcome {
        Ok(outcome) => {
            tracing::debug!(
                bytes_written = outcome.bytes_written,
                skipped_secret_count = outcome.skipped_secret_count,
                warning_count = outcome.warning_count,
                "processed Adopt"
            );
            if !outcome.changed_paths.is_empty() {
                emit_config_changed(&state.notifications, outcome.changed_paths, "adopt");
            }
            to_json(&ConfigAdoptResult {
                store_path: parsed.store_path,
                bytes_written: outcome.bytes_written,
                skipped_secret_count: outcome.skipped_secret_count,
            })
        }
        Err(failure) => {
            if !failure.changed_paths.is_empty() {
                emit_config_changed(&state.notifications, failure.changed_paths, "adopt");
            }
            Err(*failure.error)
        }
    }
}

pub(super) async fn handle_config_adopt_into_source(
    state: &ServerState,
    params: Option<Value>,
    cancellation: CancellationToken,
) -> Result<Value, JsonRpcError> {
    let parsed: ConfigAdoptParams = parse_required_params(params)?;
    let native = PathBuf::from(parsed.source_path);
    if !native.is_absolute() {
        return Err(JsonRpcError::invalid_params(
            "source_path must be an absolute path",
        ));
    }
    validate_store_rel_path(&parsed.store_path)?;
    let guard = state.mutation_lock.clone().lock_owned().await;
    let state = state.clone();
    let result = run_blocking(move || {
        let _guard = guard;
        match adopt_into_source(
            &state.paths,
            &native,
            Some(&parsed.store_path),
            state.env_role.as_deref(),
            || cancellation.is_cancelled(),
        ) {
            Ok((store_path, bytes_written)) => {
                emit_config_changed(&state.notifications, vec![store_path.clone()], "adopt");
                Ok(ConfigAdoptResult {
                    store_path,
                    bytes_written,
                    skipped_secret_count: 0,
                })
            }
            Err(error) => {
                if let ImportError::IntoSourceManifest { store_path, .. } = &error {
                    emit_config_changed(&state.notifications, vec![store_path.clone()], "adopt");
                }
                Err(import_error_to_jsonrpc(error))
            }
        }
    })
    .await?;
    to_json(&result)
}

struct AdoptOutcome {
    bytes_written: usize,
    skipped_secret_count: usize,
    warning_count: usize,
    changed_paths: Vec<String>,
}

fn skipped_secret_error() -> JsonRpcError {
    JsonRpcError::invalid_params(
        "source_path was skipped because it contains a secret (not written to Store)",
    )
}

struct AdoptionFailure {
    changed_paths: Vec<String>,
    error: Box<JsonRpcError>,
}

impl From<JsonRpcError> for AdoptionFailure {
    fn from(error: JsonRpcError) -> Self {
        Self {
            changed_paths: Vec::new(),
            error: Box::new(error),
        }
    }
}

fn adopt_into_store(
    paths: &DaemonPaths,
    source_path: &str,
    store_path: &str,
) -> Result<AdoptOutcome, AdoptionFailure> {
    let (rel, recorded_hash, source) = validate_adopt_target(paths, source_path, store_path)?;
    let canonical_home =
        std::fs::canonicalize(paths.home_dir()).unwrap_or_else(|_| paths.home_dir().to_path_buf());
    let native_paths = paths.native_override_paths();
    let classified = classify_native_path(&canonical_home, &native_paths, &source);
    let source_bytes = read_import_source(&source)?;
    if sha256_hex(&source_bytes) == recorded_hash {
        return Err(JsonRpcError::invalid_params(
            "config.adopt requires a native target with Drift",
        )
        .into());
    }
    let tracked_sources = [rel.as_str().to_owned()];
    let preview = preview_import(
        paths,
        &source,
        source_bytes,
        classified.as_ref(),
        Some(&tracked_sources),
        false,
    )?;
    if !preview.report.skipped_files.is_empty() {
        return Err(skipped_secret_error().into());
    }
    let skipped_secret_count = preview.report.skipped_secrets.len();
    let warning_count = preview.report.warnings.len();
    let preview_destination = preview.paths.store_root().as_path().join(rel.as_str());
    if !preview
        .report
        .imported_files
        .iter()
        .any(|imported| paths_lexically_equal(imported, &preview_destination))
    {
        if skipped_secret_count > 0 && preview.report.destinations.contains(&preview_destination) {
            return Ok(AdoptOutcome {
                bytes_written: 0,
                skipped_secret_count,
                warning_count,
                changed_paths: Vec::new(),
            });
        }
        return Err(JsonRpcError::domain_error(
            "config.adopt did not write the requested Store file",
        )
        .into());
    }
    let report = match promote_import_preview(
        paths,
        &preview.paths,
        &preview.report,
        &source,
        &preview.source_bytes,
        None,
    ) {
        Ok(report) => report,
        Err(failure) => {
            return Err(AdoptionFailure {
                changed_paths: changed_paths_from(paths, &failure.report),
                error: Box::new(failure.error),
            });
        }
    };
    let changed_paths = changed_paths_from(paths, &report);
    let len = match std::fs::metadata(&preview_destination) {
        Ok(meta) => meta.len(),
        Err(err) => {
            return Err(AdoptionFailure {
                changed_paths,
                error: Box::new(JsonRpcError::domain_error(format!(
                    "failed to inspect adopted file: {err}"
                ))),
            });
        }
    };
    Ok(AdoptOutcome {
        bytes_written: if changed_paths.is_empty() {
            0
        } else {
            usize::try_from(len).unwrap_or(usize::MAX)
        },
        skipped_secret_count,
        warning_count,
        changed_paths,
    })
}

fn validate_adopt_target<'a>(
    paths: &DaemonPaths,
    source_path: &str,
    store_path: &'a str,
) -> Result<(StoreRelativePath<'a>, String, PathBuf), JsonRpcError> {
    let source = PathBuf::from(source_path);
    if !source.is_absolute() {
        return Err(JsonRpcError::invalid_params(
            "source_path must be an absolute path",
        ));
    }
    let rel = validate_store_rel_path(store_path)?;
    let manifest = load_manifest(&paths.state_manifest_path())
        .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
    let Some(manifest) = manifest else {
        return Err(JsonRpcError::invalid_params(
            "config.adopt requires a native target generated by Zaino",
        ));
    };
    let Some((tracked, entry)) = adopt_manifest_slot(&manifest, &source) else {
        return Err(JsonRpcError::invalid_params(
            "config.adopt requires a native target generated by Zaino",
        ));
    };
    if entry.is_partial_json() || entry.sources.len() != 1 {
        return Err(JsonRpcError::invalid_params(
            "config.adopt is only available for 1:1 Store files",
        ));
    }
    let harness = Harness::ALL
        .into_iter()
        .find(|harness| harness.as_str() == entry.harness)
        .ok_or_else(|| JsonRpcError::domain_error("the manifest names an unknown Harness"))?;
    let source = check_native_target(&adopt_native_root(paths, harness), tracked)
        .map_err(import_error_to_jsonrpc)?;
    let expected = one_to_one_store_path(paths, &source, entry)
        .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
    let Some(expected) = expected else {
        return Err(JsonRpcError::invalid_params(
            "config.adopt is only available for 1:1 Store files",
        ));
    };
    if expected != rel.as_str() {
        return Err(JsonRpcError::invalid_params(
            "store_path does not match the native target",
        ));
    }
    Ok((rel, entry.content_hash.clone(), source))
}

fn display_paths(paths: &[PathBuf]) -> Vec<String> {
    paths.iter().map(|path| display_path(path)).collect()
}

fn regenerate_result(report: GenerateReport) -> ConfigRegenerateResult {
    ConfigRegenerateResult {
        machine: report.machine.as_str().to_owned(),
        written_files: display_paths(&report.written_files),
        removed_files: display_paths(&report.removed_files),
        skipped_drifted: display_paths(&report.skipped_drifted),
        warnings: report.warnings.iter().map(ToString::to_string).collect(),
        entry_errors: report
            .entry_errors
            .iter()
            .map(ToString::to_string)
            .collect(),
        pending_approvals: report.pending_approvals,
    }
}

fn overwrite_paths(entries: &[String]) -> Result<Vec<PathBuf>, JsonRpcError> {
    entries
        .iter()
        .map(|entry| {
            let path = PathBuf::from(entry);
            if path.is_absolute() {
                Ok(path)
            } else {
                Err(JsonRpcError::invalid_params(format!(
                    "overwrite path `{entry}` must be absolute"
                )))
            }
        })
        .collect()
}

fn validate_store_rel_path(raw: &str) -> Result<StoreRelativePath<'_>, JsonRpcError> {
    StoreRelativePath::parse(raw)
        .ok_or_else(|| JsonRpcError::invalid_params("invalid Store-relative path"))
}

pub(super) async fn handle_config_approve(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: ConfigApproveParams = parse_params(params)?;
    let paths = state.paths.clone();
    let result = run_blocking(move || {
        crate::generate::approval::approve(&paths, &parsed.ids)
            .map_err(|error| JsonRpcError::domain_error(error.to_string()))
    })
    .await?;
    to_json(&result)
}

pub(super) async fn handle_config_regenerate(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: ConfigRegenerateParams = parse_params(params)?;
    let _guard = state.mutation_lock.lock().await;
    let paths = state.paths.clone();
    let env_role = state.env_role.clone();
    let notifications = state.notifications.clone();
    let overwrite = overwrite_paths(&parsed.overwrite)?;
    let result = run_blocking(move || {
        let machine = resolve_required_machine(&paths)?;
        let options = GenerateOptions {
            overwrite,
            role: resolve_machine_role(&paths, env_role.as_deref())
                .map_err(|err| JsonRpcError::domain_error(err.to_string()))?,
        };
        let report = run_generate_with_options(&paths, &machine, &options).map_err(|err| {
            let mut rpc_error = JsonRpcError::domain_error(err.to_string());
            if let crate::generate::GenerateError::Partial {
                written_files,
                removed_files,
                ..
            } = err
            {
                let written = display_paths(&written_files);
                let removed = display_paths(&removed_files);
                rpc_error.data = Some(serde_json::json!({
                    "written_files": written, "removed_files": removed
                }));
                emit_config_changed(
                    &notifications,
                    written.into_iter().chain(removed).collect(),
                    "regenerate",
                );
            }
            rpc_error
        })?;
        Ok(regenerate_result(report))
    })
    .await?;

    emit_config_changed(
        &state.notifications,
        result
            .written_files
            .iter()
            .chain(&result.removed_files)
            .cloned()
            .collect(),
        "regenerate",
    );
    to_json(&result)
}

#[cfg(test)]
#[path = "../../../tests/unit/config_handler.rs"]
mod tests;
