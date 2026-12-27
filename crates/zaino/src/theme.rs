//! Design tokens for the Zaino Client (`docs/design/DESIGN.md` §2).
//!
//! All colour literals and layout measurements live here so views never embed raw hex values.

pub(crate) const BASE_REM: f32 = 16.;

/// Convert design pixels to rem at the default 16px base.
pub(crate) fn unit(pixels: f32) -> gpui::Rems {
    gpui::rems(pixels / BASE_REM)
}

#[test]
fn design_pixels_scale_from_sixteen() {
    assert_eq!(unit(600.), gpui::rems(37.5));
}
use gpui::{Hsla, Rgba, rgb, rgba};

/// Pure RGB colour token (24-bit `0xRRGGBB` or 32-bit `0xRRGGBBAA`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorToken {
    /// Packed `0xRRGGBB` or `0xRRGGBBAA` hex value.
    pub hex: u32,
    /// Whether the token includes an explicit alpha byte (`0xRRGGBBAA`).
    pub has_alpha: bool,
}

impl ColorToken {
    /// Creates an opaque `0xRRGGBB` colour token.
    pub const fn opaque(hex: u32) -> Self {
        Self {
            hex,
            has_alpha: false,
        }
    }

    /// Creates a translucent `0xRRGGBBAA` colour token.
    pub const fn alpha(hex: u32) -> Self {
        Self {
            hex,
            has_alpha: true,
        }
    }

    /// Converts this token into a GPUI [`Rgba`].
    pub fn to_rgba(self) -> Rgba {
        if self.has_alpha {
            rgba(self.hex)
        } else {
            rgb(self.hex)
        }
    }

    /// Converts this token into a GPUI [`Hsla`].
    pub fn to_hsla(self) -> Hsla {
        self.to_rgba().into()
    }
}

impl From<ColorToken> for Rgba {
    fn from(token: ColorToken) -> Self {
        token.to_rgba()
    }
}

impl From<ColorToken> for Hsla {
    fn from(token: ColorToken) -> Self {
        token.to_hsla()
    }
}

/// Core Zaino dark-mode colour tokens (`DESIGN.md` §2).
pub mod colors {
    use super::ColorToken;
    /// Backdrop behind an expanded Session image.
    pub const IMAGE_SCRIM: ColorToken = ColorToken::alpha(0x00_00_00_cc);

    /// Window, sidebar, and code inset background (`#0c0c0d`).
    pub const BG_WINDOW: ColorToken = ColorToken::opaque(0x0c_0c_0d);
    /// Main panel and drawer background (`#101011`).
    pub const BG_SURFACE: ColorToken = ColorToken::opaque(0x10_10_11);
    /// Card background (`#141416`).
    pub const BG_CARD: ColorToken = ColorToken::opaque(0x14_14_16_u32);
    /// Input, composer, and chip background (`#151517`).
    pub const BG_INPUT: ColorToken = ColorToken::opaque(0x15_15_17);
    /// Palette and segmented track background (`#161618`).
    pub const BG_RAISED: ColorToken = ColorToken::opaque(0x16_16_18);
    /// Popover and menu background (`#19191c`).
    pub const BG_POPOVER: ColorToken = ColorToken::opaque(0x19_19_1c);
    /// Identity colors assigned to Workspaces by their stable IDs.
    pub const WORKSPACE_PALETTE: [ColorToken; 4] = [
        ColorToken::opaque(0xff_7a_b8),
        ColorToken::opaque(0xb3_a8_ff),
        INFO,
        SUCCESS,
    ];
    /// Selected Workspace header.
    pub const WORKSPACE_CURRENT: ColorToken = ColorToken::opaque(0x17_17_1a);
    /// Hover and active nav background (`#1d1d20`).
    pub const BG_HOVER: ColorToken = ColorToken::opaque(0x1d_1d_20);
    /// Right-aligned user message bubble (`#1b1b1e`).
    pub const USER_MESSAGE: ColorToken = ColorToken::opaque(0x1b_1b_1e);
    /// Permission card surface (`#151519`).
    pub const PERMISSION_BG: ColorToken = ColorToken::opaque(0x15_15_19);
    /// Pending permission card border (`#4b4480`).
    pub const PERMISSION_BORDER_PENDING: ColorToken = ColorToken::opaque(0x4b_44_80);
    /// Finished permission card border (`#235c43`).
    pub const PERMISSION_BORDER_DONE: ColorToken = ColorToken::opaque(0x23_5c_43);
    /// Pending plan step dot (`#3a3a40`).
    pub const PLAN_DOT_PENDING: ColorToken = ColorToken::opaque(0x3a_3a_40);
    /// Selected session row background (`#222226`).
    pub const BG_SELECTED: ColorToken = ColorToken::opaque(0x22_22_26);
    /// Sliding segment highlight (`#2a2a2f`).
    pub const BG_SEGMENT: ColorToken = ColorToken::opaque(0x2a_2a_2f);
    /// Progress track (`#232327`).
    pub const TRACK: ColorToken = ColorToken::opaque(0x23_23_27);
    /// Tick bar track (`#2a2a2e`).
    pub const TRACK_TICK: ColorToken = ColorToken::opaque(0x2a_2a_2e);

    /// Faint divider border (`#222224`).
    pub const BORDER_FAINT: ColorToken = ColorToken::opaque(0x22_22_24);
    /// Card border (`#242427`).
    pub const BORDER_CARD: ColorToken = ColorToken::opaque(0x24_24_27);
    /// Standard chip/pill border (`#26262a`).
    pub const BORDER: ColorToken = ColorToken::opaque(0x26_26_2a);
    /// Strong composer border (`#2b2b30`).
    pub const BORDER_STRONG: ColorToken = ColorToken::opaque(0x2b_2b_30);
    /// Popover border (`#303036`).
    pub const BORDER_POPOVER: ColorToken = ColorToken::opaque(0x30_30_36);
    /// Session island border.
    pub const ISLAND_BORDER: ColorToken = ColorToken::opaque(0x34_34_3c);
    /// Sidebar tree line (`#2c2c31`).
    pub const TREE_LINE: ColorToken = ColorToken::opaque(0x2c_2c_31);

    /// Primary text (`#f3f3f4`).
    pub const TEXT: ColorToken = ColorToken::opaque(0xf3_f3_f4);
    /// Message body text (`#e4e4e7`).
    pub const TEXT_BODY: ColorToken = ColorToken::opaque(0xe4_e4_e7);
    /// Secondary text (`#b6b6bc`).
    pub const TEXT_2: ColorToken = ColorToken::opaque(0xb6_b6_bc);
    /// Description text (`#98989f`).
    pub const TEXT_3: ColorToken = ColorToken::opaque(0x98_98_9f);
    /// Muted labels and hints (`#8b8b92`).
    pub const TEXT_MUTED: ColorToken = ColorToken::opaque(0x8b_8b_92);
    /// Unselected Session title in the sidebar (`#a9a9b0`).
    pub const SIDEBAR_SESSION_TEXT: ColorToken = ColorToken::opaque(0xa9_a9_b0);

    /// Primary button background (`#ececee`).
    pub const PRIMARY_BG: ColorToken = ColorToken::opaque(0xec_ec_ee);
    /// Primary button foreground (`#101011`).
    pub const PRIMARY_FG: ColorToken = ColorToken::opaque(0x10_10_11);
    /// Primary button hover background (`#ffffff`).
    pub const PRIMARY_HOVER: ColorToken = ColorToken::opaque(0xff_ff_ff);

    /// Selection, focus ring, and "needs you" accent (`#8b7cff`).
    pub const ACCENT: ColorToken = ColorToken::opaque(0x8b_7c_ff);
    /// Selected text background: the accent at 35 %.
    pub const SELECTION_BG: ColorToken = ColorToken::alpha(0x8b_7c_ff_59);
    /// Accent text (`#b3a8ff`).
    pub const ACCENT_TEXT: ColorToken = ColorToken::opaque(0xb3_a8_ff);
    /// Selected pill border (`#51479a`).
    pub const ACCENT_BORDER: ColorToken = ColorToken::opaque(0x51_47_9a);
    /// Selected pill background (`#201d33`).
    pub const ACCENT_PILL_BG: ColorToken = ColorToken::opaque(0x20_1d_33);

    /// Success / running / done / additions (`#5fe0a8`).
    pub const SUCCESS: ColorToken = ColorToken::opaque(0x5f_e0_a8);
    /// Warning / usage >= 80% / reconnect (`#f5e53b`).
    pub const WARNING: ColorToken = ColorToken::opaque(0xf5_e5_3b);
    /// Danger / errors / removals (`#ff8a8f`).
    pub const DANGER: ColorToken = ColorToken::opaque(0xff_8a_8f);
    /// Hover fill of the window close button (the Windows caption color).
    pub const WINDOW_CLOSE_HOVER: ColorToken = ColorToken::opaque(0xe8_11_23);
    /// Icon on the hovered window close button.
    pub const WINDOW_CLOSE_ICON: ColorToken = ColorToken::opaque(0xff_ff_ff);
    /// Danger hold fill (`#d9434b`).
    pub const DANGER_HOLD: ColorToken = ColorToken::opaque(0xd9_43_4b);
    /// Hold-to-delete pixel bar unlit track (`#34343a`).
    pub const HOLD_BAR_TRACK: ColorToken = ColorToken::opaque(0x34_34_3a);
    /// Unified diff context code text (`#c9c9d0`).
    pub const DIFF_CONTEXT_TEXT: ColorToken = ColorToken::opaque(0xc9_c9_d0);
    /// Unified diff added row background (`#16211d`).
    pub const DIFF_ADDED_ROW: ColorToken = ColorToken::opaque(0x16_21_1d);
    /// Unified diff added code text (`#d3f5e5`).
    pub const DIFF_ADDED_TEXT: ColorToken = ColorToken::opaque(0xd3_f5_e5);
    /// Unified diff removed row background (`#23191a`).
    pub const DIFF_REMOVED_ROW: ColorToken = ColorToken::opaque(0x23_19_1a);
    /// Unified diff removed code text (`#ffd5d7`).
    pub const DIFF_REMOVED_TEXT: ColorToken = ColorToken::opaque(0xff_d5_d7);
    /// Modified diff badge background (`#201d33`).
    pub const DIFF_BADGE_MODIFIED_BG: ColorToken = ColorToken::opaque(0x20_1d_33);
    /// New file diff badge background (`#12261d`).
    pub const DIFF_BADGE_ADDED_BG: ColorToken = ColorToken::opaque(0x12_26_1d);
    /// Deleted file diff badge background (`#2a1719`).
    pub const DIFF_BADGE_DELETED_BG: ColorToken = ColorToken::opaque(0x2a_17_19);
    /// Binary file diff badge background (`#1d1d20`).
    pub const DIFF_BADGE_BINARY_BG: ColorToken = ColorToken::opaque(0x1d_1d_20);
    /// Info / waiting for reply (`#6fb0ff`).
    pub const INFO: ColorToken = ColorToken::opaque(0x6f_b0_ff);
    /// Idle status dot (`#6d6d74`).
    pub const IDLE: ColorToken = ColorToken::opaque(0x6d_6d_74);

    /// Danger card background (`#181213`).
    pub const DANGER_BG: ColorToken = ColorToken::opaque(0x18_12_13);
    /// Danger card border (`#442428`).
    pub const DANGER_BORDER: ColorToken = ColorToken::opaque(0x44_24_28);

    /// Notice background (`#17151f`).
    pub const NOTICE_BG: ColorToken = ColorToken::opaque(0x17_15_1f);
    /// Notice border (`#2d2845`).
    pub const NOTICE_BORDER: ColorToken = ColorToken::opaque(0x2d_28_45);
    /// Toast border (§4.14).
    pub const TOAST_BORDER: ColorToken = ColorToken::opaque(0x33_33_39);
    /// Accent badge surface (§4.3).
    pub const BADGE_BG: ColorToken = ColorToken::opaque(0x2a_24_47);
    /// Accent badge text (§4.3).
    pub const BADGE_FG: ColorToken = ColorToken::opaque(0xc3_ba_ff);
    /// Overlay scrollbar thumb (§3).
    pub const SCROLL_THUMB: ColorToken = ColorToken::opaque(0x2c_2c_31);

    /// Project pill background (`#14202e`).
    pub const PILL_PROJECT_BG: ColorToken = ColorToken::opaque(0x14_20_2e);
    /// Unmanaged pill background (`#26240f`).
    pub const PILL_UNMANAGED_BG: ColorToken = ColorToken::opaque(0x26_24_0f);
    /// Leak pill background (`#2a1719`).
    pub const PILL_LEAK_BG: ColorToken = ColorToken::opaque(0x2a_17_19);
    /// Regenerate pixel-bar unlit track (`#2b2740`).
    pub const PIXEL_BAR_TRACK: ColorToken = ColorToken::opaque(0x2b_27_40);
    /// Markdown preview body text (`#c9c9d0`).
    pub const MARKDOWN_TEXT: ColorToken = ColorToken::opaque(0xc9_c9_d0);
    /// Inline Markdown code background (`#242428`).
    pub const INLINE_CODE_BG: ColorToken = ColorToken::opaque(0x24_24_28);
    /// Drift card border (`#3a3558`).
    pub const DRIFT_BORDER: ColorToken = ColorToken::opaque(0x3a_35_58);

    /// Lighter identity bar colour in the usage table (`#b69cff`).
    pub const USAGE_BAR_LIGHT: ColorToken = ColorToken::opaque(0xb6_9c_ff);
    /// Context category: skill (`#8b7cff`).
    pub const CATEGORY_SKILL: ColorToken = ColorToken::opaque(0x8b_7c_ff);
    /// Context category: MCP (`#5fe0a8`).
    pub const CATEGORY_MCP: ColorToken = ColorToken::opaque(0x5f_e0_a8);
    /// Context category: rules (`#f5e53b`).
    pub const CATEGORY_RULES: ColorToken = ColorToken::opaque(0xf5_e5_3b);
    /// Context category: policy (`#a6a6ad`).
    pub const CATEGORY_POLICY: ColorToken = ColorToken::opaque(0xa6_a6_ad);

    /// Transparent helper (`0x00000000`).
    pub const TRANSPARENT: ColorToken = ColorToken::alpha(0x00_00_00_00);
}

/// Layout, typography, and spacing constants on the 2px grid (`DESIGN.md` §2–§3, §15.1).
pub mod layout {
    /// Fixed sidebar width in pixels (`DESIGN.md` §3).
    pub const SIDEBAR_WIDTH: f32 = 244.0;
    /// Default window width (`DESIGN.md` §3).
    pub const WINDOW_DEFAULT_WIDTH: f32 = 1280.0;
    /// Default window height (`DESIGN.md` §3).
    pub const WINDOW_DEFAULT_HEIGHT: f32 = 800.0;
    /// Native minimum window width in logical pixels (`DESIGN.md` §3).
    /// GPUI multiplies it by the display scale.
    pub const WINDOW_MIN_WIDTH: f32 = 640.0;
    /// Native minimum window height in logical pixels (`DESIGN.md` §3).
    /// GPUI multiplies it by the display scale.
    pub const WINDOW_MIN_HEIGHT: f32 = 480.0;
    /// Design minimum window width (`DESIGN.md` §3, §8). Below it pages scroll.
    pub const WINDOW_DESIGN_MIN_WIDTH: f32 = 1024.0;
    /// Design minimum window height (`DESIGN.md` §3, §8). Below it pages scroll.
    pub const WINDOW_DESIGN_MIN_HEIGHT: f32 = 700.0;

    /// Main panel outer margin (top, right, bottom = 8px; left = 0px).
    pub const MAIN_PANEL_MARGIN: f32 = 8.0;
    /// Main panel corner radius (`DESIGN.md` §2).
    pub const PANEL_RADIUS: f32 = 16.0;
    /// Right panel slot width including its outer margin (`DESIGN.md` §4.10, §9.4).
    pub const RIGHT_PANEL_WIDTH: f32 = 272.0;
    /// Visible right panel width inside the fixed 272px slot (`DESIGN.md` §3).
    pub const RIGHT_PANEL_INNER_WIDTH: f32 = 264.0;
    /// Card corner radius (`DESIGN.md` §2).
    pub const CARD_RADIUS: f32 = 16.0;
    /// Sidebar nav row height (`DESIGN.md` §4.1).
    pub const NAV_ROW_HEIGHT: f32 = 32.0;
    /// Sidebar sync and settings row height (`DESIGN.md` §4.1, §15.3).
    pub const FOOTER_ROW_HEIGHT: f32 = 30.0;
    /// Sidebar row corner radius (`DESIGN.md` §2, §4.1).
    pub const ROW_RADIUS: f32 = 9.0;
    /// Button corner radius (`DESIGN.md` §2).
    pub const BUTTON_RADIUS: f32 = 9.0;
    /// Keyboard focus ring width (`DESIGN.md` §6.5).
    pub const FOCUS_RING_WIDTH: f32 = 2.0;

    /// Height of the strip that holds the window buttons (`DESIGN.md` §3).
    pub const TITLE_BAR_HEIGHT: f32 = 32.0;
    /// Width of one window button.
    pub const WINDOW_BUTTON_WIDTH: f32 = 46.0;
    /// Height above the sidebar content that the macOS traffic lights need.
    pub const TRAFFIC_LIGHT_INSET: f32 = 28.0;
    /// Thickness of a Linux resize edge.
    pub const RESIZE_EDGE: f32 = 4.0;
    /// Side of a Linux resize corner.
    pub const RESIZE_CORNER: f32 = 10.0;

    /// Primary UI font family name (`DESIGN.md` §2).
    pub const FONT_UI: &str = "Figtree";
    /// Monospace font family name (`DESIGN.md` §2).
    pub const FONT_MONO: &str = "Geist Mono";
}

#[derive(Clone, Copy)]
pub(crate) enum TextRole {
    Body,
    Section,
    NewSession,
    BigNumber,
}

pub(crate) fn typography(role: TextRole) -> gpui::Div {
    use gpui::Styled as _;
    let element = gpui::div();
    match role {
        TextRole::Body => element
            .text_size(unit(13.))
            .line_height(gpui::relative(1.5))
            .font_features(tabular_figures()),
        TextRole::Section => element.text_size(unit(10.5)),
        TextRole::NewSession => element
            .text_size(unit(26.))
            .font_weight(gpui::FontWeight::MEDIUM),
        TextRole::BigNumber => element
            .text_size(unit(34.))
            .font_weight(gpui::FontWeight::MEDIUM),
    }
}

/// Gives every digit the same width, so counters do not move.
pub(crate) fn tabular_figures() -> gpui::FontFeatures {
    const TNUM: gpui::FontFeatureTag = gpui::FontFeatureTag::expect_valid(*b"tnum");
    gpui::FontFeatures::new([(TNUM, 1)])
}

/// Turns off contextual alternates and standard ligatures so commands, code,
/// paths and diffs show every character and space literally.
pub(crate) fn mono_no_ligatures() -> gpui::FontFeatures {
    const CALT: gpui::FontFeatureTag = gpui::FontFeatureTag::expect_valid(*b"calt");
    const LIGA: gpui::FontFeatureTag = gpui::FontFeatureTag::expect_valid(*b"liga");
    const CLIG: gpui::FontFeatureTag = gpui::FontFeatureTag::expect_valid(*b"clig");
    gpui::FontFeatures::new([(CALT, 0), (LIGA, 0), (CLIG, 0)])
}

/// Combines tabular figures with disabled ligatures for monospace counters and token totals.
pub(crate) fn mono_tabular_features() -> gpui::FontFeatures {
    const TNUM: gpui::FontFeatureTag = gpui::FontFeatureTag::expect_valid(*b"tnum");
    const CALT: gpui::FontFeatureTag = gpui::FontFeatureTag::expect_valid(*b"calt");
    const LIGA: gpui::FontFeatureTag = gpui::FontFeatureTag::expect_valid(*b"liga");
    const CLIG: gpui::FontFeatureTag = gpui::FontFeatureTag::expect_valid(*b"clig");
    gpui::FontFeatures::new([(TNUM, 1), (CALT, 0), (LIGA, 0), (CLIG, 0)])
}

#[cfg(test)]
mod tests {
    use super::{ColorToken, colors, layout, unit};

    use super::{
        TextRole::{BigNumber, Body, NewSession, Section},
        typography,
    };
    use gpui::{FontWeight, Styled as _, relative};

    #[test]
    fn client_typography_body() {
        let mut root = typography(Body);
        let style = root.text_style();
        assert_eq!(style.font_size, Some(unit(13.).into()));
        assert_eq!(style.line_height, Some(relative(1.5)));
    }

    #[test]
    fn client_typography_digits() {
        let mut root = typography(Body);
        let style = root.text_style();
        assert_eq!(
            style
                .font_features
                .as_ref()
                .expect("digit features")
                .tag_value_list(),
            &[(gpui::FontFeatureTag::expect_valid(*b"tnum"), 1)]
        );
    }

    #[test]
    fn mono_features_turn_off_ligatures_and_keep_tabular_figures() {
        let calt = gpui::FontFeatureTag::expect_valid(*b"calt");
        let liga = gpui::FontFeatureTag::expect_valid(*b"liga");
        let clig = gpui::FontFeatureTag::expect_valid(*b"clig");
        let tnum = gpui::FontFeatureTag::expect_valid(*b"tnum");
        assert_eq!(
            super::mono_no_ligatures().tag_value_list(),
            &[(calt, 0), (liga, 0), (clig, 0)]
        );
        assert_eq!(
            super::mono_tabular_features().tag_value_list(),
            &[(tnum, 1), (calt, 0), (liga, 0), (clig, 0)]
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn mono_no_ligatures_shapes_each_dash_and_space_separately() {
        use gpui::PlatformTextSystem as _;
        let wrapped = std::sync::Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("Figtree"));
        let text_system = gpui::TextSystem::new(wrapped.clone());
        let fonts = crate::assets::register_bundled_fonts(
            &text_system,
            crate::assets::BundledFonts::embedded(),
        )
        .expect("bundled fonts register");
        let sample = " -- --";
        let font = gpui::Font {
            family: fonts.mono,
            features: super::mono_no_ligatures(),
            ..gpui::Font::default()
        };
        let font_id = text_system.resolve_font(&font);
        let run = gpui::FontRun {
            len: sample.len(),
            font_id,
        };
        let line = wrapped.layout_line(sample, gpui::px(12.0), &[run]);
        assert_eq!(line.runs.len(), 1);
        let glyphs = &line.runs[0].glyphs;
        assert_eq!(
            glyphs.len(),
            sample.chars().count(),
            "every character in '{sample}' must shape to its own glyph, got {} glyphs",
            glyphs.len()
        );
        let widths: Vec<f32> = glyphs
            .windows(2)
            .map(|pair| f32::from(pair[1].position.x - pair[0].position.x))
            .collect();
        assert!(
            widths.iter().all(|&w| w > 0.0),
            "every glyph in '{sample}' must have a positive advance, got {widths:?}"
        );
    }

    #[test]
    fn client_typography_section() {
        let mut element = typography(Section);
        let text = element.text_style();
        assert_eq!(text.font_size, Some(unit(10.5).into()));
    }

    #[test]
    fn client_typography_new_session() {
        let mut element = typography(NewSession);
        let text = element.text_style();
        assert_eq!(text.font_size, Some(unit(26.).into()));
        assert_eq!(text.font_weight, Some(FontWeight::MEDIUM));
    }

    #[test]
    fn client_typography_big_number() {
        let mut element = typography(BigNumber);
        let text = element.text_style();
        assert_eq!(text.font_size, Some(unit(34.0).into()));
        assert_eq!(text.font_weight, Some(FontWeight::MEDIUM));
    }

    #[test]
    #[expect(
        clippy::cognitive_complexity,
        reason = "One flat token table makes the design values easy to audit"
    )]
    fn theme_tokens_match_design_spec_hex_values() {
        assert_eq!(colors::BG_WINDOW.hex, 0x0c_0c_0d);
        assert_eq!(colors::BG_SURFACE.hex, 0x10_10_11);
        assert_eq!(colors::BG_CARD.hex, 0x14_14_16_u32);
        assert_eq!(colors::BG_HOVER.hex, 0x1d_1d_20);
        assert_eq!(colors::USER_MESSAGE.hex, 0x1b_1b_1e);
        assert_eq!(colors::PERMISSION_BG.hex, 0x15_15_19);
        assert_eq!(colors::PERMISSION_BORDER_PENDING.hex, 0x4b_44_80);
        assert_eq!(colors::PERMISSION_BORDER_DONE.hex, 0x23_5c_43);
        assert_eq!(colors::PLAN_DOT_PENDING.hex, 0x3a_3a_40);
        assert_eq!(colors::BORDER_FAINT.hex, 0x22_22_24);
        assert_eq!(colors::TEXT.hex, 0xf3_f3_f4);
        assert_eq!(colors::TEXT_MUTED.hex, 0x8b_8b_92);
        assert_eq!(colors::SIDEBAR_SESSION_TEXT.hex, 0xa9_a9_b0);
        assert_eq!(colors::PRIMARY_BG.hex, 0xec_ec_ee);
        assert_eq!(colors::PRIMARY_FG.hex, 0x10_10_11);
        assert_eq!(colors::ACCENT.hex, 0x8b_7c_ff);
        assert_eq!(colors::SUCCESS.hex, 0x5f_e0_a8);
        assert_eq!(colors::WARNING.hex, 0xf5_e5_3b);
        assert_eq!(colors::DANGER.hex, 0xff_8a_8f);
        assert_eq!(colors::DANGER_HOLD.hex, 0xd9_43_4b);
        assert_eq!(colors::HOLD_BAR_TRACK.hex, 0x34_34_3a);
        assert_eq!(colors::INFO.hex, 0x6f_b0_ff);
        assert_eq!(colors::DIFF_CONTEXT_TEXT.hex, 0xc9_c9_d0);
        assert_eq!(colors::DIFF_ADDED_ROW.hex, 0x16_21_1d);
        assert_eq!(colors::DIFF_ADDED_TEXT.hex, 0xd3_f5_e5);
        assert_eq!(colors::DIFF_REMOVED_ROW.hex, 0x23_19_1a);
        assert_eq!(colors::DIFF_REMOVED_TEXT.hex, 0xff_d5_d7);
        assert_eq!(colors::DIFF_BADGE_MODIFIED_BG.hex, 0x20_1d_33);
        assert_eq!(colors::DIFF_BADGE_ADDED_BG.hex, 0x12_26_1d);
        assert_eq!(colors::DIFF_BADGE_DELETED_BG.hex, 0x2a_17_19);
        assert_eq!(colors::DIFF_BADGE_BINARY_BG.hex, 0x1d_1d_20);
        assert_eq!(colors::PIXEL_BAR_TRACK.hex, 0x2b_27_40);
        assert_eq!(colors::MARKDOWN_TEXT.hex, 0xc9_c9_d0);
        assert_eq!(colors::INLINE_CODE_BG.hex, 0x24_24_28);
        assert_eq!(colors::DRIFT_BORDER.hex, 0x3a_35_58);
    }

    #[test]
    fn layout_constants_follow_two_pixel_grid_and_shell_spec() {
        assert!((layout::SIDEBAR_WIDTH - 244.0).abs() < f32::EPSILON);
        assert!((layout::WINDOW_DEFAULT_WIDTH - 1280.0).abs() < f32::EPSILON);
        assert!((layout::WINDOW_DEFAULT_HEIGHT - 800.0).abs() < f32::EPSILON);
        assert!((layout::WINDOW_MIN_WIDTH - 640.0).abs() < f32::EPSILON);
        assert!((layout::WINDOW_MIN_HEIGHT - 480.0).abs() < f32::EPSILON);
        assert!((layout::WINDOW_DESIGN_MIN_WIDTH - 1024.0).abs() < f32::EPSILON);
        assert!((layout::WINDOW_DESIGN_MIN_HEIGHT - 700.0).abs() < f32::EPSILON);
        assert!((layout::FOCUS_RING_WIDTH - 2.0).abs() < f32::EPSILON);
        assert!(!ColorToken::opaque(0x12_34_56).has_alpha);
    }
}

#[cfg(test)]
#[path = "../tests/unit/ui_scale.rs"]
mod ui_scale;
