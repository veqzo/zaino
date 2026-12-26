//! Drift detection and resolution between native Harness files and the local state manifest.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use thiserror::Error;
use zaino_config::{
    ManifestEntry, ManifestError, ManifestSubEntry, StateManifest, canonical_json_hash,
    parse_markdown_document, sha256_hex,
};
use zaino_harness::{
    NativeTarget, NativeTargetKind, allowed_partial_json_targets, classify_native_path,
    native_scan_dirs, native_scan_files,
};

use crate::generate::{
    GenerateError, canonicalize_if_exists, load_manifest, read_optional_bytes, save_manifest,
};
use crate::identity::{MachineIdentityError, read_env_machine, resolve_machine_identity};
use crate::import::ImportReport;
use crate::paths::{DaemonPaths, paths_lexically_equal, strip_root_prefix};

type OwnedSubEntries = BTreeMap<String, BTreeMap<String, ManifestSubEntry>>;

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
    /// Resolving the Machine identity needed to create a new state manifest failed.
    #[error(transparent)]
    MachineIdentity(#[from] MachineIdentityError),
    /// A `generate` helper failed with an error this module does not map directly.
    #[error(transparent)]
    Generate(Box<GenerateError>),
}

pub(crate) enum PlannedFileDecision {
    Write,
    SkipDrifted,
    SkipUnmanaged,
}

pub(crate) enum PlannedPatchDecision {
    Apply,
    SkipDrifted,
    SkipUnmanaged,
}

/// Inspects all tracked and unmanaged native Harness Agent config files and classifies each as
/// `InSync`, `Drifted`, or `Unmanaged`.
pub fn detect_drift(paths: &DaemonPaths) -> Result<DriftReport, DriftError> {
    let manifest = load_manifest(&paths.state_manifest_path())?;
    detect_drift_with_manifest(paths, manifest.as_ref())
}

fn detect_drift_with_manifest(
    paths: &DaemonPaths,
    manifest: Option<&StateManifest>,
) -> Result<DriftReport, DriftError> {
    let mut report = DriftReport::default();
    let mut tracked_canonical = BTreeSet::new();

    if let Some(manifest) = manifest {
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

    let native_files = collect_existing_native_files(paths)?;
    for native_path in native_files {
        let is_tracked_lexical = manifest.is_some_and(|m| {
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
        let native_paths = paths.native_override_paths();
        let harness = classify_native_path(&canonical_home, &native_paths, &native_path)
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

/// One Store-relative file with Drift and whether its native target can be adopted 1:1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriftedStoreTarget {
    /// Native file that drifted.
    pub native_path: PathBuf,
    /// `true` when one Store file maps to this native file without concatenation or partial JSON.
    pub one_to_one: bool,
    pub adopt_into_source: bool,
}

/// Maps each Store-relative path with Drift to its native target and Adopt capability.
///
/// Root rule concatenation and partial JSON files can map several Store entries to one native
/// file, so each Store path keeps the first native target found. Returns an empty map when no
/// tracked native file has Drift.
pub fn drifted_store_targets(
    paths: &DaemonPaths,
) -> Result<BTreeMap<String, DriftedStoreTarget>, DriftError> {
    let manifest = load_manifest(&paths.state_manifest_path())?;
    let report = detect_drift_with_manifest(paths, manifest.as_ref())?;
    if report.drifted.is_empty() {
        return Ok(BTreeMap::new());
    }
    let Some(manifest) = manifest else {
        return Ok(BTreeMap::new());
    };

    let mut targets = BTreeMap::new();
    for status in &report.drifted {
        let Some((_, entry)) = manifest
            .entries
            .iter()
            .find(|(path, _)| paths_lexically_equal(path, &status.path))
        else {
            continue;
        };
        let one_to_one = one_to_one_store_path(paths, &status.path, entry)?.is_some();
        let adopt_into_source = crate::import::can_adopt_into_source(paths, &status.path, entry);
        for source in &entry.sources {
            targets
                .entry(source.clone())
                .or_insert_with(|| DriftedStoreTarget {
                    native_path: status.path.clone(),
                    one_to_one,
                    adopt_into_source,
                });
        }
        if let Some(sub_entries) = &entry.owned_sub_entries {
            for entries in sub_entries.values() {
                for sub_entry in entries.values() {
                    targets
                        .entry(sub_entry.store_path.clone())
                        .or_insert_with(|| DriftedStoreTarget {
                            native_path: status.path.clone(),
                            one_to_one,
                            adopt_into_source,
                        });
                }
            }
        }
    }
    Ok(targets)
}

/// Returns the Store-relative destination when `native_path` maps 1:1 to a Store source.
///
/// Root rules (N:1) and partial JSON files return `None` and Adopt stays unavailable.
pub(crate) fn one_to_one_store_path(
    paths: &DaemonPaths,
    native_path: &Path,
    entry: &ManifestEntry,
) -> Result<Option<String>, DriftError> {
    if entry.is_partial_json() || entry.sources.len() != 1 {
        return Ok(None);
    }
    let Some(source) = entry.sources.first() else {
        return Ok(None);
    };
    let canonical_home =
        canonicalize_if_exists(paths.home_dir())?.unwrap_or_else(|| paths.home_dir().to_path_buf());
    let native_paths = paths.native_override_paths();
    let Some(kind) = classify_native_path(&canonical_home, &native_paths, native_path) else {
        return Ok(None);
    };
    let Some(expected) = one_to_one_destination(&kind) else {
        return Ok(None);
    };
    let rule_alias = match &kind.kind {
        NativeTargetKind::TopicRule {
            file_name,
            allows_alias: true,
        } if &expected != source => {
            let source_path = Path::new(source);
            if source_path.parent() != Some(Path::new("rules"))
                || source_path.extension() != Some(std::ffi::OsStr::new("md"))
            {
                return Ok(None);
            }
            Path::new(file_name)
                .file_stem()
                .and_then(std::ffi::OsStr::to_str)
        }
        _ if &expected != source => return Ok(None),
        _ => None,
    };
    if &expected != source && rule_alias.is_none() {
        return Ok(None);
    }
    if matches!(
        &kind.kind,
        NativeTargetKind::Skill { rel_path, .. }
            if rel_path.as_path() != Path::new("SKILL.md")
    ) {
        // Supporting skill files only need the secret scan, so they need no Markdown parsing.
        return Ok(Some(expected));
    }

    let store_file = paths.store_root().as_path().join(source);
    let raw =
        match crate::import::read_bounded_bytes(&store_file, crate::import::MAX_STORE_FILE_BYTES) {
            Ok(Some(raw)) => raw,
            Ok(None) => return Ok(None),
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            Err(source) => {
                return Err(DriftError::ReadFile {
                    path: store_file,
                    source,
                });
            }
        };
    let raw = std::str::from_utf8(&raw).map_err(|err| DriftError::ReadFile {
        path: store_file,
        source: std::io::Error::new(ErrorKind::InvalidData, err),
    })?;
    let Ok(document) = parse_markdown_document(raw) else {
        return Ok(None);
    };
    if let Some(native_stem) = rule_alias
        && !document
            .frontmatter
            .get_native_name()
            .is_ok_and(|name| name.as_deref() == Some(native_stem))
    {
        return Ok(None);
    }

    Ok(Some(source.clone()))
}

fn one_to_one_destination(target: &NativeTarget) -> Option<String> {
    match &target.kind {
        NativeTargetKind::TopicRule { file_name, .. } => Some(format!("rules/{file_name}")),
        NativeTargetKind::Skill {
            skill_name,
            rel_path,
        } => Some(format!(
            "skills/{skill_name}/{}",
            rel_path.to_string_lossy().replace('\\', "/")
        )),
        NativeTargetKind::RoutedMarkdown {
            store_dir,
            file_name,
        } => Some(format!("{store_dir}/{file_name}")),
        NativeTargetKind::RootRule { .. }
        | NativeTargetKind::SharedMcpConfig
        | NativeTargetKind::McpConfig
        | NativeTargetKind::SettingsWithGuards
        | NativeTargetKind::Hooks
        | NativeTargetKind::Settings => None,
    }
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
    planned_sections: &BTreeMap<String, Value>,
    previous_entry: Option<&ManifestEntry>,
    overwrite_targets: &[PathBuf],
) -> Result<PlannedPatchDecision, DriftError> {
    if matches_overwrite_target(target_path, overwrite_targets)? {
        return Ok(PlannedPatchDecision::Apply);
    }
    let Some(entry) = previous_entry else {
        return classify_unmanaged_patch(target_path, planned_sections);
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

fn classify_unmanaged_patch(
    target_path: &Path,
    planned_sections: &BTreeMap<String, Value>,
) -> Result<PlannedPatchDecision, DriftError> {
    let Some(disk_bytes) = read_optional_bytes(target_path)? else {
        return Ok(PlannedPatchDecision::Apply);
    };
    let disk_obj = parse_json_object(target_path, &disk_bytes)?;
    for (key, planned) in planned_sections {
        let Some(existing) = disk_obj.get(key) else {
            continue;
        };
        let existing_hash = canonical_json_hash(existing).map_err(|source| DriftError::Hash {
            path: target_path.to_path_buf(),
            source,
        })?;
        let planned_hash = canonical_json_hash(planned).map_err(|source| DriftError::Hash {
            path: target_path.to_path_buf(),
            source,
        })?;
        if existing_hash != planned_hash {
            return Ok(PlannedPatchDecision::SkipUnmanaged);
        }
    }
    Ok(PlannedPatchDecision::Apply)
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

pub(crate) struct ForceCleanOutcome {
    pub bytes: Option<Vec<u8>>,
    pub remaining_entry: Option<ManifestEntry>,
}

pub(crate) fn force_clean_stale_json_sections(
    path: &Path,
    existing_raw: &[u8],
    old_entry: &ManifestEntry,
    errored_sections: &BTreeSet<String>,
) -> Result<ForceCleanOutcome, DriftError> {
    let mut root_obj = parse_json_object(path, existing_raw)?;
    let mut changed = false;
    let mut removed_keys = Vec::new();
    let mut remaining_sections = BTreeMap::new();
    if let Some(prev_sections) = &old_entry.owned_sections {
        for (old_key, old_hash) in prev_sections {
            if errored_sections.contains(old_key) {
                remaining_sections.insert(old_key.clone(), old_hash.clone());
                continue;
            }
            if root_obj.shift_remove(old_key).is_some() {
                removed_keys.push(old_key.clone());
                changed = true;
            }
        }
    }
    let remaining_entry = (!remaining_sections.is_empty()).then(|| {
        let owned_sub_entries = old_entry.owned_sub_entries.as_ref().and_then(|map| {
            let kept: OwnedSubEntries = map
                .iter()
                .filter(|(section_key, _)| remaining_sections.contains_key(*section_key))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            (!kept.is_empty()).then_some(kept)
        });
        ManifestEntry {
            harness: old_entry.harness.clone(),
            sources: old_entry.sources.clone(),
            content_hash: old_entry.content_hash.clone(),
            owned_sections: Some(remaining_sections),
            owned_sub_entries,
        }
    });
    let bytes = if changed {
        if zaino_harness::is_toml_path(path) {
            let existing_str =
                std::str::from_utf8(existing_raw).map_err(|err| DriftError::ParseJson {
                    path: path.to_path_buf(),
                    source: serde::de::Error::custom(err),
                })?;
            let paths: Vec<[&str; 1]> = removed_keys.iter().map(|key| [key.as_str()]).collect();
            let path_refs: Vec<&[&str]> = paths.iter().map(|p| &p[..]).collect();
            Some(
                zaino_harness::remove_toml_keys(existing_str, &path_refs)
                    .map_err(|err| DriftError::SerializeJson {
                        path: path.to_path_buf(),
                        source: serde::de::Error::custom(err),
                    })?
                    .into_bytes(),
            )
        } else {
            let mut out =
                serde_json::to_vec_pretty(&Value::Object(root_obj)).map_err(|source| {
                    DriftError::SerializeJson {
                        path: path.to_path_buf(),
                        source,
                    }
                })?;
            out.push(b'\n');
            Some(out)
        }
    } else {
        None
    };
    Ok(ForceCleanOutcome {
        bytes,
        remaining_entry,
    })
}

/// Updates the local state manifest after `import_path` adopts a native file into the Store so
/// that Drift is cleared and the file returns to `InSync`.
pub(crate) fn record_adopted_path(
    paths: &DaemonPaths,
    abs_path: &Path,
    report: &ImportReport,
    disk_bytes: &[u8],
) -> Result<(), DriftError> {
    let manifest_path = paths.state_manifest_path();
    let existing_manifest = load_manifest(&manifest_path)?;
    let created = existing_manifest.is_none();
    let mut manifest = if let Some(manifest) = existing_manifest {
        manifest
    } else {
        let env_machine = read_env_machine()?;
        match resolve_machine_identity(paths, env_machine.as_deref()) {
            Ok(resolved) => StateManifest::new(resolved.name),
            Err(MachineIdentityError::NotConfigured) => return Ok(()),
            Err(source) => return Err(source.into()),
        }
    };
    let original = manifest.clone();

    let default_key = lexical_native_path(paths, abs_path)?;
    let matched_key = find_manifest_slot(&manifest, &default_key).map(|(key, _)| key.clone());
    let canonical_home =
        canonicalize_if_exists(paths.home_dir())?.unwrap_or_else(|| paths.home_dir().to_path_buf());
    let native_paths = paths.native_override_paths();
    let kind = classify_native_path(&canonical_home, &native_paths, abs_path);
    let partial_targets = allowed_partial_json_targets(paths.home_dir(), &native_paths);
    let is_partial = partial_targets.iter().any(|target| {
        paths_lexically_equal(target, &default_key)
            || matched_key
                .as_ref()
                .is_some_and(|key| paths_lexically_equal(target, key))
    });

    if is_partial {
        let key = matched_key.unwrap_or_else(|| default_key.clone());
        let disk_obj = parse_json_object(abs_path, disk_bytes)?;
        let entry = manifest
            .entries
            .entry(key.clone())
            .or_insert_with(|| ManifestEntry {
                harness: kind
                    .as_ref()
                    .map_or_else(String::new, |kind| harness_for_kind(kind).to_owned()),
                sources: store_sources(paths, report),
                content_hash: String::new(),
                owned_sections: None,
                owned_sub_entries: None,
            });
        update_partial_json_entry(abs_path, entry, &disk_obj, kind.as_ref())?;
        if entry.owned_sections.as_ref().is_none_or(BTreeMap::is_empty) {
            manifest.entries.remove(&key);
        }
        save_manifest_if_changed(paths, &manifest, &original, created)?;
        return Ok(());
    }

    let disk_hash = sha256_hex(disk_bytes);

    if let Some(key) = matched_key {
        if let Some(entry) = manifest.entries.get_mut(&key) {
            entry.content_hash = disk_hash;
        }
    } else if let Some(kind) = kind {
        manifest.entries.insert(
            default_key,
            ManifestEntry {
                harness: harness_for_kind(&kind).to_owned(),
                sources: store_sources(paths, report),
                content_hash: disk_hash,
                owned_sections: None,
                owned_sub_entries: None,
            },
        );
    }

    save_manifest_if_changed(paths, &manifest, &original, created)?;
    Ok(())
}

/// Maps a canonical import path back to the lexical native path that `generate` records.
///
/// A symlinked ancestor such as macOS `/var` makes the canonical form differ from the
/// native roots, so manifest keys must keep the lexical form. Only the canonical prefix of a
/// native root is swapped back. Matching by file identity would merge sibling Harness paths
/// that are symlinks to one file.
fn lexical_native_path(paths: &DaemonPaths, abs_path: &Path) -> Result<PathBuf, DriftError> {
    let native_paths = paths.native_override_paths();
    for root in [native_paths.root_dir.as_path(), paths.home_dir()] {
        let canonical = canonicalize_if_exists(root)?;
        if let Some(rel) = strip_root_prefix(abs_path, root, canonical.as_deref()) {
            return Ok(root.join(rel));
        }
    }
    Ok(dunce::simplified(abs_path).to_path_buf())
}

fn save_manifest_if_changed(
    paths: &DaemonPaths,
    manifest: &StateManifest,
    original: &StateManifest,
    created: bool,
) -> Result<(), DriftError> {
    if !created && manifest == original {
        return Ok(());
    }
    save_manifest(paths, manifest)?;
    Ok(())
}

fn store_sources(paths: &DaemonPaths, report: &ImportReport) -> Vec<String> {
    report
        .imported_files
        .iter()
        .filter_map(|path| {
            path.strip_prefix(paths.store_root().as_path())
                .ok()
                .map(|rel| rel.to_string_lossy().replace('\\', "/"))
        })
        .collect()
}

fn update_partial_json_entry(
    path: &Path,
    entry: &mut ManifestEntry,
    disk_obj: &Map<String, Value>,
    kind: Option<&NativeTarget>,
) -> Result<(), DriftError> {
    let mut section_keys: BTreeSet<String> = entry
        .owned_sections
        .as_ref()
        .map_or_default(|sections| sections.keys().cloned().collect());
    match managed_partial_sections(kind) {
        Some(managed) => {
            for key in managed {
                if disk_obj.contains_key(&key) {
                    section_keys.insert(key.clone());
                }
            }
        }
        None => section_keys.extend(disk_obj.keys().cloned()),
    }

    let mut updated_sections = BTreeMap::new();
    let mut projection = Map::new();
    for key in section_keys {
        let Some(val) = disk_obj.get(&key) else {
            continue;
        };
        let hash = canonical_json_hash(val).map_err(|source| DriftError::Hash {
            path: path.to_path_buf(),
            source,
        })?;
        updated_sections.insert(key.clone(), hash);
        projection.insert(key, val.clone());
    }
    entry.content_hash =
        canonical_json_hash(&Value::Object(projection)).map_err(|source| DriftError::Hash {
            path: path.to_path_buf(),
            source,
        })?;
    entry.owned_sub_entries = refresh_owned_sub_entries(
        path,
        kind,
        entry.owned_sub_entries.as_ref(),
        disk_obj,
        &updated_sections,
    )?;
    entry.owned_sections = (!updated_sections.is_empty()).then_some(updated_sections);
    Ok(())
}

fn managed_partial_sections(kind: Option<&NativeTarget>) -> Option<BTreeSet<String>> {
    let target = kind?;
    (target.kind == NativeTargetKind::SharedMcpConfig)
        .then(|| BTreeSet::from([target.harness.mcp_section().to_owned()]))
}

fn refresh_owned_sub_entries(
    path: &Path,
    kind: Option<&NativeTarget>,
    previous: Option<&OwnedSubEntries>,
    disk_obj: &Map<String, Value>,
    updated_sections: &BTreeMap<String, String>,
) -> Result<Option<OwnedSubEntries>, DriftError> {
    let Some(previous) = previous else {
        return Ok(None);
    };
    let mut refreshed_sections = BTreeMap::new();
    for (section, sub_entries) in previous {
        if !updated_sections.contains_key(section) {
            continue;
        }
        let mut refreshed = sub_entries.clone();
        if section == "hooks"
            && let (Some(target), Some(value)) = (kind, disk_obj.get(section))
        {
            let hooks = target.harness.native_hooks(value);
            refresh_hook_sub_entries(path, &mut refreshed, &hooks)?;
        }
        if !refreshed.is_empty() {
            refreshed_sections.insert(section.clone(), refreshed);
        }
    }
    Ok((!refreshed_sections.is_empty()).then_some(refreshed_sections))
}

fn refresh_hook_sub_entries(
    path: &Path,
    sub_entries: &mut BTreeMap<String, ManifestSubEntry>,
    hooks: &[zaino_harness::NativeHook<'_>],
) -> Result<(), DriftError> {
    let mut by_locator: BTreeMap<Vec<String>, Vec<String>> = BTreeMap::new();
    for (hook_name, sub_entry) in sub_entries.iter() {
        by_locator
            .entry(sub_entry.locator.clone())
            .or_default()
            .push(hook_name.clone());
    }
    for (locator, hook_names) in by_locator {
        let mut available = hook_handler_hashes(path, hooks, &locator)?;
        let mut unresolved = Vec::new();
        for hook_name in &hook_names {
            let old_hash = &sub_entries[hook_name].content_hash;
            if let Some(index) = available.iter().position(|hash| hash == old_hash) {
                available.remove(index);
            } else {
                unresolved.push(hook_name.clone());
            }
        }
        for hook_name in unresolved {
            let Some(sub_entry) = sub_entries.get_mut(&hook_name) else {
                break;
            };
            let Some(content_hash) = available.first().cloned() else {
                break;
            };
            available.remove(0);
            sub_entry.content_hash = content_hash;
        }
    }
    Ok(())
}

fn hook_handler_hashes(
    path: &Path,
    hooks: &[zaino_harness::NativeHook<'_>],
    locator: &[String],
) -> Result<Vec<String>, DriftError> {
    let Some(event) = locator.first() else {
        return Ok(Vec::new());
    };
    let expected_matcher_hash = locator.get(1).map(String::as_str);
    hooks
        .iter()
        .filter(|hook| {
            hook.event == event
                && hook
                    .matcher
                    .map(|matcher| sha256_hex(matcher.as_bytes()))
                    .as_deref()
                    == expected_matcher_hash
        })
        .map(|hook| {
            canonical_json_hash(hook.handler).map_err(|source| DriftError::Hash {
                path: path.to_path_buf(),
                source,
            })
        })
        .collect()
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

/// Finds the manifest slot that tracks the lexical native path `key`.
///
/// It matches by path, never by file identity, so symlinked sibling Harness paths keep their
/// own entries.
fn find_manifest_slot<'a>(
    manifest: &'a StateManifest,
    key: &Path,
) -> Option<(&'a PathBuf, &'a ManifestEntry)> {
    manifest.entries.get_key_value(key).or_else(|| {
        manifest
            .entries
            .iter()
            .find(|(tracked, _)| paths_lexically_equal(tracked, key))
    })
}

/// Match an Adopt request through an ancestor alias without resolving the final component.
/// Callers validate and use the recorded path so a redirected tracked file is still refused.
pub(crate) fn adopt_manifest_slot<'a>(
    manifest: &'a StateManifest,
    native: &Path,
) -> Option<(&'a PathBuf, &'a ManifestEntry)> {
    find_manifest_slot(manifest, native).or_else(|| {
        let name = native.file_name()?;
        let parent = native.parent()?.canonicalize().ok()?;
        let mut matches = manifest.entries.iter().filter(|(tracked, _)| {
            tracked.file_name() == Some(name)
                && tracked
                    .parent()
                    .and_then(|p| p.canonicalize().ok())
                    .as_ref()
                    == Some(&parent)
        });
        let entry = matches.next()?;
        matches.next().is_none().then_some(entry)
    })
}

/// Returns the manifest entry that tracks `abs_path`, which may be in canonical form.
pub(crate) fn tracked_manifest_entry<'a>(
    paths: &DaemonPaths,
    manifest: &'a StateManifest,
    abs_path: &Path,
) -> Result<Option<&'a ManifestEntry>, DriftError> {
    let key = lexical_native_path(paths, abs_path)?;
    Ok(find_manifest_slot(manifest, &key).map(|(_, entry)| entry))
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
    if zaino_harness::is_toml_path(path) {
        return zaino_harness::parse_toml_as_json_object(bytes).map_err(|err| {
            DriftError::ParseJson {
                path: path.to_path_buf(),
                source: serde::de::Error::custom(err),
            }
        });
    }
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

impl From<GenerateError> for DriftError {
    fn from(error: GenerateError) -> Self {
        match error {
            GenerateError::Drift(error) => error,
            GenerateError::ReadManifest { path, source } => Self::ReadManifest { path, source },
            GenerateError::ParseManifest { path, source } => Self::ParseManifest { path, source },
            GenerateError::SerializeManifest(source) => Self::SerializeManifest(source),
            GenerateError::WriteManifest { path, source } => Self::WriteManifest { path, source },
            GenerateError::ReadPartialJson { path, source } => Self::ReadFile { path, source },
            GenerateError::CanonicalizePath { path, source } => {
                Self::CanonicalizePath { path, source }
            }
            other => Self::Generate(Box::new(other)),
        }
    }
}

fn collect_existing_native_files(paths: &DaemonPaths) -> Result<Vec<PathBuf>, DriftError> {
    let native_paths = paths.native_override_paths();
    let mut out = Vec::new();
    for candidate in native_scan_files(paths.home_dir(), &native_paths) {
        if path_exists_on_disk(&candidate)? {
            out.push(candidate);
        }
    }
    for dir in native_scan_dirs(paths.home_dir(), &native_paths) {
        collect_files_recursive(&dir, &mut out)?;
    }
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

const fn harness_for_kind(target: &NativeTarget) -> &'static str {
    target.harness.as_str()
}
