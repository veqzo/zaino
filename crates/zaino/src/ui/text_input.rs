//! Pure keystroke classification for text fields.

use gpui::Keystroke;

/// Returns `true` when `keystroke` should insert text instead of running a shortcut.
///
/// A key with Ctrl/Cmd and no Alt is a shortcut. `AltGr` arrives as Ctrl+Alt and still has a
/// `key_char`, so layout characters such as `@` remain typable.
pub(crate) fn is_text_keystroke(keystroke: &Keystroke) -> bool {
    let Some(text) = keystroke.key_char.as_deref() else {
        return false;
    };
    if text.is_empty() || text.chars().any(char::is_control) {
        return false;
    }
    let shortcut_modifier = keystroke.modifiers.control || keystroke.modifiers.platform;
    !shortcut_modifier || keystroke.modifiers.alt
}

#[cfg(test)]
mod tests {
    use gpui::{Keystroke, Modifiers};

    use super::is_text_keystroke;

    fn keystroke(
        control: bool,
        alt: bool,
        platform: bool,
        key: &str,
        key_char: Option<&str>,
    ) -> Keystroke {
        Keystroke {
            modifiers: Modifiers {
                control,
                alt,
                platform,
                ..Modifiers::default()
            },
            key: key.to_owned(),
            key_char: key_char.map(str::to_owned),
        }
    }

    #[test]
    fn plain_character_is_text() {
        assert!(is_text_keystroke(&keystroke(
            false,
            false,
            false,
            "a",
            Some("a")
        )));
    }

    #[test]
    fn control_and_command_v_are_shortcuts() {
        assert!(!is_text_keystroke(&keystroke(
            true,
            false,
            false,
            "v",
            Some("v")
        )));
        assert!(!is_text_keystroke(&keystroke(
            false,
            false,
            true,
            "v",
            Some("v")
        )));
    }

    #[test]
    fn altgr_control_alt_character_is_text() {
        assert!(is_text_keystroke(&keystroke(
            true,
            true,
            false,
            "q",
            Some("@")
        )));
    }

    #[test]
    fn key_without_a_character_is_a_shortcut() {
        assert!(!is_text_keystroke(&keystroke(
            false, false, false, "down", None
        )));
    }
}
