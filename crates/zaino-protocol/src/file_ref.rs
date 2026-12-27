/// Parse a Markdown or Rich View file target and optional line.
#[must_use]
pub fn parse_file_target(target: &str) -> Option<(&str, Option<u32>)> {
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
    Some((raw_path, line))
}
fn has_hidden_format_character(value: &str) -> bool {
    value.chars().any(is_bidi_or_zero_width_format)
}

/// Returns whether a format character can hide or reorder display text.
#[must_use]
pub fn is_bidi_or_zero_width_format(character: char) -> bool {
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
