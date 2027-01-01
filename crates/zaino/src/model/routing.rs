//! Navigation routes, cross-view selection routing, and sidebar focus order.

/// Active mode inside the Agent config page (`DESIGN.md` §14).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AgentConfigMode {
    /// Store / native file split view (`DESIGN.md` §4.8, §12).
    #[default]
    Files,
    /// Read-only Effective config inspector (`DESIGN.md` §14).
    Effective,
}

/// Top-level Client routes (`DESIGN.md` §15.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavRoute {
    /// Work in the current Workspace tab set.
    Workspace,
    /// Lineups page.
    Lineups,
    /// Agent config page (Files or Effective mode).
    AgentConfig(AgentConfigMode),
    /// Skill packages page (`DESIGN.md` §15.2).
    SkillPackages,
    /// Triggers page (`#519`: Heartbeats, Schedules, PR Watches).
    Triggers,
    /// Settings page (`DESIGN.md` §15.4).
    Settings,
}

impl Default for NavRoute {
    fn default() -> Self {
        Self::AgentConfig(AgentConfigMode::Files)
    }
}

/// Ordered page and footer items in the sidebar (`DESIGN.md` §15.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarItem {
    /// New session navigation row.
    NewSession,
    /// Search navigation row that opens the command palette.
    Search,
    /// Lineups navigation row.
    Lineups,
    /// Primary Agent config navigation row.
    AgentConfig,
    /// Skill packages navigation row.
    SkillPackages,
    /// Triggers navigation row.
    Triggers,
    /// Sync status / trigger row above Settings.
    SyncRow,
    /// Settings row at the bottom of the sidebar.
    Settings,
}

impl SidebarItem {
    /// Fixed keyboard navigation order from top to bottom.
    pub const ORDER: [Self; 8] = [
        Self::NewSession,
        Self::Search,
        Self::AgentConfig,
        Self::SkillPackages,
        Self::Lineups,
        Self::Triggers,
        Self::SyncRow,
        Self::Settings,
    ];

    /// Returns the next sidebar item (wrapping around).
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::NewSession => Self::Search,
            Self::Search => Self::AgentConfig,
            Self::AgentConfig => Self::SkillPackages,
            Self::SkillPackages => Self::Lineups,
            Self::Lineups => Self::Triggers,
            Self::Triggers => Self::SyncRow,
            Self::SyncRow => Self::Settings,
            Self::Settings => Self::NewSession,
        }
    }

    /// Returns the previous sidebar item (wrapping around).
    #[must_use]
    pub const fn prev(self) -> Self {
        match self {
            Self::NewSession => Self::Settings,
            Self::Search => Self::NewSession,
            Self::AgentConfig => Self::Search,
            Self::SkillPackages => Self::AgentConfig,
            Self::Lineups => Self::SkillPackages,
            Self::Triggers => Self::Lineups,
            Self::SyncRow => Self::Triggers,
            Self::Settings => Self::SyncRow,
        }
    }
}

/// Sidebar Sync row presentation (`DESIGN.md` §15.3).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SyncBadge {
    /// Store sync remote is not configured yet.
    #[default]
    NotSetUp,
    /// Store working tree is clean and matches a known remote state.
    Clean {
        /// Human-readable label (e.g. `"Synced"` or `"Synced 4 min ago"`).
        label: String,
    },
    /// Store has uncommitted local changes waiting to sync.
    LocalChanges {
        /// Number of changed entries or `"changes to sync"` label.
        label: String,
    },
    /// Local branch has commits that the known remote state lacks.
    Ahead {
        /// Human-readable ahead label.
        label: String,
    },
    /// Local branch lacks commits from the known remote state.
    Behind {
        /// Human-readable behind label.
        label: String,
    },
    /// Local and known remote state each have commits the other lacks.
    Diverged {
        /// Human-readable diverged label.
        label: String,
    },
    /// Remote relation is not compared or not recognized.
    Unknown {
        /// Human-readable unknown label.
        label: String,
    },
    /// Sync is actively running.
    Syncing,
    /// Sync stopped due to merge/rebase conflicts.
    Conflict {
        /// Conflict summary label.
        label: String,
    },
    /// Remote could not be reached.
    RemoteUnreachable {
        /// Short git error tooltip.
        reason: String,
    },
    /// Any other sync error.
    Error {
        /// Human-readable error message.
        message: String,
    },
}

/// Shared Phase 1 shell state and cross-view selection routing.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShellState {
    /// Active page in the main panel.
    pub route: NavRoute,
    /// Currently selected Store-relative file path for Agent config Files mode.
    pub selected_store_file: Option<String>,
    /// Number of drifted native files shown in the Agent config sidebar hint slot.
    pub drift_count: usize,
    /// Number of available Skill package updates shown after an update check.
    pub update_count: Option<usize>,
    /// Current Sync row state (`DESIGN.md` §15.3).
    pub(crate) sync: super::shared::Shared<SyncBadge>,
    /// Reduce motion preference (`DESIGN.md` §5.1, §15.4).
    pub reduce_motion: bool,
}

impl ShellState {
    /// Navigates to a top-level route.
    pub fn navigate(&mut self, route: NavRoute) {
        self.route = route;
    }

    /// Cross-view navigation: opens a Store item in Agent config Files mode.
    pub fn open_store_file(&mut self, store_path: impl Into<String>) {
        self.selected_store_file = Some(store_path.into());
        self.route = NavRoute::AgentConfig(AgentConfigMode::Files);
    }

    /// Activates the given sidebar item (used by click and keyboard `Enter`).
    ///
    /// The Sync row has its own view model and is handled by the shell.
    pub fn activate_sidebar_item(&mut self, item: SidebarItem) {
        match item {
            SidebarItem::AgentConfig => {
                let mode = match self.route {
                    NavRoute::AgentConfig(mode) => mode,
                    _ => AgentConfigMode::Files,
                };
                self.route = NavRoute::AgentConfig(mode);
            }
            SidebarItem::SkillPackages => {
                self.route = NavRoute::SkillPackages;
            }
            SidebarItem::Lineups => self.route = NavRoute::Lineups,
            SidebarItem::Triggers => self.route = NavRoute::Triggers,
            SidebarItem::Settings => {
                self.route = NavRoute::Settings;
            }
            SidebarItem::NewSession | SidebarItem::Search | SidebarItem::SyncRow => {}
        }
    }

    /// Formats the optional drift hint for the Agent config nav row (`DESIGN.md` §15.1).
    pub fn drift_hint(&self) -> Option<String> {
        (self.drift_count > 0).then(|| format!("{} drift", self.drift_count))
    }

    /// Formats the optional update hint for the Skill packages nav row (`DESIGN.md` §15.1).
    pub fn update_hint(&self) -> Option<String> {
        self.update_count.filter(|&n| n > 0).map(|n| {
            if n == 1 {
                "1 update".to_owned()
            } else {
                format!("{n} updates")
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{AgentConfigMode, NavRoute, ShellState, SidebarItem};

    #[test]
    fn cross_view_navigation_opens_store_file_in_agent_config_files_mode() {
        let mut state = ShellState::default();
        state.navigate(NavRoute::SkillPackages);
        assert_eq!(state.route, NavRoute::SkillPackages);

        state.open_store_file("skills/tdd/SKILL.md");
        assert_eq!(state.route, NavRoute::AgentConfig(AgentConfigMode::Files));
        assert_eq!(
            state.selected_store_file.as_deref(),
            Some("skills/tdd/SKILL.md")
        );
    }

    #[test]
    fn sidebar_keyboard_order_wraps_cleanly_in_both_directions() {
        assert_eq!(SidebarItem::NewSession.next(), SidebarItem::Search);
        assert_eq!(SidebarItem::Search.next(), SidebarItem::AgentConfig);
        assert_eq!(SidebarItem::AgentConfig.next(), SidebarItem::SkillPackages);
        assert_eq!(SidebarItem::SkillPackages.next(), SidebarItem::Lineups);
        assert_eq!(SidebarItem::Lineups.next(), SidebarItem::Triggers);
        assert_eq!(SidebarItem::Triggers.next(), SidebarItem::SyncRow);
        assert_eq!(SidebarItem::SyncRow.next(), SidebarItem::Settings);
        assert_eq!(SidebarItem::Settings.next(), SidebarItem::NewSession);

        assert_eq!(SidebarItem::NewSession.prev(), SidebarItem::Settings);
        assert_eq!(SidebarItem::AgentConfig.prev(), SidebarItem::Search);
        assert_eq!(SidebarItem::Triggers.prev(), SidebarItem::Lineups);
        assert_eq!(SidebarItem::Settings.prev(), SidebarItem::SyncRow);
    }

    #[test]
    fn nav_rows_change_route_while_the_sync_row_is_owned_by_its_view_model() {
        let mut state = ShellState::default();
        state.activate_sidebar_item(SidebarItem::SkillPackages);
        assert_eq!(state.route, NavRoute::SkillPackages);

        state.activate_sidebar_item(SidebarItem::Settings);
        assert_eq!(state.route, NavRoute::Settings);

        state.activate_sidebar_item(SidebarItem::AgentConfig);
        assert_eq!(state.route, NavRoute::AgentConfig(AgentConfigMode::Files));

        state.activate_sidebar_item(SidebarItem::SyncRow);
        assert_eq!(state.route, NavRoute::AgentConfig(AgentConfigMode::Files));

        state.activate_sidebar_item(SidebarItem::NewSession);
        assert_eq!(state.route, NavRoute::AgentConfig(AgentConfigMode::Files));
        state.activate_sidebar_item(SidebarItem::Search);
        assert_eq!(state.route, NavRoute::AgentConfig(AgentConfigMode::Files));
    }

    #[test]
    fn hint_slots_format_zero_singular_and_plural_counts() {
        let mut state = ShellState::default();
        assert_eq!(state.drift_hint(), None);
        assert_eq!(state.update_hint(), None);

        state.drift_count = 2;
        state.update_count = Some(1);
        assert_eq!(state.drift_hint().as_deref(), Some("2 drift"));
        assert_eq!(state.update_hint().as_deref(), Some("1 update"));

        state.update_count = Some(3);
        assert_eq!(state.update_hint().as_deref(), Some("3 updates"));
    }
}
