//! Conditional Markdown comment block evaluation (`harness`, `role`, `machine`).

use std::fmt;

use thiserror::Error;

/// Dimension targeted by a conditional comment block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConditionKind {
    /// `<!-- harness: ... -->` / `<!-- /harness -->`
    Harness,
    /// `<!-- role: ... -->` / `<!-- /role -->`
    Role,
    /// `<!-- machine: ... -->` / `<!-- /machine -->`
    Machine,
}

impl fmt::Display for ConditionKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Harness => f.write_str("harness"),
            Self::Role => f.write_str("role"),
            Self::Machine => f.write_str("machine"),
        }
    }
}

/// Active evaluation context for conditional Markdown comment blocks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConditionContext<'a> {
    /// Active Harness identifier (`"claude"` or `"agy"`), if any.
    pub harness: Option<&'a str>,
    /// Active Role identifier, or `None` during `Default` generation.
    pub role: Option<&'a str>,
    /// Active Machine name, if any.
    pub machine: Option<&'a str>,
}

/// Errors produced when conditional comment blocks are malformed or unbalanced.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ConditionalError {
    /// An opening conditional comment declared no values.
    #[error("conditional `<!-- {kind}: ... -->` on line {line} has no values")]
    EmptyValues {
        /// Conditional kind.
        kind: ConditionKind,
        /// 1-based line number of the opening directive.
        line: usize,
    },
    /// A closing conditional comment had no matching opening block.
    #[error("unexpected closing `<!-- /{kind} -->` on line {line}")]
    UnexpectedClosing {
        /// Conditional kind.
        kind: ConditionKind,
        /// 1-based line number of the closing directive.
        line: usize,
    },
    /// A closing conditional comment did not match the innermost open block.
    #[error(
        "mismatched closing `<!-- /{found} -->` on line {line}: expected `<!-- /{expected} -->`"
    )]
    MismatchedClosing {
        /// Expected closing kind.
        expected: ConditionKind,
        /// Encountered closing kind.
        found: ConditionKind,
        /// 1-based line number of the closing directive.
        line: usize,
    },
    /// An opening conditional comment was never closed before EOF.
    #[error("unclosed `<!-- {kind}: ... -->` opened on line {line}")]
    UnclosedBlock {
        /// Conditional kind.
        kind: ConditionKind,
        /// 1-based line number of the opening directive.
        line: usize,
    },
}

/// Tracks `CommonMark` fenced code blocks (`` ``` `` or `~~~`) across lines.
#[derive(Debug, Default)]
pub(crate) struct FenceTracker {
    active: Option<(char, usize)>,
}

impl FenceTracker {
    /// Advances state for `line` and returns `true` when `line` is a fence delimiter or inside a fence.
    pub(crate) fn step(&mut self, line: &str) -> bool {
        let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
        let trimmed_cr = line.strip_suffix('\r').unwrap_or(line);

        if let Some((fence_char, open_len)) = self.active {
            if leading_spaces <= 3 {
                let rest = &trimmed_cr[leading_spaces..];
                let count = rest.bytes().take_while(|&b| b == fence_char as u8).count();
                if count >= open_len && rest[count..].trim_matches([' ', '\t']).is_empty() {
                    self.active = None;
                }
            }
            return true;
        }

        if leading_spaces > 3 {
            return false;
        }

        let rest = &trimmed_cr[leading_spaces..];
        if let Some(count) = opening_fence_len(rest, '`')
            && !rest[count..].contains('`')
        {
            self.active = Some(('`', count));
            return true;
        }
        if let Some(count) = opening_fence_len(rest, '~') {
            self.active = Some(('~', count));
            return true;
        }

        false
    }
}

fn opening_fence_len(rest: &str, ch: char) -> Option<usize> {
    let count = rest.bytes().take_while(|&b| b == ch as u8).count();
    (count >= 3).then_some(count)
}

#[derive(Debug)]
enum Segment<'a> {
    Text(&'a str),
    Open {
        kind: ConditionKind,
        values: Vec<String>,
    },
    Close {
        kind: ConditionKind,
    },
}

#[derive(Debug, Clone, Copy)]
struct OpenFrame {
    kind: ConditionKind,
    line: usize,
    matched: bool,
}

/// Evaluates `<!-- harness: ... -->`, `<!-- role: ... -->`, and `<!-- machine: ... -->` blocks.
///
/// Unmatched blocks and all directive tags are stripped. Regular HTML comments and fenced code
/// blocks are preserved verbatim.
pub fn evaluate_conditionals(
    body: &str,
    ctx: &ConditionContext<'_>,
) -> Result<String, ConditionalError> {
    let normalized = body.replace("\r\n", "\n");
    let content = normalized.strip_suffix('\n').unwrap_or(&normalized);
    let mut fence = FenceTracker::default();
    let mut stack: Vec<OpenFrame> = Vec::new();
    let mut out_lines: Vec<String> = Vec::new();
    let mut last_was_blank = false;
    let mut saw_removed_boundary = false;

    for (idx, raw_line) in content.split('\n').enumerate() {
        let lineno = idx + 1;

        let stack_matches = stack.iter().all(|frame| frame.matched);

        if fence.step(raw_line) {
            if stack_matches {
                out_lines.push(raw_line.to_owned());
                last_was_blank = false;
                saw_removed_boundary = false;
            } else {
                saw_removed_boundary = true;
            }
            continue;
        }

        let segments = tokenize_line(raw_line, lineno)?;
        let has_directives = segments
            .iter()
            .any(|seg| matches!(seg, Segment::Open { .. } | Segment::Close { .. }));

        if !has_directives {
            if stack_matches {
                if raw_line.trim().is_empty() {
                    if !((out_lines.is_empty() || last_was_blank) && saw_removed_boundary) {
                        out_lines.push(String::new());
                        last_was_blank = true;
                    }
                } else {
                    out_lines.push(raw_line.to_owned());
                    last_was_blank = false;
                    saw_removed_boundary = false;
                }
            } else {
                saw_removed_boundary = true;
            }
            continue;
        }

        let mut buf = String::new();
        let mut saw_non_ws_text = false;
        let mut dropped_non_empty_text = false;

        for seg in segments {
            match seg {
                Segment::Text(text) => {
                    if !text.trim().is_empty() {
                        saw_non_ws_text = true;
                    }
                    if stack.iter().all(|frame| frame.matched) {
                        buf.push_str(text);
                    } else if !text.is_empty() {
                        dropped_non_empty_text = true;
                    }
                }
                Segment::Open { kind, values } => {
                    let matched = matches_ctx(kind, &values, ctx);
                    stack.push(OpenFrame {
                        kind,
                        line: lineno,
                        matched,
                    });
                }
                Segment::Close { kind } => match stack.pop() {
                    None => {
                        return Err(ConditionalError::UnexpectedClosing { kind, line: lineno });
                    }
                    Some(frame) if frame.kind != kind => {
                        return Err(ConditionalError::MismatchedClosing {
                            expected: frame.kind,
                            found: kind,
                            line: lineno,
                        });
                    }
                    Some(_) => {}
                },
            }
        }

        if !saw_non_ws_text || buf.trim().is_empty() {
            saw_removed_boundary = true;
            continue;
        }

        if dropped_non_empty_text {
            let trimmed_end = buf.trim_end_matches([' ', '\t']).to_owned();
            out_lines.push(trimmed_end);
        } else {
            out_lines.push(buf);
        }
        last_was_blank = false;
        saw_removed_boundary = false;
    }

    if let Some(frame) = stack.into_iter().next() {
        return Err(ConditionalError::UnclosedBlock {
            kind: frame.kind,
            line: frame.line,
        });
    }

    if saw_removed_boundary {
        while out_lines.last().is_some_and(String::is_empty) {
            out_lines.pop();
        }
    }

    if out_lines.iter().all(String::is_empty) {
        return Ok(String::new());
    }

    let mut rendered = out_lines.join("\n");
    rendered.push('\n');
    Ok(rendered)
}

fn matches_ctx(kind: ConditionKind, values: &[String], ctx: &ConditionContext<'_>) -> bool {
    let active = match kind {
        ConditionKind::Harness => ctx.harness,
        ConditionKind::Role => ctx.role,
        ConditionKind::Machine => ctx.machine,
    };
    match active {
        Some(current) => values.iter().any(|value| value == current),
        None => false,
    }
}

/// Returns `true` when `body` contains a harness, role, or machine conditional directive
/// outside fenced code blocks.
///
/// This shares the same fence tracking and line tokenizer as [`evaluate_conditionals`], so
/// mid-line directives, compact `<!--harness:claude-->` forms, and fenced code blocks behave
/// consistently. Malformed directives count as present because they are not lossless.
#[must_use]
pub fn has_conditional_directives(body: &str) -> bool {
    let normalized = body.replace("\r\n", "\n");
    let mut fence = FenceTracker::default();
    for (idx, line) in normalized.split('\n').enumerate() {
        if fence.step(line) {
            continue;
        }
        let Ok(segments) = tokenize_line(line, idx + 1) else {
            return true;
        };
        if segments
            .iter()
            .any(|segment| matches!(segment, Segment::Open { .. } | Segment::Close { .. }))
        {
            return true;
        }
    }
    false
}

fn tokenize_line(line: &str, lineno: usize) -> Result<Vec<Segment<'_>>, ConditionalError> {
    let mut segments = Vec::new();
    let mut cursor = 0usize;
    let mut text_start = 0usize;

    while cursor < line.len() {
        let rem = &line[cursor..];
        if rem.starts_with('`') {
            let tick_count = rem.bytes().take_while(|&b| b == b'`').count();
            if let Some(span_end) = find_closing_backticks(line, cursor + tick_count, tick_count) {
                cursor = span_end;
                continue;
            }
            cursor += tick_count;
            continue;
        }

        if rem.starts_with("<!--")
            && let Some(close_rel) = rem[4..].find("-->")
        {
            let comment_end = cursor + 4 + close_rel + 3;
            let inner = &line[cursor + 4..cursor + 4 + close_rel];
            if let Some(directive) = parse_directive(inner, lineno)? {
                if cursor > text_start {
                    segments.push(Segment::Text(&line[text_start..cursor]));
                }
                segments.push(directive);
                cursor = comment_end;
                text_start = comment_end;
                continue;
            }
            cursor = comment_end;
            continue;
        }

        let Some(ch) = rem.chars().next() else {
            break;
        };
        cursor += ch.len_utf8();
    }

    if text_start < line.len() {
        segments.push(Segment::Text(&line[text_start..]));
    } else if segments.is_empty() {
        segments.push(Segment::Text(""));
    }

    Ok(segments)
}

fn find_closing_backticks(line: &str, mut pos: usize, target_len: usize) -> Option<usize> {
    while pos < line.len() {
        let rem = &line[pos..];
        if rem.starts_with('`') {
            let run = rem.bytes().take_while(|&b| b == b'`').count();
            if run == target_len {
                return Some(pos + run);
            }
            pos += run;
        } else {
            let ch = rem.chars().next()?;
            pos += ch.len_utf8();
        }
    }
    None
}

fn parse_directive(inner: &str, line: usize) -> Result<Option<Segment<'static>>, ConditionalError> {
    let trimmed = inner.trim();
    if let Some(rest) = trimmed.strip_prefix('/') {
        let kind = match rest.trim() {
            "harness" => ConditionKind::Harness,
            "role" => ConditionKind::Role,
            "machine" => ConditionKind::Machine,
            _ => return Ok(None),
        };
        return Ok(Some(Segment::Close { kind }));
    }

    let Some((head, tail)) = trimmed.split_once(':') else {
        return Ok(None);
    };
    let kind = match head.trim() {
        "harness" => ConditionKind::Harness,
        "role" => ConditionKind::Role,
        "machine" => ConditionKind::Machine,
        _ => return Ok(None),
    };

    let values: Vec<String> = tail
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect();
    if values.is_empty() {
        return Err(ConditionalError::EmptyValues { kind, line });
    }

    Ok(Some(Segment::Open { kind, values }))
}

/// Converts legacy `<!-- claude-only -->` and `<!-- orchestrator -->` comment blocks
/// to `<!-- harness: claude -->` and `<!-- role: orchestrator -->` (plus their closing tags).
///
/// Content inside fenced code blocks or inline code spans is left untouched.
pub fn convert_legacy_conditionals(markdown: &str) -> String {
    let normalized = markdown.replace("\r\n", "\n");
    let mut fence = FenceTracker::default();
    let mut out = String::with_capacity(normalized.len());

    for line_with_nl in normalized.split_inclusive('\n') {
        let (line, has_nl) = match line_with_nl.strip_suffix('\n') {
            Some(stripped) => (stripped, true),
            None => (line_with_nl, false),
        };
        if fence.step(line) {
            out.push_str(line);
        } else {
            out.push_str(&convert_legacy_line(line));
        }
        if has_nl {
            out.push('\n');
        }
    }

    out
}

fn convert_legacy_line(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut cursor = 0usize;

    while cursor < line.len() {
        let rem = &line[cursor..];
        if rem.starts_with('`') {
            let tick_len = rem.bytes().take_while(|&b| b == b'`').count();
            if let Some(close_pos) = find_closing_backticks(line, cursor + tick_len, tick_len) {
                out.push_str(&line[cursor..close_pos]);
                cursor = close_pos;
                continue;
            }
            out.push_str(&rem[..tick_len]);
            cursor += tick_len;
            continue;
        }

        if rem.starts_with("<!--")
            && let Some(close_rel) = rem[4..].find("-->")
        {
            let comment_end = cursor + 4 + close_rel + 3;
            let inner = rem[4..4 + close_rel].trim();
            let replacement = match inner {
                "claude-only" => Some("<!-- harness: claude -->"),
                "/claude-only" => Some("<!-- /harness -->"),
                "orchestrator" => Some("<!-- role: orchestrator -->"),
                "/orchestrator" => Some("<!-- /role -->"),
                _ => None,
            };
            if let Some(rep) = replacement {
                out.push_str(rep);
            } else {
                out.push_str(&line[cursor..comment_end]);
            }
            cursor = comment_end;
            continue;
        }

        let Some(ch) = rem.chars().next() else {
            break;
        };
        out.push(ch);
        cursor += ch.len_utf8();
    }

    out
}
