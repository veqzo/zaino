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
        let mut connection = connect_client(url, token, id).await?;
        let client = connection.client_id();
        let (state, hello) = noise::Client::start(private, pin)?;
        connection.send(client, &hello).await?;
        let (_, reply) = connection.recv().await?;
        let (channel, finish) = state.finish(&reply, secret.map(<[u8; 32]>::as_slice))?;
        connection.send(client, &finish).await?;
        Ok(Client {
            connection,
            channel,
        })
    })
    .await?
}

impl Client {
    /// Send one JSON-RPC frame.
    pub async fn send(&mut self, frame: &Frame) -> Result<()> {
        for record in self.channel.send(frame)? {
            self.connection
                .send(self.connection.client_id(), &record)
                .await?;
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
