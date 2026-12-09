//! Debounced filesystem watcher for Store and local config changes.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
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
        let mut watcher = match create_watcher(&paths, ev_tx) {
            Ok(w) => w,
            Err(err) => {
                tracing::warn!(?err, "failed to initialize filesystem watcher");
                return;
            }
        };

        let store_root = paths.store_root().as_path().to_path_buf();
        let mut pending_paths: BTreeSet<PathBuf> = BTreeSet::new();

        loop {
            if pending_paths.is_empty() {
                tokio::select! {
                    () = shutdown.cancelled() => break,
                    maybe_path = ev_rx.recv() => {
                        let Some(path) = maybe_path else { break };
                        pending_paths.insert(path);
                    }
                }
            } else {
                tokio::select! {
                    () = shutdown.cancelled() => break,
                    maybe_path = ev_rx.recv() => {
                        let Some(path) = maybe_path else { break };
                        pending_paths.insert(path);
                    }
                    () = tokio::time::sleep(DEBOUNCE_WINDOW) => {
                        let batch = std::mem::take(&mut pending_paths);
                        emit_notifications_for_batch(&paths, &store_root, batch, &tx).await;
                    }
                }
            }
        }

        // Keep watcher alive until loop exits, then drop cleanly.
        drop(watcher.unwatch(&store_root));
        drop(watcher);
    })
}

fn create_watcher(
    paths: &DaemonPaths,
    ev_tx: mpsc::Sender<PathBuf>,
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
                drop(ev_tx.try_send(path));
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
    tx: &broadcast::Sender<JsonRpcNotification>,
) {
    let mut config_paths = Vec::new();
    let mut packages_touched = false;
    let mut git_touched = false;

    for abs_path in batch {
        if let Ok(rel) = abs_path.strip_prefix(store_root) {
            let rel_posix = rel.to_string_lossy().replace('\\', "/");
            if rel_posix == ".git" || rel_posix.starts_with(".git/") {
                git_touched = true;
                continue;
            }
            if rel_posix.starts_with("packages/") || rel_posix.starts_with("skills/") {
                packages_touched = true;
            }
            config_paths.push(rel_posix);
        }
    }

    if !config_paths.is_empty()
        && let Ok(payload) = serde_json::to_value(ConfigChangedNotification {
            paths: config_paths.clone(),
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

    if git_touched || !config_paths.is_empty() {
        let paths_clone = paths.clone();
        if let Ok(Ok(status)) = tokio::task::spawn_blocking(move || sync_status(&paths_clone)).await
            && let Ok(payload) = serde_json::to_value(SyncStatusChangedNotification { status })
        {
            drop(tx.send(JsonRpcNotification::new(
                NOTIFY_SYNC_STATUS_CHANGED,
                payload,
            )));
        }
    }
}
