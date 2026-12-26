//! Execution phase for `generate`: writes planned native files, merges JSON, and cleans stale outputs.

use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use zaino_config::{MachineName, ManifestEntry, StateManifest, sha256_hex};
use zaino_harness::{
    FilePermissions, apply_json_patch, clean_stale_json_sections, passthrough_partial_json_targets,
};

use crate::drift::force_clean_stale_json_sections;
use crate::paths::{
    DaemonPaths, create_private_dir_all, is_strictly_within, paths_lexically_equal,
};

use super::atomic_write::{write_bytes_atomic_nofollow, write_native_atomic};
use super::{
    GenerateError, GenerateReport, NativeChanges, PreparedRun, PreparedStaleAction,
    canonicalize_if_exists, read_optional_bytes, save_manifest,
};

pub(super) fn execute_prepared_run(
    paths: &DaemonPaths,
    machine: &MachineName,
    prepared: PreparedRun,
    boundaries: &[PathBuf],
    committed_manifest: &mut StateManifest,
    changes: &mut NativeChanges,
) -> Result<GenerateReport, GenerateError> {
    let mut written_canonical_paths = BTreeSet::new();
    let mut skipped_drifted = prepared.skipped_drifted;
    let skipped_unmanaged = prepared.skipped_unmanaged;

    for (path, bytes) in prepared
        .hook_scripts
        .into_iter()
        .flat_map(zaino_harness::HookScriptSnapshot::into_approved_files)
    {
        install_hook_script(paths, &path, &bytes)
            .map_err(|source| GenerateError::WriteNativeFile { path, source })?;
    }

    for file in prepared.files {
        ensure_parent_dir(&file.target_path)?;
        write_native_atomic(&file.target_path, &file.contents, file.permissions)?;
        changes.written.push(file.target_path.clone());
        if let Some(aliases) = prepared.aliased_old_paths.get(&file.target_path) {
            for alias in aliases {
                committed_manifest.entries.remove(alias);
            }
        }

        let entry = ManifestEntry {
            harness: file.harness.as_str().to_owned(),
            sources: file.sources,
            content_hash: sha256_hex(&file.contents),
            owned_sections: None,
            owned_sub_entries: None,
        };
        committed_manifest
            .entries
            .insert(file.target_path.clone(), entry);
        if let Some(canon) = canonicalize_if_exists(&file.target_path)? {
            written_canonical_paths.insert(canon);
        }
    }

    for prep in prepared.patches {
        // Re-read right before merging and persisting to minimize the read-merge-write window.
        let fresh_existing = read_optional_bytes(&prep.patch.target_path)?;
        let merged = apply_json_patch(
            fresh_existing.as_deref(),
            &prep.patch,
            prep.previous_entry.as_ref(),
            &prep.errored_sections,
        )?;

        let target = prep.patch.target_path;
        if merged.changed {
            ensure_parent_dir(&target)?;
            write_native_atomic(&target, &merged.bytes, merged.permissions)?;
            changes.written.push(target.clone());
        }
        if let Some(aliases) = prepared.aliased_old_paths.get(&target) {
            for alias in aliases {
                committed_manifest.entries.remove(alias);
            }
        }

        if !merged.drifted_stale_keys.is_empty() {
            skipped_drifted.push(target.clone());
        }
        if merged.manifest_entry.owned_sections.is_some() {
            committed_manifest
                .entries
                .insert(target.clone(), merged.manifest_entry);
        } else {
            committed_manifest.entries.remove(&target);
        }
        if merged.changed
            && let Some(canon) = canonicalize_if_exists(&target)?
        {
            written_canonical_paths.insert(canon);
        }
    }

    apply_stale_actions(
        paths,
        prepared.stale_actions,
        boundaries,
        committed_manifest,
        changes,
        &written_canonical_paths,
        &mut skipped_drifted,
    )?;

    save_manifest(paths, committed_manifest)?;

    Ok(GenerateReport {
        machine: machine.clone(),
        written_files: std::mem::take(&mut changes.written),
        removed_files: std::mem::take(&mut changes.removed),
        skipped_drifted,
        skipped_unmanaged,
        warnings: prepared.warnings,
        entry_errors: prepared.entry_errors,
        pending_approvals: Vec::new(),
    })
}

pub(crate) fn install_hook_script(
    paths: &DaemonPaths,
    path: &Path,
    bytes: &[u8],
) -> std::io::Result<()> {
    let refuse = || std::io::Error::other("expected an unmodified private hook script snapshot");
    let root = paths.data_dir().canonicalize()?;
    let store = paths.store_root().as_path().canonicalize()?;
    if paths_lexically_equal(&root, &store) || is_strictly_within(&root, &store) {
        return Err(std::io::Error::other(
            "approved hook scripts require a data directory outside the Store",
        ));
    }
    let relative = path.strip_prefix(paths.data_dir()).map_err(|_| refuse())?;
    let mut parent = root.clone();
    for component in relative.parent().ok_or_else(refuse)?.components() {
        let std::path::Component::Normal(name) = component else {
            return Err(refuse());
        };
        parent.push(name);
        match std::fs::symlink_metadata(&parent) {
            Ok(meta)
                if meta.is_dir() && paths_lexically_equal(&parent.canonicalize()?, &parent) => {}
            Ok(_) => return Err(refuse()),
            Err(error) if error.kind() == ErrorKind::NotFound => create_private_dir_all(&parent)?,
            Err(error) => return Err(error),
        }
    }
    let target = parent.join(relative.file_name().ok_or_else(refuse)?);
    match std::fs::symlink_metadata(&target) {
        Ok(meta) if meta.is_file() && std::fs::read(&target)? == bytes => Ok(()),
        Ok(_) => Err(refuse()),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            write_bytes_atomic_nofollow(&target, bytes, FilePermissions::UserOnly)
        }
        Err(error) => Err(error),
    }
}

fn ensure_parent_dir(path: &Path) -> Result<(), GenerateError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| GenerateError::WriteNativeFile {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    Ok(())
}

fn stale_json_clean_permissions(
    path: &Path,
    remaining_entry: Option<&ManifestEntry>,
    native_paths: &zaino_harness::NativeOverridePaths,
) -> FilePermissions {
    let is_passthrough_mcp = passthrough_partial_json_targets(native_paths)
        .iter()
        .any(|allowed| paths_lexically_equal(path, allowed));
    if remaining_entry.is_some() && !is_passthrough_mcp {
        FilePermissions::UserOnly
    } else {
        FilePermissions::Default
    }
}

fn prune_empty_parents(removed_file: &Path, boundaries: &[PathBuf]) {
    let mut current = removed_file.parent();
    while let Some(dir) = current {
        if !boundaries
            .iter()
            .any(|boundary| is_strictly_within(dir, boundary))
        {
            break;
        }
        if std::fs::remove_dir(dir).is_err() {
            break;
        }
        current = dir.parent();
    }
}

fn apply_stale_actions(
    paths: &DaemonPaths,
    actions: Vec<PreparedStaleAction>,
    boundaries: &[PathBuf],
    committed_manifest: &mut StateManifest,
    changes: &mut NativeChanges,
    written_canonical_paths: &BTreeSet<PathBuf>,
    skipped_drifted: &mut Vec<PathBuf>,
) -> Result<(), GenerateError> {
    for action in actions {
        match action {
            PreparedStaleAction::KeepErrored { path, entry } => {
                committed_manifest.entries.insert(path, entry);
            }
            PreparedStaleAction::KeepDrifted { path, entry } => {
                skipped_drifted.push(path.clone());
                committed_manifest.entries.insert(path, entry);
            }
            PreparedStaleAction::DropMissing { path } => {
                committed_manifest.entries.remove(&path);
            }
            PreparedStaleAction::CleanPartialJson {
                path,
                old_entry,
                errored_sections,
                force,
            } => {
                // Re-read right before cleaning and persisting to minimize the read-merge-write window.
                let Some(fresh_existing) = read_optional_bytes(&path)? else {
                    committed_manifest.entries.remove(&path);
                    continue;
                };
                if force {
                    let outcome = force_clean_stale_json_sections(
                        &path,
                        &fresh_existing,
                        &old_entry,
                        &errored_sections,
                    )?;
                    if let Some(updated_bytes) = outcome.bytes {
                        let permissions = stale_json_clean_permissions(
                            &path,
                            outcome.remaining_entry.as_ref(),
                            &paths.native_override_paths(),
                        );
                        write_native_atomic(&path, &updated_bytes, permissions)?;
                        changes.written.push(path.clone());
                    }
                    if let Some(remaining_entry) = outcome.remaining_entry {
                        committed_manifest.entries.insert(path, remaining_entry);
                    } else {
                        committed_manifest.entries.remove(&path);
                    }
                    continue;
                }
                let cleaned = clean_stale_json_sections(
                    &path,
                    &fresh_existing,
                    &old_entry,
                    &errored_sections,
                )?;
                if let Some(updated_bytes) = cleaned.updated_bytes {
                    let permissions = stale_json_clean_permissions(
                        &path,
                        cleaned.remaining_entry.as_ref(),
                        &paths.native_override_paths(),
                    );
                    write_native_atomic(&path, &updated_bytes, permissions)?;
                    changes.written.push(path.clone());
                }
                if !cleaned.drifted_keys.is_empty() {
                    skipped_drifted.push(path.clone());
                }
                if let Some(remaining_entry) = cleaned.remaining_entry {
                    committed_manifest.entries.insert(path, remaining_entry);
                } else {
                    committed_manifest.entries.remove(&path);
                }
            }
            PreparedStaleAction::DeleteStandalone { path } => {
                if let Some(canon) = canonicalize_if_exists(&path)?
                    && written_canonical_paths.contains(&canon)
                {
                    committed_manifest.entries.remove(&path);
                    continue;
                }
                match std::fs::remove_file(&path) {
                    Ok(()) => {
                        committed_manifest.entries.remove(&path);
                        changes.removed.push(path.clone());
                        prune_empty_parents(&path, boundaries);
                    }
                    Err(err) if err.kind() == ErrorKind::NotFound => {
                        committed_manifest.entries.remove(&path);
                    }
                    Err(source) => {
                        return Err(GenerateError::RemoveStaleFile { path, source });
                    }
                }
            }
        }
    }
    Ok(())
}
