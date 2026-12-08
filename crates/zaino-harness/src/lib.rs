//! Synchronous Harness adapters and dispatch types for Zaino.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Supported coding-agent Harnesses in Phase 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Harness {
    /// Claude Code CLI.
    Claude,
    /// Antigravity (`agy`) CLI.
    Agy,
}

impl Harness {
    /// All Phase 1 Harnesses in canonical display order.
    pub const ALL: [Self; 2] = [Self::Claude, Self::Agy];

    /// Returns the lowercase config identifier used in Store routing keys.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Agy => "agy",
        }
    }

    /// Returns the human-facing Harness name.
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Agy => "agy",
        }
    }
}

impl fmt::Display for Harness {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
