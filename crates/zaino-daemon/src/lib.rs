//! Zaino Daemon library and CLI orchestration.

mod cli;
mod drift;
mod generate;
mod git;
mod identity;
mod import;
mod package;
mod paths;
mod status;

use zaino_harness::Harness;
use zaino_protocol::ProtocolVersion;

pub use cli::{DaemonError, run_cli};
pub use drift::{DriftError, DriftReport, NativeDriftState, NativeFileStatus, detect_drift};
pub use generate::{
    GenerateError, GenerateOptions, GenerateReport, GenerateWarning, run_generate,
    run_generate_with_options,
};
pub use identity::{
    MachineIdentityError, load_local_settings, read_env_machine, resolve_machine_identity,
    save_local_settings,
};
pub use import::{
    ImportError, ImportReport, NonInteractiveSecretPrompter, ReplacedSecret, SecretCandidate,
    SecretDecision, SecretPrompter, SkippedSecret, TerminalSecretPrompter, import_path, run_import,
    run_import_with_options,
};
pub use package::{
    PackageAddOptions, PackageAddReport, PackageError, PackageListEntry, PackageRemoveReport,
    PackageSkillPatch, PackageUpdateOptions, PackageUpdateOutcome, PackageUpdateReport,
    UpstreamStatus, add_package, list_packages, remove_package, update_packages,
};
pub use paths::{
    DaemonPathError, DaemonPaths, ENV_CONFIG_DIR, ENV_DATA_DIR, ENV_HOME, ENV_MACHINE,
    ENV_STORE_DIR, PathOverrides,
};
pub use status::{
    ConfigCategory, EffectiveConfigReport, EffectiveConfigRequest, EffectiveConfigRow, ItemSource,
    LiveMcpProber, LoadTiming, McpProbeTarget, McpProber, StatusError, TokenEstimate,
    evaluate_effective_config, format_effective_config,
};

/// Returns the wire protocol version spoken by the Daemon.
pub const fn protocol_version() -> ProtocolVersion {
    ProtocolVersion::CURRENT
}

/// Returns the Harnesses supported by the Daemon in Phase 1.
pub const fn supported_harnesses() -> &'static [Harness] {
    &Harness::ALL
}
