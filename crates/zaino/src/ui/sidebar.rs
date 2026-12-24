//! Fixed 244px sidebar (`DESIGN.md` §4.1, §15.1, §15.3).

use crate::ui::KeyboardControl as _;
use gpui::{
    Context, Div, Entity, FocusHandle, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, Window, div, svg,
};

use crate::assets::IconName;
use crate::model::{NavRoute, ShellState, SidebarItem, SyncBadge};
use crate::theme::{colors, layout, unit};
use crate::ui::sync_row::{PulseRing, sync_tooltip};

/// Formats a primary-modifier shortcut hint (`⌘` on macOS, `Ctrl+` elsewhere).
pub(crate) fn shortcut_label(key: &str, macos: bool) -> String {
    if macos {
        format!("⌘{key}")
    } else {
        format!("Ctrl+{key}")
    }
}

fn platform_shortcut(key: &str) -> String {
    shortcut_label(key, cfg!(target_os = "macos"))
}

/// Formats the Daemon count in the Workspaces section header.
pub(crate) fn daemon_count_label(count: usize) -> String {
    format!("{count} DAEMON{}", if count == 1 { "" } else { "S" })
}

/// Focus handles for keyboard navigation (`↑` / `↓` / `Enter` / `Esc`) across sidebar rows.
pub(crate) struct SidebarFocus {
    /// New session row focus handle.
    pub new_session: FocusHandle,
    /// Search row focus handle.
    pub search: FocusHandle,
    /// Agent config row focus handle.
    pub agent_config: FocusHandle,
    /// Skill packages row focus handle.
    pub skill_packages: FocusHandle,
    /// Sync row focus handle.
    pub sync_row: FocusHandle,
    lineups: FocusHandle,
    /// Settings row focus handle.
    pub settings: FocusHandle,
}

impl SidebarFocus {
    /// Allocates focus handles for page and footer navigation.
    pub fn new(cx: &mut Context<crate::ui::ZainoShell>) -> Self {
        Self {
            new_session: cx.focus_handle().tab_stop(true),
            search: cx.focus_handle().tab_stop(true),
            agent_config: cx.focus_handle().tab_stop(true),
            skill_packages: cx.focus_handle().tab_stop(true),
            sync_row: cx.focus_handle().tab_stop(true),
            lineups: cx.focus_handle().tab_stop(true),
            settings: cx.focus_handle().tab_stop(true),
        }
    }

    /// Returns the [`FocusHandle`] for a given [`SidebarItem`].
    pub const fn handle(&self, item: SidebarItem) -> &FocusHandle {
        match item {
            SidebarItem::NewSession => &self.new_session,
            SidebarItem::Search => &self.search,
            SidebarItem::AgentConfig => &self.agent_config,
            SidebarItem::SkillPackages => &self.skill_packages,
            SidebarItem::Lineups => &self.lineups,
            SidebarItem::SyncRow => &self.sync_row,
            SidebarItem::Settings => &self.settings,
        }
    }

    /// Returns whichever sidebar item currently holds keyboard focus, if any.
    pub fn focused_item(&self, window: &Window) -> Option<SidebarItem> {
        SidebarItem::ORDER
            .into_iter()
            .find(|&item| self.handle(item).is_focused(window))
    }
}

/// The parts of the sidebar that the shell builds.
pub(crate) struct SidebarSlots {
    pub(crate) workspace_rows: Div,
    pub(crate) usage: Option<Div>,
    /// Whether the current Workspace tab set shows the New session tab.
    pub(crate) new_session_active: bool,
    /// Height above the content that the traffic lights need.
    pub(crate) top_inset: f32,
    pub(crate) drag_area: Option<Stateful<Div>>,
}

/// Renders the fixed 244px sidebar (`DESIGN.md` §4.1 and §15.1).
pub(crate) fn render_sidebar<V: 'static>(
    state: &ShellState,
    focus: &SidebarFocus,
    daemon_connected: bool,
    pulse: &Entity<PulseRing>,
    slots: SidebarSlots,
    cx: &mut Context<V>,
    on_activate: impl Fn(&mut V, SidebarItem, &mut Window, &mut Context<V>) + Copy + 'static,
) -> Div {
    let SidebarSlots {
        workspace_rows,
        usage,
        new_session_active,
        top_inset,
        drag_area,
    } = slots;
    let brand = div()
        .debug_selector(|| "sidebar-brand".into())
        .px(unit(8.0))
        .pb(unit(12.0))
        .text_size(unit(18.0))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(colors::TEXT.to_hsla())
        .child("zaino");

    let active = |route: NavRoute| state.route == route;

    let new_session_row = render_nav_row(
        "new-session-tab",
        "New session",
        Some(platform_shortcut("N")),
        IconName::NewSession,
        new_session_active,
        focus.handle(SidebarItem::NewSession),
        cx.listener(move |this, _, window, cx| {
            on_activate(this, SidebarItem::NewSession, window, cx);
        }),
    );

    let search_row = render_nav_row(
        "nav-search",
        "Search",
        Some(platform_shortcut("K")),
        IconName::Search,
        false,
        focus.handle(SidebarItem::Search),
        cx.listener(move |this, _, window, cx| {
            on_activate(this, SidebarItem::Search, window, cx);
        }),
    );

    let agent_row = render_nav_row(
        "nav-agent-config",
        "Agent config",
        state.drift_hint(),
        IconName::Implementer,
        matches!(state.route, NavRoute::AgentConfig(_)),
        focus.handle(SidebarItem::AgentConfig),
        cx.listener(move |this, _, window, cx| {
            on_activate(this, SidebarItem::AgentConfig, window, cx);
        }),
    );

    let packages_row = render_nav_row(
        "nav-skill-packages",
        "Skill packages",
        state.update_hint(),
        IconName::Planner,
        active(NavRoute::SkillPackages),
        focus.handle(SidebarItem::SkillPackages),
        cx.listener(move |this, _, window, cx| {
            on_activate(this, SidebarItem::SkillPackages, window, cx);
        }),
    );

    let lineups_row = render_nav_row(
        "nav-lineups",
        "Lineups",
        None,
        IconName::Reviewer,
        active(NavRoute::Lineups),
        focus.handle(SidebarItem::Lineups),
        cx.listener(move |this, _, window, cx| {
            on_activate(this, SidebarItem::Lineups, window, cx);
        }),
    );

    let sync_row = render_sync_row(
        &state.sync,
        pulse,
        focus.handle(SidebarItem::SyncRow),
        cx.listener(move |this, _, window, cx| {
            on_activate(this, SidebarItem::SyncRow, window, cx);
        }),
    );

    let daemon_dot_color = if daemon_connected {
        colors::SUCCESS.to_hsla()
    } else {
        colors::IDLE.to_hsla()
    };

    let settings_active = active(NavRoute::Settings);
    let settings_row = div()
        .id("nav-settings")
        .debug_selector(|| "nav-settings".into())
        .track_focus(focus.handle(SidebarItem::Settings))
        .h(unit(layout::FOOTER_ROW_HEIGHT))
        .px(unit(10.0))
        .rounded(unit(layout::ROW_RADIUS))
        .flex()
        .items_center()
        .justify_between()
        .cursor_pointer()
        .text_size(unit(13.0))
        .text_color(if settings_active {
            colors::TEXT.to_hsla()
        } else {
            colors::TEXT_2.to_hsla()
        })
        .bg(if settings_active {
            colors::BG_HOVER.to_hsla()
        } else {
            colors::TRANSPARENT.to_hsla()
        })
        .border(unit(layout::FOCUS_RING_WIDTH))
        .border_color(colors::TRANSPARENT.to_hsla())
        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
        .keyboard_control()
        .on_click(cx.listener(move |this, _, window, cx| {
            on_activate(this, SidebarItem::Settings, window, cx);
        }))
        .child("Settings & daemons")
        .child(div().size(unit(6.0)).rounded_full().bg(daemon_dot_color));

    div()
        .relative()
        .w(unit(layout::SIDEBAR_WIDTH))
        .h_full()
        .flex_shrink_0()
        .pt(unit(12.0 + top_inset))
        .px(unit(10.0))
        .pb(unit(10.0))
        .flex()
        .flex_col()
        .gap(unit(2.0))
        .children(drag_area.map(|area| {
            // Covers the padding and the brand line, and ends above the first row.
            area.absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(unit(38.0 + top_inset))
        }))
        .child(brand)
        .child(new_session_row)
        .child(search_row)
        .child(agent_row)
        .child(packages_row)
        .child(lineups_row)
        .child(workspace_rows)
        .children(usage)
        .child(sync_row)
        .child(settings_row)
}

fn render_nav_row(
    id: &'static str,
    label: &'static str,
    hint: Option<String>,
    icon: IconName,
    active: bool,
    focus_handle: &FocusHandle,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    let fg = if active {
        colors::TEXT.to_hsla()
    } else {
        colors::TEXT_2.to_hsla()
    };
    let icon_selector = format!("nav-icon-{id}");
    let label_selector = format!("nav-label-{id}-{active}");
    let mut row = div()
        .id(id)
        .debug_selector(|| id.to_owned())
        .track_focus(focus_handle)
        .h(unit(layout::NAV_ROW_HEIGHT))
        .px(unit(10.0))
        .rounded(unit(layout::ROW_RADIUS))
        .flex()
        .items_center()
        .justify_between()
        .cursor_pointer()
        .bg(if active {
            colors::BG_HOVER.to_hsla()
        } else {
            colors::TRANSPARENT.to_hsla()
        })
        .border(unit(layout::FOCUS_RING_WIDTH))
        .border_color(colors::TRANSPARENT.to_hsla())
        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
        .keyboard_control()
        .on_click(on_click)
        .child(
            div()
                .flex()
                .items_center()
                .gap(unit(8.0))
                .child(
                    div()
                        .debug_selector(move || icon_selector.clone())
                        .flex()
                        .items_center()
                        .child(
                            svg()
                                .path(icon.asset_path())
                                .size(unit(16.0))
                                .text_color(fg),
                        ),
                )
                .child(
                    div()
                        .debug_selector(move || label_selector.clone())
                        .text_size(unit(13.0))
                        .text_color(fg)
                        .child(label),
                ),
        );

    if let Some(hint_text) = hint {
        let hint_selector = format!("nav-hint-{id}-{hint_text}");
        row = row.child(
            div()
                .debug_selector(move || hint_selector.clone())
                .text_size(unit(11.0))
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child(hint_text),
        );
    }

    row
}

fn render_sync_row(
    sync: &SyncBadge,
    pulse: &Entity<PulseRing>,
    focus_handle: &FocusHandle,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    let (dot_color, text) = match sync {
        SyncBadge::NotSetUp => (colors::IDLE.to_hsla(), "Sync not set up".to_owned()),
        SyncBadge::Clean { label } => (colors::SUCCESS.to_hsla(), label.clone()),
        SyncBadge::LocalChanges { label }
        | SyncBadge::Ahead { label }
        | SyncBadge::Behind { label }
        | SyncBadge::Diverged { label } => (colors::ACCENT.to_hsla(), label.clone()),
        SyncBadge::Unknown { label } => (colors::IDLE.to_hsla(), label.clone()),
        SyncBadge::Syncing => (colors::SUCCESS.to_hsla(), "Syncing…".to_owned()),
        SyncBadge::Conflict { label } => (colors::DANGER.to_hsla(), label.clone()),
        SyncBadge::RemoteUnreachable { .. } => {
            (colors::WARNING.to_hsla(), "Remote not reachable".to_owned())
        }
        SyncBadge::Error { .. } => (colors::DANGER.to_hsla(), "Sync failed".to_owned()),
    };

    let dot: gpui::AnyElement = if matches!(sync, SyncBadge::Syncing) {
        pulse.clone().into_any_element()
    } else {
        div()
            .size(unit(6.0))
            .rounded_full()
            .bg(dot_color)
            .into_any_element()
    };

    let mut row = div()
        .id("nav-sync-row")
        .debug_selector(|| "nav-sync-row".into())
        .track_focus(focus_handle)
        .h(unit(layout::FOOTER_ROW_HEIGHT))
        .px(unit(10.0))
        .rounded(unit(layout::ROW_RADIUS))
        .flex()
        .items_center()
        .gap(unit(8.0))
        .cursor_pointer()
        .border(unit(layout::FOCUS_RING_WIDTH))
        .border_color(colors::TRANSPARENT.to_hsla())
        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
        .keyboard_control()
        .on_click(on_click)
        .child(dot)
        .child(
            div()
                .text_size(unit(12.0))
                .text_color(colors::TEXT_2.to_hsla())
                .child(text),
        );

    if let SyncBadge::RemoteUnreachable { reason } = sync {
        row = row.tooltip(sync_tooltip(SharedString::from(reason.clone())));
    }
    if let SyncBadge::Error { message } = sync {
        row = row.tooltip(sync_tooltip(SharedString::from(message.clone())));
    }

    row
}

#[cfg(test)]
mod tests {
    use super::shortcut_label;

    #[test]
    fn shortcuts_use_command_on_macos_and_ctrl_elsewhere() {
        assert_eq!(shortcut_label("N", true), "⌘N");
        assert_eq!(shortcut_label("K", true), "⌘K");
        assert_eq!(shortcut_label("N", false), "Ctrl+N");
        assert_eq!(shortcut_label("K", false), "Ctrl+K");
    }

    #[test]
    fn daemon_count_label_pluralizes() {
        assert_eq!(super::daemon_count_label(1), "1 DAEMON");
        assert_eq!(super::daemon_count_label(2), "2 DAEMONS");
    }
}
