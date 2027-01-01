//! Keeps shared native login links intact while a Harness refreshes its login.
//!
//! A Harness can save a refreshed login by replacing the file path instead of
//! writing through it. That turns the Session's symlink into a private regular
//! file. The relay then publishes the private copy to the shared login only if no
//! other writer changed the shared file since the link was last aligned, and
//! restores the symlink in every case. A changed shared file means that the main
//! installation, another Session or a new sign-in wrote it, so the copy is dropped
//! and that Session never publishes again: its process may still hold the old
//! account in memory. The relay refuses to act through a symlinked directory
//! inside the Session.
//!
//! Only Unix plans links today (Linux file login). Windows and macOS share the OS
//! keyring and get no links.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context as _, ensure};
use notify::event::{AccessKind, AccessMode};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use zaino_harness::CredentialLink;

/// Delay before the next pass when no filesystem event announces it: after a failed
/// pass, or without a filesystem watch. This poll stays so that the relay recovers
/// from a full disk, an exhausted watch limit or a refused directory. It also
/// covers a sign-in while the directory of the shared login does not exist yet,
/// because nothing there can be watched.
pub(super) const RELAY_RETRY: Duration = Duration::from_secs(1);

/// Quiet time after an event, so that a save in several steps is complete.
const SETTLE: Duration = Duration::from_millis(100);
/// Longest time that further events can delay a pass.
const MAX_SETTLE: Duration = Duration::from_millis(500);

/// Upper bound for a private login copy that may be published.
#[cfg_attr(not(unix), expect(dead_code, reason = "links are Unix-only"))]
const MAX_COPY_BYTES: u64 = 64 * 1024;

/// Identity of a watched directory so replaced directories are re-watched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DirectoryIdentity {
    dev: u64,
    ino: u64,
}

/// Identity of the shared login file, used as the compare-and-swap token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    dev: u64,
    ino: u64,
    len: u64,
    mtime: i64,
    mtime_nsec: i64,
}

/// Result of one repair pass over a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(unix), expect(dead_code, reason = "links are Unix-only"))]
pub(super) enum Repair {
    /// The link still points at the shared login.
    Intact,
    /// A missing or foreign entry was replaced by the link.
    Restored,
    /// The private copy replaced the shared login, then the link was restored.
    Published,
    /// The private copy was removed without publishing, then the link was restored.
    Discarded,
}

/// One credential link and the shared file identity it was last aligned with.
pub(super) struct RelayedLink {
    root: PathBuf,
    link: CredentialLink,
    /// `None` after a restart: an unknown baseline never publishes.
    baseline: Option<FileIdentity>,
    /// Set when another writer changed the shared login during this process's
    /// lifetime. The process may still hold the old login in memory, for example
    /// an account the user signed out of, so it never publishes again.
    diverged: bool,
    failing: bool,
    discard_logged: bool,
}

impl RelayedLink {
    fn new(root: &Path, link: CredentialLink) -> Self {
        Self {
            root: root.to_owned(),
            link,
            baseline: None,
            diverged: false,
            failing: false,
            discard_logged: false,
        }
    }

    /// Installs a new link in a fresh Session directory.
    pub(super) fn install(root: &Path, link: CredentialLink) -> anyhow::Result<Self> {
        ensure_inside(root, &link.destination)?;
        super::config::validate_login_file(&link.source)?;
        install_link(Self::new(root, link))
    }

    /// Aligns an existing Session directory before reuse. A private copy left by a
    /// stopped process has an unknown baseline, so it is discarded, never published.
    pub(super) fn resume(root: &Path, link: CredentialLink) -> anyhow::Result<(Self, Repair)> {
        ensure_inside(root, &link.destination)?;
        let mut relayed = Self::new(root, link);
        relayed.create_parent()?;
        let repair = relayed.repair()?;
        Ok((relayed, repair))
    }

    /// Creates the link's parent without following a symlinked directory.
    fn create_parent(&self) -> anyhow::Result<()> {
        imp::ensure_real_dirs(&self.root, &self.link.destination, true)?;
        crate::paths::create_private_dir_all(
            self.link
                .destination
                .parent()
                .context("missing credential link parent")?,
        )?;
        imp::ensure_real_dirs(&self.root, &self.link.destination, false)?;
        Ok(())
    }

    /// Restores the link and publishes a private copy when the compare-and-swap allows it.
    pub(super) fn repair(&mut self) -> std::io::Result<Repair> {
        imp::repair(self)
    }

    /// Whether the relay still has to see the shared login appear. Without a
    /// baseline, a later refresh by the Harness would be dropped.
    fn awaits_sign_in(&self) -> bool {
        self.baseline.is_none() && !self.diverged
    }

    fn shared_directory(&self) -> Option<&Path> {
        self.link.source.parent()
    }

    fn repair_logged(&mut self) {
        let result = self.repair();
        let path = self.link.destination.display();
        match &result {
            Ok(Repair::Restored) => log_repair_restored(&path),
            Ok(Repair::Published) => log_repair_published(&path),
            Ok(Repair::Discarded) => self.log_repair_discarded(&path),
            Err(error) => self.log_repair_error(error, &path),
            Ok(Repair::Intact) => {}
        }
        self.failing = result.is_err();
        self.discard_logged |= matches!(result, Ok(Repair::Discarded));
    }

    fn log_repair_discarded(&self, path: &std::path::Display<'_>) {
        // Inform once per Session; a Harness that keeps saving logs at debug.
        if self.discard_logged {
            tracing::debug!(%path, "dropped Session login copy");
        } else {
            tracing::info!(
                %path,
                "dropped Session login copy because the shared login changed or the copy was invalid"
            );
        }
    }

    fn log_repair_error(&self, error: &std::io::Error, path: &std::path::Display<'_>) {
        // Warn once per failure streak; the next pass retries.
        if !self.failing {
            tracing::warn!(%error, %path, "failed to relay Session login link");
        }
    }
}

fn log_repair_restored(path: &std::path::Display<'_>) {
    tracing::debug!(%path, "restored Session login link");
}

fn log_repair_published(path: &std::path::Display<'_>) {
    tracing::info!(%path, "published refreshed Session login to the shared login");
}

fn ensure_inside(root: &Path, destination: &Path) -> anyhow::Result<()> {
    let relative = destination.strip_prefix(root)?;
    ensure!(
        relative
            .components()
            .all(|part| matches!(part, Component::Normal(_))),
        "invalid Session credential link path"
    );
    Ok(())
}

#[cfg(unix)]
fn install_link(mut relayed: RelayedLink) -> anyhow::Result<RelayedLink> {
    relayed.create_parent()?;
    // Take the baseline before the link exists, so a refresh racing the install
    // compares against the file this Session first saw.
    relayed.baseline = imp::shared_identity(&relayed.link.source)?;
    std::os::unix::fs::symlink(
        std::path::absolute(&relayed.link.source)?,
        &relayed.link.destination,
    )?;
    Ok(relayed)
}

#[cfg(not(unix))]
fn install_link(relayed: RelayedLink) -> anyhow::Result<RelayedLink> {
    drop(relayed);
    anyhow::bail!("native credential links are unsupported on this platform")
}

#[cfg(unix)]
mod imp {
    use std::io::{ErrorKind, Read as _};
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    use std::path::Path;

    use zaino_harness::FilePermissions;

    use super::{DirectoryIdentity, FileIdentity, MAX_COPY_BYTES, RelayedLink, Repair};
    use crate::generate::atomic_write::write_bytes_atomic_nofollow;

    /// Fails unless every directory between the Session root and the link's
    /// parent is a real directory. A symlinked directory would point the link
    /// path, and so the relink, at the shared login itself.
    pub(super) fn ensure_real_dirs(
        root: &Path,
        destination: &Path,
        allow_missing: bool,
    ) -> std::io::Result<()> {
        let parent = destination
            .parent()
            .ok_or_else(|| std::io::Error::other("missing credential link parent"))?;
        let relative = parent
            .strip_prefix(root)
            .map_err(|_| std::io::Error::other("credential link outside the Session"))?;
        let mut current = root.to_path_buf();
        for part in relative.components() {
            current.push(part);
            match std::fs::symlink_metadata(&current) {
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => {
                    return Err(std::io::Error::other(
                        "Session login directory is not a real directory; leaving it unchanged",
                    ));
                }
                Err(error) if allow_missing && error.kind() == ErrorKind::NotFound => {
                    return Ok(());
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    pub(super) fn repair(relayed: &mut RelayedLink) -> std::io::Result<Repair> {
        ensure_real_dirs(&relayed.root, &relayed.link.destination, false)?;
        let destination = &relayed.link.destination;
        let source = std::path::absolute(&relayed.link.source)?;
        let meta = match std::fs::symlink_metadata(destination) {
            Ok(meta) => Some(meta),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        match meta {
            Some(meta)
                if meta.file_type().is_symlink() && std::fs::read_link(destination)? == source =>
            {
                if relayed.baseline.is_none() {
                    relayed.baseline = shared_identity(&source)?;
                }
                Ok(Repair::Intact)
            }
            Some(meta) if meta.is_file() => {
                let published = match publishable(relayed, &source, &meta)? {
                    Some(bytes) => {
                        write_bytes_atomic_nofollow(&source, &bytes, FilePermissions::UserOnly)?;
                        true
                    }
                    None => false,
                };
                relink(relayed, &source)?;
                Ok(if published {
                    Repair::Published
                } else {
                    Repair::Discarded
                })
            }
            Some(meta) if meta.is_dir() => Err(std::io::Error::other(
                "Session login path is a directory; leaving it unchanged",
            )),
            _ => {
                relink(relayed, &source)?;
                Ok(Repair::Restored)
            }
        }
    }

    /// Returns the copy's bytes only if publishing it cannot overwrite another writer.
    fn publishable(
        relayed: &mut RelayedLink,
        source: &Path,
        meta: &std::fs::Metadata,
    ) -> std::io::Result<Option<Vec<u8>>> {
        let Some(baseline) = relayed.baseline else {
            return Ok(None);
        };
        if relayed.diverged || !unchanged(relayed, source, baseline)? {
            return Ok(None);
        }
        // A hard link to the shared login is not a private copy.
        if (meta.dev(), meta.ino()) == (baseline.dev, baseline.ino) {
            return Ok(None);
        }
        let destination = &relayed.link.destination;
        let owner = std::fs::symlink_metadata(
            destination
                .parent()
                .ok_or_else(|| std::io::Error::other("missing credential link parent"))?,
        )?
        .uid();
        if meta.uid() != owner
            || meta.mode() & 0o077 != 0
            || meta.len() == 0
            || meta.len() > MAX_COPY_BYTES
        {
            return Ok(None);
        }
        // O_NONBLOCK keeps a FIFO swapped in after the lstat from blocking the open.
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(destination)?;
        let opened = file.metadata()?;
        // The path may have changed between lstat and open.
        if (opened.dev(), opened.ino()) != (meta.dev(), meta.ino()) || !opened.is_file() {
            return Ok(None);
        }
        let mut bytes = Vec::new();
        file.take(MAX_COPY_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_COPY_BYTES || !(relayed.link.accepts)(&bytes) {
            return Ok(None);
        }
        // Re-check right before the write to keep the race window minimal.
        if !unchanged(relayed, source, baseline)? {
            return Ok(None);
        }
        Ok(Some(bytes))
    }

    /// Compares the shared login with the baseline and remembers a divergence.
    fn unchanged(
        relayed: &mut RelayedLink,
        source: &Path,
        baseline: FileIdentity,
    ) -> std::io::Result<bool> {
        let unchanged = shared_identity(source)? == Some(baseline);
        relayed.diverged |= !unchanged;
        Ok(unchanged)
    }

    /// Atomically replaces the destination with a link and adopts the current baseline.
    #[expect(
        clippy::disallowed_methods,
        reason = "The login relay swaps a symbolic link, not a file"
    )]
    fn relink(relayed: &mut RelayedLink, source: &Path) -> std::io::Result<()> {
        let destination = &relayed.link.destination;
        let parent = destination
            .parent()
            .ok_or_else(|| std::io::Error::other("missing credential link parent"))?;
        let mut suffix = [0_u8; 8];
        getrandom::fill(&mut suffix).map_err(|_| std::io::Error::other("no randomness"))?;
        let temp = parent.join(format!(".zaino-link-{:016x}", u64::from_ne_bytes(suffix)));
        std::os::unix::fs::symlink(source, &temp)?;
        if let Err(error) = std::fs::rename(&temp, destination) {
            drop(std::fs::remove_file(&temp));
            return Err(error);
        }
        relayed.baseline = shared_identity(source)?;
        Ok(())
    }

    pub(super) fn directory_identity(path: &Path) -> Option<DirectoryIdentity> {
        let meta = std::fs::symlink_metadata(path).ok()?;
        meta.is_dir().then_some(DirectoryIdentity {
            dev: meta.dev(),
            ino: meta.ino(),
        })
    }

    /// Identity of the shared login, or `None` if it is missing or not a regular file.
    pub(super) fn shared_identity(source: &Path) -> std::io::Result<Option<FileIdentity>> {
        match std::fs::symlink_metadata(source) {
            Ok(meta) if meta.is_file() => Ok(Some(FileIdentity {
                dev: meta.dev(),
                ino: meta.ino(),
                len: meta.len(),
                mtime: meta.mtime(),
                mtime_nsec: meta.mtime_nsec(),
            })),
            Ok(_) => Ok(None),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }
}

#[cfg(not(unix))]
mod imp {
    use std::path::Path;

    use super::{DirectoryIdentity, RelayedLink, Repair};

    pub(super) fn directory_identity(path: &Path) -> Option<DirectoryIdentity> {
        let meta = std::fs::symlink_metadata(path).ok()?;
        meta.is_dir()
            .then_some(DirectoryIdentity { dev: 0, ino: 0 })
    }

    pub(super) fn ensure_real_dirs(_: &Path, _: &Path, _: bool) -> std::io::Result<()> {
        Err(std::io::Error::other(
            "native credential links are unsupported on this platform",
        ))
    }

    pub(super) fn repair(_: &mut RelayedLink) -> std::io::Result<Repair> {
        Err(std::io::Error::other(
            "native credential links are unsupported on this platform",
        ))
    }
}

/// Background repair of a live Session's links. Dropping it stops the task
/// without a final pass; [`CredentialRelay::stop`] runs one final pass.
pub(super) struct CredentialRelay {
    cancel: CancellationToken,
    finish: Arc<AtomicBool>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl CredentialRelay {
    /// Starts the relay, or returns `None` when the Session has no links.
    pub(super) fn start(links: Vec<RelayedLink>, retry: Duration) -> Option<Self> {
        if links.is_empty() {
            return None;
        }
        let cancel = CancellationToken::new();
        let finish = Arc::new(AtomicBool::new(false));
        let task = tokio::spawn(run(links, retry, cancel.clone(), Arc::clone(&finish)));
        Some(Self {
            cancel,
            finish,
            task: Some(task),
        })
    }

    /// Stops the relay after one final pass. Call it after the Session process exited.
    pub(super) async fn stop(mut self) {
        self.finish.store(true, Ordering::Release);
        self.cancel.cancel();
        if let Some(task) = self.task.take()
            && let Err(error) = task.await
        {
            tracing::warn!(%error, "Session login relay task failed");
        }
    }
}

impl Drop for CredentialRelay {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

async fn run(
    links: Vec<RelayedLink>,
    retry: Duration,
    cancel: CancellationToken,
    finish: Arc<AtomicBool>,
) {
    // One queued signal is enough: each pass reads the present state.
    let (changed_tx, mut changed) = mpsc::channel(1);
    let mut relayed = Relayed {
        links,
        watch: None,
        watched: HashMap::new(),
        watching: false,
    };
    // The first pass also covers changes made before the watch existed.
    relayed = relayed.pass(Some(changed_tx)).await;
    loop {
        let timed = !relayed.watching || relayed.links.iter().any(|link| link.failing);
        tokio::select! {
            () = cancel.cancelled() => break,
            () = tokio::time::sleep(retry), if timed => {}
            Some(()) = changed.recv(), if !timed => settle(&mut changed).await,
        }
        relayed = relayed.pass(None).await;
    }
    if finish.load(Ordering::Acquire) {
        relayed.pass(None).await;
    }
}

async fn settle(changed: &mut mpsc::Receiver<()>) {
    let limit = tokio::time::Instant::now() + MAX_SETTLE;
    while tokio::time::Instant::now() < limit {
        let quiet = limit.min(tokio::time::Instant::now() + SETTLE);
        if tokio::time::timeout_at(quiet, changed.recv())
            .await
            .is_err()
        {
            break;
        }
    }
}

struct Relayed {
    links: Vec<RelayedLink>,
    watch: Option<RecommendedWatcher>,
    watched: HashMap<PathBuf, DirectoryIdentity>,
    /// Whether every directory that can change what a pass does is watched.
    watching: bool,
}

impl Relayed {
    /// Watches the link directories, then repairs. In that order no change is lost.
    async fn pass(mut self, create: Option<mpsc::Sender<()>>) -> Self {
        match tokio::task::spawn_blocking(move || {
            if let Some(changed) = create {
                self.watch = create_watch(&self.links, changed);
                self.watched.clear();
            }
            self.watching = if let Some(watch) = &mut self.watch {
                watch_and_repair(watch, &mut self.watched, &mut self.links)
            } else {
                self.links.iter_mut().for_each(RelayedLink::repair_logged);
                false
            };
            self
        })
        .await
        {
            Ok(relayed) => relayed,
            Err(error) => {
                tracing::warn!(%error, "Session login relay pass failed");
                Self {
                    links: Vec::new(),
                    watch: None,
                    watched: HashMap::new(),
                    watching: false,
                }
            }
        }
    }
}

/// The directories from the Session root down to the link's parent. Watched in
/// this order, a directory replaced between two watches still raises an event in
/// its parent.
fn link_directories(link: &RelayedLink) -> impl Iterator<Item = &Path> {
    let mut directories: Vec<_> = link
        .link
        .destination
        .ancestors()
        .skip(1)
        .take_while(|directory| directory.starts_with(&link.root))
        .collect();
    directories.reverse();
    directories.into_iter()
}

fn create_watch(links: &[RelayedLink], changed: mpsc::Sender<()>) -> Option<RecommendedWatcher> {
    let names: HashSet<OsString> = links
        .iter()
        .flat_map(|link| {
            [link.link.destination.as_path(), link.link.source.as_path()]
                .into_iter()
                .chain(link.shared_directory())
                .chain(link_directories(link))
        })
        .filter_map(|path| path.file_name().map(OsStr::to_owned))
        .collect();
    notify::recommended_watcher(move |event: notify::Result<Event>| {
        // The Harness writes other files beside its login; those need no pass.
        let relevant = event.map_or(true, |event| {
            let read_only = matches!(
                event.kind,
                EventKind::Access(kind) if kind != AccessKind::Close(AccessMode::Write)
            );
            event.need_rescan()
                || !read_only
                    && event
                        .paths
                        .iter()
                        .any(|path| path.file_name().is_some_and(|name| names.contains(name)))
        });
        if relevant {
            // A full channel already holds a signal.
            changed.try_send(()).ok();
        }
    })
    .inspect_err(|error| tracing::warn!(%error, "failed to watch Session login links"))
    .ok()
}

fn ensure_watched(
    watch: &mut RecommendedWatcher,
    watched: &mut HashMap<PathBuf, DirectoryIdentity>,
    directory: &Path,
) -> bool {
    let Some(identity) = imp::directory_identity(directory) else {
        return false;
    };
    if watched.get(directory) == Some(&identity) {
        return true;
    }
    if watched.remove(directory).is_some() {
        watch.unwatch(directory).ok();
    }
    if watch.watch(directory, RecursiveMode::NonRecursive).is_ok() {
        watched.insert(directory.to_path_buf(), identity);
        true
    } else {
        false
    }
}

/// Watches, then repairs, and returns whether the watches cover the next change.
///
/// The directory of a shared login stays watched only while a link awaits a
/// sign-in: the Harness writes other files there, and each one wakes the Daemon.
fn watch_and_repair(
    watch: &mut RecommendedWatcher,
    watched: &mut HashMap<PathBuf, DirectoryIdentity>,
    links: &mut [RelayedLink],
) -> bool {
    let mut watching = true;
    let mut unwatched_shared = HashSet::new();
    for link in links.iter().filter(|link| link.awaits_sign_in()) {
        if let Some(directory) = link.shared_directory()
            && !ensure_watched(watch, watched, directory)
        {
            unwatched_shared.insert(directory.to_path_buf());
        }
    }
    // Re-watch only when a directory's identity changes: churning unchanged watches
    // restarts macOS FSEventStream with SinceNow and drops concurrent events.
    let link_dirs: HashSet<PathBuf> = links
        .iter()
        .flat_map(link_directories)
        .map(Path::to_path_buf)
        .collect();
    for directory in links.iter().flat_map(link_directories) {
        if imp::directory_identity(directory).is_some() {
            watching &= ensure_watched(watch, watched, directory);
        } else if watched.remove(directory).is_some() {
            watch.unwatch(directory).ok();
        }
    }
    links.iter_mut().for_each(RelayedLink::repair_logged);

    let awaited: HashSet<PathBuf> = links
        .iter()
        .filter(|link| link.awaits_sign_in())
        .filter_map(RelayedLink::shared_directory)
        .map(Path::to_path_buf)
        .collect();
    let mut watch_set_changed = false;
    for directory in &awaited {
        if !watched.contains_key(directory) {
            if ensure_watched(watch, watched, directory) {
                watch_set_changed = true;
            } else {
                unwatched_shared.insert(directory.clone());
            }
        }
    }
    for directory in links.iter().filter_map(RelayedLink::shared_directory) {
        if !awaited.contains(directory)
            && !link_dirs.contains(directory)
            && watched.remove(directory).is_some()
        {
            watch.unwatch(directory).ok();
            watch_set_changed = true;
        }
    }
    if watch_set_changed {
        links.iter_mut().for_each(RelayedLink::repair_logged);
    }

    watching
        && links
            .iter()
            .filter(|link| link.awaits_sign_in())
            .filter_map(RelayedLink::shared_directory)
            .all(|directory| {
                !unwatched_shared.contains(directory) && watched.contains_key(directory)
            })
}

/// Aligns the links of an idle Session directory, for example after a Daemon crash.
pub(super) fn sweep(root: &Path, links: Vec<CredentialLink>) {
    for link in links {
        let path: PathBuf = link.destination.clone();
        if !path.parent().is_some_and(Path::exists) {
            continue;
        }
        match RelayedLink::resume(root, link) {
            Ok((_, Repair::Discarded)) => tracing::info!(
                path = %path.display(),
                "dropped Session login copy left by a stopped Session"
            ),
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(%error, path = %path.display(), "failed to align Session login link");
            }
        }
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use zaino_harness::CredentialLink;

    use super::{CredentialRelay, RelayedLink, Repair};

    const LOGIN: &str = "app/login.json";

    fn json_object(bytes: &[u8]) -> bool {
        serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(bytes).is_ok()
    }

    struct Fixture {
        _tmp: tempfile::TempDir,
        shared: PathBuf,
        sessions: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let tmp = tempfile::tempdir().expect("temp dir");
            let shared = tmp.path().join("home/app/login.json");
            std::fs::create_dir_all(shared.parent().expect("parent")).expect("home");
            write_user_only(&shared, br#"{"token":"synthetic-initial"}"#);
            let sessions = tmp.path().join("sessions");
            std::fs::create_dir(&sessions).expect("sessions");
            Self {
                _tmp: tmp,
                shared,
                sessions,
            }
        }

        fn root(&self, name: &str) -> PathBuf {
            let root = self.sessions.join(name);
            std::fs::create_dir_all(&root).expect("Session root");
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))
                .expect("root mode");
            root
        }

        fn link(&self, root: &Path) -> CredentialLink {
            CredentialLink {
                source: self.shared.clone(),
                destination: root.join(LOGIN),
                accepts: json_object,
            }
        }

        fn install(&self, name: &str) -> (PathBuf, RelayedLink) {
            let root = self.root(name);
            let link = RelayedLink::install(&root, self.link(&root)).expect("install");
            (root, link)
        }

        fn shared_bytes(&self) -> Vec<u8> {
            std::fs::read(&self.shared).expect("shared login")
        }

        fn assert_linked(&self, root: &Path) {
            let destination = root.join(LOGIN);
            let meta = std::fs::symlink_metadata(&destination).expect("link");
            assert!(
                meta.file_type().is_symlink(),
                "{} is not a link",
                destination.display()
            );
            assert_eq!(
                std::fs::read_link(&destination).expect("target"),
                self.shared
            );
            let leftovers: Vec<_> = std::fs::read_dir(destination.parent().expect("parent"))
                .expect("list")
                .map(|entry| entry.expect("entry").file_name())
                .filter(|name| name != "login.json")
                .collect();
            assert!(leftovers.is_empty(), "temporary files left: {leftovers:?}");
        }
    }

    fn write_user_only(path: &Path, bytes: &[u8]) {
        std::fs::write(path, bytes).expect("write");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).expect("mode");
    }

    /// Saves like the observed Harness: a new file renamed over the path.
    #[expect(
        clippy::disallowed_methods,
        reason = "Test fixture models a native Harness saving a login file"
    )]
    fn replace_path(path: &Path, bytes: &[u8]) {
        let temp = path.with_file_name(".harness-save.tmp");
        write_user_only(&temp, bytes);
        std::fs::rename(&temp, path).expect("replace");
    }

    #[test]
    fn publishes_a_refresh_when_the_shared_login_is_unchanged() {
        let fixture = Fixture::new();
        let (root, mut link) = fixture.install("a");
        replace_path(&root.join(LOGIN), br#"{"token":"synthetic-refreshed"}"#);

        assert_eq!(link.repair().expect("repair"), Repair::Published);
        assert_eq!(
            fixture.shared_bytes(),
            br#"{"token":"synthetic-refreshed"}"#
        );
        assert_eq!(
            std::fs::metadata(&fixture.shared).expect("meta").mode() & 0o777,
            0o600
        );
        fixture.assert_linked(&root);

        // A long-running Session refreshes again an hour later.
        replace_path(&root.join(LOGIN), br#"{"token":"synthetic-second"}"#);
        assert_eq!(link.repair().expect("repair"), Repair::Published);
        assert_eq!(fixture.shared_bytes(), br#"{"token":"synthetic-second"}"#);
        fixture.assert_linked(&root);
    }

    #[test]
    fn drops_the_copy_after_another_writer_changed_the_shared_login() {
        let fixture = Fixture::new();
        let (root, mut link) = fixture.install("a");
        // The main installation refreshes, or the user signs in again.
        replace_path(&fixture.shared, br#"{"token":"synthetic-main"}"#);
        replace_path(&root.join(LOGIN), br#"{"token":"synthetic-session"}"#);

        assert_eq!(link.repair().expect("repair"), Repair::Discarded);
        assert_eq!(fixture.shared_bytes(), br#"{"token":"synthetic-main"}"#);
        fixture.assert_linked(&root);

        // The process may still hold the old account, so a later refresh is dropped too.
        replace_path(&root.join(LOGIN), br#"{"token":"synthetic-old-account"}"#);
        assert_eq!(link.repair().expect("repair"), Repair::Discarded);
        assert_eq!(fixture.shared_bytes(), br#"{"token":"synthetic-main"}"#);
        fixture.assert_linked(&root);
    }

    #[test]
    fn refuses_a_symlinked_directory_inside_the_session() {
        let fixture = Fixture::new();
        let (root, mut link) = fixture.install("a");
        std::fs::remove_dir_all(root.join("app")).expect("remove app dir");
        std::os::unix::fs::symlink(
            fixture.shared.parent().expect("shared dir"),
            root.join("app"),
        )
        .expect("dir link");

        assert!(link.repair().is_err());
        assert!(
            RelayedLink::resume(&root, fixture.link(&root)).is_err(),
            "resume must refuse too"
        );
        let meta = std::fs::symlink_metadata(&fixture.shared).expect("shared login");
        assert!(meta.is_file(), "shared login must stay a regular file");
        assert_eq!(fixture.shared_bytes(), br#"{"token":"synthetic-initial"}"#);
    }

    #[test]
    fn never_publishes_a_hard_link_to_the_shared_login() {
        let fixture = Fixture::new();
        let (root, mut link) = fixture.install("a");
        std::fs::remove_file(root.join(LOGIN)).expect("remove link");
        std::fs::hard_link(&fixture.shared, root.join(LOGIN)).expect("hard link");

        assert_eq!(link.repair().expect("repair"), Repair::Discarded);
        assert_eq!(fixture.shared_bytes(), br#"{"token":"synthetic-initial"}"#);
        fixture.assert_linked(&root);
    }

    #[test]
    fn concurrent_refreshes_publish_once_and_relink_both_sessions() {
        let fixture = Fixture::new();
        let (root_a, mut link_a) = fixture.install("a");
        let (root_b, mut link_b) = fixture.install("b");
        replace_path(&root_a.join(LOGIN), br#"{"token":"synthetic-a"}"#);
        replace_path(&root_b.join(LOGIN), br#"{"token":"synthetic-b"}"#);

        assert_eq!(link_a.repair().expect("repair a"), Repair::Published);
        assert_eq!(link_b.repair().expect("repair b"), Repair::Discarded);
        assert_eq!(fixture.shared_bytes(), br#"{"token":"synthetic-a"}"#);
        fixture.assert_linked(&root_a);
        fixture.assert_linked(&root_b);

        // Session B diverged and never publishes again; Session A still can.
        replace_path(&root_b.join(LOGIN), br#"{"token":"synthetic-b2"}"#);
        assert_eq!(link_b.repair().expect("repair b"), Repair::Discarded);
        assert_eq!(fixture.shared_bytes(), br#"{"token":"synthetic-a"}"#);
        fixture.assert_linked(&root_b);
        replace_path(&root_a.join(LOGIN), br#"{"token":"synthetic-a2"}"#);
        assert_eq!(link_a.repair().expect("repair a"), Repair::Published);
        assert_eq!(fixture.shared_bytes(), br#"{"token":"synthetic-a2"}"#);
    }

    #[test]
    fn resume_drops_a_copy_with_an_unknown_baseline() {
        let fixture = Fixture::new();
        let root = fixture.root("a");
        std::fs::create_dir_all(root.join("app")).expect("app dir");
        write_user_only(&root.join(LOGIN), br#"{"token":"synthetic-stale"}"#);

        let (_, repair) = RelayedLink::resume(&root, fixture.link(&root)).expect("resume");
        assert_eq!(repair, Repair::Discarded);
        assert_eq!(fixture.shared_bytes(), br#"{"token":"synthetic-initial"}"#);
        fixture.assert_linked(&root);
    }

    #[test]
    fn resume_keeps_an_intact_link_and_restores_a_missing_one() {
        let fixture = Fixture::new();
        let (root, _) = fixture.install("a");
        let (mut link, repair) = RelayedLink::resume(&root, fixture.link(&root)).expect("resume");
        assert_eq!(repair, Repair::Intact);

        std::fs::remove_file(root.join(LOGIN)).expect("remove link");
        assert_eq!(link.repair().expect("repair"), Repair::Restored);
        fixture.assert_linked(&root);

        // The intact resume adopted the current baseline, so a refresh publishes.
        replace_path(&root.join(LOGIN), br#"{"token":"synthetic-refreshed"}"#);
        assert_eq!(link.repair().expect("repair"), Repair::Published);
    }

    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "Test replaces the shared login with a symlink fixture"
    )]
    fn never_writes_through_a_shared_login_that_is_a_symlink() {
        let fixture = Fixture::new();
        let real = fixture.shared.with_file_name("real.json");
        std::fs::rename(&fixture.shared, &real).expect("move real login");
        std::os::unix::fs::symlink(&real, &fixture.shared).expect("user link");
        let (root, mut link) = fixture.install("a");
        replace_path(&root.join(LOGIN), br#"{"token":"synthetic-refreshed"}"#);

        assert_eq!(link.repair().expect("repair"), Repair::Discarded);
        assert!(
            std::fs::symlink_metadata(&fixture.shared)
                .expect("user link")
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            std::fs::read(real).expect("real"),
            br#"{"token":"synthetic-initial"}"#
        );
        fixture.assert_linked(&root);
    }

    #[test]
    fn drops_invalid_copies_without_publishing() {
        let oversized = format!(r#"{{"token":"{}"}}"#, "x".repeat(70 * 1024));
        for (bytes, mode) in [
            (b"not json".as_slice(), 0o600),
            (br#"{"token":"synthetic-shared-mode"}"#.as_slice(), 0o644),
            (b"".as_slice(), 0o600),
            (oversized.as_bytes(), 0o600),
        ] {
            let fixture = Fixture::new();
            let (root, mut link) = fixture.install("a");
            replace_path(&root.join(LOGIN), bytes);
            std::fs::set_permissions(root.join(LOGIN), std::fs::Permissions::from_mode(mode))
                .expect("mode");

            assert_eq!(link.repair().expect("repair"), Repair::Discarded);
            assert_eq!(fixture.shared_bytes(), br#"{"token":"synthetic-initial"}"#);
            fixture.assert_linked(&root);
        }
    }

    #[test]
    fn leaves_a_directory_at_the_link_path_unchanged() {
        let fixture = Fixture::new();
        let (root, mut link) = fixture.install("a");
        std::fs::remove_file(root.join(LOGIN)).expect("remove link");
        std::fs::create_dir(root.join(LOGIN)).expect("dir");

        assert!(link.repair().is_err());
        assert!(root.join(LOGIN).is_dir());
        assert_eq!(fixture.shared_bytes(), br#"{"token":"synthetic-initial"}"#);
    }

    async fn wait_for_shared(fixture: &Fixture, expected: &[u8]) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while fixture.shared_bytes() != expected {
            assert!(
                tokio::time::Instant::now() < deadline,
                "relay did not publish"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    #[expect(
        clippy::disallowed_methods,
        reason = "Test moves the native login folder aside"
    )]
    async fn running_relay_follows_events_without_a_timer() {
        let fixture = Fixture::new();
        let (root, link) = fixture.install("a");
        let relay = CredentialRelay::start(vec![link], Duration::from_secs(3600)).expect("relay");
        // The second save shows that the watch survives a pass.
        for bytes in [
            br#"{"token":"synthetic-first"}"#.as_slice(),
            br#"{"token":"synthetic-second"}"#.as_slice(),
        ] {
            replace_path(&root.join(LOGIN), bytes);
            wait_for_shared(&fixture, bytes).await;
        }

        // A replaced login directory is watched again.
        std::fs::rename(root.join("app"), root.join("old")).expect("move app dir");
        std::fs::create_dir(root.join("app")).expect("app dir");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !root.join(LOGIN).is_symlink() {
            assert!(tokio::time::Instant::now() < deadline, "link not restored");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        replace_path(&root.join(LOGIN), br#"{"token":"synthetic-third"}"#);
        wait_for_shared(&fixture, br#"{"token":"synthetic-third"}"#).await;
        relay.stop().await;
    }

    /// Longer than the settle time, so that the pass after an event has run.
    async fn let_the_relay_settle() {
        tokio::time::sleep(super::MAX_SETTLE * 2).await;
    }

    async fn sign_in_then_refresh(fixture: &Fixture, root: &Path) {
        write_user_only(&fixture.shared, br#"{"token":"synthetic-sign-in"}"#);
        let_the_relay_settle().await;
        replace_path(&root.join(LOGIN), br#"{"token":"synthetic-refreshed"}"#);
        wait_for_shared(fixture, br#"{"token":"synthetic-refreshed"}"#).await;
    }

    #[tokio::test]
    async fn resume_before_sign_in_publishes_a_later_refresh_without_a_timer() {
        let fixture = Fixture::new();
        std::fs::remove_file(&fixture.shared).expect("sign out");
        let root = fixture.root("a");
        let (link, _) = RelayedLink::resume(&root, fixture.link(&root)).expect("resume");
        let relay = CredentialRelay::start(vec![link], Duration::from_secs(3600)).expect("relay");
        let_the_relay_settle().await;

        sign_in_then_refresh(&fixture, &root).await;
        relay.stop().await;
        fixture.assert_linked(&root);
    }

    #[tokio::test]
    async fn sign_in_after_a_session_sign_out_publishes_a_later_refresh() {
        let fixture = Fixture::new();
        let (root, link) = fixture.install("a");
        let relay = CredentialRelay::start(vec![link], Duration::from_secs(3600)).expect("relay");
        let_the_relay_settle().await;
        // The Harness signs out: the shared login and then the link disappear.
        std::fs::remove_file(&fixture.shared).expect("sign out");
        std::fs::remove_file(root.join(LOGIN)).expect("remove link");
        let_the_relay_settle().await;

        sign_in_then_refresh(&fixture, &root).await;
        relay.stop().await;
        fixture.assert_linked(&root);
    }

    #[tokio::test]
    async fn resume_without_a_shared_directory_keeps_the_timed_pass() {
        let fixture = Fixture::new();
        let directory = fixture.shared.parent().expect("shared dir");
        std::fs::remove_dir_all(directory).expect("remove shared dir");
        let root = fixture.root("a");
        let (link, _) = RelayedLink::resume(&root, fixture.link(&root)).expect("resume");
        let relay = CredentialRelay::start(vec![link], Duration::from_millis(10)).expect("relay");
        let_the_relay_settle().await;

        std::fs::create_dir_all(directory).expect("shared dir");
        sign_in_then_refresh(&fixture, &root).await;
        relay.stop().await;
    }

    #[test]
    fn watches_session_directories_from_the_root_down() {
        let fixture = Fixture::new();
        let (root, link) = fixture.install("a");
        assert_eq!(
            super::link_directories(&link).collect::<Vec<_>>(),
            [root.clone(), root.join("app")]
        );
    }

    #[tokio::test]
    async fn running_relay_repairs_and_final_pass_runs_on_stop() {
        let fixture = Fixture::new();
        let (root, link) = fixture.install("a");
        let relay = CredentialRelay::start(vec![link], Duration::from_millis(10)).expect("relay");
        replace_path(&root.join(LOGIN), br#"{"token":"synthetic-live"}"#);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while fixture.shared_bytes() != br#"{"token":"synthetic-live"}"# {
            assert!(
                tokio::time::Instant::now() < deadline,
                "relay did not publish"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        relay.stop().await;
        fixture.assert_linked(&root);

        let (root, link) = fixture.install("b");
        let relay = CredentialRelay::start(vec![link], Duration::from_secs(3600)).expect("relay");
        replace_path(&root.join(LOGIN), br#"{"token":"synthetic-exit"}"#);
        relay.stop().await;
        assert_eq!(fixture.shared_bytes(), br#"{"token":"synthetic-exit"}"#);
        fixture.assert_linked(&root);
    }
}
