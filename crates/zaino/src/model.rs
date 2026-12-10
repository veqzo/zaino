//! Pure Client state models (headless, zero GPUI dependencies).

pub mod connection;
pub(crate) mod packages;
pub mod routing;

pub use connection::ConnectionState;
pub use packages::{
    AddDialogPhase, AddPackageDialog, AddSkillChoice, ConflictState, DiscoverRequest, PackageBusy,
    PackageCard, PackageSkillRow, PackageToast, PackagesLoaded, SkillPackagesViewModel,
    SkillPatchSummary, UpdateChecks, UpdateState,
};
pub use routing::{AgentConfigMode, NavRoute, ShellState, SidebarItem, SyncBadge};
