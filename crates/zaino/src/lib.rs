//! Zaino native GPUI desktop Client library.

pub mod assets;
pub mod daemon_client;
pub mod daemon_launcher;
pub(crate) mod editor;
mod harness_look;
pub mod model;
pub mod motion;
pub(crate) mod stderr_tail;
#[cfg(test)]
mod test_support;
pub mod theme;
pub mod ui;

use zaino_protocol::ProtocolVersion;

/// Returns the wire protocol version required by the Client.
pub const fn protocol_version() -> ProtocolVersion {
    ProtocolVersion::CURRENT
}
