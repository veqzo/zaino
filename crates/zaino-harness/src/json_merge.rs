//! Partial-key JSON ownership merge and stale owned-section cleanup.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use thiserror::Error;
use zaino_config::{ManifestEntry, ManifestError, canonical_json_hash};

use crate::{FilePermissions, Harness};

/// Planned partial update to a shared native JSON file (for example `~/.claude.json`).
#[derive(Debug, Clone, PartialEq, Eq)]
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
}

/// Output produced by merging a [`PlannedJsonPatch`] against an optional existing JSON file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonMergeResult {
    /// Serialized pretty JSON bytes (with trailing newline) ready to write.
    pub bytes: Vec<u8>,
    /// Updated manifest entry tracking only the owned top-level keys and section hashes.
    pub manifest_entry: ManifestEntry,
    /// Previously owned stale keys retained on disk because their local JSON values drifted.
    pub drifted_stale_keys: Vec<String>,
}

/// Output produced when all Zaino sources for a shared JSON file are removed or inactive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaleJsonCleanResult {
    /// Rewritten file bytes if one or more non-drifted owned keys were removed.
    pub updated_bytes: Option<Vec<u8>>,
    /// Retained manifest entry if drifted or errored owned keys remain on disk.
    pub remaining_entry: Option<ManifestEntry>,
    /// Previously owned keys kept on disk because their local JSON values drifted.
    pub drifted_keys: Vec<String>,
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

/// Merges `patch` into `existing_raw` while preserving all unrelated keys and any drifted stale owned keys.
pub fn apply_json_patch(
    existing_raw: Option<&[u8]>,
    patch: &PlannedJsonPatch,
    previous_entry: Option<&ManifestEntry>,
    errored_sections: &BTreeSet<String>,
) -> Result<JsonMergeResult, JsonMergeError> {
    let mut root_obj = match existing_raw {
        Some(bytes) => parse_json_object(&patch.target_path, bytes)?,
        None => Map::new(),
    };

    let mut owned_sections = BTreeMap::new();
    let mut drifted_stale_keys = Vec::new();
    let mut hash_projection = Map::new();

    if let Some(prev_sections) = previous_entry.and_then(|entry| entry.owned_sections.as_ref()) {
        for (old_key, old_hash) in prev_sections {
            if patch.sections.contains_key(old_key) {
                continue;
            }
            if errored_sections.contains(old_key) {
                owned_sections.insert(old_key.clone(), old_hash.clone());
                if let Some(existing_val) = root_obj.get(old_key) {
                    hash_projection.insert(old_key.clone(), existing_val.clone());
                }
                continue;
            }
            let Some(current_val) = root_obj.get(old_key) else {
                continue;
            };
            let current_hash = hash_value(&patch.target_path, current_val)?;
            if current_hash == *old_hash {
                root_obj.remove(old_key);
            } else {
                drifted_stale_keys.push(old_key.clone());
                owned_sections.insert(old_key.clone(), old_hash.clone());
            }
        }
    }

    for (key, val) in &patch.sections {
        root_obj.insert(key.clone(), val.clone());
        owned_sections.insert(key.clone(), hash_value(&patch.target_path, val)?);
        hash_projection.insert(key.clone(), val.clone());
    }

    let content_hash = hash_value(&patch.target_path, &Value::Object(hash_projection))?;
    let bytes = serialize_pretty_json(&patch.target_path, &Value::Object(root_obj))?;

    Ok(JsonMergeResult {
        bytes,
        manifest_entry: ManifestEntry {
            harness: patch.harness.as_str().to_owned(),
            sources: patch.sources.clone(),
            content_hash,
            owned_sections: Some(owned_sections),
        },
        drifted_stale_keys,
    })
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
                root_obj.remove(old_key);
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
        Some(ManifestEntry {
            harness: old_entry.harness.clone(),
            sources: old_entry.sources.clone(),
            content_hash: old_entry.content_hash.clone(),
            owned_sections: Some(remaining_sections),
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
