//! On-demand local `zaino-daemon` launcher and lifecycle guard.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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
    /// Failed to connect to an already-running Daemon.
    #[error(transparent)]
    Client(#[from] DaemonClientError),
}

/// Guard for an auto-started `zaino-daemon` child process.
///
/// Kills and reaps the child on [`Drop`] so no orphan Daemon processes remain. The blocking
/// wait runs on a detached thread so the GPUI UI thread never waits for the child.
#[derive(Debug)]
pub struct ManagedDaemonProcess {
    child: Option<Child>,
}

impl ManagedDaemonProcess {
    /// Wraps a spawned `zaino-daemon` child process.
    pub const fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    /// Terminates and reaps the managed child process if still running.
    ///
    /// This blocks; call it from tests or a background thread, never from the UI thread.
    pub fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            stop_child(&mut child);
        }
    }

    /// Stops the managed child off the UI thread.
    ///
    /// If a connected client is available, the Daemon is asked to shut down gracefully first and
    /// gets a grace period to finish work such as a git sync before it is killed.
    pub fn stop_in_background(
        mut self,
        client: Option<Arc<dyn DaemonClient>>,
        runtime: Arc<tokio::runtime::Runtime>,
    ) {
        let Some(child) = self.child.take() else {
            return;
        };

        std::thread::spawn(move || {
            let grace = match client {
                Some(client) => try_graceful_shutdown(&client),
                None => Duration::ZERO,
            };
            wait_or_kill(child, grace);
            // Keep the application runtime alive until the graceful attempt has finished.
            drop(runtime);
        });
    }
}

impl Drop for ManagedDaemonProcess {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            std::thread::spawn(move || stop_child(&mut child));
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
            Err(DaemonClientError::ConnectIo { source, .. })
                if source.kind() == std::io::ErrorKind::ConnectionRefused =>
            {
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

    let mut child = cmd.spawn().map_err(|source| DaemonLaunchError::Spawn {
        bin: bin.display().to_string(),
        source,
    })?;
    let stderr_tail = child
        .stderr
        .take()
        .map_or_else(StderrTail::default, capture_stderr_tail);
    let mut managed = ManagedDaemonProcess::new(child);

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
