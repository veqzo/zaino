use std::ops::Range;
use std::path::Path;

use zaino_config::{is_exempt_secret_value, is_valid_var_name, secret_key_value};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RuleSet {
    Prose,
    Shell,
    Code,
    Config,
}

pub(super) fn is_markdown(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown"))
}

pub(super) fn support_file_rule_set(path: &Path) -> RuleSet {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if name.eq_ignore_ascii_case("dockerfile")
        || name.to_ascii_lowercase().starts_with("dockerfile.")
        || name.to_ascii_lowercase().ends_with(".dockerfile")
    {
        return RuleSet::Shell;
    }
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();
    language_rule_set(extension).unwrap_or(RuleSet::Config)
}

pub(super) fn fence_rule_set(info: &str) -> RuleSet {
    info.split_whitespace()
        .next()
        .and_then(language_rule_set)
        .unwrap_or(RuleSet::Prose)
}

fn language_rule_set(language: &str) -> Option<RuleSet> {
    Some(match language.to_ascii_lowercase().as_str() {
        "sh" | "bash" | "shell" | "zsh" | "console" | "env" | "envrc" | "dotenv" | "powershell"
        | "ps1" | "pwsh" | "dockerfile" => RuleSet::Shell,
        "js" | "javascript" | "mjs" | "cjs" | "jsx" | "ts" | "typescript" | "mts" | "cts"
        | "tsx" | "py" | "python" | "go" | "rs" | "rust" | "rb" | "ruby" | "java" | "kt"
        | "kotlin" | "swift" | "c" | "h" | "cpp" | "c++" | "cs" | "csharp" | "php" | "lua"
        | "vue" | "svelte" => RuleSet::Code,
        "yaml" | "yml" | "toml" | "ini" | "conf" | "cfg" | "properties" | "json" | "jsonc"
        | "json5" | "xml" | "hcl" | "tf" => RuleSet::Config,
        "txt" | "text" | "plaintext" | "rst" | "adoc" => RuleSet::Prose,
        _ => return None,
    })
}

pub(super) struct Assignment<'a> {
    pub(super) key: &'a str,
    pub(super) value: Range<usize>,
}

pub(super) struct LineAssignments<'a> {
    pub(super) secrets: Vec<Assignment<'a>>,
    pub(super) block_key: Option<&'a str>,
}

pub(super) fn assignments(line: &str, mode: RuleSet) -> LineAssignments<'_> {
    let mut result = LineAssignments {
        secrets: Vec::new(),
        block_key: None,
    };
    if mode == RuleSet::Prose && line.trim_start().starts_with('|') {
        return result;
    }

    let bytes = line.as_bytes();
    let mut cursor = 0;
    let mut flow_depth = 0usize;
    let mut shell_test = false;
    while let Some(&byte) = bytes.get(cursor) {
        let start = cursor;
        cursor += 1;

        if mode == RuleSet::Shell
            && let Some(end) = scan_shell_word(line, start, &mut shell_test, &mut result)
        {
            cursor = end;
            continue;
        }

        if matches!(mode, RuleSet::Config | RuleSet::Code | RuleSet::Shell)
            && matches!(byte, b'"' | b'\'' | b'\x60')
            && is_literal_open(bytes, start)
        {
            let Some(end) = closing_quote(line, start, byte, mode) else {
                break;
            };
            if mode == RuleSet::Shell
                && is_header_argument(line, start)
                && let Some((key, raw)) = line[start + 1..end].split_once(':')
                && is_identifier(key, true)
                && secret_key_value(key, raw, false, byte != b'\'')
            {
                let value_start = end - raw.trim_start().len();
                result.secrets.push(Assignment {
                    key,
                    value: value_start..end,
                });
            }
            cursor = end + 1;
            continue;
        }

        if byte == b'$' && bytes.get(cursor) == Some(&b'{') {
            cursor = braced_end(line, cursor).unwrap_or(line.len());
            continue;
        }
        if mode == RuleSet::Config {
            if matches!(byte, b'{' | b'[') {
                flow_depth += 1;
            } else if matches!(byte, b'}' | b']') {
                flow_depth = flow_depth.saturating_sub(1);
            } else if matches!(byte, b'#' | b';')
                && is_word_start(bytes, start)
                && !line[..start].trim().is_empty()
            {
                break;
            }
        }

        if !matches!(byte, b'=' | b':') || shell_test || is_operator(bytes, start) {
            continue;
        }
        if byte == b':' && bytes.get(cursor) == Some(&b'=') {
            if mode != RuleSet::Code {
                continue;
            }
            cursor += 1;
        }
        cursor = scan_assignment(line, mode, start, cursor, flow_depth, &mut result);
    }
    result
}

fn is_word_start(bytes: &[u8], index: usize) -> bool {
    index == 0
        || bytes[index - 1].is_ascii_whitespace()
        || matches!(bytes[index - 1], b';' | b'&' | b'|' | b'(')
}

fn is_literal_open(bytes: &[u8], start: usize) -> bool {
    start == 0 || !bytes[start - 1].is_ascii_alphanumeric()
}

fn is_operator(bytes: &[u8], index: usize) -> bool {
    let prev = index.checked_sub(1).and_then(|prev| bytes.get(prev));
    let next = bytes.get(index + 1);
    match bytes[index] {
        b'=' => {
            matches!(prev, Some(b'=' | b'!' | b'<' | b'>' | b':'))
                || matches!(next, Some(b'=' | b'>'))
        }
        b':' => matches!(prev, Some(b'?' | b':')) || matches!(next, Some(b':')),
        _ => false,
    }
}

fn assignment_key(lhs: &str, mode: RuleSet) -> Option<&str> {
    if lhs.ends_with(']') {
        if mode != RuleSet::Code {
            return None;
        }
        let inner = lhs.strip_suffix(']')?.trim_end();
        let (key, start) = quoted_key(inner)?;
        return inner[..start].trim_end().ends_with('[').then_some(key);
    }
    if mode != RuleSet::Shell
        && let Some((key, _)) = quoted_key(lhs)
    {
        return Some(key);
    }

    let suffix = lhs.trim_end_matches(if mode == RuleSet::Prose {
        &['*', '\x60'][..]
    } else {
        &[][..]
    });
    let start = suffix
        .as_bytes()
        .iter()
        .rposition(|byte| !(byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')))
        .map_or(0, |index| index + 1);
    let key = &suffix[start..];
    let lead = &suffix[..start];
    if start == suffix.len() || !is_identifier(key, mode != RuleSet::Shell) {
        return None;
    }
    if mode == RuleSet::Shell
        && !lead.is_empty()
        && !lead.as_bytes().last().is_some_and(u8::is_ascii_whitespace)
        && !lead.ends_with('$')
        && !lead.ends_with("$env:")
        && !lead.ends_with(['\x60', ';', '&', '|', ','])
    {
        return None;
    }
    if mode == RuleSet::Prose && lead.ends_with('.') {
        return None;
    }
    Some(key)
}

fn quoted_key(lhs: &str) -> Option<(&str, usize)> {
    let quote = *lhs.as_bytes().last()?;
    if !matches!(quote, b'\'' | b'"') {
        return None;
    }
    let end = lhs.len() - 1;
    let start = lhs.as_bytes()[..end]
        .iter()
        .rposition(|&byte| byte == quote)?;
    Some((&lhs[start + 1..end], start))
}

fn is_identifier(key: &str, allow_hyphens: bool) -> bool {
    if allow_hyphens {
        !key.is_empty()
            && key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    } else {
        is_valid_var_name(key)
    }
}

fn literal_value(
    line: &str,
    start: usize,
    mode: RuleSet,
    glued: bool,
    flow: bool,
) -> Option<(Range<usize>, usize, bool)> {
    let rest = &line[start..];
    let first = *rest.as_bytes().first()?;
    if matches!(first, b'"' | b'\'' | b'\x60') {
        let close = closing_quote(line, start, first, mode)?;
        let after = &line[close + 1..];
        if mode == RuleSet::Code
            && ((first == b'\x60' && line[start + 1..close].contains("\u{24}{"))
                || !is_literal_expression_end(after))
        {
            return None;
        }
        if mode == RuleSet::Shell && !is_shell_word_end(after) {
            return None;
        }
        if first == b'\x60' && mode == RuleSet::Shell {
            return None;
        }
        return Some((start + 1..close, close + 1, true));
    }
    if mode == RuleSet::Prose
        && rest.starts_with("**")
        && let Some(end) = rest[2..].find("**")
    {
        return Some((start + 2..start + 2 + end, start + 4 + end, true));
    }
    if mode == RuleSet::Code || (mode == RuleSet::Shell && !glued) {
        return None;
    }

    let mut from = start;
    if mode == RuleSet::Config {
        if first == b'*' {
            return None;
        }
        while line[from..].starts_with('&') || line[from..].starts_with("!!") {
            let tag_end = line[from..].find(char::is_whitespace)?;
            let value = line[from + tag_end..].trim_start();
            from = line.len() - value.len();
        }
        if from != start && line[from..].starts_with(['"', '\'']) {
            return literal_value(line, from, mode, glued, flow);
        }
    }
    let rest = &line[from..];
    let braced = (rest.starts_with("\u{24}{") || rest.starts_with("{{"))
        .then(|| braced_end(line, from + usize::from(rest.starts_with('$'))))
        .flatten();
    let end = if let Some(end) =
        braced.filter(|&end| mode != RuleSet::Config || is_config_value_end(&line[end..], flow))
    {
        end
    } else if mode == RuleSet::Shell && rest.starts_with("$(") {
        return None;
    } else {
        from + match mode {
            RuleSet::Shell => rest.find(|ch: char| {
                ch.is_whitespace() || matches!(ch, ';' | '&' | '|' | ')' | '#' | '\x60')
            }),
            RuleSet::Prose => rest.find(|ch: char| ch.is_whitespace() || ch == '\x60'),
            RuleSet::Config => rest
                .char_indices()
                .find(|&(index, ch)| {
                    (flow && matches!(ch, ',' | '}' | ']'))
                        || (matches!(ch, '#' | ';')
                            && index > 0
                            && rest.as_bytes()[index - 1].is_ascii_whitespace())
                })
                .map(|(index, _)| index),
            RuleSet::Code => None,
        }
        .unwrap_or(rest.len())
    };
    let raw = line[from..end].trim_end();
    let value = if mode == RuleSet::Prose {
        raw.trim_end_matches(['.', ',', ';', ':', ')'])
    } else {
        raw
    };
    (!value.is_empty()).then_some((from..from + value.len(), end, false))
}

fn closing_quote(line: &str, start: usize, quote: u8, mode: RuleSet) -> Option<usize> {
    let bytes = line.as_bytes();
    let escapes = !(mode == RuleSet::Shell && quote == b'\'');
    let mut cursor = start + 1;
    while let Some(&byte) = bytes.get(cursor) {
        if byte == b'\\' && escapes {
            cursor += 2;
            continue;
        }
        if byte == quote
            && (mode != RuleSet::Prose
                || line[cursor + 1..].chars().next().is_none_or(|ch| {
                    ch.is_whitespace() || matches!(ch, '.' | ',' | ';' | ':' | ')' | ']' | '}')
                }))
        {
            return Some(cursor);
        }
        cursor += 1;
    }
    None
}

fn is_literal_expression_end(after: &str) -> bool {
    let after = after.trim_start();
    after.is_empty() || after.starts_with([';', ',', ')', '}', ']', '#']) || after.starts_with("//")
}

fn is_shell_word_end(after: &str) -> bool {
    after.chars().next().is_none_or(|ch| {
        ch.is_whitespace() || matches!(ch, ';' | '&' | '|' | ')' | '#' | '\x60' | ',')
    })
}

fn is_prose_end(after: &str) -> bool {
    let after = after.trim();
    after.is_empty() || after.starts_with('\x60')
}

fn is_config_value_end(after: &str, flow: bool) -> bool {
    let after = after.trim_start();
    after.is_empty()
        || after.starts_with(['#', ';'])
        || (flow && after.starts_with([',', '}', ']']))
}

fn credential_shape(value: &str) -> bool {
    value.len() >= 12
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        && value.bytes().any(|b| b.is_ascii_digit())
        && value.bytes().any(|b| b.is_ascii_alphabetic())
}

fn braced_end(text: &str, start: usize) -> Option<usize> {
    let mut depth = 0;
    for (offset, byte) in text.as_bytes()[start..].iter().enumerate() {
        if *byte == b'{' {
            depth += 1;
        } else if *byte == b'}' {
            depth -= 1;
            if depth == 0 {
                return Some(start + offset + 1);
            }
        }
    }
    None
}

fn is_header_argument(line: &str, quote: usize) -> bool {
    line[..quote]
        .split_whitespace()
        .next_back()
        .is_some_and(|flag| matches!(flag, "-H" | "--header"))
}

fn shell_user_option(line: &str, start: usize) -> Option<(usize, Option<Range<usize>>)> {
    let rest = line.get(start..)?;
    let argument = if let Some(arg) = rest.strip_prefix("--user=") {
        arg
    } else {
        let arg = rest
            .strip_prefix("-u")
            .or_else(|| rest.strip_prefix("--user"))?;
        if !arg.starts_with(char::is_whitespace) {
            return None;
        }
        arg.trim_start()
    };
    let offset = line.len() - argument.len();
    let first = *argument.as_bytes().first()?;
    let (begin, end, next) = if matches!(first, b'\'' | b'"') {
        let end = closing_quote(line, offset, first, RuleSet::Shell)?;
        (offset + 1, end, end + 1)
    } else {
        let len = argument
            .find(|ch: char| ch.is_whitespace() || matches!(ch, ';' | '&' | '|'))
            .unwrap_or(argument.len());
        (offset, offset + len, offset + len)
    };
    let value = line[begin..end].split_once(':').and_then(|(user, pass)| {
        (!user.is_empty() && !is_exempt_secret_value(pass, first != b'\''))
            .then_some((begin + user.len() + 1)..end)
    });
    Some((next, value))
}

fn record_shell_user(line: &str, start: usize, result: &mut LineAssignments<'_>) -> Option<usize> {
    let (end, credential) = shell_user_option(line, start)?;
    if let Some(value) = credential {
        result.secrets.push(Assignment {
            key: "PASSWORD",
            value,
        });
    }
    Some(end)
}

fn scan_assignment<'a>(
    line: &'a str,
    mode: RuleSet,
    start: usize,
    cursor: usize,
    flow_depth: usize,
    result: &mut LineAssignments<'a>,
) -> usize {
    let bytes = line.as_bytes();
    let byte = bytes[start];
    let lhs = line[..start].trim_end();
    let rhs = line[cursor..].trim_start();
    let value_start = line.len() - rhs.len();
    let glued = byte == b'=' && lhs.len() == start && value_start == cursor;
    let rule = if mode == RuleSet::Prose && glued {
        RuleSet::Shell
    } else {
        mode
    };
    let Some(key) = assignment_key(lhs, rule) else {
        return cursor;
    };
    if rhs.is_empty() || (rule == RuleSet::Shell && byte != b'=') {
        return cursor;
    }

    if rule == RuleSet::Config && matches!(rhs.as_bytes()[0], b'{' | b'[') && !rhs.starts_with("{{")
    {
        return value_start;
    }
    let Some((value, end, quoted)) = literal_value(line, value_start, rule, glued, flow_depth != 0)
    else {
        return cursor;
    };
    if rule == RuleSet::Config && !quoted && matches!(&line[value.clone()], "|" | ">") {
        result.block_key = Some(key);
    } else {
        let literal = &line[value.clone()];
        let raw = if quoted {
            literal
        } else {
            line[value.start..end].trim_end()
        };
        let detect = (rule != RuleSet::Prose
            || quoted
            || is_prose_end(&line[end..])
            || credential_shape(literal))
            && secret_key_value(
                key,
                raw,
                rule == RuleSet::Prose,
                mode == RuleSet::Shell && (!quoted || bytes[value.start - 1] != b'\''),
            );
        if detect {
            result.secrets.push(Assignment { key, value });
        }
    }
    end
}

fn scan_shell_word(
    line: &str,
    start: usize,
    shell_test: &mut bool,
    result: &mut LineAssignments<'_>,
) -> Option<usize> {
    let bytes = line.as_bytes();
    let byte = bytes[start];
    let cursor = start + 1;
    if is_word_start(bytes, start) {
        if let Some(end) = record_shell_user(line, start, result) {
            return Some(end);
        }
        if line[start..]
            .strip_prefix("test")
            .is_some_and(|rest| rest.starts_with(char::is_whitespace))
            || (byte == b'[' && matches!(bytes.get(cursor), Some(b' ' | b'\t' | b'[')))
        {
            *shell_test = true;
        }
    }
    if matches!(byte, b']' | b';' | b'&' | b'|') {
        *shell_test = false;
    }
    None
}
