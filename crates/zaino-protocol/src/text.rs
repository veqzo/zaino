//! Shared text-escaping helpers for terminal and UI display.

use unicode_properties::{GeneralCategoryGroup, UnicodeGeneralCategory};

/// Keeps up to 256 visible characters of a single-line Session Progress label.
#[must_use]
pub fn progress_text(value: &str) -> String {
    value
        .chars()
        .filter(|&c| {
            !matches!(c.general_category_group(), GeneralCategoryGroup::Other)
                && !matches!(c, '\u{2028}' | '\u{2029}' | '\u{034f}')
                && !is_invisible_filler(c)
        })
        .take(256)
        .collect()
}

/// Escapes control, format, non-ASCII space, filler, private-use, unassigned,
/// and unattached combining/variation-selector characters for safe display, and
/// escapes confusable script characters in mixed-script segments (containing
/// both an ASCII letter/digit and a confusable character) or whole-script
/// Latin-lookalike segments (where every character is a Latin confusable).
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

/// Makes agent text of a permission request safe to show.
///
/// Applies [`escape_terminal_text`] to each line, keeps real line breaks, marks a
/// run of eight or more spaces, and collapses a run of three or more blank or
/// whitespace-only lines so that padding cannot move text out of view.
#[must_use]
pub fn permission_text(value: &str) -> String {
    const LONG_BLANK_RUN: usize = 3;
    let mut out = Vec::new();
    let mut pending_blanks = Vec::new();
    let flush_blanks = |out: &mut Vec<String>, pending_blanks: &mut Vec<String>| {
        if pending_blanks.len() >= LONG_BLANK_RUN {
            out.push(format!(r"\n{{{}}}", pending_blanks.len()));
            pending_blanks.clear();
        } else {
            out.append(pending_blanks);
        }
    };
    for raw_line in value.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let escaped = mark_space_runs(&escape_terminal_text(line));
        if line.chars().all(char::is_whitespace) {
            pending_blanks.push(escaped);
        } else {
            flush_blanks(&mut out, &mut pending_blanks);
            out.push(escaped);
        }
    }
    flush_blanks(&mut out, &mut pending_blanks);
    out.join("\n")
}

fn mark_space_runs(line: &str) -> String {
    const LONG_RUN: usize = 8;
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(start) = rest.find(' ') {
        let tail = &rest[start..];
        let count = tail.len() - tail.trim_start_matches(' ').len();
        out.push_str(&rest[..start]);
        if count >= LONG_RUN {
            out.extend([r"\x20{", &count.to_string(), "}"]);
        } else {
            out.push_str(&tail[..count]);
        }
        rest = &tail[count..];
    }
    out.push_str(rest);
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
    let has_ascii_alnum = segment.chars().any(|ch| ch.is_ascii_alphanumeric());
    let escape_confusables = (has_ascii_alnum && segment.chars().any(is_confusable_script))
        || (!has_ascii_alnum
            && !segment.is_empty()
            && segment.chars().all(is_latin_confusable_char));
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

/// Characters that closely resemble an ASCII letter or digit, used to detect
/// whole-script Latin-lookalike segments while keeping real non-Latin words readable.
fn is_latin_confusable_char(character: char) -> bool {
    matches!(
        character,
        // Cyrillic lookalikes (А, В, Е, К, М, Н, О, Р, С, Т, Х, Ѕ, І, Ј, а, е, о, р, с, у, х, ѕ, і, ј)
        '\u{0405}'
            | '\u{0406}'
            | '\u{0408}'
            | '\u{0410}'
            | '\u{0412}'
            | '\u{0415}'
            | '\u{041a}'
            | '\u{041c}'
            | '\u{041d}'
            | '\u{041e}'
            | '\u{0420}'
            | '\u{0421}'
            | '\u{0422}'
            | '\u{0425}'
            | '\u{0430}'
            | '\u{0435}'
            | '\u{043e}'
            | '\u{0440}'
            | '\u{0441}'
            | '\u{0443}'
            | '\u{0445}'
            | '\u{0455}'
            | '\u{0456}'
            | '\u{0458}'
            // Greek lookalikes (Α, Β, Ε, Ζ, Η, Ι, Κ, Μ, Ν, Ο, Ρ, Τ, Υ, Χ, α, ε, ι, κ, ν, ο, ρ, υ, χ)
            | '\u{0391}'
            | '\u{0392}'
            | '\u{0395}'
            | '\u{0396}'
            | '\u{0397}'
            | '\u{0399}'
            | '\u{039a}'
            | '\u{039c}'
            | '\u{039d}'
            | '\u{039f}'
            | '\u{03a1}'
            | '\u{03a4}'
            | '\u{03a5}'
            | '\u{03a7}'
            | '\u{03b1}'
            | '\u{03b5}'
            | '\u{03b9}'
            | '\u{03ba}'
            | '\u{03bd}'
            | '\u{03bf}'
            | '\u{03c1}'
            | '\u{03c5}'
            | '\u{03c7}'
            // Armenian, IPA/Latin-ext, and fullwidth ASCII lookalikes
            | '\u{0131}'
            | '\u{0251}'
            | '\u{0261}'
            | '\u{0570}'
            | '\u{057d}'
            | '\u{0585}'
            | '\u{ff10}'..='\u{ff19}'
            | '\u{ff21}'..='\u{ff3a}'
            | '\u{ff41}'..='\u{ff5a}'
    ) || is_letterlike_ascii_lookalike(character)
}

fn is_confusable_script(character: char) -> bool {
    matches!(
        character,
        '\u{0131}'
            | '\u{01c0}'..='\u{01c3}'
            | '\u{0250}'..='\u{02af}'
            | '\u{0370}'..='\u{058f}'
            | '\u{13a0}'..='\u{13ff}'
            | '\u{1c80}'..='\u{1c8f}'
            | '\u{1d00}'..='\u{1dbf}'
            | '\u{2150}'..='\u{218f}'
            | '\u{2460}'..='\u{24ff}'
            | '\u{2c80}'..='\u{2cff}'
            | '\u{2de0}'..='\u{2dff}'
            | '\u{a4d0}'..='\u{a4ff}'
            | '\u{a640}'..='\u{a69f}'
            | '\u{ab70}'..='\u{abbf}'
            // Only fullwidth ASCII-variant digits and letters; keeps CJK fullwidth punctuation readable.
            | '\u{ff10}'..='\u{ff19}'
            | '\u{ff21}'..='\u{ff3a}'
            | '\u{ff41}'..='\u{ff5a}'
            | '\u{1d400}'..='\u{1d7ff}'
    ) || is_letterlike_ascii_lookalike(character)
}

/// ASCII-letter-like members of Letterlike Symbols (U+2100..=U+214F),
/// excluding non-letter symbols such as `™` (U+2122) or `℃` (U+2103).
fn is_letterlike_ascii_lookalike(character: char) -> bool {
    matches!(
        character,
        '\u{2102}'
            | '\u{2107}'
            | '\u{210a}'..='\u{2113}'
            | '\u{2115}'
            | '\u{2119}'..='\u{211d}'
            | '\u{2124}'
            | '\u{2128}'
            | '\u{212a}'
            | '\u{212c}'..='\u{212d}'
            | '\u{212f}'..='\u{2131}'
            | '\u{2133}'..='\u{2134}'
            | '\u{2139}'
            | '\u{2145}'..='\u{2149}'
            | '\u{214e}'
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
    use super::{escape_terminal_text, permission_text};

    #[test]
    fn permission_text_shows_hidden_characters_and_keeps_real_line_breaks() {
        assert_eq!(
            permission_text("RED \u{202e} gnp.exe\n\u{1b}[2J a\u{200b}b\r\nnext"),
            "RED \\u{202e} gnp.exe\n\\u{1b}[2J a\\u{200b}b\nnext"
        );
        assert_eq!(
            permission_text(&format!("ls{}rm", " ".repeat(200))),
            r"ls\x20{200}rm"
        );
        // Nearest safe values: indentation and normal text in any script stay as they are.
        let safe =
            "if true; then\n    echo Gr\u{f6}\u{df}e \u{65e5}\u{672c} \u{645}\u{631} \u{1f600}\nfi";
        assert_eq!(permission_text(safe), safe);
    }

    #[test]
    fn permission_text_collapses_long_runs_of_blank_lines() {
        assert_eq!(
            permission_text(&format!("ls{}rm", "\n".repeat(200))),
            "ls\n\\n{199}\nrm"
        );
        assert_eq!(
            permission_text("cmd1\n   \n\t\n  \ncmd2"),
            "cmd1\n\\n{3}\ncmd2"
        );
        assert_eq!(permission_text("cmd1\n\n\ncmd2"), "cmd1\n\n\ncmd2");
        assert_eq!(permission_text("\n\n\ncmd1\n\n\n"), "\\n{3}\ncmd1\n\\n{3}");
    }

    #[test]
    fn progress_labels_strip_controls_and_cap_unicode_characters() {
        let input = format!("a\n\u{202e}\u{200b}\u{200d}\u{feff}{}", "é".repeat(300));
        assert_eq!(
            super::progress_text(&input),
            format!("a{}", "é".repeat(255))
        );
    }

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

    #[test]
    fn escape_terminal_text_catches_extended_confusable_ranges_and_keeps_cjk_and_symbols() {
        // One synthetic mixed-segment catch per new range:
        // IPA (U+0250..=U+02AF)
        assert_eq!(
            escape_terminal_text("z\u{0251}ino-main"),
            "z\\u{251}ino-main"
        );
        // Latin Extended-A dotless i (U+0131)
        assert_eq!(escape_terminal_text("za\u{0131}no"), "za\\u{131}no");
        // Latin Extended-B click letters (U+01C0..=U+01C3)
        assert_eq!(escape_terminal_text("a\u{01c0}b"), "a\\u{1c0}b");
        // Phonetic Extensions (U+1D00..=U+1DBF)
        assert_eq!(escape_terminal_text("zain\u{1d0f}"), "zain\\u{1d0f}");
        // Number Forms (U+2150..=U+218F)
        assert_eq!(escape_terminal_text("x\u{2170}y"), "x\\u{2170}y");
        // Coptic (U+2C80..=U+2CFF)
        assert_eq!(escape_terminal_text("zain\u{2c9f}"), "zain\\u{2c9f}");
        // Lisu (U+A4D0..=U+A4FF)
        assert_eq!(escape_terminal_text("z\u{a4d0}ino"), "z\\u{a4d0}ino");
        // Fullwidth ASCII-variant letters and digits are caught:
        assert_eq!(escape_terminal_text("a\u{ff21}b"), "a\\u{ff21}b");
        assert_eq!(escape_terminal_text("a\u{ff10}b"), "a\\u{ff10}b");
        // Letterlike ASCII-lookalike is caught:
        assert_eq!(escape_terminal_text("z\u{210e}ino"), "z\\u{210e}ino");

        // Nearest safe values that must stay unchanged:
        // CJK text with fullwidth brackets and ASCII digits:
        assert_eq!(
            escape_terminal_text("\u{8d44}\u{6599}\u{ff08}2024\u{ff09}"),
            "\u{8d44}\u{6599}\u{ff08}2024\u{ff09}"
        );
        // Trademark symbol (U+2122) in Letterlike Symbols:
        assert_eq!(escape_terminal_text("zaino\u{2122}"), "zaino\u{2122}");
        // Fully non-Latin segment remains readable:
        assert_eq!(
            escape_terminal_text("/home/\u{0418}\u{0432}\u{0430}\u{043d}/repo"),
            "/home/\u{0418}\u{0432}\u{0430}\u{043d}/repo"
        );
    }

    #[test]
    fn escape_terminal_text_escapes_whole_script_latin_lookalikes_and_keeps_real_words() {
        // Must catch: whole-script Cyrillic lookalike segment (`ѕрасе` -> "space").
        assert_eq!(
            escape_terminal_text("\u{0455}\u{0440}\u{0430}\u{0441}\u{0435}"),
            "\\u{455}\\u{440}\\u{430}\\u{441}\\u{435}"
        );
        // Must keep: real Cyrillic word (`Иван`) with non-confusable letters stays readable.
        assert_eq!(
            escape_terminal_text("\u{0418}\u{0432}\u{0430}\u{043d}"),
            "\u{0418}\u{0432}\u{0430}\u{043d}"
        );
    }
}
