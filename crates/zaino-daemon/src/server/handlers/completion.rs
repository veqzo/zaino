use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicBool, Ordering},
};

use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use zaino_protocol::{
    CompletePathsParams, CompletePathsResult, JsonRpcError, PathCompletion, PathKind,
};

use super::{ServerState, parse_required_params, run_git_blocking, to_json};
use crate::{git::run_workspace_git_bounded, programs::ProgramTable};

type Slot = Mutex<Option<Index>>;

/// Only sockets hold strong references. Switching Workspace or disconnecting
/// releases the previous watch when the last user leaves.
#[derive(Clone, Default)]
pub(crate) struct Completions {
    shared: Arc<Mutex<HashMap<String, Weak<Slot>>>>,
    current: Arc<Mutex<Option<Lease>>>,
}

struct Lease {
    workspace_id: String,
    _slot: Arc<Slot>,
}

impl Completions {
    fn release(&self, id: &str) -> Result<(), JsonRpcError> {
        let mut current = self
            .current
            .lock()
            .map_err(|_| JsonRpcError::internal_error("index lease poisoned"))?;
        if current
            .as_ref()
            .is_some_and(|lease| lease.workspace_id == id)
        {
            *current = None;
        }
        Ok(())
    }

    pub(crate) fn connection(&self) -> Self {
        Self {
            shared: self.shared.clone(),
            current: Arc::default(),
        }
    }

    fn acquire(&self, id: String) -> anyhow::Result<Arc<Slot>> {
        let slot = {
            let mut shared = self
                .shared
                .lock()
                .map_err(|_| anyhow::anyhow!("index registry poisoned"))?;
            shared.retain(|_, weak| weak.strong_count() > 0);
            let weak = shared.entry(id.clone()).or_default();
            weak.upgrade().unwrap_or_else(|| {
                let slot = Arc::default();
                *weak = Arc::downgrade(&slot);
                slot
            })
        };
        *self
            .current
            .lock()
            .map_err(|_| anyhow::anyhow!("index lease poisoned"))? = Some(Lease {
            workspace_id: id,
            _slot: slot.clone(),
        });
        Ok(slot)
    }
}

const MAX_WATCHED_DIRS: usize = 4096;

fn map_watch_error(err: notify::Error) -> anyhow::Error {
    if matches!(err.kind, notify::ErrorKind::MaxFilesWatch) {
        return anyhow::anyhow!("too many files to watch in workspace");
    }
    err.into()
}

struct Index {
    watch: RecommendedWatcher,
    watched_dirs: HashSet<PathBuf>,
    max_watched_dirs: usize,
    dirty: Arc<AtomicBool>,
    entries: Vec<(usize, PathCompletion)>,
    keys: String,
}

impl Index {
    fn new(root: &Path, cancel: &CancellationToken) -> anyhow::Result<Self> {
        Self::new_with_limit(root, cancel, MAX_WATCHED_DIRS)
    }

    fn new_with_limit(
        root: &Path,
        cancel: &CancellationToken,
        max_watched_dirs: usize,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(!cancel.is_cancelled(), "request cancelled");
        let dirty = Arc::new(AtomicBool::new(true));
        let flag = dirty.clone();
        let mut watch = RecommendedWatcher::new(
            move |event: notify::Result<Event>| {
                if !matches!(event, Ok(event) if event.kind.is_access()) {
                    flag.store(true, Ordering::Release);
                }
            },
            notify::Config::default().with_follow_symlinks(false),
        )?;
        anyhow::ensure!(!cancel.is_cancelled(), "request cancelled");
        if max_watched_dirs == 0 {
            anyhow::bail!("too many files to watch in workspace (limit {max_watched_dirs})");
        }
        watch
            .watch(root, RecursiveMode::NonRecursive)
            .map_err(map_watch_error)?;
        let mut watched_dirs = HashSet::new();
        watched_dirs.insert(root.to_path_buf());
        Ok(Self {
            watch,
            watched_dirs,
            max_watched_dirs,
            dirty,
            entries: Vec::new(),
            keys: String::new(),
        })
    }

    fn sync_watches(
        &mut self,
        root: &Path,
        desired_dirs: &BTreeSet<PathBuf>,
        cancel: &CancellationToken,
    ) -> anyhow::Result<()> {
        if desired_dirs.len() > self.max_watched_dirs {
            anyhow::bail!(
                "too many files to watch in workspace (limit {})",
                self.max_watched_dirs
            );
        }
        let to_unwatch: Vec<PathBuf> = self
            .watched_dirs
            .iter()
            .filter(|dir| !desired_dirs.contains(*dir))
            .cloned()
            .collect();
        for dir in to_unwatch {
            if let Err(err) = self.watch.unwatch(&dir) {
                tracing::debug!(dir = %dir.display(), error = %err, "failed to unwatch directory");
            }
            self.watched_dirs.remove(&dir);
        }
        for dir in desired_dirs {
            anyhow::ensure!(!cancel.is_cancelled(), "request cancelled");
            match self.watch.watch(dir, RecursiveMode::NonRecursive) {
                Ok(()) => {
                    self.watched_dirs.insert(dir.clone());
                }
                Err(err)
                    if matches!(err.kind, notify::ErrorKind::PathNotFound)
                        || matches!(
                            &err.kind,
                            notify::ErrorKind::Io(io)
                                if matches!(
                                    io.kind(),
                                    std::io::ErrorKind::NotFound
                                        | std::io::ErrorKind::PermissionDenied
                                )
                        ) =>
                {
                    tracing::debug!(dir = %dir.display(), error = %err, "skipping unwatched directory");
                    self.watched_dirs.remove(dir);
                }
                Err(err) => return Err(map_watch_error(err)),
            }
        }
        let _ = root;
        Ok(())
    }

    fn collect_watch_dirs(
        programs: &ProgramTable,
        root: &Path,
        entries: &BTreeMap<&str, PathKind>,
        max_watched_dirs: usize,
        cancel: &CancellationToken,
    ) -> anyhow::Result<BTreeSet<PathBuf>> {
        let mut desired_dirs = BTreeSet::new();
        desired_dirs.insert(root.to_path_buf());
        for (path, kind) in entries {
            if matches!(kind, PathKind::Directory) {
                desired_dirs.insert(root.join(path));
            }
        }
        if desired_dirs.len() > max_watched_dirs {
            anyhow::bail!("too many files to watch in workspace (limit {max_watched_dirs})");
        }

        let ignored = run_workspace_git_bounded(
            programs,
            Some(root),
            [
                "ls-files",
                "--others",
                "--ignored",
                "--exclude-standard",
                "--directory",
                "-z",
                "--",
            ],
            64 * 1024 * 1024,
        )?;
        let ignored_dirs: HashSet<PathBuf> = ignored
            .stdout
            .split(|b| *b == 0)
            .filter_map(|raw| std::str::from_utf8(raw).ok())
            .filter_map(|path| path.strip_suffix('/'))
            .map(|dir| root.join(dir))
            .collect();

        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            anyhow::ensure!(!cancel.is_cancelled(), "request cancelled");
            let read = match std::fs::read_dir(&dir) {
                Ok(read) => read,
                Err(err)
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::NotFound
                            | std::io::ErrorKind::NotADirectory
                            | std::io::ErrorKind::PermissionDenied
                    ) =>
                {
                    tracing::debug!(dir = %dir.display(), error = %err, "skipping unreadable directory");
                    continue;
                }
                Err(err) => return Err(err.into()),
            };
            for entry in read {
                anyhow::ensure!(!cancel.is_cancelled(), "request cancelled");
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(err) => {
                        tracing::debug!(dir = %dir.display(), error = %err, "skipping unreadable dir entry");
                        continue;
                    }
                };
                let Ok(ty) = entry.file_type() else {
                    continue;
                };
                if !ty.is_dir() {
                    continue;
                }
                if entry
                    .file_name()
                    .to_str()
                    .is_some_and(crate::workspace::is_git_component)
                {
                    continue;
                }
                let child = entry.path();
                if ignored_dirs.contains(&child) {
                    continue;
                }
                if desired_dirs.insert(child.clone()) && desired_dirs.len() > max_watched_dirs {
                    anyhow::bail!(
                        "too many files to watch in workspace (limit {max_watched_dirs})"
                    );
                }
                stack.push(child);
            }
        }
        Ok(desired_dirs)
    }

    fn rebuild(
        &mut self,
        programs: &ProgramTable,
        root: &Path,
        cancel: &CancellationToken,
    ) -> anyhow::Result<()> {
        let output = run_workspace_git_bounded(
            programs,
            Some(root),
            [
                "ls-files",
                "--cached",
                "--others",
                "--exclude-standard",
                "-z",
                "--",
            ],
            64 * 1024 * 1024,
        )?;
        let mut entries = BTreeMap::new();
        for raw in output.stdout.split(|b| *b == 0) {
            anyhow::ensure!(!cancel.is_cancelled(), "request cancelled");
            let Ok(path) = std::str::from_utf8(raw) else {
                continue;
            };
            if path.is_empty()
                || path.ends_with('/')
                || path.split('/').any(|p| p.eq_ignore_ascii_case(".git"))
            {
                continue;
            }
            // Git also lists tracked files deleted from the checkout.
            match crate::workspace::resolve_reference(root, path) {
                Ok(Some((_, kind))) if kind.is_file() => {}
                Ok(_) => continue,
                Err(err)
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::NotFound
                            | std::io::ErrorKind::NotADirectory
                            | std::io::ErrorKind::PermissionDenied
                    ) =>
                {
                    tracing::debug!(path, error = %err, "skipping unreadable completion entry");
                    continue;
                }
                Err(err) => return Err(err.into()),
            }
            entries.insert(path, PathKind::File);
            for (end, _) in path.match_indices('/') {
                entries.insert(&path[..end], PathKind::Directory);
            }
        }
        let desired_dirs = Self::collect_watch_dirs(
            programs,
            root,
            &entries,
            self.max_watched_dirs,
            cancel,
        )?;
        self.sync_watches(root, &desired_dirs, cancel)?;
        self.keys.clear();
        self.entries = entries
            .into_iter()
            .map(|(path, kind)| {
                (
                    {
                        let start = self.keys.len();
                        self.keys.push_str(&path.to_lowercase());
                        self.keys.push('\0');
                        start
                    },
                    PathCompletion {
                        path: path.to_owned(),
                        kind,
                    },
                )
            })
            .collect();
        Ok(())
    }

    fn search(&self, query: &str, cancel: &CancellationToken) -> Vec<PathCompletion> {
        if query.is_empty() {
            return self
                .entries
                .iter()
                .take(50)
                .map(|(_, entry)| entry.clone())
                .collect();
        }
        // Git paths never contain NUL. Search many keys at once, then map
        // each hit back to the original spelling by its byte offset.
        let query = query.to_lowercase();
        let finder = memchr::memmem::Finder::new(&query);
        let mut paths = Vec::new();
        for (i, chunk) in self.entries.chunks(1024).enumerate() {
            if cancel.is_cancelled() {
                break;
            }
            let end = self
                .entries
                .get((i + 1) * 1024)
                .map_or(self.keys.len(), |(start, _)| *start);
            let mut start = chunk[0].0;
            while let Some(hit) = finder.find(&self.keys.as_bytes()[start..end]) {
                let next = chunk.partition_point(|(offset, _)| *offset <= start + hit);
                paths.push(chunk[next - 1].1.clone());
                if paths.len() == 50 {
                    return paths;
                }
                start = chunk.get(next).map_or(end, |(offset, _)| *offset);
            }
        }
        paths
    }
}

pub(super) async fn complete(
    state: &ServerState,
    params: Option<Value>,
    cancel: CancellationToken,
) -> Result<Value, JsonRpcError> {
    let parsed: CompletePathsParams = parse_required_params(params)?;
    let Some(query) = parsed.query else {
        let indexes = state.completions.clone();
        super::run_blocking(move || indexes.release(&parsed.workspace_id)).await?;
        return to_json(&CompletePathsResult { paths: Vec::new() });
    };
    if query.contains('\0') {
        return Err(JsonRpcError::invalid_params("invalid path fragment"));
    }
    let _lifecycle = state.workspaces.lifecycle.read().await;
    let workspace = state
        .workspaces
        .get(&parsed.workspace_id)
        .map_err(|e| JsonRpcError::domain_error(e.to_string()))?;
    let indexes = state.completions.clone();
    let programs = state.paths.programs().clone();
    run_git_blocking(cancel.clone(), move || {
        let search = || -> anyhow::Result<_> {
            let root = &crate::workspace::reference_root(&workspace.path)?;
            let slot = indexes.acquire(workspace.id)?;
            let mut guard = slot.lock().map_err(|_| anyhow::anyhow!("index poisoned"))?;
            if guard.is_none() {
                *guard = Some(Index::new(root, &cancel)?);
            }
            let index = guard
                .as_mut()
                .ok_or_else(|| anyhow::anyhow!("missing index"))?;
            // Clear before scanning so changes during the scan trigger another refresh.
            if index.dirty.swap(false, Ordering::AcqRel)
                && let Err(error) = index.rebuild(&programs, root, &cancel)
            {
                index.dirty.store(true, Ordering::Release);
                return Err(error);
            }
            let paths = index.search(&query, &cancel);
            Ok(CompletePathsResult { paths })
        };
        let result = search();
        if cancel.is_cancelled() {
            return Err(JsonRpcError::domain_error("request cancelled"));
        }
        to_json(&result.map_err(|e| JsonRpcError::domain_error(e.to_string()))?)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init_git(root: &Path) -> anyhow::Result<()> {
        let status = std::process::Command::new("git")
            .arg("init")
            .arg(root)
            .status()?;
        anyhow::ensure!(status.success(), "git init failed");
        Ok(())
    }

    #[test]
    fn index_new_checks_cancellation() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let cancel = CancellationToken::new();
        cancel.cancel();
        let Err(err) = Index::new(&root, &cancel) else {
            anyhow::bail!("expected cancelled Index::new to fail");
        };
        assert!(err.to_string().contains("cancelled"), "{err}");
        Ok(())
    }

    #[test]
    fn index_watches_only_listed_dirs_and_caps_count() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        init_git(&root)?;
        std::fs::write(root.join(".gitignore"), "target/\nnode_modules/\n")?;
        std::fs::create_dir_all(root.join("target/debug"))?;
        std::fs::write(root.join("target/debug/bin"), "")?;
        std::fs::create_dir_all(root.join("node_modules/pkg"))?;
        std::fs::write(root.join("node_modules/pkg/index.js"), "")?;
        std::fs::create_dir_all(root.join("src/nested"))?;
        std::fs::write(root.join("src/nested/main.rs"), "")?;

        let programs = ProgramTable::default();
        let cancel = CancellationToken::new();
        let mut index = Index::new_with_limit(&root, &cancel, 16)?;
        index.rebuild(&programs, &root, &cancel)?;

        assert!(index.watched_dirs.contains(&root));
        assert!(index.watched_dirs.contains(&root.join("src")));
        assert!(index.watched_dirs.contains(&root.join("src/nested")));
        assert!(!index.watched_dirs.contains(&root.join(".git")));
        assert!(!index.watched_dirs.contains(&root.join("target")));
        assert!(!index.watched_dirs.contains(&root.join("node_modules")));

        let mut capped = Index::new_with_limit(&root, &cancel, 2)?;
        let err = capped
            .rebuild(&programs, &root, &cancel)
            .expect_err("expected watch limit error");
        assert!(err.to_string().contains("too many files"), "{err}");
        Ok(())
    }
}
