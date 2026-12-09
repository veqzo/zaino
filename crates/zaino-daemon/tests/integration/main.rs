mod cli;
mod generate;
mod identity;
#[cfg(windows)]
mod junctions;
mod packages;
mod paths;
mod status;
mod structured_generate;
mod tidy;
mod websocket;

use zaino_harness::Harness;
use zaino_protocol::PROTOCOL_VERSION;

#[test]
fn daemon_exposes_protocol_version_and_harnesses() {
    assert_eq!(zaino_daemon::protocol_version().as_u32(), PROTOCOL_VERSION);
    assert_eq!(
        zaino_daemon::supported_harnesses(),
        &[Harness::Claude, Harness::Agy]
    );
}
