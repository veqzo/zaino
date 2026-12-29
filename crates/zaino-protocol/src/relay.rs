//! Binary Relay routing envelope. The connection binds the Daemon address.

/// Change the Relay invitation or allow-list.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum RelayAction {
    /// Read the current allow-list.
    List,
    /// Replace the pending invitation.
    Pair,
    /// Disconnect a paired Client and remove its key.
    Revoke {
        /// Encoded public key from the Client list.
        client: String,
    },
}

/// Relay Settings after an action.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct RelaySettings {
    /// Current paired Clients.
    pub clients: Vec<PairedClient>,
    /// One-time URI returned only to the caller that requested it.
    pub uri: Option<String>,
}

/// A paired Client identified by its encoded public key.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct PairedClient {
    /// Stable identifier for revocation.
    pub id: String,
    /// Last name supplied during initialization.
    pub name: crate::ClientName,
}

/// Zero identifies the Daemon. Other values identify individual Client connections.
pub type ClientId = u64;

/// Prefix opaque bytes with a big-endian Client address.
#[must_use]
pub fn encode(client: ClientId, data: &[u8]) -> Vec<u8> {
    [client.to_be_bytes().as_slice(), data].concat()
}

/// Read a routing address without interpreting the encrypted record.
#[must_use]
pub fn decode(frame: &[u8]) -> Option<(ClientId, &[u8])> {
    let (id, data) = frame.split_first_chunk()?;
    Some((u64::from_be_bytes(*id), data))
}

/// Records and lifecycle events on the Daemon connection.
#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    /// A Client has registered its route.
    Attached(ClientId),
    /// A Client route has ended.
    Detached(ClientId),
    /// The Relay processed an abort and no longer owns this Client socket.
    Aborted(ClientId),
    /// An opaque record from a Client.
    Record(ClientId, Vec<u8>),
}

impl Event {
    /// Address zero is reserved for Relay control frames.
    #[must_use]
    pub fn from_frame(frame: &[u8]) -> Option<Self> {
        let (id, body) = decode(frame)?;
        if id != 0 {
            return Some(Self::Record(id, body.to_vec()));
        }
        let (id, kind) = decode(body)?;
        match kind {
            [3] => Some(Self::Aborted(id)),
            [1] => Some(Self::Attached(id)),
            [0] => Some(Self::Detached(id)),
            _ => None,
        }
    }

    /// Encode a Relay event.
    #[must_use]
    pub fn frame(&self) -> Vec<u8> {
        match self {
            Self::Aborted(id) => encode(0, &encode(*id, &[3])),
            Self::Attached(id) => encode(0, &encode(*id, &[1])),
            Self::Detached(id) => encode(0, &encode(*id, &[0])),
            Self::Record(id, body) => encode(*id, body),
        }
    }
}
