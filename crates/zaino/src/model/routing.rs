//! Phase 1 navigation routes, cross-view selection routing, and sidebar focus order.

/// Active mode inside the Agent config page (`DESIGN.md` §14).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AgentConfigMode {
    /// Store / native file split view (`DESIGN.md` §4.8, §12).
    #[default]
    Files,
    /// Read-only Effective config inspector (`DESIGN.md` §14).
    Effective,
}

/// Top-level Phase 1 Client routes (`DESIGN.md` §15.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavRoute {
    /// Agent config page (Files or Effective mode).
    AgentConfig(AgentConfigMode),
    /// Skill packages page (`DESIGN.md` §15.2).
    SkillPackages,
    /// Settings page (`DESIGN.md` §15.4).
    Settings,
}

impl Default for NavRoute {
    fn default() -> Self {
        Self::AgentConfig(AgentConfigMode::Files)
    }
}

/// Ordered interactive items in the Phase 1 sidebar (`DESIGN.md` §15.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarItem {
    /// Primary Agent config navigation row.
    AgentConfig,
    /// Skill packages navigation row.
    SkillPackages,
    /// Sync status / trigger row above Settings.
    SyncRow,
    /// Settings row at the bottom of the sidebar.
    Settings,
}

impl SidebarItem {
    /// Fixed keyboard navigation order from top to bottom.
    pub const ORDER: [Self; 4] = [
        Self::AgentConfig,
        Self::SkillPackages,
        Self::SyncRow,
        Self::Settings,
    ];

    /// Returns the next sidebar item (wrapping around).
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::AgentConfig => Self::SkillPackages,
            Self::SkillPackages => Self::SyncRow,
            Self::SyncRow => Self::Settings,
            Self::Settings => Self::AgentConfig,
        }
    }

    /// Returns the previous sidebar item (wrapping around).
    #[must_use]
    pub const fn prev(self) -> Self {
        match self {
            Self::AgentConfig => Self::Settings,
            Self::SkillPackages => Self::AgentConfig,
            Self::SyncRow => Self::SkillPackages,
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
    /// Store working tree is clean and in sync.
    Clean {
        /// Human-readable label (e.g. `"Synced"` or `"Synced 4 min ago"`).
        label: String,
    },
    /// Store has uncommitted local changes waiting to sync.
    LocalChanges {
        /// Number of changed entries or `"changes to sync"` label.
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
    pub sync: SyncBadge,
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
    /// Returns `true` if activating the item should trigger a Store `sync.run` RPC.
    pub fn activate_sidebar_item(&mut self, item: SidebarItem) -> bool {
        match item {
            SidebarItem::AgentConfig => {
                let mode = match self.route {
                    NavRoute::AgentConfig(mode) => mode,
                    _ => AgentConfigMode::Files,
                };
                self.route = NavRoute::AgentConfig(mode);
                false
            }
            SidebarItem::SkillPackages => {
                self.route = NavRoute::SkillPackages;
                false
            }
            SidebarItem::Settings => {
                self.route = NavRoute::Settings;
                false
            }
            SidebarItem::SyncRow => match self.sync {
                SyncBadge::NotSetUp => {
                    self.route = NavRoute::Settings;
                    false
                }
                SyncBadge::Syncing | SyncBadge::Conflict { .. } => false,
                SyncBadge::Clean { .. }
                | SyncBadge::LocalChanges { .. }
                | SyncBadge::RemoteUnreachable { .. } => true,
            },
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
    use super::{AgentConfigMode, NavRoute, ShellState, SidebarItem, SyncBadge};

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
        assert_eq!(SidebarItem::AgentConfig.next(), SidebarItem::SkillPackages);
        assert_eq!(SidebarItem::SkillPackages.next(), SidebarItem::SyncRow);
        assert_eq!(SidebarItem::SyncRow.next(), SidebarItem::Settings);
        assert_eq!(SidebarItem::Settings.next(), SidebarItem::AgentConfig);

        assert_eq!(SidebarItem::AgentConfig.prev(), SidebarItem::Settings);
        assert_eq!(SidebarItem::Settings.prev(), SidebarItem::SyncRow);
    }

    #[test]
    fn sync_row_activation_routes_or_triggers_sync_per_state() {
        let mut state = ShellState::default();
        assert!(!state.activate_sidebar_item(SidebarItem::SyncRow));
        assert_eq!(state.route, NavRoute::Settings);

        state.sync = SyncBadge::LocalChanges {
            label: "3 changes to sync".to_owned(),
        };
        assert!(state.activate_sidebar_item(SidebarItem::SyncRow));

        state.sync = SyncBadge::Conflict {
            label: "Sync stopped · 2 conflicts".to_owned(),
        };
        assert!(!state.activate_sidebar_item(SidebarItem::SyncRow));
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
