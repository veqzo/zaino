//! Resolved native filesystem paths and cleanup boundaries for Claude Code.

use std::path::{Path, PathBuf};

/// Environment variable overriding the native config directory.
pub const ENV_NATIVE_CONFIG_DIR: &str = "CLAUDE_CONFIG_DIR";

pub use crate::NativeOverridePaths as ClaudePaths;

impl ClaudePaths {
    /// Builds default Claude Code paths relative to `home_dir`.
    pub fn from_home(home_dir: &Path) -> Self {
        Self {
            root_dir: home_dir.join(".claude"),
            mcp_config_path: home_dir.join(".claude.json"),
        }
    }

    /// Builds both native paths under an explicit config directory.
    pub fn from_override(dir: &Path) -> Self {
        Self::new(dir, dir.join(".claude.json"))
    }

    /// Returns `<root_dir>/settings.json`.
    pub fn settings_path(&self) -> PathBuf {
        self.root_dir.join("settings.json")
    }
}

pub(crate) fn cleanup_boundaries(claude: &ClaudePaths) -> Vec<PathBuf> {
    let root = &claude.root_dir;
    vec![
        root.clone(),
        root.join("rules"),
        root.join("skills"),
        root.join("commands"),
        root.join("agents"),
    ]
}
