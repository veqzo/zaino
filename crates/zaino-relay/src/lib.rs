//! Relay server and connection API for opaque Noise records.
mod client;
use anyhow::{Context, Result, ensure};
pub use client::{Client, Pairing, open, validate_endpoint, validate_url};
use futures_util::{SinkExt, StreamExt};
use ring::signature::{Ed25519KeyPair, KeyPair};
use rustls as _; // Enable the ring provider for standalone WSS connections.
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{Mutex, mpsc},
    time::{Instant, timeout, timeout_at},
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, accept_async_with_config, connect_async, tungstenite::Message,
    tungstenite::protocol::WebSocketConfig,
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
        .map_err(|_| anyhow::anyhow!("invalid signing key"))
}

/// An authenticated route.
pub struct Connection {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    id: DaemonId,
    client: ClientId,
    last_read: Instant,
}

impl Connection {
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
                .context("route closed")??;
            self.last_read = Instant::now();
            match msg {
                Message::Binary(data) => {
                    return Event::from_frame(&data).context("invalid envelope");
                }
                Message::Ping(_) | Message::Pong(_) => {}
                _ => anyhow::bail!("route closed"),
            }
        }
    }
}

async fn binary<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
) -> Result<Vec<u8>> {
    loop {
        match socket.next().await.context("route closed")?? {
            Message::Binary(data) => return Ok(data.to_vec()),
            Message::Ping(_) | Message::Pong(_) => {}
            _ => anyhow::bail!("expected binary message"),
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
async fn connect(
    url: &str,
    token: Option<&str>,
    id: DaemonId,
    key: Option<&Ed25519KeyPair>,
) -> Result<Connection> {
    validate_endpoint(url, token)?;
    let (mut socket, _) = connect_async(url).await?;
    let mut hello = vec![u8::from(key.is_some())];
    hello.extend(id.0);
    hello.extend(token.unwrap_or_default().as_bytes());
    socket.send(Message::binary(hello)).await?;
    if let Some(key) = key {
        let challenge = binary(&mut socket).await?;
        ensure!(challenge.len() == 32);
        socket
            .send(Message::binary(key.sign(&challenge).as_ref().to_vec()))
            .await?;
    }
    let client = u64::from_be_bytes(binary(&mut socket).await?.as_slice().try_into()?);
    Ok(Connection {
        socket,
        id,
        client,
        last_read: Instant::now(),
    })
}

struct Route {
    tx: mpsc::Sender<Message>,
    detach: Option<(ClientId, mpsc::OwnedPermit<Message>)>,
    _lifetime: tokio::sync::oneshot::Sender<()>,
}

impl Drop for Route {
    fn drop(&mut self) {
        if let Some((id, permit)) = self.detach.take() {
            permit.send(Message::binary(Event::Detached(id).frame()));
        }
    }
}

type Routes = Arc<Mutex<HashMap<(DaemonId, ClientId), Route>>>;

/// Serve connections until the listener fails.
pub async fn serve(listener: TcpListener, token: Option<String>) -> Result<()> {
    let token = token.map(Arc::<str>::from);
    let routes = Routes::default();
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        #[expect(
            clippy::disallowed_methods,
            reason = "An accept error terminates serve instead of retrying in a busy loop."
        )]
        let (stream, _) = listener.accept().await?;
        let routes = routes.clone();
        let token = token.clone();
        while tasks.try_join_next().is_some() {}
        tasks.spawn(async move { handle(stream, routes, token).await });
    }
}

async fn handle(stream: TcpStream, routes: Routes, token: Option<Arc<str>>) -> Result<()> {
    let (mut socket, id, client) = timeout(DEADLINE, async {
        let config = WebSocketConfig::default()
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
                .verify(&challenge, &proof)
                .map_err(|_| anyhow::anyhow!("registration denied"))?;
            0
        } else {
            getrandom::u64()? | 1
        };
        Ok::<_, anyhow::Error>((socket, id, client))
    })
    .await??;
    let (tx, rx) = mpsc::channel(if client == 0 { 512 } else { 256 });
    let (lifetime, removed) = tokio::sync::oneshot::channel();
    {
        let mut map = routes.lock().await;

        ensure!(!map.contains_key(&(id, client)));
        let detach = if client == 0 {
            None
        } else {
            let daemon = &map.get(&(id, 0)).context("unknown daemon")?.tx;
            // Keep space for detach even if incoming records fill the queue.
            let permit = daemon
                .clone()
                .try_reserve_owned()
                .map_err(|_| anyhow::anyhow!("daemon busy"))?;
            daemon
                .try_send(Message::binary(Event::Attached(client).frame()))
                .map_err(|_| anyhow::anyhow!("daemon busy"))?;
            Some((client, permit))
        };
        map.insert(
            (id, client),
            Route {
                tx,
                detach,
                _lifetime: lifetime,
            },
        );
    }
    let result = tokio::select! {
        biased;
        _ = removed => return Ok(()),
        result = forward(&mut socket, &routes, id, client, rx) => result,
    };
    let mut map = routes.lock().await;
    map.remove(&(id, client));
    if client == 0 {
        map.retain(|(peer, _), _| *peer != id);
    }
    result
}

async fn forward(
    socket: &mut WebSocketStream<TcpStream>,
    routes: &Routes,
    id: DaemonId,
    client: ClientId,
    mut rx: mpsc::Receiver<Message>,
) -> Result<()> {
    let mut window = Instant::now();
    let mut count = 0;
    let mut last_read = Instant::now();
    let mut ping = tokio::time::interval_at(last_read + PING, PING);
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    socket
        .send(Message::binary(client.to_be_bytes().to_vec()))
        .await?;
    loop {
        tokio::select! {
            () = tokio::time::sleep_until(last_read + IDLE) => anyhow::bail!("idle route"),
            _ = ping.tick() => timeout(DEADLINE, socket.send(Message::Ping(tokio_tungstenite::tungstenite::Bytes::new()))).await??,
            out = rx.recv() => timeout(DEADLINE, socket.send(out.context("detached")?)).await??,
            () = tokio::time::sleep_until(window + Duration::from_secs(1)), if client == 0 && count >= 512 => {
                window = Instant::now();
                count = 0;
            }
            incoming = socket.next(), if client != 0 || count < 512 => {
                last_read = Instant::now();
                let msg = incoming.context("closed")??;
                if window.elapsed() >= Duration::from_secs(1) {
                    window = Instant::now();
                    count = 0;
                }
                count += 1;
                ensure!(client == 0 || count <= 128, "rate exceeded");
                route(routes, id, client, msg).await?;
            }
        }
    }
}

async fn route(routes: &Routes, id: DaemonId, client: ClientId, msg: Message) -> Result<()> {
    if matches!(msg, Message::Ping(_) | Message::Pong(_)) {
        return Ok(());
    }
    let Message::Binary(data) = &msg else {
        anyhow::bail!("expected binary message")
    };
    let (address, _) = decode(data).context("invalid envelope")?;
    ensure!(address != 0 && (client == 0 || client == address));
    let target = if client == 0 { address } else { 0 };
    let mut map = routes.lock().await;
    ensure!(map.contains_key(&(id, client)));
    if let Some(peer) = map.get(&(id, target))
        && peer.tx.try_send(msg).is_err()
    {
        ensure!(target != 0, "daemon queue full");
        map.remove(&(id, target));
    }
    Ok(())
}
