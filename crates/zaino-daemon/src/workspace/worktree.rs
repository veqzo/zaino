use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use tokio_util::sync::CancellationToken;
use zaino_protocol::WorkspaceDto;

#[cfg(not(test))]
use super::WORKSPACE_GIT_TIMEOUT;
use super::{WorkspaceManager, now_epoch_ms};
#[cfg(test)]
use crate::test_support::WATCHDOG;
/// Unit tests run beside the full suite; the shipped Daemon keeps its 10 s limit.
#[cfg(test)]
const WORKSPACE_GIT_TIMEOUT: std::time::Duration = WATCHDOG;
use crate::git::{
    GitOutput, IsolatedCheckout, WorkspaceGitAccess, run_workspace_git_raw, with_git_cancellation,
};
use crate::paths::paths_lexically_equal;
use crate::programs::ProgramTable;

/// Windows reports access denied (5), sharing violation (32) and lock violation (33)
/// when a short-lived process (such as a background Git probe or antivirus scan) holds
/// a handle or working directory inside the folder being renamed.
#[cfg(any(windows, test))]
const RENAME_RETRY_BUDGET: std::time::Duration = std::time::Duration::from_secs(1);
#[cfg(any(windows, test))]
const RENAME_RETRY_INITIAL_DELAY: std::time::Duration = std::time::Duration::from_millis(10);
#[cfg(any(windows, test))]
const RENAME_RETRY_MAX_DELAY: std::time::Duration = std::time::Duration::from_millis(100);

#[cfg(any(windows, test))]
fn is_transient_directory_rename_error(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(5 | 32 | 33))
}

#[cfg(any(windows, test))]
fn retry_directory_rename<F, S>(mut rename: F, mut sleep: S) -> std::io::Result<()>
where
    F: FnMut() -> std::io::Result<()>,
    S: FnMut(std::time::Duration),
{
    let mut remaining = RENAME_RETRY_BUDGET;
    let mut delay = RENAME_RETRY_INITIAL_DELAY;
    loop {
        match rename() {
            Ok(()) => return Ok(()),
            Err(error) if !is_transient_directory_rename_error(&error) || remaining.is_zero() => {
                return Err(error);
            }
            Err(_) => {
                let wait = delay.min(remaining);
                sleep(wait);
                remaining = remaining.saturating_sub(wait);
                delay = (delay * 2).min(RENAME_RETRY_MAX_DELAY);
            }
        }
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "Worktree archive stages and restores the checkout directory with a folder rename"
)]
fn rename_directory(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        retry_directory_rename(|| fs::rename(from, to), std::thread::sleep)
    }
    #[cfg(not(windows))]
    {
        fs::rename(from, to)
    }
}

/// A managed worktree is `<root>/worktree-*/checkout`. The Daemon owns the
/// `worktree-*` slot and renames the checkout inside it before it deletes it.
const SLOT_PREFIX: &str = "worktree-";
const CHECKOUT_DIR: &str = "checkout";
const REMOVING_DIR: &str = "removing";

impl WorkspaceManager {
    /// Every MCP checkout is a worktree of its creator's repository, including
    /// checkouts made by descendants. Compare only pinned common dirs and refuse
    /// unpinned legacy Workspaces beyond the caller's own Workspace id.
    pub(crate) fn scoped_workspace(
        &self,
        programs: &ProgramTable,
        source: &str,
        target: &str,
    ) -> Result<WorkspaceDto> {
        let (workspace, pins) = {
            let registry = self
                .inner
                .lock()
                .map_err(|_| super::WorkspaceError::LockPoisoned)?;
            let target_ws = registry.by_id.get(target).cloned();
            let source_ws = registry.by_id.get(source).cloned();
            let target_pin = registry.pin(target).cloned();
            let source_pin = registry.pin(source).cloned();
            if source == target {
                let ws = target_ws.context("Unknown Workspace")?;
                (ws, None)
            } else {
                // Compare pinned common dirs in memory first so unknown and foreign
                // Workspace ids fail identically without spawning git processes.
                match (source_ws, target_ws, source_pin, target_pin) {
                    (Some(s_ws), Some(t_ws), Some(s_pin), Some(t_pin)) if s_pin == t_pin => {
                        let result = t_ws.clone();
                        (result, Some((s_ws, t_ws, s_pin, t_pin)))
                    }
                    _ => bail!("Unknown Workspace"),
                }
            }
        };
        if let Some((source_ws, target_ws, source_pin, target_pin)) = pins {
            ensure!(
                common_dir(programs, Path::new(&source_ws.path))? == source_pin
                    && common_dir(programs, Path::new(&target_ws.path))? == target_pin,
                "Unknown Workspace"
            );
        }
        Ok(workspace)
    }

    pub(crate) fn create_worktree(
        &self,
        root: &Path,
        programs: &ProgramTable,
        source: &str,
        branch: &str,
        new_branch: bool,
        cancellation: &CancellationToken,
    ) -> Result<WorkspaceDto> {
        let source = self.get(source)?;
        let cwd = Path::new(&source.path);
        // Use the source Workspace's pinned common dir, never a fresh rev-parse.
        // Legacy unpinned Workspaces are refused because their checkout cannot be trusted.
        let common = self
            .pinned_common_dir(&source.id)?
            .context(
                "Workspace has no pinned Git common directory; add the Workspace again to pin its repository",
            )?;
        let reference = format!("refs/heads/{branch}");
        let start_point = with_git_cancellation(Some(cancellation.clone()), || {
            ensure!(!branch.starts_with('-'), "invalid worktree branch");
            let actual = common_dir(programs, cwd)?;
            ensure!(actual == common, "Workspace repository changed");
            git(programs, &common, &["check-ref-format", &reference])?;
            if new_branch {
                let head = git(programs, cwd, &["rev-parse", "--verify", "HEAD^{commit}"])?;
                let sha = head
                    .stdout_lossy()
                    .trim_end_matches(['\r', '\n'])
                    .to_owned();
                ensure!(
                    !sha.is_empty(),
                    "Workspace HEAD did not resolve to a commit"
                );
                Ok(Some(sha))
            } else {
                git(programs, &common, &["show-ref", "--verify", &reference])?;
                Ok(None)
            }
        })?;
        fs::create_dir_all(root).context("create Workspace root")?;
        let root = dunce::canonicalize(root).context("resolve Workspace root")?;
        let slot = tempfile::Builder::new()
            .prefix(SLOT_PREFIX)
            .tempdir_in(root)?;
        let path = slot.path().join(CHECKOUT_DIR);
        let path_str = path.to_str().context("Workspace path is not UTF-8")?;

        // After the cancellation check, let Git and registry publication finish together.
        ensure!(!cancellation.is_cancelled(), "worktree creation cancelled");
        let mut args = vec!["worktree", "add", "--no-checkout", "--no-guess-remote"];
        if let Some(start_point) = start_point.as_deref() {
            args.extend(["-b", branch, "--", path_str, start_point]);
        } else {
            args.extend(["--", path_str, branch]);
        }
        let mut worktree_added = false;
        let created = git_mutating(programs, &common, &args).and_then(|_| {
            worktree_added = true;
            #[cfg(test)]
            run_post_worktree_add_hook(&path);

            let dot_git = path.join(".git");
            let dot_git_is_regular_file =
                fs::symlink_metadata(&dot_git).is_ok_and(|meta| meta.is_file());
            let actual_common = common_dir(programs, &path).ok();
            if !dot_git_is_regular_file || actual_common.as_ref() != Some(&common) {
                bail!("Workspace repository changed");
            }

            with_isolated_checkout(programs, &path, &common, |repo| {
                repo.run(
                    programs,
                    &["read-tree", "-m", "-u", "HEAD"],
                    WorkspaceGitAccess::Mutating,
                )?;
                Ok(())
            })?;

            let github_remote = super::remote::read_github_remote(programs, &path);
            let mut registry = self
                .inner
                .lock()
                .map_err(|_| super::WorkspaceError::LockPoisoned)?;
            let mut updated = registry.clone();
            updated.next_seq += 1;
            let id = format!("ws-{}", updated.next_seq);
            let workspace = WorkspaceDto {
                id: id.clone(),
                path: path_str.to_owned(),
                name: branch.to_owned(),
                branch: Some(branch.to_owned()),
                created_at_ms: now_epoch_ms(),
                managed_worktree: true,
                missing: false,
            };
            updated.by_path.insert(path.clone(), id.clone());
            updated.managed_worktrees.insert(id.clone(), common.clone());
            updated.common_dirs.insert(id.clone(), common.clone());
            if let Some(remote) = github_remote {
                updated.github_remotes.insert(id.clone(), remote);
            }
            updated.by_id.insert(id, workspace.clone());
            self.persist(&updated)?;
            *registry = updated;
            Ok(workspace)
        });

        match created {
            Ok(workspace) => {
                drop(slot.keep());
                Ok(workspace)
            }
            Err(error) => {
                if worktree_added {
                    if fs::symlink_metadata(path.join(".git")).is_ok_and(|meta| meta.is_file())
                        && common_dir(programs, &path).ok().as_ref() == Some(&common)
                    {
                        if let Err(cleanup) = git_mutating(
                            programs,
                            &common,
                            &["worktree", "remove", "--force", "--", path_str],
                        ) {
                            drop(slot.keep());
                            return Err(
                                error.context(format!("cleanup failed at {path_str}: {cleanup:#}"))
                            );
                        }
                    } else {
                        // Drop the temporary checkout before removing only this call's admin entry.
                        drop(slot);
                        if let Err(cleanup) = remove_worktree_admin_entry(&common, &path) {
                            tracing::debug!(
                                ?cleanup,
                                "could not remove mismatched worktree admin entry"
                            );
                        }
                    }
                    if start_point.is_some()
                        && let Err(cleanup) =
                            git_mutating(programs, &common, &["branch", "-D", "--", branch])
                    {
                        tracing::debug!(?cleanup, "could not delete branch from failed worktree");
                    }
                }
                Err(error)
            }
        }
    }

    pub(crate) fn check_archive(
        &self,
        programs: &ProgramTable,
        id: &str,
        force: bool,
    ) -> Result<()> {
        let (path, common) = self.managed_worktree(id)?;
        self.restore_interrupted_removal(programs, id, &path, &common)?;
        if !path.try_exists()? {
            ensure!(is_missing(&path), "managed worktree path has changed");
            return Ok(());
        }
        // Equal only when no part of the path is a link or a junction.
        ensure!(
            dunce::canonicalize(&path)? == path,
            "managed worktree path has changed"
        );
        match fs::symlink_metadata(path.join(".git")) {
            Ok(metadata) if metadata.is_file() => {
                let top = git(programs, &path, &["rev-parse", "--show-toplevel"])?;
                ensure!(
                    dunce::canonicalize(top.stdout_lossy().trim_end_matches(['\r', '\n']))? == path
                        && common_dir(programs, &path)? == common,
                    "managed worktree path has changed"
                );
                ensure_no_nested_worktree(programs, &common, &path, false)?;
                if !force {
                    with_isolated_checkout(programs, &path, &common, |repo| {
                        let entries = repo.run(
                            programs,
                            &["ls-files", "--stage", "-z"],
                            WorkspaceGitAccess::ReadOnly,
                        )?;
                        let submodules = entries
                            .stdout
                            .split(|byte| *byte == 0)
                            .any(|entry| entry.starts_with(b"160000 "));
                        // Recursive status loads each submodule's own config, so
                        // `--ignore-submodules=dirty` keeps it out of the submodules.
                        let status = repo.run(
                            programs,
                            &[
                                "status",
                                "--porcelain=v1",
                                "--untracked-files=all",
                                "--ignore-submodules=dirty",
                            ],
                            WorkspaceGitAccess::ReadOnly,
                        )?;
                        let dirty = !status.stdout.is_empty();
                        // One refusal names every reason: a confirmed archive skips both checks.
                        match (submodules, dirty) {
                            (false, false) => Ok(()),
                            (false, true) => {
                                bail!("worktree has uncommitted changes; confirmation required")
                            }
                            (true, false) => {
                                bail!("worktree contains submodules; confirmation required")
                            }
                            (true, true) => bail!(
                                "worktree contains submodules and has uncommitted changes; confirmation required"
                            ),
                        }
                    })?;
                }
            }
            // `git worktree remove` stopped part way, for example on an open file.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                ensure!(in_daemon_slot(&path), "managed worktree path has changed");
                ensure_no_nested_worktree(programs, &common, &path, true)?;
                ensure!(
                    force,
                    "worktree Git data is missing and Zaino cannot check for uncommitted changes; confirmation required"
                );
            }
            _ => bail!("managed worktree path has changed"),
        }
        Ok(())
    }

    /// Removes the checkout in steps that a later call can continue: record the
    /// removal, rename the checkout, drop the Git entry, delete the files. No file
    /// is deleted while Git still lists the worktree.
    pub(crate) fn remove_worktree(
        &self,
        programs: &ProgramTable,
        id: &str,
        force: bool,
    ) -> Result<()> {
        self.check_archive(programs, id, force)?;
        let (path, common) = self.managed_worktree(id)?;
        let path_str = path.to_str().context("Workspace path is not UTF-8")?;
        let staged = path.with_file_name(REMOVING_DIR);
        if path.try_exists()? {
            // Files that an earlier removal left behind.
            if self.removal_started(id)? && !is_missing(&staged) {
                delete_staged(&staged)?;
            }
            // Git checks the lock only after the rename, so look before it.
            ensure!(
                !list_worktrees(programs, &common)?
                    .iter()
                    .any(|entry| entry.locked && is_same_folder(&entry.path, &path)),
                "worktree is locked; nothing was deleted and {path_str} is still on disk"
            );
            ensure!(
                in_daemon_slot(&path) && is_missing(&staged),
                "managed worktree path has changed"
            );
            self.record_removal(id, true)?;
            // Windows refuses this while a program has a file in the folder open.
            // Retry briefly so transient handles (such as background Git probes or AV
            // scans) clear without failing the archive, while a held file still refuses.
            if let Err(error) = rename_directory(&path, &staged) {
                self.record_removal(id, false)?;
                return Err(error).with_context(|| {
                    format!(
                        "Nothing was deleted; the worktree is still on disk at {path_str}. Close each program that uses it and try again"
                    )
                });
            }
        }

        // check_archive just checked cleanliness unless the caller confirmed
        // removal. A single --force still respects a locked worktree.
        let args = ["worktree", "remove", "--force", "--", path_str];
        if let Err(error) = git_mutating(programs, &common, &args) {
            // Rename back first so direct symlinks and junctions in Git's list
            // resolve to `checkout` before checking folder identity.
            let mut restored = false;
            if !is_missing(&staged) && is_missing(&path) {
                ensure!(
                    in_daemon_slot(&path) && dunce::canonicalize(&staged)? == staged,
                    "managed worktree path has changed"
                );
                rename_directory(&staged, &path).with_context(|| {
                    format!(
                        "{error:#}; nothing was deleted, the files are in {}",
                        staged.display()
                    )
                })?;
                restored = true;
            }
            // A previous attempt can have removed the Git entry already.
            let listed = list_worktrees(programs, &common).map(|entries| {
                entries
                    .iter()
                    .any(|entry| is_same_folder(&entry.path, &path))
            });
            if !matches!(listed, Ok(false)) {
                if restored {
                    self.record_removal(id, false)?;
                }
                return Err(error.context(format!(
                    "Nothing was deleted; the worktree is still on disk at {path_str}"
                )));
            }
            if restored {
                ensure!(
                    in_daemon_slot(&path)
                        && dunce::canonicalize(&path)? == path
                        && is_missing(&staged),
                    "managed worktree path has changed"
                );
                rename_directory(&path, &staged).with_context(|| {
                    format!(
                        "{error:#}; Git no longer lists the worktree, the files are in {path_str}"
                    )
                })?;
            }
        }
        if self.removal_started(id)? && !is_missing(&staged) {
            delete_staged(&staged)?;
        }

        let mut registry = self
            .inner
            .lock()
            .map_err(|_| super::WorkspaceError::LockPoisoned)?;
        let mut updated = registry.clone();
        updated.by_path.remove(&path);
        updated.managed_worktrees.remove(id);
        updated.common_dirs.remove(id);
        updated.github_remotes.remove(id);
        updated.removing_worktrees.remove(id);
        updated.by_id.remove(id);
        self.persist(&updated)?;
        *registry = updated;

        // Only remove the empty slot created by the Daemon.
        if let Some(slot) = path.parent()
            && let Err(error) = fs::remove_dir(slot)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::debug!(?error, "could not remove empty worktree slot");
        }
        Ok(())
    }

    /// After a stop between the rename and the Git step, no file is deleted yet.
    /// Put the checkout back, so that every check of the archive applies again.
    fn restore_interrupted_removal(
        &self,
        programs: &ProgramTable,
        id: &str,
        path: &Path,
        common: &Path,
    ) -> Result<()> {
        let staged = path.with_file_name(REMOVING_DIR);
        if !self.removal_started(id)? || is_missing(&staged) {
            return Ok(());
        }
        ensure!(
            in_daemon_slot(path) && dunce::canonicalize(&staged)? == staged,
            "managed worktree path has changed"
        );
        if !is_missing(path) {
            let listed = list_worktrees(programs, common)?.iter().any(|entry| {
                is_same_folder(&entry.path, path) || is_same_folder(&entry.path, &staged)
            });
            ensure!(
                !listed,
                "both {} and {} exist; nothing was deleted. Move one of them away",
                path.display(),
                staged.display()
            );
            return Ok(());
        }
        // Rename back first so direct symlinks and junctions in Git's list
        // resolve to `checkout` before checking folder identity.
        rename_directory(&staged, path).context("restore the worktree")?;
        let listed = list_worktrees(programs, common)?
            .iter()
            .any(|entry| is_same_folder(&entry.path, path));
        if !listed {
            rename_directory(path, &staged).context("stage the worktree for deletion")?;
        }
        Ok(())
    }

    fn removal_started(&self, id: &str) -> Result<bool> {
        let registry = self
            .inner
            .lock()
            .map_err(|_| super::WorkspaceError::LockPoisoned)?;
        Ok(registry.removing_worktrees.contains(id))
    }

    fn record_removal(&self, id: &str, started: bool) -> Result<()> {
        let mut registry = self
            .inner
            .lock()
            .map_err(|_| super::WorkspaceError::LockPoisoned)?;
        let mut updated = registry.clone();
        if started {
            updated.removing_worktrees.insert(id.to_owned());
        } else {
            updated.removing_worktrees.remove(id);
        }
        self.persist(&updated)?;
        *registry = updated;
        Ok(())
    }

    pub(crate) fn managed_count(&self) -> Result<usize> {
        let registry = self
            .inner
            .lock()
            .map_err(|_| super::WorkspaceError::LockPoisoned)?;
        Ok(registry.managed_worktrees.len())
    }

    fn pinned_common_dir(&self, id: &str) -> Result<Option<PathBuf>> {
        let registry = self
            .inner
            .lock()
            .map_err(|_| super::WorkspaceError::LockPoisoned)?;
        Ok(registry.pin(id).cloned())
    }

    fn managed_worktree(&self, id: &str) -> Result<(PathBuf, PathBuf)> {
        let registry = self
            .inner
            .lock()
            .map_err(|_| super::WorkspaceError::LockPoisoned)?;
        let workspace = registry
            .by_id
            .get(id)
            .with_context(|| format!("workspace `{id}` not found"))?;
        let common = registry
            .managed_worktrees
            .get(id)
            .context("workspace is not a Daemon-managed worktree")?;
        Ok((PathBuf::from(&workspace.path), common.clone()))
    }
}

fn is_missing(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
}

fn in_daemon_slot(path: &Path) -> bool {
    path.file_name() == Some(OsStr::new(CHECKOUT_DIR))
        && path
            .parent()
            .and_then(Path::file_name)
            .and_then(OsStr::to_str)
            .is_some_and(|slot| slot.starts_with(SLOT_PREFIX))
}

/// `std` removes a link or a junction itself and never follows it.
fn delete_staged(staged: &Path) -> Result<()> {
    ensure!(
        dunce::canonicalize(staged)? == staged,
        "managed worktree path has changed"
    );
    fs::remove_dir_all(staged).with_context(|| {
        format!(
            "Git no longer lists the worktree; the files that are not deleted are still on disk in {}",
            staged.display()
        )
    })
}

struct ListedWorktree {
    path: PathBuf,
    locked: bool,
}

/// The worktrees that the pinned repository lists, also those that are missing.
fn list_worktrees(programs: &ProgramTable, common: &Path) -> Result<Vec<ListedWorktree>> {
    // Git would search the parent folders if the pinned directory were no repository.
    ensure!(
        common_dir(programs, common)? == common,
        "Workspace repository changed"
    );
    let output = git(programs, common, &["worktree", "list", "--porcelain", "-z"])?;
    let mut entries: Vec<ListedWorktree> = Vec::new();
    for line in output.stdout_lossy().split('\0') {
        if let Some(path) = line.strip_prefix("worktree ") {
            entries.push(ListedWorktree {
                path: PathBuf::from(path),
                locked: false,
            });
        } else if (line == "locked" || line.starts_with("locked "))
            && let Some(entry) = entries.last_mut()
        {
            entry.locked = true;
        }
    }
    Ok(entries)
}

fn ensure_no_nested_worktree(
    programs: &ProgramTable,
    common: &Path,
    path: &Path,
    refuse_alias: bool,
) -> Result<()> {
    let blocked = list_worktrees(programs, common)?.iter().any(|entry| {
        let nested = !is_same_folder(&entry.path, path)
            && (entry.path.starts_with(path)
                || entry
                    .path
                    .ancestors()
                    .skip(1)
                    .any(|ancestor| is_same_folder(ancestor, path)));
        let alias = refuse_alias
            && !paths_lexically_equal(&entry.path, path)
            && is_same_folder(&entry.path, path);
        nested || alias
    });
    if refuse_alias {
        ensure!(
            !blocked,
            "Git lists another worktree in {} or lists it at another path; nothing was deleted",
            path.display()
        );
    } else {
        ensure!(
            !blocked,
            "Git lists another worktree in {}; nothing was deleted",
            path.display()
        );
    }
    Ok(())
}

fn is_same_folder(listed: &Path, checkout: &Path) -> bool {
    paths_lexically_equal(listed, checkout)
        || same_file::is_same_file(listed, checkout).unwrap_or(false)
}

pub(super) struct VerifiedGitCheckout {
    pub(super) common_dir: PathBuf,
    pub(super) git_dir: PathBuf,
    pub(super) is_linked_worktree: bool,
}

pub(super) fn verify_and_resolve_common_dir(
    programs: &ProgramTable,
    repo_dir: &Path,
) -> Result<VerifiedGitCheckout> {
    let dot_git = repo_dir.join(".git");
    let dot_git_meta = fs::symlink_metadata(&dot_git)
        .map_err(|_| anyhow::anyhow!("Workspace checkout has no .git entry."))?;
    ensure!(
        !dot_git_meta.file_type().is_symlink(),
        "Workspace .git entry must not be a symlink."
    );

    let gitdir = git_dir(programs, repo_dir)?;
    let common = common_dir(programs, repo_dir)?;

    if dot_git_meta.is_dir() {
        ensure!(
            gitdir == common && gitdir == dot_git,
            "Git directory must match Git common directory."
        );
        ensure!(
            !has_commondir_file(&gitdir)?,
            "Git directory must not contain a commondir file."
        );
        return Ok(VerifiedGitCheckout {
            common_dir: common,
            git_dir: gitdir,
            is_linked_worktree: false,
        });
    }

    ensure!(
        dot_git_meta.is_file(),
        "Workspace .git entry must be a directory or regular file."
    );
    ensure!(
        !inside_checkout(&gitdir, repo_dir)?,
        "Git directory must not reside inside the workspace checkout."
    );

    if gitdir
        .parent()
        .is_some_and(|parent| parent == common.join("worktrees"))
    {
        ensure!(
            !has_commondir_file(&common)?,
            "Git common directory must not contain a commondir file."
        );
        let backref_path = gitdir.join("gitdir");
        let backref_raw = fs::read_to_string(&backref_path).map_err(|_| {
            anyhow::anyhow!(
                "Linked worktree back-reference is missing; run git worktree repair if the worktree was moved."
            )
        })?;
        let backref_trimmed = backref_raw.trim_end_matches(['\r', '\n']);
        let backref = Path::new(backref_trimmed);
        ensure!(
            backref.is_absolute(),
            "Relative linked worktree back-references are not supported; run `git worktree repair` with absolute paths."
        );
        let resolved = backref.to_path_buf();
        let resolved_without_symlinks = normalize_backref_without_symlinks(&resolved);
        ensure!(
            resolved_without_symlinks.as_ref() == Some(&dot_git),
            "Linked worktree back-reference does not match this checkout; run git worktree repair if the worktree was moved."
        );
        return Ok(VerifiedGitCheckout {
            common_dir: common,
            git_dir: gitdir,
            is_linked_worktree: true,
        });
    }

    ensure!(
        !has_commondir_file(&gitdir)?,
        "Git directory must not contain a commondir file."
    );
    ensure!(
        gitdir == common,
        "Git directory must match Git common directory."
    );
    ensure!(
        gitdir.file_name() != Some(OsStr::new(".git")),
        "Git file target must not point to another checkout's .git directory."
    );

    let toplevel = show_toplevel(programs, repo_dir)?;
    ensure!(
        toplevel == repo_dir,
        "Git worktree root does not match the workspace directory."
    );

    let configured_worktree =
        read_core_worktree(programs, repo_dir, &gitdir)?.ok_or_else(|| {
            anyhow::anyhow!(
                "Separate Git directory requires core.worktree in its config; run `git --git-dir={} config core.worktree {}`.",
                gitdir.display(),
                repo_dir.display(),
            )
        })?;
    let resolved = if configured_worktree.is_absolute() {
        configured_worktree.clone()
    } else {
        gitdir.join(&configured_worktree)
    };
    let resolved_without_symlinks =
        if is_submodule_gitdir(&gitdir) && !configured_worktree.is_absolute() {
            normalize_lexical_allowing_parent_without_symlinks(&resolved)
        } else {
            normalize_backref_without_symlinks(&resolved)
        }
        .ok_or_else(|| {
            anyhow::anyhow!(
                "Configured core.worktree must not contain parent traversal or symlink components."
            )
        })?;
    let canonical_worktree = match dunce::canonicalize(&resolved_without_symlinks) {
        Ok(path) => path,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            bail!("Configured core.worktree does not match the workspace directory.");
        }
        Err(err) => {
            return Err(err).context("resolve configured core.worktree");
        }
    };
    ensure!(
        canonical_worktree == repo_dir,
        "Configured core.worktree does not match the workspace directory."
    );

    Ok(VerifiedGitCheckout {
        common_dir: common,
        git_dir: gitdir,
        is_linked_worktree: false,
    })
}

// Use filesystem identity for Windows verbatim prefixes and macOS case aliases.
fn inside_checkout(admin: &Path, checkout: &Path) -> Result<bool> {
    let root = same_file::Handle::from_path(checkout)?;
    for ancestor in admin.ancestors() {
        if same_file::Handle::from_path(ancestor)? == root {
            return Ok(true);
        }
    }
    Ok(false)
}

// A config scan followed by overrides misses conditional includes and
// concurrent edits. Never give the converting process the real common dir.
fn with_isolated_checkout(
    programs: &ProgramTable,
    path: &Path,
    common: &Path,
    operation: impl FnOnce(&IsolatedCheckout) -> Result<()>,
) -> Result<()> {
    let head = git(programs, path, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    let oid = head.stdout_lossy();
    let oid = oid.trim_end_matches(['\r', '\n']);
    ensure!(
        matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid Git object ID"
    );
    let private = tempfile::tempdir()?;
    let directory = private.path();
    fs::create_dir(directory.join("refs"))?;
    fs::write(directory.join("HEAD"), format!("{oid}\n"))?;
    let mut config = checkout_settings(programs, path)?;
    if oid.len() == 64 {
        config.push_str("repositoryformatversion = 1\n[extensions]\nobjectformat = sha256\n");
    }
    fs::write(directory.join("config"), config)?;
    let repo = IsolatedCheckout {
        directory: directory.to_owned(),
        worktree: path.to_owned(),
        objects: common.join("objects"),
        index: git_dir(programs, path)?.join("index"),
    };
    operation(&repo)
}

// Retain platform-specific checkout semantics. Both halves of each entry
// must match a closed set before they can enter the private config.
fn checkout_settings(programs: &ProgramTable, path: &Path) -> Result<String> {
    let output = run_workspace_git_raw(
        programs,
        Some(path),
        [
            "config",
            "-z",
            "--get-regexp",
            r"^core\.(autocrlf|eol|symlinks|filemode|ignorecase|precomposeunicode|longpaths)$",
        ],
        WORKSPACE_GIT_TIMEOUT,
        WorkspaceGitAccess::ReadOnly,
    )?;
    let mut config = String::from("[core]\n");
    if output.status.code() == Some(1) && output.stderr.is_empty() {
        return Ok(config);
    }
    ensure!(
        output.status.success(),
        "Cannot inspect Git checkout settings"
    );
    for entry in output.stdout_lossy().split_terminator('\0') {
        let (key, value) = entry.split_once('\n').unwrap_or((entry, "true"));
        let value = value.to_ascii_lowercase();
        let name = key.strip_prefix("core.").context("Invalid Git setting")?;
        let valid = match name {
            "eol" => matches!(value.as_str(), "native" | "lf" | "crlf"),
            "autocrlf" if value == "input" => true,
            "autocrlf" | "symlinks" | "filemode" | "ignorecase" | "precomposeunicode"
            | "longpaths" => matches!(
                value.as_str(),
                "true" | "false" | "yes" | "no" | "on" | "off" | "1" | "0" | ""
            ),
            _ => false,
        };
        ensure!(valid, "Unsupported Git checkout setting");
        config.push_str(name);
        config.push_str(" = ");
        config.push_str(&value);
        config.push('\n');
    }
    Ok(config)
}

fn git_dir(programs: &ProgramTable, cwd: &Path) -> Result<PathBuf> {
    let output = git(
        programs,
        cwd,
        &["rev-parse", "--path-format=absolute", "--git-dir"],
    )?;
    canonicalize_git_path_output(&output, "resolve Git directory")
}

fn show_toplevel(programs: &ProgramTable, cwd: &Path) -> Result<PathBuf> {
    let output = git(programs, cwd, &["rev-parse", "--show-toplevel"])?;
    let value = output.stdout_lossy();
    dunce::canonicalize(value.trim_end_matches(['\r', '\n'])).context("resolve Git worktree root")
}

fn normalize_lexical_no_parent(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            std::path::Component::RootDir => normalized.push(component.as_os_str()),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => return None,
            std::path::Component::Normal(part) => normalized.push(part),
        }
    }
    Some(normalized)
}

fn is_submodule_gitdir(gitdir: &Path) -> bool {
    gitdir.ancestors().any(|ancestor| {
        ancestor.file_name() == Some(OsStr::new("modules"))
            && ancestor.parent().is_some_and(|parent| {
                parent.file_name() == Some(OsStr::new(".git")) && parent.is_dir()
            })
    })
}

fn normalize_lexical_allowing_parent_without_symlinks(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            std::path::Component::RootDir => normalized.push(component.as_os_str()),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !normalized.pop() {
                    return None;
                }
            }
            std::path::Component::Normal(part) => {
                normalized.push(part);
                match fs::symlink_metadata(&normalized) {
                    Ok(meta) if meta.file_type().is_symlink() => return None,
                    Ok(_) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return None,
                }
            }
        }
    }
    Some(normalized)
}

fn normalize_backref_without_symlinks(path: &Path) -> Option<PathBuf> {
    let normalized = normalize_lexical_no_parent(path)?;
    let mut prefix = PathBuf::new();
    for component in normalized.components() {
        match component {
            std::path::Component::Prefix(p) => prefix.push(p.as_os_str()),
            std::path::Component::RootDir => prefix.push(component.as_os_str()),
            std::path::Component::Normal(part) => {
                prefix.push(part);
                match fs::symlink_metadata(&prefix) {
                    Ok(meta) if meta.file_type().is_symlink() => return None,
                    Ok(_) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return None,
                }
            }
            std::path::Component::CurDir | std::path::Component::ParentDir => return None,
        }
    }
    Some(normalized)
}

fn remove_worktree_admin_entry(common: &Path, checkout_path: &Path) -> Result<()> {
    let worktrees_dir = common.join("worktrees");
    if !worktrees_dir.is_dir() {
        return Ok(());
    }
    let canonical_worktrees = dunce::canonicalize(&worktrees_dir)
        .context("canonicalize Git worktrees admin directory")?;
    let expected_gitdir = checkout_path.join(".git");
    for entry in fs::read_dir(&worktrees_dir).context("read Git worktrees admin directory")? {
        let entry = entry?;
        let entry_path = entry.path();
        if !fs::symlink_metadata(&entry_path)?.is_dir() {
            continue;
        }
        let gitdir_file = entry_path.join("gitdir");
        let Ok(gitdir_meta) = fs::symlink_metadata(&gitdir_file) else {
            continue;
        };
        if !gitdir_meta.is_file() {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&gitdir_file) else {
            continue;
        };
        let trimmed = raw.trim_end_matches(['\r', '\n']);
        let recorded = Path::new(trimmed);
        let resolved = if recorded.is_absolute() {
            recorded.to_path_buf()
        } else {
            entry_path.join(recorded)
        };
        if normalize_lexical_no_parent(&resolved).as_ref() == Some(&expected_gitdir) {
            let canonical_entry =
                dunce::canonicalize(&entry_path).context("canonicalize worktree admin entry")?;
            ensure!(
                canonical_entry.parent() == Some(canonical_worktrees.as_path()),
                "worktree admin entry is not a direct child of worktrees directory"
            );
            fs::remove_dir_all(&canonical_entry).context("remove worktree admin entry")?;
            break;
        }
    }
    Ok(())
}

fn has_commondir_file(dir: &Path) -> Result<bool> {
    match fs::symlink_metadata(dir.join("commondir")) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err).context("inspect commondir"),
    }
}

fn read_core_worktree(
    programs: &ProgramTable,
    repo_dir: &Path,
    gitdir: &Path,
) -> Result<Option<PathBuf>> {
    let config_path = gitdir.join("config");
    let config_str = config_path
        .to_str()
        .context("Git config path is not UTF-8")?;
    let output = run_workspace_git_raw(
        programs,
        Some(repo_dir),
        [
            "config",
            "--file",
            config_str,
            "--no-includes",
            "--get",
            "core.worktree",
        ],
        WORKSPACE_GIT_TIMEOUT,
        WorkspaceGitAccess::ReadOnly,
    )?;
    if output.status.success() {
        let value = output.stdout_lossy();
        let trimmed = value.trim_end_matches(['\r', '\n']);
        ensure!(!trimmed.is_empty(), "Configured core.worktree is empty.");
        return Ok(Some(PathBuf::from(trimmed)));
    }
    if output.status.code() == Some(1) && output.stderr.is_empty() {
        return Ok(None);
    }
    bail!("Failed to inspect core.worktree in Git configuration.");
}

pub(super) fn common_dir(programs: &ProgramTable, cwd: &Path) -> Result<PathBuf> {
    let output = git(
        programs,
        cwd,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    canonicalize_git_path_output(&output, "resolve Git common directory")
}

#[cfg(unix)]
fn canonicalize_git_path_output(output: &GitOutput, context_label: &str) -> Result<PathBuf> {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;
    let mut bytes = output.stdout.as_slice();
    while bytes.last().is_some_and(|b| matches!(b, b'\r' | b'\n')) {
        bytes = &bytes[..bytes.len() - 1];
    }
    dunce::canonicalize(Path::new(OsStr::from_bytes(bytes))).context(context_label.to_owned())
}

#[cfg(not(unix))]
fn canonicalize_git_path_output(output: &GitOutput, context_label: &str) -> Result<PathBuf> {
    let value = output.stdout_lossy();
    dunce::canonicalize(value.trim_end_matches(['\r', '\n'])).context(context_label.to_owned())
}

fn git(programs: &ProgramTable, cwd: &Path, args: &[&str]) -> Result<GitOutput> {
    git_with_access(programs, cwd, args, WorkspaceGitAccess::ReadOnly)
}

fn git_mutating(programs: &ProgramTable, cwd: &Path, args: &[&str]) -> Result<GitOutput> {
    git_with_access(programs, cwd, args, WorkspaceGitAccess::Mutating)
}

fn git_with_access(
    programs: &ProgramTable,
    cwd: &Path,
    args: &[&str],
    access: WorkspaceGitAccess,
) -> Result<GitOutput> {
    let output = run_workspace_git_raw(programs, Some(cwd), args, WORKSPACE_GIT_TIMEOUT, access)?;
    if !output.status.success() {
        bail!("git {} failed: {}", args[0], output.stderr_lossy().trim());
    }
    Ok(output)
}

#[cfg(test)]
type PostWorktreeAddHook = Box<dyn FnOnce(&Path)>;

#[cfg(test)]
std::thread_local! {
    static POST_WORKTREE_ADD_HOOK: std::cell::RefCell<Option<PostWorktreeAddHook>> =
        std::cell::RefCell::new(None);
}

#[cfg(test)]
fn run_post_worktree_add_hook(path: &Path) {
    if let Some(hook) = POST_WORKTREE_ADD_HOOK.with(|slot| slot.borrow_mut().take()) {
        hook(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::run_git_raw;

    fn init_repo(programs: &ProgramTable, dir: &Path) -> Result<()> {
        fs::create_dir_all(dir)?;
        git(programs, dir, &["init", "-b", "main"])?;
        git(
            programs,
            dir,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "--allow-empty",
                "-m",
                "init",
            ],
        )?;
        Ok(())
    }

    #[test]
    fn create_worktree_rejects_swapped_git_after_add_and_leaves_no_registration() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let programs = ProgramTable::default();
        let repo_a = tmp.path().join("repo-a");
        let repo_b = tmp.path().join("repo-b");
        init_repo(&programs, &repo_a)?;
        init_repo(&programs, &repo_b)?;

        let manager = WorkspaceManager::load_or_new(tmp.path())?;
        let ws_a = manager.add(&programs, repo_a.to_str().context("repo_a utf8")?, None)?;

        let repo_b_git = repo_b.join(".git");
        POST_WORKTREE_ADD_HOOK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |checkout_path: &Path| {
                // Simulate a race where the checkout's .git file is swapped to point at repo_b.
                fs::write(
                    checkout_path.join(".git"),
                    format!("gitdir: {}\n", repo_b_git.display()),
                )
                .expect("swap .git file");
            }));
        });

        let wt_root = tmp.path().join("worktrees");
        let cancel = CancellationToken::new();
        let err = manager
            .create_worktree(&wt_root, &programs, &ws_a.id, "raced-branch", true, &cancel)
            .expect_err("post-add common_dir mismatch must fail");
        assert!(
            err.to_string().contains("Workspace repository changed"),
            "{err:#}"
        );

        let listed = manager.list()?;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, ws_a.id);

        // Tempdir slot was dropped, so no worktree directory remains under wt_root.
        let remaining: Vec<_> =
            fs::read_dir(&wt_root)?.collect::<std::result::Result<Vec<_>, _>>()?;
        assert!(
            remaining.is_empty(),
            "expected empty wt_root: {remaining:?}"
        );

        // No branch was created in repo_b.
        let b_refs = git(
            &programs,
            &repo_b,
            &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
        )?;
        assert_eq!(b_refs.stdout_lossy().trim(), "main");

        // No leftover branch or worktree admin entry remains in repo_a.
        let a_refs = git(
            &programs,
            &repo_a,
            &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
        )?;
        assert_eq!(a_refs.stdout_lossy().trim(), "main");
        let worktrees_admin = repo_a.join(".git/worktrees");
        if worktrees_admin.exists() {
            let entries: Vec<_> =
                fs::read_dir(&worktrees_admin)?.collect::<std::result::Result<Vec<_>, _>>()?;
            assert!(
                entries.is_empty(),
                "expected empty .git/worktrees in repo_a: {entries:?}"
            );
        }

        // Retrying with the same branch name and new_branch=true succeeds.
        let retried = manager.create_worktree(
            &wt_root,
            &programs,
            &ws_a.id,
            "raced-branch",
            true,
            &cancel,
        )?;
        assert_eq!(retried.branch.as_deref(), Some("raced-branch"));
        Ok(())
    }

    #[test]
    fn create_worktree_mismatch_cleanup_preserves_unrelated_stale_admin_entry() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let programs = ProgramTable::default();
        let repo_a = tmp.path().join("repo-a");
        let repo_b = tmp.path().join("repo-b");
        init_repo(&programs, &repo_a)?;
        init_repo(&programs, &repo_b)?;

        let stale_admin = repo_a.join(".git/worktrees/stale-unmounted");
        fs::create_dir_all(&stale_admin)?;
        fs::write(
            stale_admin.join("gitdir"),
            "/nonexistent/unmounted-drive/wt/.git\n",
        )?;
        fs::write(stale_admin.join("HEAD"), "ref: refs/heads/main\n")?;

        let manager = WorkspaceManager::load_or_new(tmp.path())?;
        let ws_a = manager.add(&programs, repo_a.to_str().context("repo_a utf8")?, None)?;

        let repo_b_git = repo_b.join(".git");
        POST_WORKTREE_ADD_HOOK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |checkout_path: &Path| {
                fs::write(
                    checkout_path.join(".git"),
                    format!("gitdir: {}\n", repo_b_git.display()),
                )
                .expect("swap .git file");
            }));
        });

        let wt_root = tmp.path().join("worktrees");
        let cancel = CancellationToken::new();
        let err = manager
            .create_worktree(&wt_root, &programs, &ws_a.id, "raced-branch", true, &cancel)
            .expect_err("post-add common_dir mismatch must fail");
        assert!(
            err.to_string().contains("Workspace repository changed"),
            "{err:#}"
        );

        assert!(
            stale_admin.exists(),
            "unrelated stale admin entry must survive mismatch cleanup"
        );
        let entries: Vec<_> = fs::read_dir(repo_a.join(".git/worktrees"))?
            .map(|entry| entry.map(|item| item.file_name()))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        assert_eq!(entries, vec![OsStr::new("stale-unmounted")]);
        Ok(())
    }

    #[test]
    fn managed_worktrees_never_run_conversion_filters() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let programs = ProgramTable::default();
        let repo = tmp.path().join("repo");
        init_repo(&programs, &repo)?;
        git(&programs, &repo, &["config", "core.autocrlf", "false"])?;
        let pointer = format!(
            "version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize 12\n",
            "a".repeat(64)
        );
        fs::write(repo.join("asset.bin"), &pointer)?;
        fs::write(repo.join("plain"), "original\n")?;
        git(&programs, &repo, &["add", "asset.bin", "plain"])?;
        fs::write(
            repo.join(".gitattributes"),
            "asset.bin filter=lfs -text\nplain filter=Mixed.name\n",
        )?;
        git(&programs, &repo, &["add", ".gitattributes"])?;
        git(
            &programs,
            &repo,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "-m",
                "attributes",
            ],
        )?;
        let marker = tmp.path().join("ran");
        let command = format!(
            "echo ran > '{}'; cat",
            marker
                .display()
                .to_string()
                .replace('\\', "/")
                .replace('\'', "'\\''")
        );
        for key in [
            "filter.Mixed.name.clean",
            "filter.Mixed.name.smudge",
            "filter.lfs.process",
        ] {
            git(&programs, &repo, &["config", key, &command])?;
        }
        git(&programs, &repo, &["config", "filter.lfs.required", "true"])?;
        let config = fs::read(repo.join(".git/config"))?;
        let manager = WorkspaceManager::load_or_new(tmp.path())?;
        let source = manager.add(&programs, repo.to_str().context("repo utf8")?, None)?;
        let ws = manager.create_worktree(
            &tmp.path().join("trees"),
            &programs,
            &source.id,
            "filtered",
            true,
            &CancellationToken::new(),
        )?;
        let path = Path::new(&ws.path);
        assert_eq!(fs::read_to_string(path.join("asset.bin"))?, pointer);
        assert_eq!(fs::read_to_string(path.join("plain"))?, "original\n");
        assert!(!marker.exists());
        manager.check_archive(&programs, &ws.id, false)?;
        fs::write(path.join("plain"), "modified file\n")?;
        assert!(manager.remove_worktree(&programs, &ws.id, false).is_err());
        assert_eq!(fs::read_to_string(path.join("plain"))?, "modified file\n");
        fs::write(path.join("plain"), "original\n")?;
        manager.remove_worktree(&programs, &ws.id, false)?;
        assert!(!marker.exists());
        assert_eq!(fs::read(repo.join(".git/config"))?, config);
        Ok(())
    }

    #[test]
    fn managed_lfs_pointer_can_be_hydrated_by_user_git() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let programs = ProgramTable::default();
        let repo = tmp.path().join("repo");
        init_repo(&programs, &repo)?;
        if !run_git_raw(
            &programs,
            Some(&repo),
            ["lfs", "version"],
            WORKSPACE_GIT_TIMEOUT,
        )?
        .status
        .success()
        {
            return Ok(());
        }
        git(
            &programs,
            &repo,
            &["lfs", "install", "--local", "--skip-repo"],
        )?;
        fs::write(repo.join(".gitattributes"), "*.bin filter=lfs -text\n")?;
        fs::write(repo.join("data.bin"), b"sample bytes")?;
        git(&programs, &repo, &["add", ".gitattributes", "data.bin"])?;
        git(
            &programs,
            &repo,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "-m",
                "LFS",
            ],
        )?;
        let manager = WorkspaceManager::load_or_new(tmp.path())?;
        let source = manager.add(&programs, repo.to_str().context("repo utf8")?, None)?;
        let ws = manager.create_worktree(
            &tmp.path().join("trees"),
            &programs,
            &source.id,
            "assets",
            true,
            &CancellationToken::new(),
        )?;
        let path = Path::new(&ws.path);
        let asset = path.join("data.bin");
        assert!(
            fs::read_to_string(&asset)?.starts_with("version https://git-lfs.github.com/spec/v1")
        );
        manager.check_archive(&programs, &ws.id, false)?;
        git(&programs, path, &["lfs", "checkout"])?;
        assert_eq!(fs::read(&asset)?, b"sample bytes");
        fs::write(&asset, b"modified bytes")?;
        assert!(manager.check_archive(&programs, &ws.id, false).is_err());
        Ok(())
    }

    #[test]
    fn admin_ancestry_follows_volume_case_and_prefix_rules() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("Repo");
        let admin = root.join("nested/admin");
        fs::create_dir_all(&admin)?;
        let alias = tmp.path().join("repo");
        let insensitive = alias.try_exists()?;
        if !insensitive {
            fs::create_dir(&alias)?;
        }
        assert_eq!(inside_checkout(&admin, &alias)?, insensitive);
        // std canonicalization uses a verbatim prefix on Windows.
        assert!(inside_checkout(
            &fs::canonicalize(&admin)?,
            &dunce::canonicalize(&root)?
        )?);
        assert!(!inside_checkout(tmp.path(), &root)?);
        Ok(())
    }

    #[test]
    fn create_worktree_disables_fsmonitor_and_hooks() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let programs = ProgramTable::default();
        let repo = tmp.path().join("repo");
        init_repo(&programs, &repo)?;

        let fsmonitor_marker = tmp.path().join("fsmonitor-ran");
        let hook_marker = tmp.path().join("hook-ran");

        let fsmonitor_script = tmp.path().join("fsmonitor.sh");
        fs::write(
            &fsmonitor_script,
            format!("#!/bin/sh\ntouch \"{}\"\n", fsmonitor_marker.display()),
        )?;
        let hooks_dir = tmp.path().join("hooks");
        fs::create_dir_all(&hooks_dir)?;
        let post_checkout_hook = hooks_dir.join("post-checkout");
        fs::write(
            &post_checkout_hook,
            format!("#!/bin/sh\ntouch \"{}\"\n", hook_marker.display()),
        )?;
        let default_hook = repo.join(".git/hooks/post-checkout");
        fs::create_dir_all(default_hook.parent().context("hooks parent")?)?;
        fs::write(
            &default_hook,
            format!("#!/bin/sh\ntouch \"{}\"\n", hook_marker.display()),
        )?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for script in [&fsmonitor_script, &post_checkout_hook, &default_hook] {
                let mut perms = fs::metadata(script)?.permissions();
                perms.set_mode(0o755);
                fs::set_permissions(script, perms)?;
            }
        }

        // Configure both core.fsmonitor and core.hooksPath on the checkout.
        run_git_raw(
            &programs,
            Some(&repo),
            [
                "config",
                "core.fsmonitor",
                fsmonitor_script.to_str().context("fsmonitor utf8")?,
            ],
            WORKSPACE_GIT_TIMEOUT,
        )?;
        run_git_raw(
            &programs,
            Some(&repo),
            [
                "config",
                "core.hooksPath",
                hooks_dir.to_str().context("hooks utf8")?,
            ],
            WORKSPACE_GIT_TIMEOUT,
        )?;

        let manager = WorkspaceManager::load_or_new(tmp.path())?;
        let ws = manager.add(&programs, repo.to_str().context("repo utf8")?, None)?;

        let wt_root = tmp.path().join("worktrees");
        let cancel = CancellationToken::new();
        let created = manager.create_worktree(
            &wt_root,
            &programs,
            &ws.id,
            "hardened-branch",
            true,
            &cancel,
        )?;
        assert_eq!(created.branch.as_deref(), Some("hardened-branch"));
        assert!(
            !fsmonitor_marker.exists(),
            "core.fsmonitor must not execute during workspace operations"
        );
        assert!(
            !hook_marker.exists(),
            "post-checkout hook must not execute during create_worktree"
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn scoped_workspace_rejects_unknown_and_foreign_without_spawning_git() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir()?;
        let programs = ProgramTable::default();
        let repo_a = tmp.path().join("repo-a");
        let repo_b = tmp.path().join("repo-b");
        init_repo(&programs, &repo_a)?;
        init_repo(&programs, &repo_b)?;

        let manager = WorkspaceManager::load_or_new(tmp.path())?;
        let ws_a = manager.add(&programs, repo_a.to_str().context("repo_a utf8")?, None)?;
        let ws_b = manager.add(&programs, repo_b.to_str().context("repo_b utf8")?, None)?;

        let git_log = tmp.path().join("git-invocations.log");
        let wrapper = tmp.path().join("git-wrapper.sh");
        fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\necho invoked >> '{}'\nexec git \"$@\"\n",
                git_log.display()
            ),
        )?;
        let mut perms = fs::metadata(&wrapper)?.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&wrapper, perms)?;

        let daemon_toml = tmp.path().join("daemon.toml");
        fs::write(
            &daemon_toml,
            format!("[programs.git]\ncommand = '{}'\n", wrapper.display()),
        )?;
        let counting_programs = ProgramTable::from_settings_file(&daemon_toml)?;

        let unknown_err = manager
            .scoped_workspace(&counting_programs, &ws_a.id, "ws-999")
            .expect_err("unknown workspace must fail");
        assert!(!git_log.exists(), "unknown workspace must not spawn git");

        let foreign_err = manager
            .scoped_workspace(&counting_programs, &ws_a.id, &ws_b.id)
            .expect_err("foreign workspace must fail");
        assert!(!git_log.exists(), "foreign workspace must not spawn git");
        assert_eq!(unknown_err.to_string(), foreign_err.to_string());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "Test simulates an interrupted worktree archive"
    )]
    fn remove_worktree_and_restore_match_git_entry_by_folder_identity() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir()?;
        let programs = ProgramTable::default();
        let repo = tmp.path().join("repo");
        init_repo(&programs, &repo)?;

        let manager = WorkspaceManager::load_or_new(tmp.path())?;
        let source = manager.add(&programs, repo.to_str().context("repo utf8")?, None)?;
        let trees = tmp.path().join("trees");
        let ws = manager.create_worktree(
            &trees,
            &programs,
            &source.id,
            "aliased-wt",
            true,
            &CancellationToken::new(),
        )?;
        let path = PathBuf::from(&ws.path);
        let staged = path.with_file_name(REMOVING_DIR);
        let keep = path.join("keep.txt");
        fs::write(&keep, "do not delete")?;

        // Point Git's worktree admin entry at a symlink alias of `trees`.
        let alias = tmp.path().join("trees-alias");
        std::os::unix::fs::symlink(&trees, &alias)?;
        let slot_name = path
            .parent()
            .and_then(Path::file_name)
            .context("slot name")?;
        let aliased_checkout = alias.join(slot_name).join(CHECKOUT_DIR);
        let worktrees_dir = repo.join(".git/worktrees");
        let mut updated_admin = false;
        for entry in fs::read_dir(&worktrees_dir)? {
            let entry_path = entry?.path();
            let gitdir_file = entry_path.join("gitdir");
            if gitdir_file.is_file() {
                fs::write(
                    &gitdir_file,
                    format!("{}/.git\n", aliased_checkout.display()),
                )?;
                updated_admin = true;
            }
        }
        assert!(updated_admin, "expected a worktree admin entry");
        let common = common_dir(&programs, &repo)?;
        assert_eq!(list_worktrees(&programs, &common)?.len(), 2);

        // Wrapper that fails `git worktree remove` while leaving the entry in Git.
        let wrapper = tmp.path().join("git-fail-remove.sh");
        fs::write(
            &wrapper,
            "#!/bin/sh\ncase \" $* \" in\n  *\" worktree remove \"*)\n    echo 'simulated remove failure' >&2\n    exit 1\n    ;;\nesac\nexec git \"$@\"\n",
        )?;
        let mut perms = fs::metadata(&wrapper)?.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&wrapper, perms)?;
        let daemon_toml = tmp.path().join("daemon.toml");
        fs::write(
            &daemon_toml,
            format!("[programs.git]\ncommand = '{}'\n", wrapper.display()),
        )?;
        let failing_programs = ProgramTable::from_settings_file(&daemon_toml)?;

        // Case 1: remove_worktree fails `git worktree remove` (alias spelling) and must not delete.
        let err = manager
            .remove_worktree(&failing_programs, &ws.id, true)
            .expect_err("must not delete while Git still lists the worktree");
        assert!(err.to_string().contains("Nothing was deleted"), "{err:#}");
        assert!(keep.is_file(), "checkout files must stay on disk");
        assert!(is_missing(&staged), "staged folder must be moved back");
        assert_eq!(list_worktrees(&programs, &common)?.len(), 2);

        // Case 2: interrupted removal (renamed to `removing`) must restore the checkout.
        manager.record_removal(&ws.id, true)?;
        fs::rename(&path, &staged)?;
        manager.check_archive(&programs, &ws.id, true)?;
        assert!(keep.is_file(), "restored checkout files must stay on disk");
        assert!(is_missing(&staged), "staged folder must be moved back");
        assert_eq!(list_worktrees(&programs, &common)?.len(), 2);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "Test simulates an interrupted worktree archive"
    )]
    fn remove_worktree_and_restore_preserve_direct_symlink_checkout() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir()?;
        let programs = ProgramTable::default();
        let repo = tmp.path().join("repo");
        init_repo(&programs, &repo)?;

        let manager = WorkspaceManager::load_or_new(tmp.path())?;
        let source = manager.add(&programs, repo.to_str().context("repo utf8")?, None)?;
        let trees = tmp.path().join("trees");
        let ws = manager.create_worktree(
            &trees,
            &programs,
            &source.id,
            "direct-link-wt",
            true,
            &CancellationToken::new(),
        )?;
        let path = PathBuf::from(&ws.path);
        let staged = path.with_file_name(REMOVING_DIR);
        let keep = path.join("keep.txt");
        fs::write(&keep, "do not delete")?;

        // Point Git's worktree admin entry at a symlink pointing directly at `<slot>/checkout`.
        let direct_link = tmp.path().join("direct-checkout-link");
        std::os::unix::fs::symlink(&path, &direct_link)?;
        let worktrees_dir = repo.join(".git/worktrees");
        let mut updated_admin = false;
        for entry in fs::read_dir(&worktrees_dir)? {
            let entry_path = entry?.path();
            let gitdir_file = entry_path.join("gitdir");
            if gitdir_file.is_file() {
                fs::write(&gitdir_file, format!("{}/.git\n", direct_link.display()))?;
                updated_admin = true;
            }
        }
        assert!(updated_admin, "expected a worktree admin entry");
        let common = common_dir(&programs, &repo)?;
        assert_eq!(list_worktrees(&programs, &common)?.len(), 2);

        // Wrapper that fails `git worktree remove` while leaving the entry in Git.
        let wrapper = tmp.path().join("git-fail-remove.sh");
        fs::write(
            &wrapper,
            "#!/bin/sh\ncase \" $* \" in\n  *\" worktree remove \"*)\n    echo 'simulated remove failure' >&2\n    exit 1\n    ;;\nesac\nexec git \"$@\"\n",
        )?;
        let mut perms = fs::metadata(&wrapper)?.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&wrapper, perms)?;
        let daemon_toml = tmp.path().join("daemon.toml");
        fs::write(
            &daemon_toml,
            format!("[programs.git]\ncommand = '{}'\n", wrapper.display()),
        )?;
        let failing_programs = ProgramTable::from_settings_file(&daemon_toml)?;

        // Case 1: remove_worktree fails `git worktree remove` (direct symlink) and must not delete.
        let err = manager
            .remove_worktree(&failing_programs, &ws.id, true)
            .expect_err("must not delete while Git still lists the worktree");
        assert!(err.to_string().contains("Nothing was deleted"), "{err:#}");
        assert!(keep.is_file(), "checkout files must stay on disk");
        assert!(is_missing(&staged), "staged folder must be moved back");
        assert_eq!(list_worktrees(&programs, &common)?.len(), 2);

        // Case 2: interrupted removal (renamed to `removing`) must restore the checkout.
        manager.record_removal(&ws.id, true)?;
        fs::rename(&path, &staged)?;
        manager.check_archive(&programs, &ws.id, true)?;
        assert!(keep.is_file(), "restored checkout files must stay on disk");
        assert!(is_missing(&staged), "staged folder must be moved back");
        assert_eq!(list_worktrees(&programs, &common)?.len(), 2);
        Ok(())
    }

    #[test]
    fn retry_directory_rename_succeeds_after_transient_windows_errors() -> Result<()> {
        let mut errors = vec![Some(5), Some(32), Some(33), None].into_iter();
        let mut sleeps = Vec::new();
        retry_directory_rename(
            || match errors.next().flatten() {
                Some(code) => Err(std::io::Error::from_raw_os_error(code)),
                None => Ok(()),
            },
            |duration| sleeps.push(duration),
        )?;
        assert_eq!(
            sleeps,
            vec![
                std::time::Duration::from_millis(10),
                std::time::Duration::from_millis(20),
                std::time::Duration::from_millis(40),
            ]
        );
        Ok(())
    }

    #[test]
    fn retry_directory_rename_stops_on_non_transient_error() {
        let mut attempts = 0;
        let mut sleeps = 0;
        let error = retry_directory_rename(
            || {
                attempts += 1;
                Err(std::io::Error::from_raw_os_error(2))
            },
            |_| sleeps += 1,
        )
        .expect_err("non-transient error must fail immediately");
        assert_eq!(attempts, 1);
        assert_eq!(sleeps, 0);
        assert_eq!(error.raw_os_error(), Some(2));
    }

    #[test]
    fn retry_directory_rename_exhausts_budget_and_returns_last_error() {
        let mut sleeps = Vec::new();
        let error = retry_directory_rename(
            || Err(std::io::Error::from_raw_os_error(5)),
            |duration| sleeps.push(duration),
        )
        .expect_err("persistent error must fail once budget expires");
        assert_eq!(error.raw_os_error(), Some(5));
        assert_eq!(
            sleeps.into_iter().sum::<std::time::Duration>(),
            RENAME_RETRY_BUDGET
        );
    }
}
