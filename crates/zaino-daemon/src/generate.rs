//! Native Agent config filesystem writer, `.env` lookup, partial JSON merge, and state manifest persistence.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use thiserror::Error;
use zaino_config::{
    DotenvError, MachineName, ManifestEntry, ManifestError, STATE_MANIFEST_VERSION, SecretMap,
    StateManifest, StoreLoadError, load_store, parse_dotenv, sha256_hex,
};
use zaino_harness::{
    EntryGenerationError, FilePermissions, GenerationContext, GenerationWarning,
    HarnessGenerationError, JsonMergeError, PlannedFile, PlannedJsonPatch, TargetPlatform,
    allowed_partial_json_targets, apply_json_patch, apply_standalone_json_carryover,
    clean_stale_json_sections, native_cleanup_boundaries, passthrough_partial_json_targets,
    plan_generation,
};

use crate::paths::{
    DaemonPaths, create_private_dir_all, is_strictly_within, paths_lexically_equal,
};

/// Non-fatal warning surfaced during `zaino-daemon generate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GenerateWarning {
    /// Warning produced by pure Harness generation planning.
    Harness(GenerationWarning),
    /// Machine-local `.env` file has group or world permission bits on Unix.
    InsecureDotenvPermissions {
        /// Path to the Machine-local `.env` file.
        path: PathBuf,
        /// Observed Unix permission bits (`mode & 0o777`).
        mode: u32,
    },
}

impl fmt::Display for GenerateWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Harness(warning) => fmt::Display::fmt(warning, f),
            Self::InsecureDotenvPermissions { path, mode } => write!(
                f,
                "local `.env` file `{}` has overly permissive mode {mode:04o}; restrict it to 0600 (`chmod 600`)",
                path.display()
            ),
        }
    }
}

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
    /// Non-fatal generation warnings (for example `.env` permissions, `agy` budget, or skipped `sse` MCP).
    pub warnings: Vec<GenerateWarning>,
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
    /// Canonicalizing a native target path failed with an unexpected I/O error.
    #[error("failed to canonicalize native path `{path}`: {source}")]
    CanonicalizePath {
        /// Path that failed canonicalization.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
}

struct PreparedJsonPatch {
    patch: PlannedJsonPatch,
    previous_entry: Option<ManifestEntry>,
    errored_sections: BTreeSet<String>,
}

enum PreparedStaleAction {
    KeepErrored {
        path: PathBuf,
        entry: ManifestEntry,
    },
    KeepDrifted {
        path: PathBuf,
        entry: ManifestEntry,
    },
    DropMissing {
        path: PathBuf,
    },
    CleanPartialJson {
        path: PathBuf,
        old_entry: ManifestEntry,
        errored_sections: BTreeSet<String>,
    },
    DeleteStandalone {
        path: PathBuf,
    },
}

struct PreparedRun {
    files: Vec<PlannedFile>,
    patches: Vec<PreparedJsonPatch>,
    stale_actions: Vec<PreparedStaleAction>,
    aliased_old_paths: BTreeMap<PathBuf, Vec<PathBuf>>,
    warnings: Vec<GenerateWarning>,
    entry_errors: Vec<EntryGenerationError>,
}

/// Loads `~/.zaino` and secrets, prepares all native files, partial JSON merges, and stale-cleanup
/// decisions before any disk write, writes outputs, and persists the state manifest.
pub fn run_generate(
    paths: &DaemonPaths,
    machine: &MachineName,
) -> Result<GenerateReport, GenerateError> {
    let manifest_path = paths.state_manifest_path();
    let previous = load_manifest(&manifest_path)?;
    let boundaries = native_cleanup_boundaries(paths.home_dir());
    let prepared = prepare_run(paths, machine, previous.as_ref(), &boundaries)?;

    let mut committed_manifest = previous.unwrap_or_else(|| StateManifest::new(machine.clone()));
    committed_manifest.machine = machine.clone();
    let mut any_disk_change = false;

    match execute_prepared_run(
        paths,
        machine,
        prepared,
        &boundaries,
        &mut committed_manifest,
        &mut any_disk_change,
    ) {
        Ok(report) => Ok(report),
        Err(err) => {
            if any_disk_change && let Err(manifest_err) = save_manifest(paths, &committed_manifest)
            {
                tracing::warn!(
                    path = %manifest_path.display(),
                    error = %manifest_err,
                    "failed to persist partial state manifest after mid-run generation error"
                );
            }
            Err(err)
        }
    }
}

fn prepare_run(
    paths: &DaemonPaths,
    machine: &MachineName,
    previous: Option<&StateManifest>,
    boundaries: &[PathBuf],
) -> Result<PreparedRun, GenerateError> {
    let store = load_store(paths.store_root())?;
    let (secrets, mut warnings) = load_secrets(paths)?;
    let mut plan = plan_generation(&GenerationContext {
        store: &store,
        store_root: paths.store_root(),
        machine,
        home_dir: paths.home_dir(),
        secrets: &secrets,
        platform: TargetPlatform::current(),
    })?;
    warnings.extend(plan.warnings.into_iter().map(GenerateWarning::Harness));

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

    if let Some(prev) = previous {
        validate_stale_manifest_paths(
            prev,
            &planned_file_paths,
            &planned_patch_paths,
            boundaries,
            &partial_targets,
        )?;
    }

    let empty_errored_sections = BTreeSet::new();
    let mut patches = Vec::with_capacity(plan.json_patches.len());
    for patch in plan.json_patches {
        let prev_entry = previous.and_then(|prev| prev.entries.get(&patch.target_path));
        let errored_sections = plan
            .errored_json_sections
            .get(&patch.target_path)
            .unwrap_or(&empty_errored_sections);

        let existing = read_optional_bytes(&patch.target_path)?;
        let _dry_run = apply_json_patch(existing.as_deref(), &patch, prev_entry, errored_sections)?;
        patches.push(PreparedJsonPatch {
            patch,
            previous_entry: prev_entry.cloned(),
            errored_sections: errored_sections.clone(),
        });
    }

    let canonical_planned =
        canonical_existing_targets(planned_file_paths.iter().chain(planned_patch_paths.iter()))?;
    let mut aliased_old_paths: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    let mut stale_actions = Vec::new();
    if let Some(prev) = previous {
        for (old_path, old_entry) in &prev.entries {
            if planned_file_paths.contains(old_path) || planned_patch_paths.contains(old_path) {
                continue;
            }
            // Skip stale cleanup when an old path resolves to the same filesystem entry as a planned target
            // (for example, case-only renames on Windows or macOS).
            if let Some(canon_old) = canonicalize_if_exists(old_path)?
                && let Some(planned_target) = canonical_planned.get(&canon_old)
            {
                aliased_old_paths
                    .entry(planned_target.clone())
                    .or_default()
                    .push(old_path.clone());
                continue;
            }
            if plan.errored_targets.contains(old_path) {
                stale_actions.push(PreparedStaleAction::KeepErrored {
                    path: old_path.clone(),
                    entry: old_entry.clone(),
                });
                continue;
            }
            if old_entry.is_partial_json() {
                let Some(existing) = read_optional_bytes(old_path)? else {
                    stale_actions.push(PreparedStaleAction::DropMissing {
                        path: old_path.clone(),
                    });
                    continue;
                };
                let errored_sections = plan
                    .errored_json_sections
                    .get(old_path)
                    .unwrap_or(&empty_errored_sections);
                let _dry_clean =
                    clean_stale_json_sections(old_path, &existing, old_entry, errored_sections)?;
                stale_actions.push(PreparedStaleAction::CleanPartialJson {
                    path: old_path.clone(),
                    old_entry: old_entry.clone(),
                    errored_sections: errored_sections.clone(),
                });
                continue;
            }

            let current_bytes = match std::fs::read(old_path) {
                Ok(bytes) => bytes,
                Err(err) if err.kind() == ErrorKind::NotFound => {
                    stale_actions.push(PreparedStaleAction::DropMissing {
                        path: old_path.clone(),
                    });
                    continue;
                }
                Err(source) => {
                    return Err(GenerateError::ReadStaleFile {
                        path: old_path.clone(),
                        source,
                    });
                }
            };
            if sha256_hex(&current_bytes) == old_entry.content_hash {
                stale_actions.push(PreparedStaleAction::DeleteStandalone {
                    path: old_path.clone(),
                });
            } else {
                // Keep the original entry in the manifest so #62 can detect and resolve Drift later.
                stale_actions.push(PreparedStaleAction::KeepDrifted {
                    path: old_path.clone(),
                    entry: old_entry.clone(),
                });
            }
        }
    }

    Ok(PreparedRun {
        files: plan.files,
        patches,
        stale_actions,
        aliased_old_paths,
        warnings,
        entry_errors: plan.entry_errors,
    })
}

fn execute_prepared_run(
    paths: &DaemonPaths,
    machine: &MachineName,
    prepared: PreparedRun,
    boundaries: &[PathBuf],
    committed_manifest: &mut StateManifest,
    any_disk_change: &mut bool,
) -> Result<GenerateReport, GenerateError> {
    let mut written_files = Vec::with_capacity(prepared.files.len() + prepared.patches.len());
    let mut written_canonical_paths = BTreeSet::new();
    let mut removed_files = Vec::new();
    let mut skipped_drifted = Vec::new();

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
            } => {
                // Re-read right before cleaning and persisting to minimize the read-merge-write window.
                let Some(fresh_existing) = read_optional_bytes(&path)? else {
                    committed_manifest.entries.remove(&path);
                    continue;
                };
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
                        paths.home_dir(),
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
        warnings: prepared.warnings,
        entry_errors: prepared.entry_errors,
    })
}

fn canonicalize_if_exists(path: &Path) -> Result<Option<PathBuf>, GenerateError> {
    match std::fs::canonicalize(path) {
        Ok(canonical) => Ok(Some(canonical)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(source) => Err(GenerateError::CanonicalizePath {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn canonical_existing_targets<'a>(
    paths: impl IntoIterator<Item = &'a PathBuf>,
) -> Result<BTreeMap<PathBuf, PathBuf>, GenerateError> {
    let mut out = BTreeMap::new();
    for path in paths {
        if let Some(canon) = canonicalize_if_exists(path)? {
            out.entry(canon).or_insert_with(|| path.clone());
        }
    }
    Ok(out)
}

fn save_manifest(paths: &DaemonPaths, manifest: &StateManifest) -> Result<(), GenerateError> {
    let data_dir = paths.data_dir();
    create_private_dir_all(data_dir).map_err(|source| GenerateError::WriteManifest {
        path: data_dir.to_path_buf(),
        source,
    })?;
    let manifest_path = paths.state_manifest_path();
    let serialized = manifest
        .to_json_string()
        .map_err(GenerateError::SerializeManifest)?;
    write_bytes_atomic(
        &manifest_path,
        serialized.as_bytes(),
        FilePermissions::UserOnly,
    )
    .map_err(|source| GenerateError::WriteManifest {
        path: manifest_path,
        source,
    })
}

fn load_secrets(paths: &DaemonPaths) -> Result<(SecretMap, Vec<GenerateWarning>), GenerateError> {
    use std::io::Read as _;

    let mut secrets = SecretMap::new();
    let env_path = paths.env_file_path();

    let warnings = match std::fs::File::open(&env_path) {
        Ok(mut file) => {
            #[cfg(unix)]
            let dotenv_warnings = match check_dotenv_permissions(&env_path, &file)? {
                Some(warning) => vec![warning],
                None => Vec::new(),
            };
            #[cfg(not(unix))]
            let dotenv_warnings = Vec::new();
            let mut raw = String::new();
            file.read_to_string(&mut raw)
                .map_err(|source| GenerateError::ReadDotenv {
                    path: env_path.clone(),
                    source,
                })?;
            let parsed = parse_dotenv(&raw).map_err(|source| GenerateError::ParseDotenv {
                path: env_path,
                source,
            })?;
            secrets.extend_dotenv(parsed);
            dotenv_warnings
        }
        Err(err) if err.kind() == ErrorKind::NotFound => Vec::new(),
        Err(source) => {
            return Err(GenerateError::ReadDotenv {
                path: env_path,
                source,
            });
        }
    };

    // Daemon process environment variables take precedence over the optional local `.env` file.
    for (key, val) in std::env::vars_os() {
        if let (Ok(k), Ok(v)) = (key.into_string(), val.into_string()) {
            secrets.insert_env(k, v);
        }
    }

    Ok((secrets, warnings))
}

#[cfg(unix)]
fn check_dotenv_permissions(
    path: &Path,
    file: &std::fs::File,
) -> Result<Option<GenerateWarning>, GenerateError> {
    use std::os::unix::fs::PermissionsExt as _;

    let meta = file
        .metadata()
        .map_err(|source| GenerateError::ReadDotenv {
            path: path.to_path_buf(),
            source,
        })?;
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        return Ok(Some(GenerateWarning::InsecureDotenvPermissions {
            path: path.to_path_buf(),
            mode,
        }));
    }
    Ok(None)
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

fn stale_json_clean_permissions(
    path: &Path,
    remaining_entry: Option<&ManifestEntry>,
    home_dir: &Path,
) -> FilePermissions {
    let is_passthrough_mcp = passthrough_partial_json_targets(home_dir)
        .iter()
        .any(|allowed| paths_lexically_equal(path, allowed));
    if remaining_entry.is_some() && !is_passthrough_mcp {
        FilePermissions::UserOnly
    } else {
        FilePermissions::Default
    }
}

fn write_native_atomic(
    path: &Path,
    contents: &[u8],
    permissions: FilePermissions,
) -> Result<(), GenerateError> {
    write_bytes_atomic(path, contents, permissions).map_err(|source| {
        GenerateError::WriteNativeFile {
            path: path.to_path_buf(),
            source,
        }
    })
}

fn resolve_atomic_write_target(path: &Path) -> std::io::Result<PathBuf> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => std::fs::canonicalize(path),
        Ok(_) => Ok(path.to_path_buf()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(path.to_path_buf()),
        Err(err) => Err(err),
    }
}

fn write_bytes_atomic(
    path: &Path,
    contents: &[u8],
    permissions: FilePermissions,
) -> std::io::Result<()> {
    use std::io::Write as _;

    let target = resolve_atomic_write_target(path)?;
    let parent = match target.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        Some(_) => Path::new("."),
        None => {
            return Err(std::io::Error::new(
                ErrorKind::InvalidInput,
                "target path has no parent directory",
            ));
        }
    };

    #[cfg(unix)]
    let (create_mode, preserve_mode) = {
        use std::os::unix::fs::PermissionsExt as _;

        let existing_mode = match std::fs::metadata(&target) {
            Ok(meta) => Some(meta.permissions().mode() & 0o777),
            Err(err) if err.kind() == ErrorKind::NotFound => None,
            Err(err) => return Err(err),
        };
        match (permissions, existing_mode) {
            (FilePermissions::UserOnly, _) => (0o600, None),
            // Keep temp file 0600 while writing, then restore existing mode via fchmod before rename.
            (FilePermissions::Default, Some(mode)) => (0o600, Some(mode)),
            (FilePermissions::Default, None) => (0o666, None),
        }
    };

    let mut builder = tempfile::Builder::new();
    builder.prefix(".zaino-tmp-");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        builder.permissions(std::fs::Permissions::from_mode(create_mode));
    }
    #[cfg(not(unix))]
    match permissions {
        FilePermissions::Default | FilePermissions::UserOnly => {}
    }

    let mut tmp = builder.tempfile_in(parent)?;
    tmp.as_file_mut().write_all(contents)?;
    tmp.as_file().sync_all()?;
    #[cfg(unix)]
    if let Some(mode) = preserve_mode {
        use std::os::unix::fs::PermissionsExt as _;
        tmp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(mode))?;
    }
    tmp.persist(&target).map_err(|err| err.error)?;
    Ok(())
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
    match StateManifest::from_json_str(&raw) {
        Ok(manifest) => Ok(Some(manifest)),
        Err(ManifestError::UnsupportedVersion { version }) if version < STATE_MANIFEST_VERSION => {
            tracing::info!(
                path = %path.display(),
                found_version = version,
                current_version = STATE_MANIFEST_VERSION,
                "treating legacy state manifest version as empty baseline"
            );
            Ok(None)
        }
        Err(source) => Err(GenerateError::ParseManifest {
            path: path.to_path_buf(),
            source,
        }),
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
