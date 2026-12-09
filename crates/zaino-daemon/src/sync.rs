//! Peer-to-peer Store synchronization across Machines via system `git`.

use std::fmt;
use std::path::{Path, PathBuf};

use thiserror::Error;
use zaino_config::MachineName;

use crate::generate::{GenerateError, GenerateReport, run_generate_for_sync};
use crate::git::{
    DEFAULT_GIT_TIMEOUT, GitError, is_local_repo, redact_git_arg, redact_git_text, run_git,
    run_git_raw, run_git_raw_with_protocol, run_git_with_protocol,
};
use crate::identity::{MachineIdentityError, load_local_settings};
use crate::paths::DaemonPaths;

/// Summary returned by [`run_sync`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncReport {
    /// Active Machine identity used for commit messages and generation.
    pub machine: MachineName,
    /// Configured git remote URL (with any embedded userinfo redacted for display).
    pub remote: String,
    /// Active Store branch synchronized with `origin`.
    pub branch: String,
    /// Store-relative paths included in the automatic pre-sync commit, if any.
    pub committed_paths: Vec<PathBuf>,
    /// Short or full commit SHA created during auto-commit, if a commit was made.
    pub commit_sha: Option<String>,
    /// Whether `git pull --rebase` ran against an existing remote branch.
    pub pulled_rebased: bool,
    /// Whether local commits were pushed to `origin`.
    pub pushed: bool,
    /// Native generation report after synchronization.
    pub generate: GenerateReport,
}

/// Errors produced while synchronizing `~/.zaino` across Machines.
#[derive(Debug, Error)]
pub enum SyncError {
    /// Resolving or loading Machine-local settings failed.
    #[error(transparent)]
    Identity(#[from] MachineIdentityError),
    /// The Store directory does not exist yet.
    #[error(
        "store directory `{path}` does not exist; run `zaino-daemon init --machine <name>` first"
    )]
    MissingStore {
        /// Missing Store root path.
        path: PathBuf,
    },
    /// No git remote URL is configured in Machine-local settings.
    #[error(
        "no git remote configured for machine `{machine}`; run `zaino-daemon init --machine {machine} --remote <url>`"
    )]
    MissingRemote {
        /// Active Machine identity.
        machine: MachineName,
    },
    /// A `git rebase` was already in progress when `sync` started.
    #[error(
        "store repository `{store_root}` has a rebase in progress; finish or abort it with plain `git` before running sync"
    )]
    RebaseInProgress {
        /// Store root path.
        store_root: PathBuf,
    },
    /// The Store repository is in detached `HEAD` state.
    #[error(
        "store repository `{store_root}` is in detached HEAD state; checkout a branch before syncing"
    )]
    DetachedHead {
        /// Store root path.
        store_root: PathBuf,
    },
    /// Fetching from the configured remote failed.
    #[error("git remote `{remote}` is unreachable: {detail}")]
    RemoteUnreachable {
        /// Redacted remote URL.
        remote: String,
        /// Trimmed git stderr detail.
        detail: String,
    },
    /// The remote default branch name is not a valid git branch name.
    #[error("remote default branch `{branch}` is not a valid git branch name")]
    InvalidRemoteBranch {
        /// Branch name reported by the remote.
        branch: String,
    },
    /// `git pull --rebase` hit a conflict; rebase was aborted and Store was restored.
    #[error("{0}")]
    RebaseConflict(RebaseConflictError),
    /// A `git` subprocess failed or timed out.
    #[error(transparent)]
    Git(#[from] GitError),
    /// Running `generate` after sync failed.
    #[error(transparent)]
    Generate(#[from] GenerateError),
}

/// Details of an aborted rebase conflict during [`run_sync`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebaseConflictError {
    /// Store-relative paths that conflicted during rebase.
    pub files: Vec<PathBuf>,
    /// Store root where the user can resolve the conflict with plain `git`.
    pub store_root: PathBuf,
}

impl fmt::Display for RebaseConflictError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "sync aborted due to rebase conflict; Store `{}` was restored to its pre-sync state and no native files were written.",
            self.store_root.display()
        )?;
        if self.files.is_empty() {
            write!(f, "Git did not report any conflicting files.")?;
        } else {
            write!(f, "Conflicting files:")?;
            for path in &self.files {
                write!(f, "\n  - {}", path.display())?;
            }
        }
        Ok(())
    }
}

/// Runs Store git sync (`commit`, `pull --rebase`, `push`, and `generate`) for `machine`.
pub fn run_sync(paths: &DaemonPaths, machine: &MachineName) -> Result<SyncReport, SyncError> {
    let store_root = paths.store_root().as_path();
    if !store_root.is_dir() {
        return Err(SyncError::MissingStore {
            path: store_root.to_path_buf(),
        });
    }

    let remote = load_local_settings(paths)?
        .and_then(|settings| settings.remote)
        .ok_or_else(|| SyncError::MissingRemote {
            machine: machine.clone(),
        })?;
    let allow_file = is_local_repo(&remote);

    ensure_store_git_repo(store_root, &remote)?;

    if is_rebase_in_progress(store_root)? {
        return Err(SyncError::RebaseInProgress {
            store_root: store_root.to_path_buf(),
        });
    }

    let pre_sync_head = rev_parse_head_opt(store_root)?;
    let mut branch = current_branch(store_root)?;

    let fetch_out = run_git_raw_with_protocol(
        Some(store_root),
        ["fetch", "origin"],
        DEFAULT_GIT_TIMEOUT,
        allow_file,
    )?;
    if !fetch_out.status.success() {
        return Err(SyncError::RemoteUnreachable {
            remote: redact_git_arg(&remote),
            detail: redact_git_text(fetch_out.stderr_lossy().trim()),
        });
    }

    let mut has_remote_branch = ref_exists(store_root, &format!("refs/remotes/origin/{branch}"))?;
    if !has_remote_branch
        && pre_sync_head.is_none()
        && let Some(remote_default) = detect_remote_default_branch(store_root, allow_file)?
    {
        validate_branch_name(store_root, &remote_default)?;
        if ref_exists(store_root, &format!("refs/remotes/origin/{remote_default}"))? {
            run_git(
                Some(store_root),
                [
                    "symbolic-ref",
                    "HEAD",
                    &format!("refs/heads/{remote_default}"),
                ],
            )?;
            branch = remote_default;
            has_remote_branch = true;
        }
    }

    let (committed_paths, commit_sha) = auto_commit_pending_changes(store_root, machine)?;
    let created_commit = commit_sha.is_some();

    let mut pulled_rebased = false;
    if has_remote_branch {
        let pull_refspec = format!("refs/heads/{branch}");
        let pull_args = ["pull", "--rebase", "origin", "--", pull_refspec.as_str()];
        let pull_out = match run_git_raw_with_protocol(
            Some(store_root),
            pull_args,
            DEFAULT_GIT_TIMEOUT,
            allow_file,
        ) {
            Ok(output) => output,
            Err(err) => {
                cleanup_failed_sync(store_root, pre_sync_head.as_deref(), created_commit);
                return Err(SyncError::Git(err));
            }
        };
        if !pull_out.status.success() {
            let (in_rebase, unmerged) = match is_rebase_in_progress(store_root) {
                Ok(in_rebase) => match list_unmerged_files(store_root) {
                    Ok(unmerged) => (in_rebase, unmerged),
                    Err(err) => {
                        cleanup_failed_sync(store_root, pre_sync_head.as_deref(), created_commit);
                        return Err(SyncError::Git(err));
                    }
                },
                Err(err) => {
                    cleanup_failed_sync(store_root, pre_sync_head.as_deref(), created_commit);
                    return Err(SyncError::Git(err));
                }
            };
            cleanup_failed_sync(store_root, pre_sync_head.as_deref(), created_commit);
            if in_rebase || !unmerged.is_empty() {
                return Err(SyncError::RebaseConflict(RebaseConflictError {
                    files: unmerged,
                    store_root: store_root.to_path_buf(),
                }));
            }
            let code = pull_out
                .status
                .code()
                .map_or_else(|| "signal".to_owned(), |c| c.to_string());
            return Err(SyncError::Git(GitError::CommandFailed {
                args: format!("pull --rebase origin -- {pull_refspec}"),
                code,
                stderr: redact_git_text(pull_out.stderr_lossy().trim()),
            }));
        }
        pulled_rebased = true;
    }

    let pushed = if rev_parse_head_opt(store_root)?.is_some() {
        let push_refspec = format!("refs/heads/{branch}:refs/heads/{branch}");
        run_git_with_protocol(
            Some(store_root),
            ["push", "-u", "origin", "--", push_refspec.as_str()],
            allow_file,
        )?;
        true
    } else {
        false
    };

    let generate = run_generate_for_sync(paths, machine)?;

    Ok(SyncReport {
        machine: machine.clone(),
        remote: redact_git_arg(&remote),
        branch,
        committed_paths,
        commit_sha,
        pulled_rebased,
        pushed,
        generate,
    })
}

fn ensure_store_git_repo(store_root: &Path, remote: &str) -> Result<(), SyncError> {
    if !store_root.join(".git").exists() {
        run_git(Some(store_root), ["init", "-b", "main"])?;
    }

    let existing = run_git_raw(
        Some(store_root),
        ["remote", "get-url", "origin"],
        DEFAULT_GIT_TIMEOUT,
    )?;
    if existing.status.success() {
        if existing.stdout_lossy().trim() != remote {
            run_git(
                Some(store_root),
                ["remote", "set-url", "origin", "--", remote],
            )?;
        }
    } else {
        run_git(Some(store_root), ["remote", "add", "origin", "--", remote])?;
    }
    Ok(())
}

fn rev_parse_head_opt(store_root: &Path) -> Result<Option<String>, GitError> {
    let out = run_git_raw(
        Some(store_root),
        ["rev-parse", "--verify", "HEAD"],
        DEFAULT_GIT_TIMEOUT,
    )?;
    if out.status.success() {
        Ok(Some(out.stdout_lossy().trim().to_owned()))
    } else {
        Ok(None)
    }
}

fn current_branch(store_root: &Path) -> Result<String, SyncError> {
    let out = run_git_raw(
        Some(store_root),
        ["symbolic-ref", "--short", "HEAD"],
        DEFAULT_GIT_TIMEOUT,
    )?;
    if out.status.success() {
        Ok(out.stdout_lossy().trim().to_owned())
    } else {
        Err(SyncError::DetachedHead {
            store_root: store_root.to_path_buf(),
        })
    }
}

fn ref_exists(store_root: &Path, full_ref: &str) -> Result<bool, GitError> {
    let out = run_git_raw(
        Some(store_root),
        ["rev-parse", "--verify", "--quiet", full_ref],
        DEFAULT_GIT_TIMEOUT,
    )?;
    Ok(out.status.success())
}

fn validate_branch_name(store_root: &Path, branch: &str) -> Result<(), SyncError> {
    if branch.starts_with('+') || branch.starts_with('-') {
        return Err(SyncError::InvalidRemoteBranch {
            branch: branch.to_owned(),
        });
    }
    let out = run_git_raw(
        Some(store_root),
        ["check-ref-format", "--branch", branch],
        DEFAULT_GIT_TIMEOUT,
    )?;
    if !out.status.success() {
        return Err(SyncError::InvalidRemoteBranch {
            branch: branch.to_owned(),
        });
    }
    Ok(())
}

fn detect_remote_default_branch(
    store_root: &Path,
    allow_file: bool,
) -> Result<Option<String>, GitError> {
    let out = run_git_raw_with_protocol(
        Some(store_root),
        ["ls-remote", "--symref", "origin", "HEAD"],
        DEFAULT_GIT_TIMEOUT,
        allow_file,
    )?;
    if !out.status.success() {
        return Ok(None);
    }
    let text = out.stdout_lossy();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("ref: refs/heads/")
            && let Some((branch, _)) = rest.split_once('\t')
        {
            return Ok(Some(branch.trim().to_owned()));
        }
    }
    Ok(None)
}

fn auto_commit_pending_changes(
    store_root: &Path,
    machine: &MachineName,
) -> Result<(Vec<PathBuf>, Option<String>), SyncError> {
    let status = run_git(Some(store_root), ["status", "--porcelain=v1", "-z"])?;
    if status.stdout.is_empty() {
        return Ok((Vec::new(), None));
    }

    run_git(Some(store_root), ["add", "-A"])?;
    let staged_out = run_git(Some(store_root), ["diff", "--cached", "--name-only", "-z"])?;
    let staged_paths = parse_nul_paths(&staged_out.stdout);
    if staged_paths.is_empty() {
        return Ok((Vec::new(), None));
    }

    let subject = format_commit_subject(machine, &staged_paths);
    let body = format_commit_body(machine, &staged_paths);
    run_git(Some(store_root), ["commit", "-m", &subject, "-m", &body])?;
    let sha = rev_parse_head_opt(store_root)?;
    Ok((staged_paths, sha))
}

fn format_commit_subject(machine: &MachineName, paths: &[PathBuf]) -> String {
    let summary = match paths {
        [] => "store".to_owned(),
        [only] => only.display().to_string(),
        [first, second] => format!("{}, {}", first.display(), second.display()),
        [first, rest @ ..] => format!("{} (+{} more)", first.display(), rest.len()),
    };
    format!("sync({machine}): update {summary}")
}

fn format_commit_body(machine: &MachineName, paths: &[PathBuf]) -> String {
    let mut lines = Vec::with_capacity(paths.len() + 2);
    lines.push(format!("Machine: {machine}"));
    lines.push("Changed paths:".to_owned());
    for path in paths {
        lines.push(format!("- {}", path.display()));
    }
    lines.join("\n")
}

fn parse_nul_paths(bytes: &[u8]) -> Vec<PathBuf> {
    bytes
        .split(|&b| b == 0)
        .filter(|slice| !slice.is_empty())
        .map(|slice| PathBuf::from(String::from_utf8_lossy(slice).into_owned()))
        .collect()
}

fn is_rebase_in_progress(store_root: &Path) -> Result<bool, GitError> {
    let git_dir_out = run_git_raw(
        Some(store_root),
        ["rev-parse", "--git-dir"],
        DEFAULT_GIT_TIMEOUT,
    )?;
    if !git_dir_out.status.success() {
        return Ok(false);
    }
    let raw_git_dir = git_dir_out.stdout_lossy();
    let trimmed = raw_git_dir.trim();
    let git_dir = if Path::new(trimmed).is_absolute() {
        PathBuf::from(trimmed)
    } else {
        store_root.join(trimmed)
    };
    Ok(git_dir.join("rebase-merge").exists() || git_dir.join("rebase-apply").exists())
}

fn list_unmerged_files(store_root: &Path) -> Result<Vec<PathBuf>, GitError> {
    let out = run_git(
        Some(store_root),
        ["diff", "--name-only", "--diff-filter=U", "-z"],
    )?;
    Ok(parse_nul_paths(&out.stdout))
}

fn cleanup_failed_sync(store_root: &Path, pre_sync_head: Option<&str>, created_commit: bool) {
    match is_rebase_in_progress(store_root) {
        Ok(true) => {
            if let Err(err) = run_git(Some(store_root), ["rebase", "--abort"]) {
                tracing::warn!(
                    store = %store_root.display(),
                    error = %err,
                    "failed to abort in-progress rebase during sync cleanup"
                );
            }
        }
        Ok(false) => {}
        Err(err) => {
            tracing::warn!(
                store = %store_root.display(),
                error = %err,
                "failed to inspect rebase state during sync cleanup"
            );
        }
    }
    if created_commit && let Err(err) = restore_pre_sync_head(store_root, pre_sync_head) {
        tracing::warn!(
            store = %store_root.display(),
            error = %err,
            "failed to restore pre-sync HEAD during sync cleanup"
        );
    }
}

fn restore_pre_sync_head(store_root: &Path, pre_sync_head: Option<&str>) -> Result<(), GitError> {
    if let Some(sha) = pre_sync_head {
        run_git(Some(store_root), ["reset", "--mixed", sha, "--"])?;
    } else {
        run_git(Some(store_root), ["update-ref", "-d", "HEAD"])?;
        run_git(Some(store_root), ["read-tree", "--empty"])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn validate_branch_name_rejects_option_like_and_invalid_names()
    -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::TempDir::new()?;
        run_git(Some(tmp.path()), ["init"])?;

        assert!(validate_branch_name(tmp.path(), "main").is_ok());
        assert!(validate_branch_name(tmp.path(), "feature/x").is_ok());
        for bad in ["-evil", "+evil", "bad..name", "bad name", ""] {
            assert!(
                matches!(
                    validate_branch_name(tmp.path(), bad),
                    Err(SyncError::InvalidRemoteBranch { .. })
                ),
                "expected `{bad}` to be rejected"
            );
        }
        Ok(())
    }

    #[test]
    fn cleanup_failed_sync_restores_pre_sync_head_after_auto_commit()
    -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::TempDir::new()?;
        let root = tmp.path();
        run_git(Some(root), ["init", "-b", "main"])?;
        fs::write(root.join("a.txt"), b"one\n")?;
        run_git(Some(root), ["add", "-A"])?;
        run_git(
            Some(root),
            [
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.test",
                "commit",
                "-m",
                "one",
            ],
        )?;
        let pre_sync_head = rev_parse_head_opt(root)?.expect("first commit");

        fs::write(root.join("b.txt"), b"two\n")?;
        run_git(Some(root), ["add", "-A"])?;
        run_git(
            Some(root),
            [
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.test",
                "commit",
                "-m",
                "two",
            ],
        )?;
        assert_ne!(
            pre_sync_head,
            rev_parse_head_opt(root)?.expect("second commit")
        );

        cleanup_failed_sync(root, Some(&pre_sync_head), true);

        assert_eq!(
            rev_parse_head_opt(root)?.expect("restored HEAD"),
            pre_sync_head
        );
        assert!(
            root.join("b.txt").exists(),
            "working tree changes must be preserved"
        );
        Ok(())
    }

    #[test]
    fn restore_pre_sync_head_reports_failed_unborn_head_deletion()
    -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::TempDir::new()?;
        run_git(Some(tmp.path()), ["init"])?;
        // An existing lock file makes `git update-ref -d HEAD` exit non-zero.
        fs::write(tmp.path().join(".git").join("HEAD.lock"), b"locked")?;

        let result = restore_pre_sync_head(tmp.path(), None);

        assert!(matches!(result, Err(GitError::CommandFailed { .. })));
        Ok(())
    }
}
