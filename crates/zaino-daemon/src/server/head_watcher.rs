//! Announces changes of the Workspace list, also a branch switch outside the Daemon.
//!
//! On Linux and macOS each registered checkout has a watch on the directory of
//! its `HEAD`. Git replaces that file on each switch. On Windows a timer reads
//! the files.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc;
use tokio::time::{Interval, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use crate::notify::Notifier;
use crate::programs::ProgramTable;
use crate::workspace::{Checkout, WorkspaceManager};

/// Windows does not rename a folder while a file or folder inside it is open,
/// and a watch keeps its directory open. A timer holds nothing between two
/// passes. The interval is that of the list poll that the watch replaced.
const HEAD_INTERVAL: Duration = Duration::from_secs(2);

/// How the Daemon learns of a new `HEAD`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum HeadSource {
    Watch,
    Timer,
}

impl HeadSource {
    pub(super) const NATIVE: Self = if cfg!(windows) {
        Self::Timer
    } else {
        Self::Watch
    };
}

struct Watches {
    watcher: RecommendedWatcher,
    /// Git directory and checkout for each Workspace ID.
    watched: BTreeMap<String, (PathBuf, Checkout)>,
}

impl Watches {
    /// Watches new checkouts and drops removed ones. The watch starts before the
    /// first read, so no switch gets lost.
    fn sync(&mut self, workspaces: &WorkspaceManager, programs: &ProgramTable) {
        let Ok(checkouts) = workspaces.checkouts() else {
            return;
        };
        let removed: Vec<String> = self
            .watched
            .keys()
            .filter(|id| !checkouts.iter().any(|checkout| &checkout.id == *id))
            .cloned()
            .collect();
        for id in removed {
            if let Some((dir, _)) = self.watched.remove(&id) {
                // Git removes the directory of an archived worktree itself.
                if let Err(err) = self.watcher.unwatch(&dir) {
                    tracing::debug!(%err, path = %dir.display(), "failed to remove HEAD watch");
                }
            }
        }
        for checkout in checkouts {
            if self.watched.contains_key(&checkout.id) {
                continue;
            }
            let Some(dir) = checkout.git_dir(programs) else {
                continue;
            };
            if let Err(err) = self.watcher.watch(&dir, RecursiveMode::NonRecursive) {
                tracing::warn!(%err, path = %dir.display(), "failed to watch Git HEAD");
                continue;
            }
            refresh(workspaces, programs, &dir, &checkout);
            self.watched.insert(checkout.id.clone(), (dir, checkout));
        }
    }

    /// Reads the branch of the checkouts in `dir`, or of all checkouts.
    fn head_changed(
        &self,
        workspaces: &WorkspaceManager,
        programs: &ProgramTable,
        dir: Option<&Path>,
    ) {
        for (watched, checkout) in self.watched.values() {
            if dir.is_none_or(|dir| watched == dir) {
                refresh(workspaces, programs, watched, checkout);
            }
        }
    }
}

enum Heads {
    Watch(Watches),
    /// Git directory for each Workspace ID, `None` when it has none. Git
    /// resolves it only once.
    Timer(BTreeMap<String, Option<PathBuf>>),
}

/// One timer pass. It reads the `HEAD` of each checkout and keeps no file open.
fn read_heads(
    dirs: &mut BTreeMap<String, Option<PathBuf>>,
    workspaces: &WorkspaceManager,
    programs: &ProgramTable,
) {
    let Ok(checkouts) = workspaces.checkouts() else {
        return;
    };
    dirs.retain(|id, _| checkouts.iter().any(|checkout| &checkout.id == id));
    for checkout in checkouts {
        let dir = dirs
            .entry(checkout.id.clone())
            .or_insert_with(|| checkout.git_dir(programs));
        if let Some(dir) = dir {
            refresh(workspaces, programs, dir, &checkout);
        }
    }
}

/// Waits for the next pass, or for ever without a timer.
async fn tick(timer: &mut Option<Interval>) {
    match timer {
        Some(timer) => {
            timer.tick().await;
        }
        None => std::future::pending().await,
    }
}

/// The first tick of a new timer is immediate.
fn timer_for(clients: usize) -> Option<Interval> {
    (clients > 0).then(|| {
        let mut timer = tokio::time::interval(HEAD_INTERVAL);
        timer.set_missed_tick_behavior(MissedTickBehavior::Delay);
        timer
    })
}

fn refresh(
    workspaces: &WorkspaceManager,
    programs: &ProgramTable,
    git_dir: &Path,
    checkout: &Checkout,
) {
    // Git removes `HEAD` with an archived worktree.
    if let Ok(branch) = checkout.branch(programs, git_dir)
        && let Err(err) = workspaces.set_branch(&checkout.id, branch)
    {
        tracing::warn!(%err, "failed to record the Workspace branch");
    }
}

/// The Git directories to read again after an event. `None` means all of them.
fn changed_heads(event: &Event) -> Vec<Option<PathBuf>> {
    // A full event queue drops events, so each HEAD can have changed.
    if event.need_rescan() {
        return vec![None];
    }
    if !matches!(
        event.kind,
        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
    ) {
        return Vec::new();
    }
    event
        .paths
        .iter()
        .filter(|path| path.file_name().is_some_and(|name| name == "HEAD"))
        .filter_map(|path| path.parent().map(|dir| Some(dir.to_owned())))
        .collect()
}

pub(super) fn spawn(
    workspaces: Arc<WorkspaceManager>,
    programs: ProgramTable,
    notifications: Notifier,
    shutdown: CancellationToken,
    source: HeadSource,
) -> tokio::task::JoinHandle<()> {
    // Subscribe here, so no change between this call and the task gets lost.
    let mut registry = workspaces.subscribe_changes();
    let mut clients = notifications.clients();
    let (sender, mut heads_changed) = mpsc::unbounded_channel();
    let heads = match source {
        HeadSource::Watch => {
            notify::recommended_watcher(move |event: notify::Result<Event>| {
                let Ok(event) = event else {
                    return;
                };
                for dir in changed_heads(&event) {
                    // The receiver is gone only when the Daemon stops.
                    drop(sender.send(dir));
                }
            })
            .inspect_err(|err| {
                tracing::warn!(%err, "cannot watch Git HEAD; branch names can be old");
            })
            .ok()
            .map(|watcher| {
                Heads::Watch(Watches {
                    watcher,
                    watched: BTreeMap::new(),
                })
            })
        }
        HeadSource::Timer => Some(Heads::Timer(BTreeMap::new())),
    };
    tokio::spawn(async move {
        let mut heads = heads;
        let mut timer = None;
        loop {
            // `None` is a change of the registry or a pass of the timer.
            let changed = tokio::select! {
                () = shutdown.cancelled() => break,
                changed = registry.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    notifications.lists_changed();
                    // The timer picks up a new checkout with its next pass.
                    if let Some(Heads::Timer(dirs)) = &mut heads {
                        dirs.retain(|_, dir| dir.is_some());
                        continue;
                    }
                    None
                }
                Ok(()) = clients.changed(), if source == HeadSource::Timer => {
                    // A new timer also gives a new Client the branches at once.
                    timer = timer_for(*clients.borrow_and_update());
                    if let Some(Heads::Timer(dirs)) = &mut heads {
                        dirs.retain(|_, dir| dir.is_some());
                    }
                    continue;
                }
                () = tick(&mut timer) => None,
                Some(changed) = heads_changed.recv() => Some(changed),
            };
            let Some(mut current) = heads.take() else {
                continue;
            };
            let workspaces = Arc::clone(&workspaces);
            let programs = programs.clone();
            let done = tokio::task::spawn_blocking(move || {
                match (&mut current, changed) {
                    (Heads::Watch(watches), Some(dir)) => {
                        watches.head_changed(&workspaces, &programs, dir.as_deref());
                    }
                    (Heads::Watch(watches), None) => watches.sync(&workspaces, &programs),
                    (Heads::Timer(dirs), _) => read_heads(dirs, &workspaces, &programs),
                }
                current
            })
            .await;
            match done {
                Ok(current) => heads = Some(current),
                Err(err) => tracing::warn!(%err, "Git HEAD watcher task failed"),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use notify::event::Flag;
    use notify::{Event, EventKind};

    use super::changed_heads;

    #[test]
    fn a_queue_overflow_reads_all_checkouts_again() {
        let overflow = Event::new(EventKind::Other).set_flag(Flag::Rescan);
        assert_eq!(changed_heads(&overflow), [None]);
        assert_eq!(changed_heads(&Event::new(EventKind::Other)).len(), 0);
    }
}
