//! Phase 1 RPC method names, parameter schemas, result schemas, and live notifications.

use crate::{ClientName, HarnessKind, ProtocolVersion};
use serde::{Deserialize, Serialize};

macro_rules! methods {
    ($($variant:ident => $name:ident,)+) => {
        /// Known JSON-RPC methods sent to the Daemon.
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub enum Method {
            $(#[doc = concat!("See [`crate::", stringify!($name), "`].")]
            $variant,)+
        }

        impl Method {
            /// Recognizes an exact wire name.
            #[must_use]
            pub fn parse(name: &str) -> Option<Self> {
                match name {
                    $(crate::$name => Some(Self::$variant),)+
                    _ => None,
                }
            }

            /// Returns the wire name.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => crate::$name,)+
                }
            }
        }

        /// Time limit class and repeat rule of every request method.
        pub const METHOD_RULES: &[crate::MethodRule] = &[$(Method::$variant.rule(),)+];
    };
}

methods! {
    Initialize => METHOD_INITIALIZE,
    DaemonStatus => METHOD_DAEMON_STATUS,
    DaemonRestart => METHOD_DAEMON_RESTART,
    DaemonShutdown => METHOD_DAEMON_SHUTDOWN,
    ConfigList => METHOD_CONFIG_LIST,
    ConfigRead => METHOD_CONFIG_READ,
    ConfigAdopt => METHOD_CONFIG_ADOPT,
    ConfigAdoptIntoSource => METHOD_CONFIG_ADOPT_INTO_SOURCE,
    ConfigRegenerate => METHOD_CONFIG_REGENERATE,
    ConfigImportFile => METHOD_CONFIG_IMPORT_FILE,
    ConfigApprove => METHOD_CONFIG_APPROVE,
    EffectiveCompute => METHOD_EFFECTIVE_COMPUTE,
    DirectoriesSuggest => METHOD_DIRECTORIES_SUGGEST,
    CompletePaths => METHOD_COMPLETE_PATHS,
    PackagesList => METHOD_PACKAGES_LIST,
    PackagesDiscover => METHOD_PACKAGES_DISCOVER,
    PackagesAdd => METHOD_PACKAGES_ADD,
    PackagesCheckUpdates => METHOD_PACKAGES_CHECK_UPDATES,
    PackagesUpdate => METHOD_PACKAGES_UPDATE,
    PackagesRemove => METHOD_PACKAGES_REMOVE,
    SyncStatus => METHOD_SYNC_STATUS,
    SyncRun => METHOD_SYNC_RUN,
    RelayManage => METHOD_RELAY_MANAGE,
    SettingsGet => METHOD_SETTINGS_GET,
    SettingsUpdate => METHOD_SETTINGS_UPDATE,
    WorkspaceAdd => METHOD_WORKSPACE_ADD,
    WorkspaceList => METHOD_WORKSPACE_LIST,
    WorkspaceDiff => METHOD_WORKSPACE_DIFF,
    WorkspaceFileDiff => METHOD_WORKSPACE_FILE_DIFF,
    WorkspaceCreateWorktree => METHOD_WORKSPACE_CREATE_WORKTREE,
    WorkspaceArchive => METHOD_WORKSPACE_ARCHIVE,
    WorkspaceRunScript => METHOD_WORKSPACE_RUN_SCRIPT,
    WorkspaceCancelOperation => METHOD_WORKSPACE_CANCEL_OPERATION,
    SessionCreate => METHOD_SESSION_CREATE,
    SessionList => METHOD_SESSION_LIST,
    SessionGet => METHOD_SESSION_GET,
    SessionPrompt => METHOD_SESSION_PROMPT,
    SessionCancel => METHOD_SESSION_CANCEL,
    SessionSetModel => METHOD_SESSION_SET_MODEL,
    SessionSetMode => METHOD_SESSION_SET_MODE,
    SessionPermission => METHOD_SESSION_PERMISSION,
    SessionArchive => METHOD_SESSION_ARCHIVE,
    SessionSubscribe => METHOD_SESSION_SUBSCRIBE,
    SessionImageRead => METHOD_SESSION_IMAGE_READ,
    SessionUpload => METHOD_SESSION_UPLOAD,
    SessionProgressRefresh => METHOD_SESSION_PROGRESS_REFRESH,
    SessionProgressShown => METHOD_SESSION_PROGRESS_SHOWN,
    SessionProgressPin => METHOD_SESSION_PROGRESS_PIN,
    SessionProgressUnpin => METHOD_SESSION_PROGRESS_UNPIN,
    LineupList => METHOD_LINEUP_LIST,
    LineupActivate => METHOD_LINEUP_ACTIVATE,
    LineupUpdate => METHOD_LINEUP_UPDATE,
    ScheduleCreate => METHOD_SCHEDULE_CREATE, ScheduleUpdate => METHOD_SCHEDULE_UPDATE,
    ScheduleList => METHOD_SCHEDULE_LIST,
    SchedulePause => METHOD_SCHEDULE_PAUSE,
    ScheduleResume => METHOD_SCHEDULE_RESUME,
    ScheduleDelete => METHOD_SCHEDULE_DELETE,
    ScheduleHistory => METHOD_SCHEDULE_HISTORY, ScheduleRequestList => METHOD_SCHEDULE_REQUEST_LIST, ScheduleRequestApprove => METHOD_SCHEDULE_REQUEST_APPROVE, ScheduleRequestDeny => METHOD_SCHEDULE_REQUEST_DENY,
    PrWatchCreate => METHOD_PR_WATCH_CREATE,
    PrWatchUpdate => METHOD_PR_WATCH_UPDATE,
    PrWatchList => METHOD_PR_WATCH_LIST,
    PrWatchPause => METHOD_PR_WATCH_PAUSE,
    PrWatchResume => METHOD_PR_WATCH_RESUME,
    PrWatchDelete => METHOD_PR_WATCH_DELETE,
    PrWatchHistory => METHOD_PR_WATCH_HISTORY,
    HeartbeatCreate => METHOD_HEARTBEAT_CREATE,
    HeartbeatUpdate => METHOD_HEARTBEAT_UPDATE,
    HeartbeatList => METHOD_HEARTBEAT_LIST,
    HeartbeatPause => METHOD_HEARTBEAT_PAUSE,
    HeartbeatResume => METHOD_HEARTBEAT_RESUME,
    HeartbeatDelete => METHOD_HEARTBEAT_DELETE,
    HeartbeatHistory => METHOD_HEARTBEAT_HISTORY,
    UsageGet => METHOD_USAGE_GET,
    UsageRefresh => METHOD_USAGE_REFRESH,
    RtkStatus => METHOD_RTK_STATUS,
    RtkInstall => METHOD_RTK_INSTALL,
    RtkWire => METHOD_RTK_WIRE,
    ClientFocus => METHOD_CLIENT_FOCUS,
    RequestCancel => METHOD_REQUEST_CANCEL,
}

/// Method name for connection handshake and capability negotiation.
pub const METHOD_INITIALIZE: &str = "initialize";
/// Method name for Daemon health and environment status.
pub const METHOD_DAEMON_STATUS: &str = "daemon.status";
/// Method name for requesting a graceful Daemon restart.
pub const METHOD_DAEMON_RESTART: &str = "daemon.restart";
/// Request graceful Daemon shutdown.
pub const METHOD_DAEMON_SHUTDOWN: &str = "daemon.shutdown";
/// Method name for listing Store entries.
pub const METHOD_CONFIG_LIST: &str = "config.list";
/// Method name for reading a single Store file.
pub const METHOD_CONFIG_READ: &str = "config.read";
/// Method name for adopting an external/native file into the Store.
pub const METHOD_CONFIG_ADOPT: &str = "config.adopt";
/// Write a drifted native file back to its recorded Store source.
pub const METHOD_CONFIG_ADOPT_INTO_SOURCE: &str = "config.adopt_into_source";
/// Method name for regenerating native Harness Agent config from the Store.
pub const METHOD_CONFIG_REGENERATE: &str = "config.regenerate";
/// Method name for importing a file into the Store.
pub const METHOD_CONFIG_IMPORT_FILE: &str = "config.import_file";
/// Method name for evaluating Effective config for a directory and Harness.
pub const METHOD_EFFECTIVE_COMPUTE: &str = "effective.compute";
/// Method name for suggesting workspace directories (recent + discovered git repos).
pub const METHOD_DIRECTORIES_SUGGEST: &str = "directories.suggest";
/// Method name for listing installed Skill packages.
pub const METHOD_PACKAGES_LIST: &str = "packages.list";
/// Method name for discovering skills inside a git repository before installing.
pub const METHOD_PACKAGES_DISCOVER: &str = "packages.discover";
/// Method name for installing a Skill package.
pub const METHOD_PACKAGES_ADD: &str = "packages.add";
/// Method name for checking upstream updates on installed Skill packages.
pub const METHOD_PACKAGES_CHECK_UPDATES: &str = "packages.check_updates";
/// Method name for updating installed Skill packages.
pub const METHOD_PACKAGES_UPDATE: &str = "packages.update";
/// Method name for removing an installed Skill package.
pub const METHOD_PACKAGES_REMOVE: &str = "packages.remove";
/// Method name for inspecting Store git sync status.
pub const METHOD_SYNC_STATUS: &str = "sync.status";
/// Method name for running Store git sync and regenerating native files.
pub const METHOD_SYNC_RUN: &str = "sync.run";
/// Manage Relay clients and invitations.
pub const METHOD_RELAY_MANAGE: &str = "relay.manage";
/// Method name for reading Machine-local Daemon settings.
pub const METHOD_SETTINGS_GET: &str = "settings.get";
/// Method name for updating Machine-local Daemon settings.
pub const METHOD_SETTINGS_UPDATE: &str = "settings.update";
/// Method name for adding an existing git repository as a Workspace.
pub const METHOD_WORKSPACE_ADD: &str = "workspace.add";
/// Method name for listing registered Workspaces.
pub const METHOD_WORKSPACE_LIST: &str = "workspace.list";
/// Method name for creating a Session in a Workspace.
pub const METHOD_SESSION_CREATE: &str = "session.create";
/// Method name for listing Sessions.
pub const METHOD_SESSION_LIST: &str = "session.list";
/// Method name for fetching a single Session.
pub const METHOD_SESSION_GET: &str = "session.get";
/// Method name for sending a prompt to a Session.
pub const METHOD_SESSION_PROMPT: &str = "session.prompt";
/// Method name for cancelling an active Session turn.
pub const METHOD_SESSION_CANCEL: &str = "session.cancel";
/// Method name for switching the model of a running Session.
pub const METHOD_SESSION_SET_MODEL: &str = "session.set_model";
/// Method name for switching the mode of a running Session.
pub const METHOD_SESSION_SET_MODE: &str = "session.set_mode";
/// Method name for answering a pending Session permission request.
pub const METHOD_SESSION_PERMISSION: &str = "session.permission";
/// Method name for archiving a Session and terminating its agent process.
pub const METHOD_SESSION_ARCHIVE: &str = "session.archive";
/// Method name for subscribing to a Session and replaying missed events.
pub const METHOD_SESSION_SUBSCRIBE: &str = "session.subscribe";

/// Notification emitted when Store or native config files change.
pub const NOTIFY_CONFIG_CHANGED: &str = "config.changed";
/// Notification emitted when Store git sync status changes.
pub const NOTIFY_SYNC_STATUS_CHANGED: &str = "sync.status_changed";
/// Notification emitted when installed Skill packages change.
pub const NOTIFY_PACKAGES_CHANGED: &str = "packages.changed";
/// Notification emitted when a Session produces a live event.
pub const NOTIFY_SESSION_EVENT: &str = "session.event";

/// Wire identifier for an Agent config category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigCategoryKind {
    /// Rules (project instructions, `rules/*.md`, and Role instructions).
    Rules,
    /// Skills (`skills/*/SKILL.md`).
    Skills,
    /// MCP server configurations (`mcp/*.toml`).
    Mcp,
    /// Permission policies and hooks (`policies/*.toml`, `hooks/*.toml`).
    Policy,
    /// Slash commands (`commands/*.md`).
    Commands,
    /// Custom agent definitions (`agents/*.md`).
    Agents,
    /// Role definitions (`roles/*.toml`).
    Roles,
    /// Lineup definitions (`lineups/*.toml`).
    Lineups,
    /// Store settings (`settings.toml`).
    Settings,
}

/// Client capability flags sent during `initialize`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "JSON-RPC initialize capability flags map directly to boolean wire fields"
)]
pub struct ClientCapabilities {
    /// Client understands the `progress_changed` Session event.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub session_progress: bool,
    /// Client understands `agent_image_attached` Session events and `session.image.read`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub agent_images: bool,
    /// Supports native Rich View events.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rich_views: bool,
    /// Client supports receiving live `config.changed` / `sync.status_changed` / `packages.changed` pushes.
    #[serde(default)]
    pub live_notifications: bool,
    /// Client reads the lists again on `lists.changed`. The Daemon sends it to no other Client.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub list_notifications: bool,
}

/// Daemon capability flags returned from `initialize`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "JSON-RPC initialize capability flags map directly to boolean wire fields"
)]
pub struct DaemonCapabilities {
    /// Daemon emits live file-watch and command-completion notifications.
    pub live_notifications: bool,
    /// Daemon supports Phase 1 Agent config management RPCs.
    pub agent_config: bool,
    /// Daemon supports Skill package management RPCs.
    pub skill_packages: bool,
    /// Daemon supports Store git sync RPCs.
    pub store_sync: bool,
    /// Daemon supports Workspace and ACP Session RPCs.
    #[serde(default)]
    pub sessions: bool,
    /// Daemon can list and activate Lineups.
    #[serde(default)]
    pub lineups: bool,
    /// Daemon can report account Usage limits.
    #[serde(default)]
    pub usage: bool,
    /// Daemon announces each change of the Workspace and Session lists with
    /// `lists.changed`. Without it a Client has to ask again and again.
    #[serde(default)]
    pub list_notifications: bool,
    /// Daemon offers the always-on `display` MCP server and `session.image.read`.
    #[serde(default)]
    pub agent_images: bool,
    /// Supports native Rich View events.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rich_views: bool,
    /// Harnesses supported by this Daemon build.
    pub supported_harnesses: Vec<HarnessKind>,
}

/// Parameters for `initialize`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitializeParams {
    /// Integer protocol version spoken by the Client.
    pub protocol_version: ProtocolVersion,
    /// Fresh Client challenge. Absent only when decoding an older Client request.
    pub nonce: Option<[u8; 32]>,
    /// Human-readable Client name (e.g. `"zaino"`).
    pub client_name: ClientName,
    /// Client semantic version.
    pub client_version: String,
    /// Optional capability flags advertised by the Client.
    #[serde(default)]
    pub capabilities: ClientCapabilities,
}

/// Result returned by `initialize`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitializeResult {
    /// True when paths belong to a container filesystem.
    #[serde(default)]
    pub container: bool,
    /// Container directory prefixes mapped to their host directories.
    #[serde(default)]
    pub host_paths: std::collections::BTreeMap<String, String>,
    /// Negotiated integer protocol version.
    pub protocol_version: ProtocolVersion,
    /// Daemon proof of possession, checked before the Client trusts the result.
    pub daemon_proof: Option<[u8; 32]>,
    /// Daemon crate version.
    pub daemon_version: String,
    /// Configured Machine name, if any.
    pub machine: Option<String>,
    /// Capabilities enabled on this Daemon.
    pub capabilities: DaemonCapabilities,
}

/// Result returned by `daemon.status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStatusResult {
    /// Daemon crate version.
    pub version: String,
    /// Wire protocol version.
    pub protocol_version: ProtocolVersion,
    /// Configured Machine name, if any.
    pub machine: Option<String>,
    /// Store root path (`~/.zaino`).
    pub store_root: String,
    /// Daemon OS config directory.
    pub config_dir: String,
    /// Daemon OS data directory.
    pub data_dir: String,
    /// Configured git remote URL, if any.
    pub remote: Option<String>,
    /// Harnesses supported by this Daemon.
    pub supported_harnesses: Vec<HarnessKind>,
}

/// Result returned by `daemon.restart`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonRestartResult {
    /// Whether the restart signal was accepted.
    pub accepted: bool,
    /// Human-readable status message.
    pub message: String,
}

/// Result returned by `daemon.shutdown`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonShutdownResult {
    /// Whether the Daemon accepted the shutdown request.
    pub accepted: bool,
}

/// Parameters for `config.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigListParams {
    /// Optional category filter.
    #[serde(default)]
    pub category: Option<ConfigCategoryKind>,
}

/// Summary of a single Store entry returned by `config.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreEntrySummary {
    /// Store-relative POSIX path (e.g. `"rules/style.md"`).
    pub path: String,
    /// Entry category.
    pub category: ConfigCategoryKind,
    /// Display name or stem.
    pub name: String,
    /// Approximate token estimate when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approx_tokens: Option<usize>,
    /// Whether a native target generated from this entry has Drift.
    #[serde(default)]
    pub drifted: bool,
    /// Absolute native target path while this entry has Drift.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_path: Option<String>,
    /// Whether the native target maps 1:1 to this Store file and can be adopted.
    #[serde(default)]
    pub one_to_one: bool,
    /// Whether Adopt into existing source is available for this native target.
    #[serde(default)]
    pub adopt_into_source: bool,
}

/// Result returned by `config.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigListResult {
    /// Sorted Store entries.
    pub entries: Vec<StoreEntrySummary>,
}

/// Parameters for `config.read`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigReadParams {
    /// Store-relative POSIX path (e.g. `"rules/style.md"`).
    pub path: String,
}

/// Result returned by `config.read`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigReadResult {
    /// Store-relative POSIX path.
    pub path: String,
    /// UTF-8 file contents.
    pub content: String,
}

/// Parameters for `config.adopt` and `config.adopt_into_source`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigAdoptParams {
    /// Absolute path to an existing native or project file to adopt into the Store.
    pub source_path: String,
    /// Store-relative destination path (e.g. `"rules/adopted.md"`).
    pub store_path: String,
}

/// Result returned by `config.adopt` and `config.adopt_into_source`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigAdoptResult {
    /// Store-relative destination path written.
    pub store_path: String,
    /// Number of bytes written.
    pub bytes_written: usize,
    /// Number of secret candidates omitted from the adopted content.
    #[serde(default)]
    pub skipped_secret_count: usize,
}

/// Parameters for `config.import_file`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigImportFileParams {
    /// Absolute path to a local file to import into the Store.
    pub source_path: String,
    /// Optional Store-relative destination. When set it must equal the Daemon's
    /// classified destination.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_path: Option<String>,
    /// Whether an existing Store destination may be replaced.
    #[serde(default)]
    pub overwrite: bool,
    /// Store-relative paths the Client showed in its overwrite confirmation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub confirmed_paths: Vec<String>,
    /// Opaque identifier from the Daemon's overwrite confirmation response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_preview: Option<String>,
}

/// Result returned by `config.import_file`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigImportFileResult {
    /// Store-relative destination path written.
    pub store_path: String,
    /// Number of bytes written.
    pub bytes_written: usize,
    /// Number of secret candidates omitted from the imported content.
    #[serde(default)]
    pub skipped_secret_count: usize,
}

/// Parameters for `config.regenerate`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigRegenerateParams {
    /// Absolute native target paths to overwrite even when they have Drift.
    #[serde(default)]
    pub overwrite: Vec<String>,
}

/// Method name for listing pending commands or granting Machine-local approval.
pub const METHOD_CONFIG_APPROVE: &str = "config.approve";

/// Result returned by `config.regenerate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigRegenerateResult {
    /// Active Machine identity used for generation.
    pub machine: String,
    /// Native target file paths written or updated.
    pub written_files: Vec<String>,
    /// Stale native target file paths removed.
    pub removed_files: Vec<String>,
    /// Drifted stale native target file paths skipped.
    pub skipped_drifted: Vec<String>,
    /// Non-fatal generation warnings.
    pub warnings: Vec<String>,
    /// Per-entry generation errors.
    pub entry_errors: Vec<String>,
    /// Commands withheld until approved on this Machine.
    #[serde(default)]
    pub pending_approvals: Vec<PendingApproval>,
}

/// Source of a pending approval. Older Daemons omit the kind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalKind {
    /// A native hook.
    Hook,
    /// An MCP server.
    McpServer,
    /// A guarded Harness setting.
    GuardedSetting,
    /// A Workspace setup or check script.
    WorkspaceScript,
    /// No reliable description is available.
    #[default]
    #[serde(other)]
    Unknown,
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

/// A withheld command and its redacted native command previews.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingApproval {
    /// What would run or change.
    #[serde(default, skip_serializing_if = "is_default")]
    pub kind: ApprovalKind,
    /// True for omitted content. Older Daemons leave completeness unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redacted: Option<bool>,
    /// Stable identifier for this normalized command entry.
    pub id: String,
    /// Harness that would receive the command.
    pub harness: String,
    /// Store-relative source of the command.
    pub store_path: String,
    /// Previous native command, when identifiable.
    pub old: Option<String>,
    /// The Daemon did not look for a previous command, so `old` says nothing about one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub old_not_compared: bool,
    /// Proposed native command.
    pub new: String,
}

impl PendingApproval {
    /// Clients must withhold approval unless the Daemon supplied a complete preview.
    pub fn has_complete_preview(&self) -> bool {
        if self.new.trim().is_empty() {
            return false;
        }
        match self.kind {
            // Older Daemons always sent the whole Workspace script, but could
            // omit parts of native previews without marking them.
            ApprovalKind::Unknown => self.harness == "workspace" && self.redacted.is_none(),
            _ => self.redacted == Some(false),
        }
    }
}

/// Parameters for `config.approve`. An empty list requests pending commands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigApproveParams {
    /// Pending IDs the caller has reviewed.
    #[serde(default)]
    pub ids: Vec<String>,
}

/// Result returned by `config.approve`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigApproveResult {
    /// Number of approvals recorded.
    pub approved: usize,
    /// Commands still pending.
    pub pending_approvals: Vec<PendingApproval>,
}

/// Parameters for `effective.compute`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveComputeParams {
    /// Target directory to inspect.
    pub dir: String,
    /// Target Harness.
    pub harness: HarnessKind,
    /// Optional Role identifier for Role preview.
    #[serde(default)]
    pub role: Option<String>,
    /// Whether to probe MCP servers discovered in untrusted Project/ancestor config.
    #[serde(default)]
    pub probe_project_mcp: bool,
}

/// Whether an Effective config item loads at session start or on demand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoadTimingKind {
    /// Loaded into the initial session context (`At start`).
    AtStart,
    /// Loaded lazily when triggered or invoked (`On demand`).
    OnDemand,
}

/// Provenance classification for an Effective config row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ItemSourceDto {
    /// Generated from the Zaino Store.
    Zaino {
        /// Store-relative source path.
        store_path: String,
        /// Whether the native target on disk has drifted from the last generated hash.
        drifted: bool,
        /// Whether a same-name Project item overrides this Store item.
        overridden_by_project: bool,
    },
    /// Discovered in the target directory or an allowed parent directory.
    Project,
    /// Native Harness file/entry not managed by Zaino.
    Unmanaged,
    /// Home Harness configuration discovered as a parent directory.
    Leak {
        /// Why this item loads.
        reason: String,
        /// How to avoid the leak.
        hint: String,
    },
}

/// Estimated `≈` token count for an Effective config row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TokenEstimateDto {
    /// Known `chars / 4` estimate.
    Exact {
        /// Approximate token count.
        tokens: usize,
    },
    /// Unreachable or unexpanded item.
    Unknown {
        /// Explanation shown next to the row.
        hint: String,
    },
}

/// Single row in `effective.compute` output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveConfigRowDto {
    /// Display name.
    pub name: String,
    /// Native, Project, or Store path.
    pub path: String,
    /// Category (`rules`, `skills`, `mcp`, `policy`).
    pub category: ConfigCategoryKind,
    /// Whether this row loads `At start` or `On demand`.
    pub timing: LoadTimingKind,
    /// Provenance classification.
    pub source: ItemSourceDto,
    /// Estimated `≈` tokens.
    pub tokens: TokenEstimateDto,
}

/// Result returned by `effective.compute`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveComputeResult {
    /// Evaluated directory path.
    pub dir: String,
    /// Evaluated Harness.
    pub harness: HarnessKind,
    /// Active Machine identity.
    pub machine: String,
    /// Previewed Role identifier, if any.
    pub role_id: Option<String>,
    /// Previewed Role display name, if any.
    pub role_name: Option<String>,
    /// Resolved policy identifier for this Harness and Role.
    ///
    /// Absent from older Daemons that do not report the resolved policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_id: Option<String>,
    /// Whether the Harness executable is installed on `PATH`.
    pub harness_installed: bool,
    /// Non-fatal issue when the target directory is missing or unreadable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory_issue: Option<String>,
    /// Effective config rows.
    pub rows: Vec<EffectiveConfigRowDto>,
    /// Total `At start` approximate tokens.
    pub total_at_start_tokens: usize,
    /// Non-fatal evaluation warnings.
    pub warnings: Vec<String>,
}

/// Parameters for `directories.suggest`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectoriesSuggestParams {
    /// Optional search roots override (defaults to configured `search_roots`).
    #[serde(default)]
    pub search_roots: Option<Vec<String>>,
    /// Maximum number of suggested directories to return.
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Reason a directory was suggested.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectoryOrigin {
    /// Listed in `recent_directories`.
    Recent,
    /// Discovered git repository under a configured search root.
    GitRepo,
}

/// Suggested directory entry returned by `directories.suggest`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuggestedDirectory {
    /// Directory path.
    pub path: String,
    /// Directory basename.
    pub name: String,
    /// How this directory was discovered.
    pub origin: DirectoryOrigin,
}

/// Result returned by `directories.suggest`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectoriesSuggestResult {
    /// Suggested directories ordered by recency then name.
    pub directories: Vec<SuggestedDirectory>,
}

pub use crate::packages::{
    PackageListItemDto, PackageSkillPatchDto, PackagesListResult, UpstreamStatusDto,
};

/// Parameters for `packages.discover`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackagesDiscoverParams {
    /// Git repository URL or local path.
    pub repo: String,
    /// Optional branch, tag, or commit ref to inspect.
    #[serde(default)]
    pub git_ref: Option<String>,
}

/// Discovered skill metadata inside a remote/local git repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredSkillDto {
    /// Skill name.
    pub name: String,
    /// Repository-relative path to the skill directory.
    pub rel_path: String,
    /// Detected license name, if any.
    pub license: Option<String>,
}

/// Result returned by `packages.discover`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackagesDiscoverResult {
    /// Repository URL or path.
    pub repo: String,
    /// Resolved commit SHA.
    pub commit: String,
    /// Discovered skills.
    pub skills: Vec<DiscoveredSkillDto>,
}

/// Parameters for `packages.add`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackagesAddParams {
    /// Git repository URL or local path.
    pub repo: String,
    /// Optional branch, tag, or commit ref to pin.
    #[serde(default)]
    pub git_ref: Option<String>,
    /// Optional skill paths/names to vendor (empty installs all discovered skills).
    #[serde(default)]
    pub skills: Vec<String>,
}

/// Result returned by `packages.add`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackagesAddResult {
    /// Installed package name.
    pub name: String,
    /// Installed commit SHA.
    pub commit: String,
    /// Installed skill names.
    pub skills: Vec<String>,
    /// Path to `THIRD_PARTY_NOTICES.md`.
    pub notices_path: String,
}

/// Update status entry returned by `packages.check_updates`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageUpdateCheckDto {
    /// Package name.
    pub name: String,
    /// Currently installed commit SHA.
    pub current_commit: String,
    /// Upstream status.
    pub upstream: UpstreamStatusDto,
}

/// Result returned by `packages.check_updates`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackagesCheckUpdatesResult {
    /// Per-package upstream status.
    pub packages: Vec<PackageUpdateCheckDto>,
}

/// Parameters for `packages.update`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackagesUpdateParams {
    /// Optional package name (updates all when `None`).
    #[serde(default)]
    pub name: Option<String>,
    /// Optional new ref to switch to (requires `name`).
    #[serde(default)]
    pub git_ref: Option<String>,
    /// Write git conflict markers into Store files instead of aborting.
    #[serde(default)]
    pub write_conflicts: bool,
}

/// Per-package outcome returned by `packages.update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageUpdateOutcomeDto {
    /// Package name.
    pub name: String,
    /// Commit SHA before update.
    pub old_commit: String,
    /// Commit SHA after update.
    pub new_commit: String,
    /// Whether the commit or ref changed.
    pub updated: bool,
    /// Conflicting Store-relative paths.
    pub conflicts: Vec<String>,
}

/// Result returned by `packages.update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackagesUpdateResult {
    /// Per-package update outcomes.
    pub outcomes: Vec<PackageUpdateOutcomeDto>,
}

/// Error kind for a `packages.update` merge conflict.
pub const PACKAGE_UPDATE_MERGE_CONFLICT_KIND: &str = "merge_conflict";

/// Structured JSON-RPC error data for a `packages.update` merge conflict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageUpdateConflictData {
    /// Error kind marker; equals [`PACKAGE_UPDATE_MERGE_CONFLICT_KIND`] for merge conflicts.
    pub kind: String,
    /// Package names that hit conflicts.
    #[serde(default)]
    pub packages: Vec<String>,
    /// Conflicting Store-relative paths.
    #[serde(default)]
    pub conflicts: Vec<String>,
}

impl PackageUpdateConflictData {
    /// Builds merge-conflict error data with the canonical kind marker.
    pub fn merge_conflict(packages: Vec<String>, conflicts: Vec<String>) -> Self {
        Self {
            kind: PACKAGE_UPDATE_MERGE_CONFLICT_KIND.to_owned(),
            packages,
            conflicts,
        }
    }
}

/// Parameters for `packages.remove`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackagesRemoveParams {
    /// Installed package name to remove.
    pub name: String,
    /// Remove modified or unverified skills instead of refusing.
    #[serde(default)]
    pub force: bool,
}

/// Result returned by `packages.remove`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackagesRemoveResult {
    /// Removed package name.
    pub name: String,
    /// Local skill names removed from the Store.
    pub removed_skills: Vec<String>,
}

/// Result returned by `sync.status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncStatusResult {
    /// Whether the Store is a git repository.
    pub initialized: bool,
    /// Configured remote URL, if any.
    pub remote: Option<String>,
    /// Current branch name, if any.
    pub branch: Option<String>,
    /// Whether the Store working tree has uncommitted changes.
    pub dirty: bool,
    /// Commits ahead of upstream, if known.
    pub ahead: u32,
    /// Commits behind upstream, if known.
    pub behind: u32,
    /// High-level sync state label (`"idle"`, `"dirty"`, `"ahead"`, `"behind"`, `"diverged"`, `"unknown"`, `"no_remote"`, `"uninitialized"`).
    pub state: String,
}

/// Result returned by `sync.run`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncRunResult {
    /// Whether local Store changes were committed.
    pub committed: bool,
    /// Whether `git pull --rebase` ran against the remote.
    pub rebased: bool,
    /// Whether `git push` ran against the remote.
    pub pushed: bool,
    /// Number of native files written by post-sync `generate`.
    pub generated_files: usize,
    /// Commands withheld until approved on this Machine.
    #[serde(default)]
    pub pending_approvals: Vec<PendingApproval>,
    /// Human-readable summary message.
    pub message: String,
}

/// Result returned by `settings.get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsGetResult {
    /// Whether this Machine reads GitHub Tickets.
    #[serde(default = "tickets_enabled")]
    pub show_github_tickets: bool,
    /// Configured Machine name, if any.
    pub machine: Option<String>,
    /// Configured Store git remote URL, if any.
    pub remote: Option<String>,
    /// Configured workspace search roots for `directories.suggest`.
    pub search_roots: Vec<String>,
    /// Recorded recent workspace directories for `directories.suggest`.
    pub recent_directories: Vec<String>,
}

/// Parameters for `settings.update`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsUpdateParams {
    /// Change GitHub reads for this Machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_github_tickets: Option<bool>,
    /// Optional new Machine name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    /// Optional new remote URL (`Some(Some(url))` sets, `Some(None)` clears, `None` leaves unchanged).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "double_option::serialize",
        deserialize_with = "double_option::deserialize"
    )]
    pub remote: Option<Option<String>>,
    /// Optional replacement list of search roots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search_roots: Option<Vec<String>>,
    /// Optional replacement list of recent directories.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recent_directories: Option<Vec<String>>,
}

const fn tickets_enabled() -> bool {
    true
}

mod double_option {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[expect(
        clippy::ref_option,
        clippy::option_option,
        reason = "serde passes the field by reference and the tri-state must stay explicit"
    )]
    pub(super) fn serialize<S>(
        value: &Option<Option<String>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match value {
            Some(value) => value.serialize(serializer),
            None => serializer.serialize_none(),
        }
    }

    #[expect(
        clippy::option_option,
        reason = "the wire field must distinguish absent, clear, and set"
    )]
    pub(super) fn deserialize<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
    where
        D: Deserializer<'de>,
    {
        Option::<String>::deserialize(deserializer).map(Some)
    }
}

/// Payload for `config.changed` notifications.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigChangedNotification {
    /// Affected relative or native paths.
    pub paths: Vec<String>,
    /// Reason for the notification (`"filesystem"`, `"adopt"`, `"import_file"`, `"regenerate"`, `"sync"`, `"lineup.update"`).
    pub reason: String,
}

/// Payload for `sync.status_changed` notifications.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncStatusChangedNotification {
    /// Updated Store sync status.
    pub status: SyncStatusResult,
}

/// Payload for `packages.changed` notifications.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackagesChangedNotification {
    /// Reason for the notification (`"filesystem"`, `"add"`, `"update"`, `"remove"`).
    pub reason: String,
}

/// Wire representation of a registered Workspace on the Daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceDto {
    /// Stable Daemon-assigned Workspace identifier.
    pub id: String,
    /// Canonical filesystem path of the git repository or worktree.
    pub path: String,
    /// Display name derived from the directory name.
    pub name: String,
    /// Current git branch name, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Unix epoch milliseconds when the Workspace was added.
    pub created_at_ms: u64,
    /// Whether this Workspace is a worktree managed by the Daemon under its Workspace root.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub managed_worktree: bool,
    /// Whether the folder at `path` is gone or no longer holds the registered repository.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub missing: bool,
}

/// Parameters for `workspace.add`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceAddParams {
    /// Filesystem path to an existing git repository.
    pub path: String,
    /// Canonical `--git-common-dir` confirmed by the user when adding a
    /// linked worktree of a repository that Zaino has not yet registered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_common_dir: Option<String>,
}

/// Result returned by `workspace.add`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceAddResult {
    /// Added or existing Workspace entry.
    pub workspace: WorkspaceDto,
}

/// Result returned by `workspace.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceListResult {
    /// Registered Workspaces in insertion/sorted order.
    pub workspaces: Vec<WorkspaceDto>,
}

/// Method name for reporting whether this Client window is active.
pub const METHOD_CLIENT_FOCUS: &str = "client.focus";

/// Parameters for `client.focus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientFocusParams {
    /// Whether this Client window is currently active.
    pub focused: bool,
}

/// Live attention notice, separate from replayable history.
pub const NOTIFY_SESSION_ATTENTION: &str = "session.attention";

/// Session transition that needs user attention.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionKind {
    /// A permission decision is pending.
    NeedsYou,
    /// The turn finished.
    Completed,
    /// The Session failed.
    Error,
}

/// Identity and cause of a live Session notice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionAttention {
    /// Session on the sending Daemon.
    pub session_id: String,
    /// Sequence of the associated state change.
    pub seq: u64,
    /// Reason to notify.
    pub kind: AttentionKind,
    /// Set when a Schedule request of this Session waits for the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule_request: Option<String>,
}

/// Daemon-reported Session state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStateKind {
    /// Agent requested permission and is waiting for the user.
    NeedsYou,
    /// Agent is actively streaming a turn.
    Running,
    /// Prompt was submitted and Daemon is waiting for the agent's first reply.
    WaitingForReply,
    /// Agent crashed or failed.
    Error,
    /// Session is idle and ready for the next prompt.
    Idle,
}

/// User decision for a pending Session permission request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionDecision {
    /// Allow the requested tool call.
    Allow,
    /// Deny the requested tool call.
    Deny,
}

/// Option presented by an ACP agent in `session/request_permission`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionOptionDto {
    /// ACP option identifier.
    pub option_id: String,
    /// Human-readable option label.
    pub name: String,
    /// ACP option kind (e.g. `"allow_once"`, `"reject_once"`).
    pub kind: String,
}

/// A choice advertised by the Harness for the Session's model or mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSelectionOption {
    /// Harness-assigned choice identifier.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Optional explanation supplied by the Harness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// The current model or mode and the choices available in the live Session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSelection {
    /// Current Harness-assigned choice identifier.
    pub current_id: String,
    /// Display name of `current_id`, retained when `available` is cleared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_name: Option<String>,
    /// An empty list means the Client should hide the switch control.
    pub available: Vec<SessionSelectionOption>,
}

/// Wire representation of a Daemon Session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "The wire format carries independent Session flags"
)]
pub struct SessionDto {
    /// Git branch when the Session started, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Main repository folder shared by linked worktrees.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// The live adapter accepts ACP steering requests.
    #[serde(default)]
    pub supports_steer: bool,
    /// Progress derived from the Session event log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<crate::SessionProgress>,
    /// Daemon-assigned Session identifier.
    pub id: String,
    /// Parent Workspace identifier.
    pub workspace_id: String,
    /// Harness identifier used by this Session.
    pub harness: String,
    /// Lineup selected when this Session started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lineup_id: Option<String>,
    /// Optional Role name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Optional Session title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Current model, if reported by the Harness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<SessionSelection>,
    /// Current mode, if reported by the Harness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<SessionSelection>,
    /// Current Daemon-reported Session state.
    pub state: SessionStateKind,
    /// Error summary when `state` is `Error`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// True when the Session cannot accept prompts (for example, agent lacks `session/load`).
    #[serde(default)]
    pub read_only: bool,
    /// Reason why the Session is read-only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only_reason: Option<String>,
    /// True when the Session has been archived.
    #[serde(default)]
    pub archived: bool,
    /// True when the effective policy has rules whose enforcement the Harness cannot guarantee.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub policy_rules_unenforced: bool,
    /// Latest per-Session event sequence number.
    pub latest_seq: u64,
    /// Unix epoch milliseconds when the Session was created.
    pub created_at_ms: u64,
    /// Unix epoch milliseconds when the Session was last updated.
    pub updated_at_ms: u64,
}

/// Sequenced event envelope emitted for a Session (`session.event` and replay).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionEventEnvelope {
    /// Daemon Session identifier.
    pub session_id: String,
    /// Monotonically increasing per-Session sequence number (1-based).
    pub seq: u64,
    /// Unix epoch milliseconds when the event was recorded.
    pub timestamp_ms: u64,
    /// Event payload.
    pub event: SessionEventKind,
}

/// Event variants carried inside [`SessionEventEnvelope`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SessionEventKind {
    /// A versioned view. Preserve unknown widgets for older Clients.
    AgentView {
        /// Raw view validated by the display server.
        view: serde_json::Value,
    },
    /// The main plan changed the Session Progress.
    ProgressChanged {
        /// New progress, including an absent Step when the plan clears.
        progress: crate::SessionProgress,
    },
    /// Session state transitioned.
    StateChanged {
        /// New Session state.
        state: SessionStateKind,
        /// Optional transition reason.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        /// Optional error detail when `state == Error`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// User prompt was submitted to the agent.
    PromptSubmitted {
        /// Prompt text.
        text: String,
        /// Optional Client-generated ID that produced this prompt.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_id: Option<PromptId>,
    },
    /// A queued prompt could not start a turn.
    QueuedPromptFailed {
        /// Original text for retry.
        text: String,
        /// Identifies the pending composer row.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_id: Option<PromptId>,
    },
    /// Untrusted child output submitted to the parent Harness.
    ChildResultSubmitted {
        /// Child Session ID.
        session_id: String,
        /// Sequence of the completed child turn.
        turn: u64,
        /// Bounded and escaped prompt sent to the parent.
        text: String,
    },
    /// Agent streamed a text chunk.
    AgentMessageChunk {
        /// Text chunk content.
        text: String,
    },
    /// Agent attached an image file stored in the Session directory.
    AgentImageAttached {
        /// Daemon-assigned image identifier.
        image_id: String,
        /// Sanitized display filename.
        name: String,
        /// Optional caption supplied by the agent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caption: Option<String>,
        /// Verified image media type.
        media_type: crate::ImageMediaType,
        /// Natural pixel width.
        width: u32,
        /// Natural pixel height.
        height: u32,
        /// Total byte length of the stored image copy.
        byte_len: u64,
    },
    /// Agent requested user permission for a tool call.
    PermissionRequested {
        /// Daemon permission request identifier.
        request_id: String,
        /// Optional ACP tool call identifier.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_call_id: Option<String>,
        /// Human-readable description of the requested action.
        title: String,
        /// Store policy file names applied to this Session by the Daemon, if any.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        policy_files: Vec<String>,
        /// Available decision options.
        options: Vec<PermissionOptionDto>,
    },
    /// Pending permission request was answered.
    PermissionResolved {
        /// Daemon permission request identifier.
        request_id: String,
        /// User decision.
        decision: PermissionDecision,
    },
    /// Agent completed the current prompt turn.
    TurnCompleted {
        /// ACP stop reason (e.g. `"end_turn"`, `"cancelled"`).
        stop_reason: String,
    },
    /// The Harness reported a model or mode, or acknowledged a switch.
    ModelModeChanged {
        /// Current model and live choices.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<SessionSelection>,
        /// Current mode and live choices.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<SessionSelection>,
    },
    /// Generic ACP `session/update` payload.
    AgentUpdate {
        /// Raw ACP update object.
        update: serde_json::Value,
    },
}

/// Parameters for `session.create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCreateParams {
    /// Target Workspace identifier.
    pub workspace_id: String,
    /// Harness identifier used when the Daemon has no active Lineup.
    #[serde(default)]
    pub harness: String,
    /// Optional model override for this Session.
    #[serde(default)]
    pub model: Option<String>,
    /// Optional Role name.
    #[serde(default)]
    pub role: Option<String>,
    /// Optional Session title.
    #[serde(default)]
    pub title: Option<String>,
}

/// Result returned by `session.create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCreateResult {
    /// Created Session metadata.
    pub session: SessionDto,
}

mod session_list;
pub use session_list::{SessionListParams, SessionListResult};

/// Parameters for `session.get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionGetParams {
    /// Target Session identifier.
    pub session_id: String,
}

/// Result returned by `session.get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionGetResult {
    /// Session metadata.
    pub session: SessionDto,
}

mod prompt;
pub use prompt::{PromptId, PromptMode, SessionPromptParams, SessionPromptResult};

/// Parameters for `session.cancel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCancelParams {
    /// Target Session identifier.
    pub session_id: String,
}

/// Result returned by `session.cancel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCancelResult {
    /// Updated Session metadata.
    pub session: SessionDto,
}

/// Parameters for `session.set_model`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSetModelParams {
    /// Target Session identifier.
    pub session_id: String,
    /// Advertised Harness model identifier.
    pub model_id: String,
}

/// Result returned by `session.set_model`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSetModelResult {
    /// Updated Session metadata.
    pub session: SessionDto,
}

/// Parameters for `session.set_mode`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSetModeParams {
    /// Target Session identifier.
    pub session_id: String,
    /// Advertised Harness mode identifier.
    pub mode_id: String,
}

/// Result returned by `session.set_mode`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSetModeResult {
    /// Updated Session metadata.
    pub session: SessionDto,
}

/// Parameters for `session.permission`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionPermissionParams {
    /// Target Session identifier.
    pub session_id: String,
    /// Permission request identifier from [`SessionEventKind::PermissionRequested`].
    pub request_id: String,
    /// Allow or deny decision.
    pub decision: PermissionDecision,
    /// Optional explicit ACP `option_id` override.
    #[serde(default)]
    pub option_id: Option<String>,
}

/// Result returned by `session.permission`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionPermissionResult {
    /// Updated Session metadata.
    pub session: SessionDto,
}

/// Parameters for `session.archive`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionArchiveParams {
    /// Target Session identifier.
    pub session_id: String,
}

/// Result returned by `session.archive`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionArchiveResult {
    /// Updated Session metadata.
    pub session: SessionDto,
}

/// Parameters for `session.subscribe`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSubscribeParams {
    /// Target Session identifier.
    pub session_id: String,
    /// Replay events strictly after this sequence number (`None` replays from start).
    #[serde(default)]
    pub after_seq: Option<u64>,
}

/// Effective config recorded when the private Session directory was assembled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionEffectiveConfig {
    /// At-start rows followed by on-demand rows.
    pub rows: Vec<EffectiveConfigRowDto>,
    /// Approximate token count at launch.
    pub total_at_start_tokens: usize,
}

/// Result returned by `session.subscribe`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionSubscribeResult {
    /// Absent for older Sessions and Harnesses without a private config plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_config: Option<SessionEffectiveConfig>,
    /// Current Session metadata.
    pub session: SessionDto,
    /// Replayed events after `after_seq`.
    pub events: Vec<SessionEventEnvelope>,
    /// Highest sequence number included in this snapshot.
    pub latest_seq: u64,
    /// True when more events after the last returned event remain for the next page.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_more: bool,
}

#[cfg(test)]
mod tests {
    use super::{
        EffectiveComputeResult, PromptId, SessionEventKind, SessionPromptParams,
        SettingsUpdateParams,
    };

    #[test]
    fn prompt_id_fields_default_for_old_payloads() {
        assert_eq!(PromptId::new(""), None);
        assert_eq!(PromptId::new("   "), None);
        let id = PromptId::new("abc-123").expect("valid id");
        assert_eq!(id.as_str(), "abc-123");

        let old_params: SessionPromptParams =
            serde_json::from_str(r#"{"session_id":"sess-1","text":"hi"}"#).expect("old params");
        assert_eq!(old_params.prompt_id, None);
        let encoded = serde_json::to_value(&old_params).expect("serialize");
        assert_eq!(
            encoded,
            serde_json::json!({"session_id":"sess-1","text":"hi"})
        );

        let old_event: SessionEventKind =
            serde_json::from_str(r#"{"kind":"prompt_submitted","text":"hi"}"#).expect("old event");
        assert_eq!(
            old_event,
            SessionEventKind::PromptSubmitted {
                text: "hi".to_owned(),
                prompt_id: None,
            }
        );
        let encoded_event = serde_json::to_value(&old_event).expect("serialize");
        assert!(encoded_event.get("prompt_id").is_none());
    }

    #[test]
    fn effective_compute_result_accepts_old_payload_without_policy_id() {
        let old = serde_json::json!({
            "dir": "/work",
            "harness": crate::HarnessKind::DEFAULT.as_str(),
            "machine": "local",
            "role_id": null,
            "role_name": null,
            "harness_installed": true,
            "rows": [],
            "total_at_start_tokens": 0,
            "warnings": [],
        });
        let parsed: EffectiveComputeResult = serde_json::from_value(old).expect("old result");
        assert_eq!(parsed.policy_id, None);
        let serialized = serde_json::to_value(&parsed).expect("serialize");
        assert!(serialized.get("policy_id").is_none());
    }

    #[test]
    fn settings_update_remote_distinguishes_absent_clear_and_set() {
        let absent: SettingsUpdateParams = serde_json::from_str("{}").expect("absent");
        assert_eq!(absent.remote, None);
        assert_eq!(serde_json::to_string(&absent).expect("serialize"), "{}");

        let clear: SettingsUpdateParams =
            serde_json::from_str(r#"{"remote":null}"#).expect("clear");
        assert_eq!(clear.remote, Some(None));
        assert_eq!(
            serde_json::to_string(&clear).expect("serialize"),
            r#"{"remote":null}"#
        );

        let set: SettingsUpdateParams =
            serde_json::from_str(r#"{"remote":"git@example.com:zaino.git"}"#).expect("set");
        assert_eq!(
            set.remote,
            Some(Some("git@example.com:zaino.git".to_owned()))
        );
        assert_eq!(
            serde_json::to_string(&set).expect("serialize"),
            r#"{"remote":"git@example.com:zaino.git"}"#
        );
    }
}
