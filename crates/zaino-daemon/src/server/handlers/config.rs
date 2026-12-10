//! Store config listing, reading, adopting, importing, and regenerating RPC handlers.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use serde_json::Value;
use zaino_config::{StoreSnapshot, estimate_tokens, load_store};
use zaino_protocol::{
    ConfigAdoptParams, ConfigAdoptResult, ConfigCategoryKind, ConfigImportFileParams,
    ConfigImportFileResult, ConfigListParams, ConfigListResult, ConfigReadParams, ConfigReadResult,
    ConfigRegenerateParams, ConfigRegenerateResult, JsonRpcError, MAX_FRAME_SIZE_BYTES,
    StoreEntrySummary,
};

use crate::drift::{DriftedStoreTarget, drifted_store_targets, one_to_one_store_path};
use crate::generate::{GenerateOptions, load_manifest, run_generate_with_options};
use crate::import::{NonInteractiveSecretPrompter, import_path};
use crate::paths::{DaemonPaths, paths_lexically_equal};

const MAX_STORE_FILE_BYTES: u64 = MAX_FRAME_SIZE_BYTES as u64;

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
        if meta.len() > MAX_STORE_FILE_BYTES {
            return Err(JsonRpcError::domain_error(format!(
                "`{}` exceeds maximum file size of {MAX_STORE_FILE_BYTES} bytes",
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

pub(super) async fn handle_config_adopt(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: ConfigAdoptParams = parse_required_params(params)?;
    let _guard = state.mutation_lock.lock().await;
    let paths = state.paths.clone();
    let source_path = parsed.source_path.clone();
    let store_path = parsed.store_path.clone();
    let bytes_written = run_blocking(move || {
        let rel = validate_adopt_target(&paths, &source_path, &store_path)?;
        let source = PathBuf::from(&source_path);
        let mut prompter = NonInteractiveSecretPrompter;
        let report = import_path(&paths, &source, &mut prompter)
            .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        let destination = paths.store_root().as_path().join(&rel);
        if !report
            .imported_files
            .iter()
            .any(|imported| paths_lexically_equal(imported, &destination))
        {
            return Err(JsonRpcError::domain_error(
                "config.adopt did not write the requested Store file",
            ));
        }
        let len = std::fs::metadata(&destination)
            .map_err(|err| {
                JsonRpcError::domain_error(format!("failed to inspect adopted file: {err}"))
            })?
            .len();
        Ok(usize::try_from(len).unwrap_or(usize::MAX))
    })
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

fn validate_adopt_target(
    paths: &DaemonPaths,
    source_path: &str,
    store_path: &str,
) -> Result<PathBuf, JsonRpcError> {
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
            "config.adopt is only available for lossless 1:1 Store files",
        ));
    };
    if expected != store_rel {
        return Err(JsonRpcError::invalid_params(
            "store_path does not match the native target",
        ));
    }
    let drift = crate::drift::detect_drift(paths)
        .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
    if !drift
        .drifted
        .iter()
        .any(|status| paths_lexically_equal(&status.path, &source))
    {
        return Err(JsonRpcError::invalid_params(
            "config.adopt requires a native target with Drift",
        ));
    }
    Ok(rel)
}

pub(super) async fn handle_config_import_file(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: ConfigImportFileParams = parse_required_params(params)?;
    let _guard = state.mutation_lock.lock().await;
    let paths = state.paths.clone();
    let result = run_blocking(move || import_file_into_store(&paths, &parsed)).await?;

    if !result.changed_paths.is_empty() {
        emit_config_changed(
            &state.notifications,
            result.changed_paths.clone(),
            "import_file",
        );
    }
    to_json(&ConfigImportFileResult {
        store_path: result.store_path,
        bytes_written: result.bytes_written,
    })
}

struct ImportFileOutcome {
    store_path: String,
    bytes_written: usize,
    changed_paths: Vec<String>,
}

fn import_file_into_store(
    paths: &DaemonPaths,
    params: &ConfigImportFileParams,
) -> Result<ImportFileOutcome, JsonRpcError> {
    let src = PathBuf::from(&params.source_path);
    if !src.is_absolute() {
        return Err(JsonRpcError::invalid_params(
            "source_path must be an absolute path",
        ));
    }
    let src_meta = std::fs::symlink_metadata(&src)
        .map_err(|err| JsonRpcError::domain_error(format!("failed to inspect source: {err}")))?;
    if !src_meta.is_file() {
        return Err(JsonRpcError::invalid_params(
            "source_path must point to a regular file",
        ));
    }
    if src_meta.len() > MAX_STORE_FILE_BYTES {
        return Err(JsonRpcError::domain_error(format!(
            "source file exceeds maximum size of {MAX_STORE_FILE_BYTES} bytes"
        )));
    }

    // Import into a throwaway Store first. This rejects unsupported sources and reveals the
    // Daemon-chosen destinations before the real Store is touched.
    let preview = tempfile::tempdir().map_err(|err| {
        JsonRpcError::domain_error(format!("failed to create import preview: {err}"))
    })?;
    let preview_paths = DaemonPaths::resolve(&crate::PathOverrides {
        home_dir: Some(paths.home_dir().to_path_buf()),
        store_dir: Some(preview.path().join("store")),
        config_dir: Some(preview.path().join("config")),
        data_dir: Some(preview.path().join("data")),
    })
    .map_err(|err| {
        JsonRpcError::domain_error(format!("failed to prepare import preview: {err}"))
    })?;
    let mut prompter = NonInteractiveSecretPrompter;
    let preview_report =
        import_path(&preview_paths, &src, &mut prompter).map_err(import_error_to_jsonrpc)?;
    let destinations = store_relative_paths(&preview_paths, &preview_report.imported_files);
    if destinations.is_empty() {
        return Err(JsonRpcError::invalid_params(
            "source_path contains no importable Agent config",
        ));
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
        )));
    }

    if !params.overwrite {
        for destination in &destinations {
            let target = paths.store_root().as_path().join(destination);
            if std::fs::symlink_metadata(&target).is_ok() {
                return Err(JsonRpcError::invalid_params(format!(
                    "Store file `{destination}` already exists"
                )));
            }
        }
    }

    let real_report = import_path(paths, &src, &mut prompter).map_err(import_error_to_jsonrpc)?;
    let changed_paths = store_relative_paths(paths, &real_report.imported_files);
    let store_path = expected
        .or_else(|| changed_paths.first().cloned())
        .ok_or_else(|| {
            JsonRpcError::domain_error("import completed without writing a Store file")
        })?;
    let bytes_written = real_report
        .imported_files
        .iter()
        .filter_map(|path| std::fs::metadata(path).ok())
        .map(|meta| usize::try_from(meta.len()).unwrap_or(usize::MAX))
        .sum();

    Ok(ImportFileOutcome {
        store_path,
        bytes_written,
        changed_paths,
    })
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
    let options = GenerateOptions {
        overwrite: overwrite_paths(&parsed.overwrite)?,
    };
    let result = run_blocking(move || {
        let machine = resolve_required_machine(&paths)?;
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
