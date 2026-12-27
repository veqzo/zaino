//! Pure grouping and formatting logic for Session timeline work lines (`DESIGN.md` §4.4).

use zaino_protocol::permission_text;

use super::timeline::{Tool, ToolStatus};
use crate::ui::selection::Part;

/// Maximum visual lines a user message may show before folding.
pub(super) const USER_FOLD_THRESHOLD_LINES: usize = 20;
/// Number of visual lines kept visible when a user message is folded.
pub(super) const USER_FOLD_PREVIEW_LINES: usize = 10;
/// Approximate characters per line in the 82%-of-620px user bubble (13px Figtree, 30px padding).
pub(super) const USER_WRAP_CHARS: usize = 64;

/// Maximum height of an opened output or diff box in design pixels.
pub(super) const WORK_BOX_MAX_HEIGHT: f32 = 280.0;

const SHORT_REASON_CHARS: usize = 48;
const SHORT_SUMMARY_CHARS: usize = 60;

/// Kind of work performed by a tool call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WorkKind {
    Command,
    Edit,
    Read,
    Search,
    Subagent,
    Other,
}

impl WorkKind {
    /// Bucket used to merge consecutive work lines of the same kind.
    /// Unknown tools return `None` so each keeps its own line and title.
    pub(super) fn group_bucket(self) -> Option<GroupBucket> {
        match self {
            Self::Command => Some(GroupBucket::Command),
            Self::Edit => Some(GroupBucket::Edit),
            Self::Read | Self::Search => Some(GroupBucket::ReadSearch),
            Self::Subagent => Some(GroupBucket::Subagent),
            Self::Other => None,
        }
    }
}

/// Grouping bucket for consecutive work lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GroupBucket {
    Command,
    Edit,
    ReadSearch,
    Subagent,
}

/// Classifies a tool call from ACP metadata and payload shape.
pub(super) fn classify_tool(
    raw_kind: Option<&str>,
    sub_agent: bool,
    has_diffs: bool,
    has_command: bool,
) -> WorkKind {
    if sub_agent {
        return WorkKind::Subagent;
    }
    if let Some(kind) = raw_kind {
        match kind.trim().to_ascii_lowercase().as_str() {
            "subagent" => return WorkKind::Subagent,
            "execute" | "command" | "shell" | "bash" => return WorkKind::Command,
            "edit" | "write" | "delete" | "move" => return WorkKind::Edit,
            "read" => return WorkKind::Read,
            "search" | "grep" | "glob" | "find" => return WorkKind::Search,
            _ => {}
        }
    }
    if has_diffs {
        WorkKind::Edit
    } else if has_command {
        WorkKind::Command
    } else {
        WorkKind::Other
    }
}

/// Minimal event record consumed by [`group_items`].
#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum WorkEvent {
    User {
        seq: u64,
        text: String,
    },
    ChildResult {
        seq: u64,
        text: String,
    },
    Agent {
        seq: u64,
        text: String,
    },
    Plan {
        seq: u64,
    },
    PermissionRequested {
        seq: u64,
        request_id: String,
    },
    PermissionResolved {
        seq: u64,
        request_id: String,
        allowed: bool,
    },
    ToolCall {
        seq: u64,
        id: String,
        kind: WorkKind,
        title: String,
        status: ToolStatus,
        output: Vec<String>,
        added: usize,
        removed: usize,
        duration_ms: Option<u64>,
    },
}

/// Snapshot of a tool call inside a grouped row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WorkToolSummary {
    pub(super) id: String,
    pub(super) kind: WorkKind,
    pub(super) title: String,
    pub(super) status: ToolStatus,
    pub(super) output: Vec<String>,
    pub(super) added: usize,
    pub(super) removed: usize,
    pub(super) duration_ms: Option<u64>,
    pub(super) diff_paths: Vec<gpui::SharedString>,
}

impl Tool {
    pub(super) fn summary(&self) -> WorkToolSummary {
        WorkToolSummary {
            id: self.id.clone(),
            kind: self.kind,
            title: self.command_text().unwrap_or(&self.title).to_owned(),
            status: self.status.clone(),
            output: self.output.iter().map(ToString::to_string).collect(),
            added: self.diffs.iter().map(|d| d.added).sum(),
            removed: self.diffs.iter().map(|d| d.removed).sum(),
            duration_ms: self.duration,
            diff_paths: self.diffs.iter().map(|d| d.path.clone()).collect(),
        }
    }

    fn command_text(&self) -> Option<&str> {
        if self.kind != WorkKind::Command {
            return None;
        }
        let raw = self
            .command
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&self.title);
        (!raw.trim().is_empty() && !is_raw_json(raw)).then_some(raw)
    }

    pub(super) fn title_part(&self, expanded: bool) -> Part {
        let marker = if !self.has_expandable_body() {
            ""
        } else if expanded {
            "▾ "
        } else {
            "▸ "
        };
        let label = summarize_work_group(&[self.summary()]);
        Part {
            text: format!("{marker}{}", label.text).into(),
            skip: marker.len(),
        }
    }

    pub(super) fn body_blocks(&self) -> impl Iterator<Item = Vec<Part>> {
        let lines = |text: &str| {
            text.lines()
                .map(|line| Part::new(line.to_owned()))
                .collect::<Vec<_>>()
        };
        let command = self.command_text().map(|raw| lines(&permission_text(raw)));
        let output = self
            .output
            .iter()
            .flat_map(|text| lines(text))
            .collect::<Vec<_>>();
        command
            .into_iter()
            .chain((!output.is_empty()).then_some(output))
    }

    pub(super) fn has_expandable_body(&self) -> bool {
        !self.diffs.is_empty()
            || self.output.iter().any(|text| !text.is_empty())
            || self
                .command_text()
                .is_some_and(|raw| command_summary(raw).1)
    }

    pub(super) fn parts(&self, expanded: bool) -> Vec<Part> {
        let mut parts = vec![self.title_part(expanded)];
        if expanded {
            parts.extend(self.body_blocks().flatten());
            for diff in &self.diffs {
                parts.extend(diff.parts());
            }
        }
        parts
    }
}

/// Summary text and tone for a work line (closed group or single item).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WorkLineLabel {
    pub(super) text: String,
    pub(super) right: String,
    pub(super) danger: bool,
}

/// Output of the pure grouping function [`group_items`].
#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum GroupedItem {
    User {
        seq: u64,
        text: String,
    },
    ChildResult {
        seq: u64,
        text: String,
    },
    Agent {
        seq: u64,
        text: String,
    },
    Plan {
        seq: u64,
    },
    PendingPermission {
        seq: u64,
        request_id: String,
    },
    AnsweredPermission {
        seq: u64,
        request_id: String,
        allowed: bool,
    },
    WorkGroup {
        /// Stable ID derived from the first tool call ID in the group.
        key: String,
        seq: u64,
        bucket: Option<GroupBucket>,
        tool_ids: Vec<String>,
    },
}

/// Returns whether a tool in `next` merges into the preceding `prev` bucket.
pub(super) fn should_merge_buckets(prev: Option<GroupBucket>, next: Option<GroupBucket>) -> bool {
    matches!((prev, next), (Some(a), Some(b)) if a == b)
}

/// Pure function mapping ordered timeline events to grouped display items.
///
/// History replays and live one-by-one ingestion produce the exact same output,
/// including when a history load ends in the middle of a tool call.
#[cfg(test)]
pub(super) fn group_items(events: &[WorkEvent]) -> Vec<GroupedItem> {
    let mut items: Vec<GroupedItem> = Vec::new();
    let mut tool_group_pos: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    let mut perm_pos: std::collections::HashMap<String, usize> = std::collections::HashMap::new();

    for event in events {
        match event {
            WorkEvent::User { seq, text } => items.push(GroupedItem::User {
                seq: *seq,
                text: text.clone(),
            }),
            WorkEvent::ChildResult { seq, text } => items.push(GroupedItem::ChildResult {
                seq: *seq,
                text: text.clone(),
            }),
            WorkEvent::Agent { seq, text } => {
                if let Some(GroupedItem::Agent { text: prev, .. }) = items.last_mut() {
                    prev.push_str(text);
                } else {
                    items.push(GroupedItem::Agent {
                        seq: *seq,
                        text: text.clone(),
                    });
                }
            }
            WorkEvent::Plan { seq } => {
                if let Some(plan) = items
                    .iter_mut()
                    .find(|item| matches!(item, GroupedItem::Plan { .. }))
                {
                    *plan = GroupedItem::Plan { seq: *seq };
                } else {
                    items.push(GroupedItem::Plan { seq: *seq });
                }
            }
            WorkEvent::PermissionRequested { seq, request_id } => {
                let index = items.len();
                perm_pos.insert(request_id.clone(), index);
                items.push(GroupedItem::PendingPermission {
                    seq: *seq,
                    request_id: request_id.clone(),
                });
            }
            WorkEvent::PermissionResolved {
                seq,
                request_id,
                allowed,
            } => {
                if let Some(&index) = perm_pos.get(request_id) {
                    items[index] = GroupedItem::AnsweredPermission {
                        seq: *seq,
                        request_id: request_id.clone(),
                        allowed: *allowed,
                    };
                }
            }
            WorkEvent::ToolCall { seq, id, kind, .. } => {
                if tool_group_pos.contains_key(id) {
                    continue;
                }
                let bucket = kind.group_bucket();
                let merged = if let Some(GroupedItem::WorkGroup {
                    bucket: last_bucket,
                    tool_ids,
                    ..
                }) = items.last_mut()
                    && should_merge_buckets(*last_bucket, bucket)
                {
                    tool_ids.push(id.clone());
                    true
                } else {
                    false
                };
                let index = if merged {
                    items.len() - 1
                } else {
                    let key = format!("group:{id}");
                    let index = items.len();
                    items.push(GroupedItem::WorkGroup {
                        key,
                        seq: *seq,
                        bucket,
                        tool_ids: vec![id.clone()],
                    });
                    index
                };
                tool_group_pos.insert(id.clone(), index);
            }
        }
    }

    items
}

/// Formats the summary line and right-side status for a group of one or more tools.
pub(super) fn summarize_work_group(tools: &[WorkToolSummary]) -> WorkLineLabel {
    let Some(first) = tools.first() else {
        return WorkLineLabel {
            text: "Work".to_owned(),
            right: String::new(),
            danger: false,
        };
    };

    if tools.len() == 1 {
        return summarize_single_tool(first);
    }

    let failed = tools.iter().filter(|t| t.status.is_failed()).count();
    let cancelled = tools.iter().filter(|t| t.status.is_cancelled()).count();
    let running = tools
        .iter()
        .filter(|t| matches!(t.status, ToolStatus::Pending | ToolStatus::InProgress))
        .count();
    let done = tools
        .iter()
        .filter(|t| matches!(t.status, ToolStatus::Completed))
        .count();

    let count = tools.len();
    let all_subagents = tools.iter().all(|t| t.kind == WorkKind::Subagent);
    let all_commands = tools.iter().all(|t| t.kind == WorkKind::Command);
    let all_edits = tools.iter().all(|t| t.kind == WorkKind::Edit);
    let all_reads = tools.iter().all(|t| t.kind == WorkKind::Read);
    let all_searches = tools.iter().all(|t| t.kind == WorkKind::Search);

    let text = if all_subagents {
        format!("{count} sub-agents")
    } else if all_commands {
        format!("Ran {count} commands")
    } else if all_edits {
        let paths = tools
            .iter()
            .flat_map(|tool| &tool.diff_paths)
            .collect::<std::collections::HashSet<_>>();
        let files = paths.len()
            + tools
                .iter()
                .filter(|tool| tool.diff_paths.is_empty())
                .count();
        if files == 1 {
            "Edited 1 file".to_owned()
        } else {
            format!("Edited {files} files")
        }
    } else if all_reads {
        format!("Read {count} files")
    } else if all_searches {
        format!("Searched {count} times")
    } else if tools
        .iter()
        .all(|t| matches!(t.kind, WorkKind::Read | WorkKind::Search))
    {
        format!("Read and searched {count} items")
    } else {
        format!("{count} actions")
    };

    let (right, danger) = if failed > 0 {
        (format!("{failed} failed"), true)
    } else if all_subagents {
        let mut parts = Vec::new();
        if running > 0 {
            parts.push(format!("{running} running"));
        }
        if done > 0 {
            parts.push(format!("{done} done"));
        }
        if cancelled > 0 {
            parts.push(format!("{cancelled} cancelled"));
        }
        (parts.join(" · "), false)
    } else if cancelled > 0 && running == 0 {
        (format!("{cancelled} cancelled"), false)
    } else if running > 0 {
        (format!("{running} running"), false)
    } else {
        let total_ms: u64 = tools.iter().filter_map(|t| t.duration_ms).sum();
        let has_duration = tools.iter().any(|t| t.duration_ms.is_some());
        let total_added: usize = tools.iter().map(|t| t.added).sum();
        let total_removed: usize = tools.iter().map(|t| t.removed).sum();
        if all_edits && (total_added > 0 || total_removed > 0) {
            (format!("+{total_added} −{total_removed}"), false)
        } else if has_duration {
            (format_duration(total_ms), false)
        } else {
            (String::new(), false)
        }
    };

    WorkLineLabel {
        text,
        right,
        danger,
    }
}

/// Formats the summary line and right-side status for one tool call.
pub(super) fn summarize_single_tool(tool: &WorkToolSummary) -> WorkLineLabel {
    let title = safe_inline(&tool.title, "Tool call");
    let text = match tool.kind {
        WorkKind::Subagent => truncate_chars(
            &safe_inline(&tool.title, "1 sub-agent"),
            SHORT_SUMMARY_CHARS,
        ),
        WorkKind::Command => command_summary(&tool.title).0,
        WorkKind::Edit => {
            let target = tool
                .diff_paths
                .first()
                .map(AsRef::as_ref)
                .map(basename)
                .filter(|name| !name.is_empty())
                .map_or_else(
                    || {
                        title
                            .strip_prefix("Edited ")
                            .or_else(|| title.strip_prefix("Edit "))
                            .unwrap_or(&title)
                            .to_owned()
                    },
                    |name| safe_inline(name, "file"),
                );
            truncate_chars(&format!("Edited {target}"), SHORT_SUMMARY_CHARS)
        }
        WorkKind::Read => {
            if title.starts_with("Read ") {
                truncate_chars(&title, SHORT_SUMMARY_CHARS)
            } else {
                truncate_chars(&format!("Read {title}"), SHORT_SUMMARY_CHARS)
            }
        }
        WorkKind::Search => {
            if title.starts_with("Searched ") {
                truncate_chars(&title, SHORT_SUMMARY_CHARS)
            } else if let Some(rest) = title.strip_prefix("Search ") {
                truncate_chars(&format!("Searched {rest}"), SHORT_SUMMARY_CHARS)
            } else {
                truncate_chars(&format!("Searched {title}"), SHORT_SUMMARY_CHARS)
            }
        }
        WorkKind::Other => truncate_chars(&title, SHORT_SUMMARY_CHARS),
    };

    let (right, danger) = if tool.status.is_failed() {
        let reason = short_failure_reason(&tool.output);
        (reason, true)
    } else if tool.status.is_cancelled() {
        ("cancelled".to_owned(), false)
    } else if matches!(tool.status, ToolStatus::InProgress) {
        ("running".to_owned(), false)
    } else if matches!(tool.status, ToolStatus::Pending) {
        ("queued".to_owned(), false)
    } else if tool.kind == WorkKind::Subagent && tool.status == ToolStatus::Completed {
        ("done".to_owned(), false)
    } else if tool.kind == WorkKind::Edit && (tool.added > 0 || tool.removed > 0) {
        (format!("+{} −{}", tool.added, tool.removed), false)
    } else if let Some(ms) = tool.duration_ms {
        (format_duration(ms), false)
    } else {
        (String::new(), false)
    };

    WorkLineLabel {
        text,
        right,
        danger,
    }
}

/// Formats a compact human duration (`42ms`, `3s`, `1m 12s`).
pub(super) fn format_duration(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{}s", ms / 1_000)
    } else {
        let mins = ms / 60_000;
        let secs = (ms % 60_000) / 1_000;
        if secs == 0 {
            format!("{mins}m")
        } else {
            format!("{mins}m {secs}s")
        }
    }
}

/// Returns the filename component of a path using both `/` and `\`.
pub(super) fn basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// Returns true when the text looks like a JSON object or array payload.
pub(super) fn is_raw_json(text: &str) -> bool {
    let trimmed = text.trim();
    (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'))
}

fn command_summary(raw: &str) -> (String, bool) {
    let title = safe_inline(raw, "Tool call");
    let command = title
        .strip_prefix("Run ")
        .or_else(|| title.strip_prefix("Ran "))
        .unwrap_or(&title);
    let label = format!("Ran {command}");
    let cut = raw.lines().nth(1).is_some() || label.chars().count() > SHORT_SUMMARY_CHARS;
    if cut {
        let start = label
            .chars()
            .take(SHORT_SUMMARY_CHARS - 2)
            .collect::<String>();
        (format!("{} …", start.trim_end()), true)
    } else {
        (label, false)
    }
}

fn safe_inline(raw: &str, fallback: &str) -> String {
    let escaped = permission_text(raw);
    let first_line = escaped.lines().next().unwrap_or("").trim();
    if first_line.is_empty() || is_raw_json(&escaped) || is_raw_json(first_line) {
        fallback.to_owned()
    } else {
        first_line.to_owned()
    }
}

fn short_failure_reason(output: &[String]) -> String {
    for chunk in output.iter().rev() {
        let trimmed = chunk.trim();
        if trimmed.is_empty() || is_raw_json(trimmed) {
            continue;
        }
        if let Some(line) = trimmed.lines().map(str::trim).rfind(|line| {
            !line.is_empty() && !is_raw_json(line) && !matches!(*line, "{" | "}" | "[" | "]")
        }) {
            return truncate_chars(&permission_text(line), SHORT_REASON_CHARS);
        }
    }
    "failed".to_owned()
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// A line in an inline opened diff preview box.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DiffPreviewLine {
    pub(super) kind: DiffLineKind,
    pub(super) text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DiffLineKind {
    Context,
    Removed,
    Added,
}

/// Builds a compact unified line list from `before` and `after` texts.
/// Every line goes through [`diff_line_text`], which reveals hidden characters.
pub(super) fn build_diff_preview(before: &str, after: &str) -> Vec<DiffPreviewLine> {
    let old_lines: Vec<&str> = before.lines().collect();
    let new_lines: Vec<&str> = after.lines().collect();
    let mut prefix = 0;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix + prefix < old_lines.len()
        && suffix + prefix < new_lines.len()
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let mut out = Vec::with_capacity(old_lines.len().max(new_lines.len()));
    for line in &old_lines[..prefix] {
        out.push(DiffPreviewLine {
            kind: DiffLineKind::Context,
            text: diff_line_text(line),
        });
    }
    for line in &old_lines[prefix..old_lines.len() - suffix] {
        out.push(DiffPreviewLine {
            kind: DiffLineKind::Removed,
            text: diff_line_text(line),
        });
    }
    for line in &new_lines[prefix..new_lines.len() - suffix] {
        out.push(DiffPreviewLine {
            kind: DiffLineKind::Added,
            text: diff_line_text(line),
        });
    }
    for line in &old_lines[old_lines.len() - suffix..] {
        out.push(DiffPreviewLine {
            kind: DiffLineKind::Context,
            text: diff_line_text(line),
        });
    }
    out
}

/// Escapes a diff line, but keeps normal code indentation readable.
///
/// A wider indentation stays marked, because padding can hide text.
fn diff_line_text(line: &str) -> String {
    const TAB: &str = "    ";
    const MAX_INDENT_COLUMNS: usize = 64;
    let code = line.trim_start_matches([' ', '\t']);
    let indent = line[..line.len() - code.len()].replace('\t', TAB);
    if indent.len() > MAX_INDENT_COLUMNS {
        return permission_text(line);
    }
    indent + &permission_text(code)
}

/// Wraps `text` into visual lines using `max_chars` as the soft wrap width.
/// If the message exceeds [`USER_FOLD_THRESHOLD_LINES`], returns the first
/// [`USER_FOLD_PREVIEW_LINES`] visual lines joined with `\n`.
pub(super) fn fold_user_message(text: &str, max_chars: usize) -> Option<String> {
    let lines = wrap_visual_lines(text, max_chars.max(1));
    if lines.len() <= USER_FOLD_THRESHOLD_LINES {
        return None;
    }
    Some(lines[..USER_FOLD_PREVIEW_LINES].join("\n"))
}

/// Splits `text` into wrapped visual lines without dropping explicit breaks.
pub(super) fn wrap_visual_lines(text: &str, max_chars: usize) -> Vec<String> {
    let mut out = Vec::new();
    for raw_line in text.split('\n') {
        let raw_line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if raw_line.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut current = String::new();
        let mut current_len = 0;
        for ch in raw_line.chars() {
            if current_len >= max_chars {
                out.push(std::mem::take(&mut current));
                current_len = 0;
            }
            current.push(ch);
            current_len += 1;
        }
        if !current.is_empty() {
            out.push(current);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_lines_keep_code_indentation_and_reveal_hidden_text() {
        assert_eq!(diff_line_text("            call();"), "            call();");
        assert_eq!(diff_line_text("\t\tcall();"), "        call();");
        assert_eq!(
            diff_line_text("    a\u{200b}b          c"),
            r"    a\u{200b}b\x20{10}c"
        );
        let padded = format!("{}rm", " ".repeat(65));
        assert_eq!(diff_line_text(&padded), r"\x20{65}rm");
    }

    fn tool_event(seq: u64, id: &str, kind: WorkKind, title: &str) -> WorkEvent {
        WorkEvent::ToolCall {
            seq,
            id: id.to_owned(),
            kind,
            title: title.to_owned(),
            status: ToolStatus::Completed,
            output: Vec::new(),
            added: 0,
            removed: 0,
            duration_ms: Some(1_000),
        }
    }

    #[test]
    fn consecutive_commands_edits_reads_and_subagents_group_separately() {
        let events = vec![
            tool_event(1, "c1", WorkKind::Command, "ls"),
            tool_event(2, "c2", WorkKind::Command, "pwd"),
            tool_event(3, "e1", WorkKind::Edit, "a.rs"),
            tool_event(4, "r1", WorkKind::Read, "lib.rs"),
            tool_event(5, "s1", WorkKind::Search, "rg foo"),
            tool_event(6, "sub1", WorkKind::Subagent, "Explore"),
            tool_event(7, "sub2", WorkKind::Subagent, "Review"),
        ];
        let grouped = group_items(&events);
        assert_eq!(grouped.len(), 4);
        let assert_group = |item: &GroupedItem, expected_key: &str, expected_ids: &[&str]| {
            if let GroupedItem::WorkGroup { key, tool_ids, .. } = item {
                assert_eq!(key, expected_key);
                assert_eq!(tool_ids, expected_ids);
            } else {
                unreachable!("expected work group {expected_key}, got {item:?}");
            }
        };
        assert_group(&grouped[0], "group:c1", &["c1", "c2"]);
        assert_group(&grouped[1], "group:e1", &["e1"]);
        assert_group(&grouped[2], "group:r1", &["r1", "s1"]);
        assert_group(&grouped[3], "group:sub1", &["sub1", "sub2"]);
    }

    #[test]
    fn message_and_permission_break_a_group() {
        let events = vec![
            tool_event(1, "c1", WorkKind::Command, "ls"),
            WorkEvent::Agent {
                seq: 2,
                text: "Checking...".to_owned(),
            },
            tool_event(3, "c2", WorkKind::Command, "cargo test"),
            WorkEvent::PermissionRequested {
                seq: 4,
                request_id: "p1".to_owned(),
            },
            WorkEvent::PermissionResolved {
                seq: 5,
                request_id: "p1".to_owned(),
                allowed: true,
            },
            tool_event(6, "c3", WorkKind::Command, "git status"),
            WorkEvent::ChildResult {
                seq: 7,
                text: "Sub-agent done".to_owned(),
            },
            WorkEvent::Plan { seq: 8 },
            tool_event(9, "c4", WorkKind::Command, "ls"),
        ];
        let grouped = group_items(&events);
        assert_eq!(grouped.len(), 8);
        assert!(matches!(grouped[0], GroupedItem::WorkGroup { .. }));
        assert!(matches!(grouped[1], GroupedItem::Agent { .. }));
        assert!(matches!(grouped[2], GroupedItem::WorkGroup { .. }));
        assert!(matches!(grouped[3], GroupedItem::AnsweredPermission { .. }));
        assert!(matches!(grouped[4], GroupedItem::WorkGroup { .. }));
        assert!(matches!(grouped[5], GroupedItem::ChildResult { .. }));
        assert!(matches!(grouped[6], GroupedItem::Plan { .. }));
        assert!(matches!(grouped[7], GroupedItem::WorkGroup { .. }));
    }

    #[test]
    fn history_and_live_events_produce_identical_rows_mid_tool_call() {
        let full = vec![
            WorkEvent::User {
                seq: 1,
                text: "Fix it".to_owned(),
            },
            WorkEvent::ToolCall {
                seq: 2,
                id: "c1".to_owned(),
                kind: WorkKind::Command,
                title: "cargo test".to_owned(),
                status: ToolStatus::InProgress,
                output: Vec::new(),
                added: 0,
                removed: 0,
                duration_ms: None,
            },
            // History ends here while c1 is still in progress.
            WorkEvent::ToolCall {
                seq: 3,
                id: "c1".to_owned(),
                kind: WorkKind::Command,
                title: "cargo test".to_owned(),
                status: ToolStatus::Completed,
                output: vec!["ok".to_owned()],
                added: 0,
                removed: 0,
                duration_ms: Some(2_000),
            },
            tool_event(4, "c2", WorkKind::Command, "cargo clippy"),
        ];

        let as_history = group_items(&full);
        let mut incremental = Vec::new();
        let mut live_result = Vec::new();
        for ev in full {
            incremental.push(ev);
            live_result = group_items(&incremental);
        }
        assert_eq!(as_history, live_result);
        assert_eq!(as_history.len(), 2);
        assert_eq!(
            as_history[1],
            GroupedItem::WorkGroup {
                key: "group:c1".to_owned(),
                seq: 2,
                bucket: Some(GroupBucket::Command),
                tool_ids: vec!["c1".to_owned(), "c2".to_owned()],
            }
        );
    }

    #[test]
    fn summaries_use_singular_plural_never_json_and_distinguish_failed_from_cancelled() {
        let cmd_fail = WorkToolSummary {
            id: "c1".to_owned(),
            kind: WorkKind::Command,
            title: "cargo test -p zaino-ui".to_owned(),
            status: ToolStatus::Failed,
            output: vec!["exit 1".to_owned()],
            added: 0,
            removed: 0,
            duration_ms: Some(1_000),
            diff_paths: vec![],
        };
        let label = summarize_work_group(std::slice::from_ref(&cmd_fail));
        assert_eq!(label.text, "Ran cargo test -p zaino-ui");
        assert_eq!(label.right, "exit 1");
        assert!(label.danger);

        let cmd_ok = WorkToolSummary {
            id: "c2".to_owned(),
            kind: WorkKind::Command,
            title: "ls".to_owned(),
            status: ToolStatus::Completed,
            output: Vec::new(),
            added: 0,
            removed: 0,
            duration_ms: Some(2_000),
            diff_paths: vec![],
        };
        let group_fail = summarize_work_group(&[cmd_ok, cmd_fail]);
        assert_eq!(group_fail.text, "Ran 2 commands");
        assert_eq!(group_fail.right, "1 failed");
        assert!(group_fail.danger);

        let cancelled = WorkToolSummary {
            id: "c3".to_owned(),
            kind: WorkKind::Command,
            title: "sleep 10".to_owned(),
            status: ToolStatus::Other("cancelled".into()),
            output: Vec::new(),
            added: 0,
            removed: 0,
            duration_ms: None,
            diff_paths: vec![],
        };
        let cancel_label = summarize_work_group(&[cancelled]);
        assert_eq!(cancel_label.right, "cancelled");
        assert!(!cancel_label.danger);

        let unknown_json = WorkToolSummary {
            id: "u1".to_owned(),
            kind: WorkKind::Other,
            title: "{\"secret\":\"raw\"}".to_owned(),
            status: ToolStatus::Completed,
            output: Vec::new(),
            added: 0,
            removed: 0,
            duration_ms: None,
            diff_paths: vec![],
        };
        let json_label = summarize_work_group(&[unknown_json]);
        assert!(!json_label.text.contains('{'));
        assert_eq!(json_label.text, "Tool call");

        let unknown_named = WorkToolSummary {
            id: "u2".to_owned(),
            kind: WorkKind::Other,
            title: "Custom lookup".to_owned(),
            status: ToolStatus::Completed,
            output: Vec::new(),
            added: 0,
            removed: 0,
            duration_ms: None,
            diff_paths: vec![],
        };
        assert_eq!(summarize_work_group(&[unknown_named]).text, "Custom lookup");

        let edit = WorkToolSummary {
            id: "e1".to_owned(),
            kind: WorkKind::Edit,
            title: "Edit file".to_owned(),
            status: ToolStatus::Completed,
            output: Vec::new(),
            added: 14,
            removed: 5,
            duration_ms: None,
            diff_paths: vec!["crates/zaino-ui/src/tab_bar.rs".into()],
        };
        let edit_label = summarize_work_group(&[edit]);
        assert_eq!(edit_label.text, "Edited tab_bar.rs");
        assert_eq!(edit_label.right, "+14 −5");
        assert!(!edit_label.danger);

        let sub1 = WorkToolSummary {
            id: "s1".to_owned(),
            kind: WorkKind::Subagent,
            title: "Check callers".to_owned(),
            status: ToolStatus::InProgress,
            output: Vec::new(),
            added: 0,
            removed: 0,
            duration_ms: None,
            diff_paths: vec![],
        };
        let sub2 = WorkToolSummary {
            id: "s2".to_owned(),
            kind: WorkKind::Subagent,
            title: "Run review".to_owned(),
            status: ToolStatus::Completed,
            output: Vec::new(),
            added: 0,
            removed: 0,
            duration_ms: None,
            diff_paths: vec![],
        };
        let sub_label = summarize_work_group(&[sub1, sub2]);
        assert_eq!(sub_label.text, "2 sub-agents");
        assert_eq!(sub_label.right, "1 running · 1 done");
        assert!(!sub_label.danger);
    }

    #[test]
    fn windows_line_endings_do_not_change_wrapping() {
        assert_eq!(
            super::wrap_visual_lines("abcd\r\n\r\nef", 4),
            ["abcd", "", "ef"]
        );
    }

    #[test]
    fn user_message_folds_after_twenty_explicit_or_wrapped_lines() {
        let short = (1..=20)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(fold_user_message(&short, USER_WRAP_CHARS).is_none());

        let long_explicit = (1..=21)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let folded = fold_user_message(&long_explicit, USER_WRAP_CHARS).unwrap();
        assert_eq!(folded.lines().count(), USER_FOLD_PREVIEW_LINES);
        assert!(folded.starts_with("line 1\n"));
        assert!(folded.ends_with("line 10"));

        let no_breaks = "a".repeat(USER_WRAP_CHARS * 21);
        let folded_wrapped = fold_user_message(&no_breaks, USER_WRAP_CHARS).unwrap();
        assert_eq!(folded_wrapped.lines().count(), USER_FOLD_PREVIEW_LINES);
    }

    #[test]
    fn diff_preview_escapes_hidden_characters() {
        let preview = build_diff_preview("old \u{202e}line\nkeep", "new \u{200b}line\nkeep");
        assert_eq!(preview.len(), 3);
        assert_eq!(preview[0].kind, DiffLineKind::Removed);
        assert_eq!(preview[0].text, "old \\u{202e}line");
        assert_eq!(preview[1].kind, DiffLineKind::Added);
        assert_eq!(preview[1].text, "new \\u{200b}line");
        assert_eq!(preview[2].kind, DiffLineKind::Context);
        assert_eq!(preview[2].text, "keep");
    }
}
