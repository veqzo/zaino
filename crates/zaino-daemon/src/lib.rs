//! Zaino Daemon library and CLI orchestration.

mod arena;
mod bridge;
mod cli;
mod drift;
mod generate;
mod git;
mod identity;
mod import;
mod lineup;
mod lock_file;
mod notify;
mod package;
mod paths;
mod programs;
mod server;
mod session;
mod status;
mod sync;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
mod usage;
mod wake;
#[cfg(windows)]
mod windows_job;
mod workspace;

use zaino_harness::Harness;
use zaino_protocol::ProtocolVersion;

pub use cli::{DaemonError, run_cli};
pub use drift::{DriftError, DriftReport, NativeDriftState, NativeFileStatus, detect_drift};
pub use generate::{
    GenerateError, GenerateOptions, GenerateReport, GenerateWarning, run_generate_with_options,
};
pub use identity::{
    DaemonPreferences, MachineIdentityError, ResolvedMachineRole, RoleSource, load_local_settings,
    load_preferences, read_env_machine, resolve_machine_identity, save_local_settings,
    save_preferences,
};
pub use import::{
    ImportError, ImportReport, NonInteractiveSecretPrompter, ReplacedSecret, SecretCandidate,
    SecretDecision, SecretPrompter, SkippedSecret, TerminalSecretPrompter, import_path, run_import,
    run_import_with_options,
};
pub use package::{
    DiscoveredSkillInfo, PackageAddOptions, PackageAddReport, PackageDiscoverReport, PackageError,
    PackageListEntry, PackageRemoveReport, PackageSkillPatch, PackageUpdateOptions,
    PackageUpdateOutcome, PackageUpdateReport, UpstreamStatus, add_package, discover_package,
    list_packages, remove_package, update_packages,
};
pub use paths::{
    DEFAULT_DAEMON_PORT, DaemonPathError, DaemonPaths, ENV_BIND, ENV_CONFIG_DIR, ENV_DATA_DIR,
    ENV_HOME, ENV_MACHINE, ENV_NATIVE_CONFIG_DIR, ENV_ROLE, ENV_STORE_DIR, ENV_WORKSPACE_ROOT,
    PathOverrides,
};
pub use server::{
    ConnectionId, ServeConfig, ServeHandle, ServerError, resolve_bind_addr, run_serve, start_server,
};
#[cfg(feature = "test-support")]
pub use server::{
    start_server_for_github_test, start_server_for_github_test_with_timers,
    start_server_with_clock, start_server_with_head_intervals,
};
pub use status::{
    ConfigCategory, EffectiveConfigReport, EffectiveConfigRequest, EffectiveConfigRow, ItemSource,
    LiveMcpProber, LoadTiming, McpProbeTarget, McpProber, StatusError, TokenEstimate,
    evaluate_effective_config, format_effective_config,
};
pub use sync::{RebaseConflictError, SyncError, SyncReport, run_sync, run_sync_rpc, sync_status};

#[cfg(feature = "test-support")]
pub use session::adapter::{FakeHarnessAdapter, SessionHarnessAdapter};

/// Starts a server with a short read timeout for socket integration tests.
#[cfg(feature = "test-support")]
pub async fn start_server_for_read_timeout_test(
    config: ServeConfig,
    read_timeout: std::time::Duration,
) -> Result<ServeHandle, ServerError> {
    server::start_server_with_read_timeout(config, read_timeout).await
}

/// Test-only hook for the Windows staging-file ACL test.
///
/// Creates the same exclusively shared staging file that the atomic writer
/// uses for user-only writes and calls `probe` while the file handle is still
/// held.
#[cfg(all(windows, feature = "test-support"))]
pub fn probe_windows_staging_file<F>(parent: &std::path::Path, probe: F) -> std::io::Result<()>
where
    F: FnOnce(&std::path::Path),
{
    generate::atomic_write::probe_windows_staging_file(parent, probe)
}

/// Test-only seam: writes `bytes` to `target` the next time an import promotion reaches it.
///
/// The integration tests use this to model a second process that saves a Store destination
/// after the import preview fingerprint was computed but before the Daemon writes it.
#[cfg(feature = "test-support")]
pub fn intercept_next_import_promotion(target: std::path::PathBuf, bytes: Vec<u8>) {
    let Ok(mut pending) = IMPORT_PROMOTION_INTERCEPTS.lock() else {
        return;
    };
    pending.push((target, bytes));
}

#[cfg(feature = "test-support")]
static IMPORT_PROMOTION_INTERCEPTS: std::sync::Mutex<Vec<(std::path::PathBuf, Vec<u8>)>> =
    std::sync::Mutex::new(Vec::new());

/// Applies a pending test intercept for `target`, if the test registered one.
#[cfg(feature = "test-support")]
pub(crate) fn run_import_promotion_intercept(target: &std::path::Path) {
    let bytes = {
        let Ok(mut pending) = IMPORT_PROMOTION_INTERCEPTS.lock() else {
            return;
        };
        let Some(index) = pending.iter().position(|(path, _)| path == target) else {
            return;
        };
        pending.remove(index).1
    };
    if let Err(err) = std::fs::write(target, bytes) {
        tracing::warn!(
            path = %target.display(),
            error = %err,
            "failed to write the import promotion test intercept"
        );
    }
}

/// Test-only hook for the package aggregate budget regression test.
///
/// Reads `reader` through the same bounded reader that local Skill package
/// files use and returns the accepted byte count.
#[cfg(feature = "test-support")]
pub fn probe_package_bounded_read(
    reader: impl std::io::Read,
    total: u64,
    blob_bytes: u64,
    total_bytes: u64,
) -> Result<usize, PackageError> {
    package::probe_bounded_package_read(reader, total, blob_bytes, total_bytes)
}

/// Returns the wire protocol version spoken by the Daemon.
pub const fn protocol_version() -> ProtocolVersion {
    ProtocolVersion::CURRENT
}

/// Returns the Harnesses supported by the Daemon in Phase 1.
pub const fn supported_harnesses() -> &'static [Harness] {
    &Harness::ALL
}
