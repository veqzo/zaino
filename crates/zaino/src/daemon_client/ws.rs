//! Authenticated localhost WebSocket [`DaemonClient`] implementation.

use std::collections::HashMap;
use std::fmt;
use std::io::Read as _;
use std::net::SocketAddr;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::AsyncReadExt as _;

use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_tungstenite::connect_async_with_config;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::error::ProtocolError;
use tokio_tungstenite::tungstenite::http::header::{AUTHORIZATION, SEC_WEBSOCKET_KEY};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use zaino_protocol::{
    ClientCapabilities, CompletePathsDegradedNotification, ConfigAdoptParams, ConfigAdoptResult,
    ConfigChangedNotification, ConfigImportFileParams, ConfigImportFileResult, ConfigListParams,
    ConfigListResult, ConfigReadParams, ConfigReadResult, ConfigRegenerateParams,
    ConfigRegenerateResult, DaemonAuth, DaemonRestartResult, DaemonShutdownResult,
    DaemonStatusResult, DirectoriesSuggestParams, DirectoriesSuggestResult, EffectiveComputeParams,
    EffectiveComputeResult, InitializeParams, InitializeResult, JSONRPC_VERSION,
    JsonRpcNotification, JsonRpcRequest, JsonRpcResponse, MAX_FRAME_SIZE_BYTES,
    METHOD_CONFIG_ADOPT, METHOD_CONFIG_ADOPT_INTO_SOURCE, METHOD_CONFIG_IMPORT_FILE,
    METHOD_CONFIG_LIST, METHOD_CONFIG_READ, METHOD_CONFIG_REGENERATE, METHOD_DAEMON_RESTART,
    METHOD_DAEMON_SHUTDOWN, METHOD_DAEMON_STATUS, METHOD_DIRECTORIES_SUGGEST,
    METHOD_EFFECTIVE_COMPUTE, METHOD_INITIALIZE, METHOD_PACKAGES_ADD,
    METHOD_PACKAGES_CHECK_UPDATES, METHOD_PACKAGES_DISCOVER, METHOD_PACKAGES_LIST,
    METHOD_PACKAGES_REMOVE, METHOD_PACKAGES_UPDATE, METHOD_SESSION_ARCHIVE, METHOD_SESSION_CANCEL,
    METHOD_SESSION_CREATE, METHOD_SESSION_GET, METHOD_SESSION_LIST, METHOD_SESSION_PERMISSION,
    METHOD_SESSION_PROGRESS_REFRESH, METHOD_SESSION_PROGRESS_SHOWN, METHOD_SESSION_PROMPT,
    METHOD_SESSION_SET_MODE, METHOD_SESSION_SET_MODEL, METHOD_SESSION_SUBSCRIBE,
    METHOD_SETTINGS_GET, METHOD_SETTINGS_UPDATE, METHOD_SYNC_RUN, METHOD_SYNC_STATUS,
    METHOD_WORKSPACE_ADD, METHOD_WORKSPACE_ARCHIVE, METHOD_WORKSPACE_CANCEL_OPERATION,
    METHOD_WORKSPACE_LIST, NOTIFY_COMPLETE_PATHS_DEGRADED, NOTIFY_CONFIG_CHANGED,
    NOTIFY_PACKAGES_CHANGED, NOTIFY_SCRIPT_OUTPUT, NOTIFY_SESSION_EVENT,
    NOTIFY_SYNC_STATUS_CHANGED, NOTIFY_WORKSPACE_CHANGED, PackagesAddParams, PackagesAddResult,
    PackagesChangedNotification, PackagesCheckUpdatesResult, PackagesDiscoverParams,
    PackagesDiscoverResult, PackagesListResult, PackagesRemoveParams, PackagesRemoveResult,
    PackagesUpdateParams, PackagesUpdateResult, ProtocolVersion, RefreshProgressResult, RequestId,
    ScriptOutputNotification, SessionArchiveParams, SessionArchiveResult, SessionCancelParams,
    SessionCancelResult, SessionCreateParams, SessionCreateResult, SessionEventEnvelope,
    SessionGetParams, SessionGetResult, SessionListParams, SessionListResult,
    SessionPermissionParams, SessionPermissionResult, SessionPromptParams, SessionPromptResult,
    SessionSetModeParams, SessionSetModeResult, SessionSetModelParams, SessionSetModelResult,
    SessionSubscribeParams, SessionSubscribeResult, SettingsGetResult, SettingsUpdateParams,
    ShownSessionsParams, SyncRunResult, SyncStatusChangedNotification, SyncStatusResult,
    WorkspaceAddParams, WorkspaceAddResult, WorkspaceArchiveParams, WorkspaceChangedNotification,
    WorkspaceListResult, WorkspaceOperation,
};

use zaino_protocol::{
    LineupActivateParams, LineupListResult, METHOD_LINEUP_ACTIVATE, METHOD_LINEUP_LIST,
    METHOD_USAGE_GET, METHOD_USAGE_REFRESH, NOTIFY_LINEUP_CHANGED, NOTIFY_LISTS_CHANGED,
    NOTIFY_USAGE_CHANGED, UsageGetResult, UsageRefreshParams,
};

use super::{ClientFuture, DaemonClient, DaemonClientError, DaemonNotification};
use crate::stderr_tail::{MAX_STDOUT_PREFIX_BYTES, StderrTail, stdout_text_before_frame};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const RPC_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a WebSocket write may block before the connection closes.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long to wait for the SSH stderr reader to drain after initialization fails.
const STDERR_DRAIN_TIMEOUT: Duration = Duration::from_secs(1);
/// How long to wait for buffered SSH stdout when initialization fails.
const STDOUT_READ_TIMEOUT: Duration = Duration::from_millis(100);
/// The Daemon ends a start at its own limit and then answers.
const SESSION_CREATE_TIMEOUT: Duration =
    zaino_protocol::SESSION_START_TIMEOUT.saturating_add(Duration::from_secs(15));
/// The Daemon can resume an idle Session (initialize, load, restore selections)
/// before submitting a prompt.
const SESSION_PROMPT_TIMEOUT: Duration =
    zaino_protocol::SESSION_RESUME_TIMEOUT.saturating_add(Duration::from_secs(15));
const NOTIFICATION_CAPACITY: usize = 128;
const SSH_BRIDGE_INIT_FAILED: &str = "SSH Bridge failed to initialize. Check SSH authentication and the host key. Interactive prompts are disabled.";
const SSH_BRIDGE_HANDSHAKE_TIMEOUT: &str = "SSH Bridge handshake timed out before `initialize` completed. Interactive prompts are disabled.";

/// Reads the `0600` authentication token file written by `zaino-daemon serve`.
///
/// Rejects files that group or other users can access, so a leaked token file fails loudly
/// instead of being used over the local connection.
pub fn read_auth_token(path: &Path) -> Result<String, DaemonClientError> {
    let mut file = std::fs::File::open(path).map_err(|source| DaemonClientError::ReadToken {
        path: path.display().to_string(),
        source,
    })?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        let metadata = file
            .metadata()
            .map_err(|source| DaemonClientError::ReadToken {
                path: path.display().to_string(),
                source,
            })?;
        let mode = metadata.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(DaemonClientError::InsecureTokenPermissions {
                path: path.display().to_string(),
                mode,
            });
        }
    }

    let mut raw = String::new();
    file.read_to_string(&mut raw)
        .map_err(|source| DaemonClientError::ReadToken {
            path: path.display().to_string(),
            source,
        })?;

    let trimmed = raw.trim().to_owned();
    if trimmed.is_empty() {
        return Err(DaemonClientError::EmptyToken {
            path: path.display().to_string(),
        });
    }
    Ok(trimmed)
}

/// A WebSocket text frame that fits within [`MAX_FRAME_SIZE_BYTES`].
///
/// Only [`OutboundFrame::new`] creates a value, so every text frame in the writer queue has
/// passed the encoded JSON size check.
struct OutboundFrame(String);

impl OutboundFrame {
    fn new(payload: String, method: &str) -> Result<Self, DaemonClientError> {
        if payload.len() > MAX_FRAME_SIZE_BYTES {
            return Err(DaemonClientError::RequestTooLarge {
                method: method.to_owned(),
                size: payload.len(),
                limit: MAX_FRAME_SIZE_BYTES,
            });
        }
        Ok(Self(payload))
    }

    fn into_message(self) -> Message {
        Message::Text(self.0.into())
    }
}

enum OutboundCommand {
    Request {
        id: i64,
        frame: OutboundFrame,
        reply: oneshot::Sender<Result<Value, DaemonClientError>>,
    },
    Cancel {
        id: i64,
        /// The wire frame that tells the Daemon to stop the request.
        stop: Option<OutboundFrame>,
    },
    Shutdown,
}

pub(crate) struct SshProcess {
    stop: oneshot::Sender<()>,
    worker: tokio::task::JoinHandle<()>,
    #[cfg(any(test, feature = "test-support"))]
    pid: Option<u32>,
}

impl SshProcess {
    pub(crate) async fn stop(self) {
        drop(self.stop);
        if let Err(err) = self.worker.await {
            tracing::warn!(%err,"SSH cleanup task stopped");
        }
    }
}

fn ssh_bridge_init_error(
    err: DaemonClientError,
    stderr: &StderrTail,
    stdout: Option<&str>,
) -> DaemonClientError {
    match err {
        DaemonClientError::Timeout { .. } => DaemonClientError::Transport {
            detail: ssh_bridge_error_detail(SSH_BRIDGE_HANDSHAKE_TIMEOUT, stderr, stdout),
        },
        DaemonClientError::Transport { .. } => DaemonClientError::Transport {
            detail: ssh_bridge_error_detail(SSH_BRIDGE_INIT_FAILED, stderr, stdout),
        },
        other => other,
    }
}

fn ssh_bridge_error_detail(base: &str, stderr: &StderrTail, stdout: Option<&str>) -> String {
    let mut detail = base.to_owned();
    if let Some(stdout) = stdout {
        detail.push_str("\nThe remote shell wrote text to stdout before the Bridge started:\n");
        detail.push_str(stdout);
    }
    let stderr = stderr.text();
    if !stderr.is_empty() {
        detail.push_str("\nSSH stderr:\n");
        detail.push_str(&stderr);
    }
    detail
}

#[derive(Default)]
struct StdoutProbe {
    inner: Option<tokio::process::ChildStdout>,
    prefix: Vec<u8>,
}

struct StdoutPrefix {
    state: Arc<Mutex<StdoutProbe>>,
}

impl tokio::io::AsyncRead for StdoutPrefix {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        let mut state = this.state.lock().unwrap_or_else(PoisonError::into_inner);
        let StdoutProbe { inner, prefix } = &mut *state;
        let Some(inner) = inner.as_mut() else {
            return Poll::Ready(Ok(()));
        };
        let filled = buf.filled().len();
        let poll = Pin::new(inner).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = &poll {
            let room = MAX_STDOUT_PREFIX_BYTES.saturating_sub(prefix.len());
            let new = &buf.filled()[filled..];
            let take = room.min(new.len());
            prefix.extend_from_slice(&new[..take]);
        }
        poll
    }
}

async fn take_stdout_prefix(state: &Arc<Mutex<StdoutProbe>>) -> Option<String> {
    let (inner, mut prefix) = {
        let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
        (state.inner.take(), std::mem::take(&mut state.prefix))
    };
    if let Some(mut inner) = inner {
        let mut buffer = [0_u8; 1024];
        while prefix.len() < MAX_STDOUT_PREFIX_BYTES {
            match tokio::time::timeout(STDOUT_READ_TIMEOUT, inner.read(&mut buffer)).await {
                Ok(Ok(0) | Err(_)) | Err(_) => break,
                Ok(Ok(read)) => {
                    let room = MAX_STDOUT_PREFIX_BYTES.saturating_sub(prefix.len());
                    let take = room.min(read);
                    prefix.extend_from_slice(&buffer[..take]);
                }
            }
        }
    }
    stdout_text_before_frame(&prefix)
}

/// Live WebSocket JSON-RPC 2.0 client connected to `zaino-daemon serve`.
pub struct WsDaemonClient {
    endpoint: String,
    // The remote Bridge checks the proof before it forwards initialize.
    auth: Option<DaemonAuth>,
    pub(crate) ssh: Option<SshProcess>,
    next_id: AtomicI64,
    tx: mpsc::Sender<OutboundCommand>,
    notifications: broadcast::Sender<DaemonNotification>,
}

impl fmt::Debug for WsDaemonClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WsDaemonClient")
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}

#[cfg(any(test, feature = "test-support"))]
impl WsDaemonClient {
    /// Returns the OS process ID of the spawned SSH child, if this client uses SSH.
    pub fn ssh_child_pid(&self) -> Option<u32> {
        self.ssh.as_ref().and_then(|ssh| ssh.pid)
    }
}

impl Drop for WsDaemonClient {
    fn drop(&mut self) {
        drop(self.ssh.take());
        // Let the I/O loop send a close frame and release the socket. It exits on Shutdown,
        // or when the channel closes after this sender drops.
        drop(self.tx.try_send(OutboundCommand::Shutdown));
    }
}

impl WsDaemonClient {
    /// Connects to `ws://<addr>` using the secret from `token_path` and verifies the Daemon.
    pub async fn connect_with_token_file(
        addr: SocketAddr,
        token_path: &Path,
    ) -> Result<(Self, InitializeResult), DaemonClientError> {
        let token = read_auth_token(token_path)?;
        Self::connect_with_token(addr, &token).await
    }

    /// Connects to `ws://<addr>` with the given secret and verifies the Daemon.
    pub async fn connect_with_token(
        addr: SocketAddr,
        token: &str,
    ) -> Result<(Self, InitializeResult), DaemonClientError> {
        let url = format!("ws://{addr}");
        let mut req =
            url.as_str()
                .into_client_request()
                .map_err(|err| DaemonClientError::Connect {
                    url: url.clone(),
                    detail: err.to_string(),
                })?;
        let auth = DaemonAuth::new(token.trim());
        let key =
            req.headers()
                .get(SEC_WEBSOCKET_KEY)
                .ok_or_else(|| DaemonClientError::Connect {
                    url: url.clone(),
                    detail: "missing WebSocket key".to_owned(),
                })?;
        let mut auth_header: tokio_tungstenite::tungstenite::http::HeaderValue =
            format!("Bearer {}", auth.upgrade_token(key.as_bytes()))
                .parse()
                .map_err(|_| DaemonClientError::Connect {
                    url: url.clone(),
                    detail: "invalid Bearer authorization header".to_owned(),
                })?;
        auth_header.set_sensitive(true);
        req.headers_mut().insert(AUTHORIZATION, auth_header);

        let ws_config = WebSocketConfig::default()
            .max_message_size(Some(MAX_FRAME_SIZE_BYTES))
            .max_frame_size(Some(MAX_FRAME_SIZE_BYTES));
        let (ws_stream, _) = tokio::time::timeout(
            CONNECT_TIMEOUT,
            connect_async_with_config(req, Some(ws_config), false),
        )
        .await
        .map_err(|_| DaemonClientError::Timeout {
            operation: "websocket.connect".to_owned(),
        })?
        .map_err(|err| match err {
            tokio_tungstenite::tungstenite::Error::Io(source) => DaemonClientError::ConnectIo {
                url: url.clone(),
                source,
            },
            // The peer closed the connection during the upgrade. This is a transport
            // failure, not an answer from the Daemon.
            tokio_tungstenite::tungstenite::Error::Protocol(
                err @ ProtocolError::HandshakeIncomplete,
            ) => DaemonClientError::ConnectIo {
                url: url.clone(),
                source: std::io::Error::new(std::io::ErrorKind::UnexpectedEof, err),
            },
            other => DaemonClientError::Connect {
                url: url.clone(),
                detail: other.to_string(),
            },
        })?;

        Self::start(ws_stream, url, Some(auth), None).await
    }

    /// Starts SSH with a destination and a fixed remote command. The command
    /// parameter lets tests substitute an executable without changing PATH.
    pub async fn connect_ssh(
        mut ssh: tokio::process::Command,
        destination: &str,
    ) -> Result<(Self, InitializeResult), DaemonClientError> {
        use std::process::Stdio;
        use tokio_tungstenite::WebSocketStream;
        use tokio_tungstenite::tungstenite::protocol::Role;
        let error = |detail: String| DaemonClientError::Transport { detail };
        if destination.is_empty()
            || destination.starts_with('-')
            || !destination
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"@._-:[]".contains(&b))
        {
            return Err(error("invalid SSH destination".into()));
        }
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            ssh.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = ssh
            .args([
                "-T",
                "-oBatchMode=yes",
                "-oServerAliveInterval=15",
                "-oServerAliveCountMax=3",
                "-oConnectTimeout=5",
                destination,
                "zaino-daemon",
                "bridge",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|err| error(format!("ssh: {err}")))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| error("missing SSH stderr".into()))?;
        let stderr_tail = StderrTail::new();
        let stderr_task = tokio::spawn(stderr_tail.clone().capture_async(stderr));
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| error("missing SSH stdout".into()))?;
        let probe = StdoutProbe {
            inner: Some(stdout),
            prefix: Vec::new(),
        };
        let stdout_state = Arc::new(Mutex::new(probe));
        let pipes = tokio::io::join(
            StdoutPrefix {
                state: Arc::clone(&stdout_state),
            },
            child
                .stdin
                .take()
                .ok_or_else(|| error("missing SSH stdin".into()))?,
        );
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_FRAME_SIZE_BYTES))
            .max_frame_size(Some(MAX_FRAME_SIZE_BYTES));
        let stream = WebSocketStream::from_raw_socket(pipes, Role::Client, Some(config)).await;
        match Self::start(stream, destination.into(), None, Some(child)).await {
            Ok(client) => {
                // Keep reading stderr for the whole connection so a full pipe cannot block ssh.
                drop(stderr_task);
                Ok(client)
            }
            Err(err) => {
                match tokio::time::timeout(STDERR_DRAIN_TIMEOUT, stderr_task).await {
                    Ok(_) => {}
                    Err(_) => {
                        tracing::debug!("SSH stderr reader did not finish within the drain limit");
                    }
                }
                let stdout = take_stdout_prefix(&stdout_state).await;
                Err(ssh_bridge_init_error(err, &stderr_tail, stdout.as_deref()))
            }
        }
    }

    async fn start<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static>(
        ws_stream: tokio_tungstenite::WebSocketStream<S>,
        endpoint: String,
        auth: Option<DaemonAuth>,
        child: Option<tokio::process::Child>,
    ) -> Result<(Self, InitializeResult), DaemonClientError> {
        let (tx, rx) = mpsc::channel::<OutboundCommand>(64);
        let (notif_tx, _) = broadcast::channel::<DaemonNotification>(NOTIFICATION_CAPACITY);
        let notif_tx_bg = notif_tx.clone();
        let io = run_ws_loop(ws_stream, rx, notif_tx_bg);
        let ssh = if let Some(mut child) = child {
            #[cfg(any(test, feature = "test-support"))]
            let pid = child.id();
            let (stop, cancel) = oneshot::channel();
            let worker = tokio::spawn(async move {
                tokio::select! { () = io => {}, _ = cancel => {} }
                // kill waits for exit on Windows and reaps the child on Unix.
                if let Err(err) = child.kill().await {
                    tracing::warn!(%err,"failed to stop ssh");
                    if let Err(err) = child.wait().await {
                        tracing::warn!(%err,"failed to collect ssh");
                    }
                }
            });
            Some(SshProcess {
                stop,
                worker,
                #[cfg(any(test, feature = "test-support"))]
                pid,
            })
        } else {
            drop(tokio::spawn(io));
            None
        };

        let client = Self {
            endpoint,
            auth,
            ssh,
            next_id: AtomicI64::new(1),
            tx,
            notifications: notif_tx,
        };

        let init = client.initialize().await?;
        Ok((client, init))
    }

    async fn call<P, R>(&self, method: &str, params: Option<&P>) -> Result<R, DaemonClientError>
    where
        P: Serialize + Sync,
        R: DeserializeOwned,
    {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let params_val = match params {
            Some(p) => Some(serde_json::to_value(p)?),
            None => None,
        };
        let req = JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: Some(RequestId::Number(id)),
            method: method.to_owned(),
            params: params_val,
        };
        let payload = serde_json::to_string(&req)?;
        let frame = OutboundFrame::new(payload, method)?;
        let (reply_tx, reply_rx) = oneshot::channel();

        self.tx
            .send(OutboundCommand::Request {
                id,
                frame,
                reply: reply_tx,
            })
            .await
            .map_err(|_| DaemonClientError::Transport {
                detail: "WebSocket client loop is closed".to_owned(),
            })?;

        let limit = match method {
            // Archive can wait behind a running Workspace script (600 s limit).
            zaino_protocol::METHOD_RTK_INSTALL | zaino_protocol::METHOD_WORKSPACE_ARCHIVE => {
                Duration::from_secs(620)
            }
            METHOD_SESSION_CREATE => SESSION_CREATE_TIMEOUT,
            METHOD_SESSION_PROMPT => SESSION_PROMPT_TIMEOUT,
            _ => RPC_TIMEOUT,
        };
        let value = if let Ok(reply) = tokio::time::timeout(limit, reply_rx).await {
            reply.map_err(|_| DaemonClientError::Transport {
                detail: "WebSocket connection closed before RPC response".to_owned(),
            })??
        } else {
            // Only a start is stopped on the Daemon. Other work may still finish.
            let stop = if method == METHOD_SESSION_CREATE {
                match cancel_frame(id) {
                    Ok(frame) => Some(frame),
                    Err(err) => {
                        tracing::warn!(error = %err, id, "failed to build request cancel frame");
                        None
                    }
                }
            } else {
                None
            };
            if let Err(err) = self.tx.try_send(OutboundCommand::Cancel { id, stop }) {
                tracing::debug!(error = %err, id, "failed to cancel timed-out RPC");
            }
            return Err(DaemonClientError::Timeout {
                operation: method.to_owned(),
            });
        };

        Ok(serde_json::from_value(value)?)
    }
}

impl DaemonClient for WsDaemonClient {
    fn initialize(&self) -> ClientFuture<'_, InitializeResult> {
        Box::pin(async move {
            let mut nonce = [0; 32];
            getrandom::fill(&mut nonce).map_err(DaemonClientError::AuthNonce)?;
            let params = InitializeParams {
                protocol_version: ProtocolVersion::CURRENT,
                nonce: Some(nonce),
                client_name: "zaino".to_owned(),
                client_version: env!("CARGO_PKG_VERSION").to_owned(),
                capabilities: ClientCapabilities {
                    session_progress: true,
                    live_notifications: true,
                    list_notifications: true,
                },
            };
            let init: InitializeResult = self.call(METHOD_INITIALIZE, Some(&params)).await?;
            if let Some(auth) = &self.auth
                && !init
                    .daemon_proof
                    .is_some_and(|proof| auth.verify_daemon_proof(&nonce, &proof))
            {
                return Err(DaemonClientError::InvalidDaemonProof);
            }
            if init.protocol_version != ProtocolVersion::CURRENT {
                return Err(DaemonClientError::IncompatibleProtocolVersion {
                    received: init.protocol_version.as_u32(),
                    expected: ProtocolVersion::CURRENT.as_u32(),
                });
            }
            Ok(init)
        })
    }

    fn daemon_status(&self) -> ClientFuture<'_, DaemonStatusResult> {
        Box::pin(async move { self.call::<(), _>(METHOD_DAEMON_STATUS, None).await })
    }

    fn daemon_restart(&self) -> ClientFuture<'_, DaemonRestartResult> {
        Box::pin(async move { self.call::<(), _>(METHOD_DAEMON_RESTART, None).await })
    }

    fn daemon_shutdown(&self) -> ClientFuture<'_, DaemonShutdownResult> {
        Box::pin(async move { self.call::<(), _>(METHOD_DAEMON_SHUTDOWN, None).await })
    }

    fn config_list(&self, params: ConfigListParams) -> ClientFuture<'_, ConfigListResult> {
        Box::pin(async move { self.call(METHOD_CONFIG_LIST, Some(&params)).await })
    }

    fn config_read(&self, params: ConfigReadParams) -> ClientFuture<'_, ConfigReadResult> {
        Box::pin(async move { self.call(METHOD_CONFIG_READ, Some(&params)).await })
    }

    fn config_adopt(&self, params: ConfigAdoptParams) -> ClientFuture<'_, ConfigAdoptResult> {
        Box::pin(async move { self.call(METHOD_CONFIG_ADOPT, Some(&params)).await })
    }

    fn config_adopt_into_source(
        &self,
        params: ConfigAdoptParams,
    ) -> ClientFuture<'_, ConfigAdoptResult> {
        Box::pin(async move {
            self.call(METHOD_CONFIG_ADOPT_INTO_SOURCE, Some(&params))
                .await
        })
    }

    fn config_regenerate(
        &self,
        params: ConfigRegenerateParams,
    ) -> ClientFuture<'_, ConfigRegenerateResult> {
        Box::pin(async move { self.call(METHOD_CONFIG_REGENERATE, Some(&params)).await })
    }

    fn config_import_file(
        &self,
        params: ConfigImportFileParams,
    ) -> ClientFuture<'_, ConfigImportFileResult> {
        Box::pin(async move { self.call(METHOD_CONFIG_IMPORT_FILE, Some(&params)).await })
    }

    fn effective_compute(
        &self,
        params: EffectiveComputeParams,
    ) -> ClientFuture<'_, EffectiveComputeResult> {
        Box::pin(async move { self.call(METHOD_EFFECTIVE_COMPUTE, Some(&params)).await })
    }

    fn directories_suggest(
        &self,
        params: DirectoriesSuggestParams,
    ) -> ClientFuture<'_, DirectoriesSuggestResult> {
        Box::pin(async move { self.call(METHOD_DIRECTORIES_SUGGEST, Some(&params)).await })
    }

    fn sync_status(&self) -> ClientFuture<'_, SyncStatusResult> {
        Box::pin(async move { self.call::<(), _>(METHOD_SYNC_STATUS, None).await })
    }

    fn sync_run(&self) -> ClientFuture<'_, SyncRunResult> {
        Box::pin(async move { self.call::<(), _>(METHOD_SYNC_RUN, None).await })
    }

    fn settings_get(&self) -> ClientFuture<'_, SettingsGetResult> {
        Box::pin(async move { self.call::<(), _>(METHOD_SETTINGS_GET, None).await })
    }

    fn settings_update(&self, params: SettingsUpdateParams) -> ClientFuture<'_, SettingsGetResult> {
        Box::pin(async move { self.call(METHOD_SETTINGS_UPDATE, Some(&params)).await })
    }

    fn packages_list(&self) -> ClientFuture<'_, PackagesListResult> {
        Box::pin(async move { self.call::<(), _>(METHOD_PACKAGES_LIST, None).await })
    }

    fn packages_discover(
        &self,
        params: PackagesDiscoverParams,
    ) -> ClientFuture<'_, PackagesDiscoverResult> {
        Box::pin(async move { self.call(METHOD_PACKAGES_DISCOVER, Some(&params)).await })
    }

    fn packages_add(&self, params: PackagesAddParams) -> ClientFuture<'_, PackagesAddResult> {
        Box::pin(async move { self.call(METHOD_PACKAGES_ADD, Some(&params)).await })
    }

    fn packages_check_updates(&self) -> ClientFuture<'_, PackagesCheckUpdatesResult> {
        Box::pin(async move {
            self.call::<(), _>(METHOD_PACKAGES_CHECK_UPDATES, None)
                .await
        })
    }

    fn packages_update(
        &self,
        params: PackagesUpdateParams,
    ) -> ClientFuture<'_, PackagesUpdateResult> {
        Box::pin(async move { self.call(METHOD_PACKAGES_UPDATE, Some(&params)).await })
    }

    fn packages_remove(
        &self,
        params: PackagesRemoveParams,
    ) -> ClientFuture<'_, PackagesRemoveResult> {
        Box::pin(async move { self.call(METHOD_PACKAGES_REMOVE, Some(&params)).await })
    }

    fn workspace_add(&self, params: WorkspaceAddParams) -> ClientFuture<'_, WorkspaceAddResult> {
        Box::pin(async move { self.call(METHOD_WORKSPACE_ADD, Some(&params)).await })
    }

    fn lineup_list(&self) -> ClientFuture<'_, LineupListResult> {
        Box::pin(async move { self.call::<(), _>(METHOD_LINEUP_LIST, None).await })
    }

    fn approve(&self, ids: Vec<String>) -> ClientFuture<'_, zaino_protocol::ConfigApproveResult> {
        Box::pin(async move {
            self.call(
                zaino_protocol::METHOD_CONFIG_APPROVE,
                Some(&zaino_protocol::ConfigApproveParams { ids }),
            )
            .await
        })
    }

    fn rtk(&self, action: super::RtkAction) -> ClientFuture<'_, zaino_protocol::RtkStatus> {
        use super::RtkAction;
        Box::pin(async move {
            match action {
                RtkAction::Status => {
                    self.call::<(), _>(zaino_protocol::METHOD_RTK_STATUS, None)
                        .await
                }
                RtkAction::InstallConfirmed => {
                    self.call(
                        zaino_protocol::METHOD_RTK_INSTALL,
                        Some(&zaino_protocol::RtkInstallParams { confirmed: true }),
                    )
                    .await
                }
                RtkAction::Wire => {
                    self.call::<(), _>(zaino_protocol::METHOD_RTK_WIRE, None)
                        .await
                }
            }
        })
    }

    fn usage_get(&self) -> ClientFuture<'_, UsageGetResult> {
        Box::pin(async move { self.call::<(), _>(METHOD_USAGE_GET, None).await })
    }

    fn usage_refresh(&self, params: UsageRefreshParams) -> ClientFuture<'_, UsageGetResult> {
        Box::pin(async move { self.call(METHOD_USAGE_REFRESH, Some(&params)).await })
    }

    fn lineup_activate(&self, params: LineupActivateParams) -> ClientFuture<'_, LineupListResult> {
        Box::pin(async move { self.call(METHOD_LINEUP_ACTIVATE, Some(&params)).await })
    }

    fn workspace_diff(
        &self,
        params: zaino_protocol::WorkspaceDiffParams,
    ) -> ClientFuture<'_, Vec<zaino_protocol::DiffFile>> {
        Box::pin(async move {
            self.call(zaino_protocol::METHOD_WORKSPACE_DIFF, Some(&params))
                .await
        })
    }
    fn file_diff(
        &self,
        params: zaino_protocol::FileDiffParams,
    ) -> ClientFuture<'_, zaino_protocol::FileDiff> {
        Box::pin(async move {
            self.call(zaino_protocol::METHOD_WORKSPACE_FILE_DIFF, Some(&params))
                .await
        })
    }
    fn workspace_list(&self) -> ClientFuture<'_, WorkspaceListResult> {
        Box::pin(async move { self.call::<(), _>(METHOD_WORKSPACE_LIST, None).await })
    }

    fn workspace_archive(&self, params: WorkspaceArchiveParams) -> ClientFuture<'_, ()> {
        Box::pin(async move { self.call(METHOD_WORKSPACE_ARCHIVE, Some(&params)).await })
    }

    fn workspace_cancel_operation(&self, params: WorkspaceOperation) -> ClientFuture<'_, ()> {
        Box::pin(async move {
            self.call(METHOD_WORKSPACE_CANCEL_OPERATION, Some(&params))
                .await
        })
    }

    fn session_create(&self, params: SessionCreateParams) -> ClientFuture<'_, SessionCreateResult> {
        Box::pin(async move { self.call(METHOD_SESSION_CREATE, Some(&params)).await })
    }

    fn session_list(&self, params: SessionListParams) -> ClientFuture<'_, SessionListResult> {
        Box::pin(async move { self.call(METHOD_SESSION_LIST, Some(&params)).await })
    }

    fn session_get(&self, params: SessionGetParams) -> ClientFuture<'_, SessionGetResult> {
        Box::pin(async move { self.call(METHOD_SESSION_GET, Some(&params)).await })
    }

    fn complete_paths(
        &self,
        params: zaino_protocol::CompletePathsParams,
    ) -> ClientFuture<'_, zaino_protocol::CompletePathsResult> {
        Box::pin(async move {
            self.call(zaino_protocol::METHOD_COMPLETE_PATHS, Some(&params))
                .await
        })
    }

    fn session_prompt(&self, params: SessionPromptParams) -> ClientFuture<'_, SessionPromptResult> {
        Box::pin(async move { self.call(METHOD_SESSION_PROMPT, Some(&params)).await })
    }

    fn session_cancel(&self, params: SessionCancelParams) -> ClientFuture<'_, SessionCancelResult> {
        Box::pin(async move { self.call(METHOD_SESSION_CANCEL, Some(&params)).await })
    }

    fn session_set_model(
        &self,
        params: SessionSetModelParams,
    ) -> ClientFuture<'_, SessionSetModelResult> {
        Box::pin(async move { self.call(METHOD_SESSION_SET_MODEL, Some(&params)).await })
    }

    fn session_set_mode(
        &self,
        params: SessionSetModeParams,
    ) -> ClientFuture<'_, SessionSetModeResult> {
        Box::pin(async move { self.call(METHOD_SESSION_SET_MODE, Some(&params)).await })
    }

    fn session_permission(
        &self,
        params: SessionPermissionParams,
    ) -> ClientFuture<'_, SessionPermissionResult> {
        Box::pin(async move { self.call(METHOD_SESSION_PERMISSION, Some(&params)).await })
    }

    fn session_archive(
        &self,
        params: SessionArchiveParams,
    ) -> ClientFuture<'_, SessionArchiveResult> {
        Box::pin(async move { self.call(METHOD_SESSION_ARCHIVE, Some(&params)).await })
    }

    fn session_subscribe(
        &self,
        params: SessionSubscribeParams,
    ) -> ClientFuture<'_, SessionSubscribeResult> {
        Box::pin(async move { self.call(METHOD_SESSION_SUBSCRIBE, Some(&params)).await })
    }

    /// Set the manual Ticket binding.
    fn session_progress_pin(
        &self,
        params: zaino_protocol::PinProgressParams,
    ) -> ClientFuture<'_, RefreshProgressResult> {
        Box::pin(async move {
            self.call(zaino_protocol::METHOD_SESSION_PROGRESS_PIN, Some(&params))
                .await
        })
    }
    /// Remove the manual Ticket binding.
    fn session_progress_unpin(
        &self,
        params: SessionGetParams,
    ) -> ClientFuture<'_, RefreshProgressResult> {
        Box::pin(async move {
            self.call(zaino_protocol::METHOD_SESSION_PROGRESS_UNPIN, Some(&params))
                .await
        })
    }
    fn session_progress_refresh(
        &self,
        params: SessionGetParams,
    ) -> ClientFuture<'_, RefreshProgressResult> {
        Box::pin(async move {
            self.call(METHOD_SESSION_PROGRESS_REFRESH, Some(&params))
                .await
        })
    }

    fn session_progress_shown(&self, params: ShownSessionsParams) -> ClientFuture<'_, ()> {
        Box::pin(async move {
            let _: serde_json::Value = self
                .call(METHOD_SESSION_PROGRESS_SHOWN, Some(&params))
                .await?;
            Ok(())
        })
    }

    fn subscribe_notifications(&self) -> broadcast::Receiver<DaemonNotification> {
        self.notifications.subscribe()
    }
}

fn cancel_frame(id: i64) -> Result<OutboundFrame, DaemonClientError> {
    let payload = serde_json::json!({
        "jsonrpc": JSONRPC_VERSION,
        "method": zaino_protocol::METHOD_REQUEST_CANCEL,
        "params": zaino_protocol::CancelRequestParams { id: RequestId::Number(id) },
    })
    .to_string();
    OutboundFrame::new(payload, zaino_protocol::METHOD_REQUEST_CANCEL)
}

async fn send_with_timeout<S>(sink: &mut S, message: Message) -> Result<(), String>
where
    S: futures_util::Sink<Message> + Unpin,
    S::Error: std::fmt::Display,
{
    match tokio::time::timeout(WRITE_TIMEOUT, sink.send(message)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(err)) => Err(err.to_string()),
        Err(_) => Err(format!(
            "WebSocket write did not finish within {} seconds",
            WRITE_TIMEOUT.as_secs()
        )),
    }
}

async fn send_frame<S>(sink: &mut S, frame: OutboundFrame) -> Result<(), String>
where
    S: futures_util::Sink<Message> + Unpin,
    S::Error: std::fmt::Display,
{
    send_with_timeout(sink, frame.into_message()).await
}

async fn run_ws_loop<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    ws_stream: tokio_tungstenite::WebSocketStream<S>,
    mut rx: mpsc::Receiver<OutboundCommand>,
    notif_tx: broadcast::Sender<DaemonNotification>,
) {
    let (mut sink, mut stream) = ws_stream.split();
    let mut pending: HashMap<i64, oneshot::Sender<Result<Value, DaemonClientError>>> =
        HashMap::new();
    let mut close_reason = None;
    let mut requested_shutdown = false;
    let mut read_deadline = tokio::time::Instant::now() + zaino_protocol::WS_READ_TIMEOUT;

    loop {
        tokio::select! {
            () = tokio::time::sleep_until(read_deadline) => {
                close_reason = Some(format!(
                    "No WebSocket frame from the Daemon within {} seconds",
                    zaino_protocol::WS_READ_TIMEOUT.as_secs()
                ));
                break;
            }
            cmd = rx.recv() => {
                match cmd {
                    Some(OutboundCommand::Request { id, frame, reply }) => {
                        pending.insert(id, reply);
                        if let Err(detail) = send_frame(&mut sink, frame).await {
                            if let Some(tx) = pending.remove(&id) {
                                drop(tx.send(Err(DaemonClientError::Transport {
                                    detail: detail.clone(),
                                })));
                            }
                            close_reason = Some(detail);
                            break;
                        }
                    }
                    Some(OutboundCommand::Cancel { id, stop }) => {
                        drop(pending.remove(&id));
                        if let Some(frame) = stop && let Err(detail) = send_frame(&mut sink, frame).await {
                            close_reason = Some(detail);
                            break;
                        }
                    }
                    Some(OutboundCommand::Shutdown) | None => {
                        requested_shutdown = true;
                        drop(tokio::time::timeout(WRITE_TIMEOUT, sink.close()).await);
                        break;
                    }
                }
            }
            incoming = stream.next() => {
                match incoming {
                    Some(Ok(frame)) => {
                        read_deadline = tokio::time::Instant::now() + zaino_protocol::WS_READ_TIMEOUT;
                        match frame {
                            Message::Text(text) => {
                                handle_text_frame(&text, &mut pending, &notif_tx);
                            }
                            Message::Ping(payload) => {
                                if let Err(detail) = send_with_timeout(&mut sink, Message::Pong(payload)).await {
                                    tracing::debug!(error = %detail, "failed to send WebSocket pong");
                                    close_reason = Some(detail);
                                    break;
                                }
                            }
                            Message::Close(frame) => {
                                close_reason = Some(match frame {
                                    Some(frame) => format!("{} ({})", frame.reason, frame.code),
                                    None => "Daemon closed the WebSocket".to_owned(),
                                });
                                break;
                            }
                            Message::Binary(_) | Message::Pong(_) | Message::Frame(_) => {}
                        }
                    }
                    Some(Err(err)) => {
                        tracing::debug!(error = %err, "WebSocket read error");
                        close_reason = Some(err.to_string());
                        break;
                    }
                    None => {
                        close_reason = Some("Daemon closed the WebSocket".to_owned());
                        break;
                    }
                }
            }
        }
    }

    let detail = close_reason
        .clone()
        .unwrap_or_else(|| "WebSocket connection closed".to_owned());
    for (_, waiter) in pending {
        drop(waiter.send(Err(DaemonClientError::Transport {
            detail: detail.clone(),
        })));
    }

    if !requested_shutdown && let Some(reason) = close_reason {
        drop(notif_tx.send(DaemonNotification::ConnectionClosed { reason }));
    }
}

fn handle_text_frame(
    text: &str,
    pending: &mut HashMap<i64, oneshot::Sender<Result<Value, DaemonClientError>>>,
    notif_tx: &broadcast::Sender<DaemonNotification>,
) {
    let Ok(raw) = serde_json::from_str::<Value>(text) else {
        tracing::warn!("ignoring malformed JSON frame from Daemon");
        return;
    };

    if raw.get("id").is_some() {
        let resp = match serde_json::from_value::<JsonRpcResponse>(raw) {
            Ok(resp) => resp,
            Err(err) => {
                tracing::warn!(error = %err, "ignoring invalid JSON-RPC response frame from Daemon");
                return;
            }
        };
        let Some(RequestId::Number(id)) = resp.id else {
            tracing::debug!(id = ?resp.id, "ignoring response with an unusable request id");
            return;
        };
        let Some(waiter) = pending.remove(&id) else {
            tracing::debug!(id, "ignoring response for an unknown or timed-out request");
            return;
        };
        let outcome = if let Some(err) = resp.error {
            Err(DaemonClientError::Rpc {
                code: err.code,
                message: err.message,
                data: err.data,
            })
        } else if let Some(result) = resp.result {
            Ok(result)
        } else {
            Err(DaemonClientError::MissingResult {
                method: format!("id:{id}"),
            })
        };
        drop(waiter.send(outcome));
        return;
    }

    match serde_json::from_value::<JsonRpcNotification>(raw) {
        Ok(notif) => {
            if let Some(parsed) = parse_notification(notif) {
                drop(notif_tx.send(parsed));
            }
        }
        Err(err) => tracing::warn!(error = %err, "ignoring invalid JSON-RPC notification frame"),
    }
}

fn parse_notification(notif: JsonRpcNotification) -> Option<DaemonNotification> {
    let Some(params) = notif.params else {
        tracing::debug!(method = %notif.method, "ignoring notification without params");
        return None;
    };
    match notif.method.as_str() {
        NOTIFY_CONFIG_CHANGED => {
            match serde_json::from_value::<ConfigChangedNotification>(params) {
                Ok(notification) => Some(DaemonNotification::ConfigChanged(notification)),
                Err(err) => {
                    tracing::warn!(method = %notif.method, error = %err, "failed to parse Daemon notification");
                    None
                }
            }
        }
        NOTIFY_SYNC_STATUS_CHANGED => {
            match serde_json::from_value::<SyncStatusChangedNotification>(params) {
                Ok(notification) => Some(DaemonNotification::SyncStatusChanged(notification)),
                Err(err) => {
                    tracing::warn!(method = %notif.method, error = %err, "failed to parse Daemon notification");
                    None
                }
            }
        }
        NOTIFY_PACKAGES_CHANGED => {
            match serde_json::from_value::<PackagesChangedNotification>(params) {
                Ok(notification) => Some(DaemonNotification::PackagesChanged(notification)),
                Err(err) => {
                    tracing::warn!(method = %notif.method, error = %err, "failed to parse Daemon notification");
                    None
                }
            }
        }
        NOTIFY_LINEUP_CHANGED => Some(DaemonNotification::LineupChanged),
        NOTIFY_USAGE_CHANGED => Some(DaemonNotification::UsageChanged),
        NOTIFY_LISTS_CHANGED => Some(DaemonNotification::ListsChanged),
        NOTIFY_WORKSPACE_CHANGED => {
            match serde_json::from_value::<WorkspaceChangedNotification>(params) {
                Ok(notification) => Some(DaemonNotification::WorkspaceChanged(notification)),
                Err(err) => {
                    tracing::warn!(method = %notif.method, error = %err, "failed to parse Daemon notification");
                    None
                }
            }
        }
        NOTIFY_SCRIPT_OUTPUT => match serde_json::from_value::<ScriptOutputNotification>(params) {
            Ok(notification) => Some(DaemonNotification::ScriptOutput(notification)),
            Err(err) => {
                tracing::warn!(method = %notif.method, error = %err, "failed to parse Daemon notification");
                None
            }
        },
        NOTIFY_SESSION_EVENT => match serde_json::from_value::<SessionEventEnvelope>(params) {
            Ok(event) => Some(DaemonNotification::SessionEvent(event)),
            Err(err) => {
                tracing::warn!(method = %notif.method, error = %err, "failed to parse Daemon notification");
                None
            }
        },
        NOTIFY_COMPLETE_PATHS_DEGRADED => {
            match serde_json::from_value::<CompletePathsDegradedNotification>(params) {
                Ok(notification) => Some(DaemonNotification::CompletePathsDegraded(notification)),
                Err(err) => {
                    tracing::warn!(method = %notif.method, error = %err, "failed to parse Daemon notification");
                    None
                }
            }
        }
        other => {
            tracing::debug!(method = other, "ignoring unknown Daemon notification");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::read_auth_token;

    #[test]
    fn a_list_announcement_reaches_the_client() {
        let parsed = super::parse_notification(zaino_protocol::JsonRpcNotification::new(
            zaino_protocol::NOTIFY_LISTS_CHANGED,
            serde_json::json!({}),
        ));
        assert_eq!(
            parsed,
            Some(crate::daemon_client::DaemonNotification::ListsChanged)
        );
    }

    #[test]
    fn ssh_bridge_timeout_and_login_failure_have_different_messages() {
        use super::ssh_bridge_init_error;
        use crate::daemon_client::DaemonClientError;

        let timeout = ssh_bridge_init_error(
            DaemonClientError::Timeout {
                operation: "initialize".to_owned(),
            },
            &crate::stderr_tail::StderrTail::default(),
            None,
        )
        .to_string();
        let refused = ssh_bridge_init_error(
            DaemonClientError::Transport {
                detail: "connection closed".to_owned(),
            },
            &crate::stderr_tail::StderrTail::default(),
            None,
        )
        .to_string();

        assert_ne!(timeout, refused);
        assert!(timeout.contains("timed out"), "{timeout}");
        assert!(!timeout.contains("authentication"), "{timeout}");
        assert!(!timeout.contains("host key"), "{timeout}");
        assert!(
            refused.contains("SSH authentication and the host key"),
            "{refused}"
        );
    }

    #[test]
    fn reads_trimmed_token_from_user_only_file() {
        let dir = tempfile::TempDir::new().expect("token temp dir");
        let path = dir.path().join("auth-token");
        std::fs::write(&path, "  deadbeef\n").expect("write token");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
                .expect("chmod token");
        }

        assert_eq!(read_auth_token(&path).expect("read token"), "deadbeef");
    }

    #[cfg(unix)]
    #[test]
    fn rejects_group_or_world_accessible_token_file() {
        use std::os::unix::fs::PermissionsExt as _;

        use crate::daemon_client::DaemonClientError;

        let dir = tempfile::TempDir::new().expect("token temp dir");
        let path = dir.path().join("auth-token");
        std::fs::write(&path, "deadbeef").expect("write token");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
            .expect("chmod token");

        assert!(matches!(
            read_auth_token(&path),
            Err(DaemonClientError::InsecureTokenPermissions { mode: 0o644, .. })
        ));
    }
}

#[cfg(test)]
mod start_limit_tests {
    use super::*;
    use tokio_tungstenite::WebSocketStream;
    use tokio_tungstenite::tungstenite::protocol::Role;

    /// `session.create` outlives the usual limit, and a timeout stops it on the Daemon.
    #[tokio::test(start_paused = true)]
    async fn session_create_waits_longer_than_the_daemon_then_cancels() -> anyhow::Result<()> {
        let (client_io, daemon_io) = tokio::io::duplex(64 * 1024);
        let stream = WebSocketStream::from_raw_socket(client_io, Role::Client, None).await;
        let mut daemon = WebSocketStream::from_raw_socket(daemon_io, Role::Server, None).await;
        let (tx, rx) = mpsc::channel(8);
        let (notifications, _) = broadcast::channel(8);
        drop(tokio::spawn(run_ws_loop(stream, rx, notifications.clone())));
        let client = WsDaemonClient {
            endpoint: String::new(),
            auth: None,
            ssh: None,
            next_id: AtomicI64::new(1),
            tx,
            notifications,
        };
        let started = tokio::time::Instant::now();
        let create = client.session_create(SessionCreateParams {
            workspace_id: "ws-1".to_owned(),
            role: None,
            harness: "fake".to_owned(),
            model: None,
            title: None,
        });
        let daemon = async {
            let mut frames = Vec::new();
            while frames.len() < 2 {
                if let Some(Ok(Message::Text(text))) = daemon.next().await {
                    frames.push(serde_json::from_str::<Value>(&text)?);
                }
            }
            anyhow::Ok(frames)
        };
        let (result, frames) = tokio::join!(create, daemon);

        assert!(matches!(result, Err(DaemonClientError::Timeout { .. })));
        assert!(started.elapsed() > zaino_protocol::SESSION_START_TIMEOUT);
        let frames = frames?;
        assert_eq!(frames[1]["method"], zaino_protocol::METHOD_REQUEST_CANCEL);
        assert_eq!(frames[1]["params"]["id"], frames[0]["id"]);
        Ok(())
    }

    async fn test_client(
        buffer: usize,
    ) -> (
        WsDaemonClient,
        tokio_tungstenite::WebSocketStream<tokio::io::DuplexStream>,
        tokio::task::JoinHandle<()>,
    ) {
        let (client_io, daemon_io) = tokio::io::duplex(buffer);
        let stream = WebSocketStream::from_raw_socket(client_io, Role::Client, None).await;
        let daemon = WebSocketStream::from_raw_socket(daemon_io, Role::Server, None).await;
        let (tx, rx) = mpsc::channel(64);
        let (notifications, _) = broadcast::channel(8);
        let worker = tokio::spawn(run_ws_loop(stream, rx, notifications.clone()));
        let client = WsDaemonClient {
            endpoint: String::new(),
            auth: None,
            ssh: None,
            next_id: AtomicI64::new(1),
            tx,
            notifications,
        };
        (client, daemon, worker)
    }

    #[tokio::test(start_paused = true)]
    async fn peer_that_does_not_read_closes_the_connection() -> anyhow::Result<()> {
        tokio::time::timeout(Duration::from_secs(30), async {
            let (client, _daemon, worker) = test_client(64).await;
            let mut events = client.subscribe_notifications();
            let started = tokio::time::Instant::now();
            let error = client
                .session_prompt(SessionPromptParams {
                    session_id: "sess-1".to_owned(),
                    text: "x".repeat(1024),
                    paths: Vec::new(),
                    prompt_id: None,
                })
                .await
                .expect_err("a peer that does not read must fail the write");
            let elapsed = started.elapsed();
            assert!(
                elapsed >= WRITE_TIMEOUT,
                "closed before the write timeout: {elapsed:?}"
            );
            assert!(
                elapsed < RPC_TIMEOUT,
                "the write timeout must be shorter than the RPC timeout: {elapsed:?}"
            );
            assert!(
                matches!(error, DaemonClientError::Transport { .. }),
                "expected a transport error, got {error:?}"
            );
            let notification = events.recv().await?;
            let DaemonNotification::ConnectionClosed { reason } = notification else {
                anyhow::bail!("expected ConnectionClosed, got {notification:?}");
            };
            assert!(reason.contains("write"), "unexpected reason: {reason}");
            worker.await?;
            anyhow::Ok(())
        })
        .await??;
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn quiet_healthy_connection_stays_open_beyond_the_read_limit() -> anyhow::Result<()> {
        let (client, mut daemon, worker) = test_client(64 * 1024).await;
        let mut events = client.subscribe_notifications();
        let pinger = tokio::spawn(async move {
            let mut heartbeat = tokio::time::interval_at(
                tokio::time::Instant::now() + zaino_protocol::WS_PING_INTERVAL,
                zaino_protocol::WS_PING_INTERVAL,
            );
            for _ in 0..3 {
                heartbeat.tick().await;
                daemon.send(Message::Ping(Vec::new().into())).await?;
            }
            anyhow::Ok(daemon)
        });
        tokio::time::sleep(zaino_protocol::WS_READ_TIMEOUT + zaino_protocol::WS_PING_INTERVAL)
            .await;
        let daemon = pinger.await??;
        tokio::task::yield_now().await;
        assert!(
            events.try_recv().is_err(),
            "a quiet healthy connection must stay open"
        );
        assert!(!worker.is_finished(), "the WebSocket loop must stay open");
        drop(daemon);
        drop(client);
        Ok(())
    }
}
