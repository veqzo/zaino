//! Zaino Daemon library and CLI orchestration.

mod cli;
mod drift;
mod generate;
mod git;
mod identity;
mod import;
mod package;
mod paths;
mod server;
mod status;
mod sync;

use zaino_harness::Harness;
use zaino_protocol::ProtocolVersion;

pub use cli::{DaemonError, run_cli};
pub use drift::{DriftError, DriftReport, NativeDriftState, NativeFileStatus, detect_drift};
pub use generate::{
    GenerateError, GenerateOptions, GenerateReport, GenerateWarning, run_generate,
    run_generate_with_options,
};
pub use identity::{
    DaemonPreferences, MachineIdentityError, load_local_settings, load_preferences,
    normalize_machine_role, read_env_machine, read_env_role, resolve_machine_identity,
    resolve_machine_role, save_local_settings, save_preferences,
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
    DEFAULT_DAEMON_PORT, DaemonPathError, DaemonPaths, ENV_BIND, ENV_CLAUDE_CONFIG_DIR,
    ENV_CONFIG_DIR, ENV_DATA_DIR, ENV_HOME, ENV_MACHINE, ENV_ROLE, ENV_STORE_DIR, PathOverrides,
};
pub use server::{
    ServeConfig, ServeHandle, ServerError, resolve_bind_addr, run_serve, start_server,
};
pub use status::{
    ConfigCategory, EffectiveConfigReport, EffectiveConfigRequest, EffectiveConfigRow, ItemSource,
    LiveMcpProber, LoadTiming, McpProbeTarget, McpProber, StatusError, TokenEstimate,
    evaluate_effective_config, format_effective_config,
};
pub use sync::{RebaseConflictError, SyncError, SyncReport, run_sync, run_sync_rpc, sync_status};

/// Returns the wire protocol version spoken by the Daemon.
pub const fn protocol_version() -> ProtocolVersion {
    ProtocolVersion::CURRENT
}

/// Returns the Harnesses supported by the Daemon in Phase 1.
pub const fn supported_harnesses() -> &'static [Harness] {
    &Harness::ALL
}
