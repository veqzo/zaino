use std::ops::Range;

use zaino_config::private_key_marker;

pub(super) fn quote_container(mut line: &str) -> (&str, usize) {
    let mut depth = 0;
    while let Some(rest) = line.trim_start_matches([' ', '\t']).strip_prefix('>') {
        line = rest.strip_prefix(' ').unwrap_or(rest);
        depth += 1;
    }
    (line, depth)
}

pub(super) fn private_key_block(
    lines: &[&str],
    index: usize,
    markdown: bool,
) -> Option<Range<usize>> {
    let (line, depth) = quote_container(lines[index]);
    let mut previous = 0;
    let mut inline_code = false;
    for (start, _) in line.match_indices("-----BEGIN ") {
        inline_code ^= line[previous..start]
            .bytes()
            .filter(|&byte| byte == b'\x60')
            .count()
            % 2
            == 1;
        previous = start;
        if markdown && inline_code {
            continue;
        }
        let Some((label, rest)) = private_key_marker(&line[start..]) else {
            continue;
        };
        let suffix = rest.strip_prefix("\\r").unwrap_or(rest);
        if let Some(escaped) = suffix.strip_prefix("\\n")
            && escaped
                .split("\\n")
                .map(|line| line.trim().trim_end_matches("\\r"))
                .find(|line| !line.is_empty() && !is_header(line, label))
                .is_some_and(|line| is_body(trim_body(line)))
        {
            return Some(index..index + 1);
        }
        let suffix = suffix.strip_prefix("\\n").unwrap_or(suffix).trim();
        if !suffix
            .trim_matches([' ', '"', '\'', '\x60', '+', ','])
            .is_empty()
        {
            continue;
        }
        let mut cursor = index + 1;
        while let Some(raw) = lines.get(cursor) {
            let (line, body_depth) = quote_container(raw);
            let line = line.trim();
            if body_depth != depth || !(line.is_empty() || is_header(line, label)) {
                break;
            }
            cursor += 1;
        }
        let body_start = cursor;
        while let Some(raw) = lines.get(cursor) {
            let (line, body_depth) = quote_container(raw);
            let body = trim_body(line);
            let terminated_tail = lines.get(cursor + 1).is_some_and(|next| {
                let (next, next_depth) = quote_container(next);
                next_depth == depth && (is_end(next, label) || is_checksum(next, label))
            });
            // CamelCase prose is not an unterminated body tail unless an END or checksum confirms it.
            if body_depth != depth
                || !is_body(body)
                || (cursor > body_start && is_camel_case_prose(body) && !terminated_tail)
            {
                break;
            }
            cursor += 1;
        }
        if cursor == body_start {
            continue;
        }
        // A short final line is unambiguous when followed by the checksum or the matching end.
        if let Some(raw) = lines.get(cursor) {
            let (line, body_depth) = quote_container(raw);
            let tail = trim_body(line);
            if body_depth == depth
                && is_short_tail(tail)
                && (tail.len().is_multiple_of(4)
                    && tail.bytes().all(|byte| !byte.is_ascii_lowercase())
                    || lines.get(cursor + 1).is_some_and(|next| {
                        let (next, next_depth) = quote_container(next);
                        next_depth == depth && (is_end(next, label) || is_checksum(next, label))
                    }))
            {
                cursor += 1;
            }
        }
        while let Some(raw) = lines.get(cursor) {
            let (line, body_depth) = quote_container(raw);
            if body_depth != depth {
                break;
            }
            if is_end(line, label) {
                cursor += 1;
                break;
            }
            if !(line.trim().is_empty() || is_checksum(line, label)) {
                break;
            }
            cursor += 1;
        }
        return Some(index..cursor);
    }
    None
}

fn is_end(line: &str, label: &str) -> bool {
    line.trim()
        .trim_start_matches(['"', '\'', '\x60'])
        .strip_prefix("-----END ")
        .and_then(|line| line.strip_prefix(label))
        .and_then(|line| line.strip_prefix("-----"))
        .is_some_and(|suffix| {
            let suffix = suffix.trim_matches([' ', '\t', '"', '\'', '\x60', ';', ',']);
            suffix.is_empty() || (suffix.starts_with("</") && suffix.ends_with('>'))
        })
}

fn is_header(line: &str, label: &str) -> bool {
    let headers: &[&str] = if label == "PGP PRIVATE KEY BLOCK" {
        &["Version:", "Comment:", "Hash:", "Charset:", "MessageID:"]
    } else {
        &["Proc-Type:", "DEK-Info:", "Comment:"]
    };
    headers.iter().any(|prefix| line.starts_with(prefix))
}

fn trim_body(line: &str) -> &str {
    let line = line.trim();
    line.chars()
        .next()
        .filter(|ch| matches!(ch, '"' | '\'' | '\x60'))
        .and_then(|quote| {
            let (body, suffix) = line[1..].split_once(quote)?;
            suffix
                .trim_matches([' ', '+', ','])
                .is_empty()
                .then_some(body)
        })
        .unwrap_or(line)
        .trim_end_matches("\\n")
        .trim_end_matches(['"', '\'', '\x60'])
}

pub(super) fn count_body_lines(lines: &[&str]) -> usize {
    lines
        .iter()
        .skip(1)
        .filter(|line| {
            let line = trim_body(quote_container(line).0);
            !line.is_empty() && is_base64_text(line) && !line.starts_with('=')
        })
        .count()
}

fn is_body(line: &str) -> bool {
    line.trim_end_matches('=').len() >= 16 && is_base64_text(line)
}

fn is_camel_case_prose(line: &str) -> bool {
    let bytes = line.as_bytes();
    bytes.first().is_some_and(u8::is_ascii_uppercase)
        && bytes.iter().all(u8::is_ascii_alphabetic)
        && bytes
            .windows(2)
            .any(|pair| pair[0].is_ascii_lowercase() && pair[1].is_ascii_uppercase())
}

fn is_short_tail(line: &str) -> bool {
    !line.is_empty() && line.len() < 16 && is_base64_text(line)
}

fn is_checksum(line: &str, label: &str) -> bool {
    label == "PGP PRIVATE KEY BLOCK"
        && line
            .trim()
            .strip_prefix('=')
            .is_some_and(|line| line.len() == 4 && is_base64_text(line))
}

fn is_base64_text(line: &str) -> bool {
    let body = line.trim_end_matches('=');
    line.len() - body.len() <= 2
        && body
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/'))
}
