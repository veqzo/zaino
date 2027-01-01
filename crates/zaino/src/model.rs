//! Client state models and GPUI bindings.
pub(crate) mod shared;
pub(crate) mod workspaces;

pub mod agent_config;
pub mod connection;
pub(crate) mod effective;
pub(crate) mod keymap;
pub(crate) mod packages;
pub(crate) mod progress;
pub mod routing;
pub(crate) mod settings;
pub(crate) mod sync;
pub(crate) mod triggers;

pub use connection::{ConnectionState, ReconnectBackoff};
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
pub(crate) use sync::{SyncAction, SyncViewModel};

/// Formats a token count with a thousands separator (`1234` -> `"1,234"`).
#[must_use]
pub(crate) fn format_tokens(tokens: usize) -> String {
    let digits = tokens.to_string();
    let mut formatted = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, character) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            formatted.push(',');
        }
        formatted.push(character);
    }
    formatted
}

#[cfg(test)]
mod tests {
    use super::format_tokens;

    #[test]
    fn token_counts_use_thousands_separators() {
        assert_eq!(format_tokens(0), "0");
        assert_eq!(format_tokens(999), "999");
        assert_eq!(format_tokens(1000), "1,000");
        assert_eq!(format_tokens(1234), "1,234");
        assert_eq!(format_tokens(1_234_567), "1,234,567");
    }
}
