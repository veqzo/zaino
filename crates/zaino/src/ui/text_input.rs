//! Shared text-input keystroke filter for GPUI fields.

use gpui::Keystroke;

/// Returns `true` when a keystroke should insert a character.
///
/// `Ctrl`/`Alt` combinations are accepted when they produce a character because `AltGr`
/// arrives as `Ctrl+Alt` on Windows and `Option` characters carry `Alt` on macOS.
/// `Command`/`Platform` shortcuts and plain `Ctrl` shortcuts are rejected.
pub(crate) fn is_text_keystroke(keystroke: &Keystroke) -> bool {
    keystroke.key_char.is_some()
        && !keystroke.modifiers.platform
        && (!keystroke.modifiers.control || keystroke.modifiers.alt)
}

#[cfg(test)]
mod tests {
    use gpui::{Keystroke, Modifiers};

    use super::is_text_keystroke;

    fn key(key: &str, key_char: Option<&str>, modifiers: Modifiers) -> Keystroke {
        Keystroke {
            modifiers,
            key: key.to_owned(),
            key_char: key_char.map(str::to_owned),
        }
    }

    #[test]
    fn plain_characters_are_text() {
        assert!(is_text_keystroke(&key(
            "a",
            Some("a"),
            Modifiers::default()
        )));
    }

    #[test]
    fn ctrl_v_is_a_shortcut() {
        assert!(!is_text_keystroke(&key(
            "v",
            Some("v"),
            Modifiers {
                control: true,
                ..Modifiers::default()
            }
        )));
    }

    #[test]
    fn cmd_v_is_a_shortcut() {
        assert!(!is_text_keystroke(&key(
            "v",
            Some("v"),
            Modifiers {
                platform: true,
                ..Modifiers::default()
            }
        )));
    }

    #[test]
    fn altgr_ctrl_alt_character_is_text() {
        assert!(is_text_keystroke(&key(
            "q",
            Some("@"),
            Modifiers {
                control: true,
                alt: true,
                ..Modifiers::default()
            }
        )));
    }

    #[test]
    fn option_character_is_text() {
        assert!(is_text_keystroke(&key(
            "l",
            Some("@"),
            Modifiers {
                alt: true,
                ..Modifiers::default()
            }
        )));
    }

    #[test]
    fn key_without_a_character_is_a_shortcut() {
        assert!(!is_text_keystroke(&key("down", None, Modifiers::default())));
    }
}
