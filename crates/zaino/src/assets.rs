//! Embedded SVG icons and bundled font loading for the Zaino Client.

use std::borrow::Cow;

use gpui::{AssetSource, Result as GpuiResult, SharedString, TextSystem};

use zaino_protocol::HarnessKind;

include!(concat!(env!("OUT_DIR"), "/bundled_fonts.rs"));
include!(concat!(env!("OUT_DIR"), "/bundled_icons.rs"));

/// Logical icon names matching `crates/zaino/assets/icons/*.svg`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IconName {
    /// Icon for a supported Harness.
    Harness(HarnessKind),
    /// Planner role icon (`icons/planner.svg`).
    Planner,
    /// Implementer role icon (`icons/implementer.svg`).
    Implementer,
    /// Explorer role icon (`icons/explorer.svg`).
    Explorer,
    /// Reviewer role icon (`icons/reviewer.svg`).
    Reviewer,
    /// Neutral Role pill icon for Roles without a design icon (`icons/role.svg`).
    Role,
    /// Plain Harness fallback icon for unknown or future Harnesses (`icons/harness.svg`).
    HarnessFallback,
    /// Git branch icon (`icons/branch.svg`).
    Branch,
    /// Send arrow icon (`icons/send.svg`).
    Send,
    /// Trash / delete icon (`icons/trash.svg`).
    Trash,
    /// New session navigation icon (`icons/new-session.svg`).
    NewSession,
    /// Search navigation icon (`icons/search.svg`).
    Search,
    /// Agent config page icon (`icons/agent-config.svg`).
    AgentConfig,
    /// Skill packages page icon (`icons/skill-packages.svg`).
    SkillPackages,
    /// Lineups page icon (`icons/lineups.svg`).
    Lineups,
    /// Triggers page icon (`icons/triggers.svg`).
    Triggers,
    /// Workspace group chevron (`icons/chevron.svg`).
    Chevron,
    /// Plain file icon for binary diff previews (`icons/file.svg`).
    File,
    /// Diff tab icon (`DESIGN.md` §9.2).
    FileDiff,
    /// Minimize window button (`icons/window-minimize.svg`).
    WindowMinimize,
    /// Maximize window button (`icons/window-maximize.svg`).
    WindowMaximize,
    /// Close window button (`icons/window-close.svg`).
    WindowClose,
}

impl IconName {
    /// Returns the asset path used with `gpui::svg().path(...)`.
    pub const fn asset_path(self) -> &'static str {
        match self {
            Self::Harness(harness) => harness.icon_path(),
            Self::Planner => "icons/planner.svg",
            Self::Implementer => "icons/implementer.svg",
            Self::Explorer => "icons/explorer.svg",
            Self::Reviewer => "icons/reviewer.svg",
            Self::Role => "icons/role.svg",
            Self::HarnessFallback => "icons/harness.svg",
            Self::Branch => "icons/branch.svg",
            Self::Send => "icons/send.svg",
            Self::Trash => "icons/trash.svg",
            Self::NewSession => "icons/new-session.svg",
            Self::Search => "icons/search.svg",
            Self::AgentConfig => "icons/agent-config.svg",
            Self::SkillPackages => "icons/skill-packages.svg",
            Self::Lineups => "icons/lineups.svg",
            Self::Triggers => "icons/triggers.svg",
            Self::Chevron => "icons/chevron.svg",
            Self::File => "icons/file.svg",
            Self::FileDiff => "icons/file-diff.svg",
            Self::WindowMinimize => "icons/window-minimize.svg",
            Self::WindowMaximize => "icons/window-maximize.svg",
            Self::WindowClose => "icons/window-close.svg",
        }
    }

    /// Icons used by the Client.
    pub fn all() -> impl Iterator<Item = Self> {
        HarnessKind::ALL.into_iter().map(Self::Harness).chain([
            Self::Planner,
            Self::Implementer,
            Self::Explorer,
            Self::Reviewer,
            Self::Role,
            Self::HarnessFallback,
            Self::Branch,
            Self::Send,
            Self::Trash,
            Self::NewSession,
            Self::Search,
            Self::AgentConfig,
            Self::SkillPackages,
            Self::Lineups,
            Self::Triggers,
            Self::Chevron,
            Self::File,
            Self::FileDiff,
            Self::WindowMinimize,
            Self::WindowMaximize,
            Self::WindowClose,
        ])
    }
}

/// Embedded asset source serving Zaino's 16x16 SVG icon set to GPUI.
#[derive(Debug, Default)]
pub struct ZainoAssets;

impl AssetSource for ZainoAssets {
    fn load(&self, path: &str) -> GpuiResult<Option<Cow<'static, [u8]>>> {
        let bytes = BUNDLED_ICONS
            .iter()
            .find(|(name, _)| *name == path)
            .map(|&(_, bytes)| Cow::Borrowed(bytes));
        Ok(bytes)
    }

    fn list(&self, path: &str) -> GpuiResult<Vec<SharedString>> {
        if path.is_empty() || path == "icons" || path == "icons/" {
            return Ok(BUNDLED_ICONS
                .iter()
                .map(|(name, _)| SharedString::from(*name))
                .collect());
        }
        Ok(Vec::new())
    }
}

/// Static font faces embedded in the Client.
#[derive(Debug)]
pub struct BundledFonts {
    payloads: Vec<Cow<'static, [u8]>>,
}

impl BundledFonts {
    /// Collect all required faces without reading files at startup.
    pub fn embedded() -> Self {
        Self {
            payloads: BUNDLED_FONT_FILES.into_iter().map(Cow::Borrowed).collect(),
        }
    }
}

/// Font families used by the Client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontFamilies {
    /// UI font family.
    pub ui: SharedString,
    /// Monospace font family.
    pub mono: SharedString,
}

/// Register the embedded faces before opening the Client window.
pub fn register_bundled_fonts(
    text_system: &TextSystem,
    fonts: BundledFonts,
) -> GpuiResult<FontFamilies> {
    text_system.add_fonts(fonts.payloads)?;
    Ok(FontFamilies {
        ui: crate::theme::layout::FONT_UI.into(),
        mono: crate::theme::layout::FONT_MONO.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::{BundledFonts, IconName, ZainoAssets};
    use gpui::AssetSource;

    #[test]
    fn every_bundled_icon_is_loadable_by_path() {
        for (path, _) in super::BUNDLED_ICONS {
            assert!(
                ZainoAssets.load(path).expect("asset load").is_some(),
                "{path}"
            );
        }
    }

    #[test]
    fn asset_loading_serves_harness_logos_as_monochrome_16px_icons() {
        let assets = ZainoAssets;
        for kind in zaino_protocol::HarnessKind::ALL {
            let icon = IconName::Harness(kind);
            let path = icon.asset_path();
            let loaded = assets
                .load(path)
                .expect("asset load")
                .expect("icon bytes present");
            let svg = std::str::from_utf8(&loaded).expect("utf8 svg");
            assert!(svg.contains("width=\"16\" height=\"16\""), "{path}");
            assert!(svg.contains("viewBox=\"0 0 24 24\""), "{path}");
            assert!(svg.contains("fill=\"currentColor\""), "{path}");
            assert!(!svg.contains("<title"), "{path} keeps a title");
            assert!(!svg.contains("style="), "{path} keeps a style");
        }
    }

    #[test]
    fn all_design_spec_svg_icons_are_embedded_and_valid() {
        let assets = ZainoAssets;
        let mut bundled: Vec<&str> = super::BUNDLED_ICONS.iter().map(|(path, _)| *path).collect();
        let mut named: Vec<&str> = IconName::all().map(IconName::asset_path).collect();
        bundled.sort_unstable();
        named.sort_unstable();
        assert_eq!(bundled, named, "every bundled SVG belongs to IconName::all");
        for icon in IconName::all() {
            if matches!(icon, IconName::Harness(_)) {
                continue;
            }
            let loaded = assets
                .load(icon.asset_path())
                .expect("asset load")
                .expect("icon bytes present");
            let svg = std::str::from_utf8(&loaded).expect("utf8 svg");
            assert!(svg.contains("viewBox=\"0 0 16 16\""));
            let stroke = if icon == IconName::FileDiff {
                "1.4"
            } else {
                "1.5"
            };
            assert!(svg.contains(&format!("stroke-width=\"{stroke}\"")));
        }
        assert_eq!(assets.list("icons").expect("list").len(), 25);
    }

    #[test]
    fn static_faces_load_at_design_weights() {
        let fonts = BundledFonts::embedded();
        assert_eq!(fonts.payloads.len(), 5);
        for (bytes, (family, weight)) in fonts.payloads.iter().zip([
            ("Figtree", 400),
            ("Figtree", 500),
            ("Figtree", 600),
            ("Geist Mono", 400),
            ("Geist Mono", 500),
        ]) {
            let face = ttf_parser::Face::parse(bytes, 0).expect("valid static font");
            assert!(!face.is_variable());
            assert_eq!(face.weight().to_number(), weight);
            assert!(
                face.names()
                    .into_iter()
                    .any(|name| matches!(name.name_id, 1 | 16)
                        && name.to_string().as_deref() == Some(family))
            );
        }
    }
}
