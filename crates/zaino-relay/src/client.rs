use super::{Connection, DEADLINE, DaemonId, Result, connect_client, ensure, timeout};
use anyhow::Context;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use zaino_protocol::{Frame, noise};

const PREFIX: &str = "zaino://pair/";

/// Single-use credentials. Supply the Relay token separately.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pairing {
    /// WebSocket endpoint.
    pub relay_url: String,
    /// Registration verification key.
    pub daemon_id: DaemonId,
    /// Pinned Noise key.
    pub daemon_pubkey: [u8; 32],
    /// Five-minute bearer secret.
    pub one_time_secret: [u8; 32],
}

impl Pairing {
    /// Encode a URI for copying or QR display.
    pub fn uri(&self) -> Result<String> {
        Ok(format!(
            "{PREFIX}{}",
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(self)?)
        ))
    }
    /// Decode an invitation without printing its contents on failure.
    pub fn parse(uri: &str) -> Result<Self> {
        let bytes =
            URL_SAFE_NO_PAD.decode(uri.strip_prefix(PREFIX).context("invalid pairing URI")?)?;
        let pairing: Self =
            serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("invalid pairing data"))?;
        validate_url(&pairing.relay_url)?;
        Ok(pairing)
    }
}

/// Require a WebSocket endpoint without credentials or a token query.
pub fn validate_url(url: &str) -> Result<()> {
    let rest = url
        .strip_prefix("wss://")
        .or_else(|| url.strip_prefix("ws://"))
        .context("invalid Relay scheme")?;
    ensure!(
        !rest.is_empty()
            && !rest.starts_with('/')
            && !rest.contains(['@', '?', '#', '\\'])
            && !rest.chars().any(char::is_whitespace),
        "invalid Relay endpoint"
    );
    Ok(())
}

/// Encrypted Client connection. Discard it after any send or receive error.
pub struct Client {
    connection: Connection,
    channel: noise::Channel,
    next_record: tokio::time::Instant,
}

/// Start XK with a secret for pairing or without one for reconnect.
/// A valid encrypted response confirms the Daemon accepted the Client.
pub async fn open(
    url: &str,
    token: Option<&str>,
    id: DaemonId,
    pin: &[u8; 32],
    private: &[u8],
    secret: Option<&[u8; 32]>,
) -> Result<Client> {
    validate_url(url)?;
    timeout(DEADLINE, async {
        let mut connection = connect_client(url, token, id).await.map_err(|_| {
            anyhow::anyhow!("Cannot reach the Daemon. Check the Relay address and token.")
        })?;
        let client = connection.client_id();
        let (state, hello) = noise::Client::start(private, pin)?;
        connection.send(client, &hello).await?;
        let (_, reply) = connection.recv().await?;
        let (mut channel, finish) = state
            .finish(&reply, secret.map(<[u8; 32]>::as_slice))
            .context("Daemon key changed or handshake refused. Verify the key before pairing again.")?;
        connection.send(client, &finish).await?;
        let (_, confirmation) = connection.recv().await?;
        channel.verify_confirmation(&confirmation).context(if secret.is_some() {
            "Pairing refused. The secret may be expired or already used. Request a new pairing link."
        } else {
            "Daemon refused this Client. Pair again."
        })?;
        Ok(Client {
            connection,
            channel,
            next_record: tokio::time::Instant::now(),
        })
    })
    .await.context("Relay handshake timed out. Check the Daemon and its key.")?
}

impl Client {
    /// Send one JSON-RPC frame.
    pub async fn send(&mut self, frame: &Frame) -> Result<()> {
        for record in self.channel.send(frame)? {
            // Leave room under the Relay's 128 records/s limit for setup and jitter.
            tokio::time::sleep_until(self.next_record).await;
            self.connection
                .send(self.connection.client_id(), &record)
                .await?;
            self.next_record = tokio::time::Instant::now() + std::time::Duration::from_millis(9);
        }
        Ok(())
    }
    /// Read one authenticated JSON-RPC frame.
    pub async fn receive(&mut self) -> Result<Vec<u8>> {
        loop {
            let (_, record) = self.connection.recv().await?;
            if let Some(frame) = self.channel.receive(&record)? {
                return Ok(frame);
            }
        }
    }
}
