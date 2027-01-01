//! Relay server and connection API for opaque Noise records.
/// Relay transport, registration and pairing failures.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Invalid endpoint, registration, pairing or route state.
    #[error("{0}")]
    Protocol(&'static str),
    /// The Daemon has no available Client routes.
    #[error("daemon busy")]
    Busy,
    /// A failed key check or a rejected Client requires manual recovery.
    #[error("{0}")]
    Refused(&'static str),
    /// Socket I/O failed.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// A WebSocket operation failed.
    #[error(transparent)]
    Socket(Box<tokio_tungstenite::tungstenite::Error>),
    /// A handshake or route deadline expired.
    #[error(transparent)]
    Timeout(#[from] tokio::time::error::Elapsed),
    /// Invalid fixed-width wire field.
    #[error(transparent)]
    Width(#[from] std::array::TryFromSliceError),
    /// The OS random source failed.
    #[error(transparent)]
    Random(#[from] getrandom::Error),
    /// Invalid invitation encoding.
    #[error(transparent)]
    Encoding(#[from] base64::DecodeError),
    /// Pairing serialization failed.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    /// Noise rejected a handshake or record.
    #[error(transparent)]
    Noise(#[from] zaino_protocol::noise::Rejected),
}

impl From<tokio_tungstenite::tungstenite::Error> for Error {
    fn from(error: tokio_tungstenite::tungstenite::Error) -> Self {
        Self::Socket(Box::new(error))
    }
}

type Result<T> = std::result::Result<T, Error>;

macro_rules! ensure {
    ($condition:expr,$message:expr) => {
        if !$condition {
            return Err(Error::Protocol($message));
        }
    };
    ($condition:expr) => {
        ensure!(
            $condition,
            concat!("Condition failed: ", stringify!($condition))
        )
    };
}
mod client;
mod socket;
pub use client::{Client, Pairing, open, validate_endpoint, validate_url};
use futures_util::{SinkExt, StreamExt};
use ring::signature::{Ed25519KeyPair, KeyPair};
use rustls as _; // Enable the ring provider for standalone WSS connections.
use socket::Controls;
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{Mutex, OwnedSemaphorePermit, Semaphore, mpsc},
    time::{Instant, timeout, timeout_at},
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, accept_async_with_config, connect_async_with_config,
    tungstenite::Message, tungstenite::protocol::WebSocketConfig,
};
use zaino_protocol::relay::{ClientId, Event, decode, encode};

const DEADLINE: Duration = Duration::from_secs(8);
const IDLE: Duration = Duration::from_secs(30);
const PING: Duration = Duration::from_secs(10);

/// Spread Relay retries over the upper half of the current backoff window.
#[must_use]
pub fn retry_delay(window: Duration) -> Duration {
    let fraction = getrandom::u32().unwrap_or(u32::MAX);
    window / 2 + (window / 2).mul_f64(f64::from(fraction) / f64::from(u32::MAX))
}
/// Public registration key, encoded as raw bytes in pairing metadata.
#[derive(Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct DaemonId([u8; 32]);

impl DaemonId {
    /// Read the address from pairing metadata.
    #[must_use]
    pub fn from_public_key(key: [u8; 32]) -> Self {
        Self(key)
    }
    /// Return the registration public key.
    #[must_use]
    pub fn bytes(self) -> [u8; 32] {
        self.0
    }
}

/// Derive a separate signing identity from persistent private key material.
pub fn identity(private: &[u8; 32]) -> Result<Ed25519KeyPair> {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, private);
    let seed = ring::hmac::sign(&key, b"zaino relay signing key v1");
    Ed25519KeyPair::from_seed_unchecked(seed.as_ref())
        .map_err(|_| Error::Protocol("invalid signing key"))
}

/// An authenticated route.
pub struct Connection {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    id: DaemonId,
    client: ClientId,
    last_read: Instant,
}

const ABORT_ROUTE: &[u8] = &[2];

impl Connection {
    /// Discard both queues and disconnect a revoked Client without a graceful drain.
    /// Wait for the matching `Event::Aborted` before reporting completion.
    /// Zero requests confirmation when there are no known routes for a key.
    pub async fn abort_client(&mut self, client: ClientId) -> Result<()> {
        self.send(0, &encode(client, ABORT_ROUTE)).await
    }

    /// Address for pairing.
    #[must_use]
    pub fn id(&self) -> DaemonId {
        self.id
    }
    /// Assigned address, zero for Daemons.
    #[must_use]
    pub fn client_id(&self) -> ClientId {
        self.client
    }
    /// Send a record to or from a Client.
    pub async fn send(&mut self, client: ClientId, data: &[u8]) -> Result<()> {
        self.socket
            .send(Message::binary(encode(client, data)))
            .await?;
        Ok(())
    }
    /// Receive the next record, skipping lifecycle events.
    pub async fn recv(&mut self) -> Result<(ClientId, Vec<u8>)> {
        loop {
            if let Event::Record(id, data) = self.recv_event().await? {
                return Ok((id, data));
            }
        }
    }
    /// Receive the next lifecycle event or opaque record in route order.
    pub async fn recv_event(&mut self) -> Result<Event> {
        loop {
            let msg = timeout_at(self.last_read + IDLE, self.socket.next())
                .await?
                .ok_or(Error::Protocol("route closed"))??;
            self.last_read = Instant::now();
            match msg {
                Message::Binary(data) => {
                    return Event::from_frame(&data).ok_or(Error::Protocol("invalid envelope"));
                }
                Message::Ping(_) | Message::Pong(_) => {}
                _ => return Err(Error::Protocol("route closed")),
            }
        }
    }
}

async fn binary<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
) -> Result<Vec<u8>> {
    let mut controls = Controls::default();
    loop {
        match socket
            .next()
            .await
            .ok_or(Error::Protocol("route closed"))??
        {
            Message::Binary(data) => return Ok(data.to_vec()),
            Message::Ping(_) | Message::Pong(_) => controls.record()?,
            _ => return Err(Error::Protocol("expected binary message")),
        }
    }
}

/// Register the Daemon.
pub async fn connect_daemon(
    url: &str,
    token: Option<&str>,
    key: &Ed25519KeyPair,
) -> Result<Connection> {
    let id = DaemonId(key.public_key().as_ref().try_into()?);
    timeout(DEADLINE, connect(url, token, id, Some(key))).await?
}
/// Attach to a registered Daemon.
pub async fn connect_client(url: &str, token: Option<&str>, id: DaemonId) -> Result<Connection> {
    timeout(DEADLINE, connect(url, token, id, None)).await?
}
fn registration_proof(url: &str, challenge: &[u8]) -> Vec<u8> {
    [
        b"zaino/relay/registration/v1\0".as_slice(),
        url.as_bytes(),
        challenge,
    ]
    .concat()
}

async fn connect(
    url: &str,
    token: Option<&str>,
    id: DaemonId,
    key: Option<&Ed25519KeyPair>,
) -> Result<Connection> {
    validate_endpoint(url, token)?;
    let (mut socket, _) = connect_async_with_config(url, None, true).await?;
    let mut hello = vec![u8::from(key.is_some())];
    hello.extend(id.0);
    hello.extend(token.unwrap_or_default().as_bytes());
    socket.send(Message::binary(hello)).await?;
    if let Some(key) = key {
        let challenge = binary(&mut socket).await?;
        ensure!(challenge.len() == 32);
        socket
            .send(Message::binary(
                key.sign(&registration_proof(url, &challenge))
                    .as_ref()
                    .to_vec(),
            ))
            .await?;
    }
    let reply = binary(&mut socket).await?;
    if reply == b"daemon busy" {
        return Err(Error::Busy);
    }
    let client = u64::from_be_bytes(reply.as_slice().try_into()?);
    Ok(Connection {
        socket,
        id,
        client,
        last_read: Instant::now(),
    })
}

struct RecordPermit {
    _record: OwnedSemaphorePermit,
    _local: OwnedSemaphorePermit,
    _global: Option<OwnedSemaphorePermit>,
}

struct Direction {
    records: Arc<Semaphore>,
    reserved: Arc<Semaphore>,
}

impl Direction {
    fn new() -> Self {
        Self {
            records: Arc::new(Semaphore::new(128)),
            reserved: Arc::new(Semaphore::new(512 * 1024)),
        }
    }

    fn reserve(
        &self,
        routes: &Routes,
        address: &Arc<Semaphore>,
        size: usize,
    ) -> Result<RecordPermit> {
        let bytes = u32::try_from(size).map_err(|_| Error::Protocol("invalid record size"))?;
        let record = self
            .records
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::Protocol("record budget full"))?;
        // At most 96 connection tasks own two 512 KiB reserves each.
        let (local, global) = if let Ok(slot) = self.reserved.clone().try_acquire_many_owned(bytes)
        {
            (slot, None)
        } else {
            (
                address
                    .clone()
                    .try_acquire_many_owned(bytes)
                    .map_err(|_| Error::Protocol("address byte budget full"))?,
                Some(
                    routes
                        .burst
                        .clone()
                        .try_acquire_many_owned(bytes)
                        .map_err(|_| Error::Protocol("global byte budget full"))?,
                ),
            )
        };
        Ok(RecordPermit {
            _record: record,
            _local: local,
            _global: global,
        })
    }
}

enum Queued {
    Ready(Message, Option<RecordPermit>),
    Upload(ClientId),
}

impl Queued {
    fn control(event: &Event) -> Self {
        Self::Ready(Message::binary(event.frame()), None)
    }

    async fn message(self, routes: &Routes, id: DaemonId) -> Option<Message> {
        match self {
            Self::Ready(message, _permit) => Some(message),
            Self::Upload(client) => {
                let mut map = routes.peers.lock().await;
                let daemon = map.get(&(id, 0))?.tx.clone();
                let source = map.get_mut(&(id, client))?;
                let (message, _permit) = source.uploads.pop_front()?;
                // Only this receiver can have a marker in flight. Admission leaves
                // one spare slot while we wait for the route lock after a pop.
                let Ok(marker) = daemon.try_reserve_owned() else {
                    finish_route(
                        map.remove(&(id, client)),
                        Err(Error::Protocol("route queue full")),
                    );
                    return None;
                };
                if source.uploads.is_empty() {
                    source.marker = Some(marker);
                } else {
                    marker.send(Self::Upload(client));
                }
                Some(message)
            }
        }
    }
}

struct Route {
    // The Daemon queue carries only markers. Detach drops all unsent payloads here.
    uploads: std::collections::VecDeque<(Message, RecordPermit)>,
    marker: Option<mpsc::OwnedPermit<Queued>>,
    uplink: Direction,
    downlink: Direction,
    burst: Arc<Semaphore>,
    tx: mpsc::Sender<Queued>,
    finish: Option<tokio::sync::oneshot::Sender<Result<()>>>,
}

#[derive(Clone)]
struct Routes {
    sockets: Arc<socket::Sockets>,
    burst: Arc<Semaphore>,
    peers: Arc<Mutex<HashMap<(DaemonId, ClientId), Route>>>,
}

#[derive(Default)]
struct Reports(HashMap<&'static str, Report>);

#[derive(Default)]
struct Report {
    last: Option<Instant>,
    suppressed: u64,
}

impl Reports {
    fn record(&mut self, reason: &'static str) {
        let report = self.0.entry(reason).or_default();
        if report
            .last
            .is_some_and(|last| last.elapsed() < Duration::from_secs(5))
        {
            report.suppressed = report.suppressed.saturating_add(1);
            return;
        }
        tracing::warn!(
            reason,
            suppressed = report.suppressed,
            "Relay connection ended"
        );
        report.last = Some(Instant::now());
        report.suppressed = 0;
    }
}

fn reason(error: &Error) -> &'static str {
    match error {
        Error::Busy => "daemon busy",
        Error::Protocol(message) => message,
        Error::Timeout(_) => "deadline exceeded",
        _ => "transport or registration failure",
    }
}

/// Bind the standalone Relay with bounded TCP queues before accepting traffic.
pub fn bind(address: std::net::SocketAddr) -> std::io::Result<TcpListener> {
    use tokio::net::TcpSocket;
    let socket = if address.is_ipv4() {
        TcpSocket::new_v4()?
    } else {
        TcpSocket::new_v6()?
    };
    #[cfg(unix)]
    socket.set_reuseaddr(true)?;
    // Linux doubles both requests and inherits them during the TCP handshake.
    socket.set_recv_buffer_size(128 * 1024)?;
    socket.set_send_buffer_size(128 * 1024)?;
    socket.bind(address)?;
    socket.listen(32)
}

/// Serve connections with bounded registration and forwarding.
pub async fn serve(listener: TcpListener, token: Option<String>) -> Result<()> {
    let url = format!("ws://{}", listener.local_addr()?);
    serve_at(listener, token, &url).await
}

/// Serve at an operator-provided public URL, including behind a TLS proxy.
pub async fn serve_at(listener: TcpListener, token: Option<String>, url: &str) -> Result<()> {
    validate_url(url)?;
    let token = token.map(Arc::<str>::from);
    let routes = Routes {
        sockets: Arc::default(),
        peers: Arc::default(),
        burst: Arc::new(Semaphore::new(96 * 1024 * 1024)),
    };
    let mut reports = Reports::default();
    let url = Arc::<str>::from(url);
    let mut order = std::collections::VecDeque::<tokio::task::AbortHandle>::new();
    let mut pending = tokio::task::JoinSet::new();
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        let accept = accept_with_retry(&listener);
        tokio::pin!(accept);
        let (stream, _) = loop {
            tokio::select! {
                biased;
                Some(outcome) = tasks.join_next() => reports.record(match outcome {
                    Ok(Err(error)) => reason(&error),
                    Ok(Ok(())) => "route removed",
                    Err(_) => "task stopped",
                }),
                Some(outcome) = pending.join_next_with_id() => {
                    let id = match &outcome { Ok((id,_)) => *id, Err(error) => error.id() };
                    order.retain(|task| task.id()!=id);
                    let Ok((_, result)) = outcome else {continue};
                    match result {
                        Ok(registered) if tasks.len() < 96 => { tasks.spawn(handle(registered,routes.clone())); }
                        Ok(_) => reports.record("connection limit"),
                        Err(error) => reports.record(reason(&error)),
                    }
                }
                accepted = &mut accept, if pending.len() <= 64 => break accepted?,
            }
        };
        if tasks.len() >= 96 {
            reports.record("connection limit");
            continue;
        }
        if order.len() == 64
            && let Some(oldest) = order.pop_front()
        {
            reports.record("pending handshake evicted");
            oldest.abort();
        }
        let token = token.clone();
        let url = url.clone();
        order.push_back(pending.spawn(async move { register(stream, token, &url).await }));
    }
}

type LimitedSocket = WebSocketStream<socket::Limited>;
type Registered = (LimitedSocket, DaemonId, ClientId);
const READ_LIMIT: u64 = 128 * 1024;

async fn register(stream: TcpStream, token: Option<Arc<str>>, url: &str) -> Result<Registered> {
    timeout(Duration::from_secs(3), async {
        stream.set_nodelay(true)?;
        let stream = socket::Limited::new(stream);
        let config = WebSocketConfig::default()
            .read_buffer_size(8192)
            .max_frame_size(Some(65544))
            .max_message_size(Some(65544));
        let mut socket = accept_async_with_config(stream, Some(config)).await?;
        let hello = binary(&mut socket).await?;
        ensure!(hello.len() >= 33 && hello[0] <= 1);
        if let Some(token) = token {
            use subtle::ConstantTimeEq;
            ensure!(
                bool::from(token.as_bytes().ct_eq(&hello[33..])),
                "access denied"
            );
        }
        let id = DaemonId(hello[1..33].try_into()?);
        let client = if hello[0] == 1 {
            let mut challenge = [0; 32];
            getrandom::fill(&mut challenge)?;
            socket.send(Message::binary(challenge.to_vec())).await?;
            let proof = binary(&mut socket).await?;
            ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, id.0)
                .verify(&registration_proof(url, &challenge), &proof)
                .map_err(|_| Error::Protocol("registration denied"))?;
            0
        } else {
            getrandom::u64()? | 1
        };
        socket.get_mut().0.set_limit(READ_LIMIT);
        Ok::<_, Error>((socket, id, client))
    })
    .await?
}

async fn handle((mut socket, id, client): Registered, routes: Routes) -> Result<()> {
    let (tx, mut rx) = mpsc::channel(if client == 0 { 64 * 130 } else { 128 });
    let mut closing = None;
    let (lifetime, removed) = tokio::sync::oneshot::channel();
    {
        let mut map = if client == 0 {
            timeout(DEADLINE, routes.sockets.claim(id, &routes.peers)).await?
        } else {
            routes.peers.lock().await
        };
        ensure!(!map.contains_key(&(id, client)));
        let (burst, marker) = if client == 0 {
            (Arc::new(Semaphore::new(24 * 1024 * 1024)), None)
        } else {
            let owner = map.get(&(id, 0)).ok_or(Error::Protocol("unknown daemon"))?;
            let daemon = &owner.tx;
            // Attached, one upload marker, Detached, and the receiver's spare.
            if daemon.capacity() < 4
                || map
                    .keys()
                    .filter(|(peer, address)| *peer == id && *address != 0)
                    .count()
                    >= 64
            {
                drop(map);
                // Zero linger would discard the refusal before the Client reads it.
                timeout(
                    DEADLINE,
                    socket.send(Message::binary(b"daemon busy".to_vec())),
                )
                .await??;
                return Err(Error::Busy);
            }
            // Every exit must discard unsent bytes before Detached.
            socket.get_ref().0.get_ref().set_zero_linger()?;
            let marker = daemon
                .clone()
                .try_reserve_owned()
                .map_err(|_| Error::Protocol("daemon busy"))?;
            let permit = daemon
                .clone()
                .try_reserve_owned()
                .map_err(|_| Error::Protocol("daemon busy"))?;
            daemon
                .try_send(Queued::control(&Event::Attached(client)))
                .map_err(|_| Error::Protocol("daemon busy"))?;
            closing = Some((routes.sockets.register((id, client)).await?, permit));
            (owner.burst.clone(), Some(marker))
        };
        map.insert(
            (id, client),
            Route {
                uploads: std::collections::VecDeque::new(),
                marker,
                uplink: Direction::new(),
                downlink: Direction::new(),
                burst,
                tx,
                finish: Some(lifetime),
            },
        );
    }

    if let Some((mut abort, detach)) = closing {
        let (receipt, result) = tokio::select! {
            biased;
            receipt = abort.recv() => (receipt,Ok(())),
            result = socket::transfer(&mut socket,&routes,id,client,&mut rx,removed) => (None,result),
        };
        routes.peers.lock().await.remove(&(id, client));
        drop(rx);
        routes
            .sockets
            .close((id, client), socket, abort, receipt, detach)
            .await;
        return result;
    }
    let result = tokio::select! {
        biased;
        _ = removed => Ok(()),
        result = forward(&mut socket, &routes, id, client, &mut rx) => result,
    };
    drop(socket);
    let mut peers = routes.peers.lock().await;
    routes.sockets.disconnect(id).await;
    peers.retain(|(peer, _), _| *peer != id);
    result
}

async fn forward(
    socket: &mut LimitedSocket,
    routes: &Routes,
    id: DaemonId,
    client: ClientId,
    rx: &mut mpsc::Receiver<Queued>,
) -> Result<()> {
    let mut controls = Controls::default();
    let mut window = Instant::now();
    let mut count = 0;
    let mut last_read = Instant::now();
    let mut ping = tokio::time::interval_at(last_read + PING, PING);
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    socket
        .send(Message::binary(client.to_be_bytes().to_vec()))
        .await?;
    let mut flushing = false;
    let mut deadline = last_read;
    while !rx.is_closed() {
        tokio::select! {
            () = tokio::time::sleep_until(last_read + IDLE) => return Err(Error::Protocol("idle route")),
            () = tokio::time::sleep_until(deadline), if flushing => return Err(Error::Protocol("write deadline exceeded")),
            _ = ping.tick(), if !flushing => {
                socket.feed(Message::Ping(tokio_tungstenite::tungstenite::Bytes::new())).await?;
                flushing = true;
                deadline = Instant::now() + DEADLINE;
            }
            Some(out) = rx.recv(), if !flushing => if let Some(message) = out.message(routes,id).await {
                socket.feed(message).await?;
                flushing = true;
                deadline = Instant::now() + DEADLINE;
            },
            () = tokio::time::sleep_until(window + Duration::from_secs(1)), if client == 0 && count >= 512 => {
                window = Instant::now();
                count = 0;
            }
            progress = socket::progress(socket, flushing, client != 0 || count < 512) => {
                let socket::Progress::Incoming(msg) = progress? else {
                    flushing = false;
                    continue;
                };
                last_read = Instant::now();
                if let Message::Ping(payload) | Message::Pong(payload) = &msg {
                    controls.record()?;
                    // Masked control frames have a two-byte header and a four-byte mask.
                    // Refund only this frame, never an interleaved unfinished record.
                    let reader = &mut socket.get_mut().0;
                    reader.set_limit((reader.limit() + 6 + payload.len() as u64).min(READ_LIMIT));
                    continue;
                }
                if window.elapsed() >= Duration::from_secs(1) {
                    window = Instant::now();
                    count = 0;
                }
                count += 1;
                ensure!(client == 0 || count <= 128, "rate exceeded");
                socket.get_mut().0.set_limit(READ_LIMIT);
                route(routes, id, client, msg).await?;
            }
        }
    }
    // A single poll can forward many ready records. Once the route disappears,
    // only handle's removal branch may drain the remaining queue.
    std::future::pending().await
}

// Report overload through the removed Client task so the Daemon stays connected.
fn finish_route(route: Option<Route>, decision: Result<()>) {
    if let Some(mut peer) = route
        && let Some(finish) = peer.finish.take()
    {
        drop(finish.send(decision));
    }
}

async fn route(routes: &Routes, id: DaemonId, client: ClientId, msg: Message) -> Result<()> {
    let Message::Binary(data) = &msg else {
        return Err(Error::Protocol("expected binary message"));
    };
    let (address, body) = decode(data).ok_or(Error::Protocol("invalid envelope"))?;
    if client == 0 && address == 0 {
        if let Some((target, ABORT_ROUTE)) = decode(body) {
            if target != 0
                && !matches!(
                    timeout(DEADLINE, routes.sockets.abort((id, target))).await,
                    Ok(Ok(()))
                )
            {
                // The caller has a confirmation deadline. Never acknowledge
                // an uncertain close or disconnect unrelated Clients.
                return Ok(());
            }
            let map = routes.peers.lock().await;
            let daemon = map.get(&(id, 0)).ok_or(Error::Protocol("unknown daemon"))?;
            daemon
                .tx
                .try_send(Queued::control(&Event::Aborted(target)))
                .map_err(|_| Error::Protocol("daemon busy"))?;
            return Ok(());
        }
        let Some(Event::Detached(target)) = Event::from_frame(data) else {
            return Err(Error::Protocol("invalid control"));
        };
        ensure!(target != 0);
        finish_route(routes.peers.lock().await.remove(&(id, target)), Ok(()));
        return Ok(());
    }
    ensure!(address != 0 && (client == 0 || client == address));
    let mut map = routes.peers.lock().await;
    // Detach can win the lock after a Client read becomes ready.
    if !map.contains_key(&(id, client)) {
        return Ok(());
    }
    let owner = address;
    let Some(route) = map.get_mut(&(id, owner)) else {
        return Ok(());
    };
    let budget = if client == 0 {
        &route.downlink
    } else {
        &route.uplink
    };
    let slot = match budget.reserve(routes, &route.burst, data.len()) {
        Ok(slot) => slot,
        Err(reason) => {
            finish_route(map.remove(&(id, owner)), Err(reason));
            return Ok(());
        }
    };
    let message = Message::binary(data.to_vec());
    if client != 0 {
        route.uploads.push_back((message, slot));
        if let Some(marker) = route.marker.take() {
            marker.send(Queued::Upload(client));
        }
    } else if route
        .tx
        .try_send(Queued::Ready(message, Some(slot)))
        .is_err()
    {
        finish_route(
            map.remove(&(id, owner)),
            Err(Error::Protocol("route queue full")),
        );
    }
    Ok(())
}

#[expect(
    clippy::disallowed_methods,
    reason = "accept_with_retry is the one helper that retries a failed Relay accept"
)]
async fn accept_with_retry(
    listener: &TcpListener,
) -> std::io::Result<(TcpStream, std::net::SocketAddr)> {
    retry_accept(|| listener.accept()).await
}

async fn retry_accept<T, F: Future<Output = std::io::Result<T>>>(
    mut accept: impl FnMut() -> F,
) -> std::io::Result<T> {
    loop {
        match accept().await {
            Ok(stream) => return Ok(stream),
            Err(error) => {
                tracing::warn!(%error,"Relay accept failed");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn relay_retries_accept_after_delay() -> Result<()> {
    let start = Instant::now();
    let mut failed = false;
    retry_accept(|| {
        std::future::ready(if std::mem::replace(&mut failed, true) {
            Ok(())
        } else {
            Err(std::io::Error::other("busy"))
        })
    })
    .await?;
    assert!(start.elapsed() >= Duration::from_millis(100));
    Ok(())
}
