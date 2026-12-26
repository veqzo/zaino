//! Debounced filesystem watcher for the Store, local config, and native Harness files.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use zaino_protocol::{
    ConfigChangedNotification, JsonRpcNotification, NOTIFY_CONFIG_CHANGED, NOTIFY_PACKAGES_CHANGED,
    NOTIFY_SYNC_STATUS_CHANGED, PackagesChangedNotification, SyncStatusChangedNotification,
};

use crate::paths::{DaemonPaths, strip_root_prefix};
use crate::sync::sync_status;

const DEBOUNCE_WINDOW: Duration = Duration::from_millis(100);
const WATCHER_CHANNEL_CAPACITY: usize = 256;
/// Backoff before the second try of a watcher that cannot start.
const RETRY_INITIAL_DELAY: Duration = Duration::from_millis(100);
/// Longest wait between two tries of a watcher that cannot start.
const RETRY_MAX_DELAY: Duration = Duration::from_secs(30);

type RegisteredRoots = BTreeMap<PathBuf, RecursiveMode>;
type WatcherFactory = Arc<
    dyn Fn(mpsc::Sender<Option<PathBuf>>, Arc<AtomicBool>) -> notify::Result<RecommendedWatcher>
        + Send
        + Sync
        + 'static,
>;

/// Spawns a background task watching the Store, local config, and native Harness files.
///
/// Watch registration completes before this function returns, so callers cannot miss a change
/// between server startup and the first flush. `notify` delivers events on its own thread.
/// Registration, canonicalization, and sync status checks run through `spawn_blocking` so the
/// Tokio worker never performs blocking I/O.
pub(crate) async fn spawn_watcher(
    paths: DaemonPaths,
    tx: crate::notify::Notifier,
    shutdown: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    spawn_watcher_with(paths, tx, shutdown, Arc::new(create_watcher)).await
}

/// Double the retry delay, up to the fixed limit.
fn next_retry_delay(delay: Duration) -> Duration {
    delay.saturating_mul(2).min(RETRY_MAX_DELAY)
}

async fn build_watcher(
    create: &WatcherFactory,
    ev_tx: &mpsc::Sender<Option<PathBuf>>,
    overflowed: &Arc<AtomicBool>,
    paths: &DaemonPaths,
) -> anyhow::Result<(RecommendedWatcher, RegisteredRoots)> {
    let create = Arc::clone(create);
    let ev_tx = ev_tx.clone();
    let overflowed = Arc::clone(overflowed);
    let paths = paths.clone();
    tokio::task::spawn_blocking(move || {
        let mut watcher = create(ev_tx, overflowed)?;
        let mut registered = RegisteredRoots::new();
        let _upgraded = sync_watches(&mut watcher, &mut registered, &paths);
        Ok::<_, notify::Error>((watcher, registered))
    })
    .await
    .map_err(anyhow::Error::from)?
    .map_err(anyhow::Error::from)
}

async fn spawn_watcher_with(
    paths: DaemonPaths,
    tx: crate::notify::Notifier,
    shutdown: CancellationToken,
    create: WatcherFactory,
) -> tokio::task::JoinHandle<()> {
    let (ev_tx, mut ev_rx) = mpsc::channel::<Option<PathBuf>>(WATCHER_CHANNEL_CAPACITY);
    let overflowed = Arc::new(AtomicBool::new(false));
    let initial = build_watcher(&create, &ev_tx, &overflowed, &paths).await;
    let (watcher, registered, recovering) = match initial {
        Ok((watcher, registered)) => (Some(watcher), registered, false),
        Err(err) => {
            tracing::warn!(?err, "failed to initialize filesystem watcher; retrying");
            (None, RegisteredRoots::new(), true)
        }
    };

    tokio::spawn(async move {
        let store_root = paths.store_root().as_path().to_path_buf();
        let mut watcher_slot = watcher;
        let mut registered = registered;
        if recovering {
            let mut delay = RETRY_INITIAL_DELAY;
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => {
                        tracing::info!("filesystem watcher retry stopped on shutdown");
                        return;
                    }
                    () = tokio::time::sleep(delay) => {}
                }
                match build_watcher(&create, &ev_tx, &overflowed, &paths).await {
                    Ok(_) if shutdown.is_cancelled() => {
                        tracing::info!("filesystem watcher retry stopped on shutdown");
                        return;
                    }
                    Ok((watcher, roots)) => {
                        watcher_slot = Some(watcher);
                        registered = roots;
                        tracing::info!("filesystem watcher recovered after retry");
                        emit_notifications_for_batch(
                            &paths,
                            &store_root,
                            BTreeSet::new(),
                            true,
                            &tx,
                        )
                        .await;
                        break;
                    }
                    Err(err) => {
                        tracing::debug!(?err, "filesystem watcher still unavailable; retrying");
                        delay = next_retry_delay(delay);
                    }
                }
            }
        }
        drop(ev_tx);

        let mut pending_paths: BTreeSet<PathBuf> = BTreeSet::new();
        let mut flush_deadline: Option<tokio::time::Instant> = None;

        loop {
            match flush_deadline {
                None => {
                    tokio::select! {
                        () = shutdown.cancelled() => break,
                        maybe_path = ev_rx.recv() => {
                            let Some(path) = maybe_path else { break };
                            pending_paths.extend(path);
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
                            pending_paths.extend(path);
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
    ev_tx: mpsc::Sender<Option<PathBuf>>,
    overflowed: Arc<AtomicBool>,
) -> notify::Result<RecommendedWatcher> {
    notify::recommended_watcher(move |res| forward_event(res, &ev_tx, &overflowed))
}

/// Queues the changed paths of one event. Runs on the `notify` thread.
/// `None` only starts a flush, for an event that has no path.
fn forward_event(
    res: notify::Result<Event>,
    ev_tx: &mpsc::Sender<Option<PathBuf>>,
    overflowed: &AtomicBool,
) {
    let Ok(event) = res else {
        return;
    };
    // The backend dropped events, so anything can have changed.
    if event.need_rescan() {
        overflowed.store(true, Ordering::Release);
        // A full channel already starts a flush.
        ev_tx.try_send(None).ok();
    } else if matches!(
        event.kind,
        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
    ) {
        for path in event.paths {
            if let Err(mpsc::error::TrySendError::Full(_)) = ev_tx.try_send(Some(path)) {
                overflowed.store(true, Ordering::Release);
            }
        }
    }
}

/// Registers the current set of watch roots and returns whether any watch was added or upgraded.
fn sync_watches(
    watcher: &mut RecommendedWatcher,
    registered: &mut RegisteredRoots,
    paths: &DaemonPaths,
) -> bool {
    let desired = desired_watches(paths);
    remove_stale_watches(watcher, registered, &desired);

    let mut changed = false;
    for (path, mode) in desired {
        if registered.get(&path) == Some(&mode) {
            continue;
        }
        changed |= register_watch(watcher, registered, path, mode);
    }

    changed
}

fn remove_stale_watches(
    watcher: &mut RecommendedWatcher,
    registered: &mut RegisteredRoots,
    desired: &RegisteredRoots,
) {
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
}

fn register_watch(
    watcher: &mut RecommendedWatcher,
    registered: &mut RegisteredRoots,
    path: PathBuf,
    mode: RecursiveMode,
) -> bool {
    if registered.contains_key(&path)
        && let Err(err) = watcher.unwatch(&path)
    {
        tracing::debug!(?err, path = %path.display(), "failed to replace watch");
    }
    match watcher.watch(&path, mode) {
        Ok(()) => {
            registered.insert(path, mode);
            true
        }
        Err(err) => {
            registered.remove(&path);
            tracing::warn!(?err, path = %path.display(), "failed to watch path");
            false
        }
    }
}

fn desired_watches(paths: &DaemonPaths) -> RegisteredRoots {
    let mut desired = RegisteredRoots::new();
    let store_root = paths.store_root().as_path();
    if store_root.is_dir() {
        insert_watch(&mut desired, store_root, RecursiveMode::Recursive);
    } else if let Some(parent) = store_root.parent() {
        insert_watch(&mut desired, parent, RecursiveMode::NonRecursive);
    }

    // Home and the nearest existing ancestors catch creation of missing native roots.
    insert_watch(&mut desired, paths.home_dir(), RecursiveMode::NonRecursive);
    insert_watch(
        &mut desired,
        paths.config_dir(),
        RecursiveMode::NonRecursive,
    );
    let native = NativeWatchPaths::from_daemon(paths);
    for root in &native.roots {
        if root.is_dir() {
            insert_watch(&mut desired, root, RecursiveMode::Recursive);
        } else if let Some(ancestor) = nearest_existing_ancestor(root) {
            insert_watch(&mut desired, ancestor, RecursiveMode::NonRecursive);
        }
    }
    for file in &native.files {
        if let Some(parent) = file.parent() {
            insert_watch(&mut desired, parent, RecursiveMode::NonRecursive);
        }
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

#[derive(Default)]
struct NativeWatchPaths {
    roots: Vec<PathBuf>,
    files: Vec<PathBuf>,
}

impl NativeWatchPaths {
    fn from_daemon(paths: &DaemonPaths) -> Self {
        let home = paths.home_dir();
        let overrides = paths.native_override_paths();
        Self {
            roots: zaino_harness::Harness::ALL
                .into_iter()
                .map(|harness| harness.native_root(home, &overrides))
                .collect(),
            files: vec![overrides.mcp_config_path],
        }
    }

    fn canonicalize(&self) -> Self {
        Self {
            roots: self
                .roots
                .iter()
                .filter_map(|path| dunce::canonicalize(path).ok())
                .collect(),
            files: self
                .files
                .iter()
                .filter_map(|path| dunce::canonicalize(path).ok())
                .collect(),
        }
    }

    fn matches(&self, path: &Path) -> bool {
        self.roots.iter().any(|root| path.starts_with(root))
            || self.files.iter().any(|file| file == path)
    }
}

async fn emit_notifications_for_batch(
    paths: &DaemonPaths,
    store_root: &Path,
    batch: BTreeSet<PathBuf>,
    full_refresh: bool,
    tx: &crate::notify::Notifier,
) {
    let mut config_paths = Vec::new();
    let mut native_paths = Vec::new();
    let mut packages_touched = full_refresh;
    let mut git_touched = full_refresh;
    let mut local_settings_touched = false;
    let local_settings_path = paths.local_settings_path();
    // Some backends (macOS FSEvents) report canonical paths while the roots stay lexical.
    let lexical_native = NativeWatchPaths::from_daemon(paths);
    let (canonical_store_root, canonical_local_settings, canonical_native) = {
        let store_root = store_root.to_path_buf();
        let config_dir = paths.config_dir().to_path_buf();
        let local_settings_rel = local_settings_path
            .strip_prefix(paths.config_dir())
            .ok()
            .map(Path::to_path_buf);
        let native = NativeWatchPaths::from_daemon(paths);
        tokio::task::spawn_blocking(move || {
            (
                dunce::canonicalize(store_root).ok(),
                dunce::canonicalize(config_dir)
                    .ok()
                    .zip(local_settings_rel)
                    .map(|(dir, rel)| dir.join(rel)),
                native.canonicalize(),
            )
        })
        .await
        .unwrap_or_else(|err| {
            tracing::warn!(
                ?err,
                "canonical path lookup failed; matching lexical paths only"
            );
            (None, None, NativeWatchPaths::default())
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
        } else if lexical_native.matches(&abs_path) || canonical_native.matches(&abs_path) {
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

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    use notify::event::Flag;
    use notify::{Event, EventKind};
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;
    use zaino_protocol::NOTIFY_CONFIG_CHANGED;

    use super::{
        RETRY_INITIAL_DELAY, RETRY_MAX_DELAY, WatcherFactory, create_watcher, forward_event,
        next_retry_delay, spawn_watcher_with,
    };
    use crate::notify::{Notifier, Outgoing};
    use crate::paths::{DaemonPaths, PathOverrides};

    fn test_paths(dir: &Path) -> anyhow::Result<DaemonPaths> {
        let paths = DaemonPaths::resolve(&PathOverrides {
            home_dir: Some(dir.to_owned()),
            store_dir: Some(dir.join(".zaino")),
            config_dir: Some(dir.join("config")),
            data_dir: Some(dir.join("data")),
            ..PathOverrides::default()
        })?;
        zaino_config::init_store(paths.store_root())?;
        Ok(paths)
    }

    async fn receive_refresh(
        events: &mut tokio::sync::broadcast::Receiver<Outgoing>,
    ) -> anyhow::Result<Outgoing> {
        loop {
            let notification = events
                .recv()
                .await
                .map_err(|err| anyhow::anyhow!("notification channel closed: {err}"))?;
            if is_full_refresh(&notification) {
                return Ok(notification);
            }
        }
    }

    fn is_full_refresh(notification: &Outgoing) -> bool {
        notification.method == NOTIFY_CONFIG_CHANGED
            && notification.params.as_ref().is_some_and(|params| {
                params["reason"] == "filesystem"
                    && params["paths"].as_array().is_some_and(Vec::is_empty)
            })
    }

    #[test]
    fn a_lost_event_queue_queues_a_full_refresh() {
        let (sender, mut queued) = mpsc::channel(1);
        let overflowed = AtomicBool::new(false);

        forward_event(Ok(Event::new(EventKind::Other)), &sender, &overflowed);
        assert!(queued.try_recv().is_err());

        let lost = Event::new(EventKind::Other).set_flag(Flag::Rescan);
        forward_event(Ok(lost), &sender, &overflowed);
        assert!(queued.try_recv().is_ok(), "nothing wakes the flush");
        assert!(overflowed.load(Ordering::Acquire));
    }

    #[test]
    fn watcher_retry_delay_grows_and_stops_at_the_limit() {
        let mut delay = RETRY_INITIAL_DELAY;
        assert_eq!(delay, Duration::from_millis(100));
        delay = next_retry_delay(delay);
        assert_eq!(delay, Duration::from_millis(200));
        delay = next_retry_delay(delay);
        assert_eq!(delay, Duration::from_millis(400));
        assert_eq!(next_retry_delay(RETRY_MAX_DELAY), RETRY_MAX_DELAY);
        assert_eq!(next_retry_delay(RETRY_MAX_DELAY / 2), RETRY_MAX_DELAY);
    }

    #[tokio::test]
    async fn a_failed_store_watcher_retries_and_sends_one_full_refresh() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = test_paths(dir.path())?;
        let notifier = Notifier::default();
        let mut events = notifier.subscribe();
        let shutdown = CancellationToken::new();
        let attempts = Arc::new(AtomicUsize::new(0));
        let factory_attempts = Arc::clone(&attempts);
        let factory: WatcherFactory = Arc::new(move |sender, overflowed| {
            let attempt = factory_attempts.fetch_add(1, Ordering::SeqCst) + 1;
            if attempt == 1 {
                Err(notify::Error::generic("no inotify instances available"))
            } else {
                create_watcher(sender, overflowed)
            }
        });

        let task = spawn_watcher_with(paths, notifier.clone(), shutdown.clone(), factory).await;
        let refresh =
            tokio::time::timeout(Duration::from_secs(5), receive_refresh(&mut events)).await??;
        assert!(is_full_refresh(&refresh));
        assert_eq!(attempts.load(Ordering::SeqCst), 2);

        tokio::time::sleep(Duration::from_millis(250)).await;
        while let Ok(notification) = events.try_recv() {
            assert!(
                !is_full_refresh(&notification),
                "a recovery must send only one full refresh"
            );
        }

        shutdown.cancel();
        task.await?;
        Ok(())
    }
}
