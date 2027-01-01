//! Authenticated localhost WebSocket [`DaemonClient`] implementation.

mod connection;
mod requests;
mod triggers;
use super::cancel_frame;
use connection::run_ws_loop;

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

use super::ssh::SshProcess;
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
    EffectiveComputeResult, Frame, InitializeParams, InitializeResult, JSONRPC_VERSION,
    JsonRpcNotification, JsonRpcRequest, JsonRpcResponse, METHOD_CONFIG_ADOPT,
    METHOD_CONFIG_ADOPT_INTO_SOURCE, METHOD_CONFIG_IMPORT_FILE, METHOD_CONFIG_LIST,
    METHOD_CONFIG_READ, METHOD_CONFIG_REGENERATE, METHOD_DAEMON_RESTART, METHOD_DAEMON_SHUTDOWN,
    METHOD_DAEMON_STATUS, METHOD_DIRECTORIES_SUGGEST, METHOD_EFFECTIVE_COMPUTE, METHOD_INITIALIZE,
    METHOD_PACKAGES_ADD, METHOD_PACKAGES_CHECK_UPDATES, METHOD_PACKAGES_DISCOVER,
    METHOD_PACKAGES_LIST, METHOD_PACKAGES_REMOVE, METHOD_PACKAGES_UPDATE, METHOD_SESSION_ARCHIVE,
    METHOD_SESSION_CANCEL, METHOD_SESSION_CREATE, METHOD_SESSION_GET, METHOD_SESSION_LIST,
    METHOD_SESSION_PERMISSION, METHOD_SESSION_PROGRESS_REFRESH, METHOD_SESSION_PROGRESS_SHOWN,
    METHOD_SESSION_PROMPT, METHOD_SESSION_SET_MODE, METHOD_SESSION_SET_MODEL,
    METHOD_SESSION_SUBSCRIBE, METHOD_SETTINGS_GET, METHOD_SETTINGS_UPDATE, METHOD_SYNC_RUN,
    METHOD_SYNC_STATUS, METHOD_WORKSPACE_ADD, METHOD_WORKSPACE_ARCHIVE,
    METHOD_WORKSPACE_CANCEL_OPERATION, METHOD_WORKSPACE_LIST, NOTIFY_COMPLETE_PATHS_DEGRADED,
    NOTIFY_CONFIG_CHANGED, NOTIFY_PACKAGES_CHANGED, NOTIFY_SCRIPT_OUTPUT, NOTIFY_SESSION_EVENT,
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
    LineupActivateParams, LineupListResult, LineupUpdateParams, METHOD_LINEUP_ACTIVATE,
    METHOD_LINEUP_LIST, METHOD_LINEUP_UPDATE, METHOD_USAGE_GET, METHOD_USAGE_REFRESH,
    NOTIFY_LINEUP_CHANGED, NOTIFY_LISTS_CHANGED, NOTIFY_USAGE_CHANGED, UsageGetResult,
    UsageRefreshParams,
};

use super::{ClientFuture, DaemonClient, DaemonClientError, DaemonNotification};
use crate::stderr_tail::{MAX_STDOUT_PREFIX_BYTES, StderrTail, stdout_text_before_frame};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a WebSocket write may block before the connection closes.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long to wait for the SSH stderr reader to drain after initialization fails.
const STDERR_DRAIN_TIMEOUT: Duration = Duration::from_secs(1);
/// How long to wait for buffered SSH stdout when initialization fails.
const STDOUT_READ_TIMEOUT: Duration = Duration::from_millis(100);
const NOTIFICATION_CAPACITY: usize = 128;
const SSH_BRIDGE_INIT_FAILED: &str = "SSH Bridge failed to initialize. Check SSH authentication and the host key. Interactive prompts are disabled.";
const SSH_BRIDGE_HANDSHAKE_TIMEOUT: &str = "SSH Bridge handshake timed out before `initialize` completed. Interactive prompts are disabled.";

/// WebSocket settings shared by both Client connection paths.
fn ws_config() -> WebSocketConfig {
    let limits = zaino_protocol::receiver_limits();
    WebSocketConfig::default()
        .max_message_size(Some(limits.max_message_size))
        .max_frame_size(Some(limits.max_frame_size))
}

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

enum OutboundCommand {
    Request {
        id: i64,
        frame: Frame,
        reply: oneshot::Sender<Result<Value, DaemonClientError>>,
    },
    Cancel {
        id: i64,
        /// The wire frame that tells the Daemon to stop the request.
        stop: Option<Frame>,
    },
    Shutdown,
}

pub(crate) enum RemoteCleanup {
    SshBridge(SshProcess),
    Relay(tokio::task::JoinHandle<()>),
}

impl RemoteCleanup {
    pub(crate) async fn stop(self) {
        match self {
            Self::SshBridge(process) => process.stop().await,
            Self::Relay(worker) => {
                worker.abort();
                drop(worker.await);
            }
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
    pub(crate) cleanup: Option<RemoteCleanup>,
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
        self.cleanup.as_ref().and_then(|cleanup| match cleanup {
            RemoteCleanup::SshBridge(ssh) => ssh.pid,
            RemoteCleanup::Relay(_) => None,
        })
    }
}

impl Drop for WsDaemonClient {
    fn drop(&mut self) {
        drop(self.cleanup.take());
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

        let ws_config = ws_config();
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
        if super::ssh::validate_ssh_destination(destination).is_err() {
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
        let config = ws_config();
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
            cleanup: ssh.map(RemoteCleanup::SshBridge),
            next_id: AtomicI64::new(1),
            tx,
            notifications: notif_tx,
        };

        let init = client.initialize().await?;
        Ok((client, init))
    }
}

impl DaemonClient for WsDaemonClient {
    fn report_focus(&self, focused: bool) -> ClientFuture<'_, ()> {
        Box::pin(async move {
            let params = zaino_protocol::ClientFocusParams { focused };
            let _: bool = self
                .call(zaino_protocol::METHOD_CLIENT_FOCUS, Some(&params))
                .await?;
            Ok(())
        })
    }

    fn initialize(&self) -> ClientFuture<'_, InitializeResult> {
        Box::pin(async move {
            let mut nonce = [0; 32];
            getrandom::fill(&mut nonce).map_err(DaemonClientError::AuthNonce)?;
            let params = InitializeParams {
                protocol_version: ProtocolVersion::CURRENT,
                nonce: Some(nonce),
                client_name: {
                    let host = gethostname::gethostname();
                    let name = zaino_protocol::ClientName::new(&host.to_string_lossy());
                    if name.as_str().trim().is_empty() {
                        zaino_protocol::ClientName::new("zaino")
                    } else {
                        name
                    }
                },
                client_version: env!("CARGO_PKG_VERSION").to_owned(),
                capabilities: ClientCapabilities {
                    session_progress: true,
                    agent_images: true,
                    rich_views: true,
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

    fn relay_manage(
        &self,
        action: zaino_protocol::relay::RelayAction,
    ) -> ClientFuture<'_, zaino_protocol::relay::RelaySettings> {
        Box::pin(async move {
            self.call(zaino_protocol::METHOD_RELAY_MANAGE, Some(&action))
                .await
        })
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

    fn lineup_update(&self, params: LineupUpdateParams) -> ClientFuture<'_, LineupListResult> {
        Box::pin(async move { self.call(METHOD_LINEUP_UPDATE, Some(&params)).await })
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

    fn session_upload(
        &self,
        chunk: zaino_protocol::upload::Chunk,
    ) -> ClientFuture<'_, zaino_protocol::upload::Receipt> {
        Box::pin(async move {
            self.call(zaino_protocol::METHOD_SESSION_UPLOAD, Some(&chunk))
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

    fn session_image_read(
        &self,
        p: zaino_protocol::SessionImageReadParams,
    ) -> ClientFuture<'_, zaino_protocol::SessionImageReadResult> {
        Box::pin(async move {
            self.call(zaino_protocol::METHOD_SESSION_IMAGE_READ, Some(&p))
                .await
        })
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

    fn heartbeat_list(&self) -> ClientFuture<'_, Vec<zaino_protocol::Heartbeat>> {
        self.call_heartbeat_list()
    }
    fn heartbeat_create(
        &self,
        p: zaino_protocol::HeartbeatCreate,
    ) -> ClientFuture<'_, zaino_protocol::Heartbeat> {
        self.call_heartbeat_create(p)
    }
    fn heartbeat_update(
        &self,
        p: zaino_protocol::TriggerUpdate<zaino_protocol::HeartbeatCreate>,
    ) -> ClientFuture<'_, zaino_protocol::Heartbeat> {
        self.call_heartbeat_update(p)
    }
    fn schedule_list(&self) -> ClientFuture<'_, Vec<zaino_protocol::Schedule>> {
        self.call_schedule_list()
    }
    fn schedule_create(
        &self,
        p: zaino_protocol::ScheduleCreate,
    ) -> ClientFuture<'_, zaino_protocol::Schedule> {
        self.call_schedule_create(p)
    }
    fn schedule_update(
        &self,
        p: zaino_protocol::TriggerUpdate<zaino_protocol::ScheduleCreate>,
    ) -> ClientFuture<'_, zaino_protocol::Schedule> {
        self.call_schedule_update(p)
    }
    fn schedule_request_list(&self) -> ClientFuture<'_, Vec<zaino_protocol::ScheduleRequest>> {
        self.call_schedule_request_list()
    }
    fn schedule_request_approve(
        &self,
        p: zaino_protocol::ScheduleRequestApprove,
    ) -> ClientFuture<'_, zaino_protocol::Schedule> {
        self.call_schedule_request_approve(p)
    }
    fn schedule_request_deny(&self, id: String) -> ClientFuture<'_, ()> {
        self.call_schedule_request_deny(id)
    }
    fn pr_watch_list(&self) -> ClientFuture<'_, Vec<zaino_protocol::PrWatch>> {
        self.call_pr_watch_list()
    }
    fn pr_watch_create(
        &self,
        p: zaino_protocol::PrWatchCreate,
    ) -> ClientFuture<'_, zaino_protocol::PrWatch> {
        self.call_pr_watch_create(p)
    }
    fn pr_watch_update(
        &self,
        p: zaino_protocol::TriggerUpdate<zaino_protocol::PrWatchCreate>,
    ) -> ClientFuture<'_, zaino_protocol::PrWatch> {
        self.call_pr_watch_update(p)
    }
    fn trigger_action(
        &self,
        k: super::TriggerKind,
        id: String,
        a: super::TriggerAction,
    ) -> ClientFuture<'_, ()> {
        self.call_trigger_action(k, id, a)
    }
    fn trigger_history(
        &self,
        k: super::TriggerKind,
        id: String,
    ) -> ClientFuture<'_, Vec<zaino_protocol::HeartbeatRun>> {
        self.call_trigger_history(k, id)
    }

    fn subscribe_notifications(&self) -> broadcast::Receiver<DaemonNotification> {
        self.notifications.subscribe()
    }
}

/// Converts a size-checked protocol frame into a WebSocket text message.
///
/// This is the only place in the Client that constructs [`Message::Text`].
fn into_message(frame: Frame) -> Message {
    Message::Text(frame.into_string().into())
}

#[cfg(test)]
mod tests {
    use super::read_auth_token;

    #[test]
    fn a_list_announcement_reaches_the_client() {
        let parsed =
            super::connection::parse_notification(zaino_protocol::JsonRpcNotification::new(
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
            cleanup: None,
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
            cleanup: None,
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
                    attachments: Vec::new(),
                    mode: zaino_protocol::PromptMode::Immediate,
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
                elapsed
                    < zaino_protocol::method_rule(zaino_protocol::METHOD_SESSION_PROMPT)
                        .expect("prompt rule")
                        .client_timeout(),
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

#[cfg(test)]
#[tokio::test]
async fn relay_queue_refuses_new_request_and_keeps_first() -> anyhow::Result<()> {
    let (tx, mut rx) = mpsc::channel(1);
    let client = WsDaemonClient {
        endpoint: "relay:test".into(),
        auth: None,
        cleanup: None,
        next_id: AtomicI64::new(1),
        tx,
        notifications: broadcast::channel(1).0,
    };
    let mut first = client.initialize();
    assert!(futures_util::poll!(&mut first).is_pending());
    let mut second = client.initialize();
    assert!(matches!(
        futures_util::poll!(&mut second),
        Poll::Ready(Err(DaemonClientError::QueueFull))
    ));
    let Some(OutboundCommand::Request { id: 1, frame, .. }) = rx.recv().await else {
        anyhow::bail!("missing initialize")
    };
    let request: Value = serde_json::from_str(&frame.into_string())?;
    let host = gethostname::gethostname();
    let name = zaino_protocol::ClientName::new(&host.to_string_lossy());
    assert_eq!(
        request["params"]["client_name"],
        if name.as_str().trim().is_empty() {
            "zaino"
        } else {
            name.as_str()
        }
    );
    Ok(())
}
