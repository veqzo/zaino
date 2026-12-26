use super::{
    BTreeMap, ConfigImportFileParams, ConfigImportFileResult, DaemonPaths, ErrorKind,
    FilePermissions, ImportReport, ImportSource, JsonRpcError, MAX_STORE_FILE_BYTES, NativeTarget,
    NonInteractiveSecretPrompter, OverwriteMode, Path, PathBuf, Serialize, ServerState,
    StoreRelativePath, Value, classify_native_path, copy_store_for_preview, emit_config_changed,
    import_error_to_jsonrpc, import_path_with_source_and_machine, parse_required_params,
    preview_store_entries, read_bounded_bytes, read_preview_bytes, reanchor_preview_error,
    record_adopted_path, refuse_store_symlinks, remove_store_file, resolve_adopt_machine,
    run_blocking, sha256_hex, skipped_secret_error, store_rel_string, store_relative_paths,
    to_json, validate_store_rel_path, write_store_file,
};

pub(in crate::server::handlers) async fn handle_config_import_file(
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
pub(super) struct PromotionFailure {
    pub(super) report: Box<ImportReport>,
    pub(super) error: JsonRpcError,
}

fn promotion_failure(report: &mut ImportReport, error: JsonRpcError) -> PromotionFailure {
    PromotionFailure {
        report: Box::new(std::mem::take(report)),
        error,
    }
}

pub(super) struct ImportPreview {
    _dir: tempfile::TempDir,
    pub(super) paths: DaemonPaths,
    pub(super) report: ImportReport,
    pub(super) source_bytes: Vec<u8>,
}

pub(super) fn read_import_source(source: &Path) -> Result<Vec<u8>, JsonRpcError> {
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

pub(super) fn preview_import(
    paths: &DaemonPaths,
    source: &Path,
    source_bytes: Vec<u8>,
    classified: Option<&NativeTarget>,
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
        workspace_root: None,
        native_config_dir: paths.native_config_dir_override().map(Path::to_path_buf),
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

pub(super) fn promote_import_preview(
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

pub(super) fn changed_paths_from(paths: &DaemonPaths, report: &ImportReport) -> Vec<String> {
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
pub(super) enum PreviewBeforeState {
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

pub(super) fn preview_before_state(meta_len: u64, existing: Option<&[u8]>) -> PreviewBeforeState {
    match existing {
        Some(bytes) => PreviewBeforeState::Existing {
            sha256: sha256_hex(bytes),
        },
        None => PreviewBeforeState::Oversized { len: meta_len },
    }
}

pub(super) fn import_preview_fingerprint(
    source: &Path,
    changes: &BTreeMap<String, (PreviewBeforeState, Option<String>)>,
) -> Result<String, JsonRpcError> {
    let encoded = serde_json::to_vec(&(source, changes)).map_err(|err| {
        JsonRpcError::domain_error(format!("failed to encode import preview: {err}"))
    })?;
    Ok(sha256_hex(&encoded))
}

fn inspect_changes(
    store_root: &Path,
    preview: &ImportPreview,
    preview_entries: &[(String, PathBuf)],
    preview_removed: &[String],
    overwrites: &mut Vec<String>,
    changes: &mut BTreeMap<String, (PreviewBeforeState, Option<String>)>,
) -> Result<(), ImportFileFailure> {
    for (relative, preview_absolute) in preview_entries {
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
    for removed in preview_removed {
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
    Ok(())
}

fn confirm_changes(
    params: &ConfigImportFileParams,
    source: &Path,
    overwrites: &mut Vec<String>,
    changes: &BTreeMap<String, (PreviewBeforeState, Option<String>)>,
) -> Result<(), ImportFileFailure> {
    if !overwrites.is_empty() || (params.confirmed_preview.is_some() && !changes.is_empty()) {
        // Bind confirmation to the actual Store changes, including additions paired with
        // replacements. Native bytes outside the imported sections never reach the identifier.
        let fingerprint = import_preview_fingerprint(source, changes)?;
        if !params.overwrite {
            return Err(JsonRpcError::import_destination_exists(overwrites, fingerprint).into());
        }
        if params.confirmed_preview.as_deref() != Some(fingerprint.as_str())
            || overwrites
                .iter()
                .any(|path| !params.confirmed_paths.contains(path))
        {
            if overwrites.is_empty() {
                overwrites.extend(changes.keys().cloned());
            }
            return Err(JsonRpcError::import_unconfirmed_changes(overwrites, fingerprint).into());
        }
    }
    Ok(())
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
    let native_paths = paths.native_override_paths();
    let classified = classify_native_path(&canonical_home, &native_paths, &source);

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
    inspect_changes(
        store_root,
        &preview,
        &preview_entries,
        &preview_removed,
        &mut overwrites,
        &mut changes,
    )?;
    let expected_before: BTreeMap<String, PreviewBeforeState> = changes
        .iter()
        .map(|(relative, (before, _))| (relative.clone(), before.clone()))
        .collect();
    confirm_changes(params, &source, &mut overwrites, &changes)?;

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
