//! Partial-key JSON ownership merge and stale owned-section cleanup.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use thiserror::Error;
use zaino_config::{
    ManifestEntry, ManifestError, ManifestHookRef, canonical_json_hash, sha256_hex,
};

use crate::{FilePermissions, Harness, PlannedFile};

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
    /// Preserves failed Claude hook handlers inside `settings.json`'s `hooks` object.
    ClaudeHooks {
        /// Failed hook identifier -> Store-relative source path.
        entries: BTreeMap<String, String>,
    },
}

/// Carryover metadata attached to a [`PlannedJsonPatch`] for partial failure recovery.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PatchCarryover {
    /// Validated Claude hook handler metadata to persist in `state-manifest.json`.
    pub claude_hooks: BTreeMap<String, ManifestHookRef>,
    /// Per-section sub-entry carryover instructions.
    pub sections: BTreeMap<String, SectionCarryover>,
    /// Store-relative source paths for whole top-level keys listed in `errored_sections`.
    pub errored_section_sources: BTreeMap<String, Vec<String>>,
    /// Whether preserving any key in `errored_sections` requires `FilePermissions::UserOnly`.
    pub errored_section_requires_user_only: bool,
}

/// Planned partial update to a shared native JSON file (for example `~/.claude.json`).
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
}

struct PatchMergeState {
    root_obj: Map<String, Value>,
    resolved_sections: BTreeMap<String, Value>,
    owned_sections: BTreeMap<String, String>,
    drifted_stale_keys: Vec<String>,
    hash_projection: Map<String, Value>,
    effective_sources: BTreeSet<String>,
    effective_claude_hooks: BTreeMap<String, ManifestHookRef>,
    effective_permissions: FilePermissions,
    removed_any_stale: bool,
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
            effective_claude_hooks: patch.carryover.claude_hooks.clone(),
            effective_permissions: patch.permissions,
            removed_any_stale: false,
        }
    }

    fn resolve_carryovers(
        &mut self,
        target_path: &Path,
        existing_root: &Map<String, Value>,
        previous_entry: Option<&ManifestEntry>,
        carryover: &PatchCarryover,
    ) -> Result<(), JsonMergeError> {
        for (section_key, spec) in &carryover.sections {
            match spec {
                SectionCarryover::MapKeys {
                    entries,
                    requires_user_only,
                } => {
                    let Some(existing_map) =
                        existing_root.get(section_key).and_then(Value::as_object)
                    else {
                        continue;
                    };
                    for (entry_key, source_path) in entries {
                        let Some(existing_val) = existing_map.get(entry_key) else {
                            continue;
                        };
                        let target_obj = self
                            .resolved_sections
                            .entry(section_key.clone())
                            .or_insert_with(|| Value::Object(Map::new()));
                        if let Value::Object(dst_map) = target_obj {
                            dst_map
                                .entry(entry_key.clone())
                                .or_insert_with(|| existing_val.clone());
                            self.effective_sources.insert(source_path.clone());
                            if *requires_user_only {
                                self.effective_permissions = FilePermissions::UserOnly;
                            }
                        }
                    }
                }
                SectionCarryover::ClaudeHooks { entries } => {
                    let Some(prev_hooks) =
                        previous_entry.and_then(|entry| entry.claude_hooks.as_ref())
                    else {
                        continue;
                    };
                    let Some(existing_hooks_obj) =
                        existing_root.get("hooks").and_then(Value::as_object)
                    else {
                        continue;
                    };
                    for (hook_name, source_path) in entries {
                        let Some(hook_ref) = prev_hooks.get(hook_name) else {
                            continue;
                        };
                        let Some((matcher, handler)) =
                            find_existing_claude_hook(target_path, existing_hooks_obj, hook_ref)?
                        else {
                            continue;
                        };
                        let target_val = self
                            .resolved_sections
                            .entry(section_key.clone())
                            .or_insert_with(|| Value::Object(Map::new()));
                        if let Value::Object(hooks_obj) = target_val {
                            insert_claude_hook(
                                hooks_obj,
                                &hook_ref.event,
                                matcher.as_deref(),
                                handler,
                            );
                            self.effective_claude_hooks
                                .insert(hook_name.clone(), hook_ref.clone());
                            self.effective_sources.insert(source_path.clone());
                            self.effective_permissions = FilePermissions::UserOnly;
                        }
                    }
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
                self.owned_sections
                    .insert(old_key.clone(), old_hash.clone());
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
                if old_key == "hooks"
                    && self.effective_claude_hooks.is_empty()
                    && let Some(prev_hooks) =
                        previous_entry.and_then(|entry| entry.claude_hooks.as_ref())
                {
                    self.effective_claude_hooks
                        .extend(prev_hooks.iter().map(|(k, v)| (k.clone(), v.clone())));
                }
                continue;
            }
            let Some(current_val) = self.root_obj.get(old_key) else {
                continue;
            };
            let current_hash = hash_value(&patch.target_path, current_val)?;
            if current_hash == *old_hash {
                self.root_obj.shift_remove(old_key);
                self.removed_any_stale = true;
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

    state.resolve_carryovers(
        &patch.target_path,
        &existing_root,
        previous_entry,
        &patch.carryover,
    )?;

    if let Some(prev_sections) = previous_entry.and_then(|entry| entry.owned_sections.as_ref()) {
        state.reconcile_stale_sections(patch, previous_entry, prev_sections, errored_sections)?;
    }

    for (key, val) in &state.resolved_sections {
        state.root_obj.insert(key.clone(), val.clone());
        state
            .owned_sections
            .insert(key.clone(), hash_value(&patch.target_path, val)?);
        state.hash_projection.insert(key.clone(), val.clone());
    }

    let changed = !state.resolved_sections.is_empty() || state.removed_any_stale;
    let content_hash = hash_value(&patch.target_path, &Value::Object(state.hash_projection))?;
    let bytes = serialize_pretty_json(&patch.target_path, &Value::Object(state.root_obj))?;

    Ok(JsonMergeResult {
        bytes,
        manifest_entry: ManifestEntry {
            harness: patch.harness.as_str().to_owned(),
            sources: state.effective_sources.into_iter().collect(),
            content_hash,
            owned_sections: (!state.owned_sections.is_empty()).then_some(state.owned_sections),
            claude_hooks: (!state.effective_claude_hooks.is_empty())
                .then_some(state.effective_claude_hooks),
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

fn find_existing_claude_hook(
    path: &Path,
    existing_hooks: &Map<String, Value>,
    hook_ref: &ManifestHookRef,
) -> Result<Option<(Option<String>, Value)>, JsonMergeError> {
    let Some(groups) = existing_hooks
        .get(&hook_ref.event)
        .and_then(Value::as_array)
    else {
        return Ok(None);
    };
    for group in groups {
        let Some(group_obj) = group.as_object() else {
            continue;
        };
        let matcher = group_obj
            .get("matcher")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let matcher_hash = matcher.as_deref().map(|m| sha256_hex(m.as_bytes()));
        if matcher_hash != hook_ref.matcher_hash {
            continue;
        }
        let Some(handlers) = group_obj.get("hooks").and_then(Value::as_array) else {
            continue;
        };
        for handler in handlers {
            if hash_value(path, handler)? == hook_ref.handler_hash {
                return Ok(Some((matcher, handler.clone())));
            }
        }
    }
    Ok(None)
}

fn insert_claude_hook(
    hooks_obj: &mut Map<String, Value>,
    event: &str,
    matcher: Option<&str>,
    handler: Value,
) {
    let groups_val = hooks_obj
        .entry(event.to_owned())
        .or_insert_with(|| Value::Array(Vec::new()));
    let Value::Array(groups) = groups_val else {
        return;
    };
    for group in groups.iter_mut() {
        let Some(group_obj) = group.as_object_mut() else {
            continue;
        };
        let existing_matcher = group_obj.get("matcher").and_then(Value::as_str);
        if existing_matcher == matcher
            && let Some(Value::Array(handlers)) = group_obj.get_mut("hooks")
        {
            handlers.push(handler);
            return;
        }
    }
    let mut new_group = Map::new();
    if let Some(m) = matcher {
        new_group.insert("matcher".to_owned(), Value::String(m.to_owned()));
    }
    new_group.insert("hooks".to_owned(), Value::Array(vec![handler]));
    groups.push(Value::Object(new_group));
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
                changed = true;
            } else {
                drifted_keys.push(old_key.clone());
                remaining_sections.insert(old_key.clone(), old_hash.clone());
            }
        }
    }

    let updated_bytes = if changed {
        Some(serialize_pretty_json(path, &Value::Object(root_obj))?)
    } else {
        None
    };

    let remaining_entry = if remaining_sections.is_empty() {
        None
    } else {
        let claude_hooks = if remaining_sections.contains_key("hooks") {
            old_entry.claude_hooks.clone()
        } else {
            None
        };
        Some(ManifestEntry {
            harness: old_entry.harness.clone(),
            sources: old_entry.sources.clone(),
            content_hash: old_entry.content_hash.clone(),
            owned_sections: Some(remaining_sections),
            claude_hooks,
        })
    };

    Ok(StaleJsonCleanResult {
        updated_bytes,
        remaining_entry,
        drifted_keys,
    })
}

fn parse_json_object(path: &Path, bytes: &[u8]) -> Result<Map<String, Value>, JsonMergeError> {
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

fn hash_value(path: &Path, value: &Value) -> Result<String, JsonMergeError> {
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
