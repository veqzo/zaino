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
