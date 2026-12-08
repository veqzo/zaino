//! Zaino Daemon library and CLI orchestration.

use zaino_harness::Harness;
use zaino_protocol::ProtocolVersion;

/// Returns the wire protocol version spoken by the Daemon.
pub const fn protocol_version() -> ProtocolVersion {
    ProtocolVersion::CURRENT
}

/// Returns the Harnesses supported by the Daemon in Phase 1.
pub const fn supported_harnesses() -> &'static [Harness] {
    &Harness::ALL
}
