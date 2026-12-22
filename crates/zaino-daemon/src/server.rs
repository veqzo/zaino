//! WebSocket JSON-RPC 2.0 server (`zaino-daemon serve`).

mod auth;
mod handlers;
mod handshake;
mod orchestration;
mod watcher;

use std::collections::{BTreeMap, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{Sink, SinkExt, StreamExt};
use thiserror::Error;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, broadcast};
use tokio::time::Instant;
use tokio_tungstenite::accept_hdr_async_with_config;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_util::sync::CancellationToken;
use zaino_protocol::{
    BindAddrError, JsonRpcError, JsonRpcNotification, JsonRpcRequest, JsonRpcResponse,
    MAX_FRAME_SIZE_BYTES, RequestId, resolve_bind_addr as resolve_shared_bind_addr,
};

use crate::identity::{MachineIdentityError, read_env_role};
use crate::paths::DaemonPaths;
use crate::session::SessionManager;
use crate::session::adapter::HarnessRegistry;
use crate::workspace::WorkspaceManager;

use auth::publish_token;
use handlers::{ServerState, dispatch_request};
use handshake::validate_upgrade_request;
use watcher::spawn_watcher;

const NOTIFICATION_CHANNEL_CAPACITY: usize = 128;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const READ_TIMEOUT: Duration = Duration::from_mins(2);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CONCURRENT_CONNECTIONS: usize = 32;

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
    start_server_with_read_timeout(config, READ_TIMEOUT).await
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

pub(crate) async fn start_server_with_read_timeout(
    config: ServeConfig,
    read_timeout: Duration,
) -> Result<ServeHandle, ServerError> {
    start_with_github(
        config,
        read_timeout,
        Some(crate::session::github::ReaderConfig::default()),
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
    let reader = api.map(|addr| crate::session::github::ReaderConfig {
        api: Some(addr),
        bin: Some(bin),
    });
    start_with_github(config, READ_TIMEOUT, reader).await
}

async fn start_with_github(
    config: ServeConfig,
    read_timeout: Duration,
    reader: Option<crate::session::github::ReaderConfig>,
) -> Result<ServeHandle, ServerError> {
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
    let (auth, token_lock) = publish_token(&config.paths).await?;
    let token_path = config.paths.auth_token_path();
    let cleanup_path = token_path.clone();

    let (notif_tx, _) = broadcast::channel::<JsonRpcNotification>(NOTIFICATION_CHANNEL_CAPACITY);
    let harnesses = Arc::new(HarnessRegistry::with_builtins());
    let workspaces = Arc::new(
        WorkspaceManager::load_or_new(config.paths.data_dir())
            .map_err(|err| ServerError::StateLoad(err.to_string()))?,
    );
    let usage = Arc::new(crate::usage::UsageManager::new(
        config.paths.clone(),
        notif_tx.clone(),
    ));
    let sessions = Arc::new(
        SessionManager::load_or_new(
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
    let workspace_jobs = Arc::new(handlers::workspace::WorkspaceJobs::default());
    let mut usage_tasks = usage.start_pollers(&config.shutdown);
    let state = ServerState {
        completions: handlers::completion::Completions::default(),
        orchestration: Arc::default(),
        container_paths,
        workspace_jobs: Arc::clone(&workspace_jobs),
        auth,
        paths: config.paths.clone(),
        env_role: config.env_role.clone(),
        notifications: notif_tx.clone(),
        shutdown: config.shutdown.clone(),
        rtk_probes: Arc::default(),
        mutation_lock: Arc::new(tokio::sync::Mutex::new(())),
        workspaces,
        sessions: Arc::clone(&sessions),
        usage,
    };

    let watcher_task = spawn_watcher(config.paths, notif_tx, config.shutdown.clone()).await;
    let shutdown = config.shutdown.clone();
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

            tokio::select! {
                () = shutdown.cancelled() => {
                    drop(permit);
                    break;
                }
                accepted = listener.accept() => {
                    match accepted {
                        Ok((stream, _peer)) => {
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
                                    read_timeout,
                                )
                                .await;
                            });
                        }
                        Err(err) => {
                            drop(permit);
                            tracing::warn!(?err, "WebSocket TCP accept failed");
                        }
                    }
                }
            }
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

    Ok(ServeHandle {
        local_addr,
        token_path,
        shutdown: config.shutdown,
        #[cfg(feature = "test-support")]
        harnesses,
        #[cfg(test)]
        agent_task,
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

/// Runs `zaino-daemon serve` synchronously until a shutdown signal or lifecycle RPC.
pub fn run_serve(paths: DaemonPaths, bind_addr: SocketAddr) -> Result<(), ServerError> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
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

        tracing::info!(addr = %handle.local_addr, "zaino-daemon WebSocket server listening");

        #[cfg(unix)]
        watch_parent_pipe(shutdown.clone());

        tokio::select! {
            () = shutdown.cancelled() => {}
            ctrl_c = tokio::signal::ctrl_c() => {
                if let Err(err) = ctrl_c {
                    tracing::warn!(?err, "failed to listen for ctrl_c");
                }
                shutdown.cancel();
            }
        }

        handle.wait().await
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

async fn handle_connection(
    stream: TcpStream,
    local_addr: SocketAddr,
    state: ServerState,
    shutdown: CancellationToken,
    read_timeout: Duration,
) {
    let mut ws_config = WebSocketConfig::default();
    ws_config.max_message_size = Some(MAX_FRAME_SIZE_BYTES);
    ws_config.max_frame_size = Some(MAX_FRAME_SIZE_BYTES);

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
    let visibility = state.sessions.client_visibility().await;
    let mut client = None;
    let mut pending = VecDeque::new();
    let read_deadline = tokio::time::sleep(read_timeout);
    tokio::pin!(read_deadline);
    // A healthy Client can stay connected without sending RPC requests.
    let heartbeat_period = read_timeout / 2;
    let mut heartbeat =
        tokio::time::interval_at(Instant::now() + heartbeat_period, heartbeat_period);

    loop {
        let reading_socket = pending.is_empty();
        tokio::select! {
            () = shutdown.cancelled() => break,
            () = &mut read_deadline => break,
            _ = heartbeat.tick() => {
                if !send_frame(&mut ws_tx, Message::Ping(Vec::new().into())).await {
                    break;
                }
            }
            maybe_msg = async {
                match pending.pop_front() {
                    Some(msg) => Some(Ok(msg)),
                    None => ws_rx.next().await,
                }
            } => {
                let Some(msg_res) = maybe_msg else { break };
                let msg = match msg_res {
                    Ok(m) => m,
                    Err(err) => {
                        tracing::debug!(?err, "WebSocket read error");
                        break;
                    }
                };
                if reading_socket {
                    read_deadline.as_mut().reset(Instant::now() + read_timeout);
                }

                match msg {
                    Message::Text(text) => {
                        let cancellation = shutdown.child_token();
                        let completing = is_completion(&text);
                        if completing && pending.iter().any(|frame| {
                            matches!(frame, Message::Text(next) if is_completion(next))
                        }) {
                            cancellation.cancel();
                        }
                        let request = process_text_frame(&state, &visibility, &mut client, text.as_ref(), cancellation.clone());
                        tokio::pin!(request);
                        let outcome = loop {
                            tokio::select! {
                                () = shutdown.cancelled() => break None,
                                () = &mut read_deadline => break None,
                                _ = heartbeat.tick() => {
                                    if !send_frame(&mut ws_tx, Message::Ping(Vec::new().into())).await {
                                        break None;
                                    }
                                }
                                resp = &mut request => break Some(resp),
                                next = ws_rx.next() => {
                                    if matches!(next, Some(Ok(_))) {
                                        read_deadline.as_mut().reset(Instant::now() + read_timeout);
                                    }
                                    match next {
                                        Some(Ok(Message::Close(_))) | None => break None,
                                        Some(Ok(Message::Ping(payload))) => {
                                            if !send_frame(&mut ws_tx, Message::Pong(payload)).await {
                                                break None;
                                            }
                                        }
                                        Some(Ok(Message::Pong(_) | Message::Frame(_))) => {}
                                        Some(Ok(msg @ (Message::Text(_) | Message::Binary(_)))) => {
                                            // Startup RPCs can arrive together over SSH. Keep reading
                                            // for EOF, but close on overload instead of losing requests.
                                            if pending.len() >= 64
                                                || pending.iter().map(Message::len).sum::<usize>()
                                                    + msg.len() > MAX_FRAME_SIZE_BYTES
                                            {
                                                tracing::debug!("WebSocket request queue full");
                                                break None;
                                            }
                                            if completing && matches!(&msg, Message::Text(next) if is_completion(next)) {
                                                cancellation.cancel();
                                            }
                                            pending.push_back(msg);
                                        }
                                        Some(Err(err)) => {
                                            tracing::debug!(?err, "WebSocket read error");
                                            break None;
                                        }
                                    }
                                }
                            }
                        };
                        let Some(resp_opt) = outcome else {
                            cancellation.cancel();
                            close_socket(&mut ws_tx).await;
                            // Keep the mutation guard until the worker has finished cleanup.
                            drop(request.await);
                            return;
                        };
                        if let Some((resp, stop)) = resp_opt
                            && let Ok(encoded) = serde_json::to_string(&resp)
                        {
                            let sent =
                                send_frame(&mut ws_tx, Message::Text(encoded.into())).await;
                            // Flush the acknowledgment before cancellation closes this socket.
                            if stop {
                                state.shutdown.cancel();
                            }
                            if !sent {
                                break;
                            }
                        }
                    }
                    Message::Binary(_) => {
                        let resp = JsonRpcResponse::err(
                            None,
                            JsonRpcError::invalid_request("binary WebSocket frames are not supported"),
                        );
                        if let Ok(encoded) = serde_json::to_string(&resp)
                            && !send_frame(&mut ws_tx, Message::Text(encoded.into())).await
                        {
                            break;
                        }
                    }
                    Message::Ping(payload) => {
                        if !send_frame(&mut ws_tx, Message::Pong(payload)).await {
                            break;
                        }
                    }
                    Message::Pong(_) | Message::Frame(_) => {}
                    Message::Close(_) => break,
                }
            }
            notif_res = notif_rx.recv() => {
                match notif_res {
                    Ok(mut notif) if client.is_some() => {
                        if client.as_ref().is_some_and(|c| !c.session_progress)
                            && notif.method == zaino_protocol::NOTIFY_SESSION_EVENT
                            && let Some(envelope) = notif.params.as_mut()
                        {
                            handlers::session::adapt_legacy_event(envelope);
                        }
                        if let Ok(encoded) = serde_json::to_string(&notif)
                            && !send_frame(&mut ws_tx, Message::Text(encoded.into())).await
                        {
                            break;
                        }
                    }
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(skipped, "notification receiver lagged");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
    close_socket(&mut ws_tx).await;
}

async fn send_frame<S: Sink<Message> + Unpin>(socket: &mut S, message: Message) -> bool {
    tokio::time::timeout(WRITE_TIMEOUT, socket.send(message))
        .await
        .is_ok_and(|result| result.is_ok())
}

async fn close_socket<S: Sink<Message> + Unpin>(socket: &mut S) {
    // Closing the sink also flushes any Close response queued by the reader.
    drop(tokio::time::timeout(WRITE_TIMEOUT, socket.close()).await);
}

fn is_completion(text: &str) -> bool {
    text.contains(zaino_protocol::METHOD_COMPLETE_PATHS)
        && serde_json::from_str::<JsonRpcRequest>(text)
            .is_ok_and(|r| r.method == zaino_protocol::METHOD_COMPLETE_PATHS && r.id.is_some())
}

async fn process_text_frame(
    state: &ServerState,
    visibility: &crate::session::ticket_cache::Visibility,
    client: &mut Option<zaino_protocol::ClientCapabilities>,
    raw: &str,
    cancellation: CancellationToken,
) -> Option<(JsonRpcResponse, bool)> {
    if raw.len() > MAX_FRAME_SIZE_BYTES {
        return Some((
            JsonRpcResponse::err(
                None,
                JsonRpcError::invalid_request("request exceeds maximum frame size"),
            ),
            false,
        ));
    }

    let value: serde_json::Value = match serde_json::from_str(raw) {
        Ok(val) => val,
        Err(err) => {
            return Some((
                JsonRpcResponse::err(
                    None,
                    JsonRpcError::parse_error(format!("invalid JSON: {err}")),
                ),
                false,
            ));
        }
    };

    let Some(obj) = value.as_object() else {
        return Some((
            JsonRpcResponse::err(
                None,
                JsonRpcError::invalid_request("JSON-RPC request must be a JSON object"),
            ),
            false,
        ));
    };

    if matches!(obj.get("id"), Some(serde_json::Value::Null)) {
        return Some((
            JsonRpcResponse::err(
                None,
                JsonRpcError::invalid_request("request `id` must not be null"),
            ),
            false,
        ));
    }

    let fallback_id = obj
        .get("id")
        .and_then(|v| serde_json::from_value::<RequestId>(v.clone()).ok());

    let req: JsonRpcRequest = match serde_json::from_value(value) {
        Ok(req) => req,
        Err(err) => {
            return Some((
                JsonRpcResponse::err(
                    fallback_id,
                    JsonRpcError::invalid_request(format!("invalid JSON-RPC 2.0 request: {err}")),
                ),
                false,
            ));
        }
    };

    dispatch_request(state, visibility, client, req, cancellation).await
}
