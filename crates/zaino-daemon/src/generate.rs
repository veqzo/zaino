//! Native Agent config filesystem writer, `.env` lookup, partial JSON merge, and state manifest persistence.

use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use thiserror::Error;
use zaino_config::{
    DotenvError, MachineName, ManifestEntry, ManifestError, SecretMap, StateManifest,
    StoreLoadError, load_store, parse_dotenv, sha256_hex,
};
use zaino_harness::{
    EntryGenerationError, FilePermissions, GenerationContext, GenerationWarning,
    HarnessGenerationError, JsonMergeError, TargetPlatform, allowed_partial_json_targets,
    apply_json_patch, apply_standalone_json_carryover, clean_stale_json_sections,
    native_cleanup_boundaries, plan_generation,
};

use crate::paths::{DaemonPaths, is_strictly_within, paths_lexically_equal};

/// Summary returned by [`run_generate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenerateReport {
    /// Active Machine identity used for generation.
    pub machine: MachineName,
    /// Native target file paths written or updated during this run.
    pub written_files: Vec<PathBuf>,
    /// Standalone stale native target file paths deleted during this run.
    pub removed_files: Vec<PathBuf>,
    /// Stale native target file paths (or partial JSON files with drifted stale keys) preserved on disk.
    pub skipped_drifted: Vec<PathBuf>,
    /// Non-fatal generation warnings (for example `agy` always-on token budget or skipped `sse` MCP).
    pub warnings: Vec<GenerationWarning>,
    /// Per-entry `${VAR}` errors that prevented generating those specific entries.
    pub entry_errors: Vec<EntryGenerationError>,
}

/// Errors returned while generating native Agent config files from the Store.
#[derive(Debug, Error)]
pub enum GenerateError {
    /// Loading Markdown or structured TOML entries from `~/.zaino` failed.
    #[error(transparent)]
    LoadStore(#[from] StoreLoadError),
    /// Reading the Machine-local `.env` file failed.
    #[error("failed to read local .env file `{path}`: {source}")]
    ReadDotenv {
        /// Local `.env` path.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Parsing the Machine-local `.env` file failed.
    #[error("failed to parse local .env file `{path}`: {source}")]
    ParseDotenv {
        /// Local `.env` path.
        path: PathBuf,
        /// Underlying syntax error (never exposes values).
        #[source]
        source: DotenvError,
    },
    /// Pure Harness planning failed (for example invalid conditionals, missing hook script, or `agy` 24 KB overflow).
    #[error(transparent)]
    Plan(#[from] HarnessGenerationError),
    /// Reading the existing state manifest failed.
    #[error("failed to read state manifest `{path}`: {source}")]
    ReadManifest {
        /// Manifest file path.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Parsing the existing state manifest failed.
    #[error("failed to parse state manifest `{path}`: {source}")]
    ParseManifest {
        /// Manifest file path.
        path: PathBuf,
        /// Underlying JSON or version error.
        #[source]
        source: ManifestError,
    },
    /// Serializing the updated state manifest failed.
    #[error("failed to serialize state manifest: {0}")]
    SerializeManifest(#[source] ManifestError),
    /// Writing the updated state manifest failed.
    #[error("failed to write state manifest `{path}`: {source}")]
    WriteManifest {
        /// Manifest file path.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Creating parent directories or writing a native target file failed.
    #[error("failed to write native file `{path}`: {source}")]
    WriteNativeFile {
        /// Native target path.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Reading an existing shared native JSON file for partial-key merge failed.
    #[error("failed to read shared native JSON file `{path}`: {source}")]
    ReadPartialJson {
        /// Shared JSON target path.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Merging or cleaning owned keys in a shared native JSON file failed.
    #[error(transparent)]
    JsonMerge(#[from] JsonMergeError),
    /// A stale manifest entry pointed outside native Harness target directories.
    #[error("refusing to clean up manifest path `{path}` outside native Harness directories")]
    StalePathOutsideNativeRoots {
        /// Offending manifest path outside native Harness boundaries.
        path: PathBuf,
    },
    /// Reading a stale native file to check for local Drift failed.
    #[error("failed to read stale generated file `{path}`: {source}")]
    ReadStaleFile {
        /// Stale native target path.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Deleting a stale generated native file failed.
    #[error("failed to remove stale generated file `{path}`: {source}")]
    RemoveStaleFile {
        /// Stale native target path.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
}

/// Loads `~/.zaino` and secrets, plans native files and partial JSON updates for `machine`,
/// writes outputs, prunes non-drifted stale state, and persists the state manifest.
pub fn run_generate(
    paths: &DaemonPaths,
    machine: &MachineName,
) -> Result<GenerateReport, GenerateError> {
    let store = load_store(paths.store_root())?;
    let secrets = load_secrets(paths)?;
    let mut plan = plan_generation(&GenerationContext {
        store: &store,
        store_root: paths.store_root(),
        machine,
        home_dir: paths.home_dir(),
        secrets: &secrets,
        platform: TargetPlatform::current(),
    })?;

    for carryover in &plan.standalone_json_carryovers {
        let existing = read_optional_bytes(&carryover.target_path)?;
        let existing_idx = plan
            .files
            .iter()
            .position(|file| file.target_path == carryover.target_path);
        let planned_opt = existing_idx.map(|idx| &plan.files[idx]);
        if let Some(merged_file) =
            apply_standalone_json_carryover(planned_opt, existing.as_deref(), carryover)?
        {
            plan.errored_targets.remove(&carryover.target_path);
            if let Some(idx) = existing_idx {
                plan.files[idx] = merged_file;
            } else {
                plan.files.push(merged_file);
            }
        }
    }

    let manifest_path = paths.state_manifest_path();
    let previous = load_manifest(&manifest_path)?;
    let boundaries = native_cleanup_boundaries(paths.home_dir());
    let partial_targets = allowed_partial_json_targets(paths.home_dir());

    let planned_file_paths: BTreeSet<PathBuf> = plan
        .files
        .iter()
        .map(|file| file.target_path.clone())
        .collect();
    let planned_patch_paths: BTreeSet<PathBuf> = plan
        .json_patches
        .iter()
        .map(|patch| patch.target_path.clone())
        .collect();

    if let Some(prev) = &previous {
        validate_stale_manifest_paths(
            prev,
            &planned_file_paths,
            &planned_patch_paths,
            &boundaries,
            &partial_targets,
        )?;
    }

    let mut new_manifest = StateManifest::new(machine.clone());
    let mut written_files = Vec::with_capacity(plan.files.len() + plan.json_patches.len());
    let mut skipped_drifted = Vec::new();

    for file in plan.files {
        ensure_parent_dir(&file.target_path)?;
        write_file_with_permissions(&file.target_path, &file.contents, file.permissions)?;

        let entry = ManifestEntry {
            harness: file.harness.as_str().to_owned(),
            sources: file.sources,
            content_hash: sha256_hex(&file.contents),
            owned_sections: None,
            claude_hooks: None,
        };
        written_files.push(file.target_path.clone());
        new_manifest.entries.insert(file.target_path, entry);
    }

    let empty_errored_sections = BTreeSet::new();
    for patch in plan.json_patches {
        let prev_entry = previous
            .as_ref()
            .and_then(|prev| prev.entries.get(&patch.target_path));
        let errored_sections = plan
            .errored_json_sections
            .get(&patch.target_path)
            .unwrap_or(&empty_errored_sections);

        let existing = read_optional_bytes(&patch.target_path)?;
        let merged = apply_json_patch(existing.as_deref(), &patch, prev_entry, errored_sections)?;

        if merged.changed {
            ensure_parent_dir(&patch.target_path)?;
            write_file_with_permissions(&patch.target_path, &merged.bytes, merged.permissions)?;
            written_files.push(patch.target_path.clone());
        }

        if !merged.drifted_stale_keys.is_empty() {
            skipped_drifted.push(patch.target_path.clone());
        }
        if merged.manifest_entry.owned_sections.is_some() {
            new_manifest
                .entries
                .insert(patch.target_path, merged.manifest_entry);
        }
    }

    let mut removed_files = Vec::new();
    if let Some(prev) = previous {
        for (old_path, old_entry) in prev.entries {
            if planned_file_paths.contains(&old_path) || planned_patch_paths.contains(&old_path) {
                continue;
            }
            if plan.errored_targets.contains(&old_path) {
                new_manifest.entries.insert(old_path, old_entry);
                continue;
            }

            if old_entry.is_partial_json() {
                let Some(existing) = read_optional_bytes(&old_path)? else {
                    continue;
                };
                let errored_sections = plan
                    .errored_json_sections
                    .get(&old_path)
                    .unwrap_or(&empty_errored_sections);
                let cleaned =
                    clean_stale_json_sections(&old_path, &existing, &old_entry, errored_sections)?;
                if let Some(updated_bytes) = cleaned.updated_bytes {
                    std::fs::write(&old_path, updated_bytes).map_err(|source| {
                        GenerateError::WriteNativeFile {
                            path: old_path.clone(),
                            source,
                        }
                    })?;
                }
                if !cleaned.drifted_keys.is_empty() {
                    skipped_drifted.push(old_path.clone());
                }
                if let Some(remaining_entry) = cleaned.remaining_entry {
                    new_manifest.entries.insert(old_path, remaining_entry);
                }
                continue;
            }

            let current_bytes = match std::fs::read(&old_path) {
                Ok(bytes) => bytes,
                Err(err) if err.kind() == ErrorKind::NotFound => continue,
                Err(source) => {
                    return Err(GenerateError::ReadStaleFile {
                        path: old_path,
                        source,
                    });
                }
            };
            if sha256_hex(&current_bytes) != old_entry.content_hash {
                // Keep the original entry in the manifest so #62 can detect and resolve Drift later.
                skipped_drifted.push(old_path.clone());
                new_manifest.entries.insert(old_path, old_entry);
                continue;
            }

            match std::fs::remove_file(&old_path) {
                Ok(()) => {
                    removed_files.push(old_path.clone());
                    prune_empty_parents(&old_path, &boundaries);
                }
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(source) => {
                    return Err(GenerateError::RemoveStaleFile {
                        path: old_path,
                        source,
                    });
                }
            }
        }
    }

    let data_dir = paths.data_dir();
    std::fs::create_dir_all(data_dir).map_err(|source| GenerateError::WriteManifest {
        path: data_dir.to_path_buf(),
        source,
    })?;
    let serialized = new_manifest
        .to_json_string()
        .map_err(GenerateError::SerializeManifest)?;
    std::fs::write(&manifest_path, serialized).map_err(|source| GenerateError::WriteManifest {
        path: manifest_path,
        source,
    })?;

    Ok(GenerateReport {
        machine: machine.clone(),
        written_files,
        removed_files,
        skipped_drifted,
        warnings: plan.warnings,
        entry_errors: plan.entry_errors,
    })
}

fn load_secrets(paths: &DaemonPaths) -> Result<SecretMap, GenerateError> {
    let mut secrets = SecretMap::new();
    let env_path = paths.env_file_path();

    match std::fs::read_to_string(&env_path) {
        Ok(raw) => {
            let parsed = parse_dotenv(&raw).map_err(|source| GenerateError::ParseDotenv {
                path: env_path,
                source,
            })?;
            secrets.extend(parsed);
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(source) => {
            return Err(GenerateError::ReadDotenv {
                path: env_path,
                source,
            });
        }
    }

    // Daemon process environment variables take precedence over the optional local `.env` file.
    for (key, val) in std::env::vars_os() {
        if let (Ok(k), Ok(v)) = (key.into_string(), val.into_string()) {
            secrets.insert(k, v);
        }
    }

    Ok(secrets)
}

fn validate_stale_manifest_paths(
    prev: &StateManifest,
    planned_file_paths: &BTreeSet<PathBuf>,
    planned_patch_paths: &BTreeSet<PathBuf>,
    boundaries: &[PathBuf],
    partial_targets: &[PathBuf],
) -> Result<(), GenerateError> {
    for (old_path, old_entry) in &prev.entries {
        if planned_file_paths.contains(old_path) || planned_patch_paths.contains(old_path) {
            continue;
        }
        if old_entry.is_partial_json() {
            if !partial_targets
                .iter()
                .any(|allowed| paths_lexically_equal(old_path, allowed))
            {
                return Err(GenerateError::StalePathOutsideNativeRoots {
                    path: old_path.clone(),
                });
            }
        } else {
            let inside_boundary = boundaries
                .iter()
                .any(|boundary| is_strictly_within(old_path, boundary));
            let is_shared_json = partial_targets
                .iter()
                .any(|allowed| paths_lexically_equal(old_path, allowed));
            if !inside_boundary || is_shared_json {
                return Err(GenerateError::StalePathOutsideNativeRoots {
                    path: old_path.clone(),
                });
            }
        }
    }
    Ok(())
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

fn read_optional_bytes(path: &Path) -> Result<Option<Vec<u8>>, GenerateError> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(source) => Err(GenerateError::ReadPartialJson {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn write_file_with_permissions(
    path: &Path,
    contents: &[u8],
    permissions: FilePermissions,
) -> Result<(), GenerateError> {
    #[cfg(unix)]
    if permissions == FilePermissions::UserOnly {
        use std::io::Write as _;
        use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};

        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .map_err(|source| GenerateError::WriteNativeFile {
                path: path.to_path_buf(),
                source,
            })?;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|source| GenerateError::WriteNativeFile {
                path: path.to_path_buf(),
                source,
            })?;
        file.write_all(contents)
            .map_err(|source| GenerateError::WriteNativeFile {
                path: path.to_path_buf(),
                source,
            })?;
        return Ok(());
    }

    #[cfg(not(unix))]
    match permissions {
        FilePermissions::Default | FilePermissions::UserOnly => {}
    }

    std::fs::write(path, contents).map_err(|source| GenerateError::WriteNativeFile {
        path: path.to_path_buf(),
        source,
    })
}

fn load_manifest(path: &Path) -> Result<Option<StateManifest>, GenerateError> {
    let raw = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(GenerateError::ReadManifest {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    StateManifest::from_json_str(&raw)
        .map(Some)
        .map_err(|source| GenerateError::ParseManifest {
            path: path.to_path_buf(),
            source,
        })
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
