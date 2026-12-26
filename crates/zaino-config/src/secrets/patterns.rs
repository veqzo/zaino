use std::ops::Range;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};

use super::{
    SECRET_VALUE_PREFIXES, is_exempt_secret_value, secret_key_value, strip_auth_scheme_prefix,
};

const MIN_KNOWN_SECRET_LEN: usize = 20;

/// Returns whether text contains a credential with a known prefix, auth scheme, or URL form.
pub fn is_secret_value_pattern(text: &str) -> bool {
    !secret_pattern_spans(text, false).is_empty()
}

/// Returns byte ranges of known credentials without their surrounding syntax.
pub fn secret_pattern_spans(text: &str, shell_refs: bool) -> Vec<Range<usize>> {
    scan_secret_patterns(text, shell_refs, |_, _| {})
}

/// Returns the same spans and observes forward scan work at each cursor.
///
/// The byte count includes the current character and token lookahead, including
/// the delimiter when present. Prefix matching uses a separate reverse pass
/// with a fixed set of prefixes.
pub fn scan_secret_patterns(
    text: &str,
    shell_refs: bool,
    mut observe: impl FnMut(usize, usize),
) -> Vec<Range<usize>> {
    let mut found = prefix_spans(text);
    let mut cursor = 0;
    let mut quote = None;
    let mut escaped = false;
    while cursor < text.len() {
        let rest = &text[cursor..];
        let Some(ch) = rest.chars().next() else { break };
        if shell_refs {
            if escaped {
                escaped = false;
            } else if ch == '\\' && quote != Some('\'') {
                escaped = true;
            } else if matches!(ch, '\'' | '"') {
                if quote == Some(ch) {
                    quote = None;
                } else if quote.is_none() {
                    quote = Some(ch);
                }
            }
        }
        let expand = shell_refs && quote != Some('\'');
        if rest.starts_with("://") {
            let start = cursor + 3;
            let url = value_token(&text[start..], true, expand);
            observe(cursor, 3 + lookahead_bytes(&text[start..], url.len()));
            url_spans(url, start, expand, &mut found);
            cursor = start + url.len();
            continue;
        }
        let mut inspected = ch.len_utf8();
        if is_boundary(text.as_bytes(), cursor) {
            let mut auth_end = None;
            for (name, bearer) in [("Bearer ", true), ("Basic ", false)] {
                let Some(after) = strip_auth_scheme_prefix(rest, name) else {
                    continue;
                };
                let trimmed = after.trim_start();
                inspected += rest.len() - trimmed.len();
                if expand && trimmed.starts_with('\x60') {
                    continue;
                }
                let raw = trimmed.strip_prefix(['\'', '"', '\x60']).unwrap_or(trimmed);
                let expand = expand && !trimmed.starts_with('\'');
                let raw_token = value_token(raw, false, expand);
                inspected += trimmed.len() - raw.len() + lookahead_bytes(raw, raw_token.len());
                let token = raw_token.trim_end_matches('.');
                let offset = text.len() - raw.len();
                if has_unclosed_braced_reference(raw) {
                    auth_end = Some(offset + raw_token.len());
                }
                let secret = if bearer {
                    token.len() >= 16
                        && !is_exempt_secret_value(raw_token, expand)
                        && (token.bytes().any(|byte| byte.is_ascii_digit()) || is_jwt_shape(token))
                } else {
                    is_basic_credential(token)
                };
                if secret {
                    found.push(offset..offset + token.len());
                }
            }
            if let Some(end) = auth_end {
                observe(cursor, inspected);
                cursor = end;
                continue;
            }
        }
        observe(cursor, inspected);
        cursor += ch.len_utf8();
    }
    found.sort_unstable_by_key(|range| (range.start, range.end));
    found
}

fn lookahead_bytes(text: &str, token_len: usize) -> usize {
    token_len + text[token_len..].chars().next().map_or(0, char::len_utf8)
}

fn is_boundary(bytes: &[u8], index: usize) -> bool {
    index == 0 || !(bytes[index - 1].is_ascii_alphanumeric() || bytes[index - 1] == b'_')
}

fn prefix_spans(text: &str) -> Vec<Range<usize>> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut plain_end = bytes.len();
    let mut dotted_end = bytes.len();
    let mut first_dot = 0;
    let mut second_dot = 0;
    let mut dots = 0usize;
    let mut trailing_dots = 0usize;
    let mut key_seen = false;
    // Keep the nearest non-mask position at every possible prefix end (up to 11 bytes ahead).
    let mut nonmask = [bytes.len(); 12];

    // Track the suffix of each run as the scan moves left. Repeated JWT prefixes share it.
    for (index, &byte) in bytes.iter().enumerate().rev() {
        let key_char = byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-');
        if !key_char {
            plain_end = index;
        }
        if byte == b'.' {
            if !key_seen {
                trailing_dots += 1;
            }
            dots += 1;
            second_dot = first_dot;
            first_dot = index;
        } else if !key_char {
            dotted_end = index;
            dots = 0;
            trailing_dots = 0;
            key_seen = false;
        } else {
            key_seen = true;
        }
        let slot = index % nonmask.len();
        nonmask[slot] = if matches!(byte, b'x' | b'X' | b'.' | b'-' | b'_') {
            nonmask[(index + 1) % nonmask.len()]
        } else {
            index
        };
        if !key_char || !is_boundary(bytes, index) {
            continue;
        }
        for prefix in SECRET_VALUE_PREFIXES {
            if !bytes[index..].starts_with(prefix.as_bytes()) {
                continue;
            }
            let dotted = matches!(prefix, "eyJ" | "SG." | "ya29.");
            let end = if dotted {
                dotted_end.saturating_sub(trailing_dots)
            } else {
                plain_end
            };
            let body_start = index + prefix.len();
            if end.saturating_sub(index) < MIN_KNOWN_SECRET_LEN || end <= body_start {
                continue;
            }
            if nonmask[body_start % nonmask.len()] >= end {
                continue;
            }
            if prefix == "eyJ"
                && (dots.saturating_sub(trailing_dots) != 2
                    || first_dot - index < 4
                    || second_dot - first_dot <= 4
                    || end - second_dot <= 4)
            {
                continue;
            }
            found.push(index..end);
            break;
        }
    }
    found
}

fn is_jwt_shape(token: &str) -> bool {
    let mut segments = token.split('.');
    (0..3).all(|_| {
        segments.next().is_some_and(|part| {
            part.len() >= 4
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        })
    }) && segments.next().is_none()
}

fn is_basic_credential(token: &str) -> bool {
    let decoded = STANDARD
        .decode(token)
        .or_else(|_| STANDARD_NO_PAD.decode(token));
    decoded.is_ok_and(|bytes| {
        std::str::from_utf8(&bytes).is_ok_and(|text| {
            !text.chars().any(char::is_control)
                && text
                    .split_once(':')
                    .is_some_and(|(_, pass)| !pass.is_empty())
        })
    })
}

fn value_token(text: &str, url: bool, shell_refs: bool) -> &str {
    let end = delimiter_index(text, shell_refs, |ch| {
        ch.is_whitespace()
            || matches!(ch, '"' | '\'' | '\x60' | ',' | ')' | '<' | '>')
            || (!url && matches!(ch, ';' | ']'))
    });
    &text[..end]
}

fn has_unclosed_braced_reference(text: &str) -> bool {
    if !(text.starts_with("\u{24}{") || text.starts_with("{{")) {
        return false;
    }
    let mut depth = 0usize;
    for ch in text.chars() {
        if ch == '{' {
            depth += 1;
        } else if ch == '}' {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return false;
            }
        }
    }
    depth != 0
}

fn delimiter_index(text: &str, shell_refs: bool, delimiter: impl Fn(char) -> bool) -> usize {
    let mut chars = text.char_indices();
    while let Some((index, ch)) = chars.next() {
        let rest = &text[index..];
        let brackets = if rest.starts_with("\u{24}{") || rest.starts_with("{{") {
            Some(('{', '}'))
        } else if shell_refs && rest.starts_with("$(") {
            Some(('(', ')'))
        } else {
            None
        };
        if let Some((open, close)) = brackets {
            skip_brackets(&mut chars, ch, open, close);
        } else if delimiter(ch) {
            return index;
        }
    }
    text.len()
}

fn url_spans(url: &str, start: usize, shell_refs: bool, found: &mut Vec<Range<usize>>) {
    let mut authority_start = 0;
    for boundary in url
        .match_indices("://")
        .map(|(index, _)| index)
        .chain(std::iter::once(url.len()))
    {
        let segment = &url[authority_start..boundary];
        let authority_end =
            delimiter_index(segment, shell_refs, |ch| matches!(ch, '/' | '?' | '#'));
        let authority = &segment[..authority_end];
        if let Some((userinfo, host)) = authority.rsplit_once('@')
            && !host.is_empty()
            && let Some((user, pass)) = userinfo.split_once(':')
            && !user.is_empty()
            && !is_exempt_secret_value(pass, shell_refs)
        {
            let offset = start + authority_start + user.len() + 1;
            found.push(offset..offset + pass.len());
        }
        authority_start = boundary + 3;
    }
    let query_start = delimiter_index(url, shell_refs, |ch| matches!(ch, '?' | '#'));
    if query_start == url.len() {
        return;
    }
    let mut cursor = query_start + 1;
    while cursor < url.len() {
        let rest = &url[cursor..];
        let end = delimiter_index(rest, shell_refs, |ch| matches!(ch, '&' | '?' | '#' | ';'));
        let pair = &rest[..end];
        if let Some((key, value)) = pair.split_once('=')
            && secret_key_value(key, value, false, shell_refs)
        {
            let from = start + cursor + key.len() + 1;
            found.push(from..from + value.len());
        }
        cursor += end + 1;
    }
}

/// Returns the label of an exact private key marker and the remaining text.
pub fn private_key_marker(text: &str) -> Option<(&str, &str)> {
    let (label, rest) = text.strip_prefix("-----BEGIN ")?.split_once("-----")?;
    let label_base = label.strip_suffix(" BLOCK").unwrap_or(label);
    let qualifiers = label_base.strip_suffix("PRIVATE KEY")?;
    if !qualifiers.is_empty() {
        let words = qualifiers.strip_suffix(' ')?;
        if !words.split(' ').all(|word| {
            !word.is_empty()
                && word
                    .bytes()
                    .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
        }) {
            return None;
        }
    }
    Some((label, rest))
}

fn skip_brackets(chars: &mut std::str::CharIndices<'_>, ch: char, open: char, close: char) {
    let mut depth = usize::from(ch == open);
    for (_, ch) in chars.by_ref() {
        if ch == open {
            depth += 1;
        } else if ch == close {
            depth -= 1;
            if depth == 0 {
                break;
            }
        }
    }
}
