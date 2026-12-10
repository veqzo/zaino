//! Phase 1 fixed 244px sidebar (`DESIGN.md` §4.1, §15.1, §15.3).

use gpui::{
    Context, Div, Entity, FocusHandle, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, px, svg,
};

use crate::assets::IconName;
use crate::model::{NavRoute, ShellState, SidebarItem, SyncBadge};
use crate::theme::{colors, layout};
use crate::ui::sync_row::{SyncPulseRing, sync_tooltip};

/// Focus handles for keyboard navigation (`↑` / `↓` / `Enter` / `Esc`) across sidebar rows.
pub(crate) struct SidebarFocus {
    /// Agent config row focus handle.
    pub agent_config: FocusHandle,
    /// Skill packages row focus handle.
    pub skill_packages: FocusHandle,
    /// Sync row focus handle.
    pub sync_row: FocusHandle,
    /// Settings row focus handle.
    pub settings: FocusHandle,
}

impl SidebarFocus {
    /// Allocates focus handles for all four Phase 1 sidebar items.
    pub fn new(cx: &mut Context<crate::ui::ZainoShell>) -> Self {
        Self {
            agent_config: cx.focus_handle(),
            skill_packages: cx.focus_handle(),
            sync_row: cx.focus_handle(),
            settings: cx.focus_handle(),
        }
    }

    /// Returns the [`FocusHandle`] for a given [`SidebarItem`].
    pub const fn handle(&self, item: SidebarItem) -> &FocusHandle {
        match item {
            SidebarItem::AgentConfig => &self.agent_config,
            SidebarItem::SkillPackages => &self.skill_packages,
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

/// Renders the fixed 244px Phase 1 sidebar (`DESIGN.md` §15.1).
pub(crate) fn render_sidebar<V: 'static>(
    state: &ShellState,
    focus: &SidebarFocus,
    daemon_connected: bool,
    pulse: &Entity<SyncPulseRing>,
    window: &Window,
    cx: &mut Context<V>,
    on_activate: impl Fn(&mut V, SidebarItem, &mut Window, &mut Context<V>) + Copy + 'static,
) -> Div {
    let brand = div()
        .px(px(8.0))
        .pb(px(12.0))
        .text_size(px(18.0))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(colors::TEXT.to_hsla())
        .child("zaino");

    let agent_active = matches!(state.route, NavRoute::AgentConfig(_));
    let packages_active = matches!(state.route, NavRoute::SkillPackages);
    let settings_active = matches!(state.route, NavRoute::Settings);

    let agent_row = render_nav_row(
        "nav-agent-config",
        "Agent config",
        state.drift_hint(),
        IconName::Implementer,
        agent_active,
        focus.handle(SidebarItem::AgentConfig),
        window,
        cx.listener(move |this, _, window, cx| {
            on_activate(this, SidebarItem::AgentConfig, window, cx);
        }),
    );

    let packages_row = render_nav_row(
        "nav-skill-packages",
        "Skill packages",
        state.update_hint(),
        IconName::Planner,
        packages_active,
        focus.handle(SidebarItem::SkillPackages),
        window,
        cx.listener(move |this, _, window, cx| {
            on_activate(this, SidebarItem::SkillPackages, window, cx);
        }),
    );

    let sync_row = render_sync_row(
        &state.sync,
        pulse,
        focus.handle(SidebarItem::SyncRow),
        window,
        cx.listener(move |this, _, window, cx| {
            on_activate(this, SidebarItem::SyncRow, window, cx);
        }),
    );

    let daemon_dot_color = if daemon_connected {
        colors::SUCCESS.to_hsla()
    } else {
        colors::IDLE.to_hsla()
    };

    let settings_row = div()
        .id("nav-settings")
        .track_focus(focus.handle(SidebarItem::Settings))
        .h(px(layout::FOOTER_ROW_HEIGHT))
        .px(px(10.0))
        .rounded(px(layout::ROW_RADIUS))
        .flex()
        .items_center()
        .justify_between()
        .cursor_pointer()
        .text_size(px(13.0))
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
        .border(px(layout::FOCUS_RING_WIDTH))
        .border_color(if focus.handle(SidebarItem::Settings).is_focused(window) {
            colors::ACCENT.to_hsla()
        } else {
            colors::TRANSPARENT.to_hsla()
        })
        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
        .on_click(cx.listener(move |this, _, window, cx| {
            on_activate(this, SidebarItem::Settings, window, cx);
        }))
        .child("Settings")
        .child(div().size(px(6.0)).rounded_full().bg(daemon_dot_color));

    div()
        .w(px(layout::SIDEBAR_WIDTH))
        .h_full()
        .flex_shrink_0()
        .pt(px(12.0))
        .px(px(10.0))
        .pb(px(10.0))
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(brand)
        .child(agent_row)
        .child(packages_row)
        .child(div().flex_1())
        .child(sync_row)
        .child(settings_row)
}

#[expect(
    clippy::too_many_arguments,
    reason = "sidebar nav row helper groups id, label, optional hint, icon, active/focus state, and click handler"
)]
fn render_nav_row(
    id: &'static str,
    label: &'static str,
    hint: Option<String>,
    icon: IconName,
    active: bool,
    focus_handle: &FocusHandle,
    window: &Window,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    let focused = focus_handle.is_focused(window);
    let mut row = div()
        .id(id)
        .track_focus(focus_handle)
        .h(px(layout::NAV_ROW_HEIGHT))
        .px(px(10.0))
        .rounded(px(layout::ROW_RADIUS))
        .flex()
        .items_center()
        .justify_between()
        .cursor_pointer()
        .bg(if active {
            colors::BG_HOVER.to_hsla()
        } else {
            colors::TRANSPARENT.to_hsla()
        })
        .border(px(layout::FOCUS_RING_WIDTH))
        .border_color(if focused {
            colors::ACCENT.to_hsla()
        } else {
            colors::TRANSPARENT.to_hsla()
        })
        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
        .on_click(on_click)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    svg()
                        .path(icon.asset_path())
                        .size(px(16.0))
                        .text_color(if active {
                            colors::TEXT.to_hsla()
                        } else {
                            colors::TEXT_2.to_hsla()
                        }),
                )
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(if active {
                            colors::TEXT.to_hsla()
                        } else {
                            colors::TEXT_2.to_hsla()
                        })
                        .child(label),
                ),
        );

    if let Some(hint_text) = hint {
        row = row.child(
            div()
                .text_size(px(11.0))
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child(hint_text),
        );
    }

    row
}

fn render_sync_row(
    sync: &SyncBadge,
    pulse: &Entity<SyncPulseRing>,
    focus_handle: &FocusHandle,
    window: &Window,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    let (dot_color, text) = match sync {
        SyncBadge::NotSetUp => (colors::IDLE.to_hsla(), "Sync not set up".to_owned()),
        SyncBadge::Clean { label } => (colors::SUCCESS.to_hsla(), label.clone()),
        SyncBadge::LocalChanges { label } => (colors::ACCENT.to_hsla(), label.clone()),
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
            .size(px(6.0))
            .rounded_full()
            .bg(dot_color)
            .into_any_element()
    };

    let focused = focus_handle.is_focused(window);
    let mut row = div()
        .id("nav-sync-row")
        .track_focus(focus_handle)
        .h(px(layout::FOOTER_ROW_HEIGHT))
        .px(px(10.0))
        .rounded(px(layout::ROW_RADIUS))
        .flex()
        .items_center()
        .gap(px(8.0))
        .cursor_pointer()
        .border(px(layout::FOCUS_RING_WIDTH))
        .border_color(if focused {
            colors::ACCENT.to_hsla()
        } else {
            colors::TRANSPARENT.to_hsla()
        })
        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
        .on_click(on_click)
        .child(dot)
        .child(
            div()
                .text_size(px(12.0))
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
