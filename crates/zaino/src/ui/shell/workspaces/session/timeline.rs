use std::collections::{BTreeMap, HashMap};
use std::fmt;

use gpui::{FollowMode, ListAlignment, ListState, SharedString, px};
use serde_json::Value;
use zaino_protocol::{
    PermissionDecision, PermissionOptionDto, SessionEventEnvelope, SessionEventKind,
    SessionStateKind,
};

pub(in crate::ui::shell) struct PreparedEvent {
    pub(super) session_id: String,
    pub(super) seq: u64,
    timestamp_ms: u64,
    kind: PreparedKind,
}

enum PreparedKind {
    Wire(SessionEventKind),
    Update(Update),
}

impl PreparedEvent {
    // Normalize ACP's open-ended update payload before it reaches GPUI.
    pub(super) fn from_wire(envelope: SessionEventEnvelope) -> Self {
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
pub(super) struct ContextUsage {
    pub(super) used: u64,
    pub(super) size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct HarnessCommand {
    pub(super) name: String,
    pub(super) description: Option<String>,
}

enum Update {
    Usage(ContextUsage),
    Thought,
    Plan(Vec<Step>),
    Tool(ToolUpdate),
    Commands(Vec<HarnessCommand>),
    Ignored,
}

struct ToolUpdate {
    id: String,
    title: Option<SharedString>,
    status: Option<ToolStatus>,
    sub_agent: bool,
    output: Option<Vec<SharedString>>,
    diffs: Option<Vec<Diff>>,
}

pub(super) struct Timeline {
    pub(super) seq: u64,
    pub(super) waiting: BTreeMap<u64, PreparedEvent>,
    pub(super) replaying: bool,
    pub(super) subscribed: bool,
    pub(super) usage: Option<ContextUsage>,
    pub(super) config: Option<zaino_protocol::SessionEffectiveConfig>,
    pub(super) commands: Vec<HarnessCommand>,
    pub(super) list: ListState,
    pub(super) rows: Vec<Row>,
    permissions: BTreeMap<String, usize>,
    permission_tools: HashMap<String, Vec<usize>>,
    tools: HashMap<String, usize>,
    plan: Option<usize>,
    deck: Option<usize>,
    pub(super) thinking: bool,
}

impl Default for Timeline {
    fn default() -> Self {
        let list = ListState::new(0, ListAlignment::Bottom, px(180.0));
        list.set_follow_mode(FollowMode::Tail);
        Self {
            seq: 0,
            waiting: BTreeMap::new(),
            replaying: false,
            subscribed: false,
            usage: None,
            config: None,
            commands: Vec::new(),
            list,
            rows: Vec::new(),
            permissions: BTreeMap::new(),
            permission_tools: HashMap::new(),
            tools: HashMap::new(),
            plan: None,
            deck: None,
            thinking: false,
        }
    }
}

pub(super) struct Row {
    pub(super) seq: u64,
    pub(super) content: Content,
}

pub(super) enum Content {
    User(SharedString),
    ChildResult(SharedString),
    Agent(String),
    Permission(Permission),
    Plan(Vec<Step>),
    Tool(Tool),
    Deck(Vec<Tool>, bool),
}

pub(super) struct Permission {
    pub(super) request_id: String,
    pub(super) title: SharedString,
    pub(super) policy_files: Vec<SharedString>,
    pub(super) options: Vec<PermissionOptionDto>,
    pub(super) status: PermissionStatus,
    pub(super) progress: Option<SharedString>,
    pub(super) result: Option<SharedString>,
}

#[derive(Clone, Copy)]
pub(super) enum PermissionStatus {
    Pending,
    Answered(PermissionDecision),
    Expired,
}

pub(super) struct Step {
    pub(super) text: SharedString,
    pub(super) status: StepStatus,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum StepStatus {
    Done,
    Current,
    Pending,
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
        matches!(self, Self::Completed | Self::Failed)
    }

    fn is_failed(&self) -> bool {
        matches!(self, Self::Failed)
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

#[derive(Default)]
pub(super) struct Tool {
    pub(super) id: String,
    pub(super) title: SharedString,
    pub(super) status: ToolStatus,
    pub(super) output: Vec<SharedString>,
    pub(super) diffs: Vec<Diff>,
    pub(super) expanded: bool,
    pub(super) started: u64,
    pub(super) duration: Option<u64>,
}

pub(super) struct Diff {
    pub(super) path: SharedString,
    pub(super) before: SharedString,
    pub(super) after: SharedString,
    pub(super) removed: usize,
    pub(super) added: usize,
}

impl Timeline {
    pub(super) fn pending_permissions(&self) -> impl Iterator<Item = &Row> {
        self.permissions.values().map(|&index| &self.rows[index])
    }

    pub(super) fn ingest(&mut self, envelope: PreparedEvent) {
        if envelope.seq <= self.seq {
            return;
        }
        self.waiting.entry(envelope.seq).or_insert(envelope);
        while let Some(envelope) = self.waiting.remove(&(self.seq + 1)) {
            self.seq += 1;
            self.apply(envelope);
        }
    }

    fn apply(&mut self, envelope: PreparedEvent) {
        let event = match envelope.kind {
            PreparedKind::Wire(event) => event,
            PreparedKind::Update(update) => {
                self.apply_update(update, envelope.timestamp_ms);
                return;
            }
        };
        match event {
            SessionEventKind::StateChanged { state, .. } => {
                self.thinking = matches!(
                    state,
                    SessionStateKind::Running | SessionStateKind::WaitingForReply
                );
                if matches!(state, SessionStateKind::Error | SessionStateKind::Idle) {
                    self.expire_permissions();
                }
            }
            SessionEventKind::PromptSubmitted { text } => {
                self.plan = None;
                self.deck = None;
                self.push(Content::User(text.into()));
            }
            SessionEventKind::ChildResultSubmitted { text, .. } => {
                self.plan = None;
                self.deck = None;
                self.push(Content::ChildResult(text.into()));
            }
            SessionEventKind::AgentMessageChunk { text } => {
                self.thinking = false;
                let index = self.rows.len().saturating_sub(1);
                if let Some(Row {
                    content: Content::Agent(existing),
                    ..
                }) = self.rows.last_mut()
                {
                    existing.push_str(&text);
                    self.list.remeasure_items(index..index + 1);
                } else {
                    self.push(Content::Agent(text));
                }
            }
            SessionEventKind::PermissionRequested {
                request_id,
                tool_call_id,
                title,
                policy_files,
                options,
            } => {
                self.thinking = false;
                let index = self.rows.len();
                self.permissions.insert(request_id.clone(), index);
                if let Some(tool_call_id) = &tool_call_id {
                    self.permission_tools
                        .entry(tool_call_id.clone())
                        .or_default()
                        .push(index);
                }
                self.push(Content::Permission(Permission {
                    request_id,
                    title: title.into(),
                    policy_files: policy_files.into_iter().map(Into::into).collect(),
                    options,
                    status: PermissionStatus::Pending,
                    progress: None,
                    result: None,
                }));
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
    }

    fn push(&mut self, content: Content) -> usize {
        let index = self.rows.len();
        self.rows.push(Row {
            seq: self.seq,
            content,
        });
        self.list.splice(index..index, 1);
        index
    }

    pub(super) fn resolve(&mut self, request_id: &str, decision: PermissionDecision) {
        if let Some(index) = self.permissions.remove(request_id)
            && let Content::Permission(permission) = &mut self.rows[index].content
        {
            permission.status = PermissionStatus::Answered(decision);
            self.list.remeasure_items(index..index + 1);
        }
    }

    fn expire_permissions(&mut self) {
        for (_, index) in std::mem::take(&mut self.permissions) {
            if let Content::Permission(permission) = &mut self.rows[index].content {
                permission.status = PermissionStatus::Expired;
                self.list.remeasure_items(index..index + 1);
            }
        }
    }

    pub(super) fn toggle(&mut self, index: usize) {
        let Some(row) = self.rows.get_mut(index) else {
            return;
        };
        match &mut row.content {
            Content::Tool(tool) => tool.expanded = !tool.expanded,
            Content::Deck(_, expanded) => *expanded = !*expanded,
            _ => return,
        }
        self.list.remeasure_items(index..index + 1);
    }

    fn apply_update(&mut self, update: Update, timestamp: u64) {
        match update {
            Update::Usage(usage) => self.usage = Some(usage),
            Update::Thought => self.thinking = true,
            Update::Commands(commands) => self.commands = commands,
            Update::Plan(steps) => {
                if let Some(index) = self.plan {
                    self.rows[index].content = Content::Plan(steps);
                    self.list.remeasure_items(index..index + 1);
                } else {
                    self.plan = Some(self.push(Content::Plan(steps)));
                }
            }
            Update::Tool(update) => {
                self.thinking = false;
                self.apply_tool(update, timestamp);
            }
            Update::Ignored => {}
        }
    }

    fn apply_tool(&mut self, update: ToolUpdate, timestamp: u64) {
        let id = update.id.clone();
        if let Some(&index) = self.tools.get(&id) {
            let tool = match &mut self.rows[index].content {
                Content::Tool(tool) => Some(tool),
                Content::Deck(tools, _) => tools.iter_mut().find(|tool| tool.id == update.id),
                _ => None,
            };
            if let Some(tool) = tool {
                tool.apply(update, timestamp);
                self.list.remeasure_items(index..index + 1);
            }
        } else {
            let sub_agent = update.sub_agent;
            let mut tool = Tool {
                id: id.clone(),
                title: "Tool call".into(),
                started: timestamp,
                ..Tool::default()
            };
            tool.apply(update, timestamp);
            let index = if sub_agent {
                self.add_sub_agent(tool)
            } else {
                self.push(Content::Tool(tool))
            };
            self.tools.insert(id.clone(), index);
        }
        self.sync_permission_from_tool(&id);
    }

    fn sync_permission_from_tool(&mut self, tool_id: &str) {
        let Some(permission_indices) = self.permission_tools.get(tool_id) else {
            return;
        };
        let Some(&tool_index) = self.tools.get(tool_id) else {
            return;
        };
        let (progress, result) = match &self.rows[tool_index].content {
            Content::Tool(tool) => (tool.progress(), tool.result()),
            Content::Deck(tools, _) => tools
                .iter()
                .find(|tool| tool.id == tool_id)
                .map_or((None, None), |tool| (tool.progress(), tool.result())),
            _ => return,
        };
        let mut changed = Vec::new();
        for &permission_index in permission_indices {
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
            if let Some(result) = result.as_ref()
                && permission.result.as_ref() != Some(result)
            {
                permission.result = Some(result.clone());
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

    fn add_sub_agent(&mut self, tool: Tool) -> usize {
        if let Some(index) = self.deck
            && let Content::Deck(tools, _) = &mut self.rows[index].content
        {
            tools.push(tool);
            self.list.remeasure_items(index..index + 1);
            return index;
        }
        let index = self.push(Content::Deck(vec![tool], false));
        self.deck = Some(index);
        index
    }
}

impl Tool {
    fn progress(&self) -> Option<SharedString> {
        (self.status == ToolStatus::InProgress && self.title != "Tool call")
            .then(|| self.title.clone())
    }

    fn result(&self) -> Option<SharedString> {
        if !self.status.is_terminal() {
            return None;
        }
        let line = self
            .output
            .iter()
            .rev()
            .flat_map(|text| text.lines().rev())
            .map(str::trim)
            .find(|line| !line.is_empty());
        let text: SharedString = match line {
            Some(line) if self.status.is_failed() => format!("failed: {line}").into(),
            Some(line) => SharedString::from(line),
            None => self.status.to_string().into(),
        };
        Some(text)
    }

    fn apply(&mut self, update: ToolUpdate, timestamp: u64) {
        if let Some(title) = update.title {
            self.title = title;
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
}

impl Update {
    fn parse(update: &Value) -> Self {
        if let Some(entries) = zaino_protocol::main_plan_entries(update) {
            return Self::Plan(
                entries
                    .iter()
                    .filter_map(|entry| {
                        Some(Step {
                            text: field(entry, "content")?.into(),
                            status: match field(entry, "status") {
                                Some("completed") => StepStatus::Done,
                                Some("in_progress") => StepStatus::Current,
                                _ => StepStatus::Pending,
                            },
                        })
                    })
                    .collect(),
            );
        }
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
                        text.extend(field(&entry["content"], "text").map(SharedString::from));
                    }
                    Some("diff") => patches.extend(Diff::from_update(entry)),
                    _ => {}
                }
            }
            output = Some(text);
            diffs = Some(patches);
        } else if let Some(raw) = field(update, "rawOutput") {
            output = Some(vec![raw.into()]);
        }
        Some(Self {
            id,
            title: field(update, "title").map(SharedString::from),
            status: field(update, "status").map(ToolStatus::parse),
            sub_agent: field(update, "kind") == Some("subagent")
                || update["_meta"]["subagent"] == true,
            output,
            diffs,
        })
    }
}

impl Diff {
    fn from_update(entry: &Value) -> Option<Self> {
        let before = field(entry, "oldText").unwrap_or_default();
        let after = field(entry, "newText").unwrap_or_default();
        Some(Self {
            path: field(entry, "path")?.into(),
            before: before.into(),
            after: after.into(),
            removed: before.lines().count(),
            added: after.lines().count(),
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
