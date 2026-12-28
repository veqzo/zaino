//! Binary Relay routing envelope. The connection binds the Daemon address.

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
            [1] => Some(Self::Attached(id)),
            [0] => Some(Self::Detached(id)),
            _ => None,
        }
    }

    /// Encode a Relay event.
    #[must_use]
    pub fn frame(&self) -> Vec<u8> {
        match self {
            Self::Attached(id) => encode(0, &encode(*id, &[1])),
            Self::Detached(id) => encode(0, &encode(*id, &[0])),
            Self::Record(id, body) => encode(*id, body),
        }
    }
}
