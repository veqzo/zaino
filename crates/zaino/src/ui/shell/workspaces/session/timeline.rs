use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;

use gpui::{FollowMode, ListAlignment, ListState, ScrollHandle, SharedString, px};
use serde_json::Value;
use zaino_protocol::{
    PermissionDecision, PermissionOptionDto, SessionEventEnvelope, SessionEventKind,
    SessionStateKind, permission_text,
};

use super::motion::{CollapseState, RiseState};
use super::tool_parsing::{clean_tool_output, is_test_command};
use super::work_lines::{
    GroupBucket, WorkKind, WorkToolSummary, classify_tool, should_merge_buckets,
    summarize_work_group,
};
use crate::ui::selection::Part;

pub(in crate::ui::shell) struct PreparedEvent {
    pub(super) session_id: String,
    pub(super) seq: u64,
    timestamp_ms: u64,
    live: bool,
    kind: PreparedKind,
}

/// Visible moment that starts the one-shot Pixel Wave (`DESIGN.md` §5.4 A).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WaveMoment {
    /// The visible Session started its first turn.
    SessionStarted,
    /// A test command in the visible Session completed successfully.
    TestPassed,
}

enum PreparedKind {
    Wire(SessionEventKind),
    Update(Update),
}

impl PreparedEvent {
    // Normalize ACP's open-ended update payload before it reaches GPUI.
    pub(super) fn from_wire(envelope: SessionEventEnvelope) -> Self {
        Self::prepare(envelope, true)
    }

    // Replayed history must not retrigger one-shot overlays.
    pub(super) fn replayed(envelope: SessionEventEnvelope) -> Self {
        Self::prepare(envelope, false)
    }

    fn prepare(envelope: SessionEventEnvelope, live: bool) -> Self {
        let kind = match envelope.event {
            SessionEventKind::AgentUpdate { update } => {
                PreparedKind::Update(Update::parse(&update))
            }
            event => PreparedKind::Wire(event),
        };
        Self {
            session_id: envelope.session_id,
            seq: envelope.seq,
            timestamp_ms: envelope.timestamp_ms,
            live,
            kind,
        }
    }

    pub(super) fn wire(&self) -> Option<&SessionEventKind> {
        match &self.kind {
            PreparedKind::Wire(event) => Some(event),
            PreparedKind::Update(_) => None,
        }
    }
}

#[derive(Clone, Copy)]
pub(in crate::ui::shell::workspaces) struct ContextUsage {
    pub(in crate::ui::shell::workspaces) used: u64,
    pub(in crate::ui::shell::workspaces) size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct HarnessCommand {
    pub(super) name: String,
    pub(super) description: Option<String>,
}

enum Update {
    Usage(ContextUsage),
    Thought,
    Tool(ToolUpdate),
    Commands(Vec<HarnessCommand>),
    Ignored,
}

struct ToolUpdate {
    id: String,
    title: Option<SharedString>,
    status: Option<ToolStatus>,
    kind: Option<WorkKind>,
    sub_agent: bool,
    command: Option<String>,
    output: Option<Vec<SharedString>>,
    diffs: Option<Vec<Diff>>,
}

pub(in crate::ui::shell) struct Timeline {
    pub(super) seq: u64,
    pub(super) waiting: BTreeMap<u64, PreparedEvent>,
    pub(super) background: bool,
    // Identifies the current timeline instance so late parse results drop after reload or archive.
    pub(super) generation: std::sync::Arc<()>,
    // Identifies the current replay even if a tab closes and reopens between batches.
    pub(super) replay: Option<std::sync::Arc<()>>,
    pub(in crate::ui::shell::workspaces) subscribed: bool,
    pub(in crate::ui::shell::workspaces) usage: Option<ContextUsage>,
    pub(in crate::ui::shell::workspaces) config: Option<zaino_protocol::SessionEffectiveConfig>,
    pub(in crate::ui::shell::workspaces) config_revision: u64,
    pub(super) commands: Vec<HarnessCommand>,
    pub(super) list: ListState,
    pub(super) rows: Vec<Row>,
    pub(super) next_row: u64,
    pub(super) next_agent_msg: u64,
    pub(super) active_agent_msg: Option<u64>,
    pub(super) dirty_agent_msgs: Vec<u64>,
    pub(super) agent_messages: HashMap<u64, AgentMessageState>,
    permissions: BTreeMap<String, u64>,
    permission_tools: HashMap<String, Vec<u64>>,
    tools: HashMap<String, u64>,
    /// Stable IDs of opened work groups (`group:<id>`), tools (`tool:<id>`), and permissions (`perm:<id>`).
    pub(super) opened_work: HashSet<String>,
    /// Sequence IDs of long user messages currently expanded via "Show more".
    pub(super) expanded_user: HashSet<u64>,
    pub(super) thinking: bool,
    session_start: SessionStart,
    #[cfg(test)]
    pub(super) row_visits: Cell<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SessionStart {
    Pending,
    Started,
}

impl Default for Timeline {
    fn default() -> Self {
        let list = ListState::new(0, ListAlignment::Top, px(180.0)); // fixed-px: virtual list prefetch distance
        list.set_follow_mode(FollowMode::Tail);
        Self {
            seq: 0,
            waiting: BTreeMap::new(),
            background: false,
            generation: std::sync::Arc::new(()),
            replay: None,
            subscribed: false,
            usage: None,
            config: None,
            config_revision: 0,
            commands: Vec::new(),
            list,
            rows: Vec::new(),
            next_row: 0,
            next_agent_msg: 0,
            active_agent_msg: None,
            dirty_agent_msgs: Vec::new(),
            agent_messages: HashMap::new(),
            permissions: BTreeMap::new(),
            permission_tools: HashMap::new(),
            tools: HashMap::new(),
            opened_work: HashSet::new(),
            expanded_user: HashSet::new(),
            thinking: false,
            session_start: SessionStart::Pending,
            #[cfg(test)]
            row_visits: Cell::new(0),
        }
    }
}

pub(super) struct Row {
    /// Grows with the row order and never changes, so a selection stays on its text.
    pub(super) id: u64,
    pub(super) seq: u64,
    pub(super) content: Content,
    pub(super) fresh: Cell<bool>,
    pub(super) rise: RefCell<RiseState>,
}

pub(super) enum Content {
    User(SharedString),
    QueuedFailure(SharedString),
    ChildResult(SharedString),
    AgentBlock(AgentBlockRow),
    View(super::rich_view::ViewRow),
    AgentImage(super::agent_images::AgentImageRow),
    Permission(Permission),
    WorkGroup(WorkGroupRow),
}

pub(super) struct AgentBlockRow {
    pub(super) msg_id: u64,
    pub(super) block: std::sync::Arc<crate::model::agent_config::markdown::MarkdownBlock>,
    pub(super) block_index: usize,
    pub(super) is_first: bool,
    pub(super) prev_is_list: bool,
}

pub(super) struct AgentMessageState {
    pub(super) msg_seq: u64,
    /// Full raw Markdown accumulated so far ("Copy message").
    pub(super) raw: String,
    pub(super) finished: bool,
    /// Byte offset inside `raw` already committed into `finished_blocks`.
    pub(super) committed_bytes: usize,
    pub(super) finished_blocks:
        Vec<std::sync::Arc<crate::model::agent_config::markdown::MarkdownBlock>>,
    pub(super) open_blocks:
        Vec<std::sync::Arc<crate::model::agent_config::markdown::MarkdownBlock>>,
    /// Whether the first row of this message animates in when created.
    pub(super) fresh: bool,
    pub(super) revision: u64,
    pub(super) parsed_revision: u64,
    pub(super) in_flight_revision: Option<u64>,
    #[cfg(test)]
    pub(super) parse_jobs: usize,
    #[cfg(test)]
    pub(super) parsed_bytes: usize,
}

pub(super) struct AgentParseJob {
    pub(super) generation: std::sync::Arc<()>,
    pub(super) msg_id: u64,
    pub(super) request: crate::model::agent_config::markdown_streaming::MarkdownParseRequest,
}

impl Content {
    /// The selectable texts, in the order and form that the row shows.
    pub(super) fn parts(&self, opened_work: &HashSet<String>) -> Vec<Part> {
        match self {
            Self::User(text) | Self::QueuedFailure(text) | Self::ChildResult(text) => {
                vec![Part::new(text.clone())]
            }
            Self::AgentBlock(block_row) => super::agent_markdown::block_parts(&block_row.block),
            Self::View(_) => Vec::new(),
            Self::AgentImage(image) => vec![Part::new(image.label())],
            Self::Permission(permission) => permission.parts(),
            Self::WorkGroup(group) => group.parts(opened_work),
        }
    }
}

pub(super) struct Permission {
    pub(super) request_id: String,
    pub(super) title: SharedString,
    pub(super) policy_files: Vec<SharedString>,
    pub(super) options: Vec<PermissionOptionDto>,
    pub(super) status: PermissionStatus,
    pub(super) progress: Option<SharedString>,
    pub(super) result: Option<SharedString>,
    pub(super) result_kind: ResultKind,
    pub(super) result_expanded: bool,
    pub(super) command_scroll: ScrollHandle,
    pub(super) command_read: Cell<bool>,
    pub(super) command_overflows: Cell<bool>,
}

impl Permission {
    pub(super) fn has_expandable_body(&self) -> bool {
        (matches!(
            self.status,
            PermissionStatus::Answered(PermissionDecision::Allow)
        ) && self.result.is_some())
            || super::permission_card::permission_command_is_cut(&self.title)
    }

    pub(super) fn expanded_command_lines(&self) -> Vec<String> {
        super::permission_card::permission_command_is_cut(&self.title)
            .then(|| permission_text(&self.title))
            .map_or_default(|s| s.lines().map(str::to_owned).collect())
    }

    /// The selectable texts, in the order and form that the row shows.
    pub(super) fn parts(&self) -> Vec<Part> {
        if matches!(self.status, PermissionStatus::Pending) {
            return vec![Part::new(self.title.clone())];
        }
        let label = super::permission_card::permission_work_line(self);
        let marker = match (self.has_expandable_body(), self.result_expanded) {
            (false, _) => "",
            (true, false) => "▸ ",
            (true, true) => "▾ ",
        };
        let mut parts = vec![Part {
            text: format!("{marker}{}", label.text).into(),
            skip: marker.len(),
        }];
        if self.result_expanded {
            parts.extend(self.expanded_command_lines().into_iter().map(Part::new));
            let allowed = matches!(
                self.status,
                PermissionStatus::Answered(PermissionDecision::Allow)
            );
            parts.extend(
                self.result
                    .as_deref()
                    .filter(|_| allowed)
                    .into_iter()
                    .flat_map(str::lines)
                    .map(|l| Part::new(l.to_owned())),
            );
        }
        parts
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ResultKind {
    Success,
    Failed,
    Cancelled,
}

/// One or more consecutive tool calls of the same kind rendered as uniform work lines.
pub(super) struct WorkGroupRow {
    /// Stable ID derived from the first tool call ID (`group:<id>`).
    pub(super) key: String,
    pub(super) bucket: Option<GroupBucket>,
    pub(super) tools: Vec<Tool>,
    pub(super) expand_anim: RefCell<CollapseState>,
}

impl WorkGroupRow {
    pub(super) fn is_open(&self, opened_work: &HashSet<String>) -> bool {
        opened_work.contains(&self.key)
    }

    pub(super) fn summaries(&self) -> Vec<WorkToolSummary> {
        self.tools.iter().map(Tool::summary).collect()
    }

    pub(super) fn title_part(&self, opened: bool) -> Part {
        let marker = if opened { "▾ " } else { "▸ " };
        let label = summarize_work_group(&self.summaries());
        Part {
            text: format!("{marker}{}", label.text).into(),
            skip: marker.len(),
        }
    }

    fn parts(&self, opened_work: &HashSet<String>) -> Vec<Part> {
        let group_open = self.is_open(opened_work);
        if self.tools.len() == 1 {
            return self.tools[0].parts(group_open);
        }
        let mut parts = vec![self.title_part(group_open)];
        if group_open {
            for tool in &self.tools {
                let item_open = opened_work.contains(&format!("tool:{}", tool.id));
                parts.extend(tool.parts(item_open));
            }
        }
        parts
    }
}

#[derive(Clone, Copy)]
pub(super) enum PermissionStatus {
    Pending,
    Answered(PermissionDecision),
    Expired,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ToolStatus {
    Pending,
    InProgress,
    Completed,
    Failed,
    Other(SharedString),
}

impl Default for ToolStatus {
    fn default() -> Self {
        Self::Other(SharedString::default())
    }
}

impl ToolStatus {
    fn parse(raw: &str) -> Self {
        match raw.replace('_', " ").as_str() {
            "pending" => Self::Pending,
            "in progress" => Self::InProgress,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            other => Self::Other(other.into()),
        }
    }

    fn is_terminal(&self) -> bool {
        matches!(self, Self::Completed | Self::Failed) || self.is_cancelled()
    }

    pub(super) fn is_failed(&self) -> bool {
        matches!(self, Self::Failed)
    }

    pub(super) fn is_cancelled(&self) -> bool {
        matches!(self, Self::Other(label)
            if label.eq_ignore_ascii_case("cancelled") || label.eq_ignore_ascii_case("canceled"))
    }
}

impl fmt::Display for ToolStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pending => f.write_str("pending"),
            Self::InProgress => f.write_str("in progress"),
            Self::Completed => f.write_str("completed"),
            Self::Failed => f.write_str("failed"),
            Self::Other(label) => f.write_str(label),
        }
    }
}

pub(super) struct Tool {
    pub(super) id: String,
    pub(super) kind: WorkKind,
    pub(super) title: SharedString,
    pub(super) status: ToolStatus,
    pub(super) command: Option<String>,
    pub(super) output: Vec<SharedString>,
    pub(super) diffs: Vec<Diff>,
    pub(super) started: u64,
    pub(super) duration: Option<u64>,
    pub(super) output_anim: RefCell<CollapseState>,
    pub(super) scroll: ScrollHandle,
}

impl Default for Tool {
    fn default() -> Self {
        Self {
            id: String::new(),
            kind: WorkKind::Other,
            title: SharedString::default(),
            status: ToolStatus::default(),
            command: None,
            output: Vec::new(),
            diffs: Vec::new(),
            started: 0,
            duration: None,
            output_anim: RefCell::new(CollapseState::default()),
            scroll: ScrollHandle::new(),
        }
    }
}

pub(super) struct Diff {
    pub(super) path: SharedString,
    pub(super) preview: Vec<super::work_lines::DiffPreviewLine>,
    pub(super) removed: usize,
    pub(super) added: usize,
}

impl Timeline {
    // Only the island needs unanswered requests after the last tab closes.
    pub(super) fn release_history(&mut self) {
        let old = std::mem::replace(
            self,
            Self {
                background: true,
                ..Self::default()
            },
        );
        self.seq = old.seq;
        self.next_row = old.next_row;
        // A cancelled replay leaves the rest of its history unread.
        self.subscribed = old.subscribed && old.replay.is_none();
        self.waiting = old.waiting;
        for row in old.rows {
            if let Content::Permission(permission) = &row.content
                && matches!(permission.status, PermissionStatus::Pending)
            {
                self.permissions
                    .insert(permission.request_id.clone(), row.seq);
                self.rows.push(row);
            }
        }
        self.list.reset(self.rows.len());
    }

    pub(super) fn reopen(&mut self) {
        if self.background {
            // A contiguous prefix of pending requests is already complete.
            if self.seq == self.rows.len() as u64 && self.replay.is_none() {
                self.background = false;
                self.subscribed = false;
            } else {
                *self = Self::default();
            }
        }
    }

    pub(in crate::ui::shell::workspaces) fn view_row(
        &self,
        seq: u64,
    ) -> Option<&super::rich_view::ViewRow> {
        self.rows.iter().find_map(|row| match &row.content {
            Content::View(view) if row.seq == seq => Some(view),
            _ => None,
        })
    }
    pub(in crate::ui::shell::workspaces) fn is_replaying(&self) -> bool {
        self.replay.is_some()
    }
    /// The last applied sequence number and the counts of unanswered requests and rows.
    #[cfg(test)]
    pub(in crate::ui::shell) fn replay_state(&self) -> (u64, usize, usize) {
        let pending = self.pending_permissions().count();
        (self.seq, pending, self.rows.len())
    }

    #[cfg(test)]
    pub(in crate::ui::shell) fn permission_line(&self, seq: u64) -> Option<(String, String, bool)> {
        self.rows.iter().find(|row| row.seq == seq).and_then(|row| {
            let Content::Permission(permission) = &row.content else {
                return None;
            };
            let label = super::permission_card::permission_work_line(permission);
            Some((label.text, label.right, label.danger))
        })
    }

    #[cfg(test)]
    pub(in crate::ui::shell) fn scroll_to_top(&self) {
        self.list.scroll_to(gpui::ListOffset {
            item_ix: 0,
            offset_in_item: px(0.0),
        });
    }

    pub(super) fn row_index_by_seq(&self, seq: u64) -> Option<usize> {
        let index = self.rows.partition_point(|row| {
            #[cfg(test)]
            self.row_visits.set(self.row_visits.get() + 1);
            row.seq < seq
        });
        self.rows
            .get(index)
            .filter(|row| row.seq == seq)
            .map(|_| index)
    }

    pub(super) fn is_permission_pending(&self, request_id: &str) -> bool {
        self.permissions.contains_key(request_id)
    }

    pub(super) fn pending_permissions(&self) -> impl Iterator<Item = &Row> {
        let mut seqs: Vec<u64> = self.permissions.values().copied().collect();
        seqs.sort_unstable();
        seqs.into_iter()
            .filter_map(|seq| self.row_index_by_seq(seq))
            .map(|index| &self.rows[index])
    }

    pub(super) fn pending_permission_queue(&self) -> (usize, Option<(u64, u64, &Permission)>) {
        let count = self.permissions.len();
        let oldest = self
            .permissions
            .values()
            .copied()
            .min()
            .and_then(|seq| self.row_index_by_seq(seq))
            .and_then(|index| {
                let row = self.rows.get(index)?;
                match &row.content {
                    Content::Permission(permission)
                        if matches!(permission.status, PermissionStatus::Pending) =>
                    {
                        Some((row.id, row.seq, permission))
                    }
                    _ => None,
                }
            });
        (count, oldest)
    }

    pub(super) fn ingest(&mut self, envelope: PreparedEvent) -> Option<WaveMoment> {
        if envelope.seq <= self.seq {
            return None;
        }
        self.waiting.entry(envelope.seq).or_insert(envelope);
        let mut moment = None;
        while let Some(envelope) = self.waiting.remove(&(self.seq + 1)) {
            self.seq += 1;
            if let Some(next) = self.apply(envelope) {
                moment = Some(next);
            }
        }
        moment
    }

    // The usual case is a contiguous burst. Preserve the first sequence
    // number for the row and consume the rest with one list invalidation.
    // Gaps and replay overlap use the normal ordered ingestion path.
    pub(super) fn ingest_chunks(&mut self, events: &[PreparedEvent]) -> bool {
        if !self.waiting.is_empty()
            || !events.iter().zip(self.seq + 1..).all(|(event, seq)| {
                event.seq == seq
                    && matches!(
                        event.wire(),
                        Some(SessionEventKind::AgentMessageChunk { .. })
                    )
            })
        {
            return false;
        }
        let Some(first) = events.first() else {
            return true;
        };
        let mut text = String::new();
        for event in events {
            if let Some(SessionEventKind::AgentMessageChunk { text: part }) = event.wire() {
                text.push_str(part);
            }
        }
        self.thinking = false;
        self.seq = first.seq;
        self.append_message(&text, first.live);
        self.seq = events.last().map_or(first.seq, |event| event.seq);
        true
    }

    fn note_start(&mut self, live: bool) -> Option<WaveMoment> {
        if self.session_start == SessionStart::Started {
            return None;
        }
        self.session_start = SessionStart::Started;
        live.then_some(WaveMoment::SessionStarted)
    }

    fn apply(&mut self, envelope: PreparedEvent) -> Option<WaveMoment> {
        if self.background
            && !matches!(
                envelope.wire(),
                Some(
                    SessionEventKind::PermissionRequested { .. }
                        | SessionEventKind::PermissionResolved { .. }
                        | SessionEventKind::TurnCompleted { .. }
                        | SessionEventKind::StateChanged { .. }
                )
            )
        {
            return None;
        }
        let live = envelope.live;
        let event = match envelope.kind {
            PreparedKind::Wire(event) => event,
            PreparedKind::Update(update) => {
                return self.apply_update(update, envelope.timestamp_ms, live);
            }
        };
        match event {
            SessionEventKind::StateChanged { state, .. } => {
                let starts = matches!(state, SessionStateKind::Running);
                self.thinking = matches!(
                    state,
                    SessionStateKind::Running | SessionStateKind::WaitingForReply
                );
                if matches!(state, SessionStateKind::Error | SessionStateKind::Idle) {
                    self.expire_permissions();
                }
                if starts {
                    return self.note_start(live);
                }
            }
            SessionEventKind::QueuedPromptFailed { text, .. } => {
                self.push(Content::QueuedFailure(text.into()), live);
            }
            SessionEventKind::PromptSubmitted { text, .. } => {
                self.push(Content::User(text.into()), live);
                return self.note_start(live);
            }
            SessionEventKind::ChildResultSubmitted { text, .. } => {
                self.push(Content::ChildResult(text.into()), live);
            }
            SessionEventKind::AgentMessageChunk { text } => {
                self.thinking = false;
                self.append_message(&text, live);
            }
            SessionEventKind::AgentView { view } => {
                self.thinking = false;
                self.push(Content::View(super::rich_view::ViewRow::new(&view)), live);
            }
            SessionEventKind::AgentImageAttached {
                image_id,
                name,
                caption,
                media_type,
                width,
                height,
                ..
            } => {
                self.thinking = false;
                self.push(
                    Content::AgentImage(super::agent_images::AgentImageRow {
                        image_id,
                        name: name.into(),
                        caption: caption.map(Into::into),
                        media_type,
                        width,
                        height,
                    }),
                    live,
                );
            }
            SessionEventKind::PermissionRequested {
                request_id,
                tool_call_id,
                title,
                policy_files,
                options,
            } => {
                self.thinking = false;
                let row_seq = self.seq;
                self.permissions.insert(request_id.clone(), row_seq);
                if let Some(tool_call_id) = &tool_call_id {
                    self.permission_tools
                        .entry(tool_call_id.clone())
                        .or_default()
                        .push(row_seq);
                }
                self.push(
                    Content::Permission(Permission {
                        request_id,
                        title: permission_text(&title).into(),
                        policy_files: policy_files
                            .iter()
                            .map(|file| permission_text(file).into())
                            .collect(),
                        // Only the shown name changes. The answer uses the ID and the kind.
                        options: options
                            .into_iter()
                            .map(|option| PermissionOptionDto {
                                name: permission_text(&option.name),
                                ..option
                            })
                            .collect(),
                        status: PermissionStatus::Pending,
                        progress: None,
                        result: None,
                        result_kind: ResultKind::Success,
                        result_expanded: false,
                        command_scroll: ScrollHandle::new(),
                        command_read: Cell::new(false),
                        command_overflows: Cell::new(false),
                    }),
                    false,
                );
                if let Some(tool_call_id) = &tool_call_id {
                    self.sync_permission_from_tool(tool_call_id);
                }
            }
            SessionEventKind::PermissionResolved {
                request_id,
                decision,
            } => self.resolve(&request_id, decision),
            SessionEventKind::TurnCompleted { .. } => {
                self.thinking = false;
                self.expire_permissions();
            }
            SessionEventKind::ProgressChanged { .. }
            | SessionEventKind::AgentUpdate { .. }
            | SessionEventKind::ModelModeChanged { .. } => {}
        }
        None
    }

    fn push(&mut self, content: Content, fresh: bool) -> usize {
        self.finish_agent_stream();
        let index = self.rows.len();
        self.next_row += 1;
        self.rows.push(Row {
            id: self.next_row,
            seq: self.seq,
            content,
            fresh: Cell::new(fresh),
            rise: RefCell::new(RiseState::default()),
        });
        self.list.splice(index..index, 1);
        index
    }

    pub(super) fn resolve(&mut self, request_id: &str, decision: PermissionDecision) {
        if self.background {
            if let Some(seq) = self.permissions.remove(request_id)
                && let Some(index) = self.row_index_by_seq(seq)
            {
                // Preserve `row.seq` ordering for binary search in `row_index_by_seq`.
                self.rows.remove(index);
                self.list.reset(self.rows.len());
            }
            return;
        }
        if let Some(seq) = self.permissions.remove(request_id)
            && let Some(index) = self.row_index_by_seq(seq)
            && let Content::Permission(permission) = &mut self.rows[index].content
        {
            permission.status = PermissionStatus::Answered(decision);
            self.list.remeasure_items(index..index + 1);
        }
    }

    pub(super) fn expire_permissions(&mut self) -> bool {
        self.expire_permissions_through(u64::MAX)
    }

    /// Expires pending requests whose sequence is not newer than `state_seq`.
    pub(super) fn expire_permissions_through(&mut self, state_seq: u64) -> bool {
        if self.background {
            let old_rows = std::mem::take(&mut self.rows);
            self.permissions.clear();
            let mut changed = false;
            for row in old_rows {
                let expired = row.seq <= state_seq
                    && matches!(
                        &row.content,
                        Content::Permission(permission)
                            if matches!(permission.status, PermissionStatus::Pending)
                    );
                if expired {
                    changed = true;
                    continue;
                }
                let Content::Permission(permission) = &row.content else {
                    continue;
                };
                if matches!(permission.status, PermissionStatus::Pending) {
                    self.permissions
                        .insert(permission.request_id.clone(), row.seq);
                    self.rows.push(row);
                }
            }
            if changed {
                self.list.reset(self.rows.len());
            }
            return changed;
        }
        let permissions = std::mem::take(&mut self.permissions);
        let mut remaining = BTreeMap::new();
        let mut expired = Vec::new();
        for (request_id, seq) in permissions {
            let Some(index) = self.row_index_by_seq(seq) else {
                continue;
            };
            if seq > state_seq {
                remaining.insert(request_id, seq);
                continue;
            }
            if let Content::Permission(permission) = &mut self.rows[index].content
                && matches!(permission.status, PermissionStatus::Pending)
            {
                permission.status = PermissionStatus::Expired;
                expired.push(index);
            }
        }
        self.permissions = remaining;
        for index in &expired {
            self.list.remeasure_items(*index..*index + 1);
        }
        !expired.is_empty()
    }

    #[cfg(test)]
    pub(in crate::ui::shell) fn agent_parse_jobs(&self) -> usize {
        self.agent_messages.values().map(|msg| msg.parse_jobs).sum()
    }

    fn row_index_by_id(&self, row_id: u64) -> Option<usize> {
        self.rows.iter().position(|row| row.id == row_id)
    }

    pub(super) fn toggle(&mut self, row_id: u64) {
        let Some(index) = self.row_index_by_id(row_id) else {
            return;
        };
        match &mut self.rows[index].content {
            Content::WorkGroup(group) => {
                if !self.opened_work.remove(&group.key) {
                    self.opened_work.insert(group.key.clone());
                }
            }
            Content::Permission(permission) => {
                if permission.has_expandable_body() {
                    permission.result_expanded = !permission.result_expanded;
                }
            }
            _ => return,
        }
        self.list.remeasure_items(index..index + 1);
    }

    pub(super) fn toggle_work_key(&mut self, row_id: u64, key: String) {
        let Some(index) = self.row_index_by_id(row_id) else {
            return;
        };
        if !self.opened_work.remove(&key) {
            self.opened_work.insert(key);
        }
        self.list.remeasure_items(index..index + 1);
    }

    pub(super) fn toggle_user_expanded(&mut self, row_id: u64, seq: u64) {
        let Some(index) = self.row_index_by_id(row_id) else {
            return;
        };
        if !self.expanded_user.remove(&seq) {
            self.expanded_user.insert(seq);
        }
        self.list.remeasure_items(index..index + 1);
    }

    fn apply_update(&mut self, update: Update, timestamp: u64, live: bool) -> Option<WaveMoment> {
        match update {
            Update::Usage(usage) => self.usage = Some(usage),
            Update::Thought => self.thinking = true,
            Update::Commands(commands) => self.commands = commands,
            Update::Tool(update) => {
                self.thinking = false;
                return self.apply_tool(update, timestamp, live);
            }
            Update::Ignored => {}
        }
        None
    }

    fn apply_tool(&mut self, update: ToolUpdate, timestamp: u64, live: bool) -> Option<WaveMoment> {
        let id = update.id.clone();
        if let Some(&row_seq) = self.tools.get(&id)
            && let Some(index) = self.row_index_by_seq(row_seq)
        {
            let was_completed = match &self.rows[index].content {
                Content::WorkGroup(group) => group
                    .tools
                    .iter()
                    .find(|tool| tool.id == id)
                    .is_some_and(|tool| tool.status == ToolStatus::Completed),
                _ => false,
            };
            let tool = match &mut self.rows[index].content {
                Content::WorkGroup(group) => {
                    group.tools.iter_mut().find(|tool| tool.id == update.id)
                }
                _ => None,
            };
            if let Some(tool) = tool {
                tool.apply(update, timestamp);
                let passed = live
                    && !was_completed
                    && tool.status == ToolStatus::Completed
                    && tool.is_test_command();
                self.list.remeasure_items(index..index + 1);
                self.sync_permission_from_tool(&id);
                if passed {
                    return Some(WaveMoment::TestPassed);
                }
                return None;
            }
        } else {
            let mut tool = Tool {
                id: id.clone(),
                kind: update.kind.unwrap_or(WorkKind::Other),
                title: "Tool call".into(),
                started: timestamp,
                ..Tool::default()
            };
            tool.apply(update, timestamp);
            let passed = live && tool.status == ToolStatus::Completed && tool.is_test_command();
            let index = self.add_work_tool(tool);
            let row_seq = self.rows[index].seq;
            self.tools.insert(id.clone(), row_seq);
            self.sync_permission_from_tool(&id);
            if passed {
                return Some(WaveMoment::TestPassed);
            }
            return None;
        }
        self.sync_permission_from_tool(&id);
        None
    }

    fn sync_permission_from_tool(&mut self, tool_id: &str) {
        let Some(permission_seqs) = self.permission_tools.get(tool_id) else {
            return;
        };
        let Some(&tool_seq) = self.tools.get(tool_id) else {
            return;
        };
        let Some(tool_index) = self.row_index_by_seq(tool_seq) else {
            return;
        };
        let permission_seqs: Vec<u64> = permission_seqs.clone();
        let (progress, result) = match &self.rows[tool_index].content {
            Content::WorkGroup(group) => group
                .tools
                .iter()
                .find(|tool| tool.id == tool_id)
                .map_or((None, None), |tool| (tool.progress(), tool.result())),
            _ => return,
        };
        let mut changed = Vec::new();
        for permission_seq in permission_seqs {
            let Some(permission_index) = self.row_index_by_seq(permission_seq) else {
                continue;
            };
            let Some(Content::Permission(permission)) = self
                .rows
                .get_mut(permission_index)
                .map(|row| &mut row.content)
            else {
                continue;
            };
            let mut row_changed = false;
            if let Some(progress) = progress.as_ref()
                && permission.progress.as_ref() != Some(progress)
            {
                permission.progress = Some(progress.clone());
                row_changed = true;
            }
            if let Some((result, kind)) = result.as_ref()
                && (permission.result.as_ref() != Some(result) || permission.result_kind != *kind)
            {
                permission.result = Some(result.clone());
                permission.result_kind = *kind;
                row_changed = true;
            }
            if row_changed {
                changed.push(permission_index);
            }
        }
        for index in changed {
            self.list.remeasure_items(index..index + 1);
        }
    }

    fn add_work_tool(&mut self, tool: Tool) -> usize {
        let bucket = tool.kind.group_bucket();
        if let Some((index, last)) = self.rows.iter_mut().enumerate().next_back()
            && let Content::WorkGroup(group) = &mut last.content
            && should_merge_buckets(group.bucket, bucket)
        {
            group.tools.push(tool);
            self.list.remeasure_items(index..index + 1);
            return index;
        }
        let key = format!("group:{}", tool.id);
        self.push(
            Content::WorkGroup(WorkGroupRow {
                key,
                bucket,
                tools: vec![tool],
                expand_anim: RefCell::new(CollapseState::default()),
            }),
            false,
        )
    }
}

impl Tool {
    /// Secondary line shown for a tool call in tests.
    #[cfg(test)]
    pub(super) fn subtitle(&self) -> Option<SharedString> {
        if let Some(command) = self
            .command
            .as_deref()
            .map(str::trim)
            .filter(|command| !command.is_empty())
        {
            let mut lines = command.lines();
            let first = permission_text(lines.next().unwrap_or(command));
            let cut = if lines.next().is_some() { " …" } else { "" };
            return Some(format!("{first}{cut}").into());
        }
        if let Some(path) = self.diffs.first() {
            return Some(permission_text(&path.path).into());
        }
        None
    }

    fn progress(&self) -> Option<SharedString> {
        (self.status == ToolStatus::InProgress && self.title != "Tool call")
            .then(|| self.title.clone())
    }

    fn result(&self) -> Option<(SharedString, ResultKind)> {
        if !self.status.is_terminal() {
            return None;
        }
        let output = self
            .output
            .iter()
            .map(|text| text.trim_matches('\n'))
            .filter(|text| !text.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        let text: SharedString = if output.trim().is_empty() {
            permission_text(&self.status.to_string()).into()
        } else {
            permission_text(&output).into()
        };
        let kind = if self.status.is_failed() {
            ResultKind::Failed
        } else if self.status.is_cancelled() {
            ResultKind::Cancelled
        } else {
            ResultKind::Success
        };
        Some((text, kind))
    }

    fn apply(&mut self, update: ToolUpdate, timestamp: u64) {
        if let Some(title) = update.title {
            self.title = title;
        }
        if let Some(command) = update.command {
            self.command = Some(command);
        }
        if let Some(kind) = update.kind
            && (self.kind == WorkKind::Other || update.sub_agent || kind != WorkKind::Other)
        {
            self.kind = kind;
        }
        if let Some(status) = update.status {
            if status.is_terminal() {
                self.duration
                    .get_or_insert(timestamp.saturating_sub(self.started));
            }
            self.status = status;
        }
        if let Some(output) = update.output {
            self.output = output;
        }
        if let Some(diffs) = update.diffs {
            self.diffs = diffs;
        }
    }

    fn is_test_command(&self) -> bool {
        let text = self
            .command
            .as_deref()
            .filter(|command| !command.trim().is_empty())
            .unwrap_or(&self.title);
        is_test_command(text)
    }
}

impl Update {
    fn parse(update: &Value) -> Self {
        match field(update, "sessionUpdate") {
            Some("usage_update") => match (update["used"].as_u64(), update["size"].as_u64()) {
                (Some(used), Some(size)) => Self::Usage(ContextUsage { used, size }),
                _ => Self::Ignored,
            },
            Some("agent_thought_chunk") => Self::Thought,
            Some("tool_call" | "tool_call_update") => {
                ToolUpdate::parse(update).map_or(Self::Ignored, Self::Tool)
            }
            Some("available_commands_update") => Self::Commands(
                items(update, "availableCommands")
                    .filter_map(|entry| {
                        let name = field(entry, "name")?.trim().trim_start_matches('/');
                        if name.is_empty() {
                            return None;
                        }
                        Some(HarnessCommand {
                            name: name.to_owned(),
                            description: field(entry, "description")
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned),
                        })
                    })
                    .collect(),
            ),
            _ => Self::Ignored,
        }
    }
}

impl ToolUpdate {
    fn parse(update: &Value) -> Option<Self> {
        let id = field(update, "toolCallId")?.to_owned();
        let mut output = None;
        let mut diffs = None;
        // ACP updates replace any fields they supply and preserve omitted fields.
        if update.get("content").is_some_and(Value::is_array) {
            let mut text = Vec::new();
            let mut patches = Vec::new();
            for entry in items(update, "content") {
                match field(entry, "type") {
                    Some("content") => {
                        text.extend(
                            field(&entry["content"], "text")
                                .map(clean_tool_output)
                                .map(SharedString::from),
                        );
                    }
                    Some("diff") => patches.extend(Diff::from_update(entry)),
                    _ => {}
                }
            }
            output = Some(text);
            diffs = Some(patches);
        } else if let Some(raw) = field(update, "rawOutput") {
            output = Some(vec![clean_tool_output(raw).into()]);
        }
        let raw_kind = field(update, "kind");
        let sub_agent = raw_kind == Some("subagent") || update["_meta"]["subagent"] == true;
        let command = update
            .get("rawInput")
            .and_then(|raw| {
                raw.get("command")
                    .and_then(Value::as_str)
                    .or_else(|| raw.as_str())
            })
            .map(str::to_owned);
        let has_diffs = diffs.as_ref().is_some_and(|list| !list.is_empty());
        let kind = (raw_kind.is_some() || sub_agent || has_diffs || command.is_some())
            .then(|| classify_tool(raw_kind, sub_agent, has_diffs, command.is_some()));
        Some(Self {
            id,
            title: field(update, "title").map(|title| permission_text(title).into()),
            status: field(update, "status").map(ToolStatus::parse),
            kind,
            sub_agent,
            command,
            output,
            diffs,
        })
    }
}

impl Diff {
    pub(super) fn parts(&self) -> Vec<Part> {
        std::iter::once(Part::new(self.path.clone()))
            .chain(self.preview.iter().map(|line| Part::new(line.text.clone())))
            .collect()
    }

    fn from_update(entry: &Value) -> Option<Self> {
        use super::work_lines::{DiffLineKind, build_diff_preview};

        let before = field(entry, "oldText").unwrap_or_default();
        let after = field(entry, "newText").unwrap_or_default();
        let preview = build_diff_preview(before, after);
        Some(Self {
            path: permission_text(field(entry, "path")?).into(),
            removed: preview
                .iter()
                .filter(|row| row.kind == DiffLineKind::Removed)
                .count(),
            added: preview
                .iter()
                .filter(|row| row.kind == DiffLineKind::Added)
                .count(),
            preview,
        })
    }
}

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str()
}

fn items<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    value
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::{ResultKind, Tool, ToolStatus, clean_tool_output, is_test_command};

    #[test]
    fn chunk_boundaries_preserve_text_and_sequence() {
        let mut timeline = super::Timeline::default();
        let parts = ["α", "\r", "\n\n", "line\n", "🙂", "\n"];
        let events: Vec<_> = (1..)
            .zip(parts)
            .map(|(seq, text)| {
                super::PreparedEvent::from_wire(super::SessionEventEnvelope {
                    session_id: "s".into(),
                    seq,
                    timestamp_ms: 0,
                    event: super::SessionEventKind::AgentMessageChunk { text: text.into() },
                })
            })
            .collect();
        assert!(timeline.ingest_chunks(&events));
        assert_eq!(timeline.seq, 6);
        assert!(
            timeline
                .rows
                .iter()
                .all(|row| matches!(row.content, super::Content::AgentBlock(_)))
        );
        let msg_id = match &timeline.rows[0].content {
            super::Content::AgentBlock(block) => block.msg_id,
            _ => 0,
        };
        assert_eq!(
            timeline.agent_message_raw(msg_id),
            Some(parts.concat().as_str())
        );
    }

    #[test]
    fn agent_markdown_does_not_parse_synchronously_during_ingest_chunks() {
        let mut timeline = super::Timeline::default();
        let event = super::PreparedEvent::from_wire(super::SessionEventEnvelope {
            session_id: "s".into(),
            seq: 1,
            timestamp_ms: 0,
            event: super::SessionEventKind::AgentMessageChunk {
                text: "# Heading\n\nBody\n\n".into(),
            },
        });
        assert!(timeline.ingest_chunks(&[event]));
        let parsed_now = timeline
            .rows
            .iter()
            .filter_map(|row| match &row.content {
                super::Content::AgentBlock(block) => Some(block.block.plain_text()),
                _ => None,
            })
            .filter(|text| !text.is_empty())
            .count();
        assert_eq!(
            parsed_now, 0,
            "Markdown must not be parsed synchronously on the UI thread during ingest_chunks"
        );
    }

    #[test]
    fn agent_markdown_keeps_row_order_with_tool_row_between_two_messages() {
        use crate::model::agent_config::markdown_streaming::parse_tail_incremental;

        let mut timeline = super::Timeline::default();
        let ingest = |timeline: &mut super::Timeline, seq, event| {
            timeline.ingest(super::PreparedEvent::from_wire(
                super::SessionEventEnvelope {
                    session_id: "s".into(),
                    seq,
                    timestamp_ms: 0,
                    event,
                },
            ));
        };
        ingest(
            &mut timeline,
            1,
            super::SessionEventKind::AgentMessageChunk {
                text: "First\n\nSecond\n\n".into(),
            },
        );
        let jobs_before_tool = timeline.take_agent_parse_jobs();
        assert_eq!(jobs_before_tool.len(), 1);

        // Tool row arrives while message 1's parse is still in flight.
        ingest(
            &mut timeline,
            2,
            super::SessionEventKind::AgentUpdate {
                update: serde_json::json!({
                    "sessionUpdate": "tool_call",
                    "toolCallId": "t-mid",
                    "title": "Read file",
                    "status": "completed",
                }),
            },
        );
        ingest(
            &mut timeline,
            3,
            super::SessionEventKind::AgentMessageChunk {
                text: "Third\n\n".into(),
            },
        );
        let jobs_after_tool = timeline.take_agent_parse_jobs();
        assert_eq!(jobs_after_tool.len(), 1);

        // Complete both parses (message 1 grows from 1 placeholder row to 2 blocks).
        let job1 = &jobs_before_tool[0];
        let (changed, next_job) = timeline.apply_agent_parse_result(
            &job1.generation,
            job1.msg_id,
            parse_tail_incremental(job1.request.clone()),
        );
        assert!(changed);
        if let Some(finish_job) = next_job {
            timeline.apply_agent_parse_result(
                &finish_job.generation,
                finish_job.msg_id,
                parse_tail_incremental(finish_job.request),
            );
        }
        let job2 = &jobs_after_tool[0];
        timeline.apply_agent_parse_result(
            &job2.generation,
            job2.msg_id,
            parse_tail_incremental(job2.request.clone()),
        );

        let labels: Vec<String> = timeline
            .rows
            .iter()
            .map(|row| match &row.content {
                super::Content::AgentBlock(b) => format!("agent:{}", b.block.plain_text()),
                super::Content::WorkGroup(g) => format!("tool:{}", g.tools[0].id),
                _ => "other".into(),
            })
            .collect();
        assert_eq!(
            labels,
            vec!["agent:First", "agent:Second", "tool:t-mid", "agent:Third"]
        );
        assert_eq!(
            timeline
                .tools
                .get("t-mid")
                .and_then(|&seq| timeline.row_index_by_seq(seq)),
            Some(2)
        );
    }

    #[test]
    fn agent_markdown_drops_stale_parse_result_and_keeps_latest_text() {
        use crate::model::agent_config::markdown_streaming::parse_tail_incremental;

        let mut timeline = super::Timeline::default();
        timeline.ingest(super::PreparedEvent::from_wire(
            super::SessionEventEnvelope {
                session_id: "s".into(),
                seq: 1,
                timestamp_ms: 0,
                event: super::SessionEventKind::AgentMessageChunk {
                    text: "Current".into(),
                },
            },
        ));
        let job = timeline.take_agent_parse_jobs().pop().unwrap();
        let mut stale_result = parse_tail_incremental(job.request.clone());
        stale_result.revision = 999;
        let wrong_gen = std::sync::Arc::new(());
        let (applied, next) =
            timeline.apply_agent_parse_result(&wrong_gen, job.msg_id, stale_result.clone());
        assert!(!applied && next.is_none());
        let (applied, next) =
            timeline.apply_agent_parse_result(&job.generation, job.msg_id, stale_result);
        assert!(!applied && next.is_none());
        let (applied, next) = timeline.apply_agent_parse_result(
            &job.generation,
            999,
            parse_tail_incremental(job.request.clone()),
        );
        assert!(!applied && next.is_none());
        let (applied, next) = timeline.apply_agent_parse_result(
            &job.generation,
            job.msg_id,
            parse_tail_incremental(job.request),
        );
        assert!(applied);
        assert!(next.is_none());
    }

    #[test]
    fn agent_markdown_shows_last_chunk_when_message_finishes_while_parse_in_flight() {
        use crate::model::agent_config::markdown_streaming::parse_tail_incremental;

        let mut timeline = super::Timeline::default();
        timeline.ingest(super::PreparedEvent::from_wire(
            super::SessionEventEnvelope {
                session_id: "s".into(),
                seq: 1,
                timestamp_ms: 0,
                event: super::SessionEventKind::AgentMessageChunk {
                    text: "First ".into(),
                },
            },
        ));
        let first_job = timeline.take_agent_parse_jobs().pop().unwrap();
        // More chunks arrive AND a tool call finishes the message while first_job is in flight.
        timeline.ingest(super::PreparedEvent::from_wire(
            super::SessionEventEnvelope {
                session_id: "s".into(),
                seq: 2,
                timestamp_ms: 0,
                event: super::SessionEventKind::AgentMessageChunk {
                    text: "middle ".into(),
                },
            },
        ));
        timeline.ingest(super::PreparedEvent::from_wire(
            super::SessionEventEnvelope {
                session_id: "s".into(),
                seq: 3,
                timestamp_ms: 0,
                event: super::SessionEventKind::AgentMessageChunk {
                    text: "last".into(),
                },
            },
        ));
        timeline.ingest(super::PreparedEvent::from_wire(
            super::SessionEventEnvelope {
                session_id: "s".into(),
                seq: 4,
                timestamp_ms: 0,
                event: super::SessionEventKind::AgentUpdate {
                    update: serde_json::json!({
                        "sessionUpdate": "tool_call",
                        "toolCallId": "t-end",
                        "title": "Done",
                        "status": "completed",
                    }),
                },
            },
        ));
        // At most one parse in flight per message.
        assert!(timeline.take_agent_parse_jobs().is_empty());
        assert_eq!(
            timeline.agent_message_raw(first_job.msg_id),
            Some("First middle last")
        );

        let (changed, next_job) = timeline.apply_agent_parse_result(
            &first_job.generation,
            first_job.msg_id,
            parse_tail_incremental(first_job.request),
        );
        assert!(changed);
        let finish_job = next_job.expect("follow-up job must parse joined tail and finish");
        assert!(finish_job.request.finish);
        assert_eq!(finish_job.request.raw_tail, "First middle last");

        let (changed2, next2) = timeline.apply_agent_parse_result(
            &finish_job.generation,
            finish_job.msg_id,
            parse_tail_incremental(finish_job.request),
        );
        assert!(changed2);
        assert!(next2.is_none());
        let first_text = match &timeline.rows[0].content {
            super::Content::AgentBlock(b) => b.block.plain_text(),
            _ => String::new(),
        };
        assert_eq!(first_text, "First middle last");
        assert_eq!(
            timeline.agent_messages[&first_job.msg_id].parse_jobs, 2,
            "chunks joined into one follow-up parse"
        );
    }

    #[test]
    fn agent_markdown_replay_scales_linearly() {
        use crate::model::agent_config::markdown_streaming::parse_tail_incremental;

        fn replay_cost(message_count: usize) -> usize {
            let mut timeline = super::Timeline::default();
            let mut seq = 0u64;
            for i in 0..message_count {
                seq += 1;
                timeline.ingest(super::PreparedEvent::replayed(
                    super::SessionEventEnvelope {
                        session_id: "s".into(),
                        seq,
                        timestamp_ms: i as u64,
                        event: super::SessionEventKind::AgentMessageChunk {
                            text: format!("Para {i}a\n\nPara {i}b\n\n"),
                        },
                    },
                ));
                seq += 1;
                timeline.ingest(super::PreparedEvent::replayed(
                    super::SessionEventEnvelope {
                        session_id: "s".into(),
                        seq,
                        timestamp_ms: i as u64,
                        event: super::SessionEventKind::AgentUpdate {
                            update: serde_json::json!({
                                "sessionUpdate": "tool_call",
                                "toolCallId": format!("t-{i}"),
                                "title": format!("Read {i}"),
                                "status": "completed",
                            }),
                        },
                    },
                ));
            }
            let jobs = timeline.take_agent_parse_jobs();
            assert_eq!(jobs.len(), message_count);
            for job in jobs {
                let (changed, next_job) = timeline.apply_agent_parse_result(
                    &job.generation,
                    job.msg_id,
                    parse_tail_incremental(job.request),
                );
                assert!(changed);
                assert!(next_job.is_none());
            }
            assert_eq!(timeline.rows.len(), message_count * 3);
            timeline.row_visits.get()
        }

        let small_visits = replay_cost(64);
        let large_visits = replay_cost(256);
        assert!(
            large_visits <= small_visits * 8,
            "expected near-linear replay work: N=64 -> {small_visits} visits, 4N=256 -> {large_visits} visits"
        );
    }

    #[test]
    fn empty_finished_agent_message_removes_placeholder_row() {
        use crate::model::agent_config::markdown_streaming::parse_tail_incremental;

        for source in ["   \n\n  ", "[x]: https://example.com"] {
            let mut timeline = super::Timeline::default();
            let mut ingest = |seq, event| {
                timeline.ingest(super::PreparedEvent::from_wire(
                    super::SessionEventEnvelope {
                        session_id: "s".into(),
                        seq,
                        timestamp_ms: seq,
                        event,
                    },
                ));
            };
            ingest(
                1,
                super::SessionEventKind::AgentUpdate {
                    update: serde_json::json!({
                        "sessionUpdate": "tool_call",
                        "toolCallId": "t-before",
                        "title": "Before",
                        "status": "completed",
                    }),
                },
            );
            ingest(
                2,
                super::SessionEventKind::AgentMessageChunk {
                    text: source.into(),
                },
            );
            ingest(
                3,
                super::SessionEventKind::AgentUpdate {
                    update: serde_json::json!({
                        "sessionUpdate": "tool_call",
                        "toolCallId": "t-after",
                        "title": "After",
                        "status": "completed",
                    }),
                },
            );
            let job = timeline.take_agent_parse_jobs().pop().unwrap();
            let (changed, next_job) = timeline.apply_agent_parse_result(
                &job.generation,
                job.msg_id,
                parse_tail_incremental(job.request),
            );
            assert!(changed);
            assert!(next_job.is_none());

            let labels: Vec<String> = timeline
                .rows
                .iter()
                .map(|row| match &row.content {
                    super::Content::AgentBlock(b) => format!("agent:{}", b.block.plain_text()),
                    super::Content::WorkGroup(g) => format!("tool:{}", g.tools[0].id),
                    _ => "other".into(),
                })
                .collect();
            assert_eq!(
                labels,
                vec!["tool:t-before", "tool:t-after"],
                "source {source:?} must leave no placeholder row"
            );
            assert_eq!(
                timeline
                    .tools
                    .get("t-after")
                    .and_then(|&seq| timeline.row_index_by_seq(seq)),
                Some(1),
                "source {source:?} must keep following tool index accurate"
            );
        }
    }

    #[test]
    fn toggle_uses_stable_row_id_after_rows_inserted_above() {
        use crate::model::agent_config::markdown_streaming::parse_tail_incremental;

        let mut timeline = super::Timeline::default();
        let mut ingest = |seq, event| {
            timeline.ingest(super::PreparedEvent::from_wire(
                super::SessionEventEnvelope {
                    session_id: "s".into(),
                    seq,
                    timestamp_ms: seq,
                    event,
                },
            ));
        };
        ingest(
            1,
            super::SessionEventKind::AgentMessageChunk {
                text: "First\n\nSecond\n\nThird\n\n".into(),
            },
        );
        ingest(
            2,
            super::SessionEventKind::PermissionRequested {
                request_id: "req-1".into(),
                tool_call_id: Some("t-1".into()),
                title: "cargo test".into(),
                policy_files: Vec::new(),
                options: Vec::new(),
            },
        );
        ingest(
            3,
            super::SessionEventKind::AgentUpdate {
                update: serde_json::json!({
                    "sessionUpdate": "tool_call",
                    "toolCallId": "t-1",
                    "title": "Run tests",
                    "status": "completed",
                    "content": [{ "type": "content", "content": { "type": "text", "text": "ok" } }],
                }),
            },
        );
        ingest(
            4,
            super::SessionEventKind::PermissionResolved {
                request_id: "req-1".into(),
                decision: super::PermissionDecision::Allow,
            },
        );
        ingest(
            5,
            super::SessionEventKind::PromptSubmitted {
                prompt_id: None,
                text: "line\n".repeat(25),
            },
        );

        let perm_row_id = timeline.rows[timeline.row_index_by_seq(2).unwrap()].id;
        let tool_row_id = timeline.rows[timeline.row_index_by_seq(3).unwrap()].id;
        let user_row_id = timeline.rows[timeline.row_index_by_seq(5).unwrap()].id;

        // Parse inserts two blocks above the permission, tool, and user rows.
        let job = timeline.take_agent_parse_jobs().pop().unwrap();
        let (changed, _) = timeline.apply_agent_parse_result(
            &job.generation,
            job.msg_id,
            parse_tail_incremental(job.request),
        );
        assert!(changed);

        timeline.toggle(perm_row_id);
        let perm_index_after = timeline.row_index_by_seq(2).unwrap();
        let expanded = matches!(
            &timeline.rows[perm_index_after].content,
            super::Content::Permission(p) if p.result_expanded
        );
        assert!(
            expanded,
            "permission row must toggle even after rows insert above"
        );

        timeline.toggle_work_key(tool_row_id, "tool:t-1".into());
        assert!(timeline.opened_work.contains("tool:t-1"));

        timeline.toggle_user_expanded(user_row_id, 5);
        assert!(timeline.expanded_user.contains(&5));

        timeline.toggle(u64::MAX);
        timeline.toggle_work_key(u64::MAX, "tool:missing".into());
        timeline.toggle_user_expanded(u64::MAX, 999);
        assert!(!timeline.opened_work.contains("tool:missing"));
        assert!(!timeline.expanded_user.contains(&999));
    }

    #[test]
    fn permission_rows_show_hidden_characters_and_keep_the_wire_answer() {
        let hostile = format!("a \u{202e}\u{1b}\u{200b}\nb{}c", " ".repeat(200));
        let shown = "a \\u{202e}\\u{1b}\\u{200b}\nb\\x20{200}c";
        let mut timeline = super::Timeline::default();
        let mut ingest = |seq, event| {
            timeline.ingest(super::PreparedEvent::from_wire(
                super::SessionEventEnvelope {
                    session_id: "s".into(),
                    seq,
                    timestamp_ms: 0,
                    event,
                },
            ))
        };
        ingest(
            1,
            super::SessionEventKind::PermissionRequested {
                request_id: "r".into(),
                tool_call_id: Some("t".into()),
                title: hostile.clone(),
                policy_files: vec![hostile.clone()],
                options: vec![super::PermissionOptionDto {
                    option_id: "once\u{200b}".into(),
                    name: hostile.clone(),
                    kind: "allow_once".into(),
                }],
            },
        );
        ingest(
            2,
            super::SessionEventKind::AgentUpdate {
                update: serde_json::json!({
                    "sessionUpdate": "tool_call",
                    "toolCallId": "t",
                    "title": hostile,
                    "status": "completed",
                    "rawOutput": hostile,
                }),
            },
        );
        let card = match &timeline.rows[0].content {
            super::Content::Permission(card) => Some(card),
            _ => None,
        }
        .unwrap();
        let group = match &timeline.rows[1].content {
            super::Content::WorkGroup(group) => Some(group),
            _ => None,
        }
        .unwrap();
        let tool = &group.tools[0];
        assert_eq!(card.title.as_ref(), shown);
        assert_eq!(card.policy_files[0].as_ref(), shown);
        assert_eq!(card.options[0].name, shown);
        assert_eq!(card.options[0].option_id, "once\u{200b}");
        assert_eq!(card.result.as_deref(), Some(shown));
        assert_eq!(tool.title.as_ref(), shown);
    }

    #[test]
    fn sub_agent_subtitle_escapes_the_command_and_marks_a_cut() {
        let tool = Tool {
            command: Some("ls \u{202e}x\nrm y".into()),
            ..Tool::default()
        };
        assert_eq!(tool.subtitle().unwrap().as_ref(), "ls \\u{202e}x …");
    }

    #[test]
    fn work_audit_command() {
        let mut tool = Tool {
            kind: super::WorkKind::Command,
            title: "Run cargo".into(),
            command: Some("cargo test\necho \u{202e}".into()),
            ..Tool::default()
        };
        assert!(tool.has_expandable_body());
        tool.output.push("ok".into());
        let parts = tool.parts(true);
        assert_eq!(parts[1].text.as_ref(), "cargo test");
        assert_eq!(parts[2].text.as_ref(), "echo \\u{202e}");
        assert_eq!(parts[3].text.as_ref(), "ok");
    }

    #[test]
    fn work_audit_subagent() {
        let tool = Tool {
            kind: super::WorkKind::Subagent,
            title: "Check tests".into(),
            ..Tool::default()
        };
        assert!(tool.title_part(false).text.ends_with("Check tests"));
    }

    #[test]
    fn work_audit_edits() {
        let edit = || Tool {
            status: ToolStatus::Completed,
            kind: super::WorkKind::Edit,
            diffs: vec![
                super::Diff::from_update(
                    &serde_json::json!({"path":"a","oldText":"same\nx","newText":"same\ny"}),
                )
                .unwrap(),
            ],
            ..Tool::default()
        };
        let summary = edit().summary();
        let label = super::summarize_work_group(&[summary, edit().summary()]);
        assert_eq!(
            (label.text, label.right),
            ("Edited 1 file".into(), "+2 −2".into())
        );
    }

    #[test]
    fn work_audit_static() {
        let part = Tool::default().title_part(false);
        assert_eq!(part.skip, 0);
        assert_eq!(part.text.as_ref(), "Tool call");
    }

    #[test]
    fn diff_path_and_tool_subtitle_escape_hidden_characters() {
        let raw = "file \u{202e}fdp.exe";
        let shown = "file \\u{202e}fdp.exe";
        let diff = super::Diff::from_update(&serde_json::json!({
            "type": "diff",
            "path": raw,
            "oldText": "a",
            "newText": "b",
        }))
        .unwrap();
        assert_eq!(diff.path.as_ref(), shown);

        let tool = Tool {
            diffs: vec![super::Diff {
                path: raw.into(),
                preview: Vec::new(),
                removed: 0,
                added: 0,
            }],
            ..Tool::default()
        };
        assert_eq!(tool.subtitle().as_deref(), Some(shown));
    }

    #[test]
    fn tool_output_strips_one_adapter_code_fence() {
        assert_eq!(
            clean_tool_output("```text\ncompiling\n1 passed\n```"),
            "compiling\n1 passed"
        );
        assert_eq!(clean_tool_output("~~~\nok\n~~~\n"), "ok");
        assert_eq!(clean_tool_output("plain text\n"), "plain text\n");
        assert_eq!(
            clean_tool_output("```\nouter\n````\ninner\n````\n```"),
            "outer\n````\ninner\n````"
        );
        assert_eq!(clean_tool_output("```\nnot closed"), "```\nnot closed");
    }

    #[test]
    fn tool_result_keeps_outcome_when_output_ends_with_a_misleading_line() {
        let failed = Tool {
            status: ToolStatus::Failed,
            output: vec!["1 passed".into()],
            ..Tool::default()
        };
        let (text, kind) = failed.result().unwrap();
        assert_eq!(text.as_ref(), "1 passed");
        assert_eq!(kind, ResultKind::Failed);

        let cancelled = Tool {
            status: ToolStatus::Other("cancelled".into()),
            output: vec!["1 passed".into()],
            ..Tool::default()
        };
        let (_, kind) = cancelled.result().unwrap();
        assert_eq!(kind, ResultKind::Cancelled);

        let success = Tool {
            status: ToolStatus::Completed,
            output: vec!["1 passed".into()],
            ..Tool::default()
        };
        let (text, kind) = success.result().unwrap();
        assert_eq!(text.as_ref(), "1 passed");
        assert_eq!(kind, ResultKind::Success);
    }

    #[test]
    fn test_command_rule_catches_runners_and_ignores_prefix_collisions() {
        assert!(is_test_command("cargo test -p zaino-ui tab_bar_test"));
        assert!(is_test_command(
            "cd crates/zaino && cargo nextest run --workspace"
        ));
        assert!(is_test_command("npm test"));
        assert!(is_test_command("python3 -m pytest tests/unit"));
        assert!(is_test_command("Run cargo test -p zaino"));
        assert!(!is_test_command("cargo test-assets"));
        assert!(!is_test_command("echo cargo test"));
        assert!(!is_test_command("cargo build"));
        assert!(!is_test_command("git log --grep test"));
        assert!(!is_test_command(""));
    }
}
