//! Peer-to-peer Store synchronization across Machines via system `git`, plus `sync.status` / `sync.run` RPC support.

use std::fmt;
use std::fs::{File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

use thiserror::Error;
use zaino_config::{MachineName, RemoteUrlError, StoreLoadError, validate_remote_url};
use zaino_harness::load_store;
use zaino_protocol::{SyncRunResult, SyncStatusResult};

use crate::generate::{GenerateError, GenerateOptions, GenerateReport, run_generate_with_options};
use crate::git::{
    DEFAULT_GIT_TIMEOUT, GitError, is_local_repo, redact_git_arg, redact_git_text, run_git,
    run_git_raw, run_git_raw_with_protocol, run_git_with_protocol, with_git_cancellation,
};
use crate::identity::{MachineIdentityError, load_local_settings, resolve_machine_role};
use crate::paths::{DaemonPaths, create_private_dir_all};
use crate::programs::ProgramTable;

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

/// Errors produced while inspecting or synchronizing `~/.zaino` across Machines.
#[derive(Debug, Error)]
pub enum SyncError {
    /// Another CLI or Daemon process is synchronizing on this Machine.
    #[error("another sync is already running on this Machine")]
    AlreadyRunning,
    /// The Machine-local sync lock could not be opened or acquired.
    #[error("cannot lock Machine-local sync file `{path}`: {source}")]
    Lock {
        /// Machine-local lock file path.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: io::Error,
    },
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
    /// The Store directory is not a git repository.
    #[error("store directory `{path}` is not a git repository")]
    NotGitRepo {
        /// Store path without `.git`.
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
    /// The configured or `.git/config` `origin` remote URL failed validation.
    #[error(transparent)]
    InvalidRemote(#[from] RemoteUrlError),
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
    /// `git pull --rebase` failed and restoring the Store to its pre-sync state also failed.
    #[error(
        "sync failed ({cause}) and rollback could not restore Store `{store_root}` ({source}); the Store needs manual repair with plain `git`"
    )]
    RollbackFailed {
        /// Store root path requiring manual repair.
        store_root: PathBuf,
        /// Original failure that triggered the rollback.
        cause: Box<SyncError>,
        /// Underlying git failure during rollback.
        #[source]
        source: GitError,
    },
    /// A `git` subprocess failed or timed out.
    #[error(transparent)]
    Git(#[from] GitError),
    /// The Store failed validation before sync could commit or push.
    #[error("refusing to sync an invalid Store: {0}")]
    InvalidStore(#[source] Box<StoreLoadError>),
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

struct SyncOutcome {
    report: SyncReport,
    head_moved: bool,
}

/// Inspects the Store's git repository status without modifying files or contacting remotes.
pub fn sync_status(paths: &DaemonPaths) -> Result<SyncStatusResult, SyncError> {
    let store = paths.store_root().as_path();
    let configured_remote = load_local_settings(paths)?
        .and_then(|s| s.remote)
        .map(|url| redact_git_arg(&url));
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

    let programs = paths.programs();
    let branch = current_branch_opt(programs, store)?;

    let status_out = run_git_raw(
        programs,
        Some(store),
        ["--no-optional-locks", "status", "--porcelain"],
        DEFAULT_GIT_TIMEOUT,
    )?;
    let dirty = status_out.status.success() && !status_out.stdout_lossy().trim().is_empty();

    let git_remote = git_origin_url(programs, store)?.map(|url| redact_git_arg(&url));
    let remote = git_remote.or(configured_remote);

    let (ahead, behind, compared) = if remote.is_some() {
        read_ahead_behind(programs, store)
            .map_or((0, 0, false), |(ahead, behind)| (ahead, behind, true))
    } else {
        (0, 0, true)
    };

    let state = if dirty {
        "dirty"
    } else if remote.is_none() {
        "no_remote"
    } else if !compared {
        "unknown"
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

/// Runs Store git sync (`commit`, `pull --rebase`, `push`, and `generate`) for `machine`.
pub fn run_sync(
    paths: &DaemonPaths,
    machine: &MachineName,
    env_role: Option<&str>,
) -> Result<SyncReport, SyncError> {
    let _lock = lock_sync(paths)?;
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

    ensure_store_git_repo(paths.programs(), store_root, &remote)?;
    let outcome = run_sync_inner(paths, machine, Some(&remote), env_role)?;
    Ok(outcome.report)
}

/// Runs Store git sync for the Daemon JSON-RPC `sync.run` endpoint.
///
/// Unlike [`run_sync`], this permits local-only commits + `generate` when no remote is
/// configured, and falls back to an existing `origin` remote in `.git/config`.
pub fn run_sync_rpc(
    paths: &DaemonPaths,
    machine: &MachineName,
    env_role: Option<&str>,
) -> Result<SyncRunResult, SyncError> {
    let _lock = lock_sync(paths)?;
    let store_root = paths.store_root().as_path();
    if !store_root.is_dir() {
        return Err(SyncError::MissingStore {
            path: store_root.to_path_buf(),
        });
    }

    let programs = paths.programs();
    let configured_remote = load_local_settings(paths)?.and_then(|settings| settings.remote);
    let remote = if let Some(url) = configured_remote {
        ensure_store_git_repo(programs, store_root, &url)?;
        Some(url)
    } else {
        if !store_root.join(".git").exists() {
            return Err(SyncError::NotGitRepo {
                path: store_root.to_path_buf(),
            });
        }
        git_origin_url(programs, store_root)?
            .as_deref()
            .map(validate_remote_url)
            .transpose()?
    };

    let outcome = run_sync_inner(paths, machine, remote.as_deref(), env_role)?;
    let committed = outcome.report.commit_sha.is_some();
    let rebased = outcome.head_moved;
    let pushed = outcome.report.pushed;
    let generated_files = outcome.report.generate.written_files.len();
    let pending_approvals = outcome.report.generate.pending_approvals;
    let message = format!(
        "sync complete (committed={committed}, rebased={rebased}, pushed={pushed}, generated={generated_files})"
    );

    Ok(SyncRunResult {
        committed,
        rebased,
        pushed,
        generated_files,
        pending_approvals,
        message,
    })
}

fn lock_sync(paths: &DaemonPaths) -> Result<File, SyncError> {
    let path = paths.data_dir().join("sync.lock");
    let file = create_private_dir_all(paths.data_dir())
        .and_then(|()| {
            File::options()
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
        })
        .map_err(|source| SyncError::Lock {
            path: path.clone(),
            source,
        })?;
    // Keep the file in place. Removing it could let two processes lock different files.
    // The OS releases the lock when the handle closes, including on process exit.
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(SyncError::AlreadyRunning),
        Err(TryLockError::Error(source)) => Err(SyncError::Lock { path, source }),
    }
}

fn run_sync_inner(
    paths: &DaemonPaths,
    machine: &MachineName,
    remote: Option<&str>,
    env_role: Option<&str>,
) -> Result<SyncOutcome, SyncError> {
    let store_root = paths.store_root().as_path();
    let programs = paths.programs();
    if is_rebase_in_progress(programs, store_root)? {
        return Err(SyncError::RebaseInProgress {
            store_root: store_root.to_path_buf(),
        });
    }
    load_store(paths.store_root()).map_err(|source| SyncError::InvalidStore(Box::new(source)))?;

    let pre_sync_head = rev_parse_head_opt(programs, store_root)?;
    let mut branch = current_branch(programs, store_root)?;
    validate_branch_name(programs, store_root, &branch)?;

    let mut has_remote_branch = false;
    if let Some(remote_url) = remote {
        let allow_file = is_local_repo(remote_url);
        let fetch_out = run_git_raw_with_protocol(
            programs,
            Some(store_root),
            ["fetch", "origin"],
            DEFAULT_GIT_TIMEOUT,
            allow_file,
        )?;
        if !fetch_out.status.success() {
            return Err(SyncError::RemoteUnreachable {
                remote: redact_git_arg(remote_url),
                detail: redact_git_text(fetch_out.stderr_lossy().trim()),
            });
        }

        has_remote_branch = ref_exists(
            programs,
            store_root,
            &format!("refs/remotes/origin/{branch}"),
        )?;
        if !has_remote_branch
            && pre_sync_head.is_none()
            && let Some(remote_default) =
                detect_remote_default_branch(programs, store_root, allow_file)?
        {
            validate_branch_name(programs, store_root, &remote_default)?;
            if ref_exists(
                programs,
                store_root,
                &format!("refs/remotes/origin/{remote_default}"),
            )? {
                run_git(
                    programs,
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
    }

    let (committed_paths, commit_sha) = auto_commit_pending_changes(programs, store_root, machine)?;
    let created_commit = commit_sha.is_some();

    let mut pulled_rebased = false;
    let mut head_moved = false;
    if has_remote_branch && let Some(remote_url) = remote {
        let allow_file = is_local_repo(remote_url);
        let head_before_pull = rev_parse_head_opt(programs, store_root)?;
        let pull_refspec = format!("refs/heads/{branch}");
        let pull_args = [
            "-c",
            "core.autocrlf=false",
            "pull",
            "--rebase",
            "origin",
            "--",
            pull_refspec.as_str(),
        ];
        let pull_out = match run_git_raw_with_protocol(
            programs,
            Some(store_root),
            pull_args,
            DEFAULT_GIT_TIMEOUT,
            allow_file,
        ) {
            Ok(output) => output,
            Err(err) => {
                return Err(rollback_or(
                    programs,
                    store_root,
                    pre_sync_head.as_deref(),
                    created_commit,
                    SyncError::Git(err),
                ));
            }
        };
        if !pull_out.status.success() {
            let (in_rebase, unmerged) = match is_rebase_in_progress(programs, store_root) {
                Ok(in_rebase) => match list_unmerged_files(programs, store_root) {
                    Ok(unmerged) => (in_rebase, unmerged),
                    Err(err) => {
                        return Err(rollback_or(
                            programs,
                            store_root,
                            pre_sync_head.as_deref(),
                            created_commit,
                            SyncError::Git(err),
                        ));
                    }
                },
                Err(err) => {
                    return Err(rollback_or(
                        programs,
                        store_root,
                        pre_sync_head.as_deref(),
                        created_commit,
                        SyncError::Git(err),
                    ));
                }
            };
            let cause = if in_rebase || !unmerged.is_empty() {
                SyncError::RebaseConflict(RebaseConflictError {
                    files: unmerged,
                    store_root: store_root.to_path_buf(),
                })
            } else {
                let code = pull_out
                    .status
                    .code()
                    .map_or_else(|| "signal".to_owned(), |c| c.to_string());
                SyncError::Git(GitError::CommandFailed {
                    args: format!("pull --rebase origin -- {pull_refspec}"),
                    code,
                    stderr: redact_git_text(pull_out.stderr_lossy().trim()),
                })
            };
            return Err(rollback_or(
                programs,
                store_root,
                pre_sync_head.as_deref(),
                created_commit,
                cause,
            ));
        }
        let head_after_pull = rev_parse_head_opt(programs, store_root)?;
        head_moved = head_before_pull != head_after_pull;
        pulled_rebased = true;
    }

    let pushed = if let Some(remote_url) = remote
        && rev_parse_head_opt(programs, store_root)?.is_some()
    {
        let allow_file = is_local_repo(remote_url);
        let push_refspec = format!("refs/heads/{branch}:refs/heads/{branch}");
        run_git_with_protocol(
            programs,
            Some(store_root),
            ["push", "-u", "origin", "--", push_refspec.as_str()],
            allow_file,
        )?;
        true
    } else {
        false
    };

    let generate = run_generate_with_options(
        paths,
        machine,
        &GenerateOptions {
            overwrite: Vec::new(),
            role: resolve_machine_role(paths, env_role)?,
        },
    )?;
    let redacted_remote = remote.map_or_default(redact_git_arg);

    Ok(SyncOutcome {
        report: SyncReport {
            machine: machine.clone(),
            remote: redacted_remote,
            branch,
            committed_paths,
            commit_sha,
            pulled_rebased,
            pushed,
            generate,
        },
        head_moved,
    })
}

fn ensure_store_git_repo(
    programs: &ProgramTable,
    store_root: &Path,
    remote: &str,
) -> Result<(), SyncError> {
    if !store_root.join(".git").exists() {
        run_git(programs, Some(store_root), ["init", "-b", "main"])?;
    }

    let existing = git_origin_url(programs, store_root)?;
    if let Some(existing_url) = existing {
        if existing_url != remote {
            run_git(
                programs,
                Some(store_root),
                ["remote", "set-url", "origin", "--", remote],
            )?;
        }
    } else {
        run_git(
            programs,
            Some(store_root),
            ["remote", "add", "origin", "--", remote],
        )?;
    }
    Ok(())
}

fn git_origin_url(programs: &ProgramTable, store_root: &Path) -> Result<Option<String>, GitError> {
    let out = run_git_raw(
        programs,
        Some(store_root),
        ["remote", "get-url", "origin"],
        DEFAULT_GIT_TIMEOUT,
    )?;
    if out.status.success() {
        let url = out.stdout_lossy().trim().to_owned();
        if url.is_empty() {
            Ok(None)
        } else {
            Ok(Some(url))
        }
    } else {
        Ok(None)
    }
}

fn rev_parse_head_opt(
    programs: &ProgramTable,
    store_root: &Path,
) -> Result<Option<String>, GitError> {
    let out = run_git_raw(
        programs,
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

fn current_branch(programs: &ProgramTable, store_root: &Path) -> Result<String, SyncError> {
    current_branch_opt(programs, store_root)?.ok_or_else(|| SyncError::DetachedHead {
        store_root: store_root.to_path_buf(),
    })
}

fn current_branch_opt(
    programs: &ProgramTable,
    store_root: &Path,
) -> Result<Option<String>, GitError> {
    let out = run_git_raw(
        programs,
        Some(store_root),
        ["symbolic-ref", "--short", "HEAD"],
        DEFAULT_GIT_TIMEOUT,
    )?;
    if out.status.success() {
        let name = out.stdout_lossy().trim().to_owned();
        if name.is_empty() || name == "HEAD" {
            Ok(None)
        } else {
            Ok(Some(name))
        }
    } else {
        Ok(None)
    }
}

fn read_ahead_behind(programs: &ProgramTable, store: &Path) -> Option<(u32, u32)> {
    let out = run_git_raw(
        programs,
        Some(store),
        ["rev-list", "--left-right", "--count", "HEAD...@{upstream}"],
        DEFAULT_GIT_TIMEOUT,
    )
    .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = out.stdout_lossy();
    let mut parts = text.split_whitespace();
    let ahead = parts.next()?.parse::<u32>().ok()?;
    let behind = parts.next()?.parse::<u32>().ok()?;
    Some((ahead, behind))
}

fn ref_exists(
    programs: &ProgramTable,
    store_root: &Path,
    full_ref: &str,
) -> Result<bool, GitError> {
    let out = run_git_raw(
        programs,
        Some(store_root),
        ["rev-parse", "--verify", "--quiet", full_ref],
        DEFAULT_GIT_TIMEOUT,
    )?;
    Ok(out.status.success())
}

fn validate_branch_name(
    programs: &ProgramTable,
    store_root: &Path,
    branch: &str,
) -> Result<(), SyncError> {
    if branch.starts_with('+') || branch.starts_with('-') {
        return Err(SyncError::InvalidRemoteBranch {
            branch: branch.to_owned(),
        });
    }
    let out = run_git_raw(
        programs,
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
    programs: &ProgramTable,
    store_root: &Path,
    allow_file: bool,
) -> Result<Option<String>, GitError> {
    let out = run_git_raw_with_protocol(
        programs,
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
    programs: &ProgramTable,
    store_root: &Path,
    machine: &MachineName,
) -> Result<(Vec<PathBuf>, Option<String>), SyncError> {
    let status = run_git(
        programs,
        Some(store_root),
        ["status", "--porcelain=v1", "-z"],
    )?;
    if status.stdout.is_empty() {
        return Ok((Vec::new(), None));
    }

    // Keep auto-committed worktree bytes so rebasing can restore the same line endings.
    run_git(
        programs,
        Some(store_root),
        ["-c", "core.autocrlf=false", "add", "-A"],
    )?;
    let staged_out = run_git(
        programs,
        Some(store_root),
        ["diff", "--cached", "--name-only", "-z"],
    )?;
    let staged_paths = parse_nul_paths(&staged_out.stdout);
    if staged_paths.is_empty() {
        return Ok((Vec::new(), None));
    }

    let subject = format_commit_subject(machine, &staged_paths);
    let body = format_commit_body(machine, &staged_paths);
    run_git(
        programs,
        Some(store_root),
        ["commit", "-m", &subject, "-m", &body],
    )?;
    let sha = rev_parse_head_opt(programs, store_root)?;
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

fn is_rebase_in_progress(programs: &ProgramTable, store_root: &Path) -> Result<bool, GitError> {
    let git_dir_out = run_git_raw(
        programs,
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

fn list_unmerged_files(
    programs: &ProgramTable,
    store_root: &Path,
) -> Result<Vec<PathBuf>, GitError> {
    let out = run_git(
        programs,
        Some(store_root),
        ["diff", "--name-only", "--diff-filter=U", "-z"],
    )?;
    Ok(parse_nul_paths(&out.stdout))
}

fn rollback_or(
    programs: &ProgramTable,
    store_root: &Path,
    pre_sync_head: Option<&str>,
    created_commit: bool,
    cause: SyncError,
) -> SyncError {
    // A cancelled pull can leave a rebase in progress. Finish rollback before releasing the lock.
    match with_git_cancellation(None, || {
        cleanup_failed_sync(programs, store_root, pre_sync_head, created_commit)
    }) {
        Ok(()) => cause,
        Err(source) => SyncError::RollbackFailed {
            store_root: store_root.to_path_buf(),
            cause: Box::new(cause),
            source,
        },
    }
}

fn cleanup_failed_sync(
    programs: &ProgramTable,
    store_root: &Path,
    pre_sync_head: Option<&str>,
    created_commit: bool,
) -> Result<(), GitError> {
    if is_rebase_in_progress(programs, store_root)? {
        run_git(
            programs,
            Some(store_root),
            ["-c", "core.autocrlf=false", "rebase", "--abort"],
        )?;
    }
    if created_commit {
        restore_pre_sync_head(programs, store_root, pre_sync_head)?;
    }
    Ok(())
}

fn restore_pre_sync_head(
    programs: &ProgramTable,
    store_root: &Path,
    pre_sync_head: Option<&str>,
) -> Result<(), GitError> {
    if let Some(sha) = pre_sync_head {
        run_git(programs, Some(store_root), ["reset", "--mixed", sha, "--"])?;
    } else {
        run_git(programs, Some(store_root), ["update-ref", "-d", "HEAD"])?;
        run_git(programs, Some(store_root), ["read-tree", "--empty"])?;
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
        let programs = ProgramTable::default();
        run_git(&programs, Some(tmp.path()), ["init"])?;

        assert!(validate_branch_name(&programs, tmp.path(), "main").is_ok());
        assert!(validate_branch_name(&programs, tmp.path(), "feature/x").is_ok());
        for bad in ["-evil", "+evil", "bad..name", "bad name", ""] {
            assert!(
                matches!(
                    validate_branch_name(&programs, tmp.path(), bad),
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
        let programs = ProgramTable::default();
        run_git(&programs, Some(root), ["init", "-b", "main"])?;
        fs::write(root.join("a.txt"), b"one\n")?;
        run_git(&programs, Some(root), ["add", "-A"])?;
        run_git(
            &programs,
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
        let pre_sync_head = rev_parse_head_opt(&programs, root)?.expect("first commit");

        fs::write(root.join("b.txt"), b"two\n")?;
        run_git(&programs, Some(root), ["add", "-A"])?;
        run_git(
            &programs,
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
            rev_parse_head_opt(&programs, root)?.expect("second commit")
        );

        cleanup_failed_sync(&programs, root, Some(&pre_sync_head), true)?;

        assert_eq!(
            rev_parse_head_opt(&programs, root)?.expect("restored HEAD"),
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
        let programs = ProgramTable::default();
        run_git(&programs, Some(tmp.path()), ["init"])?;
        // An existing lock file makes `git update-ref -d HEAD` exit non-zero.
        fs::write(tmp.path().join(".git").join("HEAD.lock"), b"locked")?;

        let result = restore_pre_sync_head(&programs, tmp.path(), None);

        assert!(matches!(result, Err(GitError::CommandFailed { .. })));
        Ok(())
    }

    #[test]
    fn cleanup_failed_sync_returns_error_when_index_lock_blocks_reset()
    -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::TempDir::new()?;
        let root = tmp.path();
        let programs = ProgramTable::default();
        run_git(&programs, Some(root), ["init", "-b", "main"])?;
        fs::write(root.join("a.txt"), b"one\n")?;
        run_git(&programs, Some(root), ["add", "-A"])?;
        run_git(
            &programs,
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
        let pre_sync_head = rev_parse_head_opt(&programs, root)?.expect("first commit");

        fs::write(root.join("b.txt"), b"two\n")?;
        run_git(&programs, Some(root), ["add", "-A"])?;
        run_git(
            &programs,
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

        fs::write(root.join(".git").join("index.lock"), b"locked")?;
        let result = cleanup_failed_sync(&programs, root, Some(&pre_sync_head), true);

        assert!(matches!(result, Err(GitError::CommandFailed { .. })));
        Ok(())
    }

    #[test]
    fn rollback_failed_reports_original_cause() -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::TempDir::new()?;
        let root = tmp.path();
        let programs = ProgramTable::default();
        run_git(&programs, Some(root), ["init", "-b", "main"])?;
        fs::write(root.join("a.txt"), b"one\n")?;
        run_git(&programs, Some(root), ["add", "-A"])?;
        run_git(
            &programs,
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
        let pre_sync_head = rev_parse_head_opt(&programs, root)?.expect("first commit");
        fs::write(root.join(".git").join("index.lock"), b"locked")?;

        let cause = SyncError::RemoteUnreachable {
            remote: "https://example.test/store.git".to_owned(),
            detail: "connection refused".to_owned(),
        };
        let cause_message = cause.to_string();
        let err = rollback_or(&programs, root, Some(&pre_sync_head), true, cause);

        let SyncError::RollbackFailed {
            cause,
            source: rollback_source,
            ..
        } = &err
        else {
            return Err(format!("expected RollbackFailed, got {err}").into());
        };
        assert!(matches!(
            cause.as_ref(),
            SyncError::RemoteUnreachable { .. }
        ));
        assert!(matches!(rollback_source, GitError::CommandFailed { .. }));
        let message = err.to_string();
        assert!(message.contains(&cause_message), "{message}");
        assert!(message.contains("rollback could not restore"), "{message}");
        Ok(())
    }

    #[test]
    fn run_sync_rpc_rejects_git_protocol_origin_fallback() -> Result<(), Box<dyn std::error::Error>>
    {
        use crate::paths::PathOverrides;

        let tmp = tempfile::TempDir::new()?;
        let store = tmp.path().join("store");
        fs::create_dir_all(&store)?;
        let programs = ProgramTable::default();
        run_git(&programs, Some(&store), ["init", "-b", "main"])?;
        run_git(
            &programs,
            Some(&store),
            ["remote", "add", "origin", "git://example.test/store.git"],
        )?;

        let paths = DaemonPaths::resolve(&PathOverrides {
            home_dir: Some(tmp.path().join("home")),
            store_dir: Some(store),
            config_dir: Some(tmp.path().join("config")),
            data_dir: Some(tmp.path().join("data")),
            ..PathOverrides::default()
        })?;
        let machine = MachineName::new("workstation")?;

        let result = run_sync_rpc(&paths, &machine, None);
        assert!(matches!(
            result,
            Err(SyncError::InvalidRemote(RemoteUrlError::GitProtocol))
        ));
        Ok(())
    }
}
