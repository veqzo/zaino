//! Native Agent config filesystem writer, `.env` lookup, partial JSON merge, and state manifest persistence.

pub(crate) mod approval;
pub(crate) mod atomic_write;
mod execute;
pub(crate) use execute::install_hook_script;
mod prepare;
pub(crate) use prepare::load_secrets;
#[cfg(test)]
pub(crate) use prepare::load_secrets_with_env;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use thiserror::Error;
use zaino_config::{
    DotenvError, MachineName, ManifestEntry, ManifestError, STATE_MANIFEST_VERSION, StateManifest,
    StoreLoadError,
};
use zaino_harness::{
    EntryGenerationError, FilePermissions, GenerationWarning, HarnessGenerationError,
    JsonMergeError, PlannedFile, PlannedJsonPatch, native_cleanup_boundaries,
};
use zaino_protocol::PendingApproval;

use crate::drift::DriftError;
use crate::identity::{ResolvedMachineRole, RoleSource};
use crate::paths::{DaemonPaths, create_private_dir_all};

use atomic_write::write_bytes_atomic;
use execute::execute_prepared_run;
use prepare::prepare_run;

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

/// Options controlling `zaino-daemon generate`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GenerateOptions {
    /// Native target paths explicitly marked for overwrite even when drifted or unmanaged.
    pub overwrite: Vec<PathBuf>,
    /// Optional active Machine Role to generate for (`None` = `Default`).
    pub role: Option<ResolvedMachineRole>,
}

/// Summary returned by [`run_generate_with_options`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenerateReport {
    /// Active Machine identity used for generation.
    pub machine: MachineName,
    /// Native target file paths written or updated during this run.
    pub written_files: Vec<PathBuf>,
    /// Standalone stale native target file paths deleted during this run.
    pub removed_files: Vec<PathBuf>,
    /// Native target file paths (active or stale) skipped because local edits drifted.
    pub skipped_drifted: Vec<PathBuf>,
    /// Existing native target file paths skipped because they are unmanaged by Zaino.
    pub skipped_unmanaged: Vec<PathBuf>,
    /// Non-fatal generation warnings.
    pub warnings: Vec<GenerateWarning>,
    /// Per-entry `${VAR}` errors that prevented generating those specific entries.
    pub entry_errors: Vec<EntryGenerationError>,
    /// Command entries withheld until explicitly approved for this Machine.
    pub pending_approvals: Vec<PendingApproval>,
}

/// Errors returned while generating native Agent config files from the Store.
#[derive(Debug, Error)]
pub enum GenerateError {
    /// A native command source could not be inspected for approval.
    #[error("cannot scan native file `{0}` for command approval")]
    InvalidNativeCommands(PathBuf),
    /// Machine-local approval state could not be opened or saved.
    #[error("cannot access command approvals at `{path}`: {source}")]
    ApprovalIo {
        /// Approval record or lock path.
        path: PathBuf,
        /// Underlying filesystem error.
        source: std::io::Error,
    },
    /// Machine-local approval state is malformed.
    #[error("invalid command approval record at `{path}`")]
    InvalidApprovals {
        /// Approval record path.
        path: PathBuf,
    },
    /// The caller requested an ID outside the current pending list.
    #[error(
        "unknown pending approval ID: the entry changed or is gone; list pending approvals again"
    )]
    UnknownApproval,
    /// The source of a requested entry cannot be read.
    #[error("this entry cannot be approved while its source file cannot be read")]
    UnreadableApproval,
    /// The terminal failed during an approval prompt.
    #[error("command approval prompt failed: {0}")]
    ApprovalPrompt(std::io::Error),
    /// Generation stopped after making changes to native files.
    #[error("{source}; written files: {written_files:?}; removed files: {removed_files:?}")]
    Partial {
        /// Files successfully written before the failure.
        written_files: Vec<PathBuf>,
        /// Files successfully removed before the failure.
        removed_files: Vec<PathBuf>,
        /// Error that stopped generation.
        #[source]
        source: Box<GenerateError>,
    },
    /// Loading Markdown or structured TOML entries from `~/.zaino` failed.
    #[error(transparent)]
    LoadStore(Box<StoreLoadError>),
    /// The configured Machine Role has no matching `roles/<name>.toml`.
    #[error("unknown role `{role}` from {origin}; no matching file in `roles/{role}.toml`")]
    UnknownRole {
        /// Configured Role identifier.
        role: String,
        /// Where the Role name came from.
        origin: RoleSource,
    },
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
    /// Pure Harness planning failed.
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
    /// Detecting or resolving Drift failed.
    #[error(transparent)]
    Drift(#[from] DriftError),
}

impl From<StoreLoadError> for GenerateError {
    fn from(source: StoreLoadError) -> Self {
        Self::LoadStore(Box::new(source))
    }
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
        force: bool,
    },
    DeleteStandalone {
        path: PathBuf,
    },
}

struct PreparedRun {
    hook_scripts: Option<zaino_harness::HookScriptSnapshot>,
    files: Vec<PlannedFile>,
    patches: Vec<PreparedJsonPatch>,
    stale_actions: Vec<PreparedStaleAction>,
    aliased_old_paths: BTreeMap<PathBuf, Vec<PathBuf>>,
    skipped_drifted: Vec<PathBuf>,
    skipped_unmanaged: Vec<PathBuf>,
    warnings: Vec<GenerateWarning>,
    entry_errors: Vec<EntryGenerationError>,
}

/// Loads `~/.zaino` and secrets, applies Drift/Unmanaged guards and `--overwrite` overrides,
/// writes outputs, and persists the state manifest.
pub fn run_generate_with_options(
    paths: &DaemonPaths,
    machine: &MachineName,
    options: &GenerateOptions,
) -> Result<GenerateReport, GenerateError> {
    run_generate_with_prompt(paths, machine, options, &mut |_| Ok(false))
}

pub(crate) fn run_generate_with_prompt(
    paths: &DaemonPaths,
    machine: &MachineName,
    options: &GenerateOptions,
    prompt: &mut dyn FnMut(&PendingApproval) -> std::io::Result<bool>,
) -> Result<GenerateReport, GenerateError> {
    let mut approvals = approval::Approvals::open(paths)?;
    let manifest_path = paths.state_manifest_path();
    let previous = load_manifest(&manifest_path)?;
    let boundaries = native_cleanup_boundaries(paths.home_dir(), &paths.native_override_paths());
    let mut prompt_error = None;
    let prepared = prepare_run(
        paths,
        machine,
        previous.as_ref(),
        &boundaries,
        options,
        &mut approvals,
        &mut |pending| {
            if prompt_error.is_some() {
                return false;
            }
            match prompt(pending) {
                Ok(approved) => approved,
                Err(error) => {
                    prompt_error = Some(error);
                    false
                }
            }
        },
    );
    if let Some(error) = prompt_error {
        return Err(GenerateError::ApprovalPrompt(error));
    }
    let prepared = prepared?;
    // Persist approval before any native writes. If a later write fails, the same
    // approved entry can be retried without another prompt.
    let pending_approvals = approvals.persist(paths)?;

    let mut committed_manifest = previous.unwrap_or_else(|| StateManifest::new(machine.clone()));
    committed_manifest.machine = machine.clone();
    let mut changes = NativeChanges::default();

    match execute_prepared_run(
        paths,
        machine,
        prepared,
        &boundaries,
        &mut committed_manifest,
        &mut changes,
    ) {
        Ok(report) => Ok(GenerateReport {
            pending_approvals,
            ..report
        }),
        Err(err) => {
            if changes.written.is_empty() && changes.removed.is_empty() {
                return Err(err);
            }
            if let Err(manifest_err) = save_manifest(paths, &committed_manifest) {
                tracing::warn!(
                    path = %manifest_path.display(),
                    error = %manifest_err,
                    "failed to persist partial state manifest after mid-run generation error"
                );
            }
            Err(GenerateError::Partial {
                written_files: changes.written,
                removed_files: changes.removed,
                source: Box::new(err),
            })
        }
    }
}

#[derive(Default)]
struct NativeChanges {
    written: Vec<PathBuf>,
    removed: Vec<PathBuf>,
}

pub(crate) fn canonicalize_if_exists(path: &Path) -> Result<Option<PathBuf>, GenerateError> {
    match std::fs::canonicalize(path) {
        Ok(canonical) => Ok(Some(canonical)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(source) => Err(GenerateError::CanonicalizePath {
            path: path.to_path_buf(),
            source,
        }),
    }
}

pub(crate) fn save_manifest(
    paths: &DaemonPaths,
    manifest: &StateManifest,
) -> Result<(), GenerateError> {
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

pub(crate) fn read_optional_bytes(path: &Path) -> Result<Option<Vec<u8>>, GenerateError> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(source) => Err(GenerateError::ReadPartialJson {
            path: path.to_path_buf(),
            source,
        }),
    }
}

pub(crate) fn load_manifest(path: &Path) -> Result<Option<StateManifest>, GenerateError> {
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
