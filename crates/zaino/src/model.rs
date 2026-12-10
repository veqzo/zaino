//! Pure Client state models (headless, zero GPUI dependencies).

pub mod connection;
pub mod routing;
pub mod settings;
pub mod sync;

pub use connection::ConnectionState;
pub use routing::{AgentConfigMode, NavRoute, ShellState, SidebarItem, SyncBadge};
pub use settings::{
    ClientSettings, EditorPreset, SettingsField, SettingsViewModel, client_settings_path,
};
pub use sync::{SyncAction, SyncToast, SyncViewModel};
