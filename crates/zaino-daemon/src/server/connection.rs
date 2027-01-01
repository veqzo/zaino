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

    let channel = WebSocket {
        socket: ws_stream,
        read_timeout,
        deadline: Instant::now() + read_timeout,
        heartbeat: tokio::time::interval_at(Instant::now() + ping_interval, ping_interval),
    };
    Box::pin(serve(channel, state, shutdown)).await;
}

pub(super) trait FrameWriter {
    async fn write_frame(&mut self, frame: Frame) -> bool;
    async fn write_notification(&mut self, frame: Frame) -> bool {
        self.write_frame(frame).await
    }
}

pub(super) enum Incoming<T> {
    Text(String),
    Control(T),
}

pub(super) trait Channel: FrameWriter {
    type Control;
    /// Must be cancellation-safe. Control writes run outside the select.
    async fn next_frame(&mut self) -> Option<Incoming<Self::Control>>;
    async fn control(&mut self, event: Self::Control) -> bool;
    async fn close(&mut self);
}

struct WebSocket {
    socket: tokio_tungstenite::WebSocketStream<TcpStream>,
    read_timeout: Duration,
    deadline: Instant,
    heartbeat: tokio::time::Interval,
}

enum Control {
    Send(Message),
    RejectBinary,
}

impl FrameWriter for WebSocket {
    async fn write_frame(&mut self, frame: Frame) -> bool {
        self.socket.write_frame(frame).await
    }
}

impl Channel for WebSocket {
    type Control = Control;

    async fn next_frame(&mut self) -> Option<Incoming<Control>> {
        loop {
            let message = tokio::select! {
                () = tokio::time::sleep_until(self.deadline) => return None,
                _ = self.heartbeat.tick() => return Some(Incoming::Control(Control::Send(Message::Ping(Vec::new().into())))),
                result = self.socket.next() => result?.inspect_err(|err| tracing::debug!(?err, "WebSocket read error")).ok()?,
            };
            self.deadline = Instant::now() + self.read_timeout;
            match message {
                Message::Text(text) => return Some(Incoming::Text(text.to_string())),
                Message::Ping(payload) => {
                    return Some(Incoming::Control(Control::Send(Message::Pong(payload))));
                }
                Message::Binary(_) => return Some(Incoming::Control(Control::RejectBinary)),
                Message::Close(_) => return None,
                Message::Pong(_) | Message::Frame(_) => {}
            }
        }
    }

    async fn control(&mut self, event: Control) -> bool {
        match event {
            Control::Send(message) => send_message(&mut self.socket, message).await,
            Control::RejectBinary => {
                let resp = JsonRpcResponse::err(
                    None,
                    JsonRpcError::invalid_request("binary WebSocket frames are not supported"),
                );
                send_response(self, None, &resp).await
            }
        }
    }

    async fn close(&mut self) {
        close_socket(&mut self.socket).await;
    }
}

/// Serves one authenticated Client with its own cancellation token.
pub(super) async fn serve(
    mut channel: impl Channel,
    state: ServerState,
    shutdown: CancellationToken,
) {
    let _registration = state.connections.register(&shutdown);
    let state = ServerState {
        completions: state.completions.connection(),
        uploads: std::sync::Arc::default(),
        ..state
    };
    let mut notif_rx = state.notifications.subscribe();
    let _usage_demand = state.usage.demand();
    let _connected = state.notifications.connected_client();
    let visibility = state.sessions.client_visibility().await;
    let mut requests = Requests::new(&state, visibility, shutdown.child_token());
    let mut held = VecDeque::new();

    loop {
        let step = async {
            tokio::select! {
                incoming = channel.next_frame() => handle_incoming(incoming, &mut channel, &mut requests).await,
                Some(finished) = requests.tasks.join_next_with_id(), if !requests.tasks.is_empty() => {
                    finish_request(finished, &state, &mut requests, &mut channel, &mut held).await
                }
                notif_res = notif_rx.recv() => {
                    forward_notification(notif_res, &requests, &mut channel, &mut held).await
                }
            }
        };
        let connected = tokio::select! {
            biased;
            () = shutdown.cancelled() => break,
            connected = step => connected,
        };
        if !connected {
            break;
        }
    }
    requests.connection.cancel();
    channel.close().await;
    // Keep the mutation guard until each worker has finished cleanup.
    while requests.tasks.join_next().await.is_some() {}
}

async fn handle_incoming<C: Channel>(
    incoming: Option<Incoming<C::Control>>,
    channel: &mut C,
    requests: &mut Requests,
) -> bool {
    match incoming {
        None => false,
        Some(Incoming::Control(event)) => channel.control(event).await,
        Some(Incoming::Text(text)) => match requests.receive(&text).await {
            Received::Started => true,
            Received::Answer(method, resp) => {
                send_response(channel, method.as_deref(), &resp).await
            }
            Received::Overload => {
                tracing::debug!("Client request queue full");
                false
            }
        },
    }
}

async fn forward_notification<S: FrameWriter>(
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
                && !send_notifications(socket, held, requests.client.capabilities.as_ref()).await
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
                && !send_notifications(socket, held, requests.client.capabilities.as_ref()).await
            {
                return false;
            }
        }
        Err(broadcast::error::RecvError::Closed) => return false,
    }
    true
}

async fn finish_request<S: FrameWriter>(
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
        let response = send_response(socket, method.as_deref(), &resp);
        let sent = if stop {
            stop_after(response, &state.shutdown).await
        } else {
            response.await
        };
        if !sent {
            return false;
        }
    }
    requests.holds_notifications()
        || send_notifications(socket, held, requests.client.capabilities.as_ref()).await
}

/// An accepted stop takes effect even when revocation drops this connection mid-write.
async fn stop_after<T>(
    acknowledgment: impl std::future::Future<Output = T>,
    shutdown: &CancellationToken,
) -> T {
    // Flush the acknowledgment before cancellation closes this socket.
    let _stop = shutdown.clone().drop_guard();
    acknowledgment.await
}

/// Returns `false` when the socket is gone.
async fn send_notifications<S: FrameWriter>(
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
                    if !socket.write_notification(frame).await {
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
    client: handlers::ClientInfo,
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
            client: handlers::ClientInfo::default(),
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
        if self.client.capabilities.is_none() || method != Some(Method::RequestCancel) {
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
pub(crate) fn into_message(frame: Frame) -> Message {
    Message::Text(frame.into_string().into())
}

pub(super) async fn send_response<S: FrameWriter>(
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
    socket.write_frame(frame).await
}

async fn send_message<S: Sink<Message> + Unpin>(socket: &mut S, message: Message) -> bool {
    tokio::time::timeout(WRITE_TIMEOUT, socket.send(message))
        .await
        .is_ok_and(|result| result.is_ok())
}

impl<S: Sink<Message> + Unpin> FrameWriter for S {
    async fn write_frame(&mut self, frame: Frame) -> bool {
        send_message(self, into_message(frame)).await
    }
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
mod tests {
    use super::{CancellationToken, stop_after};

    #[tokio::test]
    async fn accepted_stop_survives_a_dropped_acknowledgment() {
        let shutdown = CancellationToken::new();
        let mut stop = Box::pin(stop_after(std::future::pending::<()>(), &shutdown));
        assert!(futures_util::poll!(&mut stop).is_pending());
        assert!(!shutdown.is_cancelled());
        drop(stop);
        assert!(shutdown.is_cancelled());
    }
}
