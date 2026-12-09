//! System `git` subprocess runner with argument lists, explicit timeouts, and kill+reap on drop.

use std::ffi::OsStr;
use std::io::Read as _;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use thiserror::Error;

/// Default timeout for a single `git` subprocess invocation.
pub(crate) const DEFAULT_GIT_TIMEOUT: Duration = Duration::from_secs(60);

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

struct ChildGuard {
    child: Option<Child>,
}

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    fn as_mut(&mut self) -> Option<&mut Child> {
        self.child.as_mut()
    }

    fn disarm(&mut self) {
        self.child = None;
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            if let Err(err) = child.kill() {
                tracing::debug!(?err, "failed to kill git child process on drop");
            }
            if let Err(err) = child.wait() {
                tracing::debug!(?err, "failed to reap git child process on drop");
            }
        }
    }
}

/// Runs `git` with explicit arguments and timeout, returning raw status and output.
pub(crate) fn run_git_raw<I, S>(
    cwd: Option<&Path>,
    args: I,
    timeout: Duration,
) -> Result<GitOutput, GitError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let arg_list: Vec<std::ffi::OsString> = args
        .into_iter()
        .map(|arg| arg.as_ref().to_os_string())
        .collect();
    let args_display = arg_list
        .iter()
        .map(|arg| arg.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");

    let mut cmd = Command::new("git");
    cmd.args(&arg_list)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }

    let mut child = cmd.spawn().map_err(|source| GitError::Spawn {
        args: args_display.clone(),
        source,
    })?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let mut guard = ChildGuard::new(child);

    std::thread::scope(|scope| {
        let stdout_handle = scope.spawn(move || -> std::io::Result<Vec<u8>> {
            let mut buf = Vec::new();
            if let Some(mut pipe) = stdout_pipe {
                pipe.read_to_end(&mut buf)?;
            }
            Ok(buf)
        });
        let stderr_handle = scope.spawn(move || -> std::io::Result<Vec<u8>> {
            let mut buf = Vec::new();
            if let Some(mut pipe) = stderr_pipe {
                pipe.read_to_end(&mut buf)?;
            }
            Ok(buf)
        });

        let deadline = Instant::now() + timeout;
        let status = loop {
            let Some(child_ref) = guard.as_mut() else {
                return Err(GitError::Wait {
                    args: args_display,
                    source: std::io::Error::other("child process missing"),
                });
            };
            match child_ref.try_wait() {
                Ok(Some(status)) => {
                    guard.disarm();
                    break status;
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        drop(guard);
                        return Err(GitError::Timeout {
                            args: args_display,
                            timeout_secs: timeout.as_secs(),
                        });
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(source) => {
                    drop(guard);
                    return Err(GitError::Wait {
                        args: args_display,
                        source,
                    });
                }
            }
        };

        let stdout = stdout_handle
            .join()
            .map_err(|_| GitError::Wait {
                args: args_display.clone(),
                source: std::io::Error::other("git stdout reader thread panicked"),
            })?
            .map_err(|source| GitError::Wait {
                args: args_display.clone(),
                source,
            })?;

        let stderr = stderr_handle
            .join()
            .map_err(|_| GitError::Wait {
                args: args_display.clone(),
                source: std::io::Error::other("git stderr reader thread panicked"),
            })?
            .map_err(|source| GitError::Wait {
                args: args_display,
                source,
            })?;

        Ok(GitOutput {
            status,
            stdout,
            stderr,
        })
    })
}

/// Runs `git` with [`DEFAULT_GIT_TIMEOUT`] and requires a zero exit status.
pub(crate) fn run_git<I, S>(cwd: Option<&Path>, args: I) -> Result<GitOutput, GitError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let arg_list: Vec<std::ffi::OsString> = args
        .into_iter()
        .map(|arg| arg.as_ref().to_os_string())
        .collect();
    let args_display = arg_list
        .iter()
        .map(|arg| arg.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");

    let output = run_git_raw(cwd, &arg_list, DEFAULT_GIT_TIMEOUT)?;
    if !output.status.success() {
        let code = output
            .status
            .code()
            .map_or_else(|| "signal".to_owned(), |c| c.to_string());
        let stderr = output.stderr_lossy().trim().to_owned();
        return Err(GitError::CommandFailed {
            args: args_display,
            code,
            stderr,
        });
    }
    Ok(output)
}
