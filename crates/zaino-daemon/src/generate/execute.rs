//! Execution phase for `generate`: writes planned native files, merges JSON, and cleans stale outputs.

use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use zaino_config::{MachineName, ManifestEntry, StateManifest, sha256_hex};
use zaino_harness::{
    FilePermissions, apply_json_patch, clean_stale_json_sections, passthrough_partial_json_targets,
};

use crate::drift::force_clean_stale_json_sections;
use crate::paths::{DaemonPaths, is_strictly_within, paths_lexically_equal};

use super::atomic_write::write_native_atomic;
use super::{
    GenerateError, GenerateReport, PreparedRun, PreparedStaleAction, canonicalize_if_exists,
    read_optional_bytes, save_manifest,
};

pub(super) fn execute_prepared_run(
    paths: &DaemonPaths,
    machine: &MachineName,
    prepared: PreparedRun,
    boundaries: &[PathBuf],
    committed_manifest: &mut StateManifest,
    any_disk_change: &mut bool,
) -> Result<GenerateReport, GenerateError> {
    let mut written_files = Vec::new();
    let mut written_canonical_paths = BTreeSet::new();
    let mut removed_files = Vec::new();
    let mut skipped_drifted = prepared.skipped_drifted;
    let skipped_unmanaged = prepared.skipped_unmanaged;

    for file in prepared.files {
        ensure_parent_dir(&file.target_path)?;
        write_native_atomic(&file.target_path, &file.contents, file.permissions)?;
        *any_disk_change = true;
        if let Some(canon) = canonicalize_if_exists(&file.target_path)? {
            written_canonical_paths.insert(canon);
        }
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
        written_files.push(file.target_path.clone());
        committed_manifest.entries.insert(file.target_path, entry);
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

        if merged.changed {
            ensure_parent_dir(&prep.patch.target_path)?;
            write_native_atomic(&prep.patch.target_path, &merged.bytes, merged.permissions)?;
            *any_disk_change = true;
            if let Some(canon) = canonicalize_if_exists(&prep.patch.target_path)? {
                written_canonical_paths.insert(canon);
            }
            written_files.push(prep.patch.target_path.clone());
        }
        if let Some(aliases) = prepared.aliased_old_paths.get(&prep.patch.target_path) {
            for alias in aliases {
                committed_manifest.entries.remove(alias);
            }
        }

        if !merged.drifted_stale_keys.is_empty() {
            skipped_drifted.push(prep.patch.target_path.clone());
        }
        if merged.manifest_entry.owned_sections.is_some() {
            committed_manifest
                .entries
                .insert(prep.patch.target_path, merged.manifest_entry);
        } else {
            committed_manifest.entries.remove(&prep.patch.target_path);
        }
    }

    for action in prepared.stale_actions {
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
                            &paths.claude_paths(),
                        );
                        write_native_atomic(&path, &updated_bytes, permissions)?;
                        *any_disk_change = true;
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
                        &paths.claude_paths(),
                    );
                    write_native_atomic(&path, &updated_bytes, permissions)?;
                    *any_disk_change = true;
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
                        *any_disk_change = true;
                        committed_manifest.entries.remove(&path);
                        removed_files.push(path.clone());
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

    save_manifest(paths, committed_manifest)?;

    Ok(GenerateReport {
        machine: machine.clone(),
        written_files,
        removed_files,
        skipped_drifted,
        skipped_unmanaged,
        warnings: prepared.warnings,
        entry_errors: prepared.entry_errors,
    })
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
    claude_paths: &zaino_harness::ClaudePaths,
) -> FilePermissions {
    let is_passthrough_mcp = passthrough_partial_json_targets(claude_paths)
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
