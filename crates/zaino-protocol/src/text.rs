//! Shared text-escaping helpers for terminal and UI display.

use unicode_properties::{GeneralCategoryGroup, UnicodeGeneralCategory};

/// Escapes control, format, non-ASCII space, filler, private-use, unassigned,
/// and unattached combining/variation-selector characters for safe display, and
/// escapes confusable script characters in mixed-script segments (containing
/// both an ASCII letter/digit and a confusable character).
/// Keeps at most two combining marks per base.
#[must_use]
pub fn escape_terminal_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut marks_left = 0;
    let mut prev_was_non_ascii_base = false;
    let mut segment_start = 0;

    for (idx, character) in value.char_indices() {
        if is_segment_separator(character) {
            if segment_start < idx {
                escape_segment(
                    &value[segment_start..idx],
                    &mut out,
                    &mut marks_left,
                    &mut prev_was_non_ascii_base,
                );
            }
            escape_char(
                character,
                false,
                &mut out,
                &mut marks_left,
                &mut prev_was_non_ascii_base,
            );
            segment_start = idx + character.len_utf8();
        }
    }
    if segment_start < value.len() {
        escape_segment(
            &value[segment_start..],
            &mut out,
            &mut marks_left,
            &mut prev_was_non_ascii_base,
        );
    }
    out
}

fn is_segment_separator(character: char) -> bool {
    matches!(character, '/' | '\\') || character.is_whitespace()
}

fn escape_segment(
    segment: &str,
    out: &mut String,
    marks_left: &mut usize,
    prev_was_non_ascii_base: &mut bool,
) {
    let escape_confusables = segment.chars().any(|ch| ch.is_ascii_alphanumeric())
        && segment.chars().any(is_confusable_script);
    for character in segment.chars() {
        escape_char(
            character,
            escape_confusables,
            out,
            marks_left,
            prev_was_non_ascii_base,
        );
    }
}

fn escape_char(
    character: char,
    escape_confusables: bool,
    out: &mut String,
    marks_left: &mut usize,
    prev_was_non_ascii_base: &mut bool,
) {
    if matches!(character, '\u{fe00}'..='\u{fe0f}') {
        if *prev_was_non_ascii_base {
            out.push(character);
        } else {
            out.extend(character.escape_debug());
        }
        *marks_left = 0;
        *prev_was_non_ascii_base = false;
    } else if character == '\u{034f}'
        || is_invisible_filler(character)
        || (escape_confusables && is_confusable_script(character))
    {
        out.extend(character.escape_unicode());
        *marks_left = 0;
        *prev_was_non_ascii_base = false;
    } else if is_combining_mark(character) {
        if *marks_left > 0 {
            *marks_left -= 1;
            out.push(character);
        } else {
            out.extend(character.escape_unicode());
        }
        *prev_was_non_ascii_base = false;
    } else if matches!(character, '\\' | '\'' | '"') || is_rust_printable_base(character) {
        out.push(character);
        *marks_left = 2;
        *prev_was_non_ascii_base = !character.is_ascii();
    } else {
        out.extend(character.escape_debug());
        *marks_left = 0;
        *prev_was_non_ascii_base = false;
    }
}

fn is_rust_printable_base(character: char) -> bool {
    let mut escaped = character.escape_debug();
    escaped.next() == Some(character) && escaped.next().is_none()
}

fn is_invisible_filler(character: char) -> bool {
    matches!(
        character,
        '\u{115f}' | '\u{1160}' | '\u{3164}' | '\u{2800}' | '\u{ffa0}'
    )
}

fn is_confusable_script(character: char) -> bool {
    matches!(
        character,
        '\u{0370}'..='\u{058f}'
            | '\u{13a0}'..='\u{13ff}'
            | '\u{1c80}'..='\u{1c8f}'
            | '\u{2100}'..='\u{214f}'
            | '\u{2460}'..='\u{24ff}'
            | '\u{2de0}'..='\u{2dff}'
            | '\u{a640}'..='\u{a69f}'
            | '\u{ab70}'..='\u{abbf}'
            | '\u{ff00}'..='\u{ffef}'
            | '\u{1d400}'..='\u{1d7ff}'
    )
}

fn is_combining_mark(character: char) -> bool {
    matches!(
        character,
        '\u{0300}'..='\u{036f}'
            | '\u{0483}'..='\u{0489}'
            | '\u{0591}'..='\u{05bd}'
            | '\u{05bf}'
            | '\u{05c1}'..='\u{05c2}'
            | '\u{05c4}'..='\u{05c5}'
            | '\u{05c7}'
            | '\u{0610}'..='\u{061a}'
            | '\u{064b}'..='\u{065f}'
            | '\u{0670}'
            | '\u{06d6}'..='\u{06dc}'
            | '\u{06df}'..='\u{06e4}'
            | '\u{06e7}'..='\u{06e8}'
            | '\u{06ea}'..='\u{06ed}'
            | '\u{0900}'..='\u{0903}'
            | '\u{093a}'..='\u{094f}'
            | '\u{0951}'..='\u{0957}'
            | '\u{0962}'..='\u{0963}'
            | '\u{1ab0}'..='\u{1ace}'
            | '\u{1dc0}'..='\u{1dff}'
            | '\u{20d0}'..='\u{20f0}'
            | '\u{fe20}'..='\u{fe2f}'
    ) || (character.general_category_group() == GeneralCategoryGroup::Mark
        && is_rust_printable_base(character))
}

#[cfg(test)]
mod tests {
    use super::escape_terminal_text;

    #[test]
    fn escape_terminal_text_limits_marks_per_base_and_escapes_braille_blank() {
        assert_eq!(escape_terminal_text("plain"), "plain");
        assert_eq!(escape_terminal_text("e\u{301}"), "e\u{301}");
        assert_eq!(escape_terminal_text("a\u{2800}b"), r"a\u{2800}b");
        assert_eq!(
            escape_terminal_text(&format!("a{}e\u{301}", "\u{301}".repeat(16))),
            format!("a\u{301}\u{301}{}e\u{301}", r"\u{301}".repeat(14))
        );
    }

    #[test]
    fn escape_terminal_text_neutralizes_control_bidi_and_zero_width_characters() {
        assert_eq!(
            escape_terminal_text("alpha/\u{1b}[2Jleak\n.txt"),
            "alpha/\\u{1b}[2Jleak\\n.txt"
        );
        assert_eq!(
            escape_terminal_text("cmd \u{202e}evil\u{200b}text"),
            "cmd \\u{202e}evil\\u{200b}text"
        );
        assert_eq!(
            escape_terminal_text(r#"{"command":"echo 'ok'"}"#),
            r#"{"command":"echo 'ok'"}"#
        );
        assert_eq!(escape_terminal_text("alpha/leak.txt"), "alpha/leak.txt");
        assert_eq!(
            escape_terminal_text("caf\u{0065}\u{0301}"),
            "caf\u{0065}\u{0301}"
        );
        assert_eq!(escape_terminal_text("\u{2600}\u{fe0f}"), "\u{2600}\u{fe0f}");
        assert_eq!(escape_terminal_text("a\u{fe0f}"), "a\\u{fe0f}");
        assert_eq!(escape_terminal_text("\u{0301}"), "\\u{301}");
        assert_eq!(
            escape_terminal_text("tag\u{e0001}\u{e007f}"),
            "tag\\u{e0001}\\u{e007f}"
        );
        assert_eq!(
            escape_terminal_text("sp\u{00a0}\u{3000}\u{3164}"),
            "sp\\u{a0}\\u{3000}\\u{3164}"
        );
        assert_eq!(
            escape_terminal_text("pua\u{e000}c1\u{009b}bom\u{feff}"),
            "pua\\u{e000}c1\\u{9b}bom\\u{feff}"
        );
    }

    #[test]
    fn escape_terminal_text_escapes_cyrillic_lookalikes_and_preserves_ascii() {
        // Nearest safe value: an ASCII path must stay unchanged.
        assert_eq!(escape_terminal_text("/tmp/repo/zaino"), "/tmp/repo/zaino");
        // Must keep: a fully non-Latin (Cyrillic) segment stays readable and unchanged.
        assert_eq!(
            escape_terminal_text("/home/\u{0418}\u{0432}\u{0430}\u{043d}/repo"),
            "/home/\u{0418}\u{0432}\u{0430}\u{043d}/repo"
        );
        // Must catch: synthetic Cyrillic-lookalike path (Latin + Cyrillic in one segment).
        assert_eq!(
            escape_terminal_text("/tmp/r\u{0435}po/zain\u{043e}"),
            "/tmp/r\\u{435}po/zain\\u{43e}"
        );
        // Latin segment + fully Cyrillic segment + mixed segment in the same path:
        // only the mixed segment is escaped.
        assert_eq!(
            escape_terminal_text("/home/\u{0418}\u{0432}\u{0430}\u{043d}/r\u{0435}po"),
            "/home/\u{0418}\u{0432}\u{0430}\u{043d}/r\\u{435}po"
        );
    }
}
