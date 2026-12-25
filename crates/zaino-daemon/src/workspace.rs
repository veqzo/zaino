//! Workspace registration and git repository validation for Zaino Daemon.

pub(crate) mod diff;
mod remote;
pub(crate) mod script;
mod worktree;

pub(crate) use remote::{GitHubRemote, is_github_host, is_valid_component as is_github_component};

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use zaino_harness::FilePermissions;
use zaino_protocol::WorkspaceDto;

use crate::generate::atomic_write::write_bytes_atomic_nofollow;
use crate::git::{GitError, WorkspaceGitAccess, run_workspace_git_raw};
use crate::paths::{display_path, paths_lexically_equal};
use crate::programs::ProgramTable;

const WORKSPACE_GIT_TIMEOUT: Duration = Duration::from_secs(10);

/// Registration pins the canonical root. Reject a replacement symlink before
/// installing a watch or resolving references for an existing Session.
pub(crate) fn reference_root(path: &str) -> std::io::Result<PathBuf> {
    let root = dunce::canonicalize(path)?;
    if root != Path::new(path) {
        return Err(std::io::Error::other("Workspace root changed"));
    }
    Ok(root)
}

/// Returns `true` if a path component names `.git` or a Windows lexical alias
/// (case-insensitive `.git` after trimming trailing spaces/dots, or 8.3 `GIT~<digit>`).
pub(crate) fn is_git_component(part: &str) -> bool {
    let trimmed = part.trim_end_matches([' ', '.']);
    if trimmed.eq_ignore_ascii_case(".git") {
        return true;
    }
    let Some(suffix) = trimmed
        .get(..4)
        .filter(|prefix| prefix.eq_ignore_ascii_case("GIT~"))
        .and_then(|_| trimmed.get(4..))
    else {
        return false;
    };
    !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit())
}

/// Check each component without following links. Git can still list tracked
/// children of a directory replaced by a symlink after checkout.
pub(crate) fn resolve_reference(
    root: &Path,
    relative: &str,
) -> std::io::Result<Option<(PathBuf, fs::FileType)>> {
    let mut path = root.to_owned();
    let mut kind = None;
    for component in Path::new(relative).components() {
        let std::path::Component::Normal(name) = component else {
            return Ok(None);
        };
        if name.to_str().is_some_and(is_git_component) {
            return Ok(None);
        }
        path.push(name);
        let ty = path.symlink_metadata()?.file_type();
        if !ty.is_file() && !ty.is_dir() {
            return Ok(None);
        }
        kind = Some(ty);
    }
    let resolved = dunce::canonicalize(path)?;
    let Ok(rel) = resolved.strip_prefix(root) else {
        return Ok(None);
    };
    if rel.components().any(|component| {
        matches!(
            component,
            std::path::Component::Normal(name)
                if name.to_str().is_some_and(is_git_component)
        )
    }) {
        return Ok(None);
    }
    Ok(kind.map(|ty| (resolved, ty)))
}

/// Errors produced when adding or looking up a Workspace.
#[derive(Debug, Error)]
pub enum WorkspaceError {
    /// Target path does not exist or is not a directory.
    #[error("workspace path `{path}` is not an existing directory")]
    NotDirectory {
        /// Rejected filesystem path.
        path: String,
    },
    /// Failed to canonicalize the target directory.
    #[error("failed to canonicalize workspace path `{path}`: {source}")]
    Canonicalize {
        /// Raw filesystem path.
        path: String,
        /// Underlying OS error.
        #[source]
        source: std::io::Error,
    },
    /// Target directory is not a git repository or worktree.
    #[error("workspace path `{path}` is not a git repository: {reason}")]
    NotGitRepository {
        /// Canonicalized directory path.
        path: String,
        /// Reason reported by git.
        reason: String,
    },
    /// The registered path now resolves to a different repository.
    #[error("The Git common directory for this Workspace has changed since registration.")]
    CommonDirChanged,
    /// Adding a linked worktree requires confirming its resolved Git common directory.
    #[error("{}", .0.reason)]
    ConfirmCommonDir(Box<ConfirmCommonDirError>),
    /// Linked worktree resolved to a non-UTF-8 common directory that cannot be confirmed over JSON-RPC.
    #[error("The repository's Git common directory path is not valid UTF-8.")]
    NonUtf8CommonDir,
    /// Failed to execute `git` while inspecting the workspace directory.
    #[error("failed to inspect git repository at `{path}`: {source}")]
    Git {
        /// Canonicalized directory path.
        path: String,
        /// Underlying git error.
        #[source]
        source: GitError,
    },
    /// Workspace identifier was not found.
    #[error("workspace `{id}` not found")]
    NotFound {
        /// Requested workspace ID.
        id: String,
    },
    /// The registered folder was renamed, moved or deleted.
    #[error("Folder not found: {path}")]
    FolderNotFound {
        /// Registered path.
        path: String,
    },
    /// Another directory or repository is now at the registered path.
    #[error("The folder `{path}` is not the registered Git repository: {reason}")]
    NotRegisteredRepository {
        /// Registered path.
        path: String,
        /// What the check of the pinned Git directory reported.
        reason: String,
    },
    /// Internal state lock was poisoned.
    #[error("workspace registry lock poisoned")]
    LockPoisoned,
    /// Failed to read or write persisted Workspace registry.
    #[error("failed to persist workspace registry `{path}`: {source}")]
    Persist {
        /// Registry file path.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Failed to read or parse the persisted Workspace registry at startup.
    #[error(
        "failed to load workspace registry `{path}`: {source}. Repair or restore this file, then start the Daemon again."
    )]
    Load {
        /// Registry file path.
        path: PathBuf,
        /// Underlying read or parse error.
        #[source]
        source: std::io::Error,
    },
}

/// Details for [`WorkspaceError::ConfirmCommonDir`].
#[derive(Debug)]
pub struct ConfirmCommonDirError {
    /// Canonical `--git-common-dir` resolved for the linked worktree.
    pub(crate) common_dir: String,
    /// Canonical `--git-dir` resolved for the linked worktree.
    pub(crate) git_dir: String,
    /// Canonicalized directory path.
    pub(crate) path: String,
    /// Human-readable reason confirmation is required.
    pub(crate) reason: String,
    /// Registered Workspace whose pinned common directory matches, if any.
    pub(crate) matches_workspace: Option<zaino_protocol::MatchingWorkspaceRef>,
}

/// Manages registered Workspaces for the Daemon.
#[derive(Debug, Default)]
pub(crate) struct WorkspaceManager {
    inner: Mutex<WorkspaceRegistry>,
    persist_path: Option<PathBuf>,
    pub(crate) lifecycle: Arc<tokio::sync::RwLock<()>>,
    pub(crate) diff_cache: diff::Cache,
    /// Signals each change of the Workspace list.
    changes: tokio::sync::watch::Sender<()>,
    /// IDs of the Workspaces whose folder is gone. Not persisted: the next
    /// check finds them again.
    missing: Mutex<BTreeSet<String>>,
}

/// A registered checkout, for the watch on its `HEAD`.
pub(crate) struct Checkout {
    pub(crate) id: String,
    path: PathBuf,
    /// The Git common directory that registration pinned.
    pin: Option<PathBuf>,
    /// The result of the last folder check.
    pub(crate) missing: bool,
}

/// What a folder check reads without Git. An equal stamp means that the same
/// folder and `.git` entry are still at the path.
#[derive(PartialEq, Eq)]
pub(crate) struct Stamp {
    folder: Option<FileIdentity>,
    git: Option<FileIdentity>,
    git_file: Option<Vec<u8>>,
    common_dir_file: bool,
    pin: bool,
}

#[derive(PartialEq, Eq)]
struct FileIdentity {
    created: Option<SystemTime>,
    #[cfg(unix)]
    inode: (u64, u64),
}

fn file_identity(path: &Path) -> Option<FileIdentity> {
    let metadata = fs::symlink_metadata(path).ok()?;
    Some(FileIdentity {
        created: metadata.created().ok(),
        #[cfg(unix)]
        inode: {
            use std::os::unix::fs::MetadataExt as _;
            (metadata.dev(), metadata.ino())
        },
    })
}

impl Checkout {
    /// Reads the stamp. It keeps no file open.
    pub(crate) fn stamp(&self) -> Stamp {
        let git = self.path.join(".git");
        Stamp {
            folder: file_identity(&self.path),
            git: file_identity(&git),
            git_file: git.is_file().then(|| fs::read(&git).ok()).flatten(),
            common_dir_file: git.join("commondir").exists(),
            pin: self.pin.as_ref().is_some_and(|pin| pin.is_dir()),
        }
    }

    /// Checks that the registered repository is still at the path. A legacy
    /// Workspace without a pin only needs its folder.
    pub(crate) fn check_folder(&self, programs: &ProgramTable) -> Result<(), WorkspaceError> {
        let path = || display_path(&self.path);
        if !self.path.is_dir() {
            return Err(WorkspaceError::FolderNotFound { path: path() });
        }
        let Some(pin) = &self.pin else {
            return Ok(());
        };
        let reason = match worktree::verify_and_resolve_common_dir(programs, &self.path) {
            Ok(verified) if *pin == verified.common_dir => return Ok(()),
            Ok(_) => WorkspaceError::CommonDirChanged.to_string(),
            Err(err) => err.to_string(),
        };
        Err(WorkspaceError::NotRegisteredRepository {
            path: path(),
            reason,
        })
    }

    /// The Git directory that holds `HEAD`, while the checkout is still the registered one.
    pub(crate) fn git_dir(&self, programs: &ProgramTable) -> Option<PathBuf> {
        let verified = worktree::verify_and_resolve_common_dir(programs, &self.path).ok()?;
        if self
            .pin
            .as_ref()
            .is_some_and(|pin| *pin != verified.common_dir)
        {
            return None;
        }
        dunce::canonicalize(verified.git_dir).ok()
    }

    /// The branch that `HEAD` names, or `None` when it is detached. It starts Git
    /// only for an unusual `HEAD`.
    pub(crate) fn branch(
        &self,
        programs: &ProgramTable,
        git_dir: &Path,
    ) -> std::io::Result<Option<String>> {
        let head = git_dir.join("HEAD");
        let is_link = fs::symlink_metadata(&head)?.is_symlink();
        let content = fs::read_to_string(head)?;
        Ok(match content.trim().strip_prefix("ref: ") {
            None if !is_link => None,
            // A reftable repository keeps the name elsewhere.
            Some(target) => match target.strip_prefix("refs/heads/") {
                Some(name) if name != ".invalid" => Some(name.to_owned()),
                _ => read_current_branch(programs, &self.path),
            },
            None => read_current_branch(programs, &self.path),
        })
    }
}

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
    "managed_worktrees",
    "common_dirs",
    "github_remotes",
    "removing_worktrees",
];

#[derive(Debug, Clone, Default)]
struct WorkspaceRegistry {
    by_id: BTreeMap<String, WorkspaceDto>,
    by_path: BTreeMap<PathBuf, String>,
    next_seq: u64,
    managed_worktrees: BTreeMap<String, PathBuf>,
    /// Canonical `--git-common-dir` recorded when each Workspace was registered.
    /// Legacy entries without a pin are refused for cross-Workspace MCP scoping
    /// and worktree creation rather than lazily pinned from a possibly tampered checkout.
    common_dirs: BTreeMap<String, PathBuf>,
    /// GitHub host and repository read from each Workspace's Git remote at registration.
    github_remotes: BTreeMap<String, GitHubRemote>,
    /// Managed Workspaces whose archive passed every check and started to remove
    /// the checkout. A later archive can then finish it.
    removing_worktrees: BTreeSet<String>,
    /// Unknown top-level fields from `workspaces.json`, preserved across rewrites.
    foreign: BTreeMap<String, serde_json::Value>,
    /// Unknown fields inside Workspace entries, keyed by Workspace ID.
    workspace_foreign: BTreeMap<String, serde_json::Map<String, serde_json::Value>>,
}

#[derive(Deserialize)]
struct WorkspaceRegistryWire {
    by_id: BTreeMap<String, serde_json::Map<String, serde_json::Value>>,
    by_path: BTreeMap<PathBuf, String>,
    next_seq: u64,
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
            if let Some(foreign) = self.workspace_foreign.get(id) {
                for (key, value) in foreign {
                    if !WORKSPACE_DTO_KEYS.contains(&key.as_str()) {
                        entry.entry(key.clone()).or_insert_with(|| value.clone());
                    }
                }
            }
            by_id.insert(id.clone(), serde_json::Value::Object(entry));
        }

        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("by_id", &serde_json::Value::Object(by_id))?;
        map.serialize_entry("by_path", &self.by_path)?;
        map.serialize_entry("next_seq", &self.next_seq)?;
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

impl WorkspaceRegistry {
    fn pin(&self, id: &str) -> Option<&PathBuf> {
        self.common_dirs
            .get(id)
            .or_else(|| self.managed_worktrees.get(id))
    }

    fn with_managed_flag(&self, mut dto: WorkspaceDto) -> WorkspaceDto {
        dto.managed_worktree = self.managed_worktrees.contains_key(&dto.id);
        dto
    }
}

impl WorkspaceManager {
    /// Creates an in-memory Workspace registry.
    #[expect(dead_code, reason = "used by unit tests without disk persistence")]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Loads the persisted Workspace registry from `<data_dir>/workspaces.json`, or creates an empty one.
    pub(crate) fn load_or_new(data_dir: &Path) -> Result<Self, WorkspaceError> {
        let persist_path = data_dir.join("workspaces.json");
        let registry = if persist_path.is_file() {
            let raw = fs::read_to_string(&persist_path).map_err(|source| WorkspaceError::Load {
                path: persist_path.clone(),
                source,
            })?;
            serde_json::from_str::<WorkspaceRegistry>(&raw).map_err(|err| WorkspaceError::Load {
                path: persist_path.clone(),
                source: std::io::Error::new(std::io::ErrorKind::InvalidData, err),
            })?
        } else {
            WorkspaceRegistry::default()
        };
        Ok(Self {
            inner: Mutex::new(registry),
            persist_path: Some(persist_path),
            ..Self::default()
        })
    }

    /// Validates that `raw_path` is an existing git repository and registers it.
    pub(crate) fn add(
        &self,
        programs: &ProgramTable,
        raw_path: &str,
        confirmed_common_dir: Option<&str>,
    ) -> Result<WorkspaceDto, WorkspaceError> {
        let trimmed = raw_path.trim();
        let path = Path::new(trimmed);
        if !path.is_dir() {
            return Err(WorkspaceError::NotDirectory {
                path: raw_path.to_owned(),
            });
        }

        let canonical =
            dunce::canonicalize(path).map_err(|source| WorkspaceError::Canonicalize {
                path: raw_path.to_owned(),
                source,
            })?;
        let canonical_str = canonical.display().to_string();

        let git_check = run_workspace_git_raw(
            programs,
            Some(&canonical),
            ["rev-parse", "--is-inside-work-tree"],
            WORKSPACE_GIT_TIMEOUT,
            WorkspaceGitAccess::ReadOnly,
        )
        .map_err(|source| WorkspaceError::Git {
            path: canonical_str.clone(),
            source,
        })?;

        if !git_check.status.success() || git_check.stdout_lossy().trim() != "true" {
            let reason = git_check.stderr_lossy().trim().to_owned();
            let reason = if reason.is_empty() {
                "git rev-parse did not report a work tree".to_owned()
            } else {
                reason
            };
            return Err(WorkspaceError::NotGitRepository {
                path: canonical_str,
                reason,
            });
        }

        let verified =
            worktree::verify_and_resolve_common_dir(programs, &canonical).map_err(|err| {
                WorkspaceError::NotGitRepository {
                    path: canonical_str.clone(),
                    reason: err.to_string(),
                }
            })?;

        let branch = read_current_branch(programs, &canonical);
        let github_remote = remote::read_github_remote(programs, &canonical);
        let name = canonical
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| canonical_str.clone());

        let mut guard = self
            .inner
            .lock()
            .map_err(|_| WorkspaceError::LockPoisoned)?;

        if let Some(existing_id) = workspace_id_for_path(&guard, &canonical)
            && let Some(existing) = guard.by_id.get(&existing_id).cloned()
        {
            let mut updated = guard.clone();
            let mut changed = false;
            if let Some(pin) = guard.pin(&existing_id) {
                if pin != &verified.common_dir {
                    return Err(WorkspaceError::CommonDirChanged);
                }
            } else {
                ensure_linked_worktree_confirmed(
                    &guard,
                    &verified,
                    &canonical_str,
                    confirmed_common_dir,
                )?;
                updated
                    .common_dirs
                    .insert(existing_id.clone(), verified.common_dir);
                changed = true;
            }
            if let Some(remote) = github_remote
                && !guard.github_remotes.contains_key(&existing_id)
            {
                updated.github_remotes.insert(existing_id, remote);
                changed = true;
            }
            if changed {
                self.persist(&updated)?;
                *guard = updated;
            }
            return Ok(self.shown(&guard, existing));
        }

        ensure_linked_worktree_confirmed(&guard, &verified, &canonical_str, confirmed_common_dir)?;

        let mut updated = guard.clone();
        updated.next_seq += 1;
        let id = format!("ws-{}", updated.next_seq);
        let dto = WorkspaceDto {
            id: id.clone(),
            path: canonical_str,
            name,
            branch,
            created_at_ms: now_epoch_ms(),
            managed_worktree: false,
            missing: false,
        };
        updated.by_path.insert(canonical, id.clone());
        updated.common_dirs.insert(id.clone(), verified.common_dir);
        if let Some(remote) = github_remote {
            updated.github_remotes.insert(id.clone(), remote);
        }
        updated.by_id.insert(id, dto.clone());
        self.persist(&updated)?;
        *guard = updated;
        Ok(display_workspace(dto))
    }

    fn persist(&self, registry: &WorkspaceRegistry) -> Result<(), WorkspaceError> {
        if let Some(path) = &self.persist_path {
            let error = |source| WorkspaceError::Persist {
                path: path.clone(),
                source,
            };
            let bytes = serde_json::to_vec_pretty(registry)
                .map_err(|err| error(std::io::Error::other(err)))?;
            write_bytes_atomic_nofollow(path, &bytes, FilePermissions::UserOnly).map_err(error)?;
        }
        self.changes.send_replace(());
        Ok(())
    }

    /// Wakes after each change of the registry, and once right away.
    pub(crate) fn subscribe_changes(&self) -> tokio::sync::watch::Receiver<()> {
        let mut changes = self.changes.subscribe();
        changes.mark_changed();
        changes
    }

    pub(crate) fn checkouts(&self) -> Result<Vec<Checkout>, WorkspaceError> {
        let guard = self
            .inner
            .lock()
            .map_err(|_| WorkspaceError::LockPoisoned)?;
        Ok(guard
            .by_id
            .values()
            .map(|ws| Checkout {
                id: ws.id.clone(),
                path: PathBuf::from(&ws.path),
                pin: guard.pin(&ws.id).cloned(),
                missing: self.is_missing(&ws.id),
            })
            .collect())
    }

    fn missing(&self) -> std::sync::MutexGuard<'_, BTreeSet<String>> {
        self.missing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn is_missing(&self, id: &str) -> bool {
        self.missing().contains(id)
    }

    /// Records the result of a folder check and announces a new one.
    pub(crate) fn set_missing(&self, id: &str, missing: bool) {
        let changed = if missing {
            self.missing().insert(id.to_owned())
        } else {
            self.missing().remove(id)
        };
        if changed {
            self.changes.send_replace(());
        }
    }

    /// Checks the folder of a Workspace before work starts in it. An unknown ID
    /// passes: the lookup of the caller reports it.
    pub(crate) fn check_folder(
        &self,
        programs: &ProgramTable,
        id: &str,
    ) -> Result<(), WorkspaceError> {
        let Some(checkout) = self.checkouts()?.into_iter().find(|c| c.id == id) else {
            return Ok(());
        };
        let result = checkout.check_folder(programs);
        self.set_missing(id, result.is_err());
        result
    }

    /// The Workspace as a Client sees it.
    fn shown(&self, registry: &WorkspaceRegistry, mut dto: WorkspaceDto) -> WorkspaceDto {
        dto.missing = self.is_missing(&dto.id);
        display_workspace(registry.with_managed_flag(dto))
    }

    /// Records the branch of a Workspace after it changed outside the Daemon.
    pub(crate) fn set_branch(
        &self,
        id: &str,
        branch: Option<String>,
    ) -> Result<(), WorkspaceError> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| WorkspaceError::LockPoisoned)?;
        if guard.by_id.get(id).is_none_or(|ws| ws.branch == branch) {
            return Ok(());
        }
        let mut updated = guard.clone();
        if let Some(workspace) = updated.by_id.get_mut(id) {
            workspace.branch = branch;
        }
        self.persist(&updated)?;
        *guard = updated;
        Ok(())
    }

    /// Lists all registered Workspaces ordered by creation ID.
    pub(crate) fn list(&self) -> Result<Vec<WorkspaceDto>, WorkspaceError> {
        let guard = self
            .inner
            .lock()
            .map_err(|_| WorkspaceError::LockPoisoned)?;
        Ok(guard
            .by_id
            .values()
            .cloned()
            .map(|dto| self.shown(&guard, dto))
            .collect())
    }

    /// Looks up a registered Workspace by ID.
    pub(crate) fn get(&self, id: &str) -> Result<WorkspaceDto, WorkspaceError> {
        let guard = self
            .inner
            .lock()
            .map_err(|_| WorkspaceError::LockPoisoned)?;
        guard
            .by_id
            .get(id)
            .cloned()
            .map(|dto| self.shown(&guard, dto))
            .ok_or_else(|| WorkspaceError::NotFound { id: id.to_owned() })
    }

    /// Returns the GitHub remote recorded when the Workspace was registered.
    pub(crate) fn github_remote(&self, id: &str) -> Result<Option<GitHubRemote>, WorkspaceError> {
        let guard = self
            .inner
            .lock()
            .map_err(|_| WorkspaceError::LockPoisoned)?;
        Ok(guard.github_remotes.get(id).cloned())
    }
}

fn ensure_linked_worktree_confirmed(
    registry: &WorkspaceRegistry,
    verified: &worktree::VerifiedGitCheckout,
    canonical_str: &str,
    confirmed_common_dir: Option<&str>,
) -> Result<(), WorkspaceError> {
    if !verified.is_linked_worktree {
        return Ok(());
    }
    let common_str = verified
        .common_dir
        .to_str()
        .ok_or(WorkspaceError::NonUtf8CommonDir)?;
    if confirmed_common_dir == Some(common_str) {
        return Ok(());
    }
    let matches_workspace = matching_workspace_ref(registry, &verified.common_dir);
    Err(WorkspaceError::ConfirmCommonDir(Box::new(ConfirmCommonDirError {
        common_dir: common_str.to_owned(),
        git_dir: verified.git_dir.display().to_string(),
        path: canonical_str.to_owned(),
        reason: "This checkout is a linked worktree of another repository. Confirm its Git common directory to add it.".to_owned(),
        matches_workspace,
    })))
}

fn matching_workspace_ref(
    registry: &WorkspaceRegistry,
    common_dir: &Path,
) -> Option<zaino_protocol::MatchingWorkspaceRef> {
    let ws = registry
        .by_id
        .values()
        .filter(|ws| registry.pin(&ws.id).is_some_and(|pin| pin == common_dir))
        .min_by_key(|ws| {
            // IDs encode registration order, but ws-10 sorts before ws-2 as text.
            let sequence = ws
                .id
                .strip_prefix("ws-")
                .and_then(|n| n.parse::<u64>().ok());
            (
                registry.managed_worktrees.contains_key(&ws.id),
                sequence.unwrap_or(u64::MAX),
            )
        })?;
    Some(zaino_protocol::MatchingWorkspaceRef {
        id: ws.id.clone(),
        path: display_path(Path::new(&ws.path)),
    })
}

/// Returns a copy of `workspace` whose path uses the shortened display form when valid.
fn display_workspace(mut workspace: WorkspaceDto) -> WorkspaceDto {
    workspace.path = display_path(Path::new(&workspace.path));
    workspace
}

fn workspace_id_for_path(registry: &WorkspaceRegistry, path: &Path) -> Option<String> {
    registry.by_path.get(path).cloned().or_else(|| {
        registry
            .by_path
            .iter()
            .find_map(|(stored, id)| paths_lexically_equal(stored, path).then(|| id.clone()))
    })
}

fn read_current_branch(programs: &ProgramTable, repo_dir: &Path) -> Option<String> {
    if let Ok(output) = run_workspace_git_raw(
        programs,
        Some(repo_dir),
        ["rev-parse", "--abbrev-ref", "HEAD"],
        WORKSPACE_GIT_TIMEOUT,
        WorkspaceGitAccess::ReadOnly,
    ) && output.status.success()
    {
        let branch = output.stdout_lossy().trim().to_owned();
        if !branch.is_empty() && branch != "HEAD" {
            return Some(branch);
        }
    }

    let output = run_workspace_git_raw(
        programs,
        Some(repo_dir),
        ["symbolic-ref", "--short", "HEAD"],
        WORKSPACE_GIT_TIMEOUT,
        WorkspaceGitAccess::ReadOnly,
    )
    .ok()?;
    if !output.status.success() {
        return None;
    }
    let branch = output.stdout_lossy().trim().to_owned();
    (!branch.is_empty()).then_some(branch)
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_workspace_shortens_only_the_visible_path() {
        let dto = WorkspaceDto {
            id: "ws-1".to_owned(),
            path: r"\\?\C:\Users\ana\repo".to_owned(),
            name: "repo".to_owned(),
            branch: Some("main".to_owned()),
            created_at_ms: 0,
            managed_worktree: false,
            missing: false,
        };
        let shown = display_workspace(dto.clone());
        assert_eq!(shown.path, r"C:\Users\ana\repo");
        assert_eq!(dto.path, r"\\?\C:\Users\ana\repo");
    }

    #[cfg(windows)]
    #[test]
    fn finds_a_workspace_stored_with_the_verbatim_prefix() {
        let stored = PathBuf::from(r"\\?\C:\Users\ana\repo");
        let mut registry = WorkspaceRegistry::default();
        registry.by_path.insert(stored.clone(), "ws-1".to_owned());
        registry.by_id.insert(
            "ws-1".to_owned(),
            WorkspaceDto {
                id: "ws-1".to_owned(),
                path: stored.to_string_lossy().into_owned(),
                name: "repo".to_owned(),
                branch: None,
                created_at_ms: 0,
                managed_worktree: false,
                missing: false,
            },
        );
        assert_eq!(
            workspace_id_for_path(&registry, Path::new(r"C:\Users\ana\repo")).as_deref(),
            Some("ws-1")
        );
        assert_eq!(
            registry.by_id["ws-1"].path,
            stored.to_string_lossy().into_owned()
        );
    }

    #[test]
    fn resolve_reference_rejects_git_lexical_bypasses() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;

        for bypass in [".git ", ".git.", ".GIT..", "GIT~1", "git~2"] {
            // Win32 strips trailing spaces/dots when creating directories, so
            // only create on-disk fixtures when the OS preserves the name.
            if cfg!(unix) || !bypass.ends_with([' ', '.']) {
                let sub = root.join(bypass);
                fs::create_dir_all(&sub)?;
                fs::write(sub.join("config"), b"secret")?;
            }
            let rel = format!("{bypass}/config");
            assert!(
                resolve_reference(&root, &rel)?.is_none(),
                "expected `{rel}` to be rejected"
            );
        }

        // Nearest safe values must still resolve.
        fs::create_dir_all(root.join(".github"))?;
        fs::write(root.join(".github/ci.yml"), b"ok")?;
        fs::write(root.join(".gitignore"), b"target")?;
        assert!(resolve_reference(&root, ".github/ci.yml")?.is_some());
        assert!(resolve_reference(&root, ".gitignore")?.is_some());
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn resolve_reference_rejects_windows_short_git_name() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let git_dir = root.join(".git");
        fs::create_dir_all(&git_dir)?;
        fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n")?;

        // Even if the filesystem resolves `GIT~1/HEAD` to `.git/HEAD` via 8.3
        // short names, post-canonicalize prefix inspection must reject `.git`.
        if root.join("GIT~1").join("HEAD").exists() {
            assert!(resolve_reference(&root, "GIT~1/HEAD")?.is_none());
        }
        Ok(())
    }
}
