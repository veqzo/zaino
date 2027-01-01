//! WebSocket JSON-RPC 2.0 server (`zaino-daemon serve`).

mod auth;
mod connection;
pub(crate) use connection::into_message;
mod connections;
pub use connections::ConnectionId;
use connections::Connections;
mod display;
pub(crate) use display::tool_definitions as display_tools;
mod handlers;
mod handshake;
mod head_watcher;
mod heartbeat;
mod orchestration;
mod order;
mod signals;
mod startup;
mod watcher;
use connection::handle_connection;
#[cfg(test)]
use connection::send_response;
use startup::start_with_github;

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{Sink, SinkExt, StreamExt};
use thiserror::Error;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, broadcast};
use tokio::task::{Id, JoinSet};
use tokio::time::Instant;
use tokio_tungstenite::accept_hdr_async_with_config;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_util::sync::CancellationToken;
use zaino_protocol::{
    BindAddrError, Frame, JsonRpcError, JsonRpcRequest, JsonRpcResponse, MAX_FRAME_SIZE_BYTES,
    Method, NOTIFY_LISTS_CHANGED, RequestId, WS_PING_INTERVAL, WS_READ_TIMEOUT, receiver_limits,
    resolve_bind_addr as resolve_shared_bind_addr,
};

use crate::identity::{MachineIdentityError, read_env_role};
use crate::notify::{Notifier, Outgoing};
use crate::paths::DaemonPaths;
use crate::session::SessionManager;
use crate::session::adapter::HarnessRegistry;
use crate::workspace::WorkspaceManager;

use auth::publish_token;
use handlers::{ServerState, dispatch_request};
use handshake::validate_upgrade_request;
use head_watcher::HeadSource;
use order::Order;
use watcher::spawn_watcher;

/// Notifications held back for a response before they go out anyway.
const MAX_HELD_NOTIFICATIONS: usize = 128;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CONCURRENT_CONNECTIONS: usize = 32;
/// One request that runs and 64 more.
const MAX_OPEN_REQUESTS: usize = 65;
/// Wait after a failed accept so a resource error cannot spin at full CPU.
const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(100);

/// Accepts the next connection, or returns `None` when `shutdown` is cancelled.
///
/// A failed accept waits [`ACCEPT_RETRY_DELAY`] before it tries again. This
/// stops a resource error such as `EMFILE` from spinning at full CPU and
/// filling the log. Shutdown ends the wait at once.
#[expect(
    clippy::disallowed_methods,
    reason = "accept_with_retry is the one helper that retries a failed accept"
)]
async fn accept_with_retry(
    listener: &TcpListener,
    shutdown: &CancellationToken,
) -> Option<(TcpStream, SocketAddr)> {
    retry_accept(shutdown, || listener.accept()).await
}

async fn retry_accept<T, F: Future<Output = std::io::Result<T>>>(
    shutdown: &CancellationToken,
    mut accept: impl FnMut() -> F,
) -> Option<T> {
    loop {
        tokio::select! {
            biased;
            () = shutdown.cancelled() => return None,
            accepted = accept() => match accepted {
                Ok(connection) => return Some(connection),
                Err(err) => {
                    tracing::warn!(?err, "Listener accept failed");
                    tokio::select! {
                        biased;
                        () = shutdown.cancelled() => return None,
                        () = tokio::time::sleep(ACCEPT_RETRY_DELAY) => {}
                    }
                }
            }
        }
    }
}

#[tokio::test]
async fn accept_with_retry_waits_after_failed_accept() {
    let mut attempts = 0;
    let shutdown = CancellationToken::new();
    let started = Instant::now();
    let accepted = retry_accept(&shutdown, || {
        attempts += 1;
        std::future::ready(if attempts == 1 {
            Err(std::io::ErrorKind::ConnectionAborted.into())
        } else {
            Ok(42)
        })
    })
    .await;
    assert_eq!(accepted, Some(42));
    assert_eq!(attempts, 2);
    assert!(
        started.elapsed() >= ACCEPT_RETRY_DELAY.saturating_sub(Duration::from_millis(10)),
        "failed accept retried after {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn accept_with_retry_accepts_again_after_more_errors() {
    let mut attempts = 0;
    let shutdown = CancellationToken::new();
    let accepted = retry_accept(&shutdown, || {
        attempts += 1;
        std::future::ready(if attempts < 3 {
            Err(std::io::ErrorKind::ConnectionReset.into())
        } else {
            Ok(7)
        })
    })
    .await;
    assert_eq!(accepted, Some(7));
    assert_eq!(attempts, 3);
}

#[tokio::test]
async fn accept_with_retry_stops_at_once_when_shutdown_cancels_the_wait() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let shutdown = CancellationToken::new();
    let cancel = shutdown.clone();
    let attempts = Arc::new(AtomicUsize::new(0));
    let polls = Arc::clone(&attempts);
    let waiter = tokio::spawn(async move {
        retry_accept::<(), _>(&shutdown, || {
            polls.fetch_add(1, Ordering::SeqCst);
            std::future::ready(Err(std::io::ErrorKind::PermissionDenied.into()))
        })
        .await
    });
    while attempts.load(Ordering::SeqCst) == 0 {
        tokio::task::yield_now().await;
    }
    cancel.cancel();
    let result = tokio::time::timeout(Duration::from_millis(50), waiter)
        .await
        .expect("shutdown must end the retry wait")
        .expect("retry task");
    assert_eq!(result, None);
}

#[tokio::test]
async fn accept_with_retry_returns_none_when_already_cancelled() {
    let shutdown = CancellationToken::new();
    shutdown.cancel();
    let accepted = retry_accept::<(), _>(&shutdown, || std::future::ready(Ok(()))).await;
    assert_eq!(accepted, None);
}

#[tokio::test]
async fn accept_with_retry_accepts_an_open_listener_and_stops_on_shutdown() {
    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let shutdown = CancellationToken::new();
    let client = tokio::spawn(async move { TcpStream::connect(addr).await.expect("connect") });
    let accepted = accept_with_retry(&listener, &shutdown).await;
    assert!(accepted.is_some());
    client.await.expect("client");

    let cancel = shutdown.clone();
    let waiter = tokio::spawn(async move { accept_with_retry(&listener, &cancel).await });
    tokio::task::yield_now().await;
    shutdown.cancel();
    let result = tokio::time::timeout(Duration::from_millis(50), waiter)
        .await
        .expect("shutdown must end the accept wait")
        .expect("retry task");
    assert!(result.is_none());
}

/// Errors produced when starting or running the Daemon WebSocket server.
#[derive(Debug, Error)]
pub enum ServerError {
    /// Relay registration or local identity failed.
    #[error("Relay startup failed: {0}")]
    Relay(anyhow::Error),
    /// The container path map cannot identify a host directory.
    #[error("invalid ZAINO_HOST_PATHS: expected comma-separated /container=/host pairs")]
    InvalidHostPaths,
    /// Failed to parse `ZAINO_BIND` or `--bind` address.
    #[error("invalid bind address `{raw}`: expected `<ip>` or `<ip>:<port>`")]
    InvalidBindAddress {
        /// Raw bind string.
        raw: String,
    },
    /// Failed to obtain OS cryptographic randomness for the auth token.
    #[error("failed to generate WebSocket auth token: {detail}")]
    TokenEntropy {
        /// Underlying RNG error description.
        detail: String,
    },
    /// Another process still owns the token.
    #[error("token lock busy")]
    TokenLockBusy,
    /// Failed to write the Daemon auth token file.
    #[error("failed to write auth token file `{path}`: {source}")]
    WriteToken {
        /// Token file path.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Failed to remove the Daemon auth token file during shutdown.
    #[error("failed to remove auth token file `{path}`: {source}")]
    RemoveToken {
        /// Token file path.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Failed to bind the TCP listener.
    #[error("failed to bind WebSocket listener on `{addr}`: {source}")]
    Bind {
        /// Target socket address.
        addr: SocketAddr,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Refused to bind plaintext `ws://` on a non-loopback address without opt-in.
    #[error(
        "refusing to bind plaintext ws:// on non-loopback address `{addr}` without `--allow-remote-bind`"
    )]
    RemoteBindDisallowed {
        /// Rejected non-loopback socket address.
        addr: SocketAddr,
    },
    /// Failed to initialize the Tokio runtime.
    #[error("failed to start async runtime: {0}")]
    Runtime(#[source] std::io::Error),
    /// Failed to join a server task.
    #[error("Daemon server task failed: {0}")]
    Task(#[source] tokio::task::JoinError),
    /// Failed to read `ZAINO_ROLE` at startup.
    #[error("failed to read ZAINO_ROLE: {0}")]
    EnvRole(#[from] MachineIdentityError),
    /// Failed to load persisted Workspace or Session state from the Daemon data directory.
    #[error("failed to load persisted Daemon state: {0}")]
    StateLoad(String),
}

/// Configuration for [`start_server`].
#[derive(Debug, Clone)]
pub struct ServeConfig {
    /// Resolved Daemon Store and OS directories.
    pub paths: DaemonPaths,
    /// Socket address to bind (`127.0.0.1:7432` by default, or `:0` in tests).
    pub bind_addr: SocketAddr,
    /// `ZAINO_ROLE` value read once at startup.
    pub env_role: Option<String>,
    /// Cancellation token used to trigger graceful shutdown.
    pub shutdown: CancellationToken,
}

/// Running WebSocket server handle.
pub struct ServeHandle {
    #[cfg(test)]
    relay_state: ServerState,
    connections: Connections,
    /// Actual bound socket address (useful when binding to port `0`).
    pub local_addr: SocketAddr,
    /// Path to the user-only authentication token file.
    pub token_path: PathBuf,
    /// Cancellation token that stops the server when cancelled.
    pub shutdown: CancellationToken,
    #[cfg(feature = "test-support")]
    harnesses: Arc<HarnessRegistry>,
    #[cfg(test)]
    agent_task: tokio::task::AbortHandle,
    #[cfg(test)]
    notifications: Notifier,
    task: tokio::task::JoinHandle<Result<(), ServerError>>,
}

impl ServeHandle {
    /// Returns a snapshot of authenticated connections.
    #[must_use]
    pub fn connection_ids(&self) -> Vec<ConnectionId> {
        self.connections.ids()
    }

    /// Requests disconnection of one Client. Stale IDs have no effect.
    pub fn close_connection(&self, id: ConnectionId) {
        self.connections.close(id);
    }

    /// Registers a test-only Harness adapter (such as `"fake"`) on the running server.
    #[cfg(feature = "test-support")]
    pub fn register_test_harness(&self, adapter: Arc<dyn crate::SessionHarnessAdapter>) {
        self.harnesses.register(adapter);
    }

    /// Signals shutdown and waits for the server task to exit.
    pub async fn shutdown(self) {
        self.shutdown.cancel();
        if let Err(err) = self.wait().await {
            tracing::error!(%err, "Daemon shutdown failed");
        }
    }

    async fn wait(self) -> Result<(), ServerError> {
        self.task.await.map_err(ServerError::Task)?
    }
}

/// Resolves the WebSocket bind address from `--bind`, `ZAINO_BIND`, or `127.0.0.1:7432`.
///
/// Non-loopback addresses are rejected unless `allow_remote_bind` (`--allow-remote-bind`) is set,
/// because `ws://` is plaintext and requires an SSH tunnel or TLS-terminating proxy.
pub fn resolve_bind_addr(
    cli_bind: Option<&str>,
    allow_remote_bind: bool,
) -> Result<SocketAddr, ServerError> {
    let addr = resolve_shared_bind_addr(cli_bind, allow_remote_bind).map_err(|err| match err {
        BindAddrError::Invalid { raw } => ServerError::InvalidBindAddress { raw },
        BindAddrError::RemoteDisallowed { addr } => ServerError::RemoteBindDisallowed { addr },
    })?;

    if !addr.ip().is_loopback() {
        tracing::warn!(
            %addr,
            "binding plaintext ws:// on non-loopback address; an SSH tunnel or TLS-terminating proxy is required"
        );
    }

    Ok(addr)
}

/// Starts the WebSocket JSON-RPC server in the current Tokio runtime.
pub async fn start_server(config: ServeConfig) -> Result<ServeHandle, ServerError> {
    start_with_github(
        config,
        WS_PING_INTERVAL,
        WS_READ_TIMEOUT,
        Some(crate::session::github::ReaderConfig::default()),
        HeadSource::NATIVE,
        head_watcher::HeadIntervals::default(),
        heartbeat::SystemClock,
    )
    .await
}

fn container_paths() -> Result<Option<BTreeMap<String, String>>, ServerError> {
    if std::env::var("ZAINO_CONTAINER").as_deref() != Ok("1") {
        return Ok(None);
    }
    let raw = std::env::var_os("ZAINO_HOST_PATHS").unwrap_or_default();
    let raw = raw.to_str().ok_or(ServerError::InvalidHostPaths)?;
    let mut paths = BTreeMap::new();
    if !raw.is_empty() {
        for pair in raw.split(',') {
            let (container, host) = pair.split_once('=').ok_or(ServerError::InvalidHostPaths)?;
            // Docker Desktop can map a Linux directory to a Windows drive.
            let windows_drive = matches!(host.as_bytes(),
                [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic());
            if !container.starts_with('/')
                || !(host.starts_with('/') || windows_drive)
                || paths
                    .insert(container.to_owned(), host.to_owned())
                    .is_some()
            {
                return Err(ServerError::InvalidHostPaths);
            }
        }
    }
    Ok(Some(paths))
}

#[cfg(feature = "test-support")]
pub(crate) async fn start_server_with_read_timeout(
    config: ServeConfig,
    read_timeout: Duration,
) -> Result<ServeHandle, ServerError> {
    start_with_github(
        config,
        read_timeout / 2,
        read_timeout,
        Some(crate::session::github::ReaderConfig::default()),
        HeadSource::NATIVE,
        head_watcher::HeadIntervals::default(),
        heartbeat::SystemClock,
    )
    .await
}

/// Starts a server with Unix seconds controlled by the test.
#[cfg(feature = "test-support")]
pub async fn start_server_with_clock(
    config: ServeConfig,
    clock: tokio::sync::watch::Receiver<i64>,
) -> Result<ServeHandle, ServerError> {
    start_with_github(
        config,
        WS_PING_INTERVAL,
        WS_READ_TIMEOUT,
        None,
        HeadSource::NATIVE,
        head_watcher::HeadIntervals::default(),
        clock,
    )
    .await
}

/// Starts a server with shortened `HEAD` and folder watch intervals for integration tests.
#[cfg(feature = "test-support")]
pub async fn start_server_with_head_intervals(
    config: ServeConfig,
    head_interval: Duration,
    folder_interval: Duration,
) -> Result<ServeHandle, ServerError> {
    start_with_github(
        config,
        WS_PING_INTERVAL,
        WS_READ_TIMEOUT,
        None,
        HeadSource::NATIVE,
        head_watcher::HeadIntervals {
            head: head_interval,
            folder: folder_interval,
        },
        heartbeat::SystemClock,
    )
    .await
}

/// Runs Session tests with a private gh search path and a loopback API.
#[cfg(feature = "test-support")]
pub async fn start_server_for_github_test(
    config: ServeConfig,
    bin: PathBuf,
    api: Option<SocketAddr>,
) -> Result<ServeHandle, ServerError> {
    start_server_for_github_test_with_timers(config, bin, api, None, None).await
}

/// Runs Session tests with a private gh search path, loopback API, and timer overrides.
#[cfg(feature = "test-support")]
pub async fn start_server_for_github_test_with_timers(
    config: ServeConfig,
    bin: PathBuf,
    api: Option<SocketAddr>,
    merge_ms: Option<u64>,
    timer_ms: Option<u64>,
) -> Result<ServeHandle, ServerError> {
    let reader = api.map(|addr| crate::session::github::ReaderConfig {
        api: Some(addr),
        bin: Some(bin),
        merge_ms,
        timer_ms,
    });
    start_with_github(
        config,
        WS_PING_INTERVAL,
        WS_READ_TIMEOUT,
        reader,
        HeadSource::NATIVE,
        head_watcher::HeadIntervals::default(),
        heartbeat::SystemClock,
    )
    .await
}

#[tokio::test]
async fn transient_token_lock_and_failed_mcp_task_still_allow_restart() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let paths = DaemonPaths::resolve(&crate::PathOverrides {
        home_dir: Some(dir.path().to_owned()),
        store_dir: Some(dir.path().join(".zaino")),
        config_dir: Some(dir.path().join("config")),
        data_dir: Some(dir.path().join("data")),
        ..crate::PathOverrides::default()
    })?;
    zaino_config::init_store(paths.store_root())?;
    let start = || {
        start_server(ServeConfig {
            paths: paths.clone(),
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            env_role: None,
            shutdown: CancellationToken::new(),
        })
    };
    let lock = crate::lock_file::open_lock_file(&paths.data_dir().join("auth-token.lock"))?;
    lock.try_lock()?;
    let release = async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(lock);
    };
    let (server, ()) = tokio::join!(start(), release);
    let server = server?;
    server.agent_task.abort();
    server.shutdown.cancel();
    assert!(matches!(server.wait().await,Err(ServerError::Task(err)) if err.is_cancelled()));
    assert!(!paths.auth_token_path().exists());
    start().await?.shutdown().await;
    Ok(())
}

/// The test and the server share one thread, so the connection cannot read the
/// channel while the test fills it.
#[cfg(test)]
#[tokio::test]
async fn a_slow_client_is_told_to_read_the_lists_again() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let paths = test_paths(dir.path())?;
    let server = start_server(ServeConfig {
        paths,
        bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        env_role: None,
        shutdown: CancellationToken::new(),
    })
    .await?;
    let mut socket = test_client(&server).await?;

    for _ in 0..10_000 {
        drop(
            server
                .notifications
                .send(zaino_protocol::JsonRpcNotification::new(
                    "test.noise",
                    serde_json::json!({}),
                )),
        );
    }
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(message) = socket.next().await {
            if message?.to_text()?.contains(NOTIFY_LISTS_CHANGED) {
                return anyhow::Ok(());
            }
        }
        anyhow::bail!("closed")
    })
    .await??;
    server.shutdown().await;
    Ok(())
}

/// Runs `zaino-daemon serve` synchronously until a shutdown signal or lifecycle RPC.
pub fn run_serve(paths: DaemonPaths, bind_addr: SocketAddr) -> Result<(), ServerError> {
    let started = Instant::now();
    crate::arena::limit();
    // The Daemon waits on I/O. Blocking work runs on Tokio's blocking pool, which
    // grows on demand, so the worker count does not follow the processor count.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(ServerError::Runtime)?;

    runtime.block_on(async move {
        let shutdown = CancellationToken::new();
        let env_role = read_env_role()?;
        let handle = start_server(ServeConfig {
            paths,
            bind_addr,
            env_role,
            shutdown: shutdown.clone(),
        })
        .await?;

        tracing::debug!(
            ready_ms = started.elapsed().as_secs_f64() * 1000.0,
            "zaino-daemon startup finished"
        );
        tracing::info!(addr = %handle.local_addr, "zaino-daemon WebSocket server listening");

        #[cfg(unix)]
        watch_parent_pipe(shutdown.clone());

        let signal_task = tokio::spawn(signals::shutdown_signal(shutdown.clone()));
        shutdown.cancelled().await;
        let result = handle.wait().await;
        signal_task.abort();
        drop(signal_task.await);
        result
    })
}

/// Stops the Daemon when the Client closes the pipe it passed as standard input.
///
/// The Windows Client relies on a kill-on-close Job Object instead, so this only runs on
/// Unix when the Client set [`zaino_protocol::ENV_PARENT_WATCH`] while auto-starting the
/// Daemon. A clean Client shutdown sends `daemon.shutdown`; a crash closes the pipe, which
/// also reaches EOF here.
#[cfg(unix)]
fn watch_parent_pipe(shutdown: CancellationToken) {
    if std::env::var_os(zaino_protocol::ENV_PARENT_WATCH).is_none() {
        return;
    }
    std::thread::spawn(move || {
        use std::io::Read as _;

        let mut stdin = std::io::stdin().lock();
        let mut buffer = [0_u8; 64];
        loop {
            match stdin.read(&mut buffer) {
                Ok(0) => break,
                Ok(_) => {}
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                Err(err) => {
                    tracing::debug!(%err, "parent watch pipe read failed");
                    break;
                }
            }
        }
        tracing::info!("Client closed the parent watch pipe; stopping zaino-daemon");
        shutdown.cancel();
    });
}

/// WebSocket settings shared by the Daemon server and the Bridge.
pub(crate) fn ws_config() -> WebSocketConfig {
    let limits = receiver_limits();
    WebSocketConfig::default()
        .max_message_size(Some(limits.max_message_size))
        .max_frame_size(Some(limits.max_frame_size))
}

#[cfg(test)]
#[tokio::test]
async fn the_head_timer_follows_a_branch_switch_only_for_a_connected_client() -> anyhow::Result<()>
{
    let dir = tempfile::tempdir()?;
    let paths = test_paths(dir.path())?;
    let registry = paths.data_dir().join("workspaces.json");
    let repo = dir.path().join("repo");
    let git = |args: &[&str]| -> anyhow::Result<()> {
        let status = crate::arena::child("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .status()?;
        anyhow::ensure!(status.success(), "git {args:?} failed");
        Ok(())
    };
    let switch = |branch: &str| git(&["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")]);
    std::fs::create_dir(&repo)?;
    git(&["init", "--quiet"])?;
    switch("first")?;

    let config = ServeConfig {
        paths,
        bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        env_role: None,
        shutdown: CancellationToken::new(),
    };
    let server = start_with_github(
        config,
        WS_PING_INTERVAL,
        WS_READ_TIMEOUT,
        None,
        HeadSource::Timer,
        head_watcher::HeadIntervals::default(),
        heartbeat::SystemClock,
    )
    .await?;
    let mut client = test_client(&server).await?;
    let add = serde_json::json!({"jsonrpc":"2.0", "id":2, "method":"workspace.add",
        "params":{"path":repo}});
    client.send(Message::Text(add.to_string().into())).await?;
    while !client
        .next()
        .await
        .ok_or_else(|| anyhow::anyhow!("closed"))??
        .to_text()?
        .contains("\"id\":2")
    {}

    switch("second")?;
    wait_for_branch(&registry, "second", Duration::from_secs(4)).await?;

    client.close(None).await?;
    while client.next().await.is_some() {}
    tokio::time::sleep(Duration::from_millis(200)).await;
    switch("third")?;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(recorded_branch(&registry)?, "second", "no Client, no timer");

    let _client = test_client(&server).await?;
    wait_for_branch(&registry, "third", Duration::from_secs(1)).await?;
    server.shutdown().await;
    Ok(())
}

#[cfg(test)]
fn recorded_branch(registry: &std::path::Path) -> anyhow::Result<String> {
    let value: serde_json::Value = serde_json::from_slice(&std::fs::read(registry)?)?;
    value["by_id"]
        .as_object()
        .and_then(|all| all.values().next())
        .and_then(|workspace| workspace["branch"].as_str())
        .map(str::to_owned)
        .ok_or_else(|| anyhow::anyhow!("no branch in {value}"))
}

#[cfg(test)]
async fn wait_for_branch(
    registry: &std::path::Path,
    branch: &str,
    limit: Duration,
) -> anyhow::Result<()> {
    tokio::time::timeout(limit, async {
        while recorded_branch(registry)? != branch {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        anyhow::Ok(())
    })
    .await
    .map_err(|_| anyhow::anyhow!("branch {branch} did not appear"))?
}

#[cfg(test)]
fn test_paths(dir: &std::path::Path) -> anyhow::Result<DaemonPaths> {
    let paths = DaemonPaths::resolve(&crate::PathOverrides {
        home_dir: Some(dir.to_owned()),
        store_dir: Some(dir.join(".zaino")),
        config_dir: Some(dir.join("config")),
        data_dir: Some(dir.join("data")),
        ..crate::PathOverrides::default()
    })?;
    zaino_config::init_store(paths.store_root())?;
    Ok(paths)
}

/// An initialized Client that asks for `lists.changed`.
#[cfg(test)]
async fn test_client(
    server: &ServeHandle,
) -> anyhow::Result<tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>>
{
    use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;

    let token = std::fs::read_to_string(&server.token_path)?;
    let mut request = format!("ws://{}", server.local_addr).into_client_request()?;
    let key = request.headers()["sec-websocket-key"].as_bytes().to_vec();
    let credential = zaino_protocol::DaemonAuth::new(token.trim()).upgrade_token(&key);
    request
        .headers_mut()
        .insert("authorization", format!("Bearer {credential}").parse()?);
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await?;
    let initialize = serde_json::json!({"jsonrpc":"2.0", "id":1, "method":"initialize",
        "params":{"protocol_version":zaino_protocol::PROTOCOL_VERSION, "nonce":([42_u8; 32]),
            "client_name":"test", "client_version":"0.1.0",
            "capabilities":{"list_notifications":true}}});
    socket
        .send(Message::Text(initialize.to_string().into()))
        .await?;
    socket
        .next()
        .await
        .ok_or_else(|| anyhow::anyhow!("closed"))??;
    Ok(socket)
}

#[cfg(test)]
#[tokio::test]
async fn send_response_refuses_oversized_frame_with_method_and_size() -> anyhow::Result<()> {
    struct Capture(Vec<Frame>);
    impl connection::FrameWriter for Capture {
        fn write_frame(&mut self, frame: Frame) -> impl Future<Output = bool> {
            self.0.push(frame);
            std::future::ready(true)
        }
    }

    let mut sink = Capture(Vec::new());
    let huge = "A".repeat(MAX_FRAME_SIZE_BYTES + 100);
    let resp = JsonRpcResponse::ok(RequestId::Number(7), serde_json::json!({ "blob": huge }));
    let expected_size = serde_json::to_string(&resp)?.len();

    assert!(send_response(&mut sink, Some("session.list"), &resp).await);
    assert_eq!(sink.0.len(), 1);
    let text = sink.0[0].as_str();
    assert!(text.len() <= MAX_FRAME_SIZE_BYTES);
    let parsed: serde_json::Value = serde_json::from_str(text)?;
    let message = parsed["error"]["message"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("missing error message: {parsed}"))?;
    assert!(message.contains("session.list"), "{message}");
    assert!(message.contains(&expected_size.to_string()), "{message}");
    Ok(())
}
pub(crate) mod relay;
