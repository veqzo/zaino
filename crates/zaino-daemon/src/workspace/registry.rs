use super::{GitHubRemote, WorkspaceRegistry};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use zaino_protocol::WorkspaceDto;

const WORKSPACE_DTO_KEYS: &[&str] = &[
    "id",
    "path",
    "name",
    "branch",
    "created_at_ms",
    "managed_worktree",
];
const REGISTRY_KEYS: &[&str] = &[
    "by_id",
    "by_path",
    "next_seq",
    "created_by_session_id",
    "managed_worktrees",
    "common_dirs",
    "github_remotes",
    "removing_worktrees",
];

#[derive(Deserialize)]
struct WorkspaceRegistryWire {
    by_id: BTreeMap<String, serde_json::Map<String, serde_json::Value>>,
    by_path: BTreeMap<PathBuf, String>,
    next_seq: u64,
    #[serde(default)]
    created_by_session_id: BTreeMap<String, String>,
    #[serde(default)]
    managed_worktrees: BTreeMap<String, PathBuf>,
    #[serde(default)]
    common_dirs: BTreeMap<String, PathBuf>,
    #[serde(default)]
    github_remotes: BTreeMap<String, GitHubRemote>,
    #[serde(default)]
    removing_worktrees: BTreeSet<String>,
    #[serde(flatten)]
    foreign: BTreeMap<String, serde_json::Value>,
}

impl<'de> Deserialize<'de> for WorkspaceRegistry {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = WorkspaceRegistryWire::deserialize(deserializer)?;
        let mut by_id = BTreeMap::new();
        let mut workspace_foreign = BTreeMap::new();
        for (id, mut entry) in wire.by_id {
            let value = serde_json::Value::Object(entry.clone());
            let dto: WorkspaceDto =
                serde_json::from_value(value).map_err(serde::de::Error::custom)?;
            for key in WORKSPACE_DTO_KEYS {
                entry.remove(*key);
            }
            if !entry.is_empty() {
                workspace_foreign.insert(id.clone(), entry);
            }
            by_id.insert(id, dto);
        }
        Ok(Self {
            by_id,
            by_path: wire.by_path,
            next_seq: wire.next_seq,
            created_by_session_id: wire.created_by_session_id,
            managed_worktrees: wire.managed_worktrees,
            common_dirs: wire.common_dirs,
            github_remotes: wire.github_remotes,
            removing_worktrees: wire.removing_worktrees,
            foreign: wire.foreign,
            workspace_foreign,
        })
    }
}

impl Serialize for WorkspaceRegistry {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::{Error as _, SerializeMap as _};

        let mut by_id = serde_json::Map::new();
        for (id, dto) in &self.by_id {
            let serde_json::Value::Object(mut entry) =
                serde_json::to_value(dto).map_err(S::Error::custom)?
            else {
                return Err(S::Error::custom(
                    "Workspace DTO did not serialize to an object",
                ));
            };
            for (key, value) in self.workspace_foreign.get(id).into_iter().flatten() {
                if !WORKSPACE_DTO_KEYS.contains(&key.as_str()) {
                    entry.entry(key.clone()).or_insert_with(|| value.clone());
                }
            }
            by_id.insert(id.clone(), serde_json::Value::Object(entry));
        }

        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("by_id", &serde_json::Value::Object(by_id))?;
        map.serialize_entry("by_path", &self.by_path)?;
        map.serialize_entry("next_seq", &self.next_seq)?;
        if !self.created_by_session_id.is_empty() {
            map.serialize_entry("created_by_session_id", &self.created_by_session_id)?;
        }
        map.serialize_entry("managed_worktrees", &self.managed_worktrees)?;
        map.serialize_entry("common_dirs", &self.common_dirs)?;
        if !self.github_remotes.is_empty() {
            map.serialize_entry("github_remotes", &self.github_remotes)?;
        }
        if !self.removing_worktrees.is_empty() {
            map.serialize_entry("removing_worktrees", &self.removing_worktrees)?;
        }
        for (key, value) in &self.foreign {
            if !REGISTRY_KEYS.contains(&key.as_str()) {
                map.serialize_entry(key, value)?;
            }
        }
        map.end()
    }
}
