//! Client state models and GPUI bindings.
pub(crate) mod shared;
pub(crate) mod workspaces;

pub mod agent_config;
pub mod connection;
pub(crate) mod effective;
pub(crate) mod packages;
pub(crate) mod progress;
pub mod routing;
pub(crate) mod settings;
pub(crate) mod sync;

pub use connection::ConnectionState;
pub(crate) use effective::RoleChoice;
pub use packages::{
    AddDialogPhase, AddPackageDialog, AddSkillChoice, ConflictState, DiscoverRequest, PackageBusy,
    PackageCard, PackageSkillRow, PackageToast, PackagesLoaded, SkillPackagesViewModel,
    SkillPatchSummary, UpdateChecks, UpdateState,
};
pub use routing::{AgentConfigMode, NavRoute, ShellState, SidebarItem, SyncBadge};
pub(crate) use settings::{
    ClientSaveQueue, ClientSettings, EditorPreset, SaveFinish, SaveStart, SettingsField,
    SettingsViewModel, client_settings_path,
};
pub(crate) use sync::{SyncAction, SyncToast, SyncViewModel};
