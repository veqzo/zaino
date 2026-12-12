//! Debounced filesystem watcher for Store and local config changes.

use std::collections::BTreeSet;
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

use crate::paths::DaemonPaths;
use crate::sync::sync_status;

const DEBOUNCE_WINDOW: Duration = Duration::from_millis(100);
const WATCHER_CHANNEL_CAPACITY: usize = 256;

/// Spawns a background task watching the Store and config directory for changes.
pub(crate) fn spawn_watcher(
    paths: DaemonPaths,
    tx: broadcast::Sender<JsonRpcNotification>,
    shutdown: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let (ev_tx, mut ev_rx) = mpsc::channel::<PathBuf>(WATCHER_CHANNEL_CAPACITY);
        let overflowed = Arc::new(AtomicBool::new(false));
        let mut watcher = match create_watcher(&paths, ev_tx, Arc::clone(&overflowed)) {
            Ok(w) => w,
            Err(err) => {
                tracing::warn!(?err, "failed to initialize filesystem watcher");
                return;
            }
        };

        let store_root = paths.store_root().as_path().to_path_buf();
        let mut store_watched = store_root.is_dir();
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
                            let just_upgraded = maybe_upgrade_store_watch(
                                &mut watcher,
                                &paths,
                                &store_root,
                                &mut store_watched,
                            );
                            emit_notifications_for_batch(
                                &paths,
                                &store_root,
                                batch,
                                did_overflow || just_upgraded,
                                &tx,
                            )
                            .await;
                        }
                    }
                }
            }
        }

        // Keep watcher alive until loop exits, then drop cleanly.
        drop(watcher.unwatch(&store_root));
        drop(watcher);
    })
}

fn maybe_upgrade_store_watch(
    watcher: &mut RecommendedWatcher,
    paths: &DaemonPaths,
    store_root: &Path,
    store_watched: &mut bool,
) -> bool {
    if *store_watched || !store_root.is_dir() {
        return false;
    }
    if watcher.watch(store_root, RecursiveMode::Recursive).is_err() {
        return false;
    }
    *store_watched = true;
    if let Some(parent) = store_root.parent()
        && parent != paths.config_dir()
    {
        drop(watcher.unwatch(parent));
    }
    true
}

fn create_watcher(
    paths: &DaemonPaths,
    ev_tx: mpsc::Sender<PathBuf>,
    overflowed: Arc<AtomicBool>,
) -> notify::Result<RecommendedWatcher> {
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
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
    })?;

    let store_root = paths.store_root().as_path();
    if store_root.is_dir() {
        watcher.watch(store_root, RecursiveMode::Recursive)?;
    } else if let Some(parent) = store_root.parent()
        && parent.is_dir()
    {
        watcher.watch(parent, RecursiveMode::NonRecursive)?;
    }

    if paths.config_dir().is_dir() {
        drop(watcher.watch(paths.config_dir(), RecursiveMode::NonRecursive));
    }

    Ok(watcher)
}

async fn emit_notifications_for_batch(
    paths: &DaemonPaths,
    store_root: &Path,
    batch: BTreeSet<PathBuf>,
    full_refresh: bool,
    tx: &broadcast::Sender<JsonRpcNotification>,
) {
    let mut config_paths = Vec::new();
    let mut packages_touched = full_refresh;
    let mut git_touched = full_refresh;
    let mut local_settings_touched = false;
    let local_settings_path = paths.local_settings_path();
    // Some backends (macOS FSEvents) report canonical paths while the roots stay lexical.
    let (canonical_store_root, canonical_local_settings) = {
        let store_root = store_root.to_path_buf();
        let config_dir = paths.config_dir().to_path_buf();
        let local_settings_rel = local_settings_path
            .strip_prefix(paths.config_dir())
            .ok()
            .map(Path::to_path_buf);
        tokio::task::spawn_blocking(move || {
            (
                dunce::canonicalize(store_root).ok(),
                dunce::canonicalize(config_dir)
                    .ok()
                    .zip(local_settings_rel)
                    .map(|(dir, rel)| dir.join(rel)),
            )
        })
        .await
        .unwrap_or_else(|err| {
            tracing::warn!(
                ?err,
                "canonical path lookup failed; matching lexical paths only"
            );
            (None, None)
        })
    };

    for abs_path in batch {
        let store_rel = abs_path.strip_prefix(store_root).ok().or_else(|| {
            canonical_store_root
                .as_deref()
                .and_then(|root| abs_path.strip_prefix(root).ok())
        });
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
        } else if abs_path.starts_with(paths.config_dir()) {
            // Other config_dir files (e.g., preferences.json) are machine-local and have no Phase 1 notification.
        }
    }

    if (full_refresh || !config_paths.is_empty())
        && let Ok(payload) = serde_json::to_value(ConfigChangedNotification {
            paths: if full_refresh {
                Vec::new()
            } else {
                config_paths.clone()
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

    if (git_touched || local_settings_touched || !config_paths.is_empty())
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
