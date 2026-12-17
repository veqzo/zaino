use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use tokio_util::sync::CancellationToken;
use zaino_protocol::WorkspaceDto;

use super::{WORKSPACE_GIT_TIMEOUT, WorkspaceManager, now_epoch_ms};
use crate::git::{GitOutput, run_git_raw, with_git_cancellation};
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
            .context("Workspace has no pinned Git common directory")?;
        let reference = format!("refs/heads/{branch}");
        with_git_cancellation(Some(cancellation.clone()), || {
            ensure!(!branch.starts_with('-'), "invalid worktree branch");
            let actual = common_dir(programs, cwd)?;
            ensure!(actual == common, "Workspace repository changed");
            git(programs, cwd, &["check-ref-format", &reference])?;
            if !new_branch {
                git(programs, cwd, &["show-ref", "--verify", &reference])?;
            }
            Ok(())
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
        let mut args = vec![
            "-c",
            "core.hooksPath=",
            "worktree",
            "add",
            "--no-guess-remote",
        ];
        if new_branch {
            args.extend(["-b", branch, "--", path_str, "HEAD"]);
        } else {
            args.extend(["--", path_str, branch]);
        }
        let created = git(programs, cwd, &args).and_then(|_| {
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
                if path.join(".git").is_file()
                    && let Err(cleanup) = git(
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
        if let Err(error) = git(programs, &common, &args) {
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
    let output = run_git_raw(programs, Some(cwd), args, WORKSPACE_GIT_TIMEOUT)?;
    if !output.status.success() {
        bail!("git {} failed: {}", args[0], output.stderr_lossy().trim());
    }
    Ok(output)
}
