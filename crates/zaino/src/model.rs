//! Pure Client state models (headless, zero GPUI dependencies).

pub mod connection;
pub mod routing;
pub(crate) mod settings;
pub(crate) mod sync;

pub use connection::ConnectionState;
pub use routing::{AgentConfigMode, NavRoute, ShellState, SidebarItem, SyncBadge};
pub(crate) use settings::{
    ClientSettings, EditorPreset, SettingsField, SettingsViewModel, client_settings_path,
};
pub(crate) use sync::{SyncAction, SyncToast, SyncViewModel};
