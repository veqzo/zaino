//! Authenticated localhost WebSocket [`DaemonClient`] implementation.

use std::collections::HashMap;
use std::fmt;
use std::io::Read as _;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use zaino_protocol::{
    ClientCapabilities, ConfigChangedNotification, ConfigListParams, ConfigListResult,
    ConfigReadParams, ConfigReadResult, DaemonRestartResult, DaemonStatusResult, InitializeParams,
    InitializeResult, JSONRPC_VERSION, JsonRpcNotification, JsonRpcRequest, JsonRpcResponse,
    METHOD_CONFIG_LIST, METHOD_CONFIG_READ, METHOD_DAEMON_RESTART, METHOD_DAEMON_STATUS,
    METHOD_INITIALIZE, METHOD_SETTINGS_GET, METHOD_SETTINGS_UPDATE, METHOD_SYNC_RUN,
    METHOD_SYNC_STATUS, NOTIFY_CONFIG_CHANGED, NOTIFY_PACKAGES_CHANGED, NOTIFY_SYNC_STATUS_CHANGED,
    PackagesChangedNotification, ProtocolVersion, RequestId, SettingsGetResult,
    SettingsUpdateParams, SyncRunResult, SyncStatusChangedNotification, SyncStatusResult,
};

use super::{ClientFuture, DaemonClient, DaemonClientError, DaemonNotification};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const RPC_TIMEOUT: Duration = Duration::from_secs(10);
const NOTIFICATION_CAPACITY: usize = 128;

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
        payload: String,
        reply: oneshot::Sender<Result<Value, DaemonClientError>>,
    },
    Shutdown,
}

/// Live WebSocket JSON-RPC 2.0 client connected to `zaino-daemon serve`.
pub struct WsDaemonClient {
    addr: SocketAddr,
    next_id: AtomicI64,
    tx: mpsc::Sender<OutboundCommand>,
    notifications: broadcast::Sender<DaemonNotification>,
    io_task: Option<tokio::task::JoinHandle<()>>,
}

impl fmt::Debug for WsDaemonClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WsDaemonClient")
            .field("addr", &self.addr)
            .finish_non_exhaustive()
    }
}

impl Drop for WsDaemonClient {
    fn drop(&mut self) {
        drop(self.tx.try_send(OutboundCommand::Shutdown));
        if let Some(handle) = self.io_task.take() {
            handle.abort();
        }
    }
}

impl WsDaemonClient {
    /// Connects to `ws://<addr>` using the Bearer token from `token_path` and runs `initialize`.
    pub async fn connect_with_token_file(
        addr: SocketAddr,
        token_path: &Path,
    ) -> Result<(Self, InitializeResult), DaemonClientError> {
        let token = read_auth_token(token_path)?;
        Self::connect_with_token(addr, &token).await
    }

    /// Connects to `ws://<addr>` with the given Bearer token and runs `initialize`.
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
        let auth_header =
            format!("Bearer {}", token.trim())
                .parse()
                .map_err(|_| DaemonClientError::Connect {
                    url: url.clone(),
                    detail: "invalid Bearer authorization header".to_owned(),
                })?;
        req.headers_mut()
            .insert(http::header::AUTHORIZATION, auth_header);

        let (ws_stream, _) = tokio::time::timeout(CONNECT_TIMEOUT, connect_async(req))
            .await
            .map_err(|_| DaemonClientError::Timeout {
                operation: "websocket.connect".to_owned(),
            })?
            .map_err(|err| match err {
                tokio_tungstenite::tungstenite::Error::Io(source) => DaemonClientError::ConnectIo {
                    url: url.clone(),
                    source,
                },
                other => DaemonClientError::Connect {
                    url: url.clone(),
                    detail: other.to_string(),
                },
            })?;

        let (tx, rx) = mpsc::channel::<OutboundCommand>(64);
        let (notif_tx, _) = broadcast::channel::<DaemonNotification>(NOTIFICATION_CAPACITY);
        let notif_tx_bg = notif_tx.clone();
        let io_task = tokio::spawn(run_ws_loop(ws_stream, rx, notif_tx_bg));

        let client = Self {
            addr,
            next_id: AtomicI64::new(1),
            tx,
            notifications: notif_tx,
            io_task: Some(io_task),
        };

        let init = client.initialize().await?;
        Ok((client, init))
    }

    /// Returns the Daemon socket address this client is connected to.
    pub const fn addr(&self) -> SocketAddr {
        self.addr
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
        let (reply_tx, reply_rx) = oneshot::channel();

        self.tx
            .send(OutboundCommand::Request {
                id,
                payload,
                reply: reply_tx,
            })
            .await
            .map_err(|_| DaemonClientError::Transport {
                detail: "WebSocket client loop is closed".to_owned(),
            })?;

        let value = tokio::time::timeout(RPC_TIMEOUT, reply_rx)
            .await
            .map_err(|_| DaemonClientError::Timeout {
                operation: method.to_owned(),
            })?
            .map_err(|_| DaemonClientError::Transport {
                detail: "WebSocket connection closed before RPC response".to_owned(),
            })??;

        Ok(serde_json::from_value(value)?)
    }
}

impl DaemonClient for WsDaemonClient {
    fn initialize(&self) -> ClientFuture<'_, InitializeResult> {
        Box::pin(async move {
            let params = InitializeParams {
                protocol_version: ProtocolVersion::CURRENT,
                client_name: "zaino".to_owned(),
                client_version: env!("CARGO_PKG_VERSION").to_owned(),
                capabilities: ClientCapabilities {
                    live_notifications: true,
                },
            };
            self.call(METHOD_INITIALIZE, Some(&params)).await
        })
    }

    fn daemon_status(&self) -> ClientFuture<'_, DaemonStatusResult> {
        Box::pin(async move { self.call::<(), _>(METHOD_DAEMON_STATUS, None).await })
    }

    fn daemon_restart(&self) -> ClientFuture<'_, DaemonRestartResult> {
        Box::pin(async move { self.call::<(), _>(METHOD_DAEMON_RESTART, None).await })
    }

    fn config_list(&self, params: ConfigListParams) -> ClientFuture<'_, ConfigListResult> {
        Box::pin(async move { self.call(METHOD_CONFIG_LIST, Some(&params)).await })
    }

    fn config_read(&self, params: ConfigReadParams) -> ClientFuture<'_, ConfigReadResult> {
        Box::pin(async move { self.call(METHOD_CONFIG_READ, Some(&params)).await })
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

    fn subscribe_notifications(&self) -> broadcast::Receiver<DaemonNotification> {
        self.notifications.subscribe()
    }
}

type WsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn run_ws_loop(
    ws_stream: WsStream,
    mut rx: mpsc::Receiver<OutboundCommand>,
    notif_tx: broadcast::Sender<DaemonNotification>,
) {
    let (mut sink, mut stream) = ws_stream.split();
    let mut pending: HashMap<i64, oneshot::Sender<Result<Value, DaemonClientError>>> =
        HashMap::new();
    let mut close_reason = None;
    let mut requested_shutdown = false;

    loop {
        tokio::select! {
            cmd = rx.recv() => {
                match cmd {
                    Some(OutboundCommand::Request { id, payload, reply }) => {
                        pending.insert(id, reply);
                        if let Err(err) = sink.send(Message::Text(payload.into())).await {
                            if let Some(tx) = pending.remove(&id) {
                                drop(tx.send(Err(DaemonClientError::Transport {
                                    detail: err.to_string(),
                                })));
                            }
                            close_reason = Some(err.to_string());
                            break;
                        }
                    }
                    Some(OutboundCommand::Shutdown) | None => {
                        requested_shutdown = true;
                        drop(sink.close().await);
                        break;
                    }
                }
            }
            incoming = stream.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        handle_text_frame(&text, &mut pending, &notif_tx);
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if let Err(err) = sink.send(Message::Pong(payload)).await {
                            tracing::debug!(error = %err, "failed to send WebSocket pong");
                            close_reason = Some(err.to_string());
                            break;
                        }
                    }
                    Some(Ok(Message::Close(frame))) => {
                        close_reason = Some(match frame {
                            Some(frame) => format!("{} ({})", frame.reason, frame.code),
                            None => "Daemon closed the WebSocket".to_owned(),
                        });
                        break;
                    }
                    None => {
                        close_reason = Some("Daemon closed the WebSocket".to_owned());
                        break;
                    }
                    Some(Ok(Message::Binary(_) | Message::Pong(_) | Message::Frame(_))) => {}
                    Some(Err(err)) => {
                        tracing::debug!(error = %err, "WebSocket read error");
                        close_reason = Some(err.to_string());
                        break;
                    }
                }
            }
        }
    }

    for (_, waiter) in pending {
        drop(waiter.send(Err(DaemonClientError::Transport {
            detail: "WebSocket connection closed".to_owned(),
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
        let Ok(resp) = serde_json::from_value::<JsonRpcResponse>(raw) else {
            tracing::warn!("ignoring invalid JSON-RPC response frame from Daemon");
            return;
        };
        if let Some(RequestId::Number(id)) = resp.id
            && let Some(waiter) = pending.remove(&id)
        {
            let outcome = if let Some(err) = resp.error {
                Err(DaemonClientError::Rpc {
                    code: err.code,
                    message: err.message,
                })
            } else if let Some(result) = resp.result {
                Ok(result)
            } else {
                Err(DaemonClientError::MissingResult {
                    method: format!("id:{id}"),
                })
            };
            drop(waiter.send(outcome));
        }
        return;
    }

    if let Ok(notif) = serde_json::from_value::<JsonRpcNotification>(raw)
        && let Some(parsed) = parse_notification(notif)
    {
        drop(notif_tx.send(parsed));
    }
}

fn parse_notification(notif: JsonRpcNotification) -> Option<DaemonNotification> {
    let params = notif.params?;
    match notif.method.as_str() {
        NOTIFY_CONFIG_CHANGED => serde_json::from_value::<ConfigChangedNotification>(params)
            .ok()
            .map(DaemonNotification::ConfigChanged),
        NOTIFY_SYNC_STATUS_CHANGED => {
            serde_json::from_value::<SyncStatusChangedNotification>(params)
                .ok()
                .map(DaemonNotification::SyncStatusChanged)
        }
        NOTIFY_PACKAGES_CHANGED => serde_json::from_value::<PackagesChangedNotification>(params)
            .ok()
            .map(DaemonNotification::PackagesChanged),
        _ => None,
    }
}

/// Shared trait-object handle for UI state and tests.
pub type SharedDaemonClient = Arc<dyn DaemonClient>;

#[cfg(test)]
mod tests {
    use super::read_auth_token;
    use crate::daemon_client::DaemonClientError;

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
