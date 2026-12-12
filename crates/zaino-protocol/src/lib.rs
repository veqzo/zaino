//! Shared JSON-RPC 2.0 protocol types and handshake primitives for Zaino.

mod bind;
mod jsonrpc;
mod methods;

use serde::{Deserialize, Serialize};

pub use bind::{BindAddrError, DEFAULT_DAEMON_PORT, ENV_BIND, resolve_bind_addr};
pub use jsonrpc::{
    DOMAIN_ERROR, INCOMPATIBLE_VERSION, INTERNAL_ERROR, INVALID_PARAMS, INVALID_REQUEST,
    ImportFileErrorData, JSONRPC_VERSION, JsonRpcError, JsonRpcNotification, JsonRpcRequest,
    JsonRpcResponse, MAX_FRAME_SIZE_BYTES, METHOD_NOT_FOUND, NOT_INITIALIZED, PARSE_ERROR,
    RequestId, SYNC_CONFLICT, SYNC_REMOTE_UNREACHABLE, SyncConflictErrorData,
    SyncRemoteUnreachableErrorData,
};
pub use methods::{
    ClientCapabilities, ConfigAdoptParams, ConfigAdoptResult, ConfigCategoryKind,
    ConfigChangedNotification, ConfigImportFileParams, ConfigImportFileResult, ConfigListParams,
    ConfigListResult, ConfigReadParams, ConfigReadResult, ConfigRegenerateParams,
    ConfigRegenerateResult, DaemonCapabilities, DaemonRestartResult, DaemonStatusResult,
    DirectoriesSuggestParams, DirectoriesSuggestResult, DirectoryOrigin, DiscoveredSkillDto,
    EffectiveComputeParams, EffectiveComputeResult, EffectiveConfigRowDto, HarnessKind,
    InitializeParams, InitializeResult, ItemSourceDto, LoadTimingKind, METHOD_CONFIG_ADOPT,
    METHOD_CONFIG_IMPORT_FILE, METHOD_CONFIG_LIST, METHOD_CONFIG_READ, METHOD_CONFIG_REGENERATE,
    METHOD_DAEMON_RESTART, METHOD_DAEMON_STATUS, METHOD_DIRECTORIES_SUGGEST,
    METHOD_EFFECTIVE_COMPUTE, METHOD_INITIALIZE, METHOD_PACKAGES_ADD,
    METHOD_PACKAGES_CHECK_UPDATES, METHOD_PACKAGES_DISCOVER, METHOD_PACKAGES_LIST,
    METHOD_PACKAGES_REMOVE, METHOD_PACKAGES_UPDATE, METHOD_SETTINGS_GET, METHOD_SETTINGS_UPDATE,
    METHOD_SYNC_RUN, METHOD_SYNC_STATUS, NOTIFY_CONFIG_CHANGED, NOTIFY_PACKAGES_CHANGED,
    NOTIFY_SYNC_STATUS_CHANGED, PACKAGE_UPDATE_MERGE_CONFLICT_KIND, PackageListItemDto,
    PackageSkillPatchDto, PackageUpdateCheckDto, PackageUpdateConflictData,
    PackageUpdateOutcomeDto, PackagesAddParams, PackagesAddResult, PackagesChangedNotification,
    PackagesCheckUpdatesResult, PackagesDiscoverParams, PackagesDiscoverResult, PackagesListResult,
    PackagesRemoveParams, PackagesRemoveResult, PackagesUpdateParams, PackagesUpdateResult,
    SettingsGetResult, SettingsUpdateParams, StoreEntrySummary, SuggestedDirectory, SyncRunResult,
    SyncStatusChangedNotification, SyncStatusResult, TokenEstimateDto, UpstreamStatusDto,
};

/// Current integer wire protocol version negotiated during `initialize`.
pub const PROTOCOL_VERSION: u32 = 1;

/// A Store-relative wire path with unambiguous, slash-separated components.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreRelativePath<'a>(&'a str);

impl<'a> StoreRelativePath<'a> {
    /// Validates portable Store path syntax. Callers must also check filesystem links.
    #[must_use]
    pub fn parse(raw: &'a str) -> Option<Self> {
        if raw.starts_with('-') || raw.split('/').any(disallowed_store_component) {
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

fn disallowed_store_component(component: &str) -> bool {
    if component.is_empty()
        || component.ends_with(['.', ' '])
        || component.contains(['\\', ':', '\0'])
        || component.eq_ignore_ascii_case(".git")
    {
        return true;
    }
    if let Some((prefix, suffix)) = component.split_at_checked(4)
        && prefix.eq_ignore_ascii_case("git~")
        && !suffix.is_empty()
        && suffix.bytes().all(|byte| byte.is_ascii_digit())
    {
        return true;
    }
    let stem = component.split('.').next().unwrap_or_default().trim_end();
    let stem = stem.to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON" | "NUL" | "PRN" | "AUX" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].into_iter().any(|prefix| {
        stem.strip_prefix(prefix).is_some_and(|suffix| {
            matches!(
                suffix,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    })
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
