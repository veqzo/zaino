//! Embedded SVG icons and optional bundled font loading for the Zaino Client.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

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

/// Bundled OFL font payloads read from disk before the GPUI app starts.
#[derive(Debug, Default)]
pub struct BundledFonts {
    payloads: Vec<Cow<'static, [u8]>>,
    figtree_loaded: bool,
    geist_mono_loaded: bool,
}

impl BundledFonts {
    /// Reads the expected OFL `.ttf` files from `assets/fonts/`, skipping absent files.
    ///
    /// Call this before starting GPUI so filesystem reads never run on the UI thread.
    pub fn load() -> Self {
        let font_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("assets")
            .join("fonts");
        Self::load_from(&font_dir)
    }

    fn load_from(font_dir: &Path) -> Self {
        let mut fonts = Self::default();

        for filename in EXPECTED_FONT_FILES {
            let path = font_dir.join(filename);
            match std::fs::read(&path) {
                Ok(bytes) => {
                    if filename.starts_with("Figtree") {
                        fonts.figtree_loaded = true;
                    } else if filename.starts_with("GeistMono") {
                        fonts.geist_mono_loaded = true;
                    }
                    fonts.payloads.push(Cow::Owned(bytes));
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

        fonts
    }
}

/// Resolved UI and monospace font family names with safe fallbacks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontFamilies {
    /// UI font family (`Figtree` when bundled, otherwise `.SystemUIFont`).
    pub ui: SharedString,
    /// Monospace font family (`Geist Mono` when bundled, otherwise `.SystemUIFont`).
    pub mono: SharedString,
}

impl FontFamilies {
    fn fallback() -> Self {
        Self {
            ui: SharedString::from(".SystemUIFont"),
            mono: SharedString::from(".SystemUIFont"),
        }
    }
}

fn resolve_font_families(figtree_loaded: bool, geist_mono_loaded: bool) -> FontFamilies {
    let fallback = FontFamilies::fallback();
    FontFamilies {
        ui: if figtree_loaded {
            SharedString::from(crate::theme::layout::FONT_UI)
        } else {
            fallback.ui
        },
        mono: if geist_mono_loaded {
            SharedString::from(crate::theme::layout::FONT_MONO)
        } else {
            fallback.mono
        },
    }
}

/// Registers already-loaded bundled font payloads with the GPUI text system.
///
/// Returns the resolved family names. Missing or invalid payloads fall back cleanly to
/// `.SystemUIFont` instead of panicking.
pub fn register_bundled_fonts(text_system: &TextSystem, fonts: BundledFonts) -> FontFamilies {
    let families = resolve_font_families(fonts.figtree_loaded, fonts.geist_mono_loaded);

    if !fonts.payloads.is_empty()
        && let Err(err) = text_system.add_fonts(fonts.payloads)
    {
        tracing::warn!(error = %err, "failed to register bundled fonts with GPUI text system");
        return FontFamilies::fallback();
    }

    families
}

#[cfg(test)]
mod tests {
    use gpui::AssetSource;

    use super::{
        BundledFonts, EXPECTED_FONT_FILES, FontFamilies, IconName, ZainoAssets,
        resolve_font_families,
    };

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

    #[test]
    fn missing_font_files_load_without_error_and_fall_back_to_system_fonts() {
        let dir = tempfile::TempDir::new().expect("font temp dir");
        let fonts = BundledFonts::load_from(&dir.path().join("fonts-does-not-exist"));
        assert_eq!(fonts.payloads.len(), 0);
        assert!(!fonts.figtree_loaded);
        assert!(!fonts.geist_mono_loaded);

        let families = resolve_font_families(false, false);
        assert_eq!(families, FontFamilies::fallback());
        assert_eq!(families.ui.as_ref(), ".SystemUIFont");
        assert_eq!(families.mono.as_ref(), ".SystemUIFont");
    }

    #[test]
    fn bundled_font_files_set_ui_and_mono_families() {
        let dir = tempfile::TempDir::new().expect("font temp dir");
        for filename in EXPECTED_FONT_FILES {
            std::fs::write(dir.path().join(filename), b"placeholder").expect("write font");
        }

        let fonts = BundledFonts::load_from(dir.path());
        assert_eq!(fonts.payloads.len(), EXPECTED_FONT_FILES.len());
        let families = resolve_font_families(fonts.figtree_loaded, fonts.geist_mono_loaded);
        assert_eq!(families.ui.as_ref(), crate::theme::layout::FONT_UI);
        assert_eq!(families.mono.as_ref(), crate::theme::layout::FONT_MONO);
    }
}
