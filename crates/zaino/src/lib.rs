//! Zaino native GPUI desktop Client library.

use zaino_protocol::ProtocolVersion;

/// Returns the wire protocol version required by the Client.
pub const fn protocol_version() -> ProtocolVersion {
    ProtocolVersion::CURRENT
}
