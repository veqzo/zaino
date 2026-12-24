//! Announces changes of the Workspace list, also a branch switch outside the Daemon.
//!
//! Each registered checkout has a watch on the directory of its `HEAD`. Git
//! replaces that file on each switch. There is no timer.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::notify::Notifier;
use crate::programs::ProgramTable;
use crate::workspace::{Checkout, WorkspaceManager};

struct Heads {
    watcher: RecommendedWatcher,
    /// Git directory and checkout for each Workspace ID.
    watched: BTreeMap<String, (PathBuf, Checkout)>,
}

impl Heads {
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
) -> tokio::task::JoinHandle<()> {
    // Subscribe here, so no change between this call and the task gets lost.
    let mut registry = workspaces.subscribe_changes();
    let (sender, mut heads_changed) = mpsc::unbounded_channel();
    let watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
        let Ok(event) = event else {
            return;
        };
        for dir in changed_heads(&event) {
            // The receiver is gone only when the Daemon stops.
            drop(sender.send(dir));
        }
    });
    tokio::spawn(async move {
        let mut heads = match watcher {
            Ok(watcher) => Some(Heads {
                watcher,
                watched: BTreeMap::new(),
            }),
            Err(err) => {
                tracing::warn!(%err, "cannot watch Git HEAD; branch names can be old");
                None
            }
        };
        loop {
            // `None` is a change of the registry.
            let changed = tokio::select! {
                () = shutdown.cancelled() => break,
                changed = registry.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    notifications.lists_changed();
                    None
                }
                Some(changed) = heads_changed.recv() => Some(changed),
            };
            let Some(mut current) = heads.take() else {
                continue;
            };
            let workspaces = Arc::clone(&workspaces);
            let programs = programs.clone();
            let done = tokio::task::spawn_blocking(move || {
                match changed {
                    Some(dir) => current.head_changed(&workspaces, &programs, dir.as_deref()),
                    None => current.sync(&workspaces, &programs),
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
