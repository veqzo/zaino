//! Embedded SVG icons and optional bundled font loading for the Zaino Client.

use std::borrow::Cow;
use std::path::PathBuf;

use gpui::{AssetSource, Result as GpuiResult, SharedString, TextSystem};

/// Logical icon names matching `crates/zaino/assets/icons/*.svg`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IconName {
    /// Claude Code harness icon (`icons/claude.svg`).
    Claude,
    /// Codex harness icon (`icons/codex.svg`).
    Codex,
    /// Gemini CLI harness icon (`icons/gemini.svg`).
    Gemini,
    /// agy harness icon (`icons/agy.svg`).
    Agy,
    /// Planner role icon (`icons/planner.svg`).
    Planner,
    /// Implementer role icon (`icons/implementer.svg`).
    Implementer,
    /// Explorer role icon (`icons/explorer.svg`).
    Explorer,
    /// Reviewer role icon (`icons/reviewer.svg`).
    Reviewer,
    /// Git branch icon (`icons/branch.svg`).
    Branch,
    /// Trash / delete icon (`icons/trash.svg`).
    Trash,
}

impl IconName {
    /// Returns the asset path used with `gpui::svg().path(...)`.
    pub const fn asset_path(self) -> &'static str {
        match self {
            Self::Claude => "icons/claude.svg",
            Self::Codex => "icons/codex.svg",
            Self::Gemini => "icons/gemini.svg",
            Self::Agy => "icons/agy.svg",
            Self::Planner => "icons/planner.svg",
            Self::Implementer => "icons/implementer.svg",
            Self::Explorer => "icons/explorer.svg",
            Self::Reviewer => "icons/reviewer.svg",
            Self::Branch => "icons/branch.svg",
            Self::Trash => "icons/trash.svg",
        }
    }

    /// Returns the embedded SVG bytes for this icon.
    pub const fn svg_bytes(self) -> &'static [u8] {
        match self {
            Self::Claude => include_bytes!("../assets/icons/claude.svg"),
            Self::Codex => include_bytes!("../assets/icons/codex.svg"),
            Self::Gemini => include_bytes!("../assets/icons/gemini.svg"),
            Self::Agy => include_bytes!("../assets/icons/agy.svg"),
            Self::Planner => include_bytes!("../assets/icons/planner.svg"),
            Self::Implementer => include_bytes!("../assets/icons/implementer.svg"),
            Self::Explorer => include_bytes!("../assets/icons/explorer.svg"),
            Self::Reviewer => include_bytes!("../assets/icons/reviewer.svg"),
            Self::Branch => include_bytes!("../assets/icons/branch.svg"),
            Self::Trash => include_bytes!("../assets/icons/trash.svg"),
        }
    }

    /// All 10 icons defined in `DESIGN.md` §4.
    pub const ALL: [Self; 10] = [
        Self::Claude,
        Self::Codex,
        Self::Gemini,
        Self::Agy,
        Self::Planner,
        Self::Implementer,
        Self::Explorer,
        Self::Reviewer,
        Self::Branch,
        Self::Trash,
    ];
}

/// Embedded asset source serving Zaino's 16x16 SVG icon set to GPUI.
#[derive(Debug, Default)]
pub struct ZainoAssets;

impl AssetSource for ZainoAssets {
    fn load(&self, path: &str) -> GpuiResult<Option<Cow<'static, [u8]>>> {
        let bytes = IconName::ALL
            .iter()
            .find(|icon| icon.asset_path() == path)
            .map(|icon| Cow::Borrowed(icon.svg_bytes()));
        Ok(bytes)
    }

    fn list(&self, path: &str) -> GpuiResult<Vec<SharedString>> {
        if path.is_empty() || path == "icons" || path == "icons/" {
            return Ok(IconName::ALL
                .iter()
                .map(|icon| SharedString::from(icon.asset_path()))
                .collect());
        }
        Ok(Vec::new())
    }
}

/// Expected OFL font filenames under `assets/fonts/` (`DESIGN.md` §2).
pub const EXPECTED_FONT_FILES: [&str; 5] = [
    "Figtree-Regular.ttf",
    "Figtree-Medium.ttf",
    "Figtree-SemiBold.ttf",
    "GeistMono-Regular.ttf",
    "GeistMono-Medium.ttf",
];

/// Registers bundled Figtree and Geist Mono `.ttf` files if present on disk.
///
/// Returns the resolved UI font family name (`"Figtree"` if at least one Figtree face loaded,
/// otherwise `.SystemUIFont` fallback).
pub fn register_bundled_fonts(text_system: &TextSystem) -> SharedString {
    let font_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("assets")
        .join("fonts");
    let mut loaded_fonts = Vec::new();
    let mut figtree_loaded = false;

    for filename in EXPECTED_FONT_FILES {
        let path = font_dir.join(filename);
        match std::fs::read(&path) {
            Ok(bytes) => {
                if filename.starts_with("Figtree") {
                    figtree_loaded = true;
                }
                loaded_fonts.push(Cow::Owned(bytes));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                tracing::debug!(
                    font = filename,
                    "bundled OFL font not present; using fallback"
                );
            }
            Err(err) => {
                tracing::warn!(font = filename, error = %err, "failed to read bundled font");
            }
        }
    }

    if !loaded_fonts.is_empty()
        && let Err(err) = text_system.add_fonts(loaded_fonts)
    {
        tracing::warn!(error = %err, "failed to register bundled fonts with GPUI text system");
        return SharedString::from(".SystemUIFont");
    }

    if figtree_loaded {
        SharedString::from(crate::theme::layout::FONT_UI)
    } else {
        SharedString::from(".SystemUIFont")
    }
}

#[cfg(test)]
mod tests {
    use gpui::AssetSource;

    use super::{EXPECTED_FONT_FILES, IconName, ZainoAssets};

    #[test]
    fn all_design_spec_svg_icons_are_embedded_and_valid() {
        let assets = ZainoAssets;
        for icon in IconName::ALL {
            let loaded = assets
                .load(icon.asset_path())
                .expect("asset load")
                .expect("icon bytes present");
            let svg = std::str::from_utf8(&loaded).expect("utf8 svg");
            assert!(svg.contains("viewBox=\"0 0 16 16\""));
            assert!(svg.contains("stroke-width=\"1.5\""));
        }
        assert_eq!(assets.list("icons").expect("list").len(), 10);
        assert_eq!(EXPECTED_FONT_FILES.len(), 5);
    }
}
