//! Command palette overlay (`DESIGN.md` §4.11, §5.2).

use std::sync::Arc;
use std::time::Duration;

use gpui::{
    BoxShadow, Context, Div, Entity, FocusHandle, Hsla, InteractiveElement as _, IntoElement,
    Keystroke, MouseButton, ParentElement as _, Render, ScrollHandle, Stateful,
    StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window, div, point, px,
};

use super::{ZainoShell, session_status};
use crate::model::progress::{now_epoch_ms, relative_time};
use crate::model::workspaces::Workspaces;
use crate::model::{AgentConfigMode, SidebarItem};
use crate::motion::Tween;
use crate::theme::{ColorToken, colors, unit};
use crate::ui::components::icon;
use crate::ui::scrollbar;
use crate::ui::text_input::{is_text_keystroke, text_field};

use entries::{PaletteAction, PaletteEntry, PaletteGroup, child_index};

mod entries;

const PALETTE_WIDTH: f32 = 540.0;
const PALETTE_RADIUS: f32 = 14.0;
const PALETTE_TOP: f32 = 110.0;
const ROW_HEIGHT: f32 = 36.0;
const GROUP_HEADER_HEIGHT: f32 = 28.0;
const RISE_DISTANCE: f32 = 10.0;
const RISE_DURATION: Duration = Duration::from_millis(150);
const SCRIM_DURATION: Duration = Duration::from_millis(120);

pub(super) struct PaletteView {
    shell: WeakEntity<ZainoShell>,
    models: Vec<Entity<Arc<Workspaces>>>,
    observations: Vec<Subscription>,
    open: bool,
    query: String,
    selected: usize,
    selected_action: Option<PaletteAction>,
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
            selected_action: None,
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
        self.selected_action = None;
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
        self.selected_action = None;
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

    fn resolve_selected(&mut self, entries: &[PaletteEntry]) -> usize {
        let index = self
            .selected_action
            .as_ref()
            .and_then(|action| entries.iter().position(|entry| &entry.action == action))
            .unwrap_or_else(|| self.selected.min(entries.len().saturating_sub(1)));
        self.select(entries, index);
        index
    }

    fn select(&mut self, entries: &[PaletteEntry], index: usize) {
        self.selected = index;
        self.selected_action = entries.get(index).map(|entry| entry.action.clone());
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
                    let current = self.resolve_selected(&entries);
                    let next = current.checked_sub(1).unwrap_or(entries.len() - 1);
                    self.select(&entries, next);
                    self.scroll.scroll_to_item(child_index(&entries, next));
                    cx.notify();
                }
                Key::Handled
            }
            "down" => {
                if !entries.is_empty() {
                    let current = self.resolve_selected(&entries);
                    let next = (current + 1) % entries.len();
                    self.select(&entries, next);
                    self.scroll.scroll_to_item(child_index(&entries, next));
                    cx.notify();
                }
                Key::Handled
            }
            "enter" => {
                let selected = self.resolve_selected(&entries);
                entries
                    .get(selected)
                    .map_or(Key::Handled, |entry| Key::Run(entry.action.clone()))
            }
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

impl PaletteView {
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
                .rounded_t(unit(PALETTE_RADIUS))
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
                    view.selected_action = None;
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
        let title = if let Some(name) = entry.icon {
            let selector = format!("palette-action-icon-{}", entry.title);
            div()
                .flex()
                .items_center()
                .gap(unit(8.0))
                .min_w(px(0.0))
                .child(
                    icon(name, colors::TEXT_2)
                        .debug_selector(move || selector.clone())
                        .size(unit(14.0)),
                )
                .child(title)
        } else {
            title
        };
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
        let selected = self.resolve_selected(&entries);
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
            .debug_selector(|| "palette-card".into())
            .w(unit(PALETTE_WIDTH))
            .mt(unit(top_offset))
            .opacity(rise_progress)
            .rounded(unit(PALETTE_RADIUS))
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
