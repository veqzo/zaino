//! Safe web URL validation, editor file reference parsing, and inline file linkification.

use super::markdown::{FileRef, InlineSpan, MarkdownBlock, append_span_to};

/// Returns whether `url` is safe to open in the system browser.
///
/// Allows only `http://`, `https://`, and `mailto:` with no control characters.
#[must_use]
pub fn is_allowed_web_url(url: &str) -> bool {
    if url.is_empty() || url.chars().any(char::is_control) || has_hidden_format_character(url) {
        return false;
    }
    let lower = url.to_ascii_lowercase();
    if let Some(rest) = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
    {
        if rest.is_empty() || rest.starts_with(char::is_whitespace) {
            return false;
        }
        let authority = rest.split(['/', '\\', '?', '#']).next().unwrap_or_default();
        return !authority.is_empty() && !authority.contains('@');
    }
    if let Some(rest) = lower.strip_prefix("mailto:") {
        return !rest.is_empty() && !rest.starts_with(char::is_whitespace);
    }
    false
}

/// Parses a relative or absolute file link with an optional `:line` suffix.
///
/// Rejects URL schemes, UNC paths (`\\host\share` and `//host/share`), control characters,
/// parent traversal, and paths starting with `-`.
#[must_use]
pub fn parse_file_ref(target: &str) -> Option<FileRef> {
    if target.is_empty()
        || target.chars().any(char::is_control)
        || target.contains(char::is_whitespace)
        || has_hidden_format_character(target)
    {
        return None;
    }
    if target.starts_with('-') || is_unc_path(target) {
        return None;
    }
    let (raw_path, line) = split_line_suffix(target);
    if raw_path.is_empty() || raw_path.starts_with('-') || is_unc_path(raw_path) {
        return None;
    }
    let is_windows_drive = matches!(
        raw_path.as_bytes(),
        [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic()
    );
    if !is_windows_drive && raw_path.contains(':') {
        return None;
    }
    if raw_path.split(['/', '\\']).any(|segment| segment == "..") {
        return None;
    }
    if !looks_like_file_path(raw_path, is_windows_drive) {
        return None;
    }
    Some(FileRef {
        path: raw_path.to_owned(),
        line,
    })
}

fn has_hidden_format_character(value: &str) -> bool {
    value.chars().any(is_bidi_or_zero_width_format)
}

fn is_bidi_or_zero_width_format(character: char) -> bool {
    matches!(
        character,
        '\u{00ad}'
            | '\u{061c}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0001}'
            | '\u{e0020}'..='\u{e007f}'
    )
}

fn is_unc_path(path: &str) -> bool {
    let mut chars = path.chars();
    matches!(
        (chars.next(), chars.next()),
        (Some('/' | '\\'), Some('/' | '\\'))
    )
}

fn has_file_extension(path: &str) -> bool {
    let last = path.rsplit(['/', '\\']).next().unwrap_or(path);
    if let Some((stem, ext)) = last.rsplit_once('.') {
        return !stem.is_empty()
            && !ext.is_empty()
            && ext.len() <= 10
            && ext.bytes().all(|b| b.is_ascii_alphanumeric());
    }
    false
}

fn split_line_suffix(target: &str) -> (&str, Option<u32>) {
    let Some((prefix, suffix)) = target.rsplit_once(':') else {
        return (target, None);
    };
    if !prefix.is_empty()
        && !suffix.is_empty()
        && suffix.bytes().all(|b| b.is_ascii_digit())
        && let Ok(line) = suffix.parse::<u32>()
        && line >= 1
    {
        return (prefix, Some(line));
    }
    (target, None)
}

fn looks_like_file_path(path: &str, is_windows_drive: bool) -> bool {
    if is_windows_drive || path.contains('/') || path.contains('\\') {
        return true;
    }
    if let Some((stem, ext)) = path.rsplit_once('.') {
        return !stem.is_empty()
            && !ext.is_empty()
            && ext.len() <= 10
            && ext.bytes().all(|b| b.is_ascii_alphanumeric());
    }
    false
}

pub(super) fn linkify_block_file_refs(block: &mut MarkdownBlock) {
    match block {
        MarkdownBlock::Heading { spans, .. }
        | MarkdownBlock::Paragraph(spans)
        | MarkdownBlock::ListItem { spans, .. } => {
            *spans = linkify_spans(spans);
        }
        MarkdownBlock::Table { headers, rows } => {
            for cell in headers {
                *cell = linkify_spans(cell);
            }
            for row in rows {
                for cell in row {
                    *cell = linkify_spans(cell);
                }
            }
        }
        MarkdownBlock::BlockQuote(blocks) => {
            for inner in blocks {
                linkify_block_file_refs(inner);
            }
        }
        MarkdownBlock::CodeBlock { .. } | MarkdownBlock::Rule => {}
    }
}

fn linkify_spans(spans: &[InlineSpan]) -> Vec<InlineSpan> {
    let mut out = Vec::with_capacity(spans.len());
    for span in spans {
        if span.link.is_some() || span.file_link.is_some() {
            out.push(span.clone());
            continue;
        }
        if span.code {
            let mut next = span.clone();
            next.file_link = candidate_file_ref(span.text.trim());
            out.push(next);
            continue;
        }
        let mut cursor = 0;
        let text = span.text.as_str();
        for (start, token) in word_tokens(text) {
            let candidate = token.trim_end_matches([',', '.', ';', ')', ']', '!', '?']);
            if let Some(file_ref) = candidate_file_ref(candidate) {
                if start > cursor {
                    append_span_to(
                        &mut out,
                        InlineSpan {
                            text: text[cursor..start].to_owned(),
                            bold: span.bold,
                            italic: span.italic,
                            code: false,
                            link: None,
                            file_link: None,
                        },
                    );
                }
                let end = start + candidate.len();
                append_span_to(
                    &mut out,
                    InlineSpan {
                        text: candidate.to_owned(),
                        bold: span.bold,
                        italic: span.italic,
                        code: true,
                        link: None,
                        file_link: Some(file_ref),
                    },
                );
                cursor = end;
            }
        }
        if cursor < text.len() {
            append_span_to(
                &mut out,
                InlineSpan {
                    text: text[cursor..].to_owned(),
                    bold: span.bold,
                    italic: span.italic,
                    code: false,
                    link: None,
                    file_link: None,
                },
            );
        }
    }
    out
}

fn word_tokens(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut index = 0;
    std::iter::from_fn(move || {
        while index < text.len() {
            let rest = &text[index..];
            let Some(ch) = rest.chars().next() else {
                break;
            };
            if ch.is_whitespace() || matches!(ch, '(' | '[' | '"' | '\'') {
                index += ch.len_utf8();
                continue;
            }
            let start = index;
            while index < text.len() {
                let next = text[index..].chars().next()?;
                if next.is_whitespace() {
                    break;
                }
                index += next.len_utf8();
            }
            return Some((start, &text[start..index]));
        }
        None
    })
}

/// Detects inline bare file references like `tab_bar.rs:142` or `src/main.rs`.
///
/// Requires either a `:line` suffix on a path with an extension/separator (rejecting
/// `localhost:8080` and `12:30`), or a path separator whose last segment has a file extension
/// (rejecting `and/or`, `TCP/IP`, `1/2`, `/verify`, and `src/`).
fn candidate_file_ref(token: &str) -> Option<FileRef> {
    let file_ref = parse_file_ref(token)?;
    let has_sep = file_ref.path.contains('/') || file_ref.path.contains('\\');
    let has_ext = has_file_extension(&file_ref.path);
    if file_ref.line.is_some() {
        return (has_ext || has_sep).then_some(file_ref);
    }
    (has_sep && has_ext).then_some(file_ref)
}

#[cfg(test)]
mod tests {
    use super::{is_allowed_web_url, parse_file_ref};
    use crate::model::agent_config::markdown::{MarkdownBlock, parse_message_markdown};

    #[test]
    #[expect(
        clippy::panic,
        reason = "test asserts the parsed paragraph block variant"
    )]
    fn markdown_rejects_links_with_hidden_format_chars_and_web_userinfo() {
        for hidden in [
            "https://example.com/\u{202e}evil",
            "https://example.com/a\u{200b}b",
            "https://example.com/a\u{200d}b",
            "https://example.com/a\u{feff}b",
            "https://example.com/a\u{2066}b",
            "https://example.com/a\u{2069}b",
            "mailto:me@example.com\u{200b}",
        ] {
            assert!(!is_allowed_web_url(hidden), "should reject {hidden:?}");
        }
        for hidden in [
            "src/\u{202e}main.rs",
            "src/a\u{200b}b.rs",
            "src/a\u{200d}b.rs",
            "src/a\u{feff}b.rs",
        ] {
            assert!(parse_file_ref(hidden).is_none(), "should reject {hidden:?}");
        }
        for allowed in [
            "https://example.com/@user",
            "https://example.com/?email=me@example.com",
            "mailto:me@example.com",
        ] {
            assert!(is_allowed_web_url(allowed), "should allow {allowed:?}");
        }
        for rejected in [
            "https://github.com@evil.example/",
            "https://user:pass@example.com/",
            "http://user@example.com",
        ] {
            assert!(!is_allowed_web_url(rejected), "should reject {rejected:?}");
        }

        let doc = parse_message_markdown(concat!(
            "[userinfo](https://github.com@evil.example/) ",
            "[hidden](https://example.com/\u{202e}evil) ",
            "src/\u{200b}bind.rs ",
            "`src/\u{202e}bind.rs`\n"
        ));
        let MarkdownBlock::Paragraph(spans) = &doc.blocks[0] else {
            panic!("paragraph expected");
        };
        for label in ["userinfo", "hidden"] {
            assert!(
                spans
                    .iter()
                    .filter(|span| span.text.contains(label))
                    .all(|span| span.link.is_none() && span.file_link.is_none()),
                "{label} must stay plain text"
            );
        }
        assert!(
            spans
                .iter()
                .all(|span| span.link.is_none() && span.file_link.is_none()),
            "hidden file and web targets must stay plain text"
        );
    }
}
