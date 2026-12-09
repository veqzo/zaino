//! Store git synchronization status and execution (`sync.status`, `sync.run`).

use std::path::PathBuf;

use thiserror::Error;
use zaino_config::MachineName;
use zaino_protocol::{SyncRunResult, SyncStatusResult};

use crate::generate::{GenerateError, run_generate};
use crate::git::{
    DEFAULT_GIT_TIMEOUT, GitError, is_local_repo, run_git_raw, run_git_raw_with_protocol,
};
use crate::identity::{MachineIdentityError, load_local_settings};
use crate::paths::DaemonPaths;

/// Errors produced by Store git sync inspection or execution.
#[derive(Debug, Error)]
pub enum SyncError {
    /// Store directory does not exist yet.
    #[error("store directory `{path}` does not exist; run `zaino-daemon init` first")]
    MissingStore {
        /// Missing Store path.
        path: PathBuf,
    },
    /// Store directory is not a git repository.
    #[error("store directory `{path}` is not a git repository")]
    NotGitRepo {
        /// Store path without `.git`.
        path: PathBuf,
    },
    /// Store repository is in detached HEAD state.
    #[error("store repository `{path}` is in detached HEAD state")]
    DetachedHead {
        /// Store path.
        path: PathBuf,
    },
    /// Loading Machine-local settings failed.
    #[error(transparent)]
    Identity(#[from] MachineIdentityError),
    /// Running a `git` subprocess failed.
    #[error(transparent)]
    Git(#[from] GitError),
    /// Generating native Harness files after sync failed.
    #[error(transparent)]
    Generate(#[from] GenerateError),
}

/// Inspects the Store git repository status without mutating disk or network.
pub fn sync_status(paths: &DaemonPaths) -> Result<SyncStatusResult, SyncError> {
    let store = paths.store_root().as_path();
    let local_settings = load_local_settings(paths)?;
    let configured_remote = local_settings.and_then(|s| s.remote);

    if !store.exists() || !store.join(".git").exists() {
        return Ok(SyncStatusResult {
            initialized: false,
            remote: configured_remote,
            branch: None,
            dirty: false,
            ahead: 0,
            behind: 0,
            state: "uninitialized".to_owned(),
        });
    }

    let branch = current_branch(store)?;

    let status_out = run_git_raw(
        Some(store),
        ["--no-optional-locks", "status", "--porcelain"],
        DEFAULT_GIT_TIMEOUT,
    )?;
    let dirty = status_out.status.success() && !status_out.stdout_lossy().trim().is_empty();

    let remote_out = run_git_raw(
        Some(store),
        ["remote", "get-url", "origin"],
        DEFAULT_GIT_TIMEOUT,
    )?;
    let git_remote = if remote_out.status.success() {
        let url = remote_out.stdout_lossy().trim().to_owned();
        if url.is_empty() { None } else { Some(url) }
    } else {
        None
    };
    let remote = git_remote.or(configured_remote);

    let (ahead, behind) = if remote.is_some() {
        read_ahead_behind(store)
    } else {
        (0, 0)
    };

    let state = if dirty {
        "dirty"
    } else if remote.is_none() {
        "no_remote"
    } else if ahead > 0 && behind > 0 {
        "diverged"
    } else if ahead > 0 {
        "ahead"
    } else if behind > 0 {
        "behind"
    } else {
        "idle"
    };

    Ok(SyncStatusResult {
        initialized: true,
        remote,
        branch,
        dirty,
        ahead,
        behind,
        state: state.to_owned(),
    })
}

/// Commits local Store changes, pulls `--rebase` and pushes if a remote is configured, and runs `generate`.
pub fn run_sync(paths: &DaemonPaths, machine: &MachineName) -> Result<SyncRunResult, SyncError> {
    let store = paths.store_root().as_path();
    if !store.exists() {
        return Err(SyncError::MissingStore {
            path: store.to_path_buf(),
        });
    }
    if !store.join(".git").exists() {
        return Err(SyncError::NotGitRepo {
            path: store.to_path_buf(),
        });
    }

    let status_out = run_git_raw(
        Some(store),
        ["--no-optional-locks", "status", "--porcelain"],
        DEFAULT_GIT_TIMEOUT,
    )?;
    let has_changes = status_out.status.success() && !status_out.stdout_lossy().trim().is_empty();

    let mut committed = false;
    if has_changes {
        let add_out = run_git_raw(Some(store), ["add", "-A"], DEFAULT_GIT_TIMEOUT)?;
        if !add_out.status.success() {
            return Err(SyncError::Git(GitError::CommandFailed {
                args: "add -A".to_owned(),
                code: exit_code_label(add_out.status),
                stderr: add_out.stderr_lossy().trim().to_owned(),
            }));
        }
        let msg = format!("sync({}): update store", machine.as_str());
        let commit_out = run_git_raw(Some(store), ["commit", "-m", &msg], DEFAULT_GIT_TIMEOUT)?;
        if !commit_out.status.success() {
            return Err(SyncError::Git(GitError::CommandFailed {
                args: "commit".to_owned(),
                code: exit_code_label(commit_out.status),
                stderr: commit_out.stderr_lossy().trim().to_owned(),
            }));
        }
        committed = true;
    }

    let remote_out = run_git_raw(
        Some(store),
        ["remote", "get-url", "origin"],
        DEFAULT_GIT_TIMEOUT,
    )?;
    let remote_url = if remote_out.status.success() {
        let url = remote_out.stdout_lossy().trim().to_owned();
        if url.is_empty() { None } else { Some(url) }
    } else {
        None
    };

    let mut rebased = false;
    let mut pushed = false;
    if let Some(remote_url) = remote_url {
        let allow_file = is_local_repo(&remote_url);
        let branch = current_branch(store)?.ok_or_else(|| SyncError::DetachedHead {
            path: store.to_path_buf(),
        })?;
        let head_before = rev_parse_head(store);
        let pull_out = run_git_raw_with_protocol(
            Some(store),
            ["pull", "--rebase", "origin", "--", &branch],
            DEFAULT_GIT_TIMEOUT,
            allow_file,
        )?;
        if !pull_out.status.success() {
            if store.join(".git/rebase-merge").exists() || store.join(".git/rebase-apply").exists()
            {
                drop(run_git_raw(
                    Some(store),
                    ["rebase", "--abort"],
                    DEFAULT_GIT_TIMEOUT,
                ));
            }
            return Err(SyncError::Git(GitError::CommandFailed {
                args: format!("pull --rebase origin -- {branch}"),
                code: exit_code_label(pull_out.status),
                stderr: pull_out.stderr_lossy().trim().to_owned(),
            }));
        }
        let head_after = rev_parse_head(store);
        rebased = head_before != head_after;

        let push_out = run_git_raw_with_protocol(
            Some(store),
            ["push", "origin", "HEAD"],
            DEFAULT_GIT_TIMEOUT,
            allow_file,
        )?;
        if !push_out.status.success() {
            return Err(SyncError::Git(GitError::CommandFailed {
                args: "push origin HEAD".to_owned(),
                code: exit_code_label(push_out.status),
                stderr: push_out.stderr_lossy().trim().to_owned(),
            }));
        }
        pushed = true;
    }

    let report = run_generate(paths, machine)?;
    let generated_files = report.written_files.len();
    let message = format!(
        "sync complete (committed={committed}, rebased={rebased}, pushed={pushed}, generated={generated_files})"
    );

    Ok(SyncRunResult {
        committed,
        rebased,
        pushed,
        generated_files,
        message,
    })
}

fn current_branch(store: &std::path::Path) -> Result<Option<String>, SyncError> {
    let branch_out = run_git_raw(
        Some(store),
        ["rev-parse", "--abbrev-ref", "HEAD"],
        DEFAULT_GIT_TIMEOUT,
    )?;
    if !branch_out.status.success() {
        return Ok(None);
    }
    let name = branch_out.stdout_lossy().trim().to_owned();
    if name.is_empty() || name == "HEAD" {
        Ok(None)
    } else {
        Ok(Some(name))
    }
}

fn rev_parse_head(store: &std::path::Path) -> Option<String> {
    let out = run_git_raw(Some(store), ["rev-parse", "HEAD"], DEFAULT_GIT_TIMEOUT).ok()?;
    out.status
        .success()
        .then(|| out.stdout_lossy().trim().to_owned())
}

fn read_ahead_behind(store: &std::path::Path) -> (u32, u32) {
    let Ok(out) = run_git_raw(
        Some(store),
        ["rev-list", "--left-right", "--count", "HEAD...@{upstream}"],
        DEFAULT_GIT_TIMEOUT,
    ) else {
        return (0, 0);
    };
    if !out.status.success() {
        return (0, 0);
    }
    let text = out.stdout_lossy();
    let mut parts = text.split_whitespace();
    let ahead = parts
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    let behind = parts
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    (ahead, behind)
}

fn exit_code_label(status: std::process::ExitStatus) -> String {
    status
        .code()
        .map_or_else(|| "signal".to_owned(), |code| code.to_string())
}
