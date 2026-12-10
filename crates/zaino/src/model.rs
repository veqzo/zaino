//! Pure Client state models (headless, zero GPUI dependencies).

pub mod agent_config;
pub mod connection;
pub mod routing;

pub use connection::ConnectionState;
pub use routing::{AgentConfigMode, NavRoute, ShellState, SidebarItem, SyncBadge};
