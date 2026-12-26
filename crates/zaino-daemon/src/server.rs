//! WebSocket JSON-RPC 2.0 server (`zaino-daemon serve`).

mod auth;
mod handlers;
mod handshake;
mod head_watcher;
mod orchestration;
mod order;
mod signals;
mod watcher;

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
    )
    .await
}

async fn start_with_github(
    config: ServeConfig,
    ping_interval: Duration,
    read_timeout: Duration,
    reader: Option<crate::session::github::ReaderConfig>,
    heads: HeadSource,
    head_intervals: head_watcher::HeadIntervals,
) -> Result<ServeHandle, ServerError> {
    let started = Instant::now();
    let container_paths = container_paths()?.map(Arc::new);
    let listener = TcpListener::bind(config.bind_addr)
        .await
        .map_err(|source| ServerError::Bind {
            addr: config.bind_addr,
            source,
        })?;
    let local_addr = listener.local_addr().map_err(|source| ServerError::Bind {
        addr: config.bind_addr,
        source,
    })?;

    let addr = SocketAddr::from(([127, 0, 0, 1], 0));
    let mcp = TcpListener::bind(addr)
        .await
        .map_err(|source| ServerError::Bind { addr, source })?;
    let endpoint = mcp
        .local_addr()
        .map_err(|source| ServerError::Bind { addr, source })?;
    let bind_done = started.elapsed();
    let (auth, token_lock) = publish_token(&config.paths).await?;
    let token_done = started.elapsed();
    let token_path = config.paths.auth_token_path();
    let cleanup_path = token_path.clone();

    let notif_tx = Notifier::default();
    #[cfg(test)]
    let agent_notifications = notif_tx.clone();
    let harnesses = Arc::new(HarnessRegistry::with_builtins());
    let workspaces = Arc::new(
        WorkspaceManager::load_or_new(config.paths.data_dir())
            .map_err(|err| ServerError::StateLoad(err.to_string()))?,
    );
    let workspaces_done = started.elapsed();
    let usage = Arc::new(crate::usage::UsageManager::new(
        config.paths.clone(),
        notif_tx.clone(),
    ));
    let sessions = Arc::new(
        SessionManager::new(
            endpoint,
            config.paths.clone(),
            config.env_role.clone(),
            notif_tx.clone(),
            Arc::clone(&harnesses),
            Arc::clone(&workspaces),
            Arc::clone(&usage),
        )
        .map_err(|err| ServerError::StateLoad(err.to_string()))?,
    );
    let sessions_new_done = started.elapsed();
    let run_shutdown = config.shutdown.clone();
    let load_started = Instant::now();
    // Listeners and tasks start before the load ends. Session requests wait on the
    // load gate; initialize and unrelated reads can answer at once.
    let session_load = {
        let sessions = Arc::clone(&sessions);
        tokio::spawn(async move { sessions.load_persisted().await })
    };
    let workspace_jobs = Arc::new(handlers::workspace::WorkspaceJobs::default());
    let mut usage_tasks = usage.start_pollers(&run_shutdown);
    let state = ServerState {
        completions: handlers::completion::Completions::default(),
        orchestration: Arc::default(),
        container_paths,
        workspace_jobs: Arc::clone(&workspace_jobs),
        auth,
        paths: config.paths.clone(),
        env_role: config.env_role.clone(),
        notifications: notif_tx.clone(),
        shutdown: run_shutdown.clone(),
        rtk_probes: Arc::default(),
        mutation_lock: Arc::new(tokio::sync::Mutex::new(())),
        workspaces,
        sessions: Arc::clone(&sessions),
        usage,
    };

    let head_task = head_watcher::spawn(
        Arc::clone(&state.workspaces),
        config.paths.programs().clone(),
        notif_tx.clone(),
        run_shutdown.clone(),
        heads,
        head_intervals,
    );
    let watcher_task = spawn_watcher(config.paths, notif_tx, run_shutdown.clone()).await;
    let shutdown = run_shutdown.clone();
    let conn_semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_CONNECTIONS));

    let agent_server = tokio::spawn(orchestration::serve(mcp, endpoint, state.clone()));
    #[cfg(test)]
    let agent_task = agent_server.abort_handle();
    let task = tokio::spawn(async move {
        let github = reader.map(|config| {
            let sessions = Arc::clone(&sessions);
            let stop = shutdown.clone();
            tokio::spawn(async move { sessions.read_tickets(config, stop).await })
        });
        let delivery = tokio::spawn(sessions.clone().forward_results());
        let mut conn_tasks = tokio::task::JoinSet::new();
        loop {
            while let Some(res) = conn_tasks.try_join_next() {
                if let Err(err) = res {
                    tracing::debug!(?err, "connection task ended with join error");
                }
            }

            let permit = tokio::select! {
                () = shutdown.cancelled() => break,
                permit = conn_semaphore.clone().acquire_owned() => match permit {
                    Ok(p) => p,
                    Err(_) => break,
                }
            };

            let Some((stream, _peer)) = accept_with_retry(&listener, &shutdown).await else {
                drop(permit);
                break;
            };
            let conn_state = ServerState {
                completions: state.completions.connection(),
                ..state.clone()
            };
            let conn_shutdown = shutdown.child_token();
            conn_tasks.spawn(async move {
                let _permit = permit;
                handle_connection(
                    stream,
                    local_addr,
                    conn_state,
                    conn_shutdown,
                    ping_interval,
                    read_timeout,
                )
                .await;
            });
        }

        // Wait for connection tasks, active ACP sessions, and watcher to finish cleanly.
        while conn_tasks.join_next().await.is_some() {}
        workspace_jobs.shutdown().await;
        let agent_result = agent_server
            .await
            .inspect_err(|err| tracing::error!(task = %err.id(), "MCP server task failed"));
        delivery.abort();
        drop(delivery.await);
        if let Some(worker) = github {
            worker.await.map_err(ServerError::Task)?;
        }
        sessions.shutdown_all().await;
        while usage_tasks.join_next().await.is_some() {}
        if let Err(err) = head_task.await {
            tracing::debug!(?err, "Git HEAD watcher ended with join error");
        }
        if let Err(err) = watcher_task.await {
            tracing::debug!(?err, "watcher task ended with join error");
        }
        tokio::task::spawn_blocking(move || {
            let result = match std::fs::remove_file(&cleanup_path) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(source) => Err(ServerError::RemoveToken {
                    path: cleanup_path,
                    source,
                }),
            };
            drop(token_lock);
            result
        })
        .await
        .map_err(ServerError::Task)??;
        agent_result.map_err(ServerError::Task)
    });
    let tasks_done = started.elapsed();
    let load_result = match session_load.await {
        Ok(result) => result,
        Err(error) => Err(std::io::Error::other(error)),
    };
    if let Err(error) = load_result {
        run_shutdown.cancel();
        drop(task.await);
        return Err(ServerError::StateLoad(error.to_string()));
    }
    let load_done = Instant::now();
    let millis = |duration: Duration| duration.as_secs_f64() * 1000.0;
    tracing::debug!(
        bind_ms = millis(bind_done),
        token_ms = millis(token_done.saturating_sub(bind_done)),
        workspaces_ms = millis(workspaces_done.saturating_sub(token_done)),
        sessions_init_ms = millis(sessions_new_done.saturating_sub(workspaces_done)),
        tasks_ms = millis(tasks_done.saturating_sub(sessions_new_done)),
        session_load_ms = millis(load_done.saturating_duration_since(load_started)),
        total_ms = millis(load_done.saturating_duration_since(started)),
        "Daemon start phases"
    );

    Ok(ServeHandle {
        local_addr,
        token_path,
        shutdown: config.shutdown,
        #[cfg(feature = "test-support")]
        harnesses,
        #[cfg(test)]
        agent_task,
        #[cfg(test)]
        notifications: agent_notifications,
        task,
    })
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

async fn handle_connection(
    stream: TcpStream,
    local_addr: SocketAddr,
    state: ServerState,
    shutdown: CancellationToken,
    ping_interval: Duration,
    read_timeout: Duration,
) {
    let ws_config = ws_config();

    let expected_port = local_addr.port();
    // Docker forwards the published loopback port without rewriting HTTP Host.
    let expected_host =
        if state.container_paths.is_some() && local_addr.ip() == std::net::Ipv4Addr::UNSPECIFIED {
            std::net::Ipv4Addr::LOCALHOST.into()
        } else {
            local_addr.ip()
        };

    let handshake_fut = accept_hdr_async_with_config(
        stream,
        |req: &Request, res: Response| -> Result<Response, ErrorResponse> {
            validate_upgrade_request(req, expected_port, expected_host, &state.auth)?;
            Ok(res)
        },
        Some(ws_config),
    );

    let ws_stream = tokio::select! {
        () = shutdown.cancelled() => return,
        res = tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake_fut) => match res {
            Ok(Ok(ws)) => ws,
            Ok(Err(err)) => {
                tracing::debug!(?err, "rejected WebSocket upgrade");
                return;
            }
            Err(_elapsed) => {
                tracing::debug!("WebSocket upgrade timed out");
                return;
            }
        }
    };

    let (mut ws_tx, mut ws_rx) = ws_stream.split();
    let mut notif_rx = state.notifications.subscribe();
    let _usage_demand = state.usage.demand();
    let _connected = state.notifications.connected_client();
    let visibility = state.sessions.client_visibility().await;
    let mut requests = Requests::new(&state, visibility, shutdown.child_token());
    let mut held = VecDeque::new();
    let read_deadline = tokio::time::sleep(read_timeout);
    tokio::pin!(read_deadline);
    // A healthy Client can stay connected without sending RPC requests.
    let mut heartbeat = tokio::time::interval_at(Instant::now() + ping_interval, ping_interval);

    loop {
        tokio::select! {
            () = shutdown.cancelled() => break,
            () = &mut read_deadline => break,
            _ = heartbeat.tick() => {
                if !send_message(&mut ws_tx, Message::Ping(Vec::new().into())).await {
                    break;
                }
            }
            maybe_msg = ws_rx.next() => {
                let Some(msg_res) = maybe_msg else { break };
                let msg = match msg_res {
                    Ok(m) => m,
                    Err(err) => {
                        tracing::debug!(?err, "WebSocket read error");
                        break;
                    }
                };
                read_deadline.as_mut().reset(Instant::now() + read_timeout);

                match msg {
                    Message::Text(text) => match requests.receive(text.as_ref()).await {
                        Received::Started => {}
                        Received::Answer(method, resp) => {
                            if !send_response(&mut ws_tx, method.as_deref(), &resp).await {
                                break;
                            }
                        }
                        Received::Overload => {
                            tracing::debug!("WebSocket request queue full");
                            break;
                        }
                    },
                    Message::Binary(_) => {
                        let resp = JsonRpcResponse::err(
                            None,
                            JsonRpcError::invalid_request("binary WebSocket frames are not supported"),
                        );
                        if !send_response(&mut ws_tx, None, &resp).await {
                            break;
                        }
                    }
                    Message::Ping(payload) => {
                        if !send_message(&mut ws_tx, Message::Pong(payload)).await {
                            break;
                        }
                    }
                    Message::Pong(_) | Message::Frame(_) => {}
                    Message::Close(_) => break,
                }
            }
            Some(finished) = requests.tasks.join_next_with_id(), if !requests.tasks.is_empty() => {
                let Some((method, resp, stop)) = requests.finish(finished) else { break };
                if let Some(resp) = resp {
                    let sent = send_response(&mut ws_tx, method.as_deref(), &resp).await;
                    // Flush the acknowledgment before cancellation closes this socket.
                    if stop {
                        state.shutdown.cancel();
                    }
                    if !sent {
                        break;
                    }
                }
                if !requests.holds_notifications()
                    && !send_notifications(&mut ws_tx, &mut held, requests.client.as_ref()).await
                {
                    break;
                }
            }
            notif_res = notif_rx.recv() => {
                match notif_res {
                    Ok(notif) if requests.client.is_some() => {
                        held.push_back(notif);
                        if (held.len() >= MAX_HELD_NOTIFICATIONS
                            || !requests.holds_notifications())
                            && !send_notifications(&mut ws_tx, &mut held, requests.client.as_ref()).await
                        {
                            break;
                        }
                    }
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(skipped, "notification receiver lagged");
                        // The missed ones can have announced a list change.
                        held.push_back(Outgoing::lists_changed());
                        if !requests.holds_notifications()
                            && !send_notifications(&mut ws_tx, &mut held, requests.client.as_ref()).await
                        {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
    requests.connection.cancel();
    close_socket(&mut ws_tx).await;
    // Keep the mutation guard until each worker has finished cleanup.
    while requests.tasks.join_next().await.is_some() {}
}

/// Returns `false` when the socket is gone.
async fn send_notifications<S: Sink<Message> + Unpin>(
    socket: &mut S,
    held: &mut VecDeque<Outgoing>,
    client: Option<&zaino_protocol::ClientCapabilities>,
) -> bool {
    let adapt = client
        .is_some_and(|c| !c.session_progress)
        .then_some(handlers::session::adapt_legacy_event as fn(&mut serde_json::Value));
    let lists = client.is_some_and(|c| c.list_notifications);
    while let Some(notif) = held.pop_front() {
        if lists || notif.method != NOTIFY_LISTS_CHANGED {
            match notif.frame(adapt) {
                Ok(frame) => {
                    if !send_frame(socket, frame).await {
                        return false;
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        method = %err.method,
                        size = err.bytes,
                        limit = err.limit,
                        "dropped oversized notification"
                    );
                }
            }
        }
    }
    true
}

type Outcome = Option<(JsonRpcResponse, bool)>;

enum Received {
    Started,
    Answer(Option<String>, Box<JsonRpcResponse>),
    Overload,
}

struct OpenRequest {
    number: u64,
    bytes: usize,
    id: Option<RequestId>,
    method: String,
    cancel: CancellationToken,
    /// Cancelled when the request can emit notifications of its own.
    emitting: CancellationToken,
}

/// The open requests of one connection. They run at the same time, in the [`Order`]
/// of the things they change.
struct Requests {
    state: ServerState,
    visibility: crate::session::ticket_cache::Visibility,
    client: Option<zaino_protocol::ClientCapabilities>,
    /// Cancelled when the connection ends.
    connection: CancellationToken,
    tasks: JoinSet<Outcome>,
    open: HashMap<Id, OpenRequest>,
    next_number: u64,
    order: Order,
    completion: Option<CancellationToken>,
}

impl Requests {
    fn new(
        state: &ServerState,
        visibility: crate::session::ticket_cache::Visibility,
        connection: CancellationToken,
    ) -> Self {
        Self {
            state: state.clone(),
            visibility,
            client: None,
            connection,
            tasks: JoinSet::new(),
            open: HashMap::new(),
            next_number: 0,
            order: Order::default(),
            completion: None,
        }
    }

    /// The response of a request goes out before the notifications it causes.
    fn holds_notifications(&self) -> bool {
        self.open.values().any(|open| open.emitting.is_cancelled())
    }

    async fn receive(&mut self, raw: &str) -> Received {
        let request = match parse_request(raw) {
            Ok(request) => request,
            Err(resp) => return Received::Answer(None, resp),
        };
        let method = Method::parse(&request.method);
        if request.id.is_none() {
            self.notification(method, request);
            return Received::Started;
        }
        let cancel = self.connection.child_token();
        // Later requests need the capabilities, so `initialize` runs in place.
        if method == Some(Method::Initialize) {
            let name = request.method.clone();
            let outcome = dispatch_request(
                &self.state,
                &self.visibility,
                &mut self.client,
                request,
                method,
                cancel,
                &CancellationToken::new(),
            )
            .await;
            return outcome.map_or(Received::Started, |(resp, _)| {
                Received::Answer(Some(name), Box::new(resp))
            });
        }
        // The oldest open request does not count against the byte limit.
        let queued = self.open.values().map(|open| open.bytes).sum::<usize>()
            - self
                .open
                .values()
                .min_by_key(|open| open.number)
                .map_or(0, |oldest| oldest.bytes);
        if self.open.len() >= MAX_OPEN_REQUESTS
            || (!self.open.is_empty() && queued + raw.len() > MAX_FRAME_SIZE_BYTES)
        {
            return Received::Overload;
        }
        // A new completion replaces the one before it.
        if method == Some(Method::CompletePaths)
            && let Some(previous) = self.completion.replace(cancel.clone())
        {
            previous.cancel();
        }
        let turn = self.order.enter(method, request.params.as_ref());
        let id = request.id.clone();
        let name = request.method.clone();
        let (state, visibility) = (self.state.clone(), self.visibility.clone());
        let mut client = self.client.clone();
        let (connection, token) = (self.connection.clone(), cancel.clone());
        let emitting = CancellationToken::new();
        let started = emitting.clone();
        let task = self.tasks.spawn(async move {
            tokio::select! {
                biased;
                // A request that has not started does not start after a disconnect.
                () = connection.cancelled() => return None,
                () = token.cancelled() => {}
                () = turn.wait() => {}
            }
            // A cancelled request that has not started does not start.
            if token.is_cancelled() {
                // Later changes of the same thing still wait for the earlier ones.
                if turn.holds_order {
                    tokio::select! {
                        biased;
                        () = connection.cancelled() => return None,
                        () = turn.wait() => {}
                    }
                }
                let error = JsonRpcError::domain_error("request cancelled");
                return Some((JsonRpcResponse::err(request.id, error), false));
            }
            // A start emits only when it publishes the Session, which can be much later.
            if method != Some(Method::SessionCreate) {
                started.cancel();
            }
            dispatch_request(
                &state,
                &visibility,
                &mut client,
                request,
                method,
                token,
                &started,
            )
            .await
        });
        self.open.insert(
            task.id(),
            OpenRequest {
                number: self.next_number,
                bytes: raw.len(),
                id,
                method: name,
                cancel,
                emitting,
            },
        );
        self.next_number += 1;
        Received::Started
    }

    fn notification(&self, method: Option<Method>, request: JsonRpcRequest) {
        if self.client.is_none() || method != Some(Method::RequestCancel) {
            return;
        }
        let Some(Ok(params)) = request
            .params
            .map(serde_json::from_value::<zaino_protocol::CancelRequestParams>)
        else {
            return;
        };
        for open in self.open.values() {
            if open.id.as_ref() == Some(&params.id) {
                open.cancel.cancel();
            }
        }
    }

    /// Returns `None` when the request task failed.
    fn finish(
        &mut self,
        finished: Result<(Id, Outcome), tokio::task::JoinError>,
    ) -> Option<(Option<String>, Option<JsonRpcResponse>, bool)> {
        match finished {
            Ok((id, outcome)) => {
                let method = self.open.remove(&id).map(|open| open.method);
                Some(match outcome {
                    Some((resp, stop)) => (method, Some(resp), stop),
                    None => (method, None, false),
                })
            }
            Err(err) => {
                tracing::error!(%err, "WebSocket request task failed");
                None
            }
        }
    }
}

/// Converts a size-checked protocol frame into a WebSocket text message.
///
/// This is the only place in `zaino-daemon` that constructs [`Message::Text`].
fn into_message(frame: Frame) -> Message {
    Message::Text(frame.into_string().into())
}

async fn send_response<S: Sink<Message> + Unpin>(
    socket: &mut S,
    method: Option<&str>,
    resp: &JsonRpcResponse,
) -> bool {
    let name = method.unwrap_or("response");
    let frame = match Frame::encode(resp, name) {
        Ok(frame) => frame,
        Err(err) => {
            tracing::warn!(
                method = name,
                size = err.bytes,
                limit = err.limit,
                "refused oversized JSON-RPC response"
            );
            let error = JsonRpcError::domain_error(format!(
                "response for {} exceeds maximum frame size ({} > {} bytes)",
                err.method, err.bytes, err.limit
            ));
            let fallback = JsonRpcResponse::err(resp.id.clone(), error);
            let Ok(frame) = Frame::encode(&fallback, &err.method) else {
                return true;
            };
            frame
        }
    };
    send_frame(socket, frame).await
}

async fn send_message<S: Sink<Message> + Unpin>(socket: &mut S, message: Message) -> bool {
    tokio::time::timeout(WRITE_TIMEOUT, socket.send(message))
        .await
        .is_ok_and(|result| result.is_ok())
}

async fn send_frame<S: Sink<Message> + Unpin>(socket: &mut S, frame: Frame) -> bool {
    send_message(socket, into_message(frame)).await
}

async fn close_socket<S: Sink<Message> + Unpin>(socket: &mut S) {
    // Closing the sink also flushes any Close response queued by the reader.
    drop(tokio::time::timeout(WRITE_TIMEOUT, socket.close()).await);
}

fn parse_request(raw: &str) -> Result<JsonRpcRequest, Box<JsonRpcResponse>> {
    let refuse = |id, error| Err(Box::new(JsonRpcResponse::err(id, error)));
    if raw.len() > MAX_FRAME_SIZE_BYTES {
        return refuse(
            None,
            JsonRpcError::invalid_request("request exceeds maximum frame size"),
        );
    }

    let value: serde_json::Value = match serde_json::from_str(raw) {
        Ok(val) => val,
        Err(err) => {
            return refuse(
                None,
                JsonRpcError::parse_error(format!("invalid JSON: {err}")),
            );
        }
    };

    let Some(obj) = value.as_object() else {
        return refuse(
            None,
            JsonRpcError::invalid_request("JSON-RPC request must be a JSON object"),
        );
    };

    if matches!(obj.get("id"), Some(serde_json::Value::Null)) {
        return refuse(
            None,
            JsonRpcError::invalid_request("request `id` must not be null"),
        );
    }

    let fallback_id = obj
        .get("id")
        .and_then(|v| serde_json::from_value::<RequestId>(v.clone()).ok());

    serde_json::from_value(value).or_else(|err| {
        refuse(
            fallback_id,
            JsonRpcError::invalid_request(format!("invalid JSON-RPC 2.0 request: {err}")),
        )
    })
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
        let status = std::process::Command::new("git")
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
    struct Capture(Vec<Message>);
    impl Sink<Message> for Capture {
        type Error = std::convert::Infallible;
        fn poll_ready(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn start_send(
            mut self: std::pin::Pin<&mut Self>,
            item: Message,
        ) -> Result<(), Self::Error> {
            self.0.push(item);
            Ok(())
        }
        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn poll_close(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    let mut sink = Capture(Vec::new());
    let huge = "A".repeat(MAX_FRAME_SIZE_BYTES + 100);
    let resp = JsonRpcResponse::ok(RequestId::Number(7), serde_json::json!({ "blob": huge }));
    let expected_size = serde_json::to_string(&resp)?.len();

    assert!(send_response(&mut sink, Some("session.list"), &resp).await);
    assert_eq!(sink.0.len(), 1);
    let text = sink.0[0].to_text()?;
    assert!(text.len() <= MAX_FRAME_SIZE_BYTES);
    let parsed: serde_json::Value = serde_json::from_str(text)?;
    let message = parsed["error"]["message"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("missing error message: {parsed}"))?;
    assert!(message.contains("session.list"), "{message}");
    assert!(message.contains(&expected_size.to_string()), "{message}");
    Ok(())
}
