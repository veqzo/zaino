//! Shared JSON-RPC 2.0 protocol types and handshake primitives for Zaino.

use serde::{Deserialize, Serialize};

/// Current integer wire protocol version negotiated during `initialize`.
pub const PROTOCOL_VERSION: u32 = 1;

/// Integer protocol version wrapper exchanged between the Client and Daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProtocolVersion(pub u32);

impl ProtocolVersion {
    /// Current protocol version spoken by this workspace build.
    pub const CURRENT: Self = Self(PROTOCOL_VERSION);

    /// Returns the underlying integer protocol version.
    pub const fn as_u32(self) -> u32 {
        self.0
    }
}

impl Default for ProtocolVersion {
    fn default() -> Self {
        Self::CURRENT
    }
}
