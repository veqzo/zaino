//! Relay server and connection API for opaque Noise records.
use anyhow::{Context, Result, ensure};
use futures_util::{SinkExt, StreamExt};
use ring::signature::{Ed25519KeyPair, KeyPair};
use rustls as _; // Enable the ring provider for standalone WSS connections.
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{Mutex, mpsc},
    time::timeout,
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, accept_async_with_config, connect_async, tungstenite::Message,
    tungstenite::protocol::WebSocketConfig,
};
use zaino_protocol::relay::{ClientId, decode, encode};

const DEADLINE: Duration = Duration::from_secs(10);
/// Public registration key, encoded as raw bytes in pairing metadata.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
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
    /// Receive the Client address and opaque record.
    pub async fn recv(&mut self) -> Result<(ClientId, Vec<u8>)> {
        let data = binary(&mut self.socket).await?;
        let (client, record) = decode(&data).context("invalid envelope")?;
        Ok((client, record.to_vec()))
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
    Ok(Connection { socket, id, client })
}

type Routes = Arc<Mutex<HashMap<(DaemonId, ClientId), mpsc::Sender<Message>>>>;

/// Serve connections until the listener fails.
pub async fn serve(listener: TcpListener, token: Option<String>) -> Result<()> {
    let token = token.map(Arc::<str>::from);
    let routes = Routes::default();
    loop {
        #[expect(
            clippy::disallowed_methods,
            reason = "An accept error terminates serve instead of retrying in a busy loop."
        )]
        let (stream, _) = listener.accept().await?;
        let routes = routes.clone();
        let token = token.clone();
        tokio::spawn(async move { handle(stream, routes, token).await });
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
    let (tx, rx) = mpsc::channel(32);
    {
        let mut map = routes.lock().await;
        ensure!(client == 0 || map.contains_key(&(id, 0)));
        ensure!(!map.contains_key(&(id, client)));
        map.insert((id, client), tx);
    }
    let result = forward(&mut socket, &routes, id, client, rx).await;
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
    let mut window = tokio::time::Instant::now();
    let mut count = 0;
    socket
        .send(Message::binary(client.to_be_bytes().to_vec()))
        .await?;
    loop {
        tokio::select! {
            out = rx.recv() => timeout(DEADLINE, socket.send(out.context("detached")?)).await??,
            incoming = socket.next() => {
                let msg = incoming.context("closed")??;
                if window.elapsed() >= Duration::from_secs(1) {
                    window = tokio::time::Instant::now();
                    count = 0;
                }
                count += 1;
                ensure!(count <= 128, "rate exceeded");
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
    let map = routes.lock().await;
    ensure!(map.contains_key(&(id, client)));
    if let Some(peer) = map.get(&(id, target)) {
        peer.try_send(msg)
            .map_err(|_| anyhow::anyhow!("route busy"))?;
    }
    Ok(())
}
