//! Compares recorded pending approvals with their sources as they are now.
//!
//! This only reads. An entry that no longer matches stays in the approval record,
//! so a restored file brings it back.

use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use sha2::{Digest as _, Sha256};
use zaino_config::{
    MachineName, RoutingFilter, SecretMap, StoreSnapshot, StructuredStore, load_command_file,
    scan_var_names,
};
use zaino_harness::{
    GenerationContext, Harness, HarnessGenerationError, TargetPlatform,
    plan_harness_generation_with_command_filter,
};
use zaino_protocol::{ApprovalKind, PendingApproval};

use crate::paths::DaemonPaths;

use super::{NormalizedEntry, approval_text, workspace_script_id};

/// Command identities that one Store file yields, or why it cannot be read.
type FileIds = Result<BTreeSet<String>, String>;

#[derive(Default)]
struct StoreIndex {
    /// Keyed by the Store path as approval entries show it.
    files: BTreeMap<String, FileIds>,
    /// Directories that cannot be listed, with the reason.
    dirs: BTreeMap<&'static str, String>,
}

enum State {
    Current,
    Gone,
    Unreadable(String),
}

/// Entries that still exist, and the IDs among them that cannot be approved.
pub(super) fn current(
    paths: &DaemonPaths,
    pending: &[PendingApproval],
) -> (Vec<PendingApproval>, BTreeSet<String>) {
    let mut index = None;
    let mut entries = Vec::with_capacity(pending.len());
    let mut blocked = BTreeSet::new();
    for entry in pending {
        let state = if entry.kind == ApprovalKind::WorkspaceScript {
            workspace_state(entry)
        } else if entry.kind != ApprovalKind::Unknown
            && Harness::ALL.iter().any(|h| h.as_str() == entry.harness)
        {
            index.get_or_insert_with(|| store_index(paths)).state(entry)
        } else {
            // Another version wrote this entry, so its source is unknown here.
            State::Current
        };
        match state {
            State::Current => entries.push(entry.clone()),
            State::Gone => {}
            State::Unreadable(reason) => {
                blocked.insert(entry.id.clone());
                entries.push(PendingApproval {
                    new: approval_text(&reason),
                    old: None,
                    old_not_compared: false,
                    redacted: Some(true),
                    ..entry.clone()
                });
            }
        }
    }
    (entries, blocked)
}

impl StoreIndex {
    fn state(&self, entry: &PendingApproval) -> State {
        match self.files.get(&entry.store_path) {
            Some(Ok(ids)) if ids.contains(&entry.id) => State::Current,
            Some(Ok(_)) => State::Gone,
            Some(Err(reason)) => State::Unreadable(reason.clone()),
            None => self
                .dirs
                .iter()
                .find(|(dir, _)| entry.store_path.starts_with(**dir))
                .map_or(State::Gone, |(_, reason)| State::Unreadable(reason.clone())),
        }
    }
}

fn workspace_state(entry: &PendingApproval) -> State {
    let Some((cwd, name)) = entry.store_path.rsplit_once("/zaino.toml [scripts].") else {
        return State::Current;
    };
    let scripts = match crate::workspace::script::load_scripts(Path::new(cwd)) {
        Ok(scripts) => scripts,
        Err(error) => return State::Unreadable(format!("Cannot read zaino.toml: {error}")),
    };
    let text = match name {
        "setup" => scripts.setup,
        "check" => scripts.check,
        _ => return State::Current,
    };
    match text {
        Some(text) if workspace_script_id(cwd, name, &text) == entry.id => State::Current,
        // An escaped path does not name the directory, so absence proves nothing.
        _ if (cwd.contains(r"\u{") || cwd.contains(r"\x20{")) && !Path::new(cwd).is_dir() => {
            State::Current
        }
        _ => State::Gone,
    }
}

struct StoreFiles {
    /// Store-relative paths of the command-bearing files.
    commands: Vec<String>,
    dirs: BTreeMap<&'static str, String>,
    /// Changes when any byte that decides an identity changes.
    hash: [u8; 32],
}

/// Returns the identities of the current Store, parsing it only after a change.
fn store_index(paths: &DaemonPaths) -> Arc<StoreIndex> {
    static CACHE: Mutex<Option<([u8; 32], Arc<StoreIndex>)>> = Mutex::new(None);

    let files = scan_store(paths);
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((hash, index)) = cache.as_ref()
        && *hash == files.hash
    {
        return Arc::clone(index);
    }
    let index = Arc::new(StoreIndex {
        files: files
            .commands
            .iter()
            .map(|path| (approval_text(path), file_ids(paths, path)))
            .collect(),
        dirs: files.dirs,
    });
    *cache = Some((files.hash, Arc::clone(&index)));
    index
}

fn scan_store(paths: &DaemonPaths) -> StoreFiles {
    let root = paths.store_root().as_path();
    let mut hasher = Sha256::new();
    // Script hook identities include the Machine path of the approved scripts.
    for path in [root, paths.data_dir()] {
        hash_part(&mut hasher, path.as_os_str().as_encoded_bytes());
    }
    let mut commands = Vec::new();
    let mut dirs = BTreeMap::new();
    // Only a missing file is gone. Any other error must reach the parser and show.
    let settings = std::fs::symlink_metadata(root.join("settings.toml"));
    if !settings.is_err_and(|error| error.kind() == ErrorKind::NotFound) {
        commands.push("settings.toml".to_owned());
        hash_file(&mut hasher, &root.join("settings.toml"));
    }
    for (dir, prefix) in [("mcp", "mcp/"), ("hooks", "hooks/")] {
        match sorted_entries(&root.join(dir)) {
            Ok(entries) => {
                for (name, path, is_dir) in entries {
                    if !is_dir && path.extension().is_some_and(|ext| ext == "toml") {
                        commands.push(format!("{prefix}{name}"));
                        hash_file(&mut hasher, &path);
                    }
                }
            }
            Err(error) => {
                let reason = format!("Cannot read Store directory `{dir}`: {error}");
                hash_part(&mut hasher, reason.as_bytes());
                dirs.insert(prefix, reason);
            }
        }
    }
    hash_tree(&mut hasher, &root.join("hooks").join("scripts"));
    StoreFiles {
        commands,
        dirs,
        hash: hasher.finalize().into(),
    }
}

/// Entries of a real directory as name, path and directory flag. A missing one is empty.
fn sorted_entries(dir: &Path) -> std::io::Result<Vec<(String, std::path::PathBuf, bool)>> {
    match std::fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Err(std::io::Error::other("expected a directory")),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    }
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        entries.push((name, entry.path(), entry.file_type()?.is_dir()));
    }
    entries.sort();
    Ok(entries)
}

fn hash_part(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn hash_file(hasher: &mut Sha256, path: &Path) {
    hash_part(hasher, path.as_os_str().as_encoded_bytes());
    let regular = std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file());
    match regular.then(|| std::fs::read(path)) {
        Some(Ok(bytes)) => hash_part(hasher, &bytes),
        Some(Err(error)) => hash_part(hasher, error.to_string().as_bytes()),
        None => hash_part(hasher, b"not a regular file"),
    }
}

fn hash_tree(hasher: &mut Sha256, dir: &Path) {
    match sorted_entries(dir) {
        Ok(entries) => {
            for (_, path, is_dir) in entries {
                if is_dir {
                    hash_tree(hasher, &path);
                } else {
                    hash_file(hasher, &path);
                }
            }
        }
        Err(error) => hash_part(hasher, error.to_string().as_bytes()),
    }
}

/// Plans one Store file alone and collects every identity it can propose.
fn file_ids(paths: &DaemonPaths, store_path: &str) -> FileIds {
    // Parser diagnostics can quote file content on later lines.
    let unreadable = |error: &dyn std::fmt::Display| {
        let error = error.to_string();
        format!(
            "Cannot read Store file `{store_path}`: {}",
            error.lines().next().unwrap_or_default()
        )
    };
    let mut structured = load_command_file(
        paths.store_root(),
        store_path,
        &Harness::ALL.map(Harness::as_str),
    )
    .map_err(|error| unreadable(&error))?;
    // Role, Machine and `enabled` select what runs here, not what the Store contains.
    let unrouted = |routing: &mut RoutingFilter| {
        routing.roles = None;
        routing.machines = None;
    };
    for hook in &mut structured.hooks {
        hook.enabled = true;
        unrouted(&mut hook.routing);
    }
    for server in &mut structured.mcp_servers {
        server.enabled = true;
        unrouted(&mut server.routing);
    }

    // A policy name points into `policies/`, which is not loaded. It changes no identity.
    if let Some(settings) = &mut structured.settings {
        settings.default_policy = None;
        for machine in settings.machines.values_mut() {
            machine.default_policy = None;
        }
    }

    // Identities use templates, so any value lets a variable entry plan.
    let mut secrets = SecretMap::new();
    if let Ok(raw) = std::fs::read_to_string(paths.store_root().as_path().join(store_path)) {
        for name in scan_var_names(&raw) {
            secrets.insert_env(name, "placeholder".to_owned());
        }
    }
    collect_ids(paths, structured, &secrets).map_err(|error| unreadable(&error))
}

fn collect_ids(
    paths: &DaemonPaths,
    structured: StructuredStore,
    secrets: &SecretMap,
) -> Result<BTreeSet<String>, String> {
    // Settings can differ per Machine. The placeholder stands for all other Machines.
    let machines: Vec<_> = structured
        .settings
        .iter()
        .flat_map(|settings| settings.machines.keys().map(String::as_str))
        .chain(["any-machine"])
        .filter_map(|name| MachineName::new(name).ok())
        .collect();
    let store = StoreSnapshot {
        structured,
        ..StoreSnapshot::default()
    };
    let native_paths = paths.native_override_paths();
    let hook_script_dir = paths.data_dir().join("approved-hook-scripts");
    let session_root = paths.data_dir().join("approval-list");
    let mut ids = BTreeSet::new();
    for machine in &machines {
        let ctx = GenerationContext {
            store: &store,
            store_root: paths.store_root(),
            hook_script_dir: Some(&hook_script_dir),
            machine,
            role: None,
            home_dir: paths.home_dir(),
            native_paths: &native_paths,
            secrets,
            platform: TargetPlatform::current(),
        };
        let mut collect = |command: zaino_harness::PlannedCommand<'_>| {
            ids.insert(NormalizedEntry::from(&command).id());
            false
        };
        for harness in Harness::ALL {
            match plan_harness_generation_with_command_filter(harness, &ctx, &mut collect) {
                // A deleted script means that its hook is gone.
                Ok(_) | Err(HarnessGenerationError::MissingHookScript { .. }) => {}
                Err(error) => return Err(error.to_string()),
            }
            // A Session can render a hook differently. Its result is always a refusal here.
            drop(harness.plan_session_config(&ctx, &session_root, &mut collect));
        }
    }
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::store_index;
    use crate::paths::{DaemonPaths, PathOverrides};

    #[test]
    fn store_is_parsed_again_only_after_a_change() -> anyhow::Result<()> {
        let tmp = tempfile::TempDir::new()?;
        let paths = DaemonPaths::resolve(&PathOverrides {
            home_dir: Some(tmp.path().to_path_buf()),
            store_dir: Some(tmp.path().join("store")),
            data_dir: Some(tmp.path().join("data")),
            ..PathOverrides::default()
        })?;
        let server = paths.store_root().as_path().join("mcp/fixture.toml");
        std::fs::create_dir_all(paths.store_root().as_path().join("mcp"))?;
        std::fs::write(&server, "command = 'first'\n")?;
        let first = store_index(&paths);
        assert!(Arc::ptr_eq(&first, &store_index(&paths)));
        std::fs::write(&server, "command = 'other'\n")?;
        assert!(!Arc::ptr_eq(&first, &store_index(&paths)));
        Ok(())
    }
}
