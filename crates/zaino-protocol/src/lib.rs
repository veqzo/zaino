//! Shared JSON-RPC 2.0 protocol types and handshake primitives for Zaino.

mod attention;
mod auth;
mod bind;
mod completion;
mod diff;
mod file_ref;
mod harness_kind;
pub mod heartbeat;
pub use heartbeat::*;
mod image;
pub mod relay;
pub use file_ref::{is_bidi_or_zero_width_format, parse_file_target};
mod client_name;
mod jsonrpc;
mod lineup;
mod method_rules;
pub use client_name::ClientName;
mod methods;
pub mod noise;
mod packages;
mod progress;
pub mod rich_view;
pub mod upload;
pub use progress::{
    BindingSource, METHOD_SESSION_PROGRESS_PIN, METHOD_SESSION_PROGRESS_REFRESH,
    METHOD_SESSION_PROGRESS_SHOWN, METHOD_SESSION_PROGRESS_UNPIN, ParentSpec, PinProgressParams,
    RefreshProgressResult, SessionProgress, SessionStep, ShownSessionsParams, SpecCounts,
    StepEntry, StepStatus, TicketBinding, TicketData, TicketError, TicketSnapshot, TicketState,
    UNKNOWN_TICKET, main_plan_entries, parse_ticket_reference,
};
pub use upload::METHOD_SESSION_UPLOAD;
mod rtk;
mod text;
mod usage;
pub use rtk::{
    METHOD_RTK_INSTALL, METHOD_RTK_STATUS, METHOD_RTK_WIRE, RtkInstallParams, RtkStatus,
};

use serde::{Deserialize, Serialize};

pub use auth::DaemonAuth;
pub use bind::{BindAddrError, DEFAULT_DAEMON_PORT, ENV_BIND, resolve_bind_addr};
pub use completion::*;
pub use diff::*;
pub use harness_kind::HarnessKind;
pub use image::{
    ImageMediaType, MAX_IMAGE_BYTES, MAX_IMAGE_CHUNK_BYTES, MAX_IMAGE_DIMENSION,
    METHOD_SESSION_IMAGE_READ, SessionImageReadParams, SessionImageReadResult, fit_image_size,
    image_fallback_text, is_valid_image_id,
};
pub use jsonrpc::{
    ACP_HANDSHAKE_TIMEOUT, CancelRequestParams, DOMAIN_ERROR, Frame, FrameTooLarge,
    INCOMPATIBLE_VERSION, INTERNAL_ERROR, INVALID_PARAMS, INVALID_REQUEST, ImportFileErrorData,
    JSONRPC_VERSION, JsonRpcError, JsonRpcNotification, JsonRpcRequest, JsonRpcResponse,
    MAX_FRAME_SIZE_BYTES, METHOD_NOT_FOUND, METHOD_REQUEST_CANCEL, MatchingWorkspaceRef,
    NOT_INITIALIZED, PARSE_ERROR, ReceiverLimits, RequestId, SESSION_RESUME_TIMEOUT,
    SESSION_START_TIMEOUT, SYNC_CONFLICT, SYNC_REMOTE_UNREACHABLE, SyncConflictErrorData,
    SyncRemoteUnreachableErrorData, WS_PING_INTERVAL, WS_READ_TIMEOUT, WorkspaceAddErrorData,
    receiver_limits,
};
pub use lineup::{
    LineupActivateParams, LineupAssignmentDto, LineupDto, LineupListResult, LineupUpdateParams,
    METHOD_LINEUP_ACTIVATE, METHOD_LINEUP_LIST, METHOD_LINEUP_UPDATE, NOTIFY_LINEUP_CHANGED,
};
pub use method_rules::{
    HARNESS_CLIENT_HEADROOM, MethodRule, QUICK_CLIENT_TIMEOUT, RTK_INSTALL_TIMEOUT, RepeatRule,
    SCRIPT_CLIENT_HEADROOM, TimeLimitClass, WORKSPACE_SCRIPT_TIMEOUT, daemon_timeout, method_rule,
    timeout_message,
};
pub use methods::{
    ApprovalKind, AttentionKind, ClientCapabilities, ClientFocusParams, ConfigAdoptParams,
    ConfigAdoptResult, ConfigApproveParams, ConfigApproveResult, ConfigCategoryKind,
    ConfigChangedNotification, ConfigImportFileParams, ConfigImportFileResult, ConfigListParams,
    ConfigListResult, ConfigReadParams, ConfigReadResult, ConfigRegenerateParams,
    ConfigRegenerateResult, DaemonCapabilities, DaemonRestartResult, DaemonShutdownResult,
    DaemonStatusResult, DirectoriesSuggestParams, DirectoriesSuggestResult, DirectoryOrigin,
    DiscoveredSkillDto, EffectiveComputeParams, EffectiveComputeResult, EffectiveConfigRowDto,
    InitializeParams, InitializeResult, ItemSourceDto, LoadTimingKind, METHOD_CLIENT_FOCUS,
    METHOD_CONFIG_ADOPT, METHOD_CONFIG_ADOPT_INTO_SOURCE, METHOD_CONFIG_APPROVE,
    METHOD_CONFIG_IMPORT_FILE, METHOD_CONFIG_LIST, METHOD_CONFIG_READ, METHOD_CONFIG_REGENERATE,
    METHOD_DAEMON_RESTART, METHOD_DAEMON_SHUTDOWN, METHOD_DAEMON_STATUS,
    METHOD_DIRECTORIES_SUGGEST, METHOD_EFFECTIVE_COMPUTE, METHOD_INITIALIZE, METHOD_PACKAGES_ADD,
    METHOD_PACKAGES_CHECK_UPDATES, METHOD_PACKAGES_DISCOVER, METHOD_PACKAGES_LIST,
    METHOD_PACKAGES_REMOVE, METHOD_PACKAGES_UPDATE, METHOD_RELAY_MANAGE, METHOD_RULES,
    METHOD_SESSION_ARCHIVE, METHOD_SESSION_CANCEL, METHOD_SESSION_CREATE, METHOD_SESSION_GET,
    METHOD_SESSION_LIST, METHOD_SESSION_PERMISSION, METHOD_SESSION_PROMPT, METHOD_SESSION_SET_MODE,
    METHOD_SESSION_SET_MODEL, METHOD_SESSION_SUBSCRIBE, METHOD_SETTINGS_GET,
    METHOD_SETTINGS_UPDATE, METHOD_SYNC_RUN, METHOD_SYNC_STATUS, METHOD_WORKSPACE_ADD,
    METHOD_WORKSPACE_LIST, Method, NOTIFY_CONFIG_CHANGED, NOTIFY_PACKAGES_CHANGED,
    NOTIFY_SESSION_ATTENTION, NOTIFY_SESSION_EVENT, NOTIFY_SYNC_STATUS_CHANGED,
    PACKAGE_UPDATE_MERGE_CONFLICT_KIND, PackageListItemDto, PackageSkillPatchDto,
    PackageUpdateCheckDto, PackageUpdateConflictData, PackageUpdateOutcomeDto, PackagesAddParams,
    PackagesAddResult, PackagesChangedNotification, PackagesCheckUpdatesResult,
    PackagesDiscoverParams, PackagesDiscoverResult, PackagesListResult, PackagesRemoveParams,
    PackagesRemoveResult, PackagesUpdateParams, PackagesUpdateResult, PendingApproval,
    PermissionDecision, PermissionOptionDto, PromptId, PromptMode, SessionArchiveParams,
    SessionArchiveResult, SessionAttention, SessionCancelParams, SessionCancelResult,
    SessionCreateParams, SessionCreateResult, SessionDto, SessionEffectiveConfig,
    SessionEventEnvelope, SessionEventKind, SessionGetParams, SessionGetResult, SessionListParams,
    SessionListResult, SessionPermissionParams, SessionPermissionResult, SessionPromptParams,
    SessionPromptResult, SessionSelection, SessionSelectionOption, SessionSetModeParams,
    SessionSetModeResult, SessionSetModelParams, SessionSetModelResult, SessionStateKind,
    SessionSubscribeParams, SessionSubscribeResult, SettingsGetResult, SettingsUpdateParams,
    StoreEntrySummary, SuggestedDirectory, SyncRunResult, SyncStatusChangedNotification,
    SyncStatusResult, TokenEstimateDto, UpstreamStatusDto, WorkspaceAddParams, WorkspaceAddResult,
    WorkspaceDto, WorkspaceListResult,
};
pub use text::{escape_terminal_text, permission_text, progress_text};

/// Current integer wire protocol version negotiated during `initialize`.
pub const PROTOCOL_VERSION: u32 = 3;

/// Environment variable marking a Daemon that the Client started with a parent-death pipe.
///
/// When set, the Daemon watches its standard input on Unix and stops when the write end
/// closes. The Client keeps that end open for its whole lifetime, so a crashed Client
/// takes the auto-started Daemon with it.
pub const ENV_PARENT_WATCH: &str = "ZAINO_PARENT_WATCH";

/// A Store-relative wire path with unambiguous, slash-separated components.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreRelativePath<'a>(&'a str);

impl<'a> StoreRelativePath<'a> {
    /// Validates portable Store path syntax. Callers must also check filesystem links.
    #[must_use]
    pub fn parse(raw: &'a str) -> Option<Self> {
        if raw.starts_with('-') || !raw.split('/').all(|part| is_safe_component(part, true)) {
            return None;
        }
        Some(Self(raw))
    }

    /// Returns the validated path in wire format.
    #[must_use]
    pub const fn as_str(self) -> &'a str {
        self.0
    }
}

/// Checks a Git tree path component for Git aliases and Windows device names.
#[must_use]
pub fn is_safe_tree_component(component: &str) -> bool {
    is_safe_component(component, false)
}

// Keep the established Store wire policy for zero-numbered ports. Package files
// also use Windows names that the filesystem accepts, including COM0 and LPT0.
fn is_safe_component(component: &str, reserve_zero_ports: bool) -> bool {
    if component.is_empty()
        || component.ends_with(['.', ' '])
        || component.contains(['/', '\\', ':', '\0'])
        || is_git_alias_component(component)
    {
        return false;
    }
    let stem = component.split('.').next().unwrap_or_default().trim_end();
    let stem = stem.to_ascii_uppercase();
    !(matches!(
        stem.as_str(),
        "CON" | "NUL" | "PRN" | "AUX" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].into_iter().any(|prefix| {
        stem.strip_prefix(prefix).is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            ) || (reserve_zero_ports && suffix == "0")
        })
    }))
}

/// Returns true when `component` spells the Git metadata directory through a
/// case, trailing dot or space, or Unicode alias recognised by NTFS or HFS+.
///
/// `.git` variants such as `.g\u{200c}it` and `git~1` must never become Store
/// paths because the filesystem can resolve them to the repository directory.
#[must_use]
pub fn is_git_alias_component(component: &str) -> bool {
    let stripped: String = component
        .chars()
        .filter(|c| {
            !matches!(
                *c,
                '\u{200C}'
                    | '\u{200D}'
                    | '\u{200E}'
                    | '\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{206A}'..='\u{206F}'
                    | '\u{FEFF}'
            )
        })
        .collect();
    let trimmed = stripped.trim_end_matches([' ', '.']);
    if trimmed.eq_ignore_ascii_case(".git") {
        return true;
    }
    let Some((prefix, suffix)) = trimmed.split_at_checked(4) else {
        return false;
    };
    prefix.eq_ignore_ascii_case("git~")
        && !suffix.is_empty()
        && suffix.bytes().all(|byte| byte.is_ascii_digit())
}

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

mod worktree;

pub use usage::{
    METHOD_USAGE_GET, METHOD_USAGE_REFRESH, NOTIFY_USAGE_CHANGED, UsageGetResult,
    UsageRefreshParams, UsageSnapshot, UsageStatus, UsageWindowDto,
};
pub use worktree::{
    METHOD_WORKSPACE_ARCHIVE, METHOD_WORKSPACE_CANCEL_OPERATION, METHOD_WORKSPACE_CREATE_WORKTREE,
    METHOD_WORKSPACE_RUN_SCRIPT, NOTIFY_LISTS_CHANGED, NOTIFY_SCRIPT_OUTPUT,
    NOTIFY_WORKSPACE_CHANGED, ScriptOutputEvent, ScriptOutputNotification, WorkspaceArchiveParams,
    WorkspaceChangedNotification, WorkspaceCreateWorktreeParams, WorkspaceOperation,
    WorkspaceRunScriptParams, WorkspaceScript,
};
