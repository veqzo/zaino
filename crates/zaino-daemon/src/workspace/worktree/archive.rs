use super::{IsolatedCheckout, ProgramTable, Result, WorkspaceGitAccess, bail};
use super::{
    WorkspaceManager, common_dir, ensure_no_nested_worktree, git, in_daemon_slot, is_missing,
    verify_and_resolve_common_dir, with_isolated_checkout,
};
use anyhow::{Context, ensure};
use std::collections::HashSet;
use std::fs;
use std::path::Path;

fn has_private_changes(entries: &[u8], status: &[u8]) -> bool {
    let skipped: HashSet<_> = entries
        .split(|byte| *byte == 0)
        .filter(|entry| matches!(entry.first(), Some(b'S' | b's')))
        .filter_map(|entry| entry.splitn(2, |byte| *byte == b'\t').nth(1))
        .collect();
    // A sparse checkout omits skipped paths that the private index expects.
    status.split(|byte| *byte == 0).any(|record| {
        !record.is_empty()
            && !record
                .strip_prefix(b" D ")
                .is_some_and(|path| skipped.contains(path))
    })
}

fn check_checkout(programs: &ProgramTable, repo: &IsolatedCheckout, force: bool) -> Result<()> {
    let entries = repo
        .run(
            programs,
            &["ls-files", "-v", "--stage", "-z"],
            WorkspaceGitAccess::ReadOnly,
        )
        .context("Cannot verify Git checkout state")?;
    let mut submodules = false;
    let mut flagged = false;
    for entry in entries.stdout.split(|byte| *byte == 0) {
        submodules |= matches!(entry, [_, b' ', rest @ ..] if rest.starts_with(b"160000 "));
        // -v uses S for skip-worktree and lowercase tags for assume-unchanged.
        flagged |= matches!(entry.first(), Some(b'S' | b'a'..=b'z'));
    }
    // Recursive status loads each submodule's own config, so
    // `--ignore-submodules=dirty` keeps it out of the submodules.
    let status = |checkout: &IsolatedCheckout| {
        checkout
            .run(
                programs,
                &[
                    "status",
                    "--porcelain=v1",
                    "-z",
                    "--no-renames",
                    "--untracked-files=all",
                    "--ignore-submodules=dirty",
                ],
                WorkspaceGitAccess::ReadOnly,
            )
            .context("Cannot verify Git checkout state")
    };
    let mut result = status(repo)?;
    if force {
        return Ok(());
    }
    // Keep staged changes from the real index. Only a clean result can hide
    // edits that require a second comparison against an unflagged HEAD.
    let mut dirty = !result.stdout.is_empty();
    if flagged && !dirty && result.stderr.is_empty() {
        let private = IsolatedCheckout {
            directory: repo.directory.clone(),
            worktree: repo.worktree.clone(),
            objects: repo.objects.clone(),
            index: repo.directory.join("index"),
        };
        let read = private.run(
            programs,
            &["read-tree", "HEAD"],
            WorkspaceGitAccess::Mutating,
        )?;
        ensure!(read.stderr.is_empty(), "Cannot build private Git index");
        result = status(&private)?;
        dirty = has_private_changes(&entries.stdout, &result.stdout);
    }
    let mut reasons = Vec::new();
    if submodules {
        reasons.push("contains submodules".to_owned());
    }
    if dirty {
        reasons.push("has uncommitted changes".to_owned());
    }
    for output in [entries, result] {
        if !output.stderr.is_empty() {
            let warning = crate::git::redact_git_text(output.stderr_lossy().trim());
            reasons.push(format!(
                "Git warning: {}",
                warning.chars().take(512).collect::<String>()
            ));
        }
    }
    ensure!(
        reasons.is_empty(),
        "worktree {}; confirmation required",
        reasons.join(" and ")
    );
    Ok(())
}

impl WorkspaceManager {
    pub(crate) fn check_scheduled(
        &self,
        programs: &ProgramTable,
        source: &str,
        id: &str,
        branch: &str,
        remove: bool,
    ) -> Result<()> {
        let target = self.scoped_workspace(programs, source, id)?;
        let base = self.get(source)?;
        let verify = |path: &Path, common: &Path| {
            ensure!(
                common_dir(programs, path)? == common
                    && common_dir(programs, Path::new(&base.path))? == common,
                "repository changed"
            );
            if remove {
                with_isolated_checkout(programs, path, common, |repo| {
                    check_checkout(programs, repo, false)
                })?;
            }
            let head = git(programs, path, &["symbolic-ref", "HEAD"])?;
            ensure!(
                head.stdout_lossy().trim() == format!("refs/heads/{branch}"),
                "branch changed"
            );
            let files = git(programs, path, &["ls-files", "--others", "-z"])?;
            ensure!(
                files.stdout.is_empty() && files.stderr.is_empty(),
                "uncommitted files"
            );
            let commit = git(
                programs,
                Path::new(&base.path),
                &["rev-parse", "--verify", "HEAD^{commit}"],
            )?;
            git(
                programs,
                path,
                &[
                    "merge-base",
                    "--is-ancestor",
                    "HEAD",
                    commit.stdout_lossy().trim(),
                ],
            )
            .context("unmerged commits")?;
            Ok(())
        };
        if remove {
            self.remove_checked(programs, id, false, verify)
        } else {
            self.check_archive(programs, id, false)?;
            let (_, common) = self.managed_worktree(id)?;
            verify(Path::new(&target.path), &common)
        }
    }

    pub(crate) fn check_child(
        &self,
        programs: &ProgramTable,
        caller: &zaino_protocol::SessionDto,
        id: &str,
        force: bool,
    ) -> Result<()> {
        ensure!(id != caller.workspace_id, "Cannot archive own Workspace");
        let owner = self
            .inner
            .lock()
            .map_err(|_| super::super::WorkspaceError::LockPoisoned)?
            .created_by_session_id
            .get(id)
            .cloned();
        ensure!(
            owner.as_deref() == Some(&caller.id),
            "Only the Workspace creator can archive it"
        );
        let (path, common) = self.managed_worktree(id)?;
        self.scoped_workspace(programs, &caller.workspace_id, id)?;
        let source = self.get(&caller.workspace_id)?;
        ensure!(
            in_daemon_slot(&path)
                && dunce::canonicalize(&path)? == path
                && !same_file::is_same_file(Path::new(&source.path), &path)?,
            "Unsafe Workspace path"
        );
        let verified = verify_and_resolve_common_dir(programs, &path)?;
        ensure!(
            verified.is_linked_worktree && verified.common_dir == common,
            "Expected linked worktree"
        );
        ensure!(
            fs::symlink_metadata(verified.git_dir.join("index"))
                .context("Missing Git index")?
                .is_file(),
            "Unsafe Git index"
        );
        ensure_no_nested_worktree(programs, &common, &path, true)?;
        self.check_archive(programs, id, force)?;
        if force {
            // A child archive must still verify the checkout after confirmation.
            with_isolated_checkout(programs, &path, &common, |repo| {
                check_checkout(programs, repo, true)
            })?;
        }
        let local = git(
            programs,
            &path,
            &["rev-list", "--max-count=1", "HEAD", "--not", "--remotes"],
        )?;
        ensure!(local.stderr.is_empty(), "Cannot verify remote Git state");
        ensure!(
            force || local.stdout.is_empty(),
            "Worktree has unpushed commits"
        );
        Ok(())
    }

    fn ensure_no_nested_workspace(&self, id: &str, path: &Path) -> Result<()> {
        let staged = path.with_file_name(super::REMOVING_DIR);
        let removing = self.removal_started(id)? && !is_missing(&staged);
        for workspace in self.list()? {
            if workspace.id == id {
                continue;
            }
            let registered = Path::new(&workspace.path);
            let inside = |candidate: &Path| {
                candidate.ancestors().any(|ancestor| {
                    super::is_same_folder(ancestor, path)
                        || (removing && super::is_same_folder(ancestor, &staged))
                })
            };
            if inside(registered) || dunce::canonicalize(registered).is_ok_and(|p| inside(&p)) {
                bail!(
                    "Cannot archive because it contains Workspace {} ({}); nothing was deleted",
                    workspace.name,
                    workspace.path
                );
            }
        }
        Ok(())
    }

    // A Git status alone misses another edit to an already dirty file.
    // Include ignored files too: removal deletes them with the checkout.
    pub(crate) fn archive_revision(&self, programs: &ProgramTable, id: &str) -> Result<String> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let (path, common) = self.managed_worktree(id)?;
        let mut revision = DefaultHasher::new();
        id.hash(&mut revision);
        if path.join(".git").try_exists()? {
            with_isolated_checkout(programs, &path, &common, |repo| {
                fs::read(repo.directory.join("HEAD"))?.hash(&mut revision);
                repo.run(
                    programs,
                    &["ls-files", "--stage", "-z"],
                    WorkspaceGitAccess::ReadOnly,
                )?
                .stdout
                .hash(&mut revision);
                Ok(())
            })?;
        }
        let mut dirs = vec![path];
        while let Some(dir) = dirs.pop() {
            let mut entries = fs::read_dir(dir)?.collect::<std::io::Result<Vec<_>>>()?;
            entries.sort_unstable_by_key(fs::DirEntry::file_name);
            for entry in entries {
                let meta = entry.metadata()?;
                entry.path().hash(&mut revision);
                meta.file_type().hash(&mut revision);
                meta.len().hash(&mut revision);
                meta.modified()?.hash(&mut revision);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt as _;
                    (meta.ino(), meta.ctime(), meta.ctime_nsec(), meta.mode()).hash(&mut revision);
                }
                if meta.is_dir() && !crate::import::is_store_link(&meta) {
                    dirs.push(entry.path());
                }
            }
        }
        Ok(format!("{:016x}", revision.finish()))
    }

    pub(crate) fn check_archive(
        &self,
        programs: &ProgramTable,
        id: &str,
        force: bool,
    ) -> Result<()> {
        let (path, common) = self.managed_worktree(id)?;
        self.ensure_no_nested_workspace(id, &path)?;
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
                        check_checkout(programs, repo, false)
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
}
