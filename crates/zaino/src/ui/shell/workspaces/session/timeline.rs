use std::collections::{BTreeMap, HashMap};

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

enum Update {
    Thought,
    Plan(Vec<Step>),
    Tool(ToolUpdate),
    Ignored,
}

struct ToolUpdate {
    id: String,
    title: Option<SharedString>,
    status: Option<String>,
    sub_agent: bool,
    output: Option<Vec<SharedString>>,
    diffs: Option<Vec<Diff>>,
}

pub(super) struct Timeline {
    pub(super) seq: u64,
    pub(super) waiting: BTreeMap<u64, PreparedEvent>,
    pub(super) replaying: bool,
    pub(super) subscribed: bool,
    pub(super) list: ListState,
    pub(super) rows: Vec<Row>,
    permissions: BTreeMap<String, usize>,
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
            list,
            rows: Vec::new(),
            permissions: BTreeMap::new(),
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
    Agent(String),
    Permission(Permission),
    Plan(Vec<Step>),
    Tool(Tool),
    Deck(Vec<Tool>, bool),
}

pub(super) struct Permission {
    pub(super) request_id: String,
    pub(super) title: SharedString,
    pub(super) options: Vec<PermissionOptionDto>,
    pub(super) status: PermissionStatus,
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

#[derive(Default)]
pub(super) struct Tool {
    pub(super) id: String,
    pub(super) title: SharedString,
    pub(super) status: SharedString,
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
                title,
                options,
                ..
            } => {
                self.thinking = false;
                self.permissions.insert(request_id.clone(), self.rows.len());
                self.push(Content::Permission(Permission {
                    request_id,
                    title: title.into(),
                    options,
                    status: PermissionStatus::Pending,
                }));
            }
            SessionEventKind::PermissionResolved {
                request_id,
                decision,
            } => self.resolve(&request_id, decision),
            SessionEventKind::TurnCompleted { .. } => {
                self.thinking = false;
                self.expire_permissions();
            }
            SessionEventKind::AgentUpdate { .. } | SessionEventKind::ModelModeChanged { .. } => {}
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
            Update::Thought => self.thinking = true,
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
        if let Some(&index) = self.tools.get(&update.id) {
            let tool = match &mut self.rows[index].content {
                Content::Tool(tool) => Some(tool),
                Content::Deck(tools, _) => tools.iter_mut().find(|tool| tool.id == update.id),
                _ => None,
            };
            if let Some(tool) = tool {
                tool.apply(update, timestamp);
                self.list.remeasure_items(index..index + 1);
            }
            return;
        }
        let id = update.id.clone();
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
        self.tools.insert(id, index);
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
    fn apply(&mut self, update: ToolUpdate, timestamp: u64) {
        if let Some(title) = update.title {
            self.title = title;
        }
        if let Some(status) = update.status {
            if matches!(status.as_str(), "completed" | "failed") {
                self.duration
                    .get_or_insert(timestamp.saturating_sub(self.started));
            }
            self.status = status.replace('_', " ").into();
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
        match field(update, "sessionUpdate") {
            Some("agent_thought_chunk") => Self::Thought,
            Some("plan") => Self::Plan(
                items(update, "entries")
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
            ),
            Some("tool_call" | "tool_call_update") => {
                ToolUpdate::parse(update).map_or(Self::Ignored, Self::Tool)
            }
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
            status: field(update, "status").map(str::to_owned),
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
