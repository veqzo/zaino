use super::{
    CancellationToken, Duration, ErrorResponse, Frame, HANDSHAKE_TIMEOUT, HashMap, Id, Instant,
    JoinSet, JsonRpcError, JsonRpcRequest, JsonRpcResponse, MAX_FRAME_SIZE_BYTES,
    MAX_HELD_NOTIFICATIONS, MAX_OPEN_REQUESTS, Message, Method, NOTIFY_LISTS_CHANGED, Order,
    Outgoing, Request, RequestId, Response, ServerState, Sink, SinkExt, SocketAddr, StreamExt,
    TcpStream, VecDeque, WRITE_TIMEOUT, accept_hdr_async_with_config, broadcast, dispatch_request,
    handlers, validate_upgrade_request, ws_config,
};
async fn upgrade(
    stream: TcpStream,
    local_addr: SocketAddr,
    state: &ServerState,
    shutdown: &CancellationToken,
) -> Option<tokio_tungstenite::WebSocketStream<TcpStream>> {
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
        () = shutdown.cancelled() => return None,
        res = tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake_fut) => match res {
            Ok(Ok(ws)) => ws,
            Ok(Err(err)) => {
                tracing::debug!(?err, "rejected WebSocket upgrade");
                return None;
            }
            Err(_elapsed) => {
                tracing::debug!("WebSocket upgrade timed out");
                return None;
            }
        }
    };
    Some(ws_stream)
}

pub(super) async fn handle_connection(
    stream: TcpStream,
    local_addr: SocketAddr,
    state: ServerState,
    shutdown: CancellationToken,
    ping_interval: Duration,
    read_timeout: Duration,
) {
    let Some(ws_stream) = upgrade(stream, local_addr, &state, &shutdown).await else {
        return;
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
        let connected = tokio::select! {
            () = shutdown.cancelled() => break,
            () = &mut read_deadline => break,
            _ = heartbeat.tick() => {
                send_message(&mut ws_tx, Message::Ping(Vec::new().into())).await
            }
            maybe_msg = ws_rx.next() => {
                receive_frame(maybe_msg, read_deadline.as_mut(), read_timeout, &mut requests, &mut ws_tx).await
            }
            Some(finished) = requests.tasks.join_next_with_id(), if !requests.tasks.is_empty() => {
                finish_request(finished, &state, &mut requests, &mut ws_tx, &mut held).await
            }
            notif_res = notif_rx.recv() => {
                forward_notification(notif_res, &requests, &mut ws_tx, &mut held).await
            }
        };
        if !connected {
            break;
        }
    }
    requests.connection.cancel();
    close_socket(&mut ws_tx).await;
    // Keep the mutation guard until each worker has finished cleanup.
    while requests.tasks.join_next().await.is_some() {}
}

async fn receive_frame<S: Sink<Message> + Unpin>(
    maybe_msg: Option<Result<Message, tokio_tungstenite::tungstenite::Error>>,
    mut read_deadline: std::pin::Pin<&mut tokio::time::Sleep>,
    read_timeout: Duration,
    requests: &mut Requests,
    socket: &mut S,
) -> bool {
    let Some(msg_res) = maybe_msg else {
        return false;
    };
    let msg = match msg_res {
        Ok(m) => m,
        Err(err) => {
            tracing::debug!(?err, "WebSocket read error");
            return false;
        }
    };
    read_deadline.as_mut().reset(Instant::now() + read_timeout);
    handle_message(msg, requests, socket).await
}

async fn handle_message<S: Sink<Message> + Unpin>(
    msg: Message,
    requests: &mut Requests,
    socket: &mut S,
) -> bool {
    match msg {
        Message::Text(text) => match requests.receive(text.as_ref()).await {
            Received::Started => {}
            Received::Answer(method, resp) => {
                if !send_response(socket, method.as_deref(), &resp).await {
                    return false;
                }
            }
            Received::Overload => {
                tracing::debug!("WebSocket request queue full");
                return false;
            }
        },
        Message::Binary(_) => {
            let resp = JsonRpcResponse::err(
                None,
                JsonRpcError::invalid_request("binary WebSocket frames are not supported"),
            );
            if !send_response(socket, None, &resp).await {
                return false;
            }
        }
        Message::Ping(payload) => {
            if !send_message(socket, Message::Pong(payload)).await {
                return false;
            }
        }
        Message::Pong(_) | Message::Frame(_) => {}
        Message::Close(_) => return false,
    }
    true
}

async fn forward_notification<S: Sink<Message> + Unpin>(
    notif_res: Result<Outgoing, broadcast::error::RecvError>,
    requests: &Requests,
    socket: &mut S,
    held: &mut VecDeque<Outgoing>,
) -> bool {
    match notif_res {
        Ok(notif)
            if requests
                .attention
                .as_ref()
                .is_some_and(|client| client.accepts(&notif)) =>
        {
            held.push_back(notif);
            if (held.len() >= MAX_HELD_NOTIFICATIONS || !requests.holds_notifications())
                && !send_notifications(socket, held, requests.client.as_ref()).await
            {
                return false;
            }
        }
        Ok(_) => {}
        Err(broadcast::error::RecvError::Lagged(skipped)) => {
            tracing::warn!(skipped, "notification receiver lagged");
            // The missed ones can have announced a list change.
            held.push_back(Outgoing::lists_changed());
            if !requests.holds_notifications()
                && !send_notifications(socket, held, requests.client.as_ref()).await
            {
                return false;
            }
        }
        Err(broadcast::error::RecvError::Closed) => return false,
    }
    true
}

async fn finish_request<S: Sink<Message> + Unpin>(
    finished: Result<(Id, Outcome), tokio::task::JoinError>,
    state: &ServerState,
    requests: &mut Requests,
    socket: &mut S,
    held: &mut VecDeque<Outgoing>,
) -> bool {
    let Some((method, resp, stop)) = requests.finish(finished) else {
        return false;
    };
    if let Some(resp) = resp {
        let sent = send_response(socket, method.as_deref(), &resp).await;
        // Flush the acknowledgment before cancellation closes this socket.
        if stop {
            state.shutdown.cancel();
        }
        if !sent {
            return false;
        }
    }
    requests.holds_notifications()
        || send_notifications(socket, held, requests.client.as_ref()).await
}

/// Returns `false` when the socket is gone.
async fn send_notifications<S: Sink<Message> + Unpin>(
    socket: &mut S,
    held: &mut VecDeque<Outgoing>,
    client: Option<&zaino_protocol::ClientCapabilities>,
) -> bool {
    let adapt = (!client.is_some_and(|c| c.session_progress && c.agent_images && c.rich_views))
        .then_some(|event: &mut serde_json::Value| {
            handlers::session::adapt_session_event(client, event);
        });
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
    attention: Option<crate::notify::AttentionClient>,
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
            attention: None,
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
        // Apply connection state in wire order before starting any later request.
        if matches!(method, Some(Method::Initialize | Method::ClientFocus)) {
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
            let Some((resp, _)) = outcome else {
                return Received::Started;
            };
            if method == Some(Method::Initialize) && resp.error.is_none() {
                self.attention
                    .get_or_insert_with(|| self.state.notifications.initialized_client());
            } else if method == Some(Method::ClientFocus)
                && resp.result == Some(serde_json::Value::Bool(true))
                && let Some(client) = &self.attention
            {
                client.focus();
            }
            return Received::Answer(Some(name), Box::new(resp));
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

pub(super) async fn send_response<S: Sink<Message> + Unpin>(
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
