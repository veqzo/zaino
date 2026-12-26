use gpui::App;
use zaino_protocol::SessionStateKind;

use super::super::workspaces::session_title;
use super::PaletteView;
use crate::assets::IconName;
use crate::model::workspaces::Workspaces;
use crate::ui::sidebar::shortcut_label;

const MAX_RESULTS: usize = 7;
const RECENT_LIMIT: usize = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PaletteAction {
    NewSession,
    AgentConfig,
    EffectiveConfig,
    SkillPackages,
    Lineups,
    Settings,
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
    pub(super) icon: Option<IconName>,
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

fn append_model_sessions(sessions: &mut Vec<PaletteSession>, model: &Workspaces) {
    for workspace in model.workspaces() {
        for session in model.sessions_in(&workspace.id) {
            sessions.push(PaletteSession {
                title: session_title(session),
                workspace: workspace.name.clone(),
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
    fn action_entries() -> Vec<PaletteEntry> {
        let shortcut = |key: &str| shortcut_label(key, cfg!(target_os = "macos"));
        let action = |title: &str,
                      action: PaletteAction,
                      shortcut: Option<String>,
                      icon: Option<IconName>|
         -> PaletteEntry {
            PaletteEntry {
                title: title.into(),
                category: "Action".into(),
                action,
                group: None,
                shortcut,
                session: None,
                icon,
            }
        };
        vec![
            action(
                "New session",
                PaletteAction::NewSession,
                Some(shortcut("N")),
                None,
            ),
            action(
                "Agent config",
                PaletteAction::AgentConfig,
                None,
                Some(IconName::AgentConfig),
            ),
            action(
                "Effective config",
                PaletteAction::EffectiveConfig,
                None,
                None,
            ),
            action(
                "Skill packages",
                PaletteAction::SkillPackages,
                None,
                Some(IconName::SkillPackages),
            ),
            action(
                "Lineups",
                PaletteAction::Lineups,
                None,
                Some(IconName::Lineups),
            ),
            action("Settings", PaletteAction::Settings, None, None),
            action(
                "Toggle panel",
                PaletteAction::TogglePanel,
                Some(shortcut("B")),
                None,
            ),
        ]
    }

    fn collect_sessions(&self, cx: &App) -> Vec<PaletteSession> {
        let mut sessions = Vec::new();
        for model in &self.models {
            append_model_sessions(&mut sessions, model.read(cx).as_ref());
        }
        sessions
    }

    fn grouped_entries(sessions: Vec<PaletteSession>) -> Vec<PaletteEntry> {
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
        for mut entry in Self::action_entries() {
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
            icon: None,
        }
    }

    pub(super) fn entries(&self, cx: &App) -> Vec<PaletteEntry> {
        let sessions = self.collect_sessions(cx);
        let needle = self.query.trim().to_lowercase();
        if needle.is_empty() {
            return Self::grouped_entries(sessions);
        }
        let mut all = Self::action_entries();
        all.extend(
            sessions
                .into_iter()
                .map(|session| Self::session_entry(session, None)),
        );
        all.into_iter()
            .filter(|entry| {
                entry.title.to_lowercase().contains(&needle)
                    || entry.category.to_lowercase().contains(&needle)
                    || match &entry.action {
                        PaletteAction::OpenSession { id, .. } => {
                            id.to_lowercase().contains(&needle)
                        }
                        _ => false,
                    }
            })
            .take(MAX_RESULTS)
            .collect()
    }
}
