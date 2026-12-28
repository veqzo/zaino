mod cli;
mod drift;
mod generate;
mod identity;
mod import;
mod import_security;
#[cfg(windows)]
mod junctions;
mod machine_role;
mod packages;
mod paths;
mod programs;
mod relay;
mod sessions;
#[cfg(unix)]
mod signals;
mod status;
mod structured_generate;
mod sync;
mod websocket;

use zaino_harness::Harness;
use zaino_protocol::PROTOCOL_VERSION;

fn with_fixture_approval(
    operation: &mut std::process::Command,
    mut daemon: std::process::Command,
) -> std::io::Result<std::process::Output> {
    let output = operation.output()?;
    if !String::from_utf8_lossy(&output.stderr).contains("Pending approval ") {
        return Ok(output);
    }
    let approval = daemon.args(["approve", "--all", "--yes"]).output()?;
    assert!(
        approval.status.success(),
        "{}",
        String::from_utf8_lossy(&approval.stderr)
    );
    operation.output()
}

#[test]
fn daemon_exposes_protocol_version_and_harnesses() {
    assert_eq!(zaino_daemon::protocol_version().as_u32(), PROTOCOL_VERSION);
    assert_eq!(
        zaino_daemon::supported_harnesses(),
        &[
            Harness::Claude,
            Harness::Agy,
            Harness::Codex,
            Harness::OpenCode,
        ]
    );
}
