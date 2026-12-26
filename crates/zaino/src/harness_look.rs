use crate::assets::IconName;
use crate::theme::{ColorToken, colors};
use zaino_protocol::HarnessKind;

pub(crate) struct HarnessLook {
    pub(crate) icon: IconName,
    pub(crate) icon_color: ColorToken,
    pub(crate) color: ColorToken,
    pub(crate) usage_tint: ColorToken,
    pub(crate) segment_width: f32,
}

/// Maps a Harness identifier from the Store or wire to its icon.
/// Unknown identifiers use the plain Harness fallback icon.
pub(crate) fn harness_icon(id: &str) -> IconName {
    HarnessKind::ALL
        .into_iter()
        .find(|kind| kind.as_str() == id)
        .map_or(IconName::HarnessFallback, IconName::Harness)
}

pub(crate) fn harness_look(kind: HarnessKind) -> HarnessLook {
    let color = ColorToken::opaque(kind.identity_rgb());
    let (usage_tint, segment_width) = match kind {
        HarnessKind::Claude => (colors::USAGE_BAR_LIGHT, 104.0),
        HarnessKind::Agy => (color, 68.0),
        HarnessKind::Codex => (color, 84.0),
        HarnessKind::OpenCode => (color, 76.0),
    };
    HarnessLook {
        icon: IconName::Harness(kind),
        icon_color: colors::TEXT_2,
        color,
        usage_tint,
        segment_width,
    }
}

#[test]
fn harness_icon_mapping_uses_brand_logos_with_a_plain_fallback() {
    for (id, kind, path) in [
        ("claude", HarnessKind::Claude, "icons/claude.svg"),
        ("agy", HarnessKind::Agy, "icons/agy.svg"),
        ("codex", HarnessKind::Codex, "icons/codex.svg"),
        ("opencode", HarnessKind::OpenCode, "icons/opencode.svg"),
    ] {
        let icon = harness_icon(id);
        assert_eq!(icon, IconName::Harness(kind));
        assert_eq!(icon.asset_path(), path);
    }
    assert_eq!(harness_icon("future-harness"), IconName::HarnessFallback);
    assert_eq!(
        harness_icon("future-harness").asset_path(),
        "icons/harness.svg"
    );
}

#[test]
fn harness_icons_are_one_grey_tone_in_every_view() {
    for kind in HarnessKind::ALL {
        assert_eq!(harness_look(kind).icon_color, colors::TEXT_2);
    }
}

#[test]
fn harness_look_preserves_client_styles() {
    for (kind, path, color, tint, width) in [
        (
            HarnessKind::Claude,
            "icons/claude.svg",
            0x8b_7c_ff,
            0xb6_9c_ff,
            104.0_f32,
        ),
        (
            HarnessKind::Agy,
            "icons/agy.svg",
            0xf5_e5_3b,
            0xf5_e5_3b,
            68.0_f32,
        ),
        (
            HarnessKind::Codex,
            "icons/codex.svg",
            0x10_a3_7f,
            0x10_a3_7f,
            84.0_f32,
        ),
        (
            HarnessKind::OpenCode,
            "icons/opencode.svg",
            0x3b_82_f6,
            0x3b_82_f6,
            76.0_f32,
        ),
    ] {
        let look = harness_look(kind);
        assert_eq!(look.icon.asset_path(), path);
        assert_eq!(look.color, ColorToken::opaque(color));
        assert_eq!(look.usage_tint, ColorToken::opaque(tint));
        assert_eq!(look.segment_width.to_bits(), width.to_bits());
    }
}
