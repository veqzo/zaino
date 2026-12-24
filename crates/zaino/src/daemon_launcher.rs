//! On-demand local `zaino-daemon` launcher and lifecycle guard.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(windows)]
use win32job::Job;

use directories::ProjectDirs;
use thiserror::Error;
use zaino_protocol::InitializeResult;

use crate::daemon_client::{DaemonClient, DaemonClientError, WsDaemonClient};

/// Environment variable overriding the `zaino-daemon` executable path.
pub const ENV_DAEMON_BIN: &str = "ZAINO_DAEMON_BIN";
const DEFAULT_STARTUP_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(50);
const STDERR_TAIL_LINES: usize = 40;
const GRACEFUL_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(1);
const GRACEFUL_SHUTDOWN_GRACE: Duration = Duration::from_secs(30);

/// Time limit for an old Daemon to stop after it accepted `daemon.restart`.
pub const RESTART_STOP_TIMEOUT: Duration = GRACEFUL_SHUTDOWN_GRACE;

type StderrTail = Arc<Mutex<VecDeque<String>>>;

/// Configuration for connecting to or auto-starting the local `zaino-daemon`.
#[derive(Debug, Clone)]
pub struct DaemonLaunchConfig {
    /// Localhost socket address (`127.0.0.1:7432` by default).
    pub bind_addr: SocketAddr,
    /// Daemon OS data directory containing the `0600` `auth-token` file.
    pub data_dir: PathBuf,
    /// Optional explicit path to the `zaino-daemon` binary.
    pub daemon_bin: Option<PathBuf>,
    /// Maximum time to wait for a newly spawned Daemon to accept connections.
    pub startup_timeout: Duration,
    /// Extra environment variables passed only when spawning a new child process.
    pub env_overrides: Vec<(String, String)>,
}

impl DaemonLaunchConfig {
    /// Resolves the default launch configuration from environment overrides or OS directories.
    pub fn from_env() -> Result<Self, DaemonLaunchError> {
        let data_dir = resolve_default_data_dir()?;
        let daemon_bin = std::env::var_os(ENV_DAEMON_BIN)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let bind_addr = zaino_protocol::resolve_bind_addr(None, false).map_err(|err| {
            DaemonLaunchError::BindAddress {
                detail: err.to_string(),
            }
        })?;
        Ok(Self {
            bind_addr,
            data_dir,
            daemon_bin,
            startup_timeout: DEFAULT_STARTUP_TIMEOUT,
            env_overrides: Vec::new(),
        })
    }

    /// Returns the expected `auth-token` path inside `data_dir`.
    pub fn token_path(&self) -> PathBuf {
        self.data_dir.join("auth-token")
    }
}

/// Errors produced when locating, starting, or connecting to `zaino-daemon`.
#[derive(Debug, Error)]
pub enum DaemonLaunchError {
    /// Could not determine the OS data directory for `auth-token`.
    #[error("could not determine Zaino data directory for auth-token")]
    MissingDataDir,
    /// `ZAINO_BIND` was set but is not a valid loopback Daemon address.
    #[error("invalid Daemon bind address: {detail}")]
    BindAddress {
        /// Underlying bind-address error.
        detail: String,
    },
    /// Spawning `zaino-daemon serve` failed.
    #[error("failed to spawn `{bin}`: {source}")]
    Spawn {
        /// Executable path or name.
        bin: String,
        /// Underlying OS spawn error.
        #[source]
        source: std::io::Error,
    },
    /// Spawned `zaino-daemon` exited before becoming ready.
    #[error("zaino-daemon exited before becoming ready (status: {status}){stderr}")]
    ExitedEarly {
        /// Child process exit status description.
        status: String,
        /// Tail of the child's stderr, formatted for display.
        stderr: String,
    },
    /// Waiting on the spawned `zaino-daemon` child failed.
    #[error("failed to wait for the zaino-daemon child process: {source}")]
    Wait {
        /// Underlying OS wait error.
        #[source]
        source: std::io::Error,
    },
    /// Spawned `zaino-daemon` did not become reachable before `startup_timeout`.
    #[error("timed out waiting for zaino-daemon on {addr} ({last_error}){stderr}")]
    StartupTimeout {
        /// Target bind address.
        addr: SocketAddr,
        /// Last connection error observed while polling.
        last_error: String,
        /// Tail of the child's stderr, formatted for display.
        stderr: String,
    },
    /// The Daemon that accepted `daemon.restart` did not stop in time.
    #[error("the old zaino-daemon on {addr} did not stop after the restart ({last_error})")]
    RestartTimeout {
        /// Target bind address.
        addr: SocketAddr,
        /// Last observation of the old Daemon.
        last_error: String,
    },
    /// Failed to connect to an already-running Daemon.
    #[error(transparent)]
    Client(#[from] DaemonClientError),
}

/// Guard for an auto-started `zaino-daemon` child process.
///
/// Kills and reaps the child on [`Drop`] so no orphan Daemon processes remain. The blocking
/// wait runs on a detached thread so the GPUI UI thread never waits for the child.
///
/// The guard also ties the child lifetime to this process: a kill-on-close Windows Job
/// Object, or on Unix a pipe that the Daemon watches through its standard input. If the
/// Client crashes, the OS closes the handle or pipe and the Daemon exits too.
#[derive(Debug)]
pub struct ManagedDaemonProcess {
    child: Option<Child>,
    #[cfg(windows)]
    job: Option<Job>,
    #[cfg(unix)]
    parent_pipe: Option<UnixStream>,
}

impl ManagedDaemonProcess {
    /// Wraps a spawned `zaino-daemon` child process without a parent-death guard.
    pub const fn new(child: Child) -> Self {
        Self {
            child: Some(child),
            #[cfg(windows)]
            job: None,
            #[cfg(unix)]
            parent_pipe: None,
        }
    }

    /// Spawns `cmd` inside a platform parent-death guard.
    #[cfg(windows)]
    fn spawn_managed(cmd: &mut Command) -> std::io::Result<Self> {
        let (child, job) = windows_job::spawn(cmd)?;
        Ok(Self {
            child: Some(child),
            job: Some(job),
        })
    }

    /// Spawns `cmd` with a pipe on standard input that the Daemon watches for EOF.
    #[cfg(unix)]
    fn spawn_managed(cmd: &mut Command) -> std::io::Result<Self> {
        use std::os::fd::OwnedFd;

        let (read, write) = UnixStream::pair()?;
        cmd.stdin(Stdio::from(OwnedFd::from(read)));
        cmd.env(zaino_protocol::ENV_PARENT_WATCH, "1");
        Ok(Self {
            child: Some(cmd.spawn()?),
            parent_pipe: Some(write),
        })
    }

    #[cfg(not(any(unix, windows)))]
    fn spawn_managed(cmd: &mut Command) -> std::io::Result<Self> {
        Ok(Self {
            child: Some(cmd.spawn()?),
        })
    }

    /// Terminates and reaps the managed child process if still running.
    ///
    /// This blocks; call it from tests or a background thread, never from the UI thread.
    pub fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            stop_child(&mut child);
        }
        #[cfg(windows)]
        drop(self.job.take());
        #[cfg(unix)]
        drop(self.parent_pipe.take());
    }

    /// Stops the managed child off the UI thread.
    ///
    /// If a connected client is available, the Daemon is asked to shut down gracefully first and
    /// gets a grace period to finish work such as a git sync before it is killed.
    pub fn stop_in_background(
        self,
        client: Option<Arc<dyn DaemonClient>>,
        runtime: Arc<tokio::runtime::Runtime>,
    ) -> tokio::sync::oneshot::Receiver<()> {
        let (done, completion) = tokio::sync::oneshot::channel();
        if self.child.is_none() {
            done.send(()).ok();
            return completion;
        }
        // Only a multi-thread runtime can drive the client independently here.
        // Dropping a current-thread runtime on this worker would cancel pending
        // requests and wake their GPUI tasks off the owning thread.
        let runtime = matches!(
            runtime.handle().runtime_flavor(),
            tokio::runtime::RuntimeFlavor::MultiThread
        )
        .then_some(runtime);
        std::thread::spawn(move || {
            self.stop_gracefully(client);
            // The Drop path keeps the RPC transport alive for the shutdown request.
            drop(runtime);
            done.send(()).ok();
        });
        completion
    }

    /// Waits for a child that is already stopping, and kills it after `grace`.
    /// This blocks and must run off the UI thread.
    fn wait_for_exit(mut self, grace: Duration) {
        if let Some(child) = self.child.take() {
            wait_or_kill(child, grace);
        }
    }

    /// Requests shutdown and reaps the child, retaining its parent-death guard until it exits.
    /// This blocks and must run off the UI thread.
    pub(crate) fn stop_gracefully(mut self, client: Option<Arc<dyn DaemonClient>>) {
        if let Some(child) = self.child.take() {
            let grace = client.map_or(Duration::ZERO, |client| try_graceful_shutdown(&client));
            wait_or_kill(child, grace);
        }
    }
}

impl Drop for ManagedDaemonProcess {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            #[cfg(windows)]
            let job = self.job.take();
            #[cfg(unix)]
            let parent_pipe = self.parent_pipe.take();
            std::thread::spawn(move || {
                stop_child(&mut child);
                #[cfg(windows)]
                drop(job);
                #[cfg(unix)]
                drop(parent_pipe);
            });
        }
    }
}

fn try_graceful_shutdown(client: &Arc<dyn DaemonClient>) -> Duration {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        tracing::debug!("failed to build a runtime for graceful Daemon shutdown");
        return Duration::ZERO;
    };

    let request = runtime.block_on(async {
        tokio::time::timeout(GRACEFUL_SHUTDOWN_TIMEOUT, client.daemon_shutdown()).await
    });
    match request {
        Ok(Ok(result)) if result.accepted => GRACEFUL_SHUTDOWN_GRACE,
        Ok(Ok(_)) => Duration::ZERO,
        Ok(Err(err)) => {
            tracing::debug!(error = %err, "graceful Daemon shutdown request failed");
            Duration::ZERO
        }
        Err(_) => {
            tracing::debug!("graceful Daemon shutdown request timed out");
            Duration::ZERO
        }
    }
}

#[expect(clippy::disallowed_methods, reason = "Daemon process timeout")]
fn wait_or_kill(mut child: Child, grace: Duration) {
    let deadline = Instant::now() + grace;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => {}
            Err(err) => {
                tracing::debug!(error = %err, "failed to poll zaino-daemon child");
                break;
            }
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    stop_child(&mut child);
}

fn stop_child(child: &mut Child) {
    if let Err(err) = child.kill() {
        tracing::debug!(error = %err, "failed to kill zaino-daemon child");
    }
    if let Err(err) = child.wait() {
        tracing::debug!(error = %err, "failed to reap zaino-daemon child");
    }
}

/// Result of [`connect_or_launch`].
#[derive(Debug)]
pub struct LaunchedDaemon {
    /// Connected and initialized WebSocket client.
    pub client: WsDaemonClient,
    /// `initialize` handshake result from the Daemon.
    pub init: InitializeResult,
    /// Managed child handle (`Some` if auto-started by this call, `None` if reused).
    pub process: Option<ManagedDaemonProcess>,
}

/// Connects to an already-running local `zaino-daemon`, or spawns one on demand.
#[expect(clippy::disallowed_methods, reason = "Daemon process timeout")]
pub async fn connect_or_launch(
    config: &DaemonLaunchConfig,
) -> Result<LaunchedDaemon, DaemonLaunchError> {
    let token_path = config.token_path();
    if token_path.exists() {
        match WsDaemonClient::connect_with_token_file(config.bind_addr, &token_path).await {
            Ok((client, init)) => {
                tracing::info!(addr = %config.bind_addr, "connected to running zaino-daemon");
                return Ok(LaunchedDaemon {
                    client,
                    init,
                    process: None,
                });
            }
            Err(err) if is_refused(&err) => {
                tracing::debug!(
                    addr = %config.bind_addr,
                    "no zaino-daemon listening; auto-starting"
                );
            }
            Err(err) => return Err(DaemonLaunchError::Client(err)),
        }
    }

    let bin = resolve_daemon_binary(config.daemon_bin.as_deref());
    tracing::info!(bin = %bin.display(), addr = %config.bind_addr, "auto-starting zaino-daemon");

    let mut cmd = Command::new(&bin);
    cmd.args(["serve", "--bind", &config.bind_addr.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    for (k, v) in &config.env_overrides {
        cmd.env(k, v);
    }

    let mut managed = ManagedDaemonProcess::spawn_managed(&mut cmd).map_err(|source| {
        DaemonLaunchError::Spawn {
            bin: bin.display().to_string(),
            source,
        }
    })?;
    let stderr_tail = managed
        .child
        .as_mut()
        .and_then(|child| child.stderr.take())
        .map_or_else(StderrTail::default, capture_stderr_tail);

    let deadline = Instant::now() + config.startup_timeout;
    let mut last_error = String::from("auth-token not created yet");

    while Instant::now() < deadline {
        if let Some(child) = managed.child.as_mut() {
            match child.try_wait() {
                Ok(Some(status)) => {
                    drop(managed.child.take());
                    return Err(DaemonLaunchError::ExitedEarly {
                        status: status.to_string(),
                        stderr: format_stderr_tail(&stderr_tail),
                    });
                }
                Ok(None) => {}
                Err(source) => return Err(DaemonLaunchError::Wait { source }),
            }
        }

        if token_path.exists() {
            match WsDaemonClient::connect_with_token_file(config.bind_addr, &token_path).await {
                Ok((client, init)) => {
                    return Ok(LaunchedDaemon {
                        client,
                        init,
                        process: Some(managed),
                    });
                }
                Err(err) => {
                    last_error = err.to_string();
                }
            }
        }

        tokio::time::sleep(POLL_INTERVAL).await;
    }

    Err(DaemonLaunchError::StartupTimeout {
        addr: config.bind_addr,
        last_error,
        stderr: format_stderr_tail(&stderr_tail),
    })
}

/// Connects after the Daemon accepted `daemon.restart`.
///
/// Waits until the old Daemon has stopped before it starts a new one: first for the exit of
/// `previous`, the child this Client started, then until the old Daemon no longer serves the
/// bind address. A Daemon that some other program already started again is reused.
///
/// Only errors that a stopping Daemon causes are tried again, until `stop_timeout`. A refused
/// token or a wrong Daemon proof fails at once.
#[expect(clippy::disallowed_methods, reason = "Daemon process timeout")]
pub async fn connect_after_restart(
    config: &DaemonLaunchConfig,
    previous: Option<ManagedDaemonProcess>,
    stop_timeout: Duration,
) -> Result<LaunchedDaemon, DaemonLaunchError> {
    let deadline = Instant::now() + stop_timeout;
    if let Some(previous) = previous {
        let wait = tokio::task::spawn_blocking(move || previous.wait_for_exit(stop_timeout));
        if let Err(err) = wait.await {
            tracing::warn!(%err, "waiting for the old zaino-daemon failed");
        }
    }

    let token_path = config.token_path();
    loop {
        let last_error = if token_path.exists() {
            match WsDaemonClient::connect_with_token_file(config.bind_addr, &token_path).await {
                Ok((client, init)) => {
                    return Ok(LaunchedDaemon {
                        client,
                        init,
                        process: None,
                    });
                }
                Err(err) if is_refused(&err) => break,
                Err(err) if is_from_stopping_daemon(&err) => err.to_string(),
                Err(err) => return Err(DaemonLaunchError::Client(err)),
            }
        } else {
            // The old Daemon removes its token file before it releases the port.
            match tokio::net::TcpStream::connect(config.bind_addr).await {
                Err(err) if err.kind() == std::io::ErrorKind::ConnectionRefused => break,
                Err(err) => err.to_string(),
                Ok(_) => "the port is still in use".to_owned(),
            }
        };
        if Instant::now() >= deadline {
            return Err(DaemonLaunchError::RestartTimeout {
                addr: config.bind_addr,
                last_error,
            });
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }

    connect_or_launch(config).await
}

fn is_refused(err: &DaemonClientError) -> bool {
    matches!(
        err,
        DaemonClientError::ConnectIo { source, .. }
            if source.kind() == std::io::ErrorKind::ConnectionRefused
    )
}

fn is_from_stopping_daemon(err: &DaemonClientError) -> bool {
    use std::io::ErrorKind;

    match err {
        DaemonClientError::ConnectIo { source, .. } => matches!(
            source.kind(),
            ErrorKind::ConnectionReset
                | ErrorKind::ConnectionAborted
                | ErrorKind::BrokenPipe
                | ErrorKind::UnexpectedEof
                | ErrorKind::NotConnected
        ),
        DaemonClientError::ReadToken { source, .. } => {
            // Windows reports a file with a pending delete as access denied.
            source.kind() == ErrorKind::NotFound
                || (cfg!(windows) && source.kind() == ErrorKind::PermissionDenied)
        }
        DaemonClientError::Transport { .. } | DaemonClientError::Timeout { .. } => true,
        _ => false,
    }
}

fn capture_stderr_tail(stderr: ChildStderr) -> StderrTail {
    let tail: StderrTail = Arc::new(Mutex::new(VecDeque::with_capacity(STDERR_TAIL_LINES)));
    let sink = Arc::clone(&tail);

    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines() {
            let Ok(line) = line else {
                break;
            };
            let mut guard = sink
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.len() == STDERR_TAIL_LINES {
                guard.pop_front();
            }
            guard.push_back(line);
        }
    });

    tail
}

fn format_stderr_tail(tail: &StderrTail) -> String {
    let guard = tail
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if guard.is_empty() {
        return String::new();
    }
    format!(
        "\nDaemon stderr:\n{}",
        guard.iter().cloned().collect::<Vec<_>>().join("\n")
    )
}

fn resolve_daemon_binary(explicit: Option<&Path>) -> PathBuf {
    if let Some(path) = explicit {
        return path.to_path_buf();
    }
    match std::env::current_exe() {
        Ok(current) => {
            if let Some(dir) = current.parent() {
                let sibling = dir.join(daemon_exe_name());
                if sibling.is_file() {
                    return sibling;
                }
            }
        }
        Err(err) => {
            tracing::debug!(error = %err, "could not resolve current executable; using PATH");
        }
    }
    PathBuf::from(daemon_exe_name())
}

const fn daemon_exe_name() -> &'static str {
    if cfg!(windows) {
        "zaino-daemon.exe"
    } else {
        "zaino-daemon"
    }
}

fn resolve_default_data_dir() -> Result<PathBuf, DaemonLaunchError> {
    if let Some(data_dir) = std::env::var_os("ZAINO_DATA_DIR").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(data_dir));
    }
    if let Some(home) = std::env::var_os("ZAINO_HOME").filter(|v| !v.is_empty()) {
        let home_path = PathBuf::from(home);
        return Ok(if cfg!(target_os = "macos") {
            home_path.join("Library/Application Support/zaino")
        } else if cfg!(windows) {
            home_path.join("AppData/Local/zaino/data")
        } else {
            home_path.join(".local/share/zaino")
        });
    }
    let project_dirs =
        ProjectDirs::from("", "", "zaino").ok_or(DaemonLaunchError::MissingDataDir)?;
    Ok(project_dirs.data_local_dir().to_path_buf())
}

/// Spawns the child suspended, assigns it to a kill-on-close Job Object, then resumes it.
///
/// The same pattern guards `git` subprocesses in `zaino-daemon`. Assigning before the first
/// instruction prevents the Daemon from starting work outside the job.
#[cfg(windows)]
mod windows_job {
    use std::io;
    use std::os::windows::io::{AsHandle as _, AsRawHandle as _};
    use std::os::windows::process::CommandExt as _;
    use std::process::{Child, Command};

    use win32job::Job;

    pub(super) fn spawn(cmd: &mut Command) -> io::Result<(Child, Job)> {
        const CREATE_SUSPENDED: u32 = 0x0000_0004;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let mut info = win32job::ExtendedLimitInfo::new();
        info.limit_kill_on_job_close();
        let job = Job::create_with_limit_info(&info).map_err(|err| {
            io::Error::other(format!(
                "failed to create Windows Job Object: {}",
                io::Error::from(err)
            ))
        })?;

        let mut child = cmd
            .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW)
            .spawn()?;
        let started = job
            .assign_process(child.as_raw_handle() as isize)
            .map_err(|err| {
                io::Error::other(format!(
                    "failed to assign zaino-daemon to Windows Job Object: {}",
                    io::Error::from(err)
                ))
            })
            .and_then(|()| process_wrap::std::resume_process(child.as_handle()));
        if let Err(err) = started {
            // A failed assignment leaves the child outside the job. Terminate it directly
            // as well as closing the job, then wait for its exit.
            drop(job);
            if let Err(cleanup_err) = child.kill() {
                tracing::debug!(?cleanup_err, "failed to kill suspended zaino-daemon child");
            }
            if let Err(cleanup_err) = child.wait() {
                tracing::debug!(?cleanup_err, "failed to reap suspended zaino-daemon child");
            }
            return Err(err);
        }

        Ok((child, job))
    }
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    #[test]
    #[expect(clippy::disallowed_methods, reason = "Daemon process timeout")]
    fn windows_job_kills_the_daemon_when_its_handle_closes() {
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        use super::ManagedDaemonProcess;

        let mut cmd = Command::new("cmd");
        cmd.args(["/C", "ping", "-n", "60", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut managed = ManagedDaemonProcess::spawn_managed(&mut cmd).expect("spawn child");
        let child = managed.child.as_mut().expect("managed child");
        assert!(
            child.try_wait().expect("poll child").is_none(),
            "ping exited before the job handle closed"
        );

        // Simulate a crashed Client: the OS closes the only Job handle.
        drop(managed.job.take());

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let exited = managed
                .child
                .as_mut()
                .expect("managed child")
                .try_wait()
                .expect("poll child")
                .is_some();
            if exited {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "child survived the kill-on-close Job Object"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
        managed.stop();
    }

    #[cfg(unix)]
    #[test]
    #[expect(clippy::disallowed_methods, reason = "Daemon process timeout")]
    fn unix_parent_pipe_reaches_eof_when_the_client_closes_it() {
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        use super::ManagedDaemonProcess;

        let mut cmd = Command::new("sh");
        cmd.args(["-c", "cat >/dev/null"])
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut managed = ManagedDaemonProcess::spawn_managed(&mut cmd).expect("spawn child");
        assert!(
            managed
                .child
                .as_mut()
                .expect("managed child")
                .try_wait()
                .expect("poll child")
                .is_none(),
            "reader exited before the parent pipe closed"
        );

        // Simulate the Client going away: the write end is the last reference.
        drop(managed.parent_pipe.take());

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let exited = managed
                .child
                .as_mut()
                .expect("managed child")
                .try_wait()
                .expect("poll child")
                .is_some();
            if exited {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "reader survived the closed parent pipe"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
        managed.stop();
    }
}
