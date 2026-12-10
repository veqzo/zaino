//! GPUI desktop UI for the Phase 1 Zaino Client (`DESIGN.md` §1–§8, §15.1).

pub(crate) mod segmented;
pub mod shell;
pub mod sidebar;
pub(crate) mod sync_row;
pub(crate) mod text_input;
pub(crate) mod views;

pub mod agent_config;
pub mod pixel_bar;

pub use shell::ZainoShell;
