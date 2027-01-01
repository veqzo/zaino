use super::{
    CompletePathsDegradedNotification, ConfigChangedNotification, DaemonClientError,
    DaemonNotification, DeserializeOwned, Frame, HashMap, JsonRpcNotification, JsonRpcResponse,
    Message, NOTIFY_COMPLETE_PATHS_DEGRADED, NOTIFY_CONFIG_CHANGED, NOTIFY_LINEUP_CHANGED,
    NOTIFY_LISTS_CHANGED, NOTIFY_PACKAGES_CHANGED, NOTIFY_SCRIPT_OUTPUT, NOTIFY_SESSION_EVENT,
    NOTIFY_SYNC_STATUS_CHANGED, NOTIFY_USAGE_CHANGED, NOTIFY_WORKSPACE_CHANGED, OutboundCommand,
    PackagesChangedNotification, RequestId, ScriptOutputNotification, SessionEventEnvelope,
    SinkExt, StreamExt, SyncStatusChangedNotification, Value, WRITE_TIMEOUT,
    WorkspaceChangedNotification, broadcast, into_message, mpsc, oneshot,
};

type Pending = HashMap<i64, oneshot::Sender<Result<Value, DaemonClientError>>>;
pub(super) async fn run_ws_loop<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    ws_stream: tokio_tungstenite::WebSocketStream<S>,
    mut rx: mpsc::Receiver<OutboundCommand>,
    notif_tx: broadcast::Sender<DaemonNotification>,
) {
    let (mut sink, mut stream) = ws_stream.split();
    let mut pending = Pending::new();

    let mut read_deadline = tokio::time::Instant::now() + zaino_protocol::WS_READ_TIMEOUT;

    let close_reason = loop {
        tokio::select! {
            () = tokio::time::sleep_until(read_deadline) => {
                break Some(format!(
                    "No WebSocket frame from the Daemon within {} seconds",
                    zaino_protocol::WS_READ_TIMEOUT.as_secs()
                ));
            }
            cmd = rx.recv() => {
                match send_command(&mut sink, &mut pending, cmd).await {
                    Ok(std::ops::ControlFlow::Continue(())) => {}
                    Ok(std::ops::ControlFlow::Break(())) => break None,
                    Err(detail) => break Some(detail),
                }
            }
            incoming = stream.next() => {
                match incoming {
                    Some(Ok(frame)) => {
                        read_deadline = tokio::time::Instant::now() + zaino_protocol::WS_READ_TIMEOUT;
                        if let Err(reason) = receive_frame(&mut sink, frame, &mut pending, &notif_tx).await {
                            break Some(reason);
                        }
                    }
                    Some(Err(err)) => {
                        tracing::debug!(error = %err, "WebSocket read error");
                        break Some(err.to_string());
                    }
                    None => {
                        break Some("Daemon closed the WebSocket".to_owned());
                    }
                }
            }
        }
    };

    finish_requests(pending, close_reason.as_deref());
    if let Some(reason) = close_reason {
        drop(notif_tx.send(DaemonNotification::ConnectionClosed { reason }));
    }
}

pub(super) async fn run_relay_loop(
    mut socket: zaino_relay::Client,
    mut rx: mpsc::Receiver<OutboundCommand>,
    notifications: broadcast::Sender<DaemonNotification>,
) {
    let mut pending = Pending::new();
    let reason = loop {
        tokio::select! {
            command = rx.recv() => {
                let frame = match command {
                    Some(OutboundCommand::Request { id, frame, reply }) => {
                        pending.insert(id, reply);
                        frame
                    }
                    Some(OutboundCommand::Cancel { id, stop }) => {
                        drop(pending.remove(&id));
                        let Some(frame) = stop else { continue; };
                        frame
                    }
                    Some(OutboundCommand::Shutdown) | None => return,
                };
                if !matches!(tokio::time::timeout(WRITE_TIMEOUT, socket.send(&frame)).await, Ok(Ok(()))) {
                    break "Relay write failed";
                }
            }
            result = socket.receive() => {
                let Ok(bytes) = result else { break "Relay connection closed"; };
                let Ok(text) = std::str::from_utf8(&bytes) else { break "Invalid Relay response"; };
                handle_text_frame(text, &mut pending, &notifications);
            }
        }
    };
    finish_requests(pending, Some(reason));
    drop(notifications.send(DaemonNotification::ConnectionClosed {
        reason: reason.into(),
    }));
}

async fn send_command<S>(
    sink: &mut S,
    pending: &mut Pending,
    cmd: Option<OutboundCommand>,
) -> Result<std::ops::ControlFlow<()>, String>
where
    S: futures_util::Sink<Message> + Unpin,
    S::Error: std::fmt::Display,
{
    match cmd {
        Some(OutboundCommand::Request { id, frame, reply }) => {
            pending.insert(id, reply);
            if let Err(detail) = send_frame(sink, frame).await {
                fail_request(pending, id, &detail);
                return Err(detail);
            }
        }
        Some(OutboundCommand::Cancel { id, stop }) => {
            cancel_request(sink, pending, id, stop).await?;
        }
        Some(OutboundCommand::Shutdown) | None => {
            drop(tokio::time::timeout(WRITE_TIMEOUT, sink.close()).await);
            return Ok(std::ops::ControlFlow::Break(()));
        }
    }
    Ok(std::ops::ControlFlow::Continue(()))
}

async fn cancel_request<S>(
    sink: &mut S,
    pending: &mut Pending,
    id: i64,
    stop: Option<super::Frame>,
) -> Result<(), String>
where
    S: futures_util::Sink<Message> + Unpin,
    S::Error: std::fmt::Display,
{
    drop(pending.remove(&id));
    if let Some(frame) = stop {
        send_frame(sink, frame).await?;
    }
    Ok(())
}

fn finish_requests(pending: Pending, close_reason: Option<&str>) {
    let detail = close_reason
        .unwrap_or("WebSocket connection closed")
        .to_owned();
    for (_, waiter) in pending {
        drop(waiter.send(Err(DaemonClientError::Transport {
            detail: detail.clone(),
        })));
    }
}

async fn receive_frame<S>(
    sink: &mut S,
    frame: Message,
    pending: &mut Pending,
    notif_tx: &broadcast::Sender<DaemonNotification>,
) -> Result<(), String>
where
    S: futures_util::Sink<Message> + Unpin,
    S::Error: std::fmt::Display,
{
    match frame {
        Message::Text(text) => {
            handle_text_frame(&text, pending, notif_tx);
        }
        Message::Ping(payload) => {
            if let Err(detail) = send_with_timeout(sink, Message::Pong(payload)).await {
                tracing::debug!(error = %detail, "failed to send WebSocket pong");
                return Err(detail);
            }
        }
        Message::Close(frame) => {
            return Err(match frame {
                Some(frame) => format!("{} ({})", frame.reason, frame.code),
                None => "Daemon closed the WebSocket".to_owned(),
            });
        }
        Message::Binary(_) | Message::Pong(_) | Message::Frame(_) => {}
    }
    Ok(())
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
        handle_response(raw, pending);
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

fn fail_request(pending: &mut Pending, id: i64, detail: &str) {
    if let Some(tx) = pending.remove(&id) {
        drop(tx.send(Err(DaemonClientError::Transport {
            detail: detail.to_owned(),
        })));
    }
}

fn handle_response(raw: Value, pending: &mut Pending) {
    let resp = match serde_json::from_value::<JsonRpcResponse>(raw) {
        Ok(resp) => resp,
        Err(err) => {
            tracing::warn!(error = %err, "ignoring invalid JSON-RPC response frame from Daemon");
            return;
        }
    };
    deliver_response(resp, pending);
}

fn deliver_response(resp: JsonRpcResponse, pending: &mut Pending) {
    let Some(RequestId::Number(id)) = resp.id else {
        tracing::debug!(id = ?resp.id, "ignoring response with an unusable request id");
        return;
    };
    let Some(waiter) = pending.remove(&id) else {
        tracing::debug!(id, "ignoring response for an unknown or timed-out request");
        return;
    };
    let outcome = response_result(resp, id);
    drop(waiter.send(outcome));
}

fn response_result(resp: JsonRpcResponse, id: i64) -> Result<Value, DaemonClientError> {
    if let Some(err) = resp.error {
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
    }
}

fn decode<T: DeserializeOwned>(method: &str, params: Value) -> Option<T> {
    serde_json::from_value(params)
        .map_err(|err| {
            tracing::warn!(method = %method, error = %err, "failed to parse Daemon notification");
        })
        .ok()
}

pub(super) fn parse_notification(notif: JsonRpcNotification) -> Option<DaemonNotification> {
    let Some(params) = notif.params else {
        tracing::debug!(method = %notif.method, "ignoring notification without params");
        return None;
    };
    match notif.method.as_str() {
        NOTIFY_CONFIG_CHANGED => decode::<ConfigChangedNotification>(&notif.method, params)
            .map(DaemonNotification::ConfigChanged),
        NOTIFY_SYNC_STATUS_CHANGED => {
            decode::<SyncStatusChangedNotification>(&notif.method, params)
                .map(DaemonNotification::SyncStatusChanged)
        }
        NOTIFY_PACKAGES_CHANGED => decode::<PackagesChangedNotification>(&notif.method, params)
            .map(DaemonNotification::PackagesChanged),
        NOTIFY_LINEUP_CHANGED => Some(DaemonNotification::LineupChanged),
        NOTIFY_USAGE_CHANGED => Some(DaemonNotification::UsageChanged),
        NOTIFY_LISTS_CHANGED => Some(DaemonNotification::ListsChanged),
        NOTIFY_WORKSPACE_CHANGED => decode::<WorkspaceChangedNotification>(&notif.method, params)
            .map(DaemonNotification::WorkspaceChanged),
        NOTIFY_SCRIPT_OUTPUT => decode::<ScriptOutputNotification>(&notif.method, params)
            .map(DaemonNotification::ScriptOutput),
        zaino_protocol::NOTIFY_SESSION_ATTENTION => {
            decode(&notif.method, params).map(DaemonNotification::Attention)
        }
        NOTIFY_SESSION_EVENT => decode::<SessionEventEnvelope>(&notif.method, params)
            .map(DaemonNotification::SessionEvent),
        NOTIFY_COMPLETE_PATHS_DEGRADED => {
            decode::<CompletePathsDegradedNotification>(&notif.method, params)
                .map(DaemonNotification::CompletePathsDegraded)
        }
        zaino_protocol::NOTIFY_TRIGGER_UPDATED
        | zaino_protocol::NOTIFY_TRIGGER_PAUSED
        | zaino_protocol::NOTIFY_TRIGGER_RESUMED
        | zaino_protocol::NOTIFY_TRIGGER_DELETED
        | zaino_protocol::NOTIFY_TRIGGER_RUN_STARTED
        | zaino_protocol::NOTIFY_TRIGGER_RUN_ENDED => {
            decode(&notif.method, params).map(DaemonNotification::TriggerChanged)
        }
        zaino_protocol::NOTIFY_TRIGGER_CREATED => {
            decode(&notif.method, params).map(DaemonNotification::TriggerCreated)
        }
        other => {
            tracing::debug!(method = other, "ignoring unknown Daemon notification");
            None
        }
    }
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

async fn send_frame<S>(sink: &mut S, frame: Frame) -> Result<(), String>
where
    S: futures_util::Sink<Message> + Unpin,
    S::Error: std::fmt::Display,
{
    send_with_timeout(sink, into_message(frame)).await
}

#[test]
fn null_response_completes_unit_call() -> anyhow::Result<()> {
    let (sender, receiver) = oneshot::channel();
    let mut pending = Pending::from([(1, sender)]);
    handle_response(
        serde_json::json!({"jsonrpc": "2.0", "id": 1, "result": null}),
        &mut pending,
    );
    let value = receiver.blocking_recv()??;
    assert!(serde_json::from_value::<String>(value.clone()).is_err());
    Ok(serde_json::from_value::<()>(value)?)
}
