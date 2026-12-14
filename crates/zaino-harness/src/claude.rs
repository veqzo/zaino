//! Pure native Agent config planning for Claude Code (`~/.claude` and `~/.claude.json`).

mod carryover;
mod hooks;
mod paths;
mod permissions;
mod plan;
mod settings;

pub(crate) use carryover::carry_over_hooks;
pub use paths::ClaudePaths;
pub(crate) use paths::cleanup_boundaries;
pub(crate) use plan::plan;
pub use settings::claude_setting_requires_approval;
