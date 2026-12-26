use super::{
    DaemonPaths, ErrorKind, Harness, JsonRpcError, MAX_BLOB_BYTES, MAX_PACKAGE_BYTES,
    MAX_STORE_FILE_BYTES, NativeTarget, NativeTargetKind, Path, PathBuf, is_store_link,
    read_bounded_bytes, refuse_store_symlinks,
};

pub(super) fn preview_store_entries(
    paths: &DaemonPaths,
    source: &Path,
    classified: Option<&NativeTarget>,
) -> Result<Vec<String>, JsonRpcError> {
    let mut entries = Vec::new();
    let Some(target) = classified else {
        return Ok(vec!["rules".to_owned()]);
    };
    match &target.kind {
        NativeTargetKind::RootRule { .. } | NativeTargetKind::TopicRule { .. } => {
            entries.push("rules".to_owned());
        }
        NativeTargetKind::Skill { skill_name, .. } => {
            entries.push(format!("skills/{skill_name}"));
            push_resolved_skill_dir(paths, source, target.harness, skill_name, &mut entries)?;
        }
        NativeTargetKind::RoutedMarkdown { store_dir, .. } => entries.push((*store_dir).to_owned()),
        NativeTargetKind::McpConfig | NativeTargetKind::SharedMcpConfig => {
            entries.push("mcp".to_owned());
        }
        NativeTargetKind::SettingsWithGuards => {
            entries.extend(["policies", "hooks", "settings.toml"].map(str::to_owned));
        }
        NativeTargetKind::Hooks => entries.push("hooks".to_owned()),
        NativeTargetKind::Settings => entries.push("settings.toml".to_owned()),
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

pub(super) fn copy_store_for_preview(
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

pub(super) fn read_preview_bytes(path: &Path) -> std::io::Result<Vec<u8>> {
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

pub(super) fn store_relative_paths(paths: &DaemonPaths, files: &[PathBuf]) -> Vec<String> {
    files
        .iter()
        .filter_map(|file| file.strip_prefix(paths.store_root().as_path()).ok())
        .map(store_rel_string)
        .collect()
}

pub(super) fn store_rel_string(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

pub(super) fn reanchor_preview_error(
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

pub(super) fn import_error_to_jsonrpc(error: crate::import::ImportError) -> JsonRpcError {
    match error {
        crate::import::ImportError::MissingSourceFile { .. }
        | crate::import::ImportError::UnsupportedSingleFile { .. }
        | crate::import::ImportError::UnclassifiedRootRule { .. } => {
            JsonRpcError::invalid_params(error.to_string())
        }
        other => JsonRpcError::domain_error(other.to_string()),
    }
}
