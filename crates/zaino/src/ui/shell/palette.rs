//! Command palette overlay (`DESIGN.md` §4.11, §5.2).

use std::sync::Arc;
use std::time::Duration;

use gpui::{
    BoxShadow, Context, Entity, FocusHandle, Hsla, InteractiveElement as _, IntoElement, Keystroke,
    MouseButton, ParentElement as _, Render, Stateful, StatefulInteractiveElement as _,
    Styled as _, Subscription, WeakEntity, Window, div, point, px,
};

use super::ZainoShell;
use super::workspaces::session_title;
use crate::model::workspaces::Workspaces;
use crate::model::{AgentConfigMode, SidebarItem};
use crate::motion::Tween;
use crate::theme::colors;
use crate::ui::text_input::{is_text_keystroke, text_field};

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

pub(super) struct PaletteView {
    shell: WeakEntity<ZainoShell>,
    workspaces: Option<Entity<Arc<Workspaces>>>,
    observation: Option<Subscription>,
    open: bool,
    query: String,
    selected: usize,
    pub(super) focus: FocusHandle,
    return_focus: Option<FocusHandle>,
    focus_pending: bool,
    rise: Tween,
    scrim: Tween,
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
            workspaces: None,
            observation: None,
            open: false,
            query: String::new(),
            selected: 0,
            focus: cx.focus_handle().tab_stop(true),
            return_focus: None,
            focus_pending: false,
            rise: Tween::settled(1.0, RISE_DURATION, reduce_motion),
            scrim: Tween::settled(1.0, SCRIM_DURATION, reduce_motion),
        }
    }

    /// The open palette follows the Sessions that it lists.
    pub(super) fn attach(&mut self, workspaces: &Entity<Arc<Workspaces>>, cx: &mut Context<Self>) {
        self.workspaces = Some(workspaces.clone());
        self.observation = Some(cx.observe(workspaces, |view, _, cx| {
            if view.open {
                cx.notify();
            }
        }));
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
                    cx.notify();
                }
                Key::Handled
            }
            "down" => {
                if !entries.is_empty() {
                    self.selected = (self.selected + 1) % entries.len();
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
            PaletteAction::ToggleDrawer => self.toggle_panel(cx),
            PaletteAction::OpenSession(id) => {
                self.change_workspace_tabs(cx, |model| model.open_session(&id, false));
            }
        }
    }
}

impl PaletteView {
    fn entries(&self, cx: &gpui::App) -> Vec<PaletteEntry> {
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

        if let Some(model) = &self.workspaces {
            let model = model.read(cx);
            for workspace in model.workspaces() {
                for session in model.sessions_in(&workspace.id) {
                    all.push(PaletteEntry {
                        title: session_title(session),
                        category: workspace.name.clone(),
                        action: PaletteAction::OpenSession(session.id.clone()),
                    });
                }
            }
        }

        let needle = self.query.trim().to_lowercase();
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

    fn search_input(&self, cx: &mut Context<Self>) -> Stateful<gpui::Div> {
        let view = cx.entity();
        text_field(
            div()
                .id("palette-input")
                .debug_selector(|| "palette-input".into())
                .track_focus(&self.focus)
                .w_full()
                .h(crate::theme::unit(44.0))
                .px(crate::theme::unit(16.0))
                .flex()
                .items_center()
                .text_size(crate::theme::unit(14.0))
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
                    cx.notify();
                });
            },
        )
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

    fn overlay(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<gpui::Div>> {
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
                let shell = self.shell.clone();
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
                        .on_click(move |_, window, cx| {
                            drop(shell.update(cx, |shell, cx| {
                                shell.close_palette(window, cx);
                                shell.run_palette_action(action.clone(), window, cx);
                            }));
                        })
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
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(input)
            .child(list);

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
