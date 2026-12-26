use serde::{Deserialize, Serialize};

/// Wire identifier for a supported Phase 1 Harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessKind {
    /// Anthropic Claude Code.
    Claude,
    /// Antigravity (`agy`).
    Agy,
    /// `OpenAI` Codex CLI.
    Codex,
    /// `OpenCode` CLI.
    #[serde(rename = "opencode")]
    OpenCode,
}

impl HarnessKind {
    /// Supported Harnesses in Client display order.
    pub const ALL: [Self; 4] = [Self::Claude, Self::Agy, Self::Codex, Self::OpenCode];

    /// Initial Harness selected by the Effective config view.
    pub const DEFAULT: Self = Self::Claude;

    /// Stable identifier used on the wire and in config routing.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Agy => "agy",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
        }
    }

    /// Name shown in Client and Daemon output.
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Agy => "agy",
            Self::Codex => "Codex",
            Self::OpenCode => "OpenCode",
        }
    }

    /// Logical asset path for the Harness icon.
    pub const fn icon_path(self) -> &'static str {
        match self {
            Self::Claude => "icons/claude.svg",
            Self::Agy => "icons/agy.svg",
            Self::Codex => "icons/codex.svg",
            Self::OpenCode => "icons/opencode.svg",
        }
    }

    /// Harness identity colour as an RGB value.
    pub const fn identity_rgb(self) -> u32 {
        match self {
            Self::Claude => 0x8b_7c_ff,
            Self::Agy => 0xf5_e5_3b,
            Self::Codex => 0x10_a3_7f,
            Self::OpenCode => 0x3b_82_f6,
        }
    }
}
