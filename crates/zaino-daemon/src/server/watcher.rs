//! Debounced filesystem watcher for the Store, local config, and native Harness files.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use zaino_protocol::{
    ConfigChangedNotification, JsonRpcNotification, NOTIFY_CONFIG_CHANGED, NOTIFY_PACKAGES_CHANGED,
    NOTIFY_SYNC_STATUS_CHANGED, PackagesChangedNotification, SyncStatusChangedNotification,
};

use crate::paths::{DaemonPaths, strip_root_prefix};
use crate::sync::sync_status;

const DEBOUNCE_WINDOW: Duration = Duration::from_millis(100);
const WATCHER_CHANNEL_CAPACITY: usize = 256;

type RegisteredRoots = BTreeMap<PathBuf, RecursiveMode>;

/// Spawns a background task watching the Store, local config, and native Harness files.
///
/// Watch registration completes before this function returns, so callers cannot miss a change
/// between server startup and the first flush. `notify` delivers events on its own thread.
/// Registration, canonicalization, and sync status checks run through `spawn_blocking` so the
/// Tokio worker never performs blocking I/O.
pub(crate) async fn spawn_watcher(
    paths: DaemonPaths,
    tx: broadcast::Sender<JsonRpcNotification>,
    shutdown: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    let (ev_tx, mut ev_rx) = mpsc::channel::<PathBuf>(WATCHER_CHANNEL_CAPACITY);
    let overflowed = Arc::new(AtomicBool::new(false));
    let build_paths = paths.clone();
    let build_overflowed = Arc::clone(&overflowed);
    let created = tokio::task::spawn_blocking(move || {
        let mut watcher = create_watcher(ev_tx, build_overflowed)?;
        let mut registered = RegisteredRoots::new();
        let upgraded = sync_watches(&mut watcher, &mut registered, &build_paths);
        Ok::<_, notify::Error>((watcher, registered, upgraded))
    })
    .await;

    let (watcher, mut registered, _) = match created {
        Ok(Ok(created)) => created,
        Ok(Err(err)) => {
            tracing::warn!(?err, "failed to initialize filesystem watcher");
            return tokio::spawn(async {});
        }
        Err(err) => {
            tracing::warn!(?err, "filesystem watcher setup task failed");
            return tokio::spawn(async {});
        }
    };

    tokio::spawn(async move {
        let store_root = paths.store_root().as_path().to_path_buf();
        let mut watcher_slot = Some(watcher);
        let mut pending_paths: BTreeSet<PathBuf> = BTreeSet::new();
        let mut flush_deadline: Option<tokio::time::Instant> = None;

        loop {
            match flush_deadline {
                None => {
                    tokio::select! {
                        () = shutdown.cancelled() => break,
                        maybe_path = ev_rx.recv() => {
                            let Some(path) = maybe_path else { break };
                            pending_paths.insert(path);
                            // Fixed deadline from the first event in a batch prevents starvation.
                            flush_deadline = Some(tokio::time::Instant::now() + DEBOUNCE_WINDOW);
                        }
                    }
                }
                Some(deadline) => {
                    tokio::select! {
                        () = shutdown.cancelled() => break,
                        maybe_path = ev_rx.recv() => {
                            let Some(path) = maybe_path else { break };
                            pending_paths.insert(path);
                        }
                        () = tokio::time::sleep_until(deadline) => {
                            let batch = std::mem::take(&mut pending_paths);
                            flush_deadline = None;
                            let did_overflow = overflowed.swap(false, Ordering::AcqRel);
                            let paths_for_watch = paths.clone();
                            let Some(watcher) = watcher_slot.take() else {
                                break;
                            };
                            let synced = tokio::task::spawn_blocking(move || {
                                let mut watcher = watcher;
                                let upgraded =
                                    sync_watches(&mut watcher, &mut registered, &paths_for_watch);
                                (watcher, registered, upgraded)
                            })
                            .await;
                            let upgraded = match synced {
                                Ok((next_watcher, next_registered, upgraded)) => {
                                    watcher_slot = Some(next_watcher);
                                    registered = next_registered;
                                    upgraded
                                }
                                Err(err) => {
                                    tracing::warn!(?err, "filesystem watcher update task failed");
                                    break;
                                }
                            };
                            emit_notifications_for_batch(
                                &paths,
                                &store_root,
                                batch,
                                did_overflow || upgraded,
                                &tx,
                            )
                            .await;
                        }
                    }
                }
            }
        }

        // Dropping the watcher stops the notify backend threads cleanly.
        drop(watcher_slot);
    })
}

fn create_watcher(
    ev_tx: mpsc::Sender<PathBuf>,
    overflowed: Arc<AtomicBool>,
) -> notify::Result<RecommendedWatcher> {
    notify::recommended_watcher(move |res: notify::Result<Event>| {
        let Ok(event) = res else {
            return;
        };
        if matches!(
            event.kind,
            EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
        ) {
            for path in event.paths {
                if let Err(mpsc::error::TrySendError::Full(_)) = ev_tx.try_send(path) {
                    overflowed.store(true, Ordering::Release);
                }
            }
        }
    })
}

/// Registers the current set of watch roots and returns whether any watch was added or upgraded.
fn sync_watches(
    watcher: &mut RecommendedWatcher,
    registered: &mut RegisteredRoots,
    paths: &DaemonPaths,
) -> bool {
    let desired = desired_watches(paths);
    let mut changed = false;

    let stale: Vec<PathBuf> = registered
        .keys()
        .filter(|path| !desired.contains_key(*path))
        .cloned()
        .collect();
    for path in stale {
        if let Err(err) = watcher.unwatch(&path) {
            tracing::debug!(?err, path = %path.display(), "failed to remove stale watch");
        }
        registered.remove(&path);
    }

    for (path, mode) in desired {
        if registered.get(&path) == Some(&mode) {
            continue;
        }
        if registered.contains_key(&path)
            && let Err(err) = watcher.unwatch(&path)
        {
            tracing::debug!(?err, path = %path.display(), "failed to replace watch");
        }
        match watcher.watch(&path, mode) {
            Ok(()) => {
                registered.insert(path, mode);
                changed = true;
            }
            Err(err) => {
                registered.remove(&path);
                tracing::warn!(?err, path = %path.display(), "failed to watch path");
            }
        }
    }

    changed
}

fn desired_watches(paths: &DaemonPaths) -> RegisteredRoots {
    let mut desired = RegisteredRoots::new();
    let store_root = paths.store_root().as_path();
    if store_root.is_dir() {
        insert_watch(&mut desired, store_root, RecursiveMode::Recursive);
    } else if let Some(parent) = store_root.parent() {
        insert_watch(&mut desired, parent, RecursiveMode::NonRecursive);
    }

    // Home catches creation of `.claude`, `.claude.json`, and `.gemini`.
    insert_watch(&mut desired, paths.home_dir(), RecursiveMode::NonRecursive);
    insert_watch(
        &mut desired,
        paths.config_dir(),
        RecursiveMode::NonRecursive,
    );
    insert_watch(&mut desired, paths.claude_root(), RecursiveMode::Recursive);
    let agy_root = agy_root(paths);
    insert_watch(&mut desired, &agy_root, RecursiveMode::Recursive);

    // Native roots may not exist yet. Watch the nearest existing ancestor so a later creation
    // wakes the loop and upgrades the watch in `sync_watches`.
    if !paths.claude_root().is_dir()
        && let Some(ancestor) = nearest_existing_ancestor(paths.claude_root())
    {
        insert_watch(&mut desired, ancestor, RecursiveMode::NonRecursive);
    }
    if !agy_root.is_dir()
        && let Some(ancestor) = nearest_existing_ancestor(&agy_root)
    {
        insert_watch(&mut desired, ancestor, RecursiveMode::NonRecursive);
    }

    // `$CLAUDE_CONFIG_DIR/.claude.json` can live outside the Claude root.
    if let Some(parent) = paths.claude_json_path().parent() {
        insert_watch(&mut desired, parent, RecursiveMode::NonRecursive);
    }

    desired
}

fn insert_watch(desired: &mut RegisteredRoots, path: &Path, mode: RecursiveMode) {
    if !path.is_dir() {
        return;
    }
    desired
        .entry(path.to_path_buf())
        .and_modify(|current| {
            if mode == RecursiveMode::Recursive {
                *current = RecursiveMode::Recursive;
            }
        })
        .or_insert(mode);
}

fn nearest_existing_ancestor(path: &Path) -> Option<&Path> {
    path.ancestors().find(|candidate| candidate.is_dir())
}

fn agy_root(paths: &DaemonPaths) -> PathBuf {
    paths.home_dir().join(".gemini").join("config")
}

fn is_native_path(path: &Path, paths: &DaemonPaths, canonical: &CanonicalNativePaths) -> bool {
    path.starts_with(paths.claude_root())
        || path.starts_with(agy_root(paths))
        || path == paths.claude_json_path()
        || canonical.matches(path)
}

struct CanonicalNativePaths {
    claude_root: Option<PathBuf>,
    agy_root: Option<PathBuf>,
    claude_json: Option<PathBuf>,
}

impl CanonicalNativePaths {
    fn matches(&self, path: &Path) -> bool {
        self.claude_root
            .as_deref()
            .is_some_and(|root| path.starts_with(root))
            || self
                .agy_root
                .as_deref()
                .is_some_and(|root| path.starts_with(root))
            || self.claude_json.as_deref() == Some(path)
    }
}

async fn emit_notifications_for_batch(
    paths: &DaemonPaths,
    store_root: &Path,
    batch: BTreeSet<PathBuf>,
    full_refresh: bool,
    tx: &broadcast::Sender<JsonRpcNotification>,
) {
    let mut config_paths = Vec::new();
    let mut native_paths = Vec::new();
    let mut packages_touched = full_refresh;
    let mut git_touched = full_refresh;
    let mut local_settings_touched = false;
    let local_settings_path = paths.local_settings_path();
    // Some backends (macOS FSEvents) report canonical paths while the roots stay lexical.
    let (canonical_store_root, canonical_local_settings, canonical_native) = {
        let store_root = store_root.to_path_buf();
        let config_dir = paths.config_dir().to_path_buf();
        let local_settings_rel = local_settings_path
            .strip_prefix(paths.config_dir())
            .ok()
            .map(Path::to_path_buf);
        let claude_root = paths.claude_root().to_path_buf();
        let agy_root = agy_root(paths);
        let claude_json = paths.claude_json_path().to_path_buf();
        tokio::task::spawn_blocking(move || {
            (
                dunce::canonicalize(store_root).ok(),
                dunce::canonicalize(config_dir)
                    .ok()
                    .zip(local_settings_rel)
                    .map(|(dir, rel)| dir.join(rel)),
                CanonicalNativePaths {
                    claude_root: dunce::canonicalize(claude_root).ok(),
                    agy_root: dunce::canonicalize(agy_root).ok(),
                    claude_json: dunce::canonicalize(claude_json).ok(),
                },
            )
        })
        .await
        .unwrap_or_else(|err| {
            tracing::warn!(
                ?err,
                "canonical path lookup failed; matching lexical paths only"
            );
            (
                None,
                None,
                CanonicalNativePaths {
                    claude_root: None,
                    agy_root: None,
                    claude_json: None,
                },
            )
        })
    };

    for abs_path in batch {
        let store_rel = strip_root_prefix(&abs_path, store_root, canonical_store_root.as_deref());
        if let Some(rel) = store_rel {
            let rel_posix = rel.to_string_lossy().replace('\\', "/");
            if rel_posix.is_empty() {
                continue;
            }
            if rel_posix == ".git" || rel_posix.starts_with(".git/") {
                git_touched = true;
                continue;
            }
            if rel_posix.starts_with("packages/") || rel_posix.starts_with("skills/") {
                packages_touched = true;
            }
            config_paths.push(rel_posix);
        } else if abs_path == local_settings_path
            || canonical_local_settings.as_deref() == Some(abs_path.as_path())
        {
            local_settings_touched = true;
        } else if is_native_path(&abs_path, paths, &canonical_native) {
            native_paths.push(abs_path.to_string_lossy().into_owned());
        } else if abs_path.starts_with(paths.config_dir()) {
            // Other config_dir files (e.g., preferences.json) are machine-local and have no Phase 1 notification.
        }
    }

    let has_store_paths = !config_paths.is_empty();
    if (full_refresh || has_store_paths || !native_paths.is_empty())
        && let Ok(payload) = serde_json::to_value(ConfigChangedNotification {
            paths: if full_refresh {
                Vec::new()
            } else {
                config_paths.into_iter().chain(native_paths).collect()
            },
            reason: "filesystem".to_owned(),
        })
    {
        drop(tx.send(JsonRpcNotification::new(NOTIFY_CONFIG_CHANGED, payload)));
    }

    if packages_touched
        && let Ok(payload) = serde_json::to_value(PackagesChangedNotification {
            reason: "filesystem".to_owned(),
        })
    {
        drop(tx.send(JsonRpcNotification::new(NOTIFY_PACKAGES_CHANGED, payload)));
    }

    if (git_touched || local_settings_touched || has_store_paths)
        && let Ok(Ok(status)) = {
            let paths_clone = paths.clone();
            tokio::task::spawn_blocking(move || sync_status(&paths_clone)).await
        }
        && let Ok(payload) = serde_json::to_value(SyncStatusChangedNotification { status })
    {
        drop(tx.send(JsonRpcNotification::new(
            NOTIFY_SYNC_STATUS_CHANGED,
            payload,
        )));
    }
}
