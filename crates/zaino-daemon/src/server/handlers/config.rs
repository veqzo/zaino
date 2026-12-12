//! Store config listing, reading, adopting, importing, and regenerating RPC handlers.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use serde_json::Value;
use zaino_config::{StoreSnapshot, estimate_tokens, load_store, sha256_hex};
use zaino_harness::{FilePermissions, Harness, NativeTargetKind, classify_native_path};
use zaino_protocol::{
    ConfigAdoptParams, ConfigAdoptResult, ConfigCategoryKind, ConfigImportFileParams,
    ConfigImportFileResult, ConfigListParams, ConfigListResult, ConfigReadParams, ConfigReadResult,
    ConfigRegenerateParams, ConfigRegenerateResult, JsonRpcError, StoreEntrySummary,
};

use crate::drift::{
    DriftedStoreTarget, drifted_store_targets, one_to_one_store_path, record_adopted_path,
};
use crate::generate::{GenerateOptions, load_manifest, run_generate_with_options};
use crate::identity::resolve_machine_role;
use crate::import::{
    ImportReport, ImportSource, MAX_STORE_FILE_BYTES, NonInteractiveSecretPrompter, OverwriteMode,
    import_path_with_source_and_machine, read_bounded_bytes, refuse_store_symlinks,
    remove_store_file, resolve_adopt_machine, write_store_file,
};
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
    let rel = validate_store_rel_path(&parsed.path)?;
    let paths = state.paths.clone();
    let result = run_blocking(move || {
        let target = resolve_store_path_no_symlinks(paths.store_root().as_path(), &rel)?;
        let meta = std::fs::symlink_metadata(&target).map_err(|err| {
            JsonRpcError::domain_error(format!("failed to read `{}`: {err}", parsed.path))
        })?;
        if meta.file_type().is_symlink() || !meta.is_file() {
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
    let (rel, recorded_hash) = validate_adopt_target(paths, source_path, store_path)?;
    let source = std::fs::canonicalize(source_path).map_err(|err| {
        JsonRpcError::domain_error(format!("failed to resolve source path: {err}"))
    })?;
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
    let tracked_sources = [store_rel_string(&rel)];
    let preview = preview_import(
        paths,
        &source,
        source_bytes,
        classified.as_ref(),
        Some(&tracked_sources),
    )?;
    if !preview.report.skipped_files.is_empty() {
        return Err(skipped_secret_error().into());
    }
    let skipped_secret_count = preview.report.skipped_secrets.len();
    let warning_count = preview.report.warnings.len();
    let preview_destination = preview.paths.store_root().as_path().join(&rel);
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

fn validate_adopt_target(
    paths: &DaemonPaths,
    source_path: &str,
    store_path: &str,
) -> Result<(PathBuf, String), JsonRpcError> {
    let source = PathBuf::from(source_path);
    if !source.is_absolute() {
        return Err(JsonRpcError::invalid_params(
            "source_path must be an absolute path",
        ));
    }
    let rel = validate_store_rel_path(store_path)?;
    let store_rel = rel.to_string_lossy().replace('\\', "/");
    let manifest = load_manifest(&paths.state_manifest_path())
        .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
    let Some(manifest) = manifest else {
        return Err(JsonRpcError::invalid_params(
            "config.adopt requires a native target generated by Zaino",
        ));
    };
    let Some((_, entry)) = manifest
        .entries
        .iter()
        .find(|(tracked, _)| paths_lexically_equal(tracked, &source))
    else {
        return Err(JsonRpcError::invalid_params(
            "config.adopt requires a native target generated by Zaino",
        ));
    };
    let expected = one_to_one_store_path(paths, &source, entry)
        .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
    let Some(expected) = expected else {
        return Err(JsonRpcError::invalid_params(
            "config.adopt is only available for 1:1 Store files",
        ));
    };
    if expected != store_rel {
        return Err(JsonRpcError::invalid_params(
            "store_path does not match the native target",
        ));
    }
    Ok((rel, entry.content_hash.clone()))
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
            permissions,
        });
    }
    let mut removals = Vec::new();
    for preview_file in &preview_report.removed_files {
        let relative = preview_relative(preview_file, preview_root, &mut report)?;
        if !preview_root.join(relative).exists() {
            removals.push(store_root.join(relative));
        }
    }

    for write in &writes {
        if let Err(err) = refuse_store_symlinks(store_root, &write.target) {
            return Err(promotion_failure(&mut report, import_error_to_jsonrpc(err)));
        }
    }
    for target in &removals {
        if let Err(err) = refuse_store_symlinks(store_root, target) {
            return Err(promotion_failure(&mut report, import_error_to_jsonrpc(err)));
        }
    }

    for write in &writes {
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
    for target in &removals {
        if let Err(err) = remove_store_file(store_root, target, &mut report) {
            return Err(promotion_failure(&mut report, import_error_to_jsonrpc(err)));
        }
    }
    if !report.imported_files.is_empty()
        && let Err(err) = record_adopted_path(paths, source, &report, source_bytes)
    {
        return Err(promotion_failure(
            &mut report,
            JsonRpcError::domain_error(err.to_string()),
        ));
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

fn import_file_into_store(
    paths: &DaemonPaths,
    params: &ConfigImportFileParams,
) -> Result<ImportFileOutcome, ImportFileFailure> {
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
    let preview = preview_import(paths, &source, source_bytes, classified.as_ref(), None)?;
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

    let expected = params
        .store_path
        .as_deref()
        .map(|raw| validate_store_rel_path(raw).map(|rel| store_rel_string(&rel)))
        .transpose()?;
    if let Some(expected) = &expected
        && !destinations
            .iter()
            .any(|destination| destination == expected)
    {
        return Err(JsonRpcError::invalid_params(format!(
            "store_path `{expected}` does not match the classified destination"
        ))
        .into());
    }

    let mut changed = Vec::new();
    for (relative, preview_absolute) in &preview_entries {
        let target = paths.store_root().as_path().join(relative);
        match std::fs::symlink_metadata(&target) {
            Ok(meta) if meta.file_type().is_symlink() => {
                if !params.overwrite {
                    return Err(JsonRpcError::domain_error(format!(
                        "Store destination `{relative}` is a symlink"
                    ))
                    .into());
                }
            }
            Ok(_) => {
                let existing =
                    read_bounded_bytes(&target, MAX_STORE_FILE_BYTES).map_err(|err| {
                        JsonRpcError::domain_error(format!(
                            "failed to read existing Store file `{relative}`: {err}"
                        ))
                    })?;
                let would_write = read_preview_bytes(preview_absolute).map_err(|err| {
                    JsonRpcError::domain_error(format!(
                        "failed to read import preview for `{relative}`: {err}"
                    ))
                })?;
                if existing.as_deref() != Some(&would_write) {
                    changed.push(relative.clone());
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {}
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
        let target = paths.store_root().as_path().join(removed);
        match std::fs::symlink_metadata(&target) {
            Ok(meta) if meta.file_type().is_symlink() => {
                if !params.overwrite {
                    return Err(JsonRpcError::domain_error(format!(
                        "Store destination `{removed}` is a symlink"
                    ))
                    .into());
                }
            }
            Ok(_) if !changed.iter().any(|path| path == removed) => {
                changed.push(removed.clone());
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
    if params.overwrite {
        if changed
            .iter()
            .any(|path| !params.confirmed_paths.contains(path))
        {
            return Err(JsonRpcError::import_unconfirmed_changes(&changed).into());
        }
    } else if !changed.is_empty() {
        return Err(JsonRpcError::import_destination_exists(&changed).into());
    }

    let skipped_secret_count = preview.report.skipped_secrets.len();
    let real_report = match promote_import_preview(
        paths,
        &preview.paths,
        &preview.report,
        &source,
        &preview.source_bytes,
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
        .or(expected)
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
) -> Result<(), JsonRpcError> {
    std::fs::create_dir_all(destination).map_err(|err| {
        JsonRpcError::domain_error(format!("failed to create import preview Store: {err}"))
    })?;
    for entry in entries {
        let from = source.join(entry);
        if std::fs::symlink_metadata(&from).is_ok() {
            copy_path_for_preview(&from, &destination.join(entry))?;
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

fn copy_path_for_preview(from: &Path, to: &Path) -> Result<(), JsonRpcError> {
    let meta = std::fs::symlink_metadata(from).map_err(|err| {
        JsonRpcError::domain_error(format!(
            "failed to inspect Store path `{}` for import preview: {err}",
            from.display()
        ))
    })?;
    if meta.file_type().is_symlink() {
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
            copy_path_for_preview(&entry.path(), &to.join(entry.file_name()))?;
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
        read_preview_bytes(from)
            .and_then(|bytes| std::fs::write(to, bytes))
            .map_err(|err| {
                JsonRpcError::domain_error(format!(
                    "failed to copy `{}` into the import preview: {err}",
                    from.display()
                ))
            })?;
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
        | ImportError::Drift(_)) => other,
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

fn resolve_store_path_no_symlinks(store_root: &Path, rel: &Path) -> Result<PathBuf, JsonRpcError> {
    let mut cur = store_root.to_path_buf();
    let mut components = rel.components().peekable();
    while let Some(comp) = components.next() {
        cur.push(comp);
        let is_last = components.peek().is_none();
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(JsonRpcError::domain_error(format!(
                        "Store path `{}` traverses a symlink",
                        rel.display()
                    )));
                }
                if !is_last && !meta.is_dir() {
                    return Err(JsonRpcError::domain_error(format!(
                        "Store parent `{}` is not a directory",
                        cur.display()
                    )));
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => {
                return Err(JsonRpcError::domain_error(format!(
                    "failed to inspect Store path `{}`: {err}",
                    rel.display()
                )));
            }
        }
    }
    Ok(cur)
}

fn is_disallowed_store_component(seg: &str) -> bool {
    if seg.contains(':') {
        return true;
    }
    let trimmed = seg.trim_end_matches(['.', ' ']);
    if trimmed.eq_ignore_ascii_case(".git") {
        return true;
    }
    trimmed.len() > 4
        && trimmed[..4].eq_ignore_ascii_case("git~")
        && trimmed[4..].bytes().all(|b| b.is_ascii_digit())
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
                if is_disallowed_store_component(&s) {
                    return Err(JsonRpcError::invalid_params(
                        "store path contains a disallowed component",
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

pub(super) async fn handle_config_regenerate(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: ConfigRegenerateParams = parse_params(params)?;
    let _guard = state.mutation_lock.lock().await;
    let paths = state.paths.clone();
    let env_role = state.env_role.clone();
    let overwrite = overwrite_paths(&parsed.overwrite)?;
    let result = run_blocking(move || {
        let machine = resolve_required_machine(&paths)?;
        let options = GenerateOptions {
            overwrite,
            role: resolve_machine_role(&paths, env_role.as_deref())
                .map_err(|err| JsonRpcError::domain_error(err.to_string()))?,
        };
        let report = run_generate_with_options(&paths, &machine, &options)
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

#[cfg(test)]
mod tests {
    use super::{
        ImportReport, MAX_STORE_FILE_BYTES, changed_paths_from, preview_import,
        promote_import_preview, read_import_source, reanchor_preview_error,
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
        let preview = preview_import(&paths, &source, source_bytes, classified.as_ref(), None)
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
        promote_import_preview(&real, &preview, &report, &source, b"{}")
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
        let failure = promote_import_preview(&real, &preview, &report, &source, b"{}")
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
        let failure = promote_import_preview(&real, &preview, &report, &source, b"{}")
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
        let failure = promote_import_preview(&real, &preview, &report, &source, b"{}")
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
        let preview = preview_import(&paths, &source, source_bytes, classified.as_ref(), None)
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
