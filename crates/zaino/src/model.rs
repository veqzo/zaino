//! Pure Client state models (headless, zero GPUI dependencies).

pub mod connection;
pub mod packages;
pub mod routing;

pub use connection::ConnectionState;
pub use packages::{
    AddDialogPhase, AddPackageDialog, AddSkillChoice, ConflictState, PackageCard, PackageSkillRow,
    SkillPackagesViewModel, SkillPatchSummary, UpdateState,
};
pub use routing::{AgentConfigMode, NavRoute, ShellState, SidebarItem, SyncBadge};
