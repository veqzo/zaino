use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use tokio_util::sync::CancellationToken;
use zaino_protocol::WorkspaceDto;

use super::{WORKSPACE_GIT_TIMEOUT, WorkspaceManager, now_epoch_ms};
use crate::git::{GitOutput, WorkspaceGitAccess, run_workspace_git_raw, with_git_cancellation};
use crate::programs::ProgramTable;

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
        let workspace = self.get(target)?;
        if source != target {
            let verified_pin = |ws: &WorkspaceDto| -> Result<PathBuf> {
                // Legacy entries without a recorded common_dir cannot be lazily pinned
                // because the checkout may already be tampered; refuse scoping across IDs.
                let pinned = self
                    .pinned_common_dir(&ws.id)?
                    .context("Unknown Workspace")?;
                let actual = common_dir(programs, Path::new(&ws.path))?;
                ensure!(pinned == actual, "Unknown Workspace");
                Ok(pinned)
            };
            let source_ws = self.get(source)?;
            ensure!(
                verified_pin(&source_ws)? == verified_pin(&workspace)?,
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
            .prefix("worktree-")
            .tempdir_in(root)?;
        let path = slot.path().join("checkout");
        let path_str = path.to_str().context("Workspace path is not UTF-8")?;

        // After the cancellation check, let Git and registry publication finish together.
        ensure!(!cancellation.is_cancelled(), "worktree creation cancelled");
        let mut args = vec!["worktree", "add", "--no-guess-remote"];
        if let Some(start_point) = start_point.as_deref() {
            args.extend(["-b", branch, "--", path_str, start_point]);
        } else {
            args.extend(["--", path_str, branch]);
        }
        let created = git_mutating(programs, &common, &args).and_then(|_| {
            #[cfg(test)]
            run_post_worktree_add_hook(&path);

            let dot_git = path.join(".git");
            let dot_git_is_regular_file =
                fs::symlink_metadata(&dot_git).is_ok_and(|meta| meta.is_file());
            let actual_common = common_dir(programs, &path).ok();
            if !dot_git_is_regular_file || actual_common.as_ref() != Some(&common) {
                if let Some(live_common) = actual_common
                    && let Err(cleanup) = git_mutating(
                        programs,
                        &live_common,
                        &["worktree", "remove", "--force", "--", path_str],
                    )
                {
                    tracing::debug!(?cleanup, "could not remove mismatched worktree");
                }
                bail!("Workspace repository changed");
            }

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
            };
            updated.by_path.insert(path.clone(), id.clone());
            updated.managed_worktrees.insert(id.clone(), common.clone());
            updated.common_dirs.insert(id.clone(), common.clone());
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
                if fs::symlink_metadata(path.join(".git")).is_ok_and(|meta| meta.is_file())
                    && common_dir(programs, &path).ok().as_ref() == Some(&common)
                    && let Err(cleanup) = git_mutating(
                        programs,
                        &common,
                        &["worktree", "remove", "--force", "--", path_str],
                    )
                {
                    drop(slot.keep());
                    return Err(error.context(format!("cleanup failed at {path_str}: {cleanup:#}")));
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
        if path.try_exists()? {
            ensure!(
                dunce::canonicalize(&path)? == path
                    && fs::symlink_metadata(path.join(".git"))
                        .is_ok_and(|metadata| metadata.is_file()),
                "managed worktree path has changed"
            );
            let top = git(programs, &path, &["rev-parse", "--show-toplevel"])?;
            ensure!(
                dunce::canonicalize(top.stdout_lossy().trim_end_matches(['\r', '\n']))? == path
                    && common_dir(programs, &path)? == common,
                "managed worktree path has changed"
            );
            if !force {
                let status = git(
                    programs,
                    &path,
                    &[
                        "status",
                        "--porcelain=v1",
                        "--untracked-files=all",
                        "--ignore-submodules=none",
                    ],
                )?;
                ensure!(
                    status.stdout_lossy().is_empty(),
                    "worktree has uncommitted changes; confirmation required"
                );
            }
        } else {
            ensure!(
                fs::symlink_metadata(&path)
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
                "managed worktree path has changed"
            );
        }
        Ok(())
    }

    pub(crate) fn remove_worktree(
        &self,
        programs: &ProgramTable,
        id: &str,
        force: bool,
    ) -> Result<()> {
        self.check_archive(programs, id, force)?;
        let (path, common) = self.managed_worktree(id)?;
        let path_str = path.to_str().context("Workspace path is not UTF-8")?;
        let mut args = vec!["worktree", "remove"];
        if force {
            args.push("--force");
        }
        args.extend(["--", path_str]);
        if let Err(error) = git_mutating(programs, &common, &args) {
            // A previous attempt can have removed the worktree before registry publication failed.
            let output = git(
                programs,
                &common,
                &["worktree", "list", "--porcelain", "-z"],
            )?;
            let listed = output.stdout_lossy().split('\0').any(|line| {
                line.strip_prefix("worktree ")
                    .is_some_and(|entry| Path::new(entry) == path)
            });
            if listed || path.try_exists()? {
                return Err(error);
            }
        }

        let mut registry = self
            .inner
            .lock()
            .map_err(|_| super::WorkspaceError::LockPoisoned)?;
        let mut updated = registry.clone();
        updated.by_path.remove(&path);
        updated.managed_worktrees.remove(id);
        updated.common_dirs.remove(id);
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

    fn pinned_common_dir(&self, id: &str) -> Result<Option<PathBuf>> {
        let registry = self
            .inner
            .lock()
            .map_err(|_| super::WorkspaceError::LockPoisoned)?;
        Ok(registry
            .common_dirs
            .get(id)
            .or_else(|| registry.managed_worktrees.get(id))
            .cloned())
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

pub(super) fn verify_gitdir_backref(
    programs: &ProgramTable,
    repo_dir: &Path,
    dot_git: &Path,
) -> Result<()> {
    let output = git(
        programs,
        repo_dir,
        &["rev-parse", "--path-format=absolute", "--git-dir"],
    )?;
    let gitdir_raw = output.stdout_lossy();
    let gitdir = dunce::canonicalize(gitdir_raw.trim_end_matches(['\r', '\n']))
        .context("resolve Git directory")?;
    let backref_path = gitdir.join("gitdir");
    let backref_raw = fs::read_to_string(&backref_path).with_context(|| {
        format!(
            ".git file target {} has no gitdir back-reference",
            gitdir.display()
        )
    })?;
    let backref_trimmed = backref_raw.trim_end_matches(['\r', '\n']);
    let backref = Path::new(backref_trimmed);
    let resolved = if backref.is_absolute() {
        backref.to_path_buf()
    } else {
        gitdir.join(backref)
    };
    let resolved_canonical = dunce::canonicalize(&resolved)
        .with_context(|| format!("resolve gitdir back-reference {}", resolved.display()))?;
    ensure!(
        resolved_canonical == dot_git,
        ".git file target {} does not point back to {}",
        gitdir.display(),
        dot_git.display()
    );
    Ok(())
}

pub(super) fn common_dir(programs: &ProgramTable, cwd: &Path) -> Result<PathBuf> {
    let output = git(
        programs,
        cwd,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let value = output.stdout_lossy();
    dunce::canonicalize(value.trim_end_matches(['\r', '\n']))
        .context("resolve Git common directory")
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
        let ws_a = manager.add(&programs, repo_a.to_str().context("repo_a utf8")?)?;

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
        let ws = manager.add(&programs, repo.to_str().context("repo utf8")?)?;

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
}
