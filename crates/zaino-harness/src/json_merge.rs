//! Partial-key JSON ownership merge and stale owned-section cleanup.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use thiserror::Error;
use zaino_config::{ManifestEntry, ManifestError, ManifestSubEntry, canonical_json_hash};

use crate::{FilePermissions, Harness, PlannedFile};

pub(crate) type CarryOverHooks = fn(
    &Path,
    &Map<String, Value>,
    Option<&BTreeMap<String, ManifestSubEntry>>,
    &BTreeMap<String, String>,
    &mut BTreeMap<String, Value>,
    &mut BTreeMap<String, BTreeMap<String, ManifestSubEntry>>,
    &mut BTreeSet<String>,
) -> Result<bool, JsonMergeError>;

/// Per-section carryover rules preserving previously generated native sub-entries when a Store item fails `${VAR}` lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SectionCarryover {
    /// Preserves failed keys inside a map section (for example `mcpServers` or `env`).
    MapKeys {
        /// Failed sub-key name -> Store-relative source path.
        entries: BTreeMap<String, String>,
        /// Whether preserving any sub-key requires `FilePermissions::UserOnly`.
        requires_user_only: bool,
    },
    /// Preserves failed keys inside a nested map section (for example `mcp.servers`).
    NestedMapKeys {
        /// Child object key inside the top-level section (for example `"servers"`).
        child_key: String,
        /// Failed sub-key name -> Store-relative source path.
        entries: BTreeMap<String, String>,
        /// Whether preserving any sub-key requires `FilePermissions::UserOnly`.
        requires_user_only: bool,
    },
    /// Preserves failed sub-entries handled by a Harness-specific adapter inside a structured section.
    HarnessSubEntries {
        /// Failed entry identifier -> Store-relative source path.
        entries: BTreeMap<String, String>,
    },
}

/// Carryover metadata attached to a [`PlannedJsonPatch`] for partial failure recovery.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PatchCarryover {
    /// Validated per-section sub-entry metadata to persist in `state-manifest.json`.
    pub owned_sub_entries: BTreeMap<String, BTreeMap<String, ManifestSubEntry>>,
    /// Per-section sub-entry carryover instructions.
    pub sections: BTreeMap<String, SectionCarryover>,
    /// Store-relative source paths for whole top-level keys listed in `errored_sections`.
    pub errored_section_sources: BTreeMap<String, Vec<String>>,
    /// Whether preserving any key in `errored_sections` requires `FilePermissions::UserOnly`.
    pub errored_section_requires_user_only: bool,
    /// Keep a native hook section when rejected commands cannot be mapped safely.
    pub protect_unmapped_hooks: bool,
    /// Sibling keys to preserve inside an existing owned object section (for example `mcp.timeout`).
    pub preserve_siblings: BTreeMap<String, Vec<String>>,
}

/// Planned partial update to a shared native JSON file.
#[derive(Clone, PartialEq, Eq)]
pub struct PlannedJsonPatch {
    /// Destination path on the local filesystem.
    pub target_path: PathBuf,
    /// Harness owning this JSON patch.
    pub harness: Harness,
    /// Store-relative source paths contributing to this patch.
    pub sources: Vec<String>,
    /// Owned top-level keys to write or update in the native JSON object.
    pub sections: BTreeMap<String, Value>,
    /// Unix permission policy required when writing the merged file.
    pub permissions: FilePermissions,
    /// Per-entry carryover and hook manifest metadata when some entries failed `${VAR}` resolution.
    pub carryover: PatchCarryover,
}

impl fmt::Debug for PlannedJsonPatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let section_keys: Vec<&str> = self.sections.keys().map(String::as_str).collect();
        f.debug_struct("PlannedJsonPatch")
            .field("target_path", &self.target_path)
            .field("harness", &self.harness)
            .field("sources", &self.sources)
            .field("section_keys", &section_keys)
            .field("sections_len", &self.sections.len())
            .field("permissions", &self.permissions)
            .field("carryover", &self.carryover)
            .finish_non_exhaustive()
    }
}

/// Failed entries in a standalone JSON file (`mcp_config.json` or `hooks.json`) to preserve from disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandaloneJsonCarryover {
    /// Destination standalone JSON path.
    pub target_path: PathBuf,
    /// Owning Harness.
    pub harness: Harness,
    /// Optional container object key (`Some("mcpServers")` for `mcp_config.json`, `None` for `hooks.json`).
    pub container_key: Option<String>,
    /// Failed entry key -> Store-relative source path.
    pub failed_entries: BTreeMap<String, String>,
}

/// Output produced by merging a [`PlannedJsonPatch`] against an optional existing JSON file.
#[derive(Clone, PartialEq, Eq)]
pub struct JsonMergeResult {
    /// Serialized pretty JSON bytes (with trailing newline) ready to write.
    pub bytes: Vec<u8>,
    /// Updated manifest entry tracking only the owned top-level keys and section hashes.
    pub manifest_entry: ManifestEntry,
    /// Previously owned stale keys retained on disk because their local JSON values drifted.
    pub drifted_stale_keys: Vec<String>,
    /// Effective permission policy required when writing `bytes` (accounts for carried-over secrets).
    pub permissions: FilePermissions,
    /// `true` when `bytes` should be written to disk (`sections` applied or stale keys removed).
    pub changed: bool,
}

impl fmt::Debug for JsonMergeResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JsonMergeResult")
            .field("bytes_len", &self.bytes.len())
            .field("manifest_entry", &self.manifest_entry)
            .field("drifted_stale_keys", &self.drifted_stale_keys)
            .field("permissions", &self.permissions)
            .field("changed", &self.changed)
            .finish_non_exhaustive()
    }
}

/// Output produced when all Zaino sources for a shared JSON file are removed or inactive.
#[derive(Clone, PartialEq, Eq)]
pub struct StaleJsonCleanResult {
    /// Rewritten file bytes if one or more non-drifted owned keys were removed.
    pub updated_bytes: Option<Vec<u8>>,
    /// Retained manifest entry if drifted or errored owned keys remain on disk.
    pub remaining_entry: Option<ManifestEntry>,
    /// Previously owned keys kept on disk because their local JSON values drifted.
    pub drifted_keys: Vec<String>,
}

impl fmt::Debug for StaleJsonCleanResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StaleJsonCleanResult")
            .field(
                "updated_bytes_len",
                &self.updated_bytes.as_ref().map(Vec::len),
            )
            .field("remaining_entry", &self.remaining_entry)
            .field("drifted_keys", &self.drifted_keys)
            .finish_non_exhaustive()
    }
}

/// Errors produced while merging or cleaning partial-ownership JSON files.
#[derive(Debug, Error)]
pub enum JsonMergeError {
    /// Existing native JSON file could not be parsed as JSON.
    #[error("failed to parse existing native JSON file `{path}`: {source}")]
    ParseExisting {
        /// Path to the malformed JSON file.
        path: PathBuf,
        /// Underlying JSON parser error.
        #[source]
        source: serde_json::Error,
    },
    /// Existing native JSON file did not have a JSON object at its top level.
    #[error("existing native JSON file `{path}` must contain a top-level JSON object")]
    ExpectedObject {
        /// Path to the non-object JSON file.
        path: PathBuf,
    },
    /// Serializing the updated JSON document failed.
    #[error("failed to serialize native JSON file `{path}`: {source}")]
    Serialize {
        /// Target native JSON path.
        path: PathBuf,
        /// Underlying JSON serializer error.
        #[source]
        source: serde_json::Error,
    },
    /// Computing canonical SHA-256 section hashes failed.
    #[error("failed to compute manifest hash for `{path}`: {source}")]
    ManifestHash {
        /// Target native JSON path.
        path: PathBuf,
        /// Underlying manifest hashing error.
        #[source]
        source: ManifestError,
    },
    /// Expected JSON structure inside a partial-ownership section was invalid.
    #[error("native JSON file `{path}` section `{section}` must be a JSON {expected}")]
    MalformedSection {
        /// Target native JSON path.
        path: PathBuf,
        /// Dot-separated section path inside the JSON document.
        section: String,
        /// Expected JSON value type (`"object"` or `"array"`).
        expected: &'static str,
    },
}

struct PatchMergeState {
    root_obj: Map<String, Value>,
    resolved_sections: BTreeMap<String, Value>,
    owned_sections: BTreeMap<String, String>,
    drifted_stale_keys: Vec<String>,
    hash_projection: Map<String, Value>,
    effective_sources: BTreeSet<String>,
    effective_sub_entries: BTreeMap<String, BTreeMap<String, ManifestSubEntry>>,
    effective_permissions: FilePermissions,
    removed_any_stale: bool,
    removed_stale_keys: Vec<String>,
}

impl PatchMergeState {
    fn new(existing_root: Map<String, Value>, patch: &PlannedJsonPatch) -> Self {
        Self {
            root_obj: existing_root,
            resolved_sections: patch.sections.clone(),
            owned_sections: BTreeMap::new(),
            drifted_stale_keys: Vec::new(),
            hash_projection: Map::new(),
            effective_sources: patch.sources.iter().cloned().collect(),
            effective_sub_entries: patch.carryover.owned_sub_entries.clone(),
            effective_permissions: patch.permissions,
            removed_any_stale: false,
            removed_stale_keys: Vec::new(),
        }
    }

    fn resolve_carryovers(
        &mut self,
        target_path: &Path,
        harness: Harness,
        existing_root: &Map<String, Value>,
        previous_entry: Option<&ManifestEntry>,
        carryover: &PatchCarryover,
    ) -> Result<(), JsonMergeError> {
        for (section_key, spec) in &carryover.sections {
            self.resolve_section(
                target_path,
                harness,
                existing_root,
                previous_entry,
                section_key,
                spec,
            )?;
        }
        Ok(())
    }

    fn retain_errored_section(
        &mut self,
        patch: &PlannedJsonPatch,
        previous_entry: Option<&ManifestEntry>,
        old_key: &String,
        old_hash: &str,
    ) {
        self.owned_sections
            .insert(old_key.clone(), old_hash.to_owned());
        if let Some(existing_val) = self.root_obj.get(old_key) {
            self.hash_projection
                .insert(old_key.clone(), existing_val.clone());
            if patch.carryover.errored_section_requires_user_only {
                self.effective_permissions = FilePermissions::UserOnly;
            }
        }
        if let Some(err_sources) = patch.carryover.errored_section_sources.get(old_key) {
            self.effective_sources.extend(err_sources.iter().cloned());
        }
        if let Some(prev_sub) = previous_entry
            .and_then(|entry| entry.owned_sub_entries.as_ref())
            .and_then(|map| map.get(old_key))
        {
            let entry_map = self
                .effective_sub_entries
                .entry(old_key.clone())
                .or_default();
            if entry_map.is_empty() {
                entry_map.extend(prev_sub.iter().map(|(k, v)| (k.clone(), v.clone())));
            }
        }
    }

    fn remove_stale_section(
        &mut self,
        patch: &PlannedJsonPatch,
        old_key: &String,
        mut retained: Value,
    ) {
        if let Some(keys) = patch.carryover.preserve_siblings.get(old_key)
            && let Some(object) = retained.as_object_mut()
        {
            object.retain(|name, _| keys.contains(name));
            if !object.is_empty() {
                self.root_obj.insert(old_key.clone(), retained);
                self.removed_any_stale = true;
                return;
            }
        }
        self.root_obj.shift_remove(old_key);
        self.removed_any_stale = true;
        self.removed_stale_keys.push(old_key.clone());
    }

    fn resolve_section(
        &mut self,
        target_path: &Path,
        harness: Harness,
        existing_root: &Map<String, Value>,
        previous_entry: Option<&ManifestEntry>,
        section_key: &String,
        spec: &SectionCarryover,
    ) -> Result<(), JsonMergeError> {
        match spec {
            SectionCarryover::MapKeys {
                entries,
                requires_user_only,
            } => {
                let Some(existing_map) = existing_root.get(section_key).and_then(Value::as_object)
                else {
                    return Ok(());
                };
                for (entry_key, source_path) in entries {
                    let Some(existing_val) = existing_map.get(entry_key) else {
                        continue;
                    };
                    let target_obj = self
                        .resolved_sections
                        .entry(section_key.clone())
                        .or_insert_with(|| Value::Object(Map::new()));
                    let Value::Object(dst_map) = target_obj else {
                        return Err(JsonMergeError::MalformedSection {
                            path: target_path.to_path_buf(),
                            section: section_key.clone(),
                            expected: "object",
                        });
                    };
                    dst_map
                        .entry(entry_key.clone())
                        .or_insert_with(|| existing_val.clone());
                    self.effective_sources.insert(source_path.clone());
                    if let Some(prev_sub) = previous_entry
                        .and_then(|entry| entry.owned_sub_entries.as_ref())
                        .and_then(|map| map.get(section_key))
                        .and_then(|subs| subs.get(entry_key))
                    {
                        self.effective_sub_entries
                            .entry(section_key.clone())
                            .or_default()
                            .insert(entry_key.clone(), prev_sub.clone());
                    }
                    if *requires_user_only {
                        self.effective_permissions = FilePermissions::UserOnly;
                    }
                }
            }
            SectionCarryover::NestedMapKeys {
                child_key,
                entries,
                requires_user_only,
            } => {
                let Some(existing_map) = existing_root
                    .get(section_key)
                    .and_then(Value::as_object)
                    .and_then(|parent| parent.get(child_key))
                    .and_then(Value::as_object)
                else {
                    return Ok(());
                };
                for (entry_key, source_path) in entries {
                    let Some(existing_val) = existing_map.get(entry_key) else {
                        continue;
                    };
                    let parent_obj = self
                        .resolved_sections
                        .entry(section_key.clone())
                        .or_insert_with(|| Value::Object(Map::new()));
                    let Value::Object(parent_map) = parent_obj else {
                        return Err(JsonMergeError::MalformedSection {
                            path: target_path.to_path_buf(),
                            section: section_key.clone(),
                            expected: "object",
                        });
                    };
                    let child_obj = parent_map
                        .entry(child_key.clone())
                        .or_insert_with(|| Value::Object(Map::new()));
                    let Value::Object(dst_map) = child_obj else {
                        return Err(JsonMergeError::MalformedSection {
                            path: target_path.to_path_buf(),
                            section: format!("{section_key}.{child_key}"),
                            expected: "object",
                        });
                    };
                    dst_map
                        .entry(entry_key.clone())
                        .or_insert_with(|| existing_val.clone());
                    self.effective_sources.insert(source_path.clone());
                    if *requires_user_only {
                        self.effective_permissions = FilePermissions::UserOnly;
                    }
                }
            }
            SectionCarryover::HarnessSubEntries { entries } => {
                let prev_section = previous_entry
                    .and_then(|entry| entry.owned_sub_entries.as_ref())
                    .and_then(|map| map.get(section_key));
                let carried = if let Some(carry_over) = harness.adapter().carry_over_hooks {
                    carry_over(
                        target_path,
                        existing_root,
                        prev_section,
                        entries,
                        &mut self.resolved_sections,
                        &mut self.effective_sub_entries,
                        &mut self.effective_sources,
                    )?
                } else {
                    false
                };
                if carried {
                    self.effective_permissions = FilePermissions::UserOnly;
                }
            }
        }
        Ok(())
    }

    fn reconcile_stale_sections(
        &mut self,
        patch: &PlannedJsonPatch,
        previous_entry: Option<&ManifestEntry>,
        prev_sections: &BTreeMap<String, String>,
        errored_sections: &BTreeSet<String>,
    ) -> Result<(), JsonMergeError> {
        for (old_key, old_hash) in prev_sections {
            if self.resolved_sections.contains_key(old_key) {
                continue;
            }
            if errored_sections.contains(old_key) {
                self.retain_errored_section(patch, previous_entry, old_key, old_hash);
                continue;
            }
            let Some(current_val) = self.root_obj.get(old_key) else {
                continue;
            };
            let current_hash = hash_value(&patch.target_path, current_val)?;
            if current_hash == *old_hash {
                self.remove_stale_section(patch, old_key, current_val.clone());
            } else {
                self.drifted_stale_keys.push(old_key.clone());
                self.owned_sections
                    .insert(old_key.clone(), old_hash.clone());
            }
        }
        Ok(())
    }
}

/// Merges `patch` into `existing_raw` while preserving unrelated keys, carried-over failed sub-entries,
/// and any drifted or errored stale owned keys.
pub fn apply_json_patch(
    existing_raw: Option<&[u8]>,
    patch: &PlannedJsonPatch,
    previous_entry: Option<&ManifestEntry>,
    errored_sections: &BTreeSet<String>,
) -> Result<JsonMergeResult, JsonMergeError> {
    let existing_root = match existing_raw {
        Some(bytes) => parse_json_object(&patch.target_path, bytes)?,
        None => Map::new(),
    };
    let mut state = PatchMergeState::new(existing_root.clone(), patch);
    let prev_sections = previous_entry.and_then(|entry| entry.owned_sections.as_ref());
    let mut skipped_sections = None;
    let mut carryover = None;
    if patch.carryover.protect_unmapped_hooks
        && let Some(hooks) = existing_root.get("hooks")
    {
        let current_hash = hash_value(&patch.target_path, hooks)?;
        let mapped = previous_entry
            .and_then(|entry| entry.owned_sub_entries.as_ref())
            .is_some_and(|sections| sections.contains_key("hooks"));
        if !mapped
            || prev_sections.and_then(|sections| sections.get("hooks")) != Some(&current_hash)
        {
            // A forced rewrite cannot identify which current native hooks to replace.
            // Keep the entire section and let the other settings merge normally.
            state.resolved_sections.remove("hooks");
            state.effective_sub_entries.remove("hooks");
            state.effective_permissions = FilePermissions::UserOnly;
            skipped_sections = Some(
                errored_sections
                    .iter()
                    .cloned()
                    .chain(["hooks".to_owned()])
                    .collect(),
            );
            let mut retained = patch.carryover.clone();
            retained.sections.remove("hooks");
            carryover = Some(retained);
        }
    }
    state.resolve_carryovers(
        &patch.target_path,
        patch.harness,
        &existing_root,
        previous_entry,
        carryover.as_ref().unwrap_or(&patch.carryover),
    )?;

    if let Some(prev_sections) = prev_sections {
        state.reconcile_stale_sections(
            patch,
            previous_entry,
            prev_sections,
            skipped_sections.as_ref().unwrap_or(errored_sections),
        )?;
    }

    for (key, val) in &state.resolved_sections {
        let mut merged_val = val.clone();
        if let Some(siblings) = patch.carryover.preserve_siblings.get(key)
            && let Some(existing_obj) = existing_root.get(key).and_then(Value::as_object)
            && let Some(dst_obj) = merged_val.as_object_mut()
        {
            for sibling in siblings {
                if !dst_obj.contains_key(sibling)
                    && let Some(existing_sibling) = existing_obj.get(sibling)
                {
                    dst_obj.insert(sibling.clone(), existing_sibling.clone());
                }
            }
        }
        state.root_obj.insert(key.clone(), merged_val.clone());
        state
            .owned_sections
            .insert(key.clone(), hash_value(&patch.target_path, &merged_val)?);
        state.hash_projection.insert(key.clone(), merged_val);
    }

    let changed = !state.resolved_sections.is_empty() || state.removed_any_stale;
    let content_hash = hash_value(&patch.target_path, &Value::Object(state.hash_projection))?;
    let bytes = if crate::is_toml_path(&patch.target_path) {
        let existing_str = match existing_raw {
            Some(raw) => std::str::from_utf8(raw).map_err(|err| JsonMergeError::ParseExisting {
                path: patch.target_path.clone(),
                source: serde::de::Error::custom(err),
            })?,
            None => "",
        };
        let mut updates = BTreeMap::new();
        for (key, val) in &state.resolved_sections {
            let unchanged = match existing_root.get(key) {
                Some(prev) => {
                    hash_value(&patch.target_path, prev)? == hash_value(&patch.target_path, val)?
                }
                None => false,
            };
            if !unchanged {
                updates.insert(key.clone(), val.clone());
            }
        }
        crate::apply_toml_updates(existing_str, &state.removed_stale_keys, &updates)
            .map_err(|err| JsonMergeError::Serialize {
                path: patch.target_path.clone(),
                source: serde::de::Error::custom(err),
            })?
            .into_bytes()
    } else {
        serialize_pretty_json(&patch.target_path, &Value::Object(state.root_obj))?
    };

    let owned_sub_entries =
        (!state.effective_sub_entries.is_empty()).then_some(state.effective_sub_entries);
    Ok(JsonMergeResult {
        bytes,
        manifest_entry: ManifestEntry {
            harness: patch.harness.as_str().to_owned(),
            sources: state.effective_sources.into_iter().collect(),
            content_hash,
            owned_sections: (!state.owned_sections.is_empty()).then_some(state.owned_sections),
            owned_sub_entries,
        },
        drifted_stale_keys: state.drifted_stale_keys,
        permissions: state.effective_permissions,
        changed,
    })
}

/// Preserves failed entries from an existing standalone JSON file (`mcp_config.json` or `hooks.json`).
pub fn apply_standalone_json_carryover(
    planned: Option<&PlannedFile>,
    existing_raw: Option<&[u8]>,
    carryover: &StandaloneJsonCarryover,
) -> Result<Option<PlannedFile>, JsonMergeError> {
    let Some(existing_bytes) = existing_raw else {
        return Ok(planned.cloned());
    };
    let existing_root = parse_json_object(&carryover.target_path, existing_bytes)?;
    let existing_container = match &carryover.container_key {
        Some(key) => existing_root.get(key).and_then(Value::as_object),
        None => Some(&existing_root),
    };

    let mut preserved = Vec::new();
    if let Some(container) = existing_container {
        for (entry_key, source_path) in &carryover.failed_entries {
            if let Some(val) = container.get(entry_key) {
                preserved.push((entry_key.clone(), val.clone(), source_path.clone()));
            }
        }
    }
    if preserved.is_empty() {
        return Ok(planned.cloned());
    }

    let mut root_obj = match planned {
        Some(file) => parse_json_object(&carryover.target_path, &file.contents)?,
        None => Map::new(),
    };
    let mut sources: BTreeSet<String> =
        planned.map_or_default(|file| file.sources.iter().cloned().collect());

    let mut target_map = match &carryover.container_key {
        Some(key) => match root_obj.shift_remove(key) {
            Some(Value::Object(map)) => map,
            _ => Map::new(),
        },
        None => std::mem::take(&mut root_obj),
    };

    for (entry_key, val, source_path) in preserved {
        target_map.entry(entry_key).or_insert(val);
        sources.insert(source_path);
    }

    if let Some(key) = &carryover.container_key {
        root_obj.insert(key.clone(), Value::Object(target_map));
    } else {
        root_obj = target_map;
    }

    let contents = serialize_pretty_json(&carryover.target_path, &Value::Object(root_obj))?;
    Ok(Some(PlannedFile {
        target_path: carryover.target_path.clone(),
        harness: carryover.harness,
        sources: sources.into_iter().collect(),
        contents,
        approx_tokens: None,
        permissions: FilePermissions::UserOnly,
    }))
}

/// Removes non-drifted stale owned keys from a shared JSON file without ever deleting the file itself.
pub fn clean_stale_json_sections(
    path: &Path,
    existing_raw: &[u8],
    old_entry: &ManifestEntry,
    errored_sections: &BTreeSet<String>,
) -> Result<StaleJsonCleanResult, JsonMergeError> {
    let mut root_obj = parse_json_object(path, existing_raw)?;
    let mut remaining_sections = BTreeMap::new();
    let mut drifted_keys = Vec::new();
    let mut removed_keys = Vec::new();
    let mut changed = false;

    if let Some(prev_sections) = &old_entry.owned_sections {
        for (old_key, old_hash) in prev_sections {
            if errored_sections.contains(old_key) {
                remaining_sections.insert(old_key.clone(), old_hash.clone());
                continue;
            }
            let Some(current_val) = root_obj.get(old_key) else {
                continue;
            };
            let current_hash = hash_value(path, current_val)?;
            if current_hash == *old_hash {
                root_obj.shift_remove(old_key);
                removed_keys.push(old_key.clone());
                changed = true;
            } else {
                drifted_keys.push(old_key.clone());
                remaining_sections.insert(old_key.clone(), old_hash.clone());
            }
        }
    }

    let updated_bytes = if changed {
        if crate::is_toml_path(path) {
            let existing_str =
                std::str::from_utf8(existing_raw).map_err(|err| JsonMergeError::ParseExisting {
                    path: path.to_path_buf(),
                    source: serde::de::Error::custom(err),
                })?;
            let paths: Vec<[&str; 1]> = removed_keys.iter().map(|key| [key.as_str()]).collect();
            let path_refs: Vec<&[&str]> = paths.iter().map(|p| &p[..]).collect();
            Some(
                crate::remove_toml_keys(existing_str, &path_refs)
                    .map_err(|err| JsonMergeError::Serialize {
                        path: path.to_path_buf(),
                        source: serde::de::Error::custom(err),
                    })?
                    .into_bytes(),
            )
        } else {
            Some(serialize_pretty_json(path, &Value::Object(root_obj))?)
        }
    } else {
        None
    };

    let remaining_entry = if remaining_sections.is_empty() {
        None
    } else {
        let owned_sub_entries = old_entry.owned_sub_entries.as_ref().and_then(|map| {
            let kept: BTreeMap<String, BTreeMap<String, ManifestSubEntry>> = map
                .iter()
                .filter(|(section_key, _)| remaining_sections.contains_key(*section_key))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            (!kept.is_empty()).then_some(kept)
        });
        Some(ManifestEntry {
            harness: old_entry.harness.clone(),
            sources: old_entry.sources.clone(),
            content_hash: old_entry.content_hash.clone(),
            owned_sections: Some(remaining_sections),
            owned_sub_entries,
        })
    };

    Ok(StaleJsonCleanResult {
        updated_bytes,
        remaining_entry,
        drifted_keys,
    })
}

fn parse_json_object(path: &Path, bytes: &[u8]) -> Result<Map<String, Value>, JsonMergeError> {
    if crate::is_toml_path(path) {
        return crate::parse_toml_as_json_object(bytes).map_err(|err| {
            JsonMergeError::ParseExisting {
                path: path.to_path_buf(),
                source: serde::de::Error::custom(err),
            }
        });
    }
    let parsed: Value =
        serde_json::from_slice(bytes).map_err(|source| JsonMergeError::ParseExisting {
            path: path.to_path_buf(),
            source,
        })?;
    match parsed {
        Value::Object(map) => Ok(map),
        _ => Err(JsonMergeError::ExpectedObject {
            path: path.to_path_buf(),
        }),
    }
}

pub(crate) fn hash_value(path: &Path, value: &Value) -> Result<String, JsonMergeError> {
    canonical_json_hash(value).map_err(|source| JsonMergeError::ManifestHash {
        path: path.to_path_buf(),
        source,
    })
}

fn serialize_pretty_json(path: &Path, value: &Value) -> Result<Vec<u8>, JsonMergeError> {
    let mut out = serde_json::to_vec_pretty(value).map_err(|source| JsonMergeError::Serialize {
        path: path.to_path_buf(),
        source,
    })?;
    out.push(b'\n');
    Ok(out)
}
