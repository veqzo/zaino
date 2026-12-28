//! External editor presets for per-device Client settings.

use serde::{Deserialize, Serialize};

/// External editor presets from `DESIGN.md` §10.6 and §15.4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum EditorPreset {
    /// Visual Studio Code.
    #[default]
    VsCode,
    /// Cursor.
    Cursor,
    /// Zed.
    Zed,
    /// User-provided command template.
    Custom,
}

impl EditorPreset {
    /// All presets in display order.
    pub const ALL: [Self; 4] = [Self::VsCode, Self::Cursor, Self::Zed, Self::Custom];

    /// Short label used by the settings segmented control.
    pub const fn label(self) -> &'static str {
        match self {
            Self::VsCode => "VS Code",
            Self::Cursor => "Cursor",
            Self::Zed => "Zed",
            Self::Custom => "Custom",
        }
    }

    /// Built-in local command template, if the preset has one.
    pub const fn local_template(self) -> Option<&'static str> {
        match self {
            #[cfg(windows)]
            Self::VsCode => Some("code.cmd --goto {path}:{line}"),
            #[cfg(not(windows))]
            Self::VsCode => Some("code --goto {path}:{line}"),
            #[cfg(windows)]
            Self::Cursor => Some("cursor.cmd --goto {path}:{line}"),
            #[cfg(not(windows))]
            Self::Cursor => Some("cursor --goto {path}:{line}"),
            Self::Zed => Some("zed {path}:{line}"),
            Self::Custom => None,
        }
    }
}
