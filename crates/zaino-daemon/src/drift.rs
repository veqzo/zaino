//! Drift detection and resolution between native Harness files and the local state manifest.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use thiserror::Error;
use zaino_config::{
    ManifestEntry, ManifestError, STATE_MANIFEST_VERSION, StateManifest, canonical_json_hash,
    sha256_hex,
};
use zaino_harness::{
    FilePermissions, NativeTargetKind, allowed_partial_json_targets, classify_native_path,
};

use crate::generate::atomic_write::write_bytes_atomic;
use crate::import::ImportReport;
use crate::paths::{DaemonPaths, create_private_dir_all, paths_lexically_equal};

/// Ownership and Drift status of a native Harness Agent config file on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeDriftState {
    /// Tracked in the state manifest and matching its recorded hash(es).
    InSync,
    /// Tracked in the state manifest, but on-disk content or owned JSON sections differ.
    Drifted,
    /// Present on disk at a native Harness path without a state manifest entry.
    Unmanaged,
}

/// Drift classification for one native Agent config path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeFileStatus {
    /// Native filesystem path.
    pub path: PathBuf,
    /// Current Drift classification.
    pub state: NativeDriftState,
    /// Harness owning this path, if known.
    pub harness: Option<String>,
    /// Owned JSON section keys that drifted (empty for standalone or in-sync files).
    pub drifted_sections: Vec<String>,
}

/// Snapshot of Drift state across all tracked and unmanaged native Agent config files.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DriftReport {
    /// Tracked files whose on-disk content (or owned JSON sections) matches the manifest.
    pub in_sync: Vec<NativeFileStatus>,
    /// Tracked files whose on-disk content (or owned JSON sections) drifted from the manifest.
    pub drifted: Vec<NativeFileStatus>,
    /// Existing native Harness files not tracked in the state manifest.
    pub unmanaged: Vec<NativeFileStatus>,
}

/// Errors produced while detecting or resolving Drift.
#[derive(Debug, Error)]
pub enum DriftError {
    /// Reading the local state manifest failed.
    #[error("failed to read state manifest `{path}`: {source}")]
    ReadManifest {
        /// Manifest file path.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Parsing the local state manifest failed.
    #[error("failed to parse state manifest `{path}`: {source}")]
    ParseManifest {
        /// Manifest file path.
        path: PathBuf,
        /// Underlying manifest error.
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
    /// Reading a native file on disk failed.
    #[error("failed to read native file `{path}`: {source}")]
    ReadFile {
        /// Native file path.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Walking a native Harness directory failed.
    #[error("failed to read native directory `{path}`: {source}")]
    ReadDir {
        /// Native directory path.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Parsing a native JSON file failed.
    #[error("failed to parse JSON in native file `{path}`: {source}")]
    ParseJson {
        /// Native JSON file path.
        path: PathBuf,
        /// Underlying JSON parser error.
        #[source]
        source: serde_json::Error,
    },
    /// Serializing a native JSON file failed.
    #[error("failed to serialize JSON for native file `{path}`: {source}")]
    SerializeJson {
        /// Native JSON file path.
        path: PathBuf,
        /// Underlying JSON serializer error.
        #[source]
        source: serde_json::Error,
    },
    /// Native JSON file did not contain a top-level JSON object.
    #[error("native JSON file `{path}` must contain a top-level JSON object")]
    ExpectedJsonObject {
        /// Native JSON file path.
        path: PathBuf,
    },
    /// Computing a canonical JSON hash failed.
    #[error("failed to compute manifest hash for `{path}`: {source}")]
    Hash {
        /// Native file path.
        path: PathBuf,
        /// Underlying manifest hashing error.
        #[source]
        source: ManifestError,
    },
    /// Canonicalizing a path failed with an unexpected I/O error.
    #[error("failed to canonicalize path `{path}`: {source}")]
    CanonicalizePath {
        /// Path that failed canonicalization.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
}

pub(crate) enum PlannedFileDecision {
    Write,
    SkipDrifted,
    SkipUnmanaged,
}

pub(crate) enum PlannedPatchDecision {
    Apply,
    SkipDrifted,
}

/// Inspects all tracked and unmanaged native Harness Agent config files and classifies each as
/// `InSync`, `Drifted`, or `Unmanaged`.
pub fn detect_drift(paths: &DaemonPaths) -> Result<DriftReport, DriftError> {
    let manifest = load_optional_manifest(&paths.state_manifest_path())?;
    let mut report = DriftReport::default();
    let mut tracked_canonical = BTreeSet::new();

    if let Some(manifest) = &manifest {
        for (path, entry) in &manifest.entries {
            if let Some(canon) = canonicalize_if_exists(path)? {
                tracked_canonical.insert(canon);
            }
            let status = classify_tracked_entry(path, entry)?;
            match status.state {
                NativeDriftState::InSync => report.in_sync.push(status),
                NativeDriftState::Drifted => report.drifted.push(status),
                NativeDriftState::Unmanaged => report.unmanaged.push(status),
            }
        }
    }

    let native_files = collect_existing_native_files(paths.home_dir())?;
    for native_path in native_files {
        let is_tracked_lexical = manifest.as_ref().is_some_and(|m| {
            m.entries
                .keys()
                .any(|tracked| paths_lexically_equal(tracked, &native_path))
        });
        if is_tracked_lexical {
            continue;
        }
        if let Some(canon) = canonicalize_if_exists(&native_path)?
            && tracked_canonical.contains(&canon)
        {
            continue;
        }
        let canonical_home = canonicalize_if_exists(paths.home_dir())?
            .unwrap_or_else(|| paths.home_dir().to_path_buf());
        let harness = classify_native_path(&canonical_home, &native_path)
            .map(|kind| harness_for_kind(&kind).to_owned());
        report.unmanaged.push(NativeFileStatus {
            path: native_path,
            state: NativeDriftState::Unmanaged,
            harness,
            drifted_sections: Vec::new(),
        });
    }

    Ok(report)
}

pub(crate) fn check_planned_file(
    target_path: &Path,
    previous: Option<&StateManifest>,
    overwrite_targets: &[PathBuf],
) -> Result<PlannedFileDecision, DriftError> {
    if matches_overwrite_target(target_path, overwrite_targets)? {
        return Ok(PlannedFileDecision::Write);
    }

    if let Some(entry) = find_manifest_entry(previous, target_path)? {
        let Some(disk_bytes) = read_optional_bytes(target_path)? else {
            return Ok(PlannedFileDecision::Write);
        };
        if sha256_hex(&disk_bytes) == entry.content_hash {
            return Ok(PlannedFileDecision::Write);
        }
        return Ok(PlannedFileDecision::SkipDrifted);
    }

    if unmanaged_file_exists_on_disk(target_path)? {
        return Ok(PlannedFileDecision::SkipUnmanaged);
    }
    Ok(PlannedFileDecision::Write)
}

pub(crate) fn check_planned_patch(
    target_path: &Path,
    previous_entry: Option<&ManifestEntry>,
    overwrite_targets: &[PathBuf],
) -> Result<PlannedPatchDecision, DriftError> {
    if matches_overwrite_target(target_path, overwrite_targets)? {
        return Ok(PlannedPatchDecision::Apply);
    }
    let Some(entry) = previous_entry else {
        return Ok(PlannedPatchDecision::Apply);
    };
    let Some(owned_sections) = &entry.owned_sections else {
        return Ok(PlannedPatchDecision::Apply);
    };
    let Some(disk_bytes) = read_optional_bytes(target_path)? else {
        return Ok(PlannedPatchDecision::Apply);
    };
    let drifted = drifted_owned_sections(target_path, &disk_bytes, owned_sections)?;
    if drifted.is_empty() {
        Ok(PlannedPatchDecision::Apply)
    } else {
        Ok(PlannedPatchDecision::SkipDrifted)
    }
}

pub(crate) fn matches_overwrite_target(
    path: &Path,
    overwrite_targets: &[PathBuf],
) -> Result<bool, DriftError> {
    if overwrite_targets.is_empty() {
        return Ok(false);
    }
    let path_canon = canonicalize_if_exists(path)?;
    for raw_target in overwrite_targets {
        let resolved = resolve_cli_path(raw_target);
        if paths_lexically_equal(path, &resolved) {
            return Ok(true);
        }
        if let Some(canon_a) = &path_canon
            && let Some(canon_b) = canonicalize_if_exists(&resolved)?
            && canon_a == &canon_b
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn force_clean_stale_json_sections(
    path: &Path,
    existing_raw: &[u8],
    old_entry: &ManifestEntry,
    errored_sections: &BTreeSet<String>,
) -> Result<Option<Vec<u8>>, DriftError> {
    let mut root_obj = parse_json_object(path, existing_raw)?;
    let mut changed = false;
    if let Some(prev_sections) = &old_entry.owned_sections {
        for old_key in prev_sections.keys() {
            if errored_sections.contains(old_key) {
                continue;
            }
            if root_obj.shift_remove(old_key).is_some() {
                changed = true;
            }
        }
    }
    if !changed {
        return Ok(None);
    }
    let mut out = serde_json::to_vec_pretty(&Value::Object(root_obj)).map_err(|source| {
        DriftError::SerializeJson {
            path: path.to_path_buf(),
            source,
        }
    })?;
    out.push(b'\n');
    Ok(Some(out))
}

/// Updates the local state manifest after `import_path` adopts a native file into the Store so
/// that Drift is cleared and the file returns to `InSync`.
pub(crate) fn record_adopted_path(
    paths: &DaemonPaths,
    abs_path: &Path,
    report: &ImportReport,
) -> Result<(), DriftError> {
    let manifest_path = paths.state_manifest_path();
    let Some(mut manifest) = load_optional_manifest(&manifest_path)? else {
        return Ok(());
    };

    let matched_key = find_manifest_key(&manifest, abs_path)?;
    let partial_targets = allowed_partial_json_targets(paths.home_dir());
    let is_partial = partial_targets.iter().any(|target| {
        paths_lexically_equal(target, abs_path)
            || matched_key
                .as_ref()
                .is_some_and(|key| paths_lexically_equal(target, key))
    });

    if is_partial {
        let Some(key) = matched_key else {
            return Ok(());
        };
        let Some(disk_bytes) = read_optional_bytes(abs_path)? else {
            manifest.entries.remove(&key);
            return save_manifest(paths, &manifest);
        };
        let disk_obj = parse_json_object(abs_path, &disk_bytes)?;
        let Some(entry) = manifest.entries.get_mut(&key) else {
            return Ok(());
        };
        update_partial_json_entry(abs_path, entry, &disk_obj)?;
        if entry.owned_sections.as_ref().is_none_or(BTreeMap::is_empty) {
            manifest.entries.remove(&key);
        }
        return save_manifest(paths, &manifest);
    }

    let Some(disk_bytes) = read_optional_bytes(abs_path)? else {
        return Ok(());
    };
    let disk_hash = sha256_hex(&disk_bytes);

    if let Some(key) = matched_key {
        if let Some(entry) = manifest.entries.get_mut(&key) {
            entry.content_hash = disk_hash;
        }
    } else {
        let canonical_home = canonicalize_if_exists(paths.home_dir())?
            .unwrap_or_else(|| paths.home_dir().to_path_buf());
        if let Some(kind) = classify_native_path(&canonical_home, abs_path) {
            let sources = report
                .imported_files
                .iter()
                .filter_map(|p| {
                    p.strip_prefix(paths.store_root().as_path())
                        .ok()
                        .map(|rel| rel.to_string_lossy().replace('\\', "/"))
                })
                .collect();
            manifest.entries.insert(
                abs_path.to_path_buf(),
                ManifestEntry {
                    harness: harness_for_kind(&kind).to_owned(),
                    sources,
                    content_hash: disk_hash,
                    owned_sections: None,
                    owned_sub_entries: None,
                },
            );
        }
    }

    save_manifest(paths, &manifest)
}

fn update_partial_json_entry(
    path: &Path,
    entry: &mut ManifestEntry,
    disk_obj: &Map<String, Value>,
) -> Result<(), DriftError> {
    let mut updated_sections = BTreeMap::new();
    let mut projection = Map::new();
    if let Some(existing_sections) = &entry.owned_sections {
        for key in existing_sections.keys() {
            if let Some(val) = disk_obj.get(key) {
                let hash = canonical_json_hash(val).map_err(|source| DriftError::Hash {
                    path: path.to_path_buf(),
                    source,
                })?;
                updated_sections.insert(key.clone(), hash);
                projection.insert(key.clone(), val.clone());
            }
        }
    }
    entry.content_hash =
        canonical_json_hash(&Value::Object(projection)).map_err(|source| DriftError::Hash {
            path: path.to_path_buf(),
            source,
        })?;
    entry.owned_sections = (!updated_sections.is_empty()).then_some(updated_sections);
    Ok(())
}

fn classify_tracked_entry(
    path: &Path,
    entry: &ManifestEntry,
) -> Result<NativeFileStatus, DriftError> {
    let Some(disk_bytes) = read_optional_bytes(path)? else {
        let drifted_sections = entry
            .owned_sections
            .as_ref()
            .map_or_default(|s| s.keys().cloned().collect());
        return Ok(NativeFileStatus {
            path: path.to_path_buf(),
            state: NativeDriftState::Drifted,
            harness: Some(entry.harness.clone()),
            drifted_sections,
        });
    };

    if let Some(owned_sections) = &entry.owned_sections {
        let drifted_sections = drifted_owned_sections(path, &disk_bytes, owned_sections)?;
        let state = if drifted_sections.is_empty() {
            NativeDriftState::InSync
        } else {
            NativeDriftState::Drifted
        };
        return Ok(NativeFileStatus {
            path: path.to_path_buf(),
            state,
            harness: Some(entry.harness.clone()),
            drifted_sections,
        });
    }

    let state = if sha256_hex(&disk_bytes) == entry.content_hash {
        NativeDriftState::InSync
    } else {
        NativeDriftState::Drifted
    };
    Ok(NativeFileStatus {
        path: path.to_path_buf(),
        state,
        harness: Some(entry.harness.clone()),
        drifted_sections: Vec::new(),
    })
}

fn drifted_owned_sections(
    path: &Path,
    disk_bytes: &[u8],
    owned_sections: &BTreeMap<String, String>,
) -> Result<Vec<String>, DriftError> {
    let disk_obj = parse_json_object(path, disk_bytes)?;
    let mut drifted = Vec::new();
    for (section_key, recorded_hash) in owned_sections {
        match disk_obj.get(section_key) {
            Some(val) => {
                let current_hash = canonical_json_hash(val).map_err(|source| DriftError::Hash {
                    path: path.to_path_buf(),
                    source,
                })?;
                if &current_hash != recorded_hash {
                    drifted.push(section_key.clone());
                }
            }
            None => drifted.push(section_key.clone()),
        }
    }
    Ok(drifted)
}

fn find_manifest_entry<'a>(
    manifest: Option<&'a StateManifest>,
    target_path: &Path,
) -> Result<Option<&'a ManifestEntry>, DriftError> {
    let Some(manifest) = manifest else {
        return Ok(None);
    };
    if let Some(entry) = manifest.entries.get(target_path) {
        return Ok(Some(entry));
    }
    for (path, entry) in &manifest.entries {
        if paths_lexically_equal(path, target_path) {
            return Ok(Some(entry));
        }
    }
    if let Some(target_canon) = canonicalize_if_exists(target_path)? {
        for (path, entry) in &manifest.entries {
            if let Some(entry_canon) = canonicalize_if_exists(path)?
                && entry_canon == target_canon
            {
                return Ok(Some(entry));
            }
        }
    }
    Ok(None)
}

fn find_manifest_key(
    manifest: &StateManifest,
    abs_path: &Path,
) -> Result<Option<PathBuf>, DriftError> {
    if manifest.entries.contains_key(abs_path) {
        return Ok(Some(abs_path.to_path_buf()));
    }
    for path in manifest.entries.keys() {
        if paths_lexically_equal(path, abs_path) {
            return Ok(Some(path.clone()));
        }
    }
    let Some(target_canon) = canonicalize_if_exists(abs_path)? else {
        return Ok(None);
    };
    for path in manifest.entries.keys() {
        if let Some(entry_canon) = canonicalize_if_exists(path)?
            && entry_canon == target_canon
        {
            return Ok(Some(path.clone()));
        }
    }
    Ok(None)
}

fn resolve_cli_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        return path.to_path_buf();
    }
    match std::env::current_dir() {
        Ok(cwd) => cwd.join(path),
        Err(_) => path.to_path_buf(),
    }
}

fn parse_json_object(path: &Path, bytes: &[u8]) -> Result<Map<String, Value>, DriftError> {
    let parsed: Value = serde_json::from_slice(bytes).map_err(|source| DriftError::ParseJson {
        path: path.to_path_buf(),
        source,
    })?;
    match parsed {
        Value::Object(map) => Ok(map),
        _ => Err(DriftError::ExpectedJsonObject {
            path: path.to_path_buf(),
        }),
    }
}

fn path_exists_on_disk(path: &Path) -> Result<bool, DriftError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(source) => Err(DriftError::ReadFile {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn unmanaged_file_exists_on_disk(path: &Path) -> Result<bool, DriftError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.is_dir() || fs::metadata(path).is_ok_and(|target| target.is_dir()) {
                Ok(false)
            } else {
                Ok(true)
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(source) => Err(DriftError::ReadFile {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn read_optional_bytes(path: &Path) -> Result<Option<Vec<u8>>, DriftError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(source) => Err(DriftError::ReadFile {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn canonicalize_if_exists(path: &Path) -> Result<Option<PathBuf>, DriftError> {
    match fs::canonicalize(path) {
        Ok(canonical) => Ok(Some(canonical)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(source) => Err(DriftError::CanonicalizePath {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn load_optional_manifest(path: &Path) -> Result<Option<StateManifest>, DriftError> {
    let raw = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(DriftError::ReadManifest {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    match StateManifest::from_json_str(&raw) {
        Ok(manifest) => Ok(Some(manifest)),
        Err(ManifestError::UnsupportedVersion { version }) if version < STATE_MANIFEST_VERSION => {
            Ok(None)
        }
        Err(source) => Err(DriftError::ParseManifest {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn save_manifest(paths: &DaemonPaths, manifest: &StateManifest) -> Result<(), DriftError> {
    let data_dir = paths.data_dir();
    create_private_dir_all(data_dir).map_err(|source| DriftError::WriteManifest {
        path: data_dir.to_path_buf(),
        source,
    })?;
    let manifest_path = paths.state_manifest_path();
    let serialized = manifest
        .to_json_string()
        .map_err(DriftError::SerializeManifest)?;
    write_bytes_atomic(
        &manifest_path,
        serialized.as_bytes(),
        FilePermissions::UserOnly,
    )
    .map_err(|source| DriftError::WriteManifest {
        path: manifest_path,
        source,
    })
}

fn collect_existing_native_files(home_dir: &Path) -> Result<Vec<PathBuf>, DriftError> {
    let mut out = Vec::new();
    let claude_json = home_dir.join(".claude.json");
    if path_exists_on_disk(&claude_json)? {
        out.push(claude_json);
    }

    let claude_dir = home_dir.join(".claude");
    for candidate in [
        claude_dir.join("CLAUDE.md"),
        claude_dir.join("settings.json"),
    ] {
        if path_exists_on_disk(&candidate)? {
            out.push(candidate);
        }
    }
    for subdir in ["rules", "commands", "agents", "skills"] {
        collect_files_recursive(&claude_dir.join(subdir), &mut out)?;
    }

    let gemini_dir = home_dir.join(".gemini");
    for candidate in [
        gemini_dir.join("GEMINI.md"),
        gemini_dir.join("antigravity").join("mcp_config.json"),
        gemini_dir.join("antigravity").join("hooks.json"),
        gemini_dir.join("config").join("config.json"),
    ] {
        if path_exists_on_disk(&candidate)? {
            out.push(candidate);
        }
    }
    collect_files_recursive(&gemini_dir.join("antigravity").join("skills"), &mut out)?;

    out.sort();
    Ok(out)
}

fn collect_files_recursive(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), DriftError> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(DriftError::ReadDir {
                path: dir.to_path_buf(),
                source,
            });
        }
    };
    for entry in entries {
        let entry = entry.map_err(|source| DriftError::ReadDir {
            path: dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|source| DriftError::ReadDir {
            path: path.clone(),
            source,
        })?;
        if file_type.is_dir() {
            collect_files_recursive(&path, out)?;
        } else if file_type.is_file() || file_type.is_symlink() {
            out.push(path);
        }
    }
    Ok(())
}

const fn harness_for_kind(kind: &NativeTargetKind) -> &'static str {
    match kind {
        NativeTargetKind::ClaudeRootRule
        | NativeTargetKind::ClaudeTopicRule { .. }
        | NativeTargetKind::ClaudeSkill { .. }
        | NativeTargetKind::ClaudeCommand { .. }
        | NativeTargetKind::ClaudeAgent { .. }
        | NativeTargetKind::ClaudeMcpConfig
        | NativeTargetKind::ClaudeSettings => "claude",
        NativeTargetKind::AgyRootRule
        | NativeTargetKind::AgyTopicRule { .. }
        | NativeTargetKind::AgySkill { .. }
        | NativeTargetKind::AgyMcpConfig
        | NativeTargetKind::AgyHooks
        | NativeTargetKind::AgySettings => "agy",
    }
}
