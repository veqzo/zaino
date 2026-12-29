//! System `git` subprocess runner with argument lists, explicit timeouts, and kill+reap on drop.

use std::cell::RefCell;
use std::ffi::OsStr;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use thiserror::Error;
use tokio_util::sync::CancellationToken;

use crate::wake::{ExitBackoff, on_cancel};

use crate::programs::{ExternalProgram, ProgramTable};

mod transfer;

#[cfg(test)]
pub(crate) use transfer::GUARD_EVIDENCE;
pub(crate) use transfer::run_git_transfer;

/// Default timeout for a single `git` subprocess invocation.
pub(crate) const DEFAULT_GIT_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_GIT_STDOUT_BYTES: u64 = 128 * 1024 * 1024;
const MAX_GIT_STDERR_BYTES: u64 = 1024 * 1024;

/// Captured output from a `git` subprocess.
#[derive(Debug, Clone)]
pub(crate) struct GitOutput {
    /// Exit status of the `git` process.
    pub(crate) status: ExitStatus,
    /// Captured standard output bytes.
    pub(crate) stdout: Vec<u8>,
    /// Captured standard error bytes.
    pub(crate) stderr: Vec<u8>,
}

impl GitOutput {
    /// Returns `stdout` decoded as lossy UTF-8.
    pub(crate) fn stdout_lossy(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    /// Returns `stderr` decoded as lossy UTF-8.
    pub(crate) fn stderr_lossy(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
}

/// Errors produced while running a `git` subprocess.
#[derive(Debug, Error)]
pub enum GitError {
    /// Spawning `git` failed (for example, `git` not on `PATH`).
    #[error("failed to spawn `git {args}`: {source}")]
    Spawn {
        /// Space-joined command arguments for diagnostics.
        args: String,
        /// Underlying OS error.
        #[source]
        source: std::io::Error,
    },
    /// Waiting for or reading from `git` failed.
    #[error("failed while waiting for `git {args}`: {source}")]
    Wait {
        /// Space-joined command arguments for diagnostics.
        args: String,
        /// Underlying OS error.
        #[source]
        source: std::io::Error,
    },
    /// `git` exceeded its configured timeout and was killed.
    #[error("`git {args}` timed out after {timeout_secs}s")]
    Timeout {
        /// Space-joined command arguments for diagnostics.
        args: String,
        /// Configured timeout in seconds.
        timeout_secs: u64,
    },
    /// The caller stopped waiting and the Git process tree was terminated.
    #[error("`git {args}` cancelled")]
    Cancelled {
        /// Space-joined command arguments for diagnostics.
        args: String,
    },
    /// Git emitted more output than the caller could accept.
    #[error("`git {args}` exceeded the {limit}-byte {stream} limit")]
    OutputTooLarge {
        /// Space-joined command arguments for diagnostics.
        args: String,
        /// Output stream that exceeded the limit.
        stream: &'static str,
        /// Limit in bytes.
        limit: u64,
    },
    /// The package object database grew beyond the transfer limit.
    #[error("`git {args}` exceeded the {limit}-byte package cache object limit")]
    TransferTooLarge {
        /// Space-joined command arguments for diagnostics.
        args: String,
        /// Limit in bytes.
        limit: u64,
    },
    /// `git` exited with a non-zero status code.
    #[error("`git {args}` failed ({code}): {stderr}")]
    CommandFailed {
        /// Space-joined command arguments for diagnostics.
        args: String,
        /// Exit code or `"signal"` when terminated by a signal.
        code: String,
        /// Trimmed standard error output.
        stderr: String,
    },
}

thread_local! {
    static GIT_CANCELLATION: RefCell<Option<CancellationToken>> = const { RefCell::new(None) };
}

/// Binds a request token to a synchronous operation on a blocking worker.
/// Restores the previous token on return or unwind so pooled workers can be reused.
pub(crate) fn with_git_cancellation<T>(
    token: Option<CancellationToken>,
    f: impl FnOnce() -> T,
) -> T {
    struct Restore(Option<CancellationToken>);

    impl Drop for Restore {
        fn drop(&mut self) {
            GIT_CANCELLATION.set(self.0.take());
        }
    }

    let _restore = Restore(GIT_CANCELLATION.replace(token));
    f()
}

pub(crate) struct ChildGuard {
    child: Child,
    #[cfg(windows)]
    job: Option<win32job::Job>,
    armed: bool,
}

impl ChildGuard {
    pub(crate) fn spawn(cmd: &mut Command) -> std::io::Result<Self> {
        #[cfg(windows)]
        {
            Self::spawn_in_windows_job(cmd)
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            cmd.process_group(0);
        }
        #[cfg(not(windows))]
        {
            Ok(Self {
                child: cmd.spawn()?,
                armed: true,
            })
        }
    }

    #[cfg(windows)]
    fn spawn_in_windows_job(cmd: &mut Command) -> std::io::Result<Self> {
        use std::os::windows::io::AsRawHandle as _;

        let job = crate::windows_job::create_kill_on_close()?;
        let (child, job) = crate::windows_job::spawn(cmd, job, |job, child| {
            job.assign_process(child.as_raw_handle() as isize)
        })?;
        Ok(Self {
            child,
            job: Some(job),
            armed: true,
        })
    }

    pub(crate) fn child_mut(&mut self) -> &mut Child {
        &mut self.child
    }

    /// Polls the child and disarms the guard once it has been reaped.
    ///
    /// After reaping, the child's PID and process group may be reused, so a
    /// later drop must not signal them.
    pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        let result = self.child.try_wait();
        if !matches!(result, Ok(None)) {
            self.disarm();
        }
        result
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        #[cfg(unix)]
        {
            let killed_pg = i32::try_from(self.child.id()).is_ok_and(|pgid| {
                nix::sys::signal::killpg(
                    nix::unistd::Pid::from_raw(pgid),
                    nix::sys::signal::Signal::SIGKILL,
                )
                .is_ok()
            });
            if !killed_pg && let Err(err) = self.child.kill() {
                tracing::debug!(?err, "failed to kill child process on drop");
            }
        }
        #[cfg(windows)]
        {
            drop(self.job.take());
        }
        #[cfg(not(any(unix, windows)))]
        {
            if let Err(err) = self.child.kill() {
                tracing::debug!(?err, "failed to kill child process on drop");
            }
        }
        if let Err(err) = self.child.wait() {
            tracing::debug!(?err, "failed to reap child process on drop");
        }
    }
}

const GIT_ENV_OVERRIDES_TO_REMOVE: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_NOSYSTEM",
    "GIT_CONFIG",
    "GIT_EXEC_PATH",
    "GIT_TEMPLATE_DIR",
    "GIT_NAMESPACE",
    "GIT_ASKPASS",
    "SSH_ASKPASS",
];

fn is_windows_drive_prefix(s: &str) -> bool {
    s.len() >= 2 && s.as_bytes()[0].is_ascii_alphabetic() && s.as_bytes()[1] == b':'
}

/// Returns whether `repo` is a UNC share (`\\host\share` or `//host/share`).
pub(crate) fn is_unc_repo(repo: &str) -> bool {
    let trimmed = repo.trim();
    trimmed.starts_with("//") || trimmed.starts_with("\\\\")
}

/// Returns whether `repo` is a local filesystem path or `file://` URL.
pub(crate) fn is_local_repo(repo: &str) -> bool {
    let trimmed = repo.trim();
    if trimmed.starts_with("file://") {
        return true;
    }
    if is_unc_repo(trimmed) {
        return false;
    }
    if trimmed.contains("://") || trimmed.starts_with("ext::") {
        return false;
    }
    let is_scp_remote = !is_windows_drive_prefix(trimmed)
        && !trimmed.starts_with('/')
        && !trimmed.starts_with("./")
        && !trimmed.starts_with("../")
        && trimmed
            .split('/')
            .next()
            .is_some_and(|head| head.contains(':'));
    !is_scp_remote
}

/// Redacts embedded userinfo (`user@` / `user:pass@`) and URL query/fragment components.
pub(crate) fn redact_git_arg(arg: &str) -> String {
    if let Some((scheme, rest)) = arg.split_once("://") {
        let trimmed_end = rest.trim_end_matches(char::is_whitespace);
        let trailing_ws = &rest[trimmed_end.len()..];
        let without_qf = trimmed_end.split(['?', '#']).next().unwrap_or(trimmed_end);
        let authority_end = without_qf.find('/').unwrap_or(without_qf.len());
        let (authority, path_suffix) = without_qf.split_at(authority_end);
        let redacted_authority = if let Some((_, host)) = authority.rsplit_once('@') {
            format!("***@{host}")
        } else {
            authority.to_owned()
        };
        return format!("{scheme}://{redacted_authority}{path_suffix}{trailing_ws}");
    }
    if !is_windows_drive_prefix(arg)
        && !arg.starts_with('/')
        && !arg.starts_with("./")
        && !arg.starts_with("../")
    {
        let head_end = arg.find('/').unwrap_or(arg.len());
        let (head, suffix) = arg.split_at(head_end);
        if let Some((_, host)) = head.rsplit_once('@')
            && host.contains(':')
        {
            return format!("***@{host}{suffix}");
        }
    }
    arg.to_owned()
}

/// Formats git arguments for error messages with URL userinfo redacted.
pub(crate) fn format_git_args<S: AsRef<OsStr>>(args: &[S]) -> String {
    args.iter()
        .map(|arg| redact_git_arg(&arg.as_ref().to_string_lossy()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Redacts userinfo from URL- and SCP-like tokens inside free-form git stderr text.
pub(crate) fn redact_git_text(text: &str) -> String {
    text.split_inclusive(char::is_whitespace)
        .map(redact_git_arg)
        .collect()
}

fn join_reader(
    handle: std::thread::JoinHandle<std::io::Result<Vec<u8>>>,
    stream: &str,
    args_display: &str,
) -> Result<Vec<u8>, GitError> {
    handle
        .join()
        .map_err(|_| GitError::Wait {
            args: args_display.to_owned(),
            source: std::io::Error::other(format!("git {stream} reader thread panicked")),
        })?
        .map_err(|source| GitError::Wait {
            args: args_display.to_owned(),
            source,
        })
}

#[derive(Clone, Copy)]
struct CaptureLimits<'a> {
    isolated: Option<&'a IsolatedCheckout>,
    stdout: u64,
    transfer: Option<&'a transfer::TransferBudget>,
}

impl Default for CaptureLimits<'_> {
    fn default() -> Self {
        Self {
            stdout: MAX_GIT_STDOUT_BYTES,
            transfer: None,
            isolated: None,
        }
    }
}

/// Why the wait for a Git process woke.
enum Woke {
    PipeClosed,
    Cancelled,
}

/// Reports the end of a pipe reader, also after a panic.
struct PipeClosed(mpsc::Sender<Woke>);

impl Drop for PipeClosed {
    fn drop(&mut self) {
        drop(self.0.send(Woke::PipeClosed));
    }
}

fn capture_pipe(
    pipe: Option<impl Read + Send + 'static>,
    limit: u64,
    closed: PipeClosed,
) -> (
    std::thread::JoinHandle<io::Result<Vec<u8>>>,
    Arc<AtomicBool>,
) {
    let exceeded = Arc::new(AtomicBool::new(false));
    let reader_exceeded = Arc::clone(&exceeded);
    let handle = std::thread::spawn(move || {
        let _closed = closed;
        let Some(pipe) = pipe else {
            return Ok(Vec::new());
        };
        let bytes = zaino_config::read_bounded(pipe, limit)?;
        reader_exceeded.store(bytes.is_none(), Ordering::Relaxed);
        Ok(bytes.unwrap_or_default())
    });
    (handle, exceeded)
}

/// Spawns a command with piped stdio, enforces `timeout`, and returns captured output.
///
/// Reader threads are not scoped: on timeout the child is killed and reaped, then the
/// function returns without joining the readers. This prevents git helper processes
/// (for example `git-remote-https` or `ssh`) that keep the pipes open from blocking a
/// timed-out call forever.
#[expect(clippy::disallowed_methods, reason = "Git process timeout")]
fn spawn_and_capture(
    mut cmd: Command,
    args_display: String,
    timeout: Duration,
    cancellation: Option<&CancellationToken>,
    limits: CaptureLimits<'_>,
    stdin: Option<Vec<u8>>,
) -> Result<GitOutput, GitError> {
    if cancellation.is_some_and(CancellationToken::is_cancelled) {
        return Err(GitError::Cancelled { args: args_display });
    }
    let deadline = Instant::now() + timeout;
    let mut guard = ChildGuard::spawn(&mut cmd).map_err(|source| GitError::Spawn {
        args: args_display.clone(),
        source,
    })?;

    let stdin_handle = stdin.and_then(|bytes| {
        guard.child_mut().stdin.take().map(|mut pipe| {
            std::thread::spawn(move || {
                use std::io::Write as _;
                if let Err(err) = pipe.write_all(&bytes) {
                    tracing::debug!(error = %err, "git stdin write ended early");
                }
            })
        })
    });

    let (wake, woken) = mpsc::channel();
    let _cancel = cancellation.map(|token| {
        let wake = wake.clone();
        on_cancel(token, move || drop(wake.send(Woke::Cancelled)))
    });
    let (stdout_handle, stdout_exceeded) = capture_pipe(
        guard.child_mut().stdout.take(),
        limits.stdout,
        PipeClosed(wake.clone()),
    );
    let (stderr_handle, stderr_exceeded) = capture_pipe(
        guard.child_mut().stderr.take(),
        MAX_GIT_STDERR_BYTES,
        PipeClosed(wake.clone()),
    );

    let check_output = || {
        for (stream, exceeded, limit) in [
            ("stdout", &stdout_exceeded, limits.stdout),
            ("stderr", &stderr_exceeded, MAX_GIT_STDERR_BYTES),
        ] {
            if exceeded.load(Ordering::Relaxed) {
                return Err(GitError::OutputTooLarge {
                    args: args_display.clone(),
                    stream,
                    limit,
                });
            }
        }
        Ok(())
    };
    let mut open_pipes = 2;
    let mut backoff = ExitBackoff::default();
    let status = loop {
        check_output()?;
        // Wait for the pipes before reaping the leader. An unreaped leader
        // keeps its PID and process group reserved until the group is killed.
        if open_pipes == 0 {
            match guard.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {}
                Err(source) => {
                    return Err(GitError::Wait {
                        args: args_display,
                        source,
                    });
                }
            }
        }
        if cancellation.is_some_and(CancellationToken::is_cancelled) {
            return Err(GitError::Cancelled { args: args_display });
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(GitError::Timeout {
                args: args_display,
                timeout_secs: timeout.as_secs(),
            });
        }
        let delay = if open_pipes == 0 {
            backoff.next_delay().min(remaining)
        } else {
            remaining
        };
        if matches!(woken.recv_timeout(delay), Ok(Woke::PipeClosed)) {
            open_pipes -= 1;
        }
    };

    if let Some(handle) = stdin_handle
        && handle.join().is_err()
    {
        tracing::debug!("git stdin writer thread panicked");
    }
    let stdout = join_reader(stdout_handle, "stdout", &args_display)?;
    let stderr = join_reader(stderr_handle, "stderr", &args_display)?;
    check_output()?;
    Ok(GitOutput {
        status,
        stdout,
        stderr,
    })
}

/// Runs `git` with explicit arguments and timeout, returning raw status and output.
pub(crate) fn run_git_raw<I, S>(
    programs: &ProgramTable,
    cwd: Option<&Path>,
    args: I,
    timeout: Duration,
) -> Result<GitOutput, GitError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    run_git_raw_full(
        programs,
        cwd,
        args,
        timeout,
        false,
        None,
        CaptureLimits::default(),
    )
}

/// Runs `git` with explicit arguments, timeout, and a `GIT_CEILING_DIRECTORIES` boundary.
///
/// The ceiling stops git from reading configuration or attributes from a repository above
/// `ceiling` when the caller works inside an unrelated temporary directory.
pub(crate) fn run_git_raw_with_ceiling<I, S>(
    programs: &ProgramTable,
    cwd: Option<&Path>,
    args: I,
    timeout: Duration,
    ceiling: Option<&Path>,
) -> Result<GitOutput, GitError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    run_git_raw_full(
        programs,
        cwd,
        args,
        timeout,
        false,
        ceiling,
        CaptureLimits::default(),
    )
}

/// Runs `git` with explicit arguments, timeout, and optional `file://` protocol allowance.
pub(crate) fn run_git_raw_with_protocol<I, S>(
    programs: &ProgramTable,
    cwd: Option<&Path>,
    args: I,
    timeout: Duration,
    allow_file: bool,
) -> Result<GitOutput, GitError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    run_git_raw_full(
        programs,
        cwd,
        args,
        timeout,
        allow_file,
        None,
        CaptureLimits::default(),
    )
}

fn run_git_raw_full<I, S>(
    programs: &ProgramTable,
    cwd: Option<&Path>,
    args: I,
    timeout: Duration,
    allow_file: bool,
    ceiling: Option<&Path>,
    limits: CaptureLimits<'_>,
) -> Result<GitOutput, GitError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    run_git_raw_full_with_stdin(
        programs, cwd, args, timeout, allow_file, ceiling, limits, None,
    )
}

#[expect(clippy::too_many_arguments, reason = "internal git runner helper")]
fn run_git_raw_full_with_stdin<I, S>(
    programs: &ProgramTable,
    cwd: Option<&Path>,
    args: I,
    timeout: Duration,
    allow_file: bool,
    ceiling: Option<&Path>,
    limits: CaptureLimits<'_>,
    stdin: Option<Vec<u8>>,
) -> Result<GitOutput, GitError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let arg_list: Vec<std::ffi::OsString> = args
        .into_iter()
        .map(|arg| arg.as_ref().to_os_string())
        .collect();
    let args_display = format_git_args(&arg_list);
    let allow_protocol = if allow_file {
        "https:ssh:file"
    } else {
        "https:ssh"
    };

    let spec = programs.get(ExternalProgram::Git);
    let mut cmd = crate::arena::child(spec.command());
    cmd.args(spec.leading_args());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    for var in GIT_ENV_OVERRIDES_TO_REMOVE {
        cmd.env_remove(var);
    }
    if let Some(repo) = limits.isolated {
        cmd.env("GIT_DIR", &repo.directory)
            .env("GIT_WORK_TREE", &repo.worktree)
            .env("GIT_OBJECT_DIRECTORY", &repo.objects)
            .env("GIT_INDEX_FILE", &repo.index)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", NULL_DEVICE)
            .env("GIT_ATTR_NOSYSTEM", "1");
    }
    if let Some(ceiling) = ceiling {
        cmd.env("GIT_CEILING_DIRECTORIES", ceiling);
    }
    cmd.args(&arg_list)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        // English stderr: cache.rs matches git error text to detect a clean not-found.
        .env("LC_ALL", "C")
        .env("GIT_ALLOW_PROTOCOL", allow_protocol)
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .env("GIT_HTTP_LOW_SPEED_LIMIT", "1000")
        .env("GIT_HTTP_LOW_SPEED_TIME", "30")
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    if let Some(transfer) = limits.transfer {
        transfer.configure(&mut cmd);
    }

    let cancellation = GIT_CANCELLATION.with(|current| current.borrow().clone());
    spawn_and_capture(
        cmd,
        args_display,
        timeout,
        cancellation.as_ref(),
        limits,
        stdin,
    )
}

/// Runs `git` with [`DEFAULT_GIT_TIMEOUT`] and requires a zero exit status.
pub(crate) fn run_git<I, S>(
    programs: &ProgramTable,
    cwd: Option<&Path>,
    args: I,
) -> Result<GitOutput, GitError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    run_git_with_protocol(programs, cwd, args, false)
}

/// Runs a network-capable `git` command, allowing `file://` only for local repositories.
pub(crate) fn run_git_with_protocol<I, S>(
    programs: &ProgramTable,
    cwd: Option<&Path>,
    args: I,
    allow_file: bool,
) -> Result<GitOutput, GitError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let arg_list: Vec<std::ffi::OsString> = args
        .into_iter()
        .map(|arg| arg.as_ref().to_os_string())
        .collect();
    let output =
        run_git_raw_with_protocol(programs, cwd, &arg_list, DEFAULT_GIT_TIMEOUT, allow_file)?;
    require_git_success(output, &arg_list)
}

/// Runs a local Git command with a caller-specific stdout limit.
pub(crate) fn run_git_bounded<'a>(
    programs: &ProgramTable,
    cwd: Option<&Path>,
    args: impl IntoIterator<Item = &'a str>,
    limit: u64,
) -> Result<GitOutput, GitError> {
    let args: Vec<_> = args.into_iter().collect();
    let output = run_git_raw_bounded(programs, cwd, &args, limit)?;
    require_git_success(output, &args)
}

/// As for `run_git_bounded`, but let the caller interpret Git's exit code.
pub(crate) fn run_git_raw_bounded(
    programs: &ProgramTable,
    cwd: Option<&Path>,
    args: &[&str],
    limit: u64,
) -> Result<GitOutput, GitError> {
    run_git_raw_full(
        programs,
        cwd,
        args,
        DEFAULT_GIT_TIMEOUT,
        false,
        None,
        CaptureLimits {
            stdout: limit,
            ..CaptureLimits::default()
        },
    )
}

#[cfg(windows)]
const NULL_DEVICE: &str = "NUL";
#[cfg(not(windows))]
const NULL_DEVICE: &str = "/dev/null";

/// Whether a workspace Git command mutates repository state or only reads it.
#[derive(Clone, Copy)]
pub(crate) enum WorkspaceGitAccess {
    ReadOnly,
    Mutating,
}

fn workspace_git_args<I, S>(access: WorkspaceGitAccess, args: I) -> Vec<std::ffi::OsString>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut prefixed = Vec::new();
    if matches!(access, WorkspaceGitAccess::ReadOnly) {
        prefixed.push(std::ffi::OsString::from("--no-optional-locks"));
    }
    prefixed.push(std::ffi::OsString::from("-c"));
    prefixed.push(std::ffi::OsString::from("core.fsmonitor=false"));
    prefixed.push(std::ffi::OsString::from("-c"));
    prefixed.push(std::ffi::OsString::from(format!(
        "core.hooksPath={NULL_DEVICE}"
    )));
    prefixed.extend(args.into_iter().map(|arg| arg.as_ref().to_os_string()));
    prefixed
}

/// Only objects and the linked index come from the real repository during conversion.
pub(crate) struct IsolatedCheckout {
    pub(crate) directory: PathBuf,
    pub(crate) worktree: PathBuf,
    pub(crate) objects: PathBuf,
    pub(crate) index: PathBuf,
}

impl IsolatedCheckout {
    pub(crate) fn run(
        &self,
        programs: &ProgramTable,
        args: &[&str],
        access: WorkspaceGitAccess,
    ) -> Result<GitOutput, GitError> {
        let args = workspace_git_args(access, args);
        let output = run_git_raw_full(
            programs,
            Some(&self.worktree),
            &args,
            DEFAULT_GIT_TIMEOUT,
            false,
            None,
            CaptureLimits {
                isolated: Some(self),
                ..CaptureLimits::default()
            },
        )?;
        require_git_success(output, &args)
    }
}

/// Runs a hardened Git command in a workspace checkout and returns raw output.
pub(crate) fn run_workspace_git_raw<I, S>(
    programs: &ProgramTable,
    cwd: Option<&Path>,
    args: I,
    timeout: Duration,
    access: WorkspaceGitAccess,
) -> Result<GitOutput, GitError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    run_git_raw(programs, cwd, workspace_git_args(access, args), timeout)
}

/// Runs a hardened Git command in a workspace checkout and requires a zero exit status.
pub(crate) fn run_workspace_git<I, S>(
    programs: &ProgramTable,
    cwd: Option<&Path>,
    args: I,
    access: WorkspaceGitAccess,
) -> Result<GitOutput, GitError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    run_git(programs, cwd, workspace_git_args(access, args))
}

/// Reads configured remote names and URLs from a workspace checkout.
///
/// Uses the hardened workspace runner so remote inspection keeps the standard
/// timeout, process cleanup, disabled prompts and neutralized Git settings.
pub(crate) fn read_workspace_remote_urls(
    programs: &ProgramTable,
    cwd: &Path,
    timeout: Duration,
) -> Result<Vec<(String, String)>, GitError> {
    let args = ["config", "--null", "--get-regexp", r"^remote\..*\.url$"];
    let output = run_workspace_git_raw(
        programs,
        Some(cwd),
        args,
        timeout,
        WorkspaceGitAccess::ReadOnly,
    )?;
    if output.status.code() == Some(1) && output.stderr.is_empty() {
        return Ok(Vec::new());
    }
    let output = require_git_success(output, &args)?;
    let mut remotes = Vec::new();
    for entry in output.stdout_lossy().split_terminator('\0') {
        let Some((key, url)) = entry.split_once('\n') else {
            continue;
        };
        let Some(name) = key
            .strip_prefix("remote.")
            .and_then(|rest| rest.strip_suffix(".url"))
        else {
            continue;
        };
        remotes.push((name.to_owned(), url.to_owned()));
    }
    Ok(remotes)
}

/// Runs a hardened read-only Git command in a workspace checkout with a stdout limit.
pub(crate) fn run_workspace_git_bounded<I, S>(
    programs: &ProgramTable,
    cwd: Option<&Path>,
    args: I,
    limit: u64,
) -> Result<GitOutput, GitError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let prefixed = workspace_git_args(WorkspaceGitAccess::ReadOnly, args);
    let output = run_git_raw_full(
        programs,
        cwd,
        &prefixed,
        DEFAULT_GIT_TIMEOUT,
        false,
        None,
        CaptureLimits {
            stdout: limit,
            ..CaptureLimits::default()
        },
    )?;
    require_git_success(output, &prefixed)
}

/// As for `run_workspace_git_bounded`, but lets the caller interpret Git's exit code.
pub(crate) fn run_workspace_git_raw_bounded<I, S>(
    programs: &ProgramTable,
    cwd: Option<&Path>,
    args: I,
    limit: u64,
) -> Result<GitOutput, GitError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let prefixed = workspace_git_args(WorkspaceGitAccess::ReadOnly, args);
    run_git_raw_full(
        programs,
        cwd,
        &prefixed,
        DEFAULT_GIT_TIMEOUT,
        false,
        None,
        CaptureLimits {
            stdout: limit,
            ..CaptureLimits::default()
        },
    )
}

/// Runs a hardened read-only Git command in a workspace checkout with stdin and a stdout limit.
pub(crate) fn run_workspace_git_stdin_bounded<I, S>(
    programs: &ProgramTable,
    cwd: Option<&Path>,
    args: I,
    stdin: Vec<u8>,
    limit: u64,
) -> Result<GitOutput, GitError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let prefixed = workspace_git_args(WorkspaceGitAccess::ReadOnly, args);
    run_git_raw_full_with_stdin(
        programs,
        cwd,
        &prefixed,
        DEFAULT_GIT_TIMEOUT,
        false,
        None,
        CaptureLimits {
            stdout: limit,
            ..CaptureLimits::default()
        },
        Some(stdin),
    )
}

/// Requires a zero exit status and redacts Git diagnostics.
pub(crate) fn require_git_success<S: AsRef<OsStr>>(
    output: GitOutput,
    args: &[S],
) -> Result<GitOutput, GitError> {
    if !output.status.success() {
        let code = output
            .status
            .code()
            .map_or_else(|| "signal".to_owned(), |c| c.to_string());
        let stderr = redact_git_text(output.stderr_lossy().trim());
        return Err(GitError::CommandFailed {
            args: format_git_args(args),
            code,
            stderr,
        });
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_capture_refuses_stdout_over_the_limit() {
        let args = ["--version"];
        let programs = ProgramTable::default();
        let output = run_git_bounded(&programs, None, args, 128).expect("capture Git version");
        let size = output.stdout.len() as u64;
        assert!(run_git_bounded(&programs, None, args, size).is_ok());
        assert!(matches!(
            run_git_bounded(&programs, None, args, size - 1),
            Err(GitError::OutputTooLarge {
                stream: "stdout",
                ..
            })
        ));
    }

    #[test]
    fn git_honors_the_repositories_ssh_command() {
        let temp = tempfile::tempdir().expect("tempdir");
        let cwd = Some(temp.path());
        let programs = ProgramTable::default();
        run_git(&programs, cwd, ["init"]).expect("init");
        run_git(&programs, cwd, ["config", "ssh.variant", "simple"]).expect("set SSH variant");
        run_git(
            &programs,
            cwd,
            [
                "config",
                "core.sshCommand",
                "echo fixture-ssh-command >&2; exit 42; #",
            ],
        )
        .expect("set SSH command");
        assert!(matches!(
            run_git(&programs, cwd, ["ls-remote", "ssh://example.invalid/repo"]),
            Err(GitError::CommandFailed { stderr, .. }) if stderr.contains("fixture-ssh-command")
        ));
    }

    #[test]
    fn redact_git_arg_masks_userinfo_in_urls_and_scp_targets() {
        assert_eq!(
            redact_git_arg("https://user:secret@example.test/org/repo.git"),
            "https://***@example.test/org/repo.git"
        );
        assert_eq!(
            redact_git_arg("https://user:secret@example.test/org/repo.git?access_token=tok#frag"),
            "https://***@example.test/org/repo.git"
        );
        assert_eq!(
            redact_git_arg("https://example.test/org/repo.git?access_token=tok"),
            "https://example.test/org/repo.git"
        );
        assert_eq!(
            redact_git_arg("ssh://git@example.test:2222/org/repo.git#main"),
            "ssh://***@example.test:2222/org/repo.git"
        );
        assert_eq!(
            redact_git_arg("user:secret@example.test:org/repo.git"),
            "***@example.test:org/repo.git"
        );
        assert_eq!(redact_git_arg("/tmp/local/repo.git"), "/tmp/local/repo.git");
    }

    #[test]
    fn redact_git_text_masks_userinfo_in_free_form_stderr() {
        let text = "fatal: unable to access 'https://user:secret@example.test/repo.git/?access_token=tok#frag': host\n\
                    remote: user:secret@example.test:org/repo.git\n";

        let redacted = redact_git_text(text);

        assert!(!redacted.contains("secret"), "secret leaked: {redacted}");
        assert!(
            !redacted.contains("access_token"),
            "query leaked: {redacted}"
        );
        assert!(!redacted.contains("frag"), "fragment leaked: {redacted}");
        assert!(
            redacted.contains("https://***@example.test/repo.git/"),
            "URL userinfo was not redacted: {redacted}"
        );
        assert!(
            redacted.contains("***@example.test:org/repo.git"),
            "SCP userinfo was not redacted: {redacted}"
        );
    }

    #[cfg(unix)]
    #[test]
    #[expect(clippy::disallowed_methods, reason = "child guard test deadline")]
    fn child_guard_disarms_after_reap() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "exit 0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut guard = ChildGuard::spawn(&mut cmd).expect("spawn child");
        let deadline = Instant::now() + Duration::from_secs(5);
        while guard.try_wait().expect("try_wait child").is_none() {
            assert!(Instant::now() < deadline, "child did not exit");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            !guard.armed,
            "guard stayed armed after the child was reaped"
        );
    }

    #[test]
    fn default_git_timeout_matches_production_value() {
        assert_eq!(DEFAULT_GIT_TIMEOUT, Duration::from_secs(60));
    }

    #[test]
    fn git_times_out_and_kills_helper_after_leader_exits() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let programs = ProgramTable::default();
        run_git(&programs, Some(tmp.path()), ["init"])?;
        // Git for Windows can need seconds to start the helper on a busy machine.
        let timeout = Duration::from_millis(if cfg!(windows) { 8_000 } else { 1_500 });
        let result = run_git_raw(
            &programs,
            Some(tmp.path()),
            [
                "-c",
                "alias.wait=!(: > helper-started; for i in $(seq 1 200); do if test -f helper-release; then : > helper-escaped; exit; fi; sleep 0.1; done) &",
                "wait",
            ],
            timeout,
        );
        assert!(
            matches!(result, Err(GitError::Timeout { .. })),
            "expected timeout, got {result:?}"
        );
        assert!(tmp.path().join("helper-started").exists());
        std::fs::write(tmp.path().join("helper-release"), b"")?;
        std::thread::sleep(Duration::from_millis(500));
        assert!(
            !tmp.path().join("helper-escaped").exists(),
            "Git helper survived containment"
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    #[expect(clippy::disallowed_methods, reason = "Git process timeout")]
    fn spawn_and_capture_times_out_when_grandchild_holds_pipes() {
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let pid_file = tmp.path().join("grandchild.pid");
        let mut cmd = Command::new("sh");
        cmd.args([
            "-c",
            "sleep 30 & echo $! > \"$1\"; sleep 30",
            "sh",
            pid_file.to_str().expect("utf8 pid path"),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

        let started = Instant::now();
        let result = spawn_and_capture(
            cmd,
            "test".to_owned(),
            Duration::from_millis(200),
            None,
            CaptureLimits::default(),
            None,
        );

        assert!(
            matches!(result, Err(GitError::Timeout { .. })),
            "expected timeout, got {result:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "timeout took too long: {:?}",
            started.elapsed()
        );

        let pid_text = std::fs::read_to_string(&pid_file).expect("read grandchild pid");
        let grandchild_pid: i32 = pid_text.trim().parse().expect("parse grandchild pid");
        let pid = nix::unistd::Pid::from_raw(grandchild_pid);
        let mut gone = false;
        for _ in 0..40 {
            if matches!(
                nix::sys::signal::kill(pid, None),
                Err(nix::errno::Errno::ESRCH)
            ) {
                gone = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            gone,
            "grandchild process {grandchild_pid} survived process-group kill"
        );
    }

    #[test]
    fn is_local_repo_distinguishes_local_paths_and_file_urls_from_remotes() {
        assert!(is_local_repo("/tmp/repo.git"));
        assert!(is_local_repo("file:///tmp/repo.git"));
        assert!(is_local_repo("./repo.git"));
        assert!(!is_local_repo("https://example.test/repo.git"));
        assert!(!is_local_repo("ssh://git@example.test/repo.git"));
        assert!(!is_local_repo("git@example.test:org/repo.git"));
        assert!(!is_local_repo("ext::sh -c evil"));
        assert!(!is_local_repo("\\\\host\\share\\repo"));
        assert!(!is_local_repo("//host/share/repo"));
        assert!(is_local_repo("/tmp/absolute/repo.git"));
    }
}
