//! Command palette overlay (`DESIGN.md` §4.11, §5.2).

use std::sync::Arc;
use std::time::Duration;

use gpui::{
    App, BoxShadow, Context, Div, Entity, FocusHandle, Hsla, InteractiveElement as _, IntoElement,
    Keystroke, MouseButton, ParentElement as _, Render, ScrollHandle, Stateful,
    StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window, div, point, px,
};
use zaino_protocol::SessionStateKind;

use super::workspaces::session_title;
use super::{ZainoShell, session_status};
use crate::model::progress::{now_epoch_ms, relative_time};
use crate::model::workspaces::Workspaces;
use crate::model::{AgentConfigMode, SidebarItem};
use crate::motion::Tween;
use crate::theme::{ColorToken, colors, unit};
use crate::ui::scrollbar;
use crate::ui::sidebar::shortcut_label;
use crate::ui::text_input::{is_text_keystroke, text_field};

const MAX_RESULTS: usize = 7;
const RECENT_LIMIT: usize = 5;
const PALETTE_WIDTH: f32 = 540.0;
const PALETTE_TOP: f32 = 110.0;
const ROW_HEIGHT: f32 = 36.0;
const GROUP_HEADER_HEIGHT: f32 = 28.0;
const RISE_DISTANCE: f32 = 10.0;
const RISE_DURATION: Duration = Duration::from_millis(150);
const SCRIM_DURATION: Duration = Duration::from_millis(120);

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
enum PaletteGroup {
    NeedsYou,
    Recent,
    Actions,
}

impl PaletteGroup {
    fn header(self) -> &'static str {
        match self {
            Self::NeedsYou => "NEEDS YOU",
            Self::Recent => "RECENT",
            Self::Actions => "ACTIONS",
        }
    }

    fn selector_slug(self) -> &'static str {
        match self {
            Self::NeedsYou => "needs-you",
            Self::Recent => "recent",
            Self::Actions => "actions",
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct SessionMeta {
    state: SessionStateKind,
    updated_at_ms: u64,
}

#[derive(Clone, Debug)]
struct PaletteEntry {
    title: String,
    category: String,
    action: PaletteAction,
    group: Option<PaletteGroup>,
    shortcut: Option<String>,
    session: Option<SessionMeta>,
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

pub(super) struct PaletteView {
    shell: WeakEntity<ZainoShell>,
    models: Vec<Entity<Arc<Workspaces>>>,
    observations: Vec<Subscription>,
    open: bool,
    query: String,
    selected: usize,
    pub(super) focus: FocusHandle,
    return_focus: Option<FocusHandle>,
    focus_pending: bool,
    rise: Tween,
    scrim: Tween,
    scroll: ScrollHandle,
}

/// What a key did in the palette.
enum Key {
    NotOpen,
    Close,
    Handled,
    Run(PaletteAction),
    /// A key that the text field receives from the platform.
    Text,
}

impl PaletteView {
    pub(super) fn new(
        shell: WeakEntity<ZainoShell>,
        reduce_motion: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            shell,
            models: Vec::new(),
            observations: Vec::new(),
            open: false,
            query: String::new(),
            selected: 0,
            focus: cx.focus_handle().tab_stop(true),
            return_focus: None,
            focus_pending: false,
            rise: Tween::settled(1.0, RISE_DURATION, reduce_motion),
            scrim: Tween::settled(1.0, SCRIM_DURATION, reduce_motion),
            scroll: ScrollHandle::new(),
        }
    }

    /// The open palette follows the Sessions of every Daemon that it lists.
    pub(super) fn attach_models(
        &mut self,
        models: &[Entity<Arc<Workspaces>>],
        cx: &mut Context<Self>,
    ) {
        self.models = models.to_vec();
        self.observations = models
            .iter()
            .map(|model| {
                cx.observe(model, |view, _, cx| {
                    if view.open {
                        cx.notify();
                    }
                })
            })
            .collect();
    }

    pub(super) fn is_open(&self) -> bool {
        self.open
    }

    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let reduce_motion = cx.reduce_motion();
        self.open = true;
        self.query.clear();
        self.selected = 0;
        self.scroll = ScrollHandle::new();
        self.return_focus = window.focused(cx);
        self.focus_pending = true;
        self.rise = Tween::settled(0.0, RISE_DURATION, reduce_motion);
        self.rise.retarget_at(1.0, now);
        self.scrim = Tween::settled(0.0, SCRIM_DURATION, reduce_motion);
        self.scrim.retarget_at(1.0, now);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, root_focus: &FocusHandle, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        self.open = false;
        self.focus_pending = false;
        self.query.clear();
        self.selected = 0;
        self.scroll = ScrollHandle::new();
        if let Some(prev) = self.return_focus.take() {
            window.focus(&prev, cx);
            if window.focused(cx).is_none() {
                window.focus(root_focus, cx);
            }
        } else {
            window.focus(root_focus, cx);
        }
        cx.notify();
    }

    fn key(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) -> Key {
        if !self.open {
            return Key::NotOpen;
        }
        let entries = self.entries(cx);
        match keystroke.key.as_str() {
            "escape" => Key::Close,
            "up" => {
                if !entries.is_empty() {
                    self.selected = self.selected.checked_sub(1).unwrap_or(entries.len() - 1);
                    self.scroll
                        .scroll_to_item(child_index(&entries, self.selected));
                    cx.notify();
                }
                Key::Handled
            }
            "down" => {
                if !entries.is_empty() {
                    self.selected = (self.selected + 1) % entries.len();
                    self.scroll
                        .scroll_to_item(child_index(&entries, self.selected));
                    cx.notify();
                }
                Key::Handled
            }
            "enter" => entries
                .get(self.selected)
                .map_or(Key::Handled, |entry| Key::Run(entry.action.clone())),
            _ if is_text_keystroke(keystroke) => Key::Text,
            _ => Key::Handled,
        }
    }
}

impl ZainoShell {
    pub(super) fn sync_palette_models(&mut self, cx: &mut Context<Self>) {
        let own = self.workspace_shell.model.entity.clone();
        let models = if let Some(connections) = super::daemons::connections_of(self, cx) {
            let current = cx.entity();
            connections.read(cx).palette_models(&current, own, cx)
        } else {
            own.into_iter().collect()
        };
        self.palette_view
            .update(cx, |palette, cx| palette.attach_models(&models, cx));
    }

    pub(super) fn toggle_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette_view.read(cx).is_open() {
            self.close_palette(window, cx);
        } else {
            self.close_context_menu(window, cx);
            self.palette_view
                .update(cx, |palette, cx| palette.open(window, cx));
        }
    }

    pub(super) fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let root = self.root_focus.clone();
        self.palette_view
            .update(cx, |palette, cx| palette.close(window, &root, cx));
    }

    pub(super) fn handle_palette_key(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match self
            .palette_view
            .update(cx, |palette, cx| palette.key(keystroke, cx))
        {
            Key::NotOpen => return false,
            // On Windows, text_from_key_down returns None so WM_CHAR / InputHandler
            // delivers printable text; stopping propagation here would drop it.
            Key::Text => return true,
            Key::Handled => {}
            Key::Close => self.close_palette(window, cx),
            Key::Run(action) => {
                self.close_palette(window, cx);
                self.run_palette_action(action, window, cx);
            }
        }
        cx.stop_propagation();
        true
    }

    fn run_palette_action(
        &mut self,
        action: PaletteAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            PaletteAction::NewSession => self.open_new_session_tab(cx),
            PaletteAction::AgentConfig => self.set_agent_config_mode(AgentConfigMode::Files, cx),
            PaletteAction::EffectiveConfig => {
                self.set_agent_config_mode(AgentConfigMode::Effective, cx);
            }
            PaletteAction::SkillPackages => {
                self.activate_sidebar(SidebarItem::SkillPackages, window, cx);
            }
            PaletteAction::Lineups => self.activate_sidebar(SidebarItem::Lineups, window, cx),
            PaletteAction::Settings => self.activate_sidebar(SidebarItem::Settings, window, cx),
            PaletteAction::TogglePanel => self.toggle_panel(cx),
            PaletteAction::OpenSession { id, daemon } => {
                self.open_palette_session(&id, daemon.as_deref(), window, cx);
            }
        }
    }

    fn open_palette_session(
        &mut self,
        id: &str,
        daemon: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(connections) = super::daemons::connections_of(self, cx) else {
            self.change_workspace_tabs(cx, |model| model.open_session(id, false));
            return;
        };
        let id = id.to_owned();
        let daemon = daemon.map(str::to_owned);
        window.defer(cx, move |window, cx| {
            let target = connections.update(cx, |connections, cx| {
                connections.open_session(daemon.as_deref(), &id, cx)
            });
            if let Some(target) = target {
                let focus = target.read(cx).root_focus.clone();
                window.focus(&focus, cx);
            }
        });
    }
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

fn child_index(entries: &[PaletteEntry], selected: usize) -> usize {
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
        let action =
            |title: &str, action: PaletteAction, shortcut: Option<String>| -> PaletteEntry {
                PaletteEntry {
                    title: title.into(),
                    category: "Action".into(),
                    action,
                    group: None,
                    shortcut,
                    session: None,
                }
            };
        vec![
            action(
                "New session",
                PaletteAction::NewSession,
                Some(shortcut("N")),
            ),
            action("Agent config", PaletteAction::AgentConfig, None),
            action("Effective config", PaletteAction::EffectiveConfig, None),
            action("Skill packages", PaletteAction::SkillPackages, None),
            action("Lineups", PaletteAction::Lineups, None),
            action("Settings", PaletteAction::Settings, None),
            action(
                "Toggle panel",
                PaletteAction::TogglePanel,
                Some(shortcut("B")),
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
        }
    }

    fn entries(&self, cx: &App) -> Vec<PaletteEntry> {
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

    fn search_input(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let view = cx.entity();
        text_field(
            div()
                .id("palette-input")
                .debug_selector(|| "palette-input".into())
                .track_focus(&self.focus)
                .w_full()
                .flex_shrink_0()
                .h(unit(44.0))
                .px(unit(16.0))
                .flex()
                .items_center()
                .text_size(unit(14.0))
                .text_color(colors::TEXT.to_hsla())
                .border_b_1()
                .border_color(colors::BORDER_FAINT.to_hsla()),
            &self.query,
            "Type a command or search sessions…",
            &self.focus,
            move |text, _, cx| {
                let text = text.to_owned();
                view.update(cx, |view, cx| {
                    text.clone_into(&mut view.query);
                    view.selected = 0;
                    view.scroll = ScrollHandle::new();
                    cx.notify();
                });
            },
        )
    }

    fn title_view(index: usize, title: &str, selected: bool) -> Div {
        let selector_title = title.to_owned();
        div()
            .debug_selector(move || format!("palette-title-{index}-{selector_title}"))
            .flex_1()
            .min_w(px(0.0))
            .truncate()
            .text_size(unit(13.0))
            .text_color(
                if selected {
                    colors::TEXT
                } else {
                    colors::TEXT_2
                }
                .to_hsla(),
            )
            .child(title.to_owned())
    }

    fn workspace_view(index: usize, workspace: &str) -> Div {
        let selector_workspace = workspace.to_owned();
        div()
            .debug_selector(move || format!("palette-workspace-{index}-{selector_workspace}"))
            .flex_shrink_0()
            .text_size(unit(11.0))
            .text_color(colors::TEXT_MUTED.to_hsla())
            .child(workspace.to_owned())
    }

    fn meta_view(index: usize, meta: String, color: ColorToken) -> Div {
        let selector_meta = meta.clone();
        div()
            .debug_selector(move || format!("palette-meta-{index}-{selector_meta}"))
            .flex_shrink_0()
            .text_size(unit(11.0))
            .text_color(color.to_hsla())
            .child(meta)
    }

    fn shortcut_view(index: usize, label: &str) -> Div {
        let selector_label = label.to_owned();
        div()
            .debug_selector(move || format!("palette-shortcut-{index}"))
            .flex_shrink_0()
            .text_size(unit(11.0))
            .text_color(colors::TEXT_MUTED.to_hsla())
            .child(
                div()
                    .debug_selector(move || format!("palette-shortcut-label-{selector_label}"))
                    .child(label.to_owned()),
            )
    }

    fn group_header(group: PaletteGroup) -> Div {
        let selector = format!("palette-group-{}", group.selector_slug());
        div()
            .debug_selector(move || selector.clone())
            .h(unit(GROUP_HEADER_HEIGHT))
            .px(unit(10.0))
            .flex()
            .items_center()
            .text_size(unit(10.5))
            .text_color(colors::TEXT_MUTED.to_hsla())
            .child(group.header())
    }

    fn render_row(&self, index: usize, entry: &PaletteEntry, selected: bool) -> Stateful<Div> {
        let action = entry.action.clone();
        let shell = self.shell.clone();
        let mut row = div()
            .id(("palette-item", index))
            .debug_selector(move || format!("palette-item-{index}"))
            .h(unit(ROW_HEIGHT))
            .px(unit(10.0))
            .rounded(unit(8.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(unit(12.0))
            .cursor_pointer()
            .bg(if selected {
                colors::BG_SELECTED
            } else {
                colors::TRANSPARENT
            }
            .to_hsla())
            .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
            .on_click(move |_, window, cx| {
                drop(shell.update(cx, |shell, cx| {
                    shell.close_palette(window, cx);
                    shell.run_palette_action(action.clone(), window, cx);
                }));
            });
        let title = Self::title_view(index, &entry.title, selected);
        match entry.group {
            Some(PaletteGroup::Actions) => {
                row = row.child(title);
                if let Some(shortcut) = &entry.shortcut {
                    row = row.child(Self::shortcut_view(index, shortcut));
                }
            }
            Some(group) => {
                let Some(meta) = entry.session else {
                    return row.child(title);
                };
                let (dot, _, _) = session_status(meta.state);
                row = row.child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w(px(0.0))
                        .items_center()
                        .gap(unit(8.0))
                        .child(
                            div()
                                .size(unit(6.0))
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(dot.to_hsla()),
                        )
                        .child(title)
                        .child(Self::workspace_view(index, &entry.category)),
                );
                let right = match group {
                    PaletteGroup::NeedsYou => session_status(meta.state)
                        .1
                        .map(|tag| (tag.to_owned(), session_status(meta.state).2)),
                    PaletteGroup::Recent => Some((
                        relative_time(meta.updated_at_ms, now_epoch_ms()),
                        colors::TEXT_MUTED,
                    )),
                    PaletteGroup::Actions => None,
                };
                if let Some((text, color)) = right {
                    row = row.child(Self::meta_view(index, text, color));
                }
            }
            None => {
                row = row.child(title).child(Self::meta_view(
                    index,
                    entry.category.clone(),
                    colors::TEXT_MUTED,
                ));
            }
        }
        row
    }

    fn list(&self, entries: &[PaletteEntry], selected: usize) -> Stateful<Div> {
        let mut list = div()
            .id("palette-list")
            .debug_selector(|| "palette-list".into())
            .overflow_y_scroll()
            .py(unit(6.0))
            .px(unit(6.0))
            .flex()
            .flex_col();
        if entries.is_empty() {
            list = list.child(
                div()
                    .h(unit(ROW_HEIGHT))
                    .px(unit(10.0))
                    .flex()
                    .items_center()
                    .text_size(unit(12.5))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child("No matching commands or sessions"),
            );
            return list;
        }
        let mut previous_group = None;
        for (index, entry) in entries.iter().enumerate() {
            if let Some(group) = entry.group
                && previous_group != Some(group)
            {
                list = list.child(Self::group_header(group));
                previous_group = Some(group);
            }
            list = list.child(self.render_row(index, entry, index == selected));
        }
        list
    }

    fn focus_on_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.focus_pending {
            self.focus_pending = false;
            cx.on_next_frame(window, |view, window, cx| {
                if view.open {
                    window.focus(&view.focus, cx);
                    cx.notify();
                }
            });
        }
    }

    fn overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        if !self.open {
            return None;
        }
        crate::ui::count_render!(crate::ui::redraw_budget::View::Palette);
        self.focus_on_open(window, cx);
        let reduce_motion = cx.reduce_motion();
        self.rise.set_reduce_motion(reduce_motion);
        self.scrim.set_reduce_motion(reduce_motion);
        let now = cx.background_executor().now();
        let rise_progress = self.rise.value_at(now);
        let scrim_progress = self.scrim.value_at(now);
        if self.rise.active_at(now) || self.scrim.active_at(now) {
            crate::ui::next_motion_frame(window);
        }
        let top_offset = PALETTE_TOP + (1.0 - rise_progress) * RISE_DISTANCE;

        let entries = self.entries(cx);
        let selected = if entries.is_empty() {
            0
        } else {
            self.selected.min(entries.len() - 1)
        };
        let input = self.search_input(cx);
        let rem = window.rem_size();
        let top = unit(top_offset).to_pixels(rem);
        let bottom_margin = unit(16.0).to_pixels(rem);
        let input_height = unit(44.0).to_pixels(rem);
        let card_max = (window.viewport_size().height - top - bottom_margin).max(px(0.0));
        let list_max = (card_max - input_height).max(px(0.0));
        let list = self.list(&entries, selected).max_h(list_max);

        let card = div()
            .id("palette-card")
            .w(unit(PALETTE_WIDTH))
            .mt(unit(top_offset))
            .opacity(rise_progress)
            .rounded(unit(14.0))
            .border_1()
            .border_color(colors::BORDER_POPOVER.to_hsla())
            .bg(colors::BG_RAISED.to_hsla())
            .shadow(vec![BoxShadow {
                color: Hsla {
                    h: 0.0,
                    s: 0.0,
                    l: 0.0,
                    a: 0.65,
                },
                offset: point(px(0.0), unit(30.).to_pixels(window.rem_size())),
                blur_radius: unit(70.).to_pixels(window.rem_size()),
                spread_radius: px(0.0),
                inset: false,
            }])
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(input)
            .child(scrollbar::scrolled_with(
                "palette-list",
                self.scroll.clone(),
                list,
            ));

        let shell = self.shell.clone();
        Some(
            div()
                .id("palette-overlay")
                .debug_selector(|| "palette-overlay".into())
                .absolute()
                .inset_0()
                .bg(Hsla {
                    h: 0.0,
                    s: 0.0,
                    l: 0.0,
                    a: 0.70 * scrim_progress,
                })
                .flex()
                .flex_col()
                .items_center()
                .on_click(move |_, window, cx| {
                    drop(shell.update(cx, |shell, cx| shell.close_palette(window, cx)));
                })
                .child(card),
        )
    }
}

impl Render for PaletteView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let overlay = self.overlay(window, cx);
        div().relative().size_full().children(overlay)
    }
}
