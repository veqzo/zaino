//! Native Agent config filesystem writer, state manifest persistence, and stale cleanup.

use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use thiserror::Error;
use zaino_config::{
    MachineName, ManifestEntry, ManifestError, SecretMap, StateManifest, StoreLoadError,
    load_store, sha256_hex,
};
use zaino_harness::{
    GenerationContext, GenerationWarning, HarnessGenerationError, TargetPlatform,
    native_cleanup_boundaries, plan_generation,
};

use crate::paths::{DaemonPaths, is_strictly_within};

/// Summary returned by [`run_generate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenerateReport {
    /// Active Machine identity used for generation.
    pub machine: MachineName,
    /// Native target file paths written during this run.
    pub written_files: Vec<PathBuf>,
    /// Stale native target file paths deleted during this run.
    pub removed_files: Vec<PathBuf>,
    /// Stale native target file paths kept on disk because local Drift was detected.
    pub skipped_drifted: Vec<PathBuf>,
    /// Non-fatal generation warnings (for example `agy` always-on token budget).
    pub warnings: Vec<GenerationWarning>,
}

/// Errors returned while generating native Agent config files from the Store.
#[derive(Debug, Error)]
pub enum GenerateError {
    /// Loading Markdown entries from `~/.zaino` failed.
    #[error(transparent)]
    LoadStore(#[from] StoreLoadError),
    /// Pure Harness planning failed (for example invalid conditionals or `agy` 24 KB overflow).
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

/// Loads `~/.zaino`, plans native files for `machine`, writes outputs, prunes non-drifted stale files, and saves the state manifest.
pub fn run_generate(
    paths: &DaemonPaths,
    machine: &MachineName,
) -> Result<GenerateReport, GenerateError> {
    let store = load_store(paths.store_root())?;
    let secrets = SecretMap::new();
    let plan = plan_generation(&GenerationContext {
        store: &store,
        store_root: paths.store_root(),
        machine,
        home_dir: paths.home_dir(),
        secrets: &secrets,
        platform: TargetPlatform::current(),
    })?;
    let manifest_path = paths.state_manifest_path();
    let previous = load_manifest(&manifest_path)?;
    let boundaries = native_cleanup_boundaries(paths.home_dir());
    let planned_paths: BTreeSet<PathBuf> = plan
        .files
        .iter()
        .map(|file| file.target_path.clone())
        .collect();

    if let Some(prev) = &previous {
        for old_path in prev.entries.keys() {
            if !planned_paths.contains(old_path)
                && !boundaries
                    .iter()
                    .any(|boundary| is_strictly_within(old_path, boundary))
            {
                return Err(GenerateError::StalePathOutsideNativeRoots {
                    path: old_path.clone(),
                });
            }
        }
    }

    let mut new_manifest = StateManifest::new(machine.clone());
    let mut written_files = Vec::with_capacity(plan.files.len());

    for file in plan.files {
        if let Some(parent) = file.target_path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| GenerateError::WriteNativeFile {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        std::fs::write(&file.target_path, &file.contents).map_err(|source| {
            GenerateError::WriteNativeFile {
                path: file.target_path.clone(),
                source,
            }
        })?;

        let entry = ManifestEntry {
            harness: file.harness.as_str().to_owned(),
            sources: file.sources,
            content_hash: sha256_hex(&file.contents),
            owned_sections: None,
        };
        written_files.push(file.target_path.clone());
        new_manifest.entries.insert(file.target_path, entry);
    }

    let mut removed_files = Vec::new();
    let mut skipped_drifted = Vec::new();
    if let Some(prev) = previous {
        for (old_path, old_entry) in prev.entries {
            if planned_paths.contains(&old_path) {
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
