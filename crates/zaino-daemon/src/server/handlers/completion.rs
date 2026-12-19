use std::collections::{BTreeMap, HashMap};
use std::path::Path;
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

fn map_watch_error(root: &Path, err: &notify::Error) -> anyhow::Error {
    if matches!(err.kind, notify::ErrorKind::MaxFilesWatch)
        || matches!(
            &err.kind,
            notify::ErrorKind::Io(io) if io.raw_os_error() == Some(28)
        )
    {
        return anyhow::anyhow!("too many files to watch in workspace");
    }
    if matches!(
        &err.kind,
        notify::ErrorKind::Io(io) if io.kind() == std::io::ErrorKind::PermissionDenied
    ) {
        let rel = err
            .paths
            .first()
            .and_then(|path| path.strip_prefix(root).ok())
            .filter(|rel| !rel.as_os_str().is_empty())
            .map(|rel| zaino_protocol::escape_terminal_text(&rel.to_string_lossy()));
        return match rel {
            Some(rel) => anyhow::anyhow!(
                "workspace contains an unreadable directory `{rel}`, so file completion is unavailable"
            ),
            None => anyhow::anyhow!(
                "workspace contains an unreadable directory, so file completion is unavailable"
            ),
        };
    }
    tracing::debug!(error = %err, "workspace file watcher failed");
    anyhow::anyhow!("workspace file watcher is unavailable")
}

struct Index {
    _watch: RecommendedWatcher,
    dirty: Arc<AtomicBool>,
    entries: Vec<(usize, PathCompletion)>,
    keys: String,
}

impl Index {
    fn new(root: &Path, cancel: &CancellationToken) -> anyhow::Result<Self> {
        anyhow::ensure!(!cancel.is_cancelled(), "request cancelled");
        let dirty = Arc::new(AtomicBool::new(true));
        let flag = dirty.clone();
        let mut watcher = RecommendedWatcher::new(
            move |event: notify::Result<Event>| {
                if !matches!(event, Ok(event) if event.kind.is_access()) {
                    flag.store(true, Ordering::Release);
                }
            },
            notify::Config::default().with_follow_symlinks(false),
        )?;
        anyhow::ensure!(!cancel.is_cancelled(), "request cancelled");
        watcher
            .watch(root, RecursiveMode::Recursive)
            .map_err(|err| map_watch_error(root, &err))?;
        anyhow::ensure!(!cancel.is_cancelled(), "request cancelled");
        Ok(Self {
            _watch: watcher,
            dirty,
            entries: Vec::new(),
            keys: String::new(),
        })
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

fn ensure_index<'a>(
    slot: &'a Slot,
    root: &Path,
    cancel: &CancellationToken,
    init: impl FnOnce(&Path, &CancellationToken) -> anyhow::Result<Index>,
) -> anyhow::Result<std::sync::MutexGuard<'a, Option<Index>>> {
    let needs_init = slot
        .lock()
        .map_err(|_| anyhow::anyhow!("index poisoned"))?
        .is_none();
    if needs_init {
        let created = init(root, cancel)?;
        let mut guard = slot.lock().map_err(|_| anyhow::anyhow!("index poisoned"))?;
        if guard.is_none() {
            *guard = Some(created);
        }
        return Ok(guard);
    }
    slot.lock().map_err(|_| anyhow::anyhow!("index poisoned"))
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
            let mut guard = ensure_index(&slot, root, &cancel, Index::new)?;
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
    fn map_watch_error_reports_too_many_files_and_unreadable_dir() {
        let root = Path::new("/tmp/workspace");
        let max_files =
            map_watch_error(root, &notify::Error::new(notify::ErrorKind::MaxFilesWatch));
        assert!(
            max_files
                .to_string()
                .contains("too many files to watch in workspace"),
            "{max_files}"
        );

        let enospc = map_watch_error(
            root,
            &notify::Error::new(notify::ErrorKind::Io(std::io::Error::from_raw_os_error(28))),
        );
        assert!(
            enospc
                .to_string()
                .contains("too many files to watch in workspace"),
            "{enospc}"
        );

        let perm = map_watch_error(
            root,
            &notify::Error::new(notify::ErrorKind::Io(std::io::Error::from(
                std::io::ErrorKind::PermissionDenied,
            )))
            .add_path(root.join("secret/sub")),
        );
        let perm_msg = perm.to_string();
        assert!(perm_msg.contains("unreadable directory"), "{perm_msg}");
        assert!(perm_msg.contains("secret/sub"), "{perm_msg}");
        assert!(!perm_msg.contains("/tmp/workspace"), "{perm_msg}");

        let other = map_watch_error(root, &notify::Error::new(notify::ErrorKind::PathNotFound));
        assert!(
            other
                .to_string()
                .contains("workspace file watcher is unavailable"),
            "{other}"
        );
    }

    #[test]
    fn ensure_index_does_not_hold_slot_mutex_and_recovers_after_failure() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let slot = Slot::default();
        let cancel = CancellationToken::new();

        let Err(err) = ensure_index(&slot, &root, &cancel, |_, _| {
            // Slot mutex must not be held while Index::new runs.
            assert!(slot.try_lock().is_ok());
            anyhow::bail!("too many files to watch in workspace")
        }) else {
            anyhow::bail!("expected initial ensure_index to fail");
        };
        assert!(
            err.to_string()
                .contains("too many files to watch in workspace"),
            "{err}"
        );
        assert!(
            slot.lock()
                .map_err(|_| anyhow::anyhow!("poisoned"))?
                .is_none()
        );

        let guard = ensure_index(&slot, &root, &cancel, Index::new)?;
        assert!(guard.is_some());
        Ok(())
    }
}
