//! Store config listing, reading, adopting, importing, and regenerating RPC handlers.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use zaino_config::{StoreSnapshot, estimate_tokens, load_store, sha256_hex};
use zaino_harness::{FilePermissions, Harness, NativeTargetKind, classify_native_path};
use zaino_protocol::{
    ConfigAdoptParams, ConfigAdoptResult, ConfigApproveParams, ConfigCategoryKind,
    ConfigImportFileParams, ConfigImportFileResult, ConfigListParams, ConfigListResult,
    ConfigReadParams, ConfigReadResult, ConfigRegenerateParams, ConfigRegenerateResult,
    JsonRpcError, StoreEntrySummary, StoreRelativePath,
};

use crate::drift::{
    DriftedStoreTarget, drifted_store_targets, one_to_one_store_path, record_adopted_path,
};
use crate::generate::{GenerateOptions, load_manifest, run_generate_with_options};
use crate::identity::resolve_machine_role;
use crate::import::{
    ImportError, ImportReport, ImportSource, MAX_STORE_FILE_BYTES, NonInteractiveSecretPrompter,
    OverwriteMode, adopt_into_source, adopt_native_root, check_native_target,
    import_path_with_source_and_machine, is_store_link, read_bounded_bytes, refuse_store_symlinks,
    remove_store_file, resolve_adopt_machine, write_store_file,
};
use crate::package::{MAX_BLOB_BYTES, MAX_PACKAGE_BYTES};
use crate::paths::{DaemonPaths, paths_lexically_equal};

use super::{
    ServerState, emit_config_changed, parse_params, parse_required_params,
    resolve_required_machine, run_blocking, to_json,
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
    let native_path = target.map(|target| target.native_path.display().to_string());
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
    let canonical_claude = paths.claude_paths();
    let classified = classify_native_path(&canonical_home, &canonical_claude, &source);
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
    let Some((tracked, entry)) = manifest
        .entries
        .iter()
        .find(|(tracked, _)| paths_lexically_equal(tracked, &source))
    else {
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

pub(super) async fn handle_config_import_file(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: ConfigImportFileParams = parse_required_params(params)?;
    let _guard = state.mutation_lock.lock().await;
    let paths = state.paths.clone();
    let result = run_blocking(move || Ok(import_file_into_store(&paths, &parsed))).await?;

    match result {
        Ok(result) => {
            if !result.changed_paths.is_empty() {
                emit_config_changed(&state.notifications, result.changed_paths, "import_file");
            }
            to_json(&ConfigImportFileResult {
                store_path: result.store_path,
                bytes_written: result.bytes_written,
                skipped_secret_count: result.skipped_secret_count,
            })
        }
        Err(failure) => {
            if !failure.changed_paths.is_empty() {
                emit_config_changed(&state.notifications, failure.changed_paths, "import_file");
            }
            Err(*failure.error)
        }
    }
}

struct ImportFileOutcome {
    store_path: String,
    bytes_written: usize,
    skipped_secret_count: usize,
    changed_paths: Vec<String>,
}

struct ImportFileFailure {
    changed_paths: Vec<String>,
    error: Box<JsonRpcError>,
}

impl From<JsonRpcError> for ImportFileFailure {
    fn from(error: JsonRpcError) -> Self {
        Self {
            changed_paths: Vec::new(),
            error: Box::new(error),
        }
    }
}

#[derive(Debug)]
struct PromotionFailure {
    report: Box<ImportReport>,
    error: JsonRpcError,
}

fn promotion_failure(report: &mut ImportReport, error: JsonRpcError) -> PromotionFailure {
    PromotionFailure {
        report: Box::new(std::mem::take(report)),
        error,
    }
}

struct ImportPreview {
    _dir: tempfile::TempDir,
    paths: DaemonPaths,
    report: ImportReport,
    source_bytes: Vec<u8>,
}

fn read_import_source(source: &Path) -> Result<Vec<u8>, JsonRpcError> {
    read_bounded_bytes(source, MAX_STORE_FILE_BYTES)
        .map_err(|err| {
            JsonRpcError::domain_error(format!(
                "failed to read import source `{}`: {err}",
                source.display()
            ))
        })?
        .ok_or_else(|| {
            JsonRpcError::domain_error(format!(
                "source file exceeds maximum size of {MAX_STORE_FILE_BYTES} bytes"
            ))
        })
}

fn preview_import(
    paths: &DaemonPaths,
    source: &Path,
    source_bytes: Vec<u8>,
    classified: Option<&NativeTargetKind>,
    tracked_sources: Option<&[String]>,
    tolerate_oversized: bool,
) -> Result<ImportPreview, JsonRpcError> {
    let dir = tempfile::tempdir().map_err(|err| {
        JsonRpcError::domain_error(format!("failed to create import preview: {err}"))
    })?;
    let preview_paths = DaemonPaths::resolve(&crate::PathOverrides {
        home_dir: Some(paths.home_dir().to_path_buf()),
        store_dir: Some(dir.path().join("store")),
        config_dir: Some(dir.path().join("config")),
        data_dir: Some(dir.path().join("data")),
        claude_config_dir: paths.claude_config_dir_override().map(Path::to_path_buf),
    })
    .map_err(|err| {
        JsonRpcError::domain_error(format!("failed to prepare import preview: {err}"))
    })?;
    copy_store_for_preview(
        paths.store_root().as_path(),
        preview_paths.store_root().as_path(),
        &preview_store_entries(paths, source, classified)?,
        tolerate_oversized,
    )?;
    let mut prompter = NonInteractiveSecretPrompter;
    let machine = if tracked_sources.is_some() {
        resolve_adopt_machine(paths).map_err(import_error_to_jsonrpc)?
    } else {
        None
    };
    let report = import_path_with_source_and_machine(
        &preview_paths,
        ImportSource {
            path: source,
            bytes: &source_bytes,
        },
        machine.as_deref(),
        tracked_sources,
        &mut prompter,
    )
    .map_err(|err| {
        import_error_to_jsonrpc(reanchor_preview_error(
            err,
            preview_paths.store_root().as_path(),
            paths.store_root().as_path(),
        ))
    })?;
    Ok(ImportPreview {
        _dir: dir,
        paths: preview_paths,
        report,
        source_bytes,
    })
}

struct PreviewWrite {
    preview_path: PathBuf,
    target: PathBuf,
    relative: String,
    permissions: FilePermissions,
}

fn preview_relative<'a>(
    preview_file: &'a Path,
    preview_root: &Path,
    report: &mut ImportReport,
) -> Result<&'a Path, PromotionFailure> {
    preview_file.strip_prefix(preview_root).map_err(|_| {
        promotion_failure(
            report,
            JsonRpcError::domain_error(format!(
                "import preview file `{}` is outside the preview Store",
                preview_file.display()
            )),
        )
    })
}

fn promote_import_preview(
    paths: &DaemonPaths,
    preview_paths: &DaemonPaths,
    preview_report: &ImportReport,
    source: &Path,
    source_bytes: &[u8],
    expected_before: Option<&BTreeMap<String, PreviewBeforeState>>,
) -> Result<ImportReport, PromotionFailure> {
    let preview_root = preview_paths.store_root().as_path();
    let store_root = paths.store_root().as_path();
    let mut report = ImportReport::default();

    let mut writes = Vec::new();
    for preview_file in &preview_report.imported_files {
        let relative = preview_relative(preview_file, preview_root, &mut report)?;
        let Some(permissions) = preview_report
            .imported_permissions
            .get(preview_file)
            .copied()
        else {
            return Err(promotion_failure(
                &mut report,
                JsonRpcError::domain_error(format!(
                    "import preview is missing permissions for `{}`",
                    preview_file.display()
                )),
            ));
        };
        writes.push(PreviewWrite {
            preview_path: preview_file.clone(),
            target: store_root.join(relative),
            relative: store_rel_string(relative),
            permissions,
        });
    }
    let mut removals = Vec::new();
    for preview_file in &preview_report.removed_files {
        let relative = preview_relative(preview_file, preview_root, &mut report)?;
        if !preview_root.join(relative).exists() {
            removals.push((store_rel_string(relative), store_root.join(relative)));
        }
    }

    for write in &writes {
        if let Err(err) = refuse_store_symlinks(store_root, &write.target) {
            return Err(promotion_failure(&mut report, import_error_to_jsonrpc(err)));
        }
    }
    for (_, target) in &removals {
        if let Err(err) = refuse_store_symlinks(store_root, target) {
            return Err(promotion_failure(&mut report, import_error_to_jsonrpc(err)));
        }
    }

    for write in &writes {
        #[cfg(feature = "test-support")]
        crate::run_import_promotion_intercept(&write.target);
        if let Some(expected) = expected_before.and_then(|map| map.get(&write.relative)) {
            let current =
                match current_preview_before_state(store_root, &write.target, &write.relative) {
                    Ok(current) => current,
                    Err(err) => return Err(promotion_failure(&mut report, err)),
                };
            if &current != expected {
                return Err(promotion_failure(
                    &mut report,
                    preview_changed_error(&write.relative),
                ));
            }
        }
        let bytes = match read_preview_bytes(&write.preview_path) {
            Ok(bytes) => bytes,
            Err(err) => {
                return Err(promotion_failure(
                    &mut report,
                    JsonRpcError::domain_error(format!(
                        "failed to read import preview file `{}`: {err}",
                        write.preview_path.display()
                    )),
                ));
            }
        };
        if let Err(err) = write_store_file(
            store_root,
            &write.target,
            &bytes,
            write.permissions,
            OverwriteMode::Overwrite,
            &mut report,
        ) {
            return Err(promotion_failure(&mut report, import_error_to_jsonrpc(err)));
        }
    }
    for (relative, target) in &removals {
        #[cfg(feature = "test-support")]
        crate::run_import_promotion_intercept(target);
        if let Some(expected) = expected_before.and_then(|map| map.get(relative)) {
            let current = match current_preview_before_state(store_root, target, relative) {
                Ok(current) => current,
                Err(err) => return Err(promotion_failure(&mut report, err)),
            };
            if &current != expected {
                return Err(promotion_failure(
                    &mut report,
                    preview_changed_error(relative),
                ));
            }
        }
        if let Err(err) = remove_store_file(store_root, target, &mut report) {
            return Err(promotion_failure(&mut report, import_error_to_jsonrpc(err)));
        }
    }
    let manifest_sources = if report.imported_files.is_empty() {
        // An idempotent retry skips every write. Fall back to the import destinations so the
        // manifest still records ownership when a previous call wrote the Store but failed to
        // save the manifest.
        preview_report
            .destinations
            .iter()
            .filter_map(|path| path.strip_prefix(preview_root).ok())
            .map(|relative| store_root.join(relative))
            .collect::<Vec<_>>()
    } else {
        report.imported_files.clone()
    };
    if !manifest_sources.is_empty() {
        let manifest_report = ImportReport {
            imported_files: manifest_sources,
            ..ImportReport::default()
        };
        if let Err(err) = record_adopted_path(paths, source, &manifest_report, source_bytes) {
            return Err(promotion_failure(
                &mut report,
                JsonRpcError::domain_error(err.to_string()),
            ));
        }
    }
    Ok(report)
}

fn changed_paths_from(paths: &DaemonPaths, report: &ImportReport) -> Vec<String> {
    let mut changed = store_relative_paths(paths, &report.imported_files);
    for path in store_relative_paths(paths, &report.removed_files) {
        if !changed.iter().any(|existing| existing == &path) {
            changed.push(path);
        }
    }
    changed
}

fn preview_changed_error(relative: &str) -> JsonRpcError {
    JsonRpcError::invalid_params(format!(
        "Store destination `{relative}` changed after the import preview; run the import again"
    ))
}

/// Reads the current before-state of a promotion destination for the stale-preview check.
fn current_preview_before_state(
    store_root: &Path,
    target: &Path,
    relative: &str,
) -> Result<PreviewBeforeState, JsonRpcError> {
    refuse_store_symlinks(store_root, target).map_err(import_error_to_jsonrpc)?;
    let meta = match std::fs::symlink_metadata(target) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(PreviewBeforeState::Missing),
        Err(err) => {
            return Err(JsonRpcError::domain_error(format!(
                "failed to re-check Store destination `{relative}`: {err}"
            )));
        }
    };
    if !meta.is_file() {
        return Err(preview_changed_error(relative));
    }
    let existing = read_bounded_bytes(target, MAX_STORE_FILE_BYTES).map_err(|err| {
        JsonRpcError::domain_error(format!(
            "failed to re-check Store destination `{relative}`: {err}"
        ))
    })?;
    Ok(preview_before_state(meta.len(), existing.as_deref()))
}

/// Before-state of a Store destination in an import preview fingerprint.
///
/// An existing file above [`MAX_STORE_FILE_BYTES`] is unreadable for hashing, so it gets its
/// own state. It must not share [`Self::Missing`] with a new file, because a stale preview for
/// a missing file would otherwise confirm the overwrite of an oversized file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum PreviewBeforeState {
    /// The destination did not exist.
    Missing,
    /// The destination existed and its bounded bytes were hashed.
    Existing {
        /// SHA-256 of the existing bytes.
        sha256: String,
    },
    /// The destination existed but exceeded [`MAX_STORE_FILE_BYTES`].
    Oversized {
        /// Observed file length in bytes.
        len: u64,
    },
}

fn preview_before_state(meta_len: u64, existing: Option<&[u8]>) -> PreviewBeforeState {
    match existing {
        Some(bytes) => PreviewBeforeState::Existing {
            sha256: sha256_hex(bytes),
        },
        None => PreviewBeforeState::Oversized { len: meta_len },
    }
}

fn import_preview_fingerprint(
    source: &Path,
    changes: &BTreeMap<String, (PreviewBeforeState, Option<String>)>,
) -> Result<String, JsonRpcError> {
    let encoded = serde_json::to_vec(&(source, changes)).map_err(|err| {
        JsonRpcError::domain_error(format!("failed to encode import preview: {err}"))
    })?;
    Ok(sha256_hex(&encoded))
}

fn import_file_into_store(
    paths: &DaemonPaths,
    params: &ConfigImportFileParams,
) -> Result<ImportFileOutcome, ImportFileFailure> {
    let expected = params
        .store_path
        .as_deref()
        .map(|raw| validate_store_rel_path(raw).map(StoreRelativePath::as_str))
        .transpose()?;
    let requested = PathBuf::from(&params.source_path);
    if !requested.is_absolute() {
        return Err(JsonRpcError::invalid_params("source_path must be an absolute path").into());
    }
    let source = std::fs::canonicalize(&requested).map_err(|err| {
        if err.kind() == ErrorKind::NotFound {
            JsonRpcError::invalid_params(format!(
                "source_path `{}` does not exist",
                requested.display()
            ))
        } else {
            JsonRpcError::domain_error(format!("failed to resolve source path: {err}"))
        }
    })?;
    let src_meta = std::fs::metadata(&source)
        .map_err(|err| JsonRpcError::domain_error(format!("failed to inspect source: {err}")))?;
    if !src_meta.is_file() {
        return Err(
            JsonRpcError::invalid_params("source_path must point to a regular file").into(),
        );
    }
    let canonical_home =
        std::fs::canonicalize(paths.home_dir()).unwrap_or_else(|_| paths.home_dir().to_path_buf());
    let canonical_claude = paths.claude_paths();
    let classified = classify_native_path(&canonical_home, &canonical_claude, &source);

    // Import into a throwaway copy of the relevant Store state first. This rejects unsupported
    // sources, reveals the daemon-chosen destinations, and detects differing existing files
    // before the real Store is touched. The promoted preview files are the commit, so a source
    // change after the preview cannot reach the real Store.
    let source_bytes = read_import_source(&source)?;
    let preview = preview_import(
        paths,
        &source,
        source_bytes,
        classified.as_ref(),
        None,
        true,
    )?;
    let preview_entries: Vec<(String, PathBuf)> = preview
        .report
        .destinations
        .iter()
        .filter_map(|absolute| {
            absolute
                .strip_prefix(preview.paths.store_root().as_path())
                .ok()
                .map(|relative| (store_rel_string(relative), absolute.clone()))
        })
        .collect();
    let preview_removed = store_relative_paths(&preview.paths, &preview.report.removed_files);
    let destinations: Vec<String> = preview_entries
        .iter()
        .map(|(relative, _)| relative.clone())
        .collect();
    if destinations.is_empty() {
        if !preview.report.skipped_secrets.is_empty() {
            return Err(skipped_secret_error().into());
        }
        return Err(JsonRpcError::invalid_params(
            "source_path contains no importable Agent config",
        )
        .into());
    }

    if let Some(expected) = &expected
        && !destinations
            .iter()
            .any(|destination| destination == *expected)
    {
        return Err(JsonRpcError::invalid_params(format!(
            "store_path `{expected}` does not match the classified destination"
        ))
        .into());
    }

    let mut overwrites = Vec::new();
    let mut changes = BTreeMap::new();
    let store_root = paths.store_root().as_path();
    for (relative, preview_absolute) in &preview_entries {
        let target = store_root.join(relative);
        refuse_store_symlinks(store_root, &target).map_err(import_error_to_jsonrpc)?;
        let would_write = read_preview_bytes(preview_absolute).map_err(|err| {
            JsonRpcError::domain_error(format!(
                "failed to read import preview for `{relative}`: {err}"
            ))
        })?;
        match std::fs::symlink_metadata(&target) {
            Ok(meta) => {
                let existing =
                    read_bounded_bytes(&target, MAX_STORE_FILE_BYTES).map_err(|err| {
                        JsonRpcError::domain_error(format!(
                            "failed to read existing Store file `{relative}`: {err}"
                        ))
                    })?;
                if existing.as_deref() != Some(&would_write) {
                    overwrites.push(relative.clone());
                    changes.insert(
                        relative.clone(),
                        (
                            preview_before_state(meta.len(), existing.as_deref()),
                            Some(sha256_hex(&would_write)),
                        ),
                    );
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                changes.insert(
                    relative.clone(),
                    (PreviewBeforeState::Missing, Some(sha256_hex(&would_write))),
                );
            }
            Err(err) => {
                return Err(JsonRpcError::domain_error(format!(
                    "failed to inspect Store destination `{relative}`: {err}"
                ))
                .into());
            }
        }
    }
    for removed in &preview_removed {
        if preview.paths.store_root().as_path().join(removed).exists() {
            continue;
        }
        let target = store_root.join(removed);
        refuse_store_symlinks(store_root, &target).map_err(import_error_to_jsonrpc)?;
        match std::fs::symlink_metadata(&target) {
            Ok(meta) if !overwrites.iter().any(|path| path == removed) => {
                overwrites.push(removed.clone());
                let existing =
                    read_bounded_bytes(&target, MAX_STORE_FILE_BYTES).map_err(|err| {
                        JsonRpcError::domain_error(format!(
                            "failed to read existing Store file `{removed}`: {err}"
                        ))
                    })?;
                changes.insert(
                    removed.clone(),
                    (preview_before_state(meta.len(), existing.as_deref()), None),
                );
            }
            Ok(_) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => {
                return Err(JsonRpcError::domain_error(format!(
                    "failed to inspect Store destination `{removed}`: {err}"
                ))
                .into());
            }
        }
    }
    let expected_before: BTreeMap<String, PreviewBeforeState> = changes
        .iter()
        .map(|(relative, (before, _))| (relative.clone(), before.clone()))
        .collect();
    if !overwrites.is_empty() || (params.confirmed_preview.is_some() && !changes.is_empty()) {
        // Bind confirmation to the actual Store changes, including additions paired with
        // replacements. Native bytes outside the imported sections never reach the identifier.
        let fingerprint = import_preview_fingerprint(&source, &changes)?;
        if !params.overwrite {
            return Err(JsonRpcError::import_destination_exists(&overwrites, fingerprint).into());
        }
        if params.confirmed_preview.as_deref() != Some(fingerprint.as_str())
            || overwrites
                .iter()
                .any(|path| !params.confirmed_paths.contains(path))
        {
            if overwrites.is_empty() {
                overwrites.extend(changes.keys().cloned());
            }
            return Err(JsonRpcError::import_unconfirmed_changes(&overwrites, fingerprint).into());
        }
    }

    let skipped_secret_count = preview.report.skipped_secrets.len();
    let real_report = match promote_import_preview(
        paths,
        &preview.paths,
        &preview.report,
        &source,
        &preview.source_bytes,
        Some(&expected_before),
    ) {
        Ok(report) => report,
        Err(failure) => {
            return Err(ImportFileFailure {
                changed_paths: changed_paths_from(paths, &failure.report),
                error: Box::new(failure.error),
            });
        }
    };
    let written = store_relative_paths(paths, &real_report.imported_files);
    let removed = store_relative_paths(paths, &real_report.removed_files);
    let changed_paths = changed_paths_from(paths, &real_report);

    let store_path = written
        .last()
        .cloned()
        .or_else(|| removed.first().cloned())
        .or_else(|| expected.map(str::to_owned))
        .or_else(|| destinations.first().cloned())
        .unwrap_or_default();
    let bytes_written = match real_report
        .imported_files
        .iter()
        .try_fold(0usize, |total, path| {
            let meta = std::fs::metadata(path).map_err(|err| {
                JsonRpcError::domain_error(format!(
                    "failed to inspect imported Store file `{}`: {err}",
                    path.display()
                ))
            })?;
            let len = usize::try_from(meta.len()).map_err(|_| {
                JsonRpcError::domain_error("imported Store file size does not fit usize")
            })?;
            Ok::<usize, JsonRpcError>(total.saturating_add(len))
        }) {
        Ok(bytes) => bytes,
        Err(error) => {
            return Err(ImportFileFailure {
                changed_paths,
                error: Box::new(error),
            });
        }
    };

    Ok(ImportFileOutcome {
        store_path,
        bytes_written,
        skipped_secret_count,
        changed_paths,
    })
}

fn preview_store_entries(
    paths: &DaemonPaths,
    source: &Path,
    classified: Option<&NativeTargetKind>,
) -> Result<Vec<String>, JsonRpcError> {
    let mut entries = Vec::new();
    match classified {
        Some(
            NativeTargetKind::ClaudeRootRule
            | NativeTargetKind::ClaudeTopicRule { .. }
            | NativeTargetKind::AgyRootRule
            | NativeTargetKind::AgyTopicRule { .. },
        )
        | None => entries.push("rules".to_owned()),
        Some(NativeTargetKind::ClaudeSkill { skill_name, .. }) => {
            entries.push(format!("skills/{skill_name}"));
            push_resolved_skill_dir(paths, source, Harness::Claude, skill_name, &mut entries)?;
        }
        Some(NativeTargetKind::AgySkill { skill_name, .. }) => {
            entries.push(format!("skills/{skill_name}"));
            push_resolved_skill_dir(paths, source, Harness::Agy, skill_name, &mut entries)?;
        }
        Some(NativeTargetKind::ClaudeCommand { .. }) => entries.push("commands".to_owned()),
        Some(NativeTargetKind::ClaudeAgent { .. }) => entries.push("agents".to_owned()),
        Some(NativeTargetKind::ClaudeMcpConfig | NativeTargetKind::AgyMcpConfig) => {
            entries.push("mcp".to_owned());
        }
        Some(NativeTargetKind::ClaudeSettings) => {
            for entry in ["policies", "hooks", "settings.toml"] {
                entries.push(entry.to_owned());
            }
        }
        Some(NativeTargetKind::AgyHooks) => entries.push("hooks".to_owned()),
        Some(NativeTargetKind::AgySettings) => entries.push("settings.toml".to_owned()),
    }
    Ok(entries)
}

fn push_resolved_skill_dir(
    paths: &DaemonPaths,
    source: &Path,
    harness: Harness,
    skill_name: &str,
    entries: &mut Vec<String>,
) -> Result<(), JsonRpcError> {
    let store_root = paths.store_root().as_path();
    let target =
        crate::import::resolve_store_skill_dir(paths, store_root, source, harness, skill_name)
            .map_err(import_error_to_jsonrpc)?;
    let relative = target.strip_prefix(store_root).map_err(|_| {
        JsonRpcError::domain_error(format!(
            "resolved import target `{}` is outside the Store",
            target.display()
        ))
    })?;
    let relative = store_rel_string(relative);
    if !entries.contains(&relative) {
        entries.push(relative);
    }
    Ok(())
}

fn copy_store_for_preview(
    source: &Path,
    destination: &Path,
    entries: &[String],
    tolerate_oversized: bool,
) -> Result<(), JsonRpcError> {
    std::fs::create_dir_all(destination).map_err(|err| {
        JsonRpcError::domain_error(format!("failed to create import preview Store: {err}"))
    })?;
    for entry in entries {
        let from = source.join(entry);
        refuse_store_symlinks(source, &from).map_err(import_error_to_jsonrpc)?;
        if std::fs::symlink_metadata(&from).is_ok() {
            let skill_tree = entry == "skills" || entry.starts_with("skills/");
            let mut total_bytes = 0_u64;
            copy_path_for_preview(
                &from,
                &destination.join(entry),
                tolerate_oversized,
                skill_tree,
                &mut total_bytes,
            )?;
        }
    }
    Ok(())
}

fn read_preview_bytes(path: &Path) -> std::io::Result<Vec<u8>> {
    read_bounded_bytes(path, MAX_STORE_FILE_BYTES)?.ok_or_else(|| {
        std::io::Error::new(
            ErrorKind::InvalidData,
            format!("file exceeds maximum size of {MAX_STORE_FILE_BYTES} bytes"),
        )
    })
}

fn copy_path_for_preview(
    from: &Path,
    to: &Path,
    tolerate_oversized: bool,
    skill_tree: bool,
    total_bytes: &mut u64,
) -> Result<(), JsonRpcError> {
    let meta = std::fs::symlink_metadata(from).map_err(|err| {
        JsonRpcError::domain_error(format!(
            "failed to inspect Store path `{}` for import preview: {err}",
            from.display()
        ))
    })?;
    if is_store_link(&meta) {
        return Err(JsonRpcError::domain_error(format!(
            "refusing to copy Store symlink `{}` into the import preview",
            from.display()
        )));
    }
    if meta.is_dir() {
        std::fs::create_dir_all(to).map_err(|err| {
            JsonRpcError::domain_error(format!(
                "failed to create preview directory `{}`: {err}",
                to.display()
            ))
        })?;
        let entries = std::fs::read_dir(from).map_err(|err| {
            JsonRpcError::domain_error(format!(
                "failed to read Store directory `{}` for import preview: {err}",
                from.display()
            ))
        })?;
        for entry in entries {
            let entry = entry.map_err(|err| {
                JsonRpcError::domain_error(format!(
                    "failed to read Store directory `{}` for import preview: {err}",
                    from.display()
                ))
            })?;
            copy_path_for_preview(
                &entry.path(),
                &to.join(entry.file_name()),
                tolerate_oversized,
                skill_tree,
                total_bytes,
            )?;
        }
    } else if meta.is_file() {
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).map_err(|err| {
                JsonRpcError::domain_error(format!(
                    "failed to create preview directory `{}`: {err}",
                    parent.display()
                ))
            })?;
        }
        let copy_error = |err: std::io::Error| {
            JsonRpcError::domain_error(format!(
                "failed to copy `{}` into the import preview: {err}",
                from.display()
            ))
        };
        // Skill support files can legitimately exceed the single Store file bound: package
        // install accepts blobs up to MAX_BLOB_BYTES and whole trees up to MAX_PACKAGE_BYTES.
        // SKILL.md stays on the Store Markdown bound.
        let is_skill_md = from.file_name().is_some_and(|name| name == "SKILL.md");
        let support_file = skill_tree && !is_skill_md;
        let per_file = if support_file {
            MAX_BLOB_BYTES
        } else {
            MAX_STORE_FILE_BYTES
        };
        let remaining = MAX_PACKAGE_BYTES.saturating_sub(*total_bytes);
        let limit = if skill_tree {
            per_file.min(remaining)
        } else {
            per_file
        };
        match read_bounded_bytes(from, limit) {
            Ok(Some(bytes)) => {
                if skill_tree {
                    *total_bytes = total_bytes.saturating_add(bytes.len() as u64);
                    if *total_bytes > MAX_PACKAGE_BYTES {
                        return Err(JsonRpcError::domain_error(format!(
                            "skill tree `{}` exceeds maximum total size of {MAX_PACKAGE_BYTES} bytes",
                            from.display()
                        )));
                    }
                }
                std::fs::write(to, bytes).map_err(copy_error)?;
            }
            Ok(None) if skill_tree && remaining < per_file => {
                return Err(JsonRpcError::domain_error(format!(
                    "skill tree `{}` exceeds maximum total size of {MAX_PACKAGE_BYTES} bytes",
                    from.display()
                )));
            }
            // An oversized Store file stays absent from the preview. The import fingerprint
            // records its own state, so it cannot share a missing file's preview ID.
            Ok(None) if tolerate_oversized => {}
            Ok(None) => {
                return Err(copy_error(std::io::Error::new(
                    ErrorKind::InvalidData,
                    format!("file exceeds maximum size of {per_file} bytes"),
                )));
            }
            Err(err) => return Err(copy_error(err)),
        }
    }
    Ok(())
}

fn store_relative_paths(paths: &DaemonPaths, files: &[PathBuf]) -> Vec<String> {
    files
        .iter()
        .filter_map(|file| file.strip_prefix(paths.store_root().as_path()).ok())
        .map(store_rel_string)
        .collect()
}

fn store_rel_string(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn reanchor_preview_error(
    error: crate::import::ImportError,
    preview_store_root: &Path,
    store_root: &Path,
) -> crate::import::ImportError {
    use crate::import::ImportError;

    let reanchor = |path: PathBuf| {
        path.strip_prefix(preview_store_root)
            .map_or(path.clone(), |relative| store_root.join(relative))
    };

    match error {
        ImportError::UnmappableAdopt {
            native_path,
            store_path,
            reason,
        } => ImportError::UnmappableAdopt {
            native_path,
            store_path: reanchor(store_path),
            reason,
        },
        ImportError::ReadDir { path, source } => ImportError::ReadDir {
            path: reanchor(path),
            source,
        },
        ImportError::ReadFile { path, source } => ImportError::ReadFile {
            path: reanchor(path),
            source,
        },
        ImportError::FileTooLarge { path, max_bytes } => ImportError::FileTooLarge {
            path: reanchor(path),
            max_bytes,
        },
        ImportError::WriteFile { path, source } => ImportError::WriteFile {
            path: reanchor(path),
            source,
        },
        ImportError::CreateDir { path, source } => ImportError::CreateDir {
            path: reanchor(path),
            source,
        },
        ImportError::ParseJson { path, source } => ImportError::ParseJson {
            path: reanchor(path),
            source,
        },
        ImportError::ParseToml { path, source } => ImportError::ParseToml {
            path: reanchor(path),
            source,
        },
        ImportError::SerializeToml { path, source } => ImportError::SerializeToml {
            path: reanchor(path),
            source,
        },
        ImportError::MissingSourceFile { path } => ImportError::MissingSourceFile {
            path: reanchor(path),
        },
        ImportError::UnsupportedSingleFile { path } => ImportError::UnsupportedSingleFile {
            path: reanchor(path),
        },
        ImportError::UnclassifiedRootRule { path } => ImportError::UnclassifiedRootRule {
            path: reanchor(path),
        },
        ImportError::SymlinkTarget { path } => ImportError::SymlinkTarget {
            path: reanchor(path),
        },
        ImportError::VariantTargetConflict {
            native_path,
            target,
            native_name,
        } => ImportError::VariantTargetConflict {
            native_path,
            target: reanchor(target),
            native_name,
        },
        other @ (ImportError::Store(_)
        | ImportError::StoreLoad(_)
        | ImportError::Markdown { .. }
        | ImportError::PromptIo(_)
        | ImportError::InvalidVarName { .. }
        | ImportError::Conditional(_)
        | ImportError::Manifest(_)
        | ImportError::Machine(_)
        | ImportError::Drift(_)
        | ImportError::IntoSource(_)
        | ImportError::IntoSourceManifest { .. }) => other,
    }
}

fn import_error_to_jsonrpc(error: crate::import::ImportError) -> JsonRpcError {
    match error {
        crate::import::ImportError::MissingSourceFile { .. }
        | crate::import::ImportError::UnsupportedSingleFile { .. }
        | crate::import::ImportError::UnclassifiedRootRule { .. } => {
            JsonRpcError::invalid_params(error.to_string())
        }
        other => JsonRpcError::domain_error(other.to_string()),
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
        crate::generate::approval::approve(&paths, &parsed.ids, false)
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
                let written: Vec<_> = written_files
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect();
                let removed: Vec<_> = removed_files
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect();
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
            pending_approvals: report.pending_approvals,
        })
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
mod tests {
    use super::{
        ImportReport, MAX_STORE_FILE_BYTES, PreviewBeforeState, changed_paths_from,
        import_preview_fingerprint, preview_before_state, preview_import, promote_import_preview,
        read_import_source, reanchor_preview_error,
    };
    use crate::{DaemonPaths, PathOverrides};
    use zaino_harness::{FilePermissions, NativeTargetKind, classify_native_path};

    #[test]
    fn preview_promotion_commits_previewed_bytes_after_source_change() -> anyhow::Result<()> {
        let tmp = tempfile::TempDir::new()?;
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home)?;
        let paths = DaemonPaths::resolve(&PathOverrides {
            home_dir: Some(home.clone()),
            store_dir: Some(tmp.path().join("store")),
            config_dir: Some(tmp.path().join("config")),
            data_dir: Some(tmp.path().join("data")),
            ..PathOverrides::default()
        })?;
        zaino_config::init_store(paths.store_root())?;
        let store = paths.store_root().as_path();
        let untouched = store.join("mcp/keep.toml");
        std::fs::write(&untouched, "command = \"keep\"\n")?;

        let source = home.join(".claude.json");
        std::fs::write(
            &source,
            r#"{"mcpServers":{"from-preview":{"command":"preview-bin"}}}"#,
        )?;
        let canonical_home = std::fs::canonicalize(paths.home_dir())?;
        let canonical_claude = paths.claude_paths();
        let source = std::fs::canonicalize(&source)?;
        let classified = classify_native_path(&canonical_home, &canonical_claude, &source);
        assert!(matches!(
            classified,
            Some(NativeTargetKind::ClaudeMcpConfig)
        ));
        let source_bytes =
            read_import_source(&source).map_err(|err| anyhow::anyhow!(err.message))?;
        let preview = preview_import(
            &paths,
            &source,
            source_bytes,
            classified.as_ref(),
            None,
            true,
        )
        .map_err(|err| anyhow::anyhow!(err.message))?;

        std::fs::write(
            &source,
            r#"{"mcpServers":{"from-commit":{"command":"commit-bin"}}}"#,
        )?;
        promote_import_preview(
            &paths,
            &preview.paths,
            &preview.report,
            &source,
            &preview.source_bytes,
            None,
        )
        .map_err(|err| anyhow::anyhow!(err.error.message))?;

        assert!(store.join("mcp/from-preview.toml").is_file());
        assert!(!store.join("mcp/from-commit.toml").exists());
        assert_eq!(std::fs::read_to_string(&untouched)?, "command = \"keep\"\n");
        Ok(())
    }

    #[test]
    fn import_source_rejects_files_over_max_store_file_bytes() -> anyhow::Result<()> {
        let tmp = tempfile::TempDir::new()?;
        let source = tmp.path().join("oversized.sh");
        let oversized = usize::try_from(MAX_STORE_FILE_BYTES + 1)?;
        std::fs::write(&source, vec![b'A'; oversized])?;
        let source = std::fs::canonicalize(&source)?;
        let error = read_import_source(&source)
            .err()
            .ok_or_else(|| anyhow::anyhow!("oversized source must be rejected"))?;
        assert!(
            error.message.contains("exceeds maximum size"),
            "error: {}",
            error.message
        );
        Ok(())
    }

    #[test]
    fn oversized_existing_store_file_has_a_distinct_preview_state() -> anyhow::Result<()> {
        let tmp = tempfile::TempDir::new()?;
        let target = tmp.path().join("mcp/demo.toml");
        std::fs::create_dir_all(target.parent().expect("target parent"))?;
        let oversized = usize::try_from(MAX_STORE_FILE_BYTES + 1)?;
        std::fs::write(&target, vec![b'A'; oversized])?;
        let meta = std::fs::metadata(&target)?;
        let existing = crate::import::read_bounded_bytes(&target, MAX_STORE_FILE_BYTES)?;
        assert!(
            existing.is_none(),
            "fixture must exceed the Store file bound"
        );

        let oversized_state = preview_before_state(meta.len(), existing.as_deref());
        assert_eq!(
            oversized_state,
            PreviewBeforeState::Oversized { len: meta.len() }
        );
        assert_ne!(oversized_state, PreviewBeforeState::Missing);

        let source = tmp.path().join(".claude.json");
        let written = zaino_config::sha256_hex(b"new-demo");
        let missing_changes = std::collections::BTreeMap::from([(
            "mcp/demo.toml".to_owned(),
            (PreviewBeforeState::Missing, Some(written.clone())),
        )]);
        let oversized_changes = std::collections::BTreeMap::from([(
            "mcp/demo.toml".to_owned(),
            (oversized_state, Some(written)),
        )]);
        let missing_fingerprint = import_preview_fingerprint(&source, &missing_changes)
            .map_err(|err| anyhow::anyhow!(err.message))?;
        let oversized_fingerprint = import_preview_fingerprint(&source, &oversized_changes)
            .map_err(|err| anyhow::anyhow!(err.message))?;
        assert_ne!(
            missing_fingerprint, oversized_fingerprint,
            "missing and oversized destinations must not share a preview ID"
        );
        Ok(())
    }

    #[test]
    fn reanchor_preview_error_maps_every_store_path() {
        use crate::import::ImportError;
        use std::path::PathBuf;

        let preview = PathBuf::from("/tmp/preview/store");
        let real = PathBuf::from("/home/user/.zaino");
        let preview_file = preview.join("rules/a.md");
        let real_file = real.join("rules/a.md");
        let native = PathBuf::from("/home/user/.claude/rules/a.md");
        let cases = vec![
            ImportError::ReadDir {
                path: preview_file.clone(),
                source: std::io::Error::other("io"),
            },
            ImportError::ReadFile {
                path: preview_file.clone(),
                source: std::io::Error::other("io"),
            },
            ImportError::FileTooLarge {
                path: preview_file.clone(),
                max_bytes: 1,
            },
            ImportError::WriteFile {
                path: preview_file.clone(),
                source: std::io::Error::other("io"),
            },
            ImportError::CreateDir {
                path: preview_file.clone(),
                source: std::io::Error::other("io"),
            },
            ImportError::MissingSourceFile {
                path: preview_file.clone(),
            },
            ImportError::UnsupportedSingleFile {
                path: preview_file.clone(),
            },
            ImportError::UnclassifiedRootRule {
                path: preview_file.clone(),
            },
            ImportError::SymlinkTarget {
                path: preview_file.clone(),
            },
            ImportError::UnmappableAdopt {
                native_path: native.clone(),
                store_path: preview_file.clone(),
                reason: "unmappable".to_owned(),
            },
        ];

        for error in cases {
            let message = reanchor_preview_error(error, &preview, &real).to_string();
            assert!(
                !message.contains(&preview.display().to_string()),
                "preview path leaked to the client: {message}"
            );
            assert!(
                message.contains(&real_file.display().to_string()),
                "real Store path missing: {message}"
            );
        }
    }

    fn test_paths(root: &std::path::Path, name: &str) -> anyhow::Result<DaemonPaths> {
        let base = root.join(name);
        Ok(DaemonPaths::resolve(&PathOverrides {
            home_dir: Some(base.join("home")),
            store_dir: Some(base.join("store")),
            config_dir: Some(base.join("config")),
            data_dir: Some(base.join("data")),
            ..PathOverrides::default()
        })?)
    }

    #[test]
    fn promotion_keeps_a_file_that_still_exists_in_the_preview_store() -> anyhow::Result<()> {
        let tmp = tempfile::TempDir::new()?;
        let real = test_paths(tmp.path(), "real")?;
        let preview = test_paths(tmp.path(), "preview")?;
        let real_target = real.store_root().as_path().join("mcp/overlap.toml");
        let preview_target = preview.store_root().as_path().join("mcp/overlap.toml");
        std::fs::create_dir_all(real_target.parent().expect("real parent"))?;
        std::fs::create_dir_all(preview_target.parent().expect("preview parent"))?;
        std::fs::write(&real_target, "old")?;
        std::fs::write(&preview_target, "new")?;

        let mut report = ImportReport::default();
        report.imported_files.push(preview_target.clone());
        report
            .imported_permissions
            .insert(preview_target.clone(), FilePermissions::Default);
        report.removed_files.push(preview_target);
        let source = tmp.path().join("source.json");
        std::fs::write(&source, b"{}")?;
        promote_import_preview(&real, &preview, &report, &source, b"{}", None)
            .map_err(|err| anyhow::anyhow!(err.error.message))?;

        assert_eq!(std::fs::read_to_string(&real_target)?, "new");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn promotion_refuses_a_symlink_at_the_second_target_before_writing() -> anyhow::Result<()> {
        let tmp = tempfile::TempDir::new()?;
        let real = test_paths(tmp.path(), "real")?;
        let preview = test_paths(tmp.path(), "preview")?;
        let real_first = real.store_root().as_path().join("mcp/first.toml");
        let preview_first = preview.store_root().as_path().join("mcp/first.toml");
        let preview_second = preview.store_root().as_path().join("mcp/second.toml");
        std::fs::create_dir_all(real_first.parent().expect("real parent"))?;
        std::fs::create_dir_all(preview_first.parent().expect("preview parent"))?;
        std::fs::write(&preview_first, "first")?;
        std::fs::write(&preview_second, "second")?;
        let outside = tmp.path().join("outside.toml");
        std::fs::write(&outside, "outside")?;
        std::os::unix::fs::symlink(
            &outside,
            real.store_root().as_path().join("mcp/second.toml"),
        )?;

        let mut report = ImportReport::default();
        for preview_file in [&preview_first, &preview_second] {
            report.imported_files.push(preview_file.clone());
            report
                .imported_permissions
                .insert(preview_file.clone(), FilePermissions::Default);
        }
        let source = tmp.path().join("source.json");
        std::fs::write(&source, b"{}")?;
        let failure = promote_import_preview(&real, &preview, &report, &source, b"{}", None)
            .expect_err("second target is a symlink");

        assert!(!real_first.exists(), "first target must not be written");
        assert_eq!(std::fs::read_to_string(&outside)?, "outside");
        assert_eq!(
            failure.report.imported_files,
            Vec::<std::path::PathBuf>::new()
        );
        Ok(())
    }

    #[test]
    fn promotion_write_failure_lists_only_written_paths() -> anyhow::Result<()> {
        let tmp = tempfile::TempDir::new()?;
        let real = test_paths(tmp.path(), "real")?;
        let preview = test_paths(tmp.path(), "preview")?;
        let real_first = real.store_root().as_path().join("mcp/first.toml");
        let preview_first = preview.store_root().as_path().join("mcp/first.toml");
        let preview_second = preview.store_root().as_path().join("mcp/second.toml");
        std::fs::create_dir_all(real_first.parent().expect("real parent"))?;
        std::fs::create_dir_all(preview_first.parent().expect("preview parent"))?;
        std::fs::write(&preview_first, "first")?;
        std::fs::write(&preview_second, "second")?;
        // The preview report is synthetic (built by hand below), so the directory at the
        // second real target blocks the atomic rename for every user without touching a preview.
        std::fs::create_dir(real.store_root().as_path().join("mcp/second.toml"))?;

        let mut report = ImportReport::default();
        for preview_file in [&preview_first, &preview_second] {
            report.imported_files.push(preview_file.clone());
            report
                .imported_permissions
                .insert(preview_file.clone(), FilePermissions::Default);
        }
        let source = tmp.path().join("source.json");
        std::fs::write(&source, b"{}")?;
        let failure = promote_import_preview(&real, &preview, &report, &source, b"{}", None)
            .expect_err("second target is a directory");

        assert_eq!(std::fs::read_to_string(&real_first)?, "first");
        assert!(
            failure.error.message.contains("mcp/second.toml"),
            "error must name the failed target: {}",
            failure.error.message
        );
        assert_eq!(failure.report.imported_files, vec![real_first]);
        assert_eq!(
            changed_paths_from(&real, &failure.report),
            vec!["mcp/first.toml".to_owned()]
        );
        Ok(())
    }

    #[test]
    fn promotion_returns_the_partial_report_after_a_later_read_fails() -> anyhow::Result<()> {
        let tmp = tempfile::TempDir::new()?;
        let real = test_paths(tmp.path(), "real")?;
        let preview = test_paths(tmp.path(), "preview")?;
        let real_first = real.store_root().as_path().join("mcp/first.toml");
        let preview_first = preview.store_root().as_path().join("mcp/first.toml");
        let preview_second = preview.store_root().as_path().join("mcp/second.toml");
        std::fs::create_dir_all(real_first.parent().expect("real parent"))?;
        std::fs::create_dir_all(preview_first.parent().expect("preview parent"))?;
        std::fs::write(&preview_first, "first")?;

        let mut report = ImportReport::default();
        for preview_file in [&preview_first, &preview_second] {
            report.imported_files.push(preview_file.clone());
            report
                .imported_permissions
                .insert(preview_file.clone(), FilePermissions::Default);
        }
        let source = tmp.path().join("source.json");
        std::fs::write(&source, b"{}")?;
        let failure = promote_import_preview(&real, &preview, &report, &source, b"{}", None)
            .expect_err("second preview file is missing");

        assert!(real_first.is_file());
        assert!(failure.report.imported_files.contains(&real_first));
        Ok(())
    }

    #[test]
    fn preview_preserves_claude_config_dir_when_equal_to_home_dot_claude() -> anyhow::Result<()> {
        let tmp = tempfile::TempDir::new()?;
        let home = tmp.path().join("home");
        let cc = home.join(".claude");
        std::fs::create_dir_all(&cc)?;
        let paths = DaemonPaths::resolve(&PathOverrides {
            home_dir: Some(home),
            store_dir: Some(tmp.path().join("store")),
            config_dir: Some(tmp.path().join("config")),
            data_dir: Some(tmp.path().join("data")),
            claude_config_dir: Some(cc.clone()),
        })?;
        zaino_config::init_store(paths.store_root())?;

        let source = cc.join(".claude.json");
        std::fs::write(
            &source,
            r#"{"mcpServers":{"vps-mcp":{"command":"vps-bin"}}}"#,
        )?;
        let source = std::fs::canonicalize(&source)?;
        let canonical_home = std::fs::canonicalize(paths.home_dir())?;
        let classified = classify_native_path(&canonical_home, &paths.claude_paths(), &source);
        assert!(matches!(
            classified,
            Some(NativeTargetKind::ClaudeMcpConfig)
        ));

        let source_bytes =
            read_import_source(&source).map_err(|err| anyhow::anyhow!(err.message))?;
        let preview = preview_import(
            &paths,
            &source,
            source_bytes,
            classified.as_ref(),
            None,
            true,
        )
        .map_err(|err| anyhow::anyhow!(err.message))?;
        assert!(
            preview
                .paths
                .store_root()
                .as_path()
                .join("mcp/vps-mcp.toml")
                .is_file(),
            "expected mcp/vps-mcp.toml in preview store, got imported_files: {:?}",
            preview.report.imported_files
        );
        Ok(())
    }
}
