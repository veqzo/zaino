//! Announces changes of the Workspace list, also a branch switch outside the Daemon.
//!
//! On Linux and macOS each registered checkout has a watch on the directory of
//! its `HEAD`. Git replaces that file on each switch. On Windows a timer reads
//! the files.
//!
//! While a Client is connected, a timer also checks that each folder is still
//! there. A watch cannot do that: it follows the Git directory when the folder
//! or one of its parents is renamed, and reports nothing. Without a Client no
//! check runs.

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
use crate::workspace::{Checkout, Stamp, WorkspaceManager};

/// Windows does not rename a folder while a file or folder inside it is open,
/// and a watch keeps its directory open. A timer holds nothing between two
/// passes. The interval is that of the list poll that the watch replaced.
const HEAD_INTERVAL: Duration = Duration::from_secs(2);

/// A Client sees a missing folder within 5 s.
const FOLDER_INTERVAL: Duration = Duration::from_secs(4);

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
    fn unwatch(&mut self, id: &str) {
        if let Some((dir, _)) = self.watched.remove(id) {
            // Git removes the directory of an archived worktree itself.
            if let Err(err) = self.watcher.unwatch(&dir) {
                tracing::debug!(%err, path = %dir.display(), "failed to remove HEAD watch");
            }
        }
    }

    /// Watches new checkouts and drops removed or missing ones. The watch starts before the
    /// first read, so no switch gets lost.
    fn sync(&mut self, workspaces: &WorkspaceManager, programs: &ProgramTable) {
        let Ok(checkouts) = workspaces.checkouts() else {
            return;
        };
        let removed: Vec<String> = self
            .watched
            .keys()
            .filter(|id| {
                !checkouts
                    .iter()
                    .any(|checkout| &checkout.id == *id && !checkout.missing)
            })
            .cloned()
            .collect();
        for id in removed {
            self.unwatch(&id);
        }
        for checkout in checkouts {
            if checkout.missing || self.watched.contains_key(&checkout.id) {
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
    dirs.retain(|id, _| {
        checkouts
            .iter()
            .any(|checkout| &checkout.id == id && !checkout.missing)
    });
    // The HEAD at a missing path belongs to no registered checkout.
    for checkout in checkouts.into_iter().filter(|checkout| !checkout.missing) {
        let dir = dirs
            .entry(checkout.id.clone())
            .or_insert_with(|| checkout.git_dir(programs));
        if let Some(dir) = dir {
            refresh(workspaces, programs, dir, &checkout);
        }
    }
}

/// Records which folders are missing. It starts Git only for a new or changed
/// stamp and for a missing folder. Returns the IDs where another folder took the
/// place of the last one, so their `HEAD` watch is old.
fn check_folders(
    seen: &mut BTreeMap<String, Stamp>,
    workspaces: &WorkspaceManager,
    programs: &ProgramTable,
) -> Vec<String> {
    let Ok(checkouts) = workspaces.checkouts() else {
        return Vec::new();
    };
    seen.retain(|id, _| checkouts.iter().any(|checkout| &checkout.id == id));
    let mut replaced = Vec::new();
    for checkout in checkouts {
        let stamp = checkout.stamp();
        let same = seen.get(&checkout.id).map(|last| *last == stamp);
        if !checkout.missing && same == Some(true) {
            continue;
        }
        workspaces.set_missing(&checkout.id, checkout.check_folder(programs).is_err());
        if same == Some(false) {
            replaced.push(checkout.id.clone());
        }
        seen.insert(checkout.id, stamp);
    }
    replaced
}

/// What woke the task.
enum Wake {
    Registry,
    Tick,
    Head(Option<PathBuf>),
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
fn timer_for(clients: usize, source: HeadSource) -> Option<Interval> {
    let period = match source {
        HeadSource::Watch => FOLDER_INTERVAL,
        HeadSource::Timer => HEAD_INTERVAL,
    };
    (clients > 0).then(|| {
        let mut timer = tokio::time::interval(period);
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
        let mut seen = BTreeMap::new();
        let mut timer = None;
        loop {
            let wake = tokio::select! {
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
                    Wake::Registry
                }
                Ok(()) = clients.changed() => {
                    // The first tick of a new timer serves a new Client at once.
                    timer = timer_for(*clients.borrow_and_update(), source);
                    if let Some(Heads::Timer(dirs)) = &mut heads {
                        dirs.retain(|_, dir| dir.is_some());
                    }
                    continue;
                }
                () = tick(&mut timer) => Wake::Tick,
                Some(dir) = heads_changed.recv() => Wake::Head(dir),
            };
            let mut current = heads.take();
            let mut stamps = std::mem::take(&mut seen);
            let workspaces = Arc::clone(&workspaces);
            let programs = programs.clone();
            let done = tokio::task::spawn_blocking(move || {
                // A registry change also records the stamp of a new Workspace.
                let replaced = match wake {
                    Wake::Tick | Wake::Registry => {
                        check_folders(&mut stamps, &workspaces, &programs)
                    }
                    Wake::Head(_) => Vec::new(),
                };
                match (&mut current, wake) {
                    (Some(Heads::Watch(watches)), Wake::Head(dir)) => {
                        watches.head_changed(&workspaces, &programs, dir.as_deref());
                    }
                    (Some(Heads::Watch(watches)), wake) => {
                        for id in &replaced {
                            watches.unwatch(id);
                        }
                        // A tick without a replaced folder leaves the watches alone.
                        if matches!(wake, Wake::Registry) || !replaced.is_empty() {
                            watches.sync(&workspaces, &programs);
                        }
                    }
                    (Some(Heads::Timer(dirs)), _) => {
                        dirs.retain(|id, _| !replaced.contains(id));
                        read_heads(dirs, &workspaces, &programs);
                    }
                    (None, _) => {}
                }
                (current, stamps)
            })
            .await;
            match done {
                Ok((current, stamps)) => (heads, seen) = (current, stamps),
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
