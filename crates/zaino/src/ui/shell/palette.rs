//! Command palette overlay (`DESIGN.md` §4.11, §5.2).

use std::time::{Duration, Instant};

use gpui::{
    BoxShadow, Context, EntityId, FocusHandle, Hsla, InteractiveElement as _, IntoElement,
    Keystroke, MouseButton, ParentElement as _, Render, Stateful, StatefulInteractiveElement as _,
    Styled as _, WeakEntity, Window, div, point, px,
};

use super::ZainoShell;
use super::workspaces::session_title;
use crate::model::{AgentConfigMode, SidebarItem};
use crate::motion::Tween;
use crate::theme::colors;
use crate::ui::text_input::{is_text_keystroke, local_text_field};

const MAX_RESULTS: usize = 7;
const PALETTE_WIDTH: f32 = 540.0;
const PALETTE_TOP: f32 = 110.0;
const ROW_HEIGHT: f32 = 36.0;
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
    ToggleDrawer,
    OpenSession(String),
}

#[derive(Clone, Debug)]
struct PaletteEntry {
    title: String,
    category: String,
    action: PaletteAction,
}

pub(super) struct CommandPalette {
    open: bool,
    query: String,
    selected: usize,
    pub(super) focus: FocusHandle,
    return_focus: Option<FocusHandle>,
    focus_pending: bool,
    rise: Tween,
    scrim: Tween,
    view: Option<EntityId>,
}

pub(super) struct PaletteView {
    owner: WeakEntity<ZainoShell>,
}

impl PaletteView {
    pub(super) fn new(owner: WeakEntity<ZainoShell>) -> Self {
        Self { owner }
    }
}

impl Render for PaletteView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = cx.background_executor().now();
        let overlay = self
            .owner
            .update(cx, |shell, cx| shell.render_palette(window, cx, now))
            .ok()
            .flatten();
        div().relative().size_full().children(overlay)
    }
}

impl CommandPalette {
    pub(super) fn new(reduce_motion: bool, cx: &mut Context<ZainoShell>) -> Self {
        Self {
            open: false,
            query: String::new(),
            selected: 0,
            focus: cx.focus_handle().tab_stop(true),
            return_focus: None,
            focus_pending: false,
            rise: Tween::settled(1.0, RISE_DURATION, reduce_motion),
            scrim: Tween::settled(1.0, SCRIM_DURATION, reduce_motion),
            view: None,
        }
    }

    pub(super) fn set_view(&mut self, view: EntityId) {
        self.view = Some(view);
    }

    fn notify(&self, cx: &mut Context<ZainoShell>) {
        if let Some(view) = self.view {
            gpui::App::notify(cx, view);
        } else {
            cx.notify();
        }
    }

    pub(super) fn notify_if_open(&self, cx: &mut Context<ZainoShell>) {
        if self.open {
            self.notify(cx);
        }
    }

    pub(super) fn is_open(&self) -> bool {
        self.open
    }

    pub(super) fn set_reduce_motion(&mut self, reduce_motion: bool) {
        self.rise.set_reduce_motion(reduce_motion);
        self.scrim.set_reduce_motion(reduce_motion);
    }

    fn open(&mut self, reduce_motion: bool, window: &mut Window, cx: &mut Context<ZainoShell>) {
        let now = cx.background_executor().now();
        self.open = true;
        self.query.clear();
        self.selected = 0;
        self.return_focus = window.focused(cx);
        self.focus_pending = true;
        self.rise = Tween::settled(0.0, RISE_DURATION, reduce_motion);
        self.rise.retarget_at(1.0, now);
        self.scrim = Tween::settled(0.0, SCRIM_DURATION, reduce_motion);
        self.scrim.retarget_at(1.0, now);
        window.focus(&self.focus, cx);
        self.notify(cx);
    }

    pub(super) fn close(
        &mut self,
        window: &mut Window,
        root_focus: &FocusHandle,
        cx: &mut Context<ZainoShell>,
    ) {
        if !self.open {
            return;
        }
        self.open = false;
        self.focus_pending = false;
        self.query.clear();
        self.selected = 0;
        if let Some(prev) = self.return_focus.take() {
            window.focus(&prev, cx);
            if window.focused(cx).is_none() {
                window.focus(root_focus, cx);
            }
        } else {
            window.focus(root_focus, cx);
        }
        self.notify(cx);
    }
}

impl ZainoShell {
    pub(super) fn toggle_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_open() {
            let root = self.root_focus.clone();
            self.palette.close(window, &root, cx);
        } else {
            self.context_menu.close(window, cx);
            self.palette.open(cx.reduce_motion(), window, cx);
        }
    }

    pub(super) fn handle_palette_key(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.palette.is_open() {
            return false;
        }
        let entries = self.palette_entries();
        match keystroke.key.as_str() {
            "escape" => {
                let root = self.root_focus.clone();
                self.palette.close(window, &root, cx);
                cx.stop_propagation();
                true
            }
            "up" => {
                if !entries.is_empty() {
                    self.palette.selected = if self.palette.selected == 0 {
                        entries.len() - 1
                    } else {
                        self.palette.selected - 1
                    };
                    self.palette.notify(cx);
                }
                cx.stop_propagation();
                true
            }
            "down" => {
                if !entries.is_empty() {
                    self.palette.selected = (self.palette.selected + 1) % entries.len();
                    self.palette.notify(cx);
                }
                cx.stop_propagation();
                true
            }
            "enter" => {
                if let Some(entry) = entries.get(self.palette.selected).cloned() {
                    let root = self.root_focus.clone();
                    self.palette.close(window, &root, cx);
                    self.run_palette_action(entry.action, window, cx);
                }
                cx.stop_propagation();
                true
            }
            _ => {
                // On Windows, text_from_key_down returns None so WM_CHAR / InputHandler
                // delivers printable text; stopping propagation here would drop it.
                if !is_text_keystroke(keystroke) {
                    cx.stop_propagation();
                }
                true
            }
        }
    }

    fn palette_entries(&self) -> Vec<PaletteEntry> {
        let mut all = vec![
            PaletteEntry {
                title: "New session".into(),
                category: "Action".into(),
                action: PaletteAction::NewSession,
            },
            PaletteEntry {
                title: "Agent config".into(),
                category: "Action".into(),
                action: PaletteAction::AgentConfig,
            },
            PaletteEntry {
                title: "Effective config".into(),
                category: "Action".into(),
                action: PaletteAction::EffectiveConfig,
            },
            PaletteEntry {
                title: "Skill packages".into(),
                category: "Action".into(),
                action: PaletteAction::SkillPackages,
            },
            PaletteEntry {
                title: "Lineups".into(),
                category: "Action".into(),
                action: PaletteAction::Lineups,
            },
            PaletteEntry {
                title: "Settings".into(),
                category: "Action".into(),
                action: PaletteAction::Settings,
            },
            PaletteEntry {
                title: "Toggle drawer".into(),
                category: "Action".into(),
                action: PaletteAction::ToggleDrawer,
            },
        ];

        for workspace in self.workspace_shell.model.workspaces() {
            for session in self.workspace_shell.model.sessions_in(&workspace.id) {
                all.push(PaletteEntry {
                    title: session_title(session),
                    category: workspace.name.clone(),
                    action: PaletteAction::OpenSession(session.id.clone()),
                });
            }
        }

        let needle = self.palette.query.trim().to_lowercase();
        if needle.is_empty() {
            all.truncate(MAX_RESULTS);
            return all;
        }
        all.into_iter()
            .filter(|entry| {
                entry.title.to_lowercase().contains(&needle)
                    || entry.category.to_lowercase().contains(&needle)
                    || match &entry.action {
                        PaletteAction::OpenSession(id) => id.to_lowercase().contains(&needle),
                        _ => false,
                    }
            })
            .take(MAX_RESULTS)
            .collect()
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
            PaletteAction::ToggleDrawer => self.toggle_panel(cx),
            PaletteAction::OpenSession(id) => {
                self.change_workspace_tabs(cx, |model| model.open_session(&id, false));
            }
        }
    }

    pub(super) fn render_palette(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        now: Instant,
    ) -> Option<Stateful<gpui::Div>> {
        if !self.palette.is_open() {
            return None;
        }
        crate::ui::count_render!(crate::ui::redraw_budget::View::Palette);
        if self.palette.focus_pending {
            self.palette.focus_pending = false;
            cx.on_next_frame(window, |shell, window, cx| {
                if shell.palette.is_open() {
                    window.focus(&shell.palette.focus, cx);
                    shell.palette.notify(cx);
                }
            });
        }
        self.palette.set_reduce_motion(cx.reduce_motion());
        let rise_progress = self.palette.rise.value_at(now);
        let scrim_progress = self.palette.scrim.value_at(now);
        if self.palette.rise.active_at(now) || self.palette.scrim.active_at(now) {
            window.request_animation_frame();
        }
        let top_offset = PALETTE_TOP + (1.0 - rise_progress) * RISE_DISTANCE;

        let entries = self.palette_entries();
        let selected = if entries.is_empty() {
            0
        } else {
            self.palette.selected.min(entries.len() - 1)
        };
        let shell_entity = cx.entity();
        let view_id = self.palette_view.entity_id();
        let input = local_text_field(
            div()
                .id("palette-input")
                .debug_selector(|| "palette-input".into())
                .track_focus(&self.palette.focus)
                .w_full()
                .h(crate::theme::unit(44.0))
                .px(crate::theme::unit(16.0))
                .flex()
                .items_center()
                .text_size(crate::theme::unit(14.0))
                .text_color(colors::TEXT.to_hsla())
                .border_b_1()
                .border_color(colors::BORDER_FAINT.to_hsla()),
            &self.palette.query,
            "Type a command or search sessions…",
            &self.palette.focus,
            window,
            cx,
            move |cx| gpui::App::notify(cx, view_id),
            move |text, _, cx| {
                let text = text.to_owned();
                shell_entity.update(cx, |shell, _| {
                    text.clone_into(&mut shell.palette.query);
                    shell.palette.selected = 0;
                });
                gpui::App::notify(cx, view_id);
            },
        );

        let mut list = div()
            .py(crate::theme::unit(6.0))
            .px(crate::theme::unit(6.0))
            .flex()
            .flex_col();
        if entries.is_empty() {
            list = list.child(
                div()
                    .h(crate::theme::unit(ROW_HEIGHT))
                    .px(crate::theme::unit(10.0))
                    .flex()
                    .items_center()
                    .text_size(crate::theme::unit(12.5))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child("No matching commands or sessions"),
            );
        } else {
            for (idx, entry) in entries.into_iter().enumerate() {
                let is_selected = idx == selected;
                let action = entry.action;
                list = list.child(
                    div()
                        .id(("palette-item", idx))
                        .debug_selector(move || format!("palette-item-{idx}"))
                        .h(crate::theme::unit(ROW_HEIGHT))
                        .px(crate::theme::unit(10.0))
                        .rounded(crate::theme::unit(8.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(crate::theme::unit(12.0))
                        .cursor_pointer()
                        .bg(if is_selected {
                            colors::BG_SELECTED
                        } else {
                            colors::TRANSPARENT
                        }
                        .to_hsla())
                        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                        .on_click(cx.listener(move |shell, _, window, cx| {
                            let root = shell.root_focus.clone();
                            shell.palette.close(window, &root, cx);
                            shell.run_palette_action(action.clone(), window, cx);
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(crate::theme::unit(13.0))
                                .text_color(
                                    if is_selected {
                                        colors::TEXT
                                    } else {
                                        colors::TEXT_2
                                    }
                                    .to_hsla(),
                                )
                                .child(entry.title),
                        )
                        .child(
                            div()
                                .text_size(crate::theme::unit(11.0))
                                .text_color(colors::TEXT_MUTED.to_hsla())
                                .child(entry.category),
                        ),
                );
            }
        }

        let card = div()
            .id("palette-card")
            .w(crate::theme::unit(PALETTE_WIDTH))
            .mt(crate::theme::unit(top_offset))
            .opacity(rise_progress)
            .rounded(crate::theme::unit(14.0))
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
                offset: point(
                    px(0.0),
                    crate::theme::unit(30.).to_pixels(window.rem_size()),
                ),
                blur_radius: crate::theme::unit(70.).to_pixels(window.rem_size()),
                spread_radius: px(0.0),
                inset: false,
            }])
            .overflow_hidden()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            )
            .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
            .child(input)
            .child(list);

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
                .on_click(cx.listener(|shell, _, window, cx| {
                    let root = shell.root_focus.clone();
                    shell.palette.close(window, &root, cx);
                }))
                .child(card),
        )
    }
}
