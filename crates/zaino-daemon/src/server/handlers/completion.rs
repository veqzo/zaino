use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::Duration;

use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use zaino_protocol::{
    CompletePathsDegradedNotification, CompletePathsParams, CompletePathsResult, JsonRpcError,
    JsonRpcNotification, NOTIFY_COMPLETE_PATHS_DEGRADED, PathCompletion, PathKind,
};

use super::{ServerState, parse_required_params, run_git_blocking, to_json};
use crate::{
    git::{
        GitError, run_workspace_git_bounded, run_workspace_git_raw_bounded,
        run_workspace_git_stdin_bounded,
    },
    programs::ProgramTable,
};

type Slot = Mutex<Option<Index>>;

const MAX_WATCHED_DIRS: usize = 4096;
const IDLE_WATCH_TIMEOUT: Duration = Duration::from_secs(60);
const DEGRADED_REBUILD_TTL: Duration = Duration::from_secs(2);

fn is_skipped_watch_dir(name: &std::ffi::OsStr, is_root: bool) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    name.eq_ignore_ascii_case(".git") || (is_root && matches!(name, "target" | "node_modules"))
}

#[cfg(unix)]
type DirIdentity = (u64, u64, i64, i64);
#[cfg(not(unix))]
type DirIdentity = (Option<std::time::SystemTime>, Option<std::time::SystemTime>);

/// Identifies one incarnation of a directory, so a deleted and recreated
/// directory is watched again. Unix uses device, inode and change time. Other
/// platforms use creation and modification time: NTFS can keep the creation
/// time of a name recreated within seconds, and the modification time still
/// changes then. A changed identity only costs one extra watch call.
fn dir_identity(metadata: &std::fs::Metadata) -> DirIdentity {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        (
            metadata.dev(),
            metadata.ino(),
            metadata.ctime(),
            metadata.ctime_nsec(),
        )
    }
    #[cfg(not(unix))]
    {
        (metadata.created().ok(), metadata.modified().ok())
    }
}

fn collect_gitignored_dirs(
    programs: &ProgramTable,
    root: &Path,
    cancel: &CancellationToken,
) -> anyhow::Result<HashSet<PathBuf>> {
    anyhow::ensure!(!cancel.is_cancelled(), "request cancelled");
    let output = match run_workspace_git_raw_bounded(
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
    ) {
        Ok(output) if output.status.success() => output,
        Ok(_) => return Ok(HashSet::new()),
        Err(GitError::Cancelled { .. }) => anyhow::bail!("request cancelled"),
        Err(err) => {
            anyhow::ensure!(!cancel.is_cancelled(), "request cancelled");
            tracing::debug!(root = %root.display(), error = %err, "skipping gitignore scan");
            return Ok(HashSet::new());
        }
    };

    let mut stdin = Vec::new();
    for raw in output.stdout.split(|b| *b == 0) {
        if let Some(dir) = raw.strip_suffix(b"/")
            && !dir.is_empty()
        {
            stdin.extend_from_slice(dir);
            stdin.push(0);
        }
    }
    if stdin.is_empty() {
        return Ok(HashSet::new());
    }

    anyhow::ensure!(!cancel.is_cancelled(), "request cancelled");
    let check = match run_workspace_git_stdin_bounded(
        programs,
        Some(root),
        ["check-ignore", "--stdin", "-z"],
        stdin,
        64 * 1024 * 1024,
    ) {
        Ok(output) if output.status.success() || output.status.code() == Some(1) => output,
        Ok(_) => return Ok(HashSet::new()),
        Err(GitError::Cancelled { .. }) => anyhow::bail!("request cancelled"),
        Err(err) => {
            anyhow::ensure!(!cancel.is_cancelled(), "request cancelled");
            tracing::debug!(root = %root.display(), error = %err, "skipping git check-ignore");
            return Ok(HashSet::new());
        }
    };

    let mut ignored = HashSet::new();
    for raw in check.stdout.split(|b| *b == 0) {
        let Ok(rel) = std::str::from_utf8(raw) else {
            continue;
        };
        if rel.is_empty() {
            continue;
        }
        let mut full = root.to_path_buf();
        for component in rel.split('/') {
            if !component.is_empty() {
                full.push(component);
            }
        }
        ignored.insert(full);
    }
    Ok(ignored)
}

fn collect_watch_dirs(
    programs: &ProgramTable,
    root: &Path,
    max_watched_dirs: usize,
    cancel: &CancellationToken,
) -> anyhow::Result<(BTreeMap<PathBuf, DirIdentity>, Vec<PathBuf>)> {
    let ignored_dirs = collect_gitignored_dirs(programs, root, cancel)?;
    let mut dirs = BTreeMap::new();
    let mut unreadable = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        anyhow::ensure!(!cancel.is_cancelled(), "request cancelled");
        let is_root = dir == root;
        let metadata = match std::fs::symlink_metadata(&dir) {
            Ok(metadata) => metadata,
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                continue;
            }
            Err(err) if !is_root && err.kind() == std::io::ErrorKind::PermissionDenied => {
                unreadable.push(dir);
                continue;
            }
            Err(err) => {
                return Err(map_watch_error(
                    root,
                    &notify::Error::new(notify::ErrorKind::Io(err)).add_path(dir),
                ));
            }
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            continue;
        }
        if dirs.len() >= max_watched_dirs {
            anyhow::bail!("too many files to watch in workspace (limit {max_watched_dirs})");
        }
        dirs.insert(dir.clone(), dir_identity(&metadata));

        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                continue;
            }
            Err(err) if !is_root && err.kind() == std::io::ErrorKind::PermissionDenied => {
                unreadable.push(dir);
                continue;
            }
            Err(err) => {
                return Err(map_watch_error(
                    root,
                    &notify::Error::new(notify::ErrorKind::Io(err)).add_path(dir),
                ));
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(err) if !is_root && err.kind() == std::io::ErrorKind::PermissionDenied => {
                    unreadable.push(dir.clone());
                    continue;
                }
                Err(err) => {
                    return Err(map_watch_error(
                        root,
                        &notify::Error::new(notify::ErrorKind::Io(err)).add_path(dir),
                    ));
                }
            };
            if is_skipped_watch_dir(&entry.file_name(), is_root) {
                continue;
            }
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() && !file_type.is_symlink() {
                let path = entry.path();
                if !ignored_dirs.contains(&path) {
                    stack.push(path);
                }
            }
        }
    }
    Ok((dirs, unreadable))
}

/// Only sockets hold strong references. Switching Workspace or disconnecting
/// releases the previous watch when the last user leaves.
#[derive(Clone)]
pub(crate) struct Completions {
    shared: Arc<Mutex<HashMap<String, Weak<Slot>>>>,
    current: Arc<Mutex<Option<Lease>>>,
    notified_degraded: Arc<Mutex<HashSet<String>>>,
    next_generation: Arc<AtomicU64>,
    idle_timeout: Duration,
}

impl Default for Completions {
    fn default() -> Self {
        Self {
            shared: Arc::default(),
            current: Arc::default(),
            notified_degraded: Arc::default(),
            next_generation: Arc::default(),
            idle_timeout: IDLE_WATCH_TIMEOUT,
        }
    }
}

struct Lease {
    workspace_id: String,
    generation: u64,
    _slot: Arc<Slot>,
    idle_reap: Option<tokio::task::AbortHandle>,
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(handle) = self.idle_reap.take() {
            handle.abort();
        }
    }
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
        if let Ok(mut notified) = self.notified_degraded.lock() {
            notified.remove(id);
        }
        Ok(())
    }

    fn mark_degraded_notified(&self, id: &str) -> bool {
        self.notified_degraded
            .lock()
            .is_ok_and(|mut notified| notified.insert(id.to_owned()))
    }

    #[cfg(test)]
    fn with_idle_timeout(idle_timeout: Duration) -> Self {
        Self {
            idle_timeout,
            ..Self::default()
        }
    }

    pub(crate) fn connection(&self) -> Self {
        Self {
            shared: self.shared.clone(),
            current: Arc::default(),
            notified_degraded: Arc::default(),
            next_generation: Arc::default(),
            idle_timeout: self.idle_timeout,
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
        let generation = self.next_generation.fetch_add(1, Ordering::Relaxed);
        let idle_timeout = self.idle_timeout;
        let idle_reap = tokio::runtime::Handle::try_current().ok().map(|handle| {
            let current = self.current.clone();
            handle
                .spawn(async move {
                    tokio::time::sleep(idle_timeout).await;
                    if let Ok(mut guard) = current.lock()
                        && guard
                            .as_ref()
                            .is_some_and(|lease| lease.generation == generation)
                    {
                        *guard = None;
                    }
                })
                .abort_handle()
        });
        *self
            .current
            .lock()
            .map_err(|_| anyhow::anyhow!("index lease poisoned"))? = Some(Lease {
            workspace_id: id,
            generation,
            _slot: slot.clone(),
            idle_reap,
        });
        Ok(slot)
    }
}

fn is_max_files_watch(err: &notify::Error) -> bool {
    matches!(err.kind, notify::ErrorKind::MaxFilesWatch)
        || matches!(
            &err.kind,
            notify::ErrorKind::Io(io) if io.raw_os_error() == Some(28)
        )
}

fn record_max_files_watch(
    err: &notify::Error,
    degraded: &AtomicBool,
    warned_max_files: &AtomicBool,
) {
    degraded.store(true, Ordering::Release);
    if !warned_max_files.swap(true, Ordering::AcqRel) {
        tracing::warn!(
            error = %err,
            "completion watcher hit file watch limit; entering degraded mode"
        );
    }
}

fn handle_watch_event(
    event: notify::Result<Event>,
    dirty: &AtomicBool,
    degraded: &AtomicBool,
    warned_max_files: &AtomicBool,
) {
    match event {
        Ok(event) if event.kind.is_access() => {}
        Err(err) if is_max_files_watch(&err) => {
            record_max_files_watch(&err, degraded, warned_max_files);
            dirty.store(true, Ordering::Release);
        }
        Ok(_) | Err(_) => {
            dirty.store(true, Ordering::Release);
        }
    }
}

fn map_watch_error(root: &Path, err: &notify::Error) -> anyhow::Error {
    if is_max_files_watch(err) {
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
    /// `None` on Windows. The index then expires after `degraded_ttl`.
    watch: Option<RecommendedWatcher>,
    watched_dirs: HashMap<PathBuf, DirIdentity>,
    max_watched_dirs: usize,
    dirty: Arc<AtomicBool>,
    unreadable_degraded: bool,
    watch_limit_degraded: Arc<AtomicBool>,
    warned_max_files: Arc<AtomicBool>,
    warned_unreadable: HashSet<PathBuf>,
    last_rebuild: Option<std::time::Instant>,
    degraded_ttl: Duration,
    entries: Vec<(usize, PathCompletion)>,
    keys: String,
}

impl Index {
    fn new(
        programs: &ProgramTable,
        root: &Path,
        cancel: &CancellationToken,
    ) -> anyhow::Result<Self> {
        // Windows does not rename a folder while a watch keeps it open.
        Self::build(programs, root, cancel, MAX_WATCHED_DIRS, !cfg!(windows))
    }

    #[cfg(test)]
    fn new_with_limit(
        programs: &ProgramTable,
        root: &Path,
        cancel: &CancellationToken,
        max_watched_dirs: usize,
    ) -> anyhow::Result<Self> {
        Self::build(programs, root, cancel, max_watched_dirs, true)
    }

    /// Without `watching` the index is rebuilt after `degraded_ttl`.
    fn build(
        programs: &ProgramTable,
        root: &Path,
        cancel: &CancellationToken,
        max_watched_dirs: usize,
        watching: bool,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(!cancel.is_cancelled(), "request cancelled");
        if max_watched_dirs == 0 {
            anyhow::bail!("too many files to watch in workspace (limit {max_watched_dirs})");
        }
        let dirty = Arc::new(AtomicBool::new(true));
        let watch_limit_degraded = Arc::new(AtomicBool::new(false));
        let warned_max_files = Arc::new(AtomicBool::new(false));
        let flag = dirty.clone();
        let degraded_flag = watch_limit_degraded.clone();
        let warned_flag = warned_max_files.clone();
        let watch = if watching {
            Some(RecommendedWatcher::new(
                move |event: notify::Result<Event>| {
                    handle_watch_event(event, &flag, &degraded_flag, &warned_flag);
                },
                notify::Config::default().with_follow_symlinks(false),
            )?)
        } else {
            None
        };
        anyhow::ensure!(!cancel.is_cancelled(), "request cancelled");
        let mut index = Self {
            watch,
            watched_dirs: HashMap::new(),
            max_watched_dirs,
            dirty,
            unreadable_degraded: false,
            watch_limit_degraded,
            warned_max_files,
            warned_unreadable: HashSet::new(),
            last_rebuild: None,
            degraded_ttl: DEGRADED_REBUILD_TTL,
            entries: Vec::new(),
            keys: String::new(),
        };
        index.sync_watches(programs, root, cancel)?;
        Ok(index)
    }

    fn is_degraded(&self) -> bool {
        self.unreadable_degraded || self.watch_limit_degraded.load(Ordering::Acquire)
    }

    fn should_rebuild(&self) -> bool {
        let dirty = self.dirty.swap(false, Ordering::AcqRel);
        let stale = (self.watch.is_none() || self.is_degraded())
            && self
                .last_rebuild
                .is_none_or(|last| last.elapsed() >= self.degraded_ttl);
        dirty || stale
    }

    fn record_unreadable(&mut self, root: &Path, unreadable: Vec<PathBuf>) {
        self.unreadable_degraded = !unreadable.is_empty();
        if unreadable.is_empty() {
            return;
        }
        let mut newly_unreadable = Vec::new();
        for path in unreadable {
            if self.warned_unreadable.insert(path.clone()) {
                let rel = path
                    .strip_prefix(root)
                    .ok()
                    .filter(|rel| !rel.as_os_str().is_empty())
                    .map_or_else(
                        || ".".to_owned(),
                        |rel| zaino_protocol::escape_terminal_text(&rel.to_string_lossy()),
                    );
                newly_unreadable.push(rel);
            }
        }
        if !newly_unreadable.is_empty() {
            newly_unreadable.sort();
            newly_unreadable.dedup();
            let paths = newly_unreadable.join(", ");
            tracing::warn!(
                unreadable_paths = %paths,
                "completion watch degraded; skipping unreadable directories"
            );
        }
    }

    fn sync_watches(
        &mut self,
        programs: &ProgramTable,
        root: &Path,
        cancel: &CancellationToken,
    ) -> anyhow::Result<()> {
        self.sync_watches_with(programs, root, cancel, |watch, dir| {
            watch.watch(dir, RecursiveMode::NonRecursive)
        })
    }

    fn sync_watches_with(
        &mut self,
        programs: &ProgramTable,
        root: &Path,
        cancel: &CancellationToken,
        mut watch_dir: impl FnMut(&mut RecommendedWatcher, &Path) -> notify::Result<()>,
    ) -> anyhow::Result<()> {
        let Some(watch) = &mut self.watch else {
            return Ok(());
        };
        let (needed_dirs, mut unreadable) =
            collect_watch_dirs(programs, root, self.max_watched_dirs, cancel)?;
        self.watched_dirs.retain(|dir, identity| {
            if needed_dirs.get(dir) == Some(identity) {
                true
            } else {
                if let Err(err) = watch.unwatch(dir) {
                    tracing::debug!(
                        dir = %dir.display(),
                        error = %err,
                        "failed to unwatch removed completion directory"
                    );
                }
                false
            }
        });
        for (dir, identity) in needed_dirs {
            anyhow::ensure!(!cancel.is_cancelled(), "request cancelled");
            if self.watched_dirs.get(&dir) == Some(&identity) {
                continue;
            }
            match watch_dir(watch, &dir) {
                Ok(()) => {
                    self.watched_dirs.insert(dir, identity);
                }
                Err(err) if is_max_files_watch(&err) => {
                    record_max_files_watch(
                        &err,
                        &self.watch_limit_degraded,
                        &self.warned_max_files,
                    );
                    break;
                }
                Err(err)
                    if dir != root
                        && matches!(
                            &err.kind,
                            notify::ErrorKind::Io(io)
                                if io.kind() == std::io::ErrorKind::PermissionDenied
                        ) =>
                {
                    unreadable.push(dir);
                }
                Err(err) => return Err(map_watch_error(root, &err)),
            }
        }
        self.record_unreadable(root, unreadable);
        Ok(())
    }

    #[expect(clippy::disallowed_methods, reason = "File index timing")]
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
        self.sync_watches(programs, root, cancel)?;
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
        self.last_rebuild = Some(std::time::Instant::now());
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
    let notifications = state.notifications.clone();
    run_git_blocking(cancel.clone(), move || {
        let search = || -> anyhow::Result<_> {
            let root = &crate::workspace::reference_root(&workspace.path)?;
            let workspace_id = workspace.id.clone();
            let slot = indexes.acquire(workspace.id)?;
            let mut guard = ensure_index(&slot, root, &cancel, |root, cancel| {
                Index::new(&programs, root, cancel)
            })?;
            let index = guard
                .as_mut()
                .ok_or_else(|| anyhow::anyhow!("missing index"))?;
            // Clear before scanning so changes during the scan trigger another refresh.
            if index.should_rebuild()
                && let Err(error) = index.rebuild(&programs, root, &cancel)
            {
                index.dirty.store(true, Ordering::Release);
                return Err(error);
            }
            if index.is_degraded()
                && indexes.mark_degraded_notified(&workspace_id)
                && let Ok(payload) = to_json(&CompletePathsDegradedNotification { workspace_id })
            {
                drop(notifications.send(JsonRpcNotification::new(
                    NOTIFY_COMPLETE_PATHS_DEGRADED,
                    payload,
                )));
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
    fn index_watches_only_non_ignored_dirs_and_caps_count() -> anyhow::Result<()> {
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
        let mut index = Index::new_with_limit(&programs, &root, &cancel, 16)?;
        index.rebuild(&programs, &root, &cancel)?;

        assert!(index.watched_dirs.contains_key(&root));
        assert!(index.watched_dirs.contains_key(&root.join("src")));
        assert!(index.watched_dirs.contains_key(&root.join("src/nested")));
        assert!(!index.watched_dirs.contains_key(&root.join(".git")));
        assert!(!index.watched_dirs.contains_key(&root.join("target")));
        assert!(!index.watched_dirs.contains_key(&root.join("node_modules")));

        let Err(err) = Index::new_with_limit(&programs, &root, &cancel, 2) else {
            anyhow::bail!("expected watch limit error");
        };
        assert!(err.to_string().contains("too many files"), "{err}");
        Ok(())
    }

    #[test]
    fn index_without_a_watch_keeps_no_directory_and_rebuilds_after_ttl() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        init_git(&root)?;
        std::fs::create_dir(root.join("src"))?;

        let programs = ProgramTable::default();
        let cancel = CancellationToken::new();
        let mut index = Index::build(&programs, &root, &cancel, 16, false)?;
        index.degraded_ttl = Duration::from_millis(50);
        assert!(index.should_rebuild());
        index.rebuild(&programs, &root, &cancel)?;
        assert!(index.watched_dirs.is_empty());

        std::fs::write(root.join("src/added.rs"), "")?;
        std::thread::sleep(Duration::from_millis(100));
        assert!(index.should_rebuild());
        index.rebuild(&programs, &root, &cancel)?;
        assert_eq!(index.search("added", &cancel).len(), 1);
        assert!(!index.is_degraded(), "no notice for the user");
        Ok(())
    }

    #[test]
    fn index_new_checks_cancellation() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let programs = ProgramTable::default();
        let cancel = CancellationToken::new();
        cancel.cancel();
        let Err(err) = Index::new(&programs, &root, &cancel) else {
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

        let programs = ProgramTable::default();
        let guard = ensure_index(&slot, &root, &cancel, |root, cancel| {
            Index::new(&programs, root, cancel)
        })?;
        assert!(guard.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn idle_reaper_clears_lease_after_timeout_and_new_acquire_aborts_old_reaper()
    -> anyhow::Result<()> {
        tokio::time::pause();
        let timeout = Duration::from_secs(10);
        let completions = Completions::with_idle_timeout(timeout);

        let _slot1 = completions.acquire("ws-1".to_owned())?;
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(6)).await;
        tokio::task::yield_now().await;
        let first_reaper = {
            let guard = completions
                .current
                .lock()
                .map_err(|_| anyhow::anyhow!("poisoned"))?;
            let lease = guard
                .as_ref()
                .filter(|lease| lease.workspace_id == "ws-1")
                .ok_or_else(|| anyhow::anyhow!("missing ws-1 lease"))?;
            lease
                .idle_reap
                .clone()
                .ok_or_else(|| anyhow::anyhow!("missing idle reaper handle"))?
        };
        anyhow::ensure!(
            !first_reaper.is_finished(),
            "first reaper should still be pending before timeout"
        );

        // Re-acquiring replaces the lease and aborts the previous reaper.
        let _slot2 = completions.acquire("ws-2".to_owned())?;
        tokio::task::yield_now().await;
        anyhow::ensure!(
            first_reaper.is_finished(),
            "Lease::drop must abort the previous idle reaper"
        );
        tokio::time::advance(Duration::from_secs(5)).await;
        tokio::task::yield_now().await;
        {
            let guard = completions
                .current
                .lock()
                .map_err(|_| anyhow::anyhow!("poisoned"))?;
            anyhow::ensure!(
                guard
                    .as_ref()
                    .is_some_and(|lease| lease.workspace_id == "ws-2"),
                "old reaper must not clear the new lease"
            );
        }

        // Advancing past the second lease's idle timeout reaps it.
        tokio::time::advance(Duration::from_secs(6)).await;
        tokio::task::yield_now().await;
        {
            let guard = completions
                .current
                .lock()
                .map_err(|_| anyhow::anyhow!("poisoned"))?;
            anyhow::ensure!(guard.is_none(), "idle reaper must clear lease");
        }
        Ok(())
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "File index timing")]
    fn nested_tracked_target_dir_is_watched_while_root_target_is_skipped() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        init_git(&root)?;
        std::fs::create_dir_all(root.join("target/debug"))?;
        std::fs::write(root.join("target/debug/bin"), "")?;
        std::fs::create_dir_all(root.join("docs/target"))?;
        std::fs::write(root.join("docs/target/initial.md"), "")?;

        let add = std::process::Command::new("git")
            .args(["add", "docs/target/initial.md"])
            .current_dir(&root)
            .status()?;
        anyhow::ensure!(add.success(), "git add failed");

        let programs = ProgramTable::default();
        let cancel = CancellationToken::new();
        let mut index = Index::new_with_limit(&programs, &root, &cancel, 16)?;
        index.rebuild(&programs, &root, &cancel)?;

        assert!(index.watched_dirs.contains_key(&root.join("docs")));
        assert!(index.watched_dirs.contains_key(&root.join("docs/target")));
        assert!(!index.watched_dirs.contains_key(&root.join("target")));

        index.dirty.store(false, Ordering::Release);
        std::fs::write(root.join("docs/target/new-guide.md"), "")?;

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !index.dirty.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        anyhow::ensure!(
            index.dirty.load(Ordering::Acquire),
            "watcher did not mark index dirty on new file in docs/target"
        );

        index.rebuild(&programs, &root, &cancel)?;
        let matches = index.search("new-guide", &cancel);
        assert!(
            matches
                .iter()
                .any(|entry| entry.path == "docs/target/new-guide.md"),
            "expected docs/target/new-guide.md in completions, got {matches:?}"
        );
        Ok(())
    }

    #[test]
    fn nested_gitignored_node_modules_with_many_subdirs_is_not_watched_and_does_not_fail()
    -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        init_git(&root)?;
        std::fs::write(root.join(".gitignore"), "node_modules/\n")?;
        std::fs::create_dir_all(root.join("src"))?;
        std::fs::write(root.join("src/lib.rs"), "")?;
        let nm = root.join("packages/a/node_modules");
        for i in 0..25 {
            std::fs::create_dir_all(nm.join(format!("pkg-{i:02}")))?;
        }

        let programs = ProgramTable::default();
        let cancel = CancellationToken::new();
        let index = Index::new_with_limit(&programs, &root, &cancel, 16)?;

        assert!(index.watched_dirs.contains_key(&root));
        assert!(index.watched_dirs.contains_key(&root.join("src")));
        assert!(
            !index.watched_dirs.keys().any(|path| path.starts_with(&nm)),
            "gitignored node_modules must not be watched"
        );
        Ok(())
    }

    #[test]
    fn collect_gitignored_dirs_uses_check_ignore_to_keep_dirs_with_only_ignored_files()
    -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        init_git(&root)?;
        std::fs::write(root.join(".gitignore"), "*.log\nbuild/\n")?;
        std::fs::create_dir_all(root.join("logs"))?;
        std::fs::write(root.join("logs/app.log"), "ignored\n")?;
        std::fs::create_dir_all(root.join("build"))?;
        std::fs::write(root.join("build/out.o"), "ignored\n")?;

        let programs = ProgramTable::default();
        let cancel = CancellationToken::new();
        let ignored = collect_gitignored_dirs(&programs, &root, &cancel)?;

        assert!(
            ignored.contains(&root.join("build")),
            "expected build/ to be filtered out as gitignored, got {ignored:?}"
        );
        assert!(
            !ignored.contains(&root.join("logs")),
            "expected logs/ (only ignored files, dir not ignored) to remain watched, got {ignored:?}"
        );
        Ok(())
    }

    #[test]
    fn collect_watch_dirs_falls_back_when_workspace_is_not_a_git_repo() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        std::fs::create_dir_all(root.join("src/nested"))?;
        std::fs::write(root.join("src/nested/lib.rs"), "")?;

        let programs = ProgramTable::default();
        let cancel = CancellationToken::new();
        let (dirs, unreadable) = collect_watch_dirs(&programs, &root, 16, &cancel)?;

        assert!(dirs.contains_key(&root));
        assert!(dirs.contains_key(&root.join("src")));
        assert!(dirs.contains_key(&root.join("src/nested")));
        assert_eq!(unreadable, Vec::<PathBuf>::new());
        Ok(())
    }

    #[test]
    fn handle_watch_event_sets_degraded_and_dirty_on_max_files_watch() {
        let dirty = AtomicBool::new(false);
        let degraded = AtomicBool::new(false);
        let warned = AtomicBool::new(false);

        handle_watch_event(
            Err(notify::Error::new(notify::ErrorKind::MaxFilesWatch)),
            &dirty,
            &degraded,
            &warned,
        );

        assert!(dirty.load(Ordering::Acquire));
        assert!(degraded.load(Ordering::Acquire));
        assert!(warned.load(Ordering::Acquire));

        let dirty_enospc = AtomicBool::new(false);
        let degraded_enospc = AtomicBool::new(false);
        let warned_enospc = AtomicBool::new(false);
        handle_watch_event(
            Err(notify::Error::new(notify::ErrorKind::Io(
                std::io::Error::from_raw_os_error(28),
            ))),
            &dirty_enospc,
            &degraded_enospc,
            &warned_enospc,
        );
        assert!(dirty_enospc.load(Ordering::Acquire));
        assert!(degraded_enospc.load(Ordering::Acquire));
        assert!(warned_enospc.load(Ordering::Acquire));
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "File index timing")]
    fn index_degraded_rebuilds_only_after_ttl() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        init_git(&root)?;
        let programs = ProgramTable::default();
        let cancel = CancellationToken::new();
        let mut index = Index::new_with_limit(&programs, &root, &cancel, 16)?;
        index.degraded_ttl = Duration::from_millis(80);
        index.watch_limit_degraded.store(true, Ordering::Release);
        index.dirty.store(false, Ordering::Release);
        index.last_rebuild = Some(std::time::Instant::now());

        assert!(
            !index.should_rebuild(),
            "degraded index must not rebuild before TTL elapses"
        );
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            index.should_rebuild(),
            "degraded index must rebuild after TTL elapses"
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn index_with_unreadable_directory_keeps_partial_watch_and_sets_degraded() -> anyhow::Result<()>
    {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        init_git(&root)?;
        let locked = root.join("locked");
        let readable = root.join("src");
        std::fs::create_dir(&locked)?;
        std::fs::create_dir(&readable)?;
        std::fs::write(readable.join("main.rs"), "")?;
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000))?;
        if std::fs::read_dir(&locked).is_ok() {
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755))?;
            return Ok(());
        }

        let programs = ProgramTable::default();
        let cancel = CancellationToken::new();
        let result = Index::new_with_limit(&programs, &root, &cancel, 16);
        let mut index = match result {
            Ok(index) => index,
            Err(err) => {
                std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755))?;
                return Err(err);
            }
        };
        assert!(index.is_degraded());
        assert!(index.watched_dirs.contains_key(&root));
        assert!(index.watched_dirs.contains_key(&readable));
        assert!(index.warned_unreadable.contains(&locked));

        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755))?;
        index.rebuild(&programs, &root, &cancel)?;
        assert!(!index.is_degraded());
        assert!(
            index
                .search("main", &cancel)
                .iter()
                .any(|entry| entry.path == "src/main.rs")
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn index_clears_degraded_after_unreadable_dir_recovers() -> anyhow::Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        init_git(&root)?;
        let locked = root.join("locked");
        let readable = root.join("src");
        std::fs::create_dir(&locked)?;
        std::fs::create_dir(&readable)?;
        std::fs::write(readable.join("main.rs"), "")?;
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000))?;
        if std::fs::read_dir(&locked).is_ok() {
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755))?;
            return Ok(());
        }

        let programs = ProgramTable::default();
        let cancel = CancellationToken::new();
        let mut index = match Index::new_with_limit(&programs, &root, &cancel, 16) {
            Ok(index) => index,
            Err(err) => {
                std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755))?;
                return Err(err);
            }
        };
        assert!(index.is_degraded());

        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755))?;
        index.sync_watches(&programs, &root, &cancel)?;
        index.dirty.store(false, Ordering::Release);
        index.degraded_ttl = Duration::ZERO;

        assert!(
            !index.is_degraded(),
            "degraded mode must clear after unreadable dir is watched again"
        );
        assert!(index.watched_dirs.contains_key(&locked));
        assert!(
            !index.should_rebuild(),
            "recovered index must stop TTL-driven rebuilds"
        );
        Ok(())
    }

    #[test]
    fn sync_watches_degrades_on_max_files_watch_and_keeps_partial_watch() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        init_git(&root)?;
        let src = root.join("src");
        let extra = root.join("extra");
        std::fs::create_dir(&src)?;
        std::fs::create_dir(&extra)?;

        let programs = ProgramTable::default();
        let cancel = CancellationToken::new();
        let mut index = Index::new_with_limit(&programs, &root, &cancel, 16)?;
        index.watched_dirs.clear();
        let mut calls = 0usize;
        index.sync_watches_with(&programs, &root, &cancel, |watch, path| {
            calls += 1;
            if calls == 2 {
                return Err(notify::Error::new(notify::ErrorKind::MaxFilesWatch));
            }
            watch.watch(path, RecursiveMode::NonRecursive)
        })?;

        assert!(index.is_degraded());
        assert!(index.watch_limit_degraded.load(Ordering::Acquire));
        assert!(index.watched_dirs.contains_key(&root));

        // A clean follow-up sync with no unreadable dirs must not clear degraded
        // while watch_limit_degraded is active.
        index.sync_watches(&programs, &root, &cancel)?;
        assert!(index.is_degraded());
        Ok(())
    }
}
