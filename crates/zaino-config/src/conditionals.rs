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
    /// Active Harness identifier, if any.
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

/// Errors produced when merging an edited native Markdown body back into a Store body.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum MergeConditionalError {
    /// The existing Store body has malformed or unbalanced conditional blocks.
    #[error(transparent)]
    Conditional(#[from] ConditionalError),
    /// The edited native body contains Zaino conditional directives.
    #[error("edited native file contains conditional directives")]
    NativeContainsDirectives,
    /// The native edit spans or obscures a conditional block boundary.
    #[error("edit cannot be mapped safely around conditional blocks")]
    Unmappable,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StoreLineKind {
    MatchedContent,
    Directive,
    ClosingDirective,
    UnmatchedContent,
    MixedDirective,
}

#[derive(Debug)]
struct StoreLine {
    raw: String,
    kind: StoreLineKind,
    /// Number of conditional frames open after this line, matched or not.
    depth: usize,
}

#[derive(Debug)]
struct RenderedLine {
    text: String,
    store_idx: usize,
    is_mixed: bool,
}

/// Evaluates `<!-- harness: ... -->`, `<!-- role: ... -->`, and `<!-- machine: ... -->` blocks.
///
/// Unmatched blocks and all directive tags are stripped. Regular HTML comments and fenced code
/// blocks are preserved verbatim.
pub fn evaluate_conditionals(
    body: &str,
    ctx: &ConditionContext<'_>,
) -> Result<String, ConditionalError> {
    let (_, out_lines) = evaluate_lines(body, ctx)?;

    if out_lines.iter().all(|line| line.text.is_empty()) {
        return Ok(String::new());
    }

    let mut rendered = out_lines
        .into_iter()
        .map(|line| line.text)
        .collect::<Vec<_>>()
        .join("\n");
    rendered.push('\n');
    Ok(rendered)
}

/// Merges an edited native Markdown body back into the existing Store body, preserving
/// conditional blocks (`<!-- harness: ... -->`, `<!-- role: ... -->`, `<!-- machine: ... -->`).
pub fn merge_conditional_body(
    store_body: &str,
    edited_native_body: &str,
    ctx: &ConditionContext<'_>,
) -> Result<String, MergeConditionalError> {
    if has_conditional_directives(edited_native_body) {
        return Err(MergeConditionalError::NativeContainsDirectives);
    }

    let (store_lines, rendered_lines) = evaluate_lines(store_body, ctx)?;
    let base: Vec<&str> = rendered_lines
        .iter()
        .map(|line| line.text.as_str())
        .collect();
    let normalized_edit = edited_native_body.replace("\r\n", "\n");
    let edit_content = normalized_edit
        .strip_suffix('\n')
        .unwrap_or(&normalized_edit);
    let edited: Vec<&str> = if edit_content.is_empty() && normalized_edit.is_empty() {
        Vec::new()
    } else {
        edit_content.split('\n').collect()
    };

    let hunks = diff_hunks(&base, &edited);
    let mut merged: Vec<String> = Vec::with_capacity(store_lines.len());
    let mut s_cursor = 0usize;

    for hunk in hunks {
        if hunk.base_start < hunk.base_end {
            let s_first = rendered_lines[hunk.base_start].store_idx;
            let s_last = rendered_lines[hunk.base_end - 1].store_idx;
            if rendered_lines[hunk.base_start..hunk.base_end]
                .iter()
                .any(|line| line.is_mixed)
                || store_lines[s_first..=s_last]
                    .iter()
                    .any(|line| line.kind != StoreLineKind::MatchedContent)
            {
                return Err(MergeConditionalError::Unmappable);
            }
            for line in &store_lines[s_cursor..s_first] {
                merged.push(line.raw.clone());
            }
            for &line in &edited[hunk.edit_start..hunk.edit_end] {
                merged.push(line.to_owned());
            }
            s_cursor = s_last + 1;
        } else if rendered_lines.is_empty() {
            if store_lines
                .iter()
                .any(|line| line.kind != StoreLineKind::MatchedContent)
            {
                return Err(MergeConditionalError::Unmappable);
            }
            for &line in &edited[hunk.edit_start..hunk.edit_end] {
                merged.push(line.to_owned());
            }
        } else if hunk.base_start == rendered_lines.len() {
            // Appending at the end of the rendered native view maps after the last visible
            // Store line. Skip the hidden tail of a block that is still open there so the new
            // text stays outside it, and stop before a following hidden top-level block.
            let insert_after = insertion_after_block(&rendered_lines, &store_lines);
            for line in &store_lines[s_cursor..insert_after] {
                merged.push(line.raw.clone());
            }
            s_cursor = insert_after;
            for &line in &edited[hunk.edit_start..hunk.edit_end] {
                merged.push(line.to_owned());
            }
        } else if hunk.base_start == 0 {
            let s_next = rendered_lines[0].store_idx;
            if store_lines[0..s_next]
                .iter()
                .any(|line| line.kind == StoreLineKind::UnmatchedContent)
            {
                return Err(MergeConditionalError::Unmappable);
            }
            for &line in &edited[hunk.edit_start..hunk.edit_end] {
                merged.push(line.to_owned());
            }
        } else {
            let s_prev = rendered_lines[hunk.base_start - 1].store_idx;
            let s_next = rendered_lines[hunk.base_start].store_idx;
            if store_lines[s_prev + 1..s_next]
                .iter()
                .any(|line| line.kind == StoreLineKind::UnmatchedContent)
            {
                return Err(MergeConditionalError::Unmappable);
            }
            // Insert after the closing directives of the preceding matched block so new text
            // does not become conditional.
            let mut insert_after = s_prev + 1;
            while insert_after < s_next
                && store_lines[insert_after].kind == StoreLineKind::ClosingDirective
            {
                insert_after += 1;
            }
            for line in &store_lines[s_cursor..insert_after] {
                merged.push(line.raw.clone());
            }
            for &line in &edited[hunk.edit_start..hunk.edit_end] {
                merged.push(line.to_owned());
            }
            s_cursor = insert_after;
        }
    }

    for line in &store_lines[s_cursor..] {
        merged.push(line.raw.clone());
    }

    let out = if merged.is_empty() {
        String::new()
    } else {
        let mut joined = merged.join("\n");
        joined.push('\n');
        joined
    };

    if evaluate_conditionals(&out, ctx)? != canonical_body(edited_native_body) {
        return Err(MergeConditionalError::Unmappable);
    }

    Ok(out)
}

/// Normalizes `body` to the exact shape [`evaluate_conditionals`] returns for the same body when
/// it contains no conditional directives.
fn canonical_body(body: &str) -> String {
    let normalized = body.replace("\r\n", "\n");
    let lines = body_lines(&normalized);
    if lines.iter().all(|line| line.is_empty()) {
        return String::new();
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

mod diff;
use diff::diff_hunks;

fn evaluate_lines(
    body: &str,
    ctx: &ConditionContext<'_>,
) -> Result<(Vec<StoreLine>, Vec<RenderedLine>), ConditionalError> {
    let normalized = body.replace("\r\n", "\n");

    let mut fence = FenceTracker::default();
    let mut stack: Vec<OpenFrame> = Vec::new();
    let mut store_lines: Vec<StoreLine> = Vec::new();
    let mut out_lines: Vec<RenderedLine> = Vec::new();
    let mut last_was_blank = false;
    let mut saw_removed_boundary = false;

    for (idx, raw_line) in body_lines(&normalized).into_iter().enumerate() {
        let lineno = idx + 1;

        let stack_matches = stack.iter().all(|frame| frame.matched);

        if fence.step(raw_line) {
            if stack_matches {
                store_lines.push(StoreLine {
                    raw: raw_line.to_owned(),
                    kind: StoreLineKind::MatchedContent,
                    depth: stack.len(),
                });
                out_lines.push(RenderedLine {
                    text: raw_line.to_owned(),
                    store_idx: idx,
                    is_mixed: false,
                });
                last_was_blank = false;
                saw_removed_boundary = false;
            } else {
                store_lines.push(StoreLine {
                    raw: raw_line.to_owned(),
                    kind: StoreLineKind::UnmatchedContent,
                    depth: stack.len(),
                });
                saw_removed_boundary = true;
            }
            continue;
        }

        let segments = tokenize_line(raw_line, lineno)?;
        let has_directives = contains_directives(&segments);

        if !has_directives {
            if stack_matches {
                store_lines.push(StoreLine {
                    raw: raw_line.to_owned(),
                    kind: StoreLineKind::MatchedContent,
                    depth: stack.len(),
                });
                (last_was_blank, saw_removed_boundary) = render_plain_line(
                    &mut out_lines,
                    idx,
                    raw_line,
                    last_was_blank,
                    saw_removed_boundary,
                );
            } else {
                store_lines.push(StoreLine {
                    raw: raw_line.to_owned(),
                    kind: StoreLineKind::UnmatchedContent,
                    depth: stack.len(),
                });
                saw_removed_boundary = true;
            }
            continue;
        }

        let mut buf = String::new();
        let mut saw_non_ws_text = false;
        let mut dropped_non_empty_text = false;
        let mut saw_open = false;
        let mut saw_close = false;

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
                    saw_open = true;
                    let matched = matches_ctx(kind, &values, ctx);
                    stack.push(OpenFrame {
                        kind,
                        line: lineno,
                        matched,
                    });
                }
                Segment::Close { kind } => {
                    saw_close = true;
                    match stack.pop() {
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
                    }
                }
            }
        }

        if !saw_non_ws_text || buf.trim().is_empty() {
            let kind = if dropped_non_empty_text {
                StoreLineKind::UnmatchedContent
            } else if saw_close && !saw_open {
                StoreLineKind::ClosingDirective
            } else {
                StoreLineKind::Directive
            };
            store_lines.push(StoreLine {
                raw: raw_line.to_owned(),
                kind,
                depth: stack.len(),
            });
            saw_removed_boundary = true;
            continue;
        }

        store_lines.push(StoreLine {
            raw: raw_line.to_owned(),
            kind: StoreLineKind::MixedDirective,
            depth: stack.len(),
        });
        let text = if dropped_non_empty_text {
            buf.trim_end_matches([' ', '\t']).to_owned()
        } else {
            buf
        };
        out_lines.push(RenderedLine {
            text,
            store_idx: idx,
            is_mixed: true,
        });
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
        while out_lines.last().is_some_and(|line| line.text.is_empty()) {
            out_lines.pop();
        }
    }

    Ok((store_lines, out_lines))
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
/// mid-line directives, compact `<!--harness:example-->` forms, and fenced code blocks behave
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

/// Converts legacy Harness and Role comments to current routing directives.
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

fn render_plain_line(
    out_lines: &mut Vec<RenderedLine>,
    idx: usize,
    raw_line: &str,
    mut last_was_blank: bool,
    mut saw_removed_boundary: bool,
) -> (bool, bool) {
    if raw_line.trim().is_empty() {
        if !((out_lines.is_empty() || last_was_blank) && saw_removed_boundary) {
            out_lines.push(RenderedLine {
                text: String::new(),
                store_idx: idx,
                is_mixed: false,
            });
            last_was_blank = true;
        }
    } else {
        out_lines.push(RenderedLine {
            text: raw_line.to_owned(),
            store_idx: idx,
            is_mixed: false,
        });
        last_was_blank = false;
        saw_removed_boundary = false;
    }
    (last_was_blank, saw_removed_boundary)
}

fn insertion_after_block(rendered_lines: &[RenderedLine], store_lines: &[StoreLine]) -> usize {
    let mut insert_after = rendered_lines
        .last()
        .map_or(0, |line| line.store_idx.saturating_add(1));
    let open_depth = rendered_lines
        .last()
        .map_or(0, |line| store_lines[line.store_idx].depth);
    if open_depth > 0 {
        while insert_after < store_lines.len() {
            let depth = store_lines[insert_after].depth;
            insert_after += 1;
            if depth == 0 {
                break;
            }
        }
    }
    insert_after
}

fn body_lines(normalized: &str) -> Vec<&str> {
    let content = normalized.strip_suffix('\n').unwrap_or(normalized);
    if content.is_empty() && normalized.is_empty() {
        Vec::new()
    } else {
        content.split('\n').collect()
    }
}

fn contains_directives(segments: &[Segment<'_>]) -> bool {
    segments
        .iter()
        .any(|seg| matches!(seg, Segment::Open { .. } | Segment::Close { .. }))
}
