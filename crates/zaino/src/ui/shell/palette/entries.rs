use gpui::App;
use zaino_protocol::SessionStateKind;

use super::super::workspaces::session_title;
use super::PaletteView;
use crate::model::keymap::Action;
use crate::model::workspaces::Workspaces;

const MAX_RESULTS: usize = 7;
const RECENT_LIMIT: usize = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PaletteAction {
    NewSession,
    AgentConfig,
    EffectiveConfig,
    SkillPackages,
    Lineups,
    Triggers,
    Settings,
    AddDaemon,
    TogglePanel,
    OpenSession { id: String, daemon: Option<String> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PaletteGroup {
    NeedsYou,
    Recent,
    Actions,
}

impl PaletteGroup {
    pub(super) fn header(self) -> &'static str {
        match self {
            Self::NeedsYou => "NEEDS YOU",
            Self::Recent => "RECENT",
            Self::Actions => "ACTIONS",
        }
    }

    pub(super) fn selector_slug(self) -> &'static str {
        match self {
            Self::NeedsYou => "needs-you",
            Self::Recent => "recent",
            Self::Actions => "actions",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct SessionMeta {
    pub(super) state: SessionStateKind,
    pub(super) updated_at_ms: u64,
}

#[derive(Clone, Debug)]
pub(super) struct PaletteEntry {
    pub(super) title: String,
    pub(super) category: String,
    pub(super) action: PaletteAction,
    pub(super) group: Option<PaletteGroup>,
    pub(super) shortcut: Option<String>,
    pub(super) session: Option<SessionMeta>,
}

#[derive(Clone, Debug)]
struct PaletteSession {
    title: String,
    workspace: String,
    id: String,
    daemon: Option<String>,
    state: SessionStateKind,
    updated_at_ms: u64,
}

fn sort_newest_first(sessions: &mut [PaletteSession]) {
    sessions.sort_by_key(|session| std::cmp::Reverse(session.updated_at_ms));
}

fn append_model_sessions(sessions: &mut Vec<PaletteSession>, model: &Workspaces, needle: &str) {
    for workspace in model.workspaces() {
        for session in model.all_sessions_in(&workspace.id) {
            if needle.is_empty() && session.archived {
                continue;
            }
            let title = session_title(session);
            if !needle.is_empty()
                && ![
                    Some(title.as_str()),
                    Some(session.id.as_str()),
                    Some(workspace.name.as_str()),
                    session.branch.as_deref().or(workspace.branch.as_deref()),
                    session.project.as_deref(),
                ]
                .into_iter()
                .flatten()
                .any(|field| field.to_lowercase().contains(needle))
            {
                continue;
            }
            sessions.push(PaletteSession {
                title,
                workspace: if session.archived {
                    format!("Archived · {}", workspace.name)
                } else {
                    workspace.name.clone()
                },
                id: session.id.clone(),
                daemon: session.daemon.0.clone(),
                state: session.state,
                updated_at_ms: session.updated_at_ms,
            });
        }
    }
}

pub(super) fn child_index(entries: &[PaletteEntry], selected: usize) -> usize {
    let mut child = 0;
    let mut previous_group = None;
    for (index, entry) in entries.iter().enumerate() {
        if let Some(group) = entry.group
            && previous_group != Some(group)
        {
            child += 1;
            previous_group = Some(group);
        }
        if index == selected {
            return child;
        }
        child += 1;
    }
    child
}

impl PaletteView {
    fn action_entries(&self) -> Vec<PaletteEntry> {
        let action =
            |title: &str, action: PaletteAction, shortcut: Option<Action>| -> PaletteEntry {
                PaletteEntry {
                    title: title.into(),
                    category: "Action".into(),
                    action,
                    group: None,
                    shortcut: shortcut.and_then(|action| self.keymap.label(action)),
                    session: None,
                }
            };
        vec![
            action(
                "New session",
                PaletteAction::NewSession,
                Some(Action::NewSession),
            ),
            action("Agent config", PaletteAction::AgentConfig, None),
            action("Effective config", PaletteAction::EffectiveConfig, None),
            action("Skill packages", PaletteAction::SkillPackages, None),
            action("Lineups", PaletteAction::Lineups, None),
            action("Triggers", PaletteAction::Triggers, None),
            action("Settings", PaletteAction::Settings, None),
            action(
                "Toggle panel",
                PaletteAction::TogglePanel,
                Some(Action::TogglePanel),
            ),
            action("Add Daemon", PaletteAction::AddDaemon, None),
        ]
    }

    fn collect_sessions(&self, cx: &App, needle: &str) -> Vec<PaletteSession> {
        let mut sessions = Vec::new();
        for model in &self.models {
            append_model_sessions(&mut sessions, model.read(cx).as_ref(), needle);
        }
        sessions
    }

    fn grouped_entries(&self, sessions: Vec<PaletteSession>) -> Vec<PaletteEntry> {
        let (mut needs_you, mut recent): (Vec<_>, Vec<_>) = sessions
            .into_iter()
            .partition(|session| session.state == SessionStateKind::NeedsYou);
        sort_newest_first(&mut needs_you);
        sort_newest_first(&mut recent);
        recent.truncate(RECENT_LIMIT);
        let mut entries = Vec::new();
        for session in needs_you {
            entries.push(Self::session_entry(session, Some(PaletteGroup::NeedsYou)));
        }
        for session in recent {
            entries.push(Self::session_entry(session, Some(PaletteGroup::Recent)));
        }
        for mut entry in self.action_entries() {
            entry.group = Some(PaletteGroup::Actions);
            entries.push(entry);
        }
        entries
    }

    fn session_entry(session: PaletteSession, group: Option<PaletteGroup>) -> PaletteEntry {
        PaletteEntry {
            title: session.title,
            category: session.workspace,
            action: PaletteAction::OpenSession {
                id: session.id,
                daemon: session.daemon,
            },
            group,
            shortcut: None,
            session: Some(SessionMeta {
                state: session.state,
                updated_at_ms: session.updated_at_ms,
            }),
        }
    }

    pub(super) fn entries(&self, cx: &App) -> Vec<PaletteEntry> {
        let needle = self.query.trim().to_lowercase();
        let sessions = self.collect_sessions(cx, &needle);
        if needle.is_empty() {
            return self.grouped_entries(sessions);
        }
        let actions = self.action_entries().into_iter().filter(|entry| {
            entry.title.to_lowercase().contains(&needle)
                || entry.category.to_lowercase().contains(&needle)
        });
        let sessions = sessions
            .into_iter()
            .map(|session| Self::session_entry(session, None));
        interleave_results(actions, sessions)
    }
}

fn interleave_results(
    actions: impl Iterator<Item = PaletteEntry>,
    sessions: impl Iterator<Item = PaletteEntry>,
) -> Vec<PaletteEntry> {
    let mut actions = actions.peekable();
    let mut sessions = sessions.peekable();
    let mut results = Vec::with_capacity(MAX_RESULTS);
    while results.len() < MAX_RESULTS {
        if let Some(action) = actions.next() {
            results.push(action);
            if results.len() == MAX_RESULTS {
                break;
            }
        }
        if let Some(session) = sessions.next() {
            results.push(session);
        }
        if actions.peek().is_none() && sessions.peek().is_none() {
            break;
        }
    }
    results
}
