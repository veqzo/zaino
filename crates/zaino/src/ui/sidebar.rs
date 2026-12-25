//! Fixed 244px sidebar (`DESIGN.md` §4.1, §15.1, §15.3).
//!
//! The Sidebar is a cached view of its own. It observes the models that it
//! shows: the sidebar model, the Workspace list, the usage observation and
//! the items that update the option counts.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AppContext as _, Bounds, Context, Div, Entity, EntityId, FocusHandle,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Pixels, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window,
    div,
};
use zaino_protocol::{HarnessKind, SessionStateKind, UsageGetResult};

use crate::assets::{FontFamilies, IconName};
use crate::model::progress::{
    SessionProgressView, SidebarProgressLine, SidebarRowMotion, SidebarTicket,
};
use crate::model::workspaces::{Tab, Workspaces};
use crate::model::{NavRoute, SidebarItem, SyncBadge};
use crate::motion::Tween;
use crate::motion::pulse::{DOT_DIAMETER, RING_MAX_DIAMETER};
use crate::theme::{colors, layout, unit};
use crate::ui::KeyboardControl as _;
use crate::ui::animation_slot::{AnimationSlot, fill as overlay_fill, overlay};
use crate::ui::components::icon;
use crate::ui::relative_clock::{RelativeClock, TicketTime};
use crate::ui::shell::{ZainoShell, session_status, session_title, workspace_color};
use crate::ui::sync_row::{PulseRing, sync_tooltip};
use crate::ui::title_bar::TitleBar;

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

/// How far a pulse ring grows past each side of its status dot.
const RING_OUTSET: f32 = (RING_MAX_DIAMETER - DOT_DIAMETER) / 2.0;

/// Sidebar state published by the shell. It holds only what the Sidebar draws.
#[expect(
    clippy::struct_excessive_bools,
    reason = "the Sidebar draws independent connection, tab and setting flags"
)]
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct SidebarModel {
    pub(crate) route: NavRoute,
    pub(crate) drift_hint: Option<String>,
    pub(crate) update_hint: Option<String>,
    pub(crate) connected: bool,
    pub(crate) daemon_count: usize,
    pub(crate) daemon_label: Option<String>,
    pub(crate) new_session_active: bool,
    pub(crate) collapsed: BTreeSet<String>,
    pub(crate) show_progress: bool,
    pub(crate) show_github_tickets: bool,
    pub(crate) sync: SyncBadge,
    pub(crate) context_menu_target: Option<String>,
    pub(crate) usage_controls: (usize, BTreeSet<HarnessKind>, bool),
    /// Height of the usage view. `None` while there is no usage to show.
    pub(crate) usage_height: Option<f32>,
}

/// Focus handles for keyboard navigation (`↑` / `↓` / `Enter` / `Esc`) across sidebar rows.
#[derive(Clone)]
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

/// Cached Sidebar view (`DESIGN.md` §4.1, §15.1, §16.2).
pub(crate) struct Sidebar {
    shell: WeakEntity<ZainoShell>,
    focus: SidebarFocus,
    fonts: FontFamilies,
    clock: Entity<RelativeClock>,
    sync_pulse: Entity<PulseRing>,
    // The pulse rings draw at the window root. These slots record where they
    // go, and age only when the Sidebar renders.
    wake: EntityId,
    generation: Rc<Cell<u64>>,
    sync_slot: AnimationSlot,
    pulse_slots: BTreeMap<String, AnimationSlot>,
    model: Option<Entity<Arc<SidebarModel>>>,
    workspaces: Option<Entity<Arc<Workspaces>>>,
    usage_view: Option<gpui::AnyView>,
    observations: Vec<Subscription>,
    session_focus: BTreeMap<String, FocusHandle>,
    group_motion: BTreeMap<String, Tween>,
    row_motion: BTreeMap<String, SidebarRowMotion>,
    pulses: BTreeMap<String, Entity<PulseRing>>,
    session_bounds: Rc<RefCell<BTreeMap<String, Bounds<Pixels>>>>,
}

impl Sidebar {
    pub(crate) fn new(
        shell: WeakEntity<ZainoShell>,
        focus: SidebarFocus,
        fonts: FontFamilies,
        clock: Entity<RelativeClock>,
        sync_pulse: Entity<PulseRing>,
        wake: EntityId,
    ) -> Self {
        let generation = Rc::new(Cell::new(1));
        let sync_slot = AnimationSlot::new(wake).with_generation(Rc::clone(&generation));
        Self {
            wake,
            generation,
            sync_slot,
            pulse_slots: BTreeMap::new(),
            shell,
            focus,
            fonts,
            clock,
            sync_pulse,
            model: None,
            workspaces: None,
            usage_view: None,
            observations: Vec::new(),
            session_focus: BTreeMap::new(),
            group_motion: BTreeMap::new(),
            row_motion: BTreeMap::new(),
            pulses: BTreeMap::new(),
            session_bounds: Rc::new(RefCell::new(BTreeMap::new())),
        }
    }

    pub(crate) fn attach_models(
        &mut self,
        model: &Entity<Arc<SidebarModel>>,
        workspaces: &Entity<Arc<Workspaces>>,
        usage_observed: &Entity<Arc<Option<UsageGetResult>>>,
        usage_view: gpui::AnyView,
        cx: &mut Context<Self>,
    ) {
        self.model = Some(model.clone());
        self.workspaces = Some(workspaces.clone());
        self.usage_view = Some(usage_view);
        self.observations
            .push(cx.observe(model, |_, _, cx| cx.notify()));
        self.observations
            .push(cx.observe(usage_observed, |_, _, cx| cx.notify()));
        self.observations
            .push(cx.observe(workspaces, |sidebar, workspaces, cx| {
                let snapshot = workspaces.read(cx).clone();
                sidebar.reconcile_sessions(&snapshot, cx);
                cx.notify();
            }));
        let snapshot = workspaces.read(cx).clone();
        self.reconcile_sessions(&snapshot, cx);
    }

    pub(crate) fn set_session_focus(&mut self, focus: BTreeMap<String, FocusHandle>) {
        self.session_focus = focus;
    }

    fn reconcile_sessions(&mut self, workspaces: &Workspaces, cx: &mut Context<Self>) {
        let ids: BTreeSet<String> = workspaces
            .workspaces()
            .iter()
            .flat_map(|workspace| {
                workspaces
                    .sessions_in(&workspace.id)
                    .map(|session| session.id.clone())
            })
            .collect();
        self.row_motion.retain(|id, _| ids.contains(id));
        self.pulses.retain(|id, _| ids.contains(id));
        self.pulse_slots.retain(|id, _| ids.contains(id));
        self.group_motion
            .retain(|id, _| workspaces.workspace(id).is_some());
        for id in ids {
            self.pulse_slots.entry(id.clone()).or_insert_with(|| {
                AnimationSlot::new(self.wake).with_generation(Rc::clone(&self.generation))
            });
            let debug_id = format!("session-pulse-{id}");
            self.pulses
                .entry(id)
                .or_insert_with(|| cx.new(|_| PulseRing::new(debug_id, colors::SUCCESS)));
        }
    }

    /// Redraws the session pulse rings after a motion setting changes.
    pub(crate) fn notify_pulses(&self, cx: &mut Context<Self>) {
        for pulse in self.pulses.values() {
            pulse.update(cx, |_, cx| cx.notify());
        }
    }

    #[cfg(all(test, debug_assertions))]
    pub(crate) fn ring_bounds(&self) -> Vec<crate::ui::animation_slot::SlotBounds> {
        std::iter::once(&self.sync_slot)
            .chain(self.pulse_slots.values())
            .filter_map(AnimationSlot::bounds)
            .collect()
    }

    /// The pulse rings to draw over the cached Sidebar.
    pub(crate) fn overlays(&self, syncing: bool, cx: &gpui::App) -> Vec<AnyElement> {
        let ring = |slot: &AnimationSlot, view: &Entity<PulseRing>| {
            let element = view.clone().cached(overlay_fill()).into_any_element();
            overlay(slot, || element).map(IntoElement::into_any_element)
        };
        let mut overlays = Vec::new();
        if syncing {
            overlays.extend(ring(&self.sync_slot, &self.sync_pulse));
        }
        let Some(workspaces) = self.workspaces.as_ref().map(|model| model.read(cx)) else {
            return overlays;
        };
        for (id, slot) in &self.pulse_slots {
            let running = workspaces
                .session(id)
                .is_some_and(|session| session.state == SessionStateKind::Running);
            if running && let Some(pulse) = self.pulses.get(id) {
                overlays.extend(ring(slot, pulse));
            }
        }
        overlays
    }

    fn activate_listener(
        &self,
        item: SidebarItem,
        cx: &Context<Self>,
    ) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static {
        let shell = self.shell.clone();
        cx.listener(move |_, _: &gpui::ClickEvent, window, cx| {
            drop(shell.update(cx, |shell, cx| {
                shell.activate_sidebar(item, window, cx);
            }));
        })
    }

    fn render_workspace_rows(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
        frame_time: Instant,
        state: &SidebarModel,
        model: &Workspaces,
        scroll_tree: bool,
    ) -> Div {
        let content = if scroll_tree {
            div().flex_1().min_h(unit(0.0)).flex().flex_col()
        } else {
            div().w_full().flex_shrink_0().flex().flex_col()
        };
        if !state.connected {
            return content;
        }
        let show_progress = state.show_progress;
        let animate = !cx.reduce_motion() && window.is_window_active() && window.is_visible();
        let now_ms = self.clock.read(cx).millis(frame_time);
        let daemon_count = state.daemon_count;
        let daemon_label = state.daemon_label.clone();
        let now = cx.background_executor().now();
        let reduce_motion = cx.reduce_motion();

        let mut tree = if scroll_tree {
            div()
                .id("workspace-tree")
                .flex_1()
                .min_h(unit(0.0))
                .overflow_y_scroll()
        } else {
            div().id("workspace-tree-list").w_full().flex().flex_col()
        };
        for workspace in model.workspaces() {
            let id = workspace.id.clone();
            let collapsed = state.collapsed.contains(&id);
            let current = model.current() == Some(id.as_str());
            let identity = workspace_color(&id);
            let tag = if workspace.daemon.0.is_some() {
                daemon_label.clone().or_else(|| workspace.daemon.0.clone())
            } else {
                collapsed.then(|| model.sessions_in(&workspace.id).count().to_string())
            };
            let toggle_id = id.clone();
            let group_target = if collapsed { 0.0 } else { 1.0 };
            let progress = {
                let motion = self.group_motion.entry(id.clone()).or_insert_with(|| {
                    Tween::settled_at(group_target, Duration::from_millis(220), reduce_motion, now)
                });
                motion.set_reduce_motion(reduce_motion);
                motion.retarget_at(group_target, now);
                if motion.active_at(now) && window.is_visible() {
                    crate::ui::next_motion_frame(window);
                }
                motion.value_at(now)
            };
            let chevron_selector = format!("workspace-chevron-{id}");
            let rotation = -std::f32::consts::FRAC_PI_2 * (1.0 - progress);
            let mut group = div().mb(unit(8.0));
            let shell = self.shell.clone();
            let note_selector = format!("workspace-missing-{id}");
            let mut header = div()
                .id(SharedString::from(format!("workspace-{id}")))
                .debug_selector(|| format!("workspace-{id}"))
                .keyboard_control()
                .h(unit(36.0))
                .px(unit(8.0))
                .flex()
                .gap(unit(9.0))
                .items_center()
                .rounded(unit(layout::ROW_RADIUS))
                .cursor_pointer()
                .bg(if current {
                    colors::WORKSPACE_CURRENT
                } else {
                    colors::TRANSPARENT
                }
                .to_hsla())
                .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                .on_click(cx.listener(move |_, _, _, cx| {
                    let id = toggle_id.clone();
                    drop(shell.update(cx, |shell, cx| {
                        shell.toggle_workspace_group(&id, cx);
                    }));
                }))
                .child(
                    div()
                        .size(unit(22.0))
                        .rounded(unit(7.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(unit(11.0))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .bg(gpui::Hsla {
                            a: 0.15,
                            ..identity
                        })
                        .text_color(identity)
                        .child(
                            workspace
                                .name
                                .chars()
                                .next()
                                .map_or_else(String::new, |ch| ch.to_uppercase().collect()),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(unit(0.0))
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .truncate()
                                .text_size(unit(13.0))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .when(workspace.missing, |name| {
                                    name.text_color(colors::TEXT_MUTED.to_hsla())
                                })
                                .child(workspace.name.clone()),
                        )
                        .children(workspace.missing.then(|| {
                            div()
                                .debug_selector(move || note_selector.clone())
                                .truncate()
                                .text_size(unit(10.0))
                                .text_color(colors::TEXT_MUTED.to_hsla())
                                .child("Folder not found")
                        }))
                        // The last branch of a missing folder says nothing.
                        .children(
                            workspace
                                .branch
                                .as_ref()
                                .filter(|_| !workspace.missing)
                                .map(|branch| {
                                    div()
                                        .truncate()
                                        .text_size(unit(10.0))
                                        .font_family(self.fonts.mono.clone())
                                        .text_color(colors::TEXT_MUTED.to_hsla())
                                        .child(branch.clone())
                                }),
                        ),
                )
                .children(tag.map(|tag| {
                    let tag_selector = format!("workspace-tag-{id}-{tag}");
                    div()
                        .debug_selector(move || tag_selector.clone())
                        .text_size(unit(11.0))
                        .text_color(colors::TEXT_MUTED.to_hsla())
                        .child(tag)
                }))
                .child(
                    div()
                        .debug_selector(move || chevron_selector.clone())
                        .flex()
                        .flex_none()
                        .items_center()
                        .child(
                            icon(IconName::Chevron, colors::TEXT_MUTED)
                                .size(unit(12.0))
                                .with_transformation(gpui::Transformation::rotate(gpui::radians(
                                    rotation,
                                ))),
                        ),
                );
            if workspace.missing {
                header = header.tooltip(sync_tooltip(SharedString::from(workspace.path.clone())));
            }
            group = group.child(header);
            if !collapsed || progress > 0.0 {
                let mut content_height = 0.0_f32;
                let mut sessions = div()
                    .mt(unit(2.0))
                    .ml(unit(18.0))
                    .pl(unit(7.0))
                    .border_l_1()
                    .border_color(colors::TREE_LINE.to_hsla());
                let mut row_ids = Vec::new();
                for session in model.sessions_in(&workspace.id) {
                    let id = session.id.clone();
                    row_ids.push(id.clone());
                    let click_id = id.clone();
                    let middle_id = id.clone();
                    let right_id = id.clone();
                    let key_id = id.clone();
                    let selected = state.route == NavRoute::Workspace
                        && model.active().and_then(Tab::session_id) == Some(id.as_str());
                    let menu_open = state.context_menu_target.as_deref() == Some(id.as_str());
                    let (dot, tag, tag_color) = session_status(session.state);
                    let title = session_title(session);
                    let progress_view = SessionProgressView::from_session(
                        session.progress.as_ref(),
                        session.state,
                        &title,
                        now_ms,
                        state.show_github_tickets,
                    );
                    let progress_line = progress_view.sidebar_line();
                    let motion = self
                        .row_motion
                        .entry(id.clone())
                        .or_insert_with(|| SidebarRowMotion::new_at(show_progress, !animate, now));
                    motion.prepare(show_progress, Some(&progress_line), animate, now);
                    let row_height = motion.height_at(now);
                    let row_active = motion.active_at(now);
                    let phase = motion.fade().phase_at(now);
                    let shown = motion.fade().shown().map(str::to_owned);
                    let previous = motion.fade().previous().map(str::to_owned);
                    if row_active && window.is_visible() {
                        crate::ui::next_motion_frame(window);
                    }
                    content_height += row_height;
                    let dot_color = dot.to_hsla();
                    let running = session.state == SessionStateKind::Running;
                    let dot: AnyElement = if let Some(pulse) = self.pulses.get(&id) {
                        pulse.update(cx, |ring, cx| ring.configure(running, dot, cx));
                        let slot = self.pulse_slots.get(&id);
                        div()
                            .relative()
                            .size(unit(6.0))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(dot_color)
                            .children(slot.map(|slot| {
                                slot.measure_overflowing(unit(RING_OUTSET))
                                    .absolute()
                                    .inset_0()
                                    .size_full()
                            }))
                            .into_any_element()
                    } else {
                        div()
                            .size(unit(6.0))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(dot_color)
                            .into_any_element()
                    };
                    let tag = tag.map(str::to_owned);
                    let mut row = div()
                        .id(SharedString::from(format!("session-{id}")))
                        .debug_selector(|| format!("session-{id}"))
                        .keyboard_control();
                    if let Some(focus) = self.session_focus.get(&id) {
                        row = row.track_focus(focus);
                    }
                    let title_color = if selected {
                        colors::TEXT
                    } else {
                        colors::SIDEBAR_SESSION_TEXT
                    };
                    let mut line1 = div()
                        .flex()
                        .items_center()
                        .gap(unit(9.0))
                        .min_w(unit(0.0))
                        .child(dot)
                        .child(
                            div()
                                .flex_1()
                                .min_w(unit(0.0))
                                .truncate()
                                .text_size(unit(12.5))
                                .text_color(title_color.to_hsla())
                                .child(title),
                        );
                    if let Some(tag) = tag {
                        line1 = line1.child(
                            div()
                                .text_size(unit(11.0))
                                .text_color(tag_color.to_hsla())
                                .child(tag),
                        );
                    }
                    let mut row = row
                        .h(unit(row_height))
                        .px(unit(8.0))
                        .flex()
                        .flex_col()
                        .justify_center()
                        .child(line1);
                    if show_progress {
                        let shown = shown.as_deref().unwrap_or(progress_line.text.as_str());
                        row = row.child(sidebar_progress_line(
                            &id,
                            &progress_line,
                            phase,
                            shown,
                            previous.as_deref(),
                            &self.fonts,
                            &TicketTime(
                                self.clock.clone(),
                                session
                                    .progress
                                    .as_ref()
                                    .and_then(|p| p.github.last_updated_ms),
                            ),
                        ));
                    }
                    let click_shell = self.shell.clone();
                    let middle_shell = self.shell.clone();
                    let right_shell = self.shell.clone();
                    let key_shell = self.shell.clone();
                    let session_bounds = self.session_bounds.clone();
                    sessions = sessions.child(
                        row.rounded(unit(layout::ROW_RADIUS))
                            .cursor_pointer()
                            .bg(if menu_open {
                                colors::BG_HOVER
                            } else if selected {
                                colors::BG_SELECTED
                            } else {
                                colors::TRANSPARENT
                            }
                            .to_hsla())
                            .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                            .on_click(cx.listener(
                                move |_, event: &gpui::ClickEvent, window, cx| {
                                    let modifiers = event.modifiers();
                                    let in_new_tab = if cfg!(target_os = "macos") {
                                        modifiers.platform
                                    } else {
                                        modifiers.control
                                    };
                                    let position = event.position();
                                    let id = click_id.clone();
                                    drop(click_shell.update(cx, |shell, cx| {
                                        shell.sidebar_click_session(
                                            &id, in_new_tab, position, window, cx,
                                        );
                                    }));
                                },
                            ))
                            .on_mouse_down(
                                MouseButton::Middle,
                                cx.listener(move |_, _, _, cx| {
                                    let id = middle_id.clone();
                                    drop(middle_shell.update(cx, |shell, cx| {
                                        shell.change_workspace_tabs(cx, |model| {
                                            model.open_session(&id, true)
                                        });
                                    }));
                                    cx.stop_propagation();
                                }),
                            )
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |_, event: &gpui::MouseDownEvent, window, cx| {
                                    let id = right_id.clone();
                                    let position = event.position;
                                    drop(right_shell.update(cx, |shell, cx| {
                                        shell.open_context_menu(&id, Some(position), window, cx);
                                    }));
                                    cx.stop_propagation();
                                }),
                            )
                            .on_key_down(cx.listener(
                                move |_, event: &gpui::KeyDownEvent, window, cx| {
                                    let modifiers = event.keystroke.modifiers;
                                    let shift_f10 = event.keystroke.key == "f10"
                                        && modifiers.shift
                                        && !modifiers.control
                                        && !modifiers.platform
                                        && !modifiers.alt;
                                    let menu_key = event.keystroke.key == "menu"
                                        && !modifiers.shift
                                        && !modifiers.control
                                        && !modifiers.platform
                                        && !modifiers.alt;
                                    if shift_f10 || menu_key {
                                        let position = session_bounds
                                            .borrow()
                                            .get(&key_id)
                                            .map(|bounds| bounds.origin);
                                        let id = key_id.clone();
                                        drop(key_shell.update(cx, |shell, cx| {
                                            shell.open_context_menu(&id, position, window, cx);
                                        }));
                                        cx.stop_propagation();
                                    }
                                },
                            )),
                    );
                }
                let session_bounds = self.session_bounds.clone();
                sessions = sessions.on_children_prepainted(move |bounds, _, _| {
                    let mut map = session_bounds.borrow_mut();
                    for (id, bounds) in row_ids.iter().zip(bounds) {
                        map.insert(id.clone(), bounds);
                    }
                });
                let full_height = if content_height > 0.0 {
                    content_height + 2.0
                } else {
                    0.0
                };
                let sessions_selector = format!("workspace-sessions-{id}");
                group = group.child(
                    div()
                        .debug_selector(move || sessions_selector.clone())
                        .h(unit(full_height * progress))
                        .overflow_hidden()
                        .opacity(progress)
                        .child(sessions),
                );
            }
            tree = tree.child(group);
        }
        let daemon_label = daemon_count_label(daemon_count);
        let count_selector = format!("workspaces-daemon-count-{daemon_label}");
        let content = content.child(
            crate::theme::typography(crate::theme::TextRole::Section)
                .debug_selector(|| "workspaces-header".into())
                .px(unit(10.0))
                .py(unit(6.0))
                .mt(unit(10.0))
                .border_t_1()
                .border_color(colors::BORDER_FAINT.to_hsla())
                .text_color(colors::TEXT_MUTED.to_hsla())
                .flex()
                .items_center()
                .justify_between()
                .child("WORKSPACES")
                .child(
                    div()
                        .debug_selector(move || count_selector.clone())
                        .child(daemon_label),
                ),
        );
        if scroll_tree {
            content.child(crate::ui::scrollbar::scrolled("workspace-tree", tree))
        } else {
            content.child(tree)
        }
    }
}

/// Workspace list height at the design scale that the fixed Sidebar sections need
/// before they no longer fit and the sections above the footer scroll together.
const MIN_WORKSPACE_LIST_DESIGN_HEIGHT: f32 = 80.0;
/// Sidebar brand height: 18px line at the default 1.5 line height plus 12px bottom padding.
const SIDEBAR_BRAND_DESIGN_HEIGHT: f32 = 39.0;
/// Workspaces section header: 10.5px line, 6px vertical padding, 1px top border, 10px top margin.
const WORKSPACES_HEADER_DESIGN_HEIGHT: f32 = 28.5;

/// True when the footer and the fixed sections above the Workspace list leave fewer
/// than [`MIN_WORKSPACE_LIST_DESIGN_HEIGHT`] for the Workspace list.
fn needs_shared_scroll(window: &Window, state: &SidebarModel, top_inset: f32) -> bool {
    let scale = f32::from(window.rem_size()) / crate::theme::BASE_REM;
    if scale <= 0.0 {
        return false;
    }
    let design_height = f32::from(window.viewport_size().height) / scale;
    let usage_height = state.usage_height.unwrap_or(0.0);
    let gaps = if state.usage_height.is_some() {
        9.0
    } else {
        8.0
    } * 2.0;
    let fixed = 12.0
        + top_inset
        + 10.0
        + SIDEBAR_BRAND_DESIGN_HEIGHT
        + 5.0 * layout::NAV_ROW_HEIGHT
        + 10.0
        + WORKSPACES_HEADER_DESIGN_HEIGHT
        + usage_height
        + 2.0 * layout::FOOTER_ROW_HEIGHT
        + gaps;
    design_height - fixed < MIN_WORKSPACE_LIST_DESIGN_HEIGHT
}

impl Render for Sidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::ui::count_render!(crate::ui::redraw_budget::View::Sidebar);
        self.generation.set(self.generation.get() + 1);
        let Some(model_handle) = self.model.clone() else {
            return div();
        };
        let Some(workspaces_handle) = self.workspaces.clone() else {
            return div();
        };
        let state = model_handle.read(cx).clone();
        let workspaces = workspaces_handle.read(cx).clone();

        let title_bar = TitleBar::new(window, cx);
        let top_inset = title_bar.sidebar_inset;
        let drag_area = title_bar.drag_area("title-drag-sidebar", window, cx);
        let shared_scroll = needs_shared_scroll(window, &state, top_inset);
        let now = cx.background_executor().now();
        let workspace_rows =
            self.render_workspace_rows(window, cx, now, &state, &workspaces, !shared_scroll);
        let usage = state
            .usage_height
            .zip(self.usage_view.clone())
            .map(|(height, view)| {
                div()
                    .w_full()
                    .flex_shrink_0()
                    .h(unit(height))
                    .child(view.cached(gpui::StyleRefinement::default().size_full()))
            });

        let brand = div()
            .debug_selector(|| "sidebar-brand".into())
            .flex_shrink_0()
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
            state.new_session_active,
            self.focus.handle(SidebarItem::NewSession),
            self.activate_listener(SidebarItem::NewSession, cx),
        );

        let search_row = render_nav_row(
            "nav-search",
            "Search",
            Some(platform_shortcut("K")),
            IconName::Search,
            false,
            self.focus.handle(SidebarItem::Search),
            self.activate_listener(SidebarItem::Search, cx),
        );

        let agent_row = render_nav_row(
            "nav-agent-config",
            "Agent config",
            state.drift_hint.clone(),
            IconName::Implementer,
            matches!(state.route, NavRoute::AgentConfig(_)),
            self.focus.handle(SidebarItem::AgentConfig),
            self.activate_listener(SidebarItem::AgentConfig, cx),
        );

        let packages_row = render_nav_row(
            "nav-skill-packages",
            "Skill packages",
            state.update_hint.clone(),
            IconName::Planner,
            active(NavRoute::SkillPackages),
            self.focus.handle(SidebarItem::SkillPackages),
            self.activate_listener(SidebarItem::SkillPackages, cx),
        );

        let lineups_row = render_nav_row(
            "nav-lineups",
            "Lineups",
            None,
            IconName::Reviewer,
            active(NavRoute::Lineups),
            self.focus.handle(SidebarItem::Lineups),
            self.activate_listener(SidebarItem::Lineups, cx),
        );

        let sync_row = render_sync_row(
            &state.sync,
            &self.sync_slot,
            self.focus.handle(SidebarItem::SyncRow),
            self.activate_listener(SidebarItem::SyncRow, cx),
        );

        let daemon_dot_color = if state.connected {
            colors::SUCCESS.to_hsla()
        } else {
            colors::IDLE.to_hsla()
        };

        let settings_active = active(NavRoute::Settings);
        let settings_row = div()
            .id("nav-settings")
            .debug_selector(|| "nav-settings".into())
            .track_focus(self.focus.handle(SidebarItem::Settings))
            .flex_shrink_0()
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
            .on_click(self.activate_listener(SidebarItem::Settings, cx))
            .child("Settings & daemons")
            .child(div().size(unit(6.0)).rounded_full().bg(daemon_dot_color));

        let mut sidebar = div()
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
            }));
        if shared_scroll {
            let body = div()
                .w_full()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap(unit(2.0))
                .child(brand)
                .child(new_session_row)
                .child(search_row)
                .child(agent_row)
                .child(packages_row)
                .child(lineups_row)
                .child(workspace_rows)
                .children(usage);
            let scroll = div()
                .id("workspace-tree")
                .w_full()
                .flex_1()
                .min_h(unit(0.0))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .child(body);
            sidebar = sidebar.child(crate::ui::scrollbar::scrolled("workspace-tree", scroll));
        } else {
            sidebar = sidebar
                .child(brand)
                .child(new_session_row)
                .child(search_row)
                .child(agent_row)
                .child(packages_row)
                .child(lineups_row)
                .child(workspace_rows)
                .children(usage);
        }
        sidebar.child(sync_row).child(settings_row)
    }
}

fn render_nav_row(
    id: &'static str,
    label: &'static str,
    hint: Option<String>,
    name: IconName,
    active: bool,
    focus_handle: &FocusHandle,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    let fg = if active { colors::TEXT } else { colors::TEXT_2 };
    let icon_selector = format!("nav-icon-{id}");
    let label_selector = format!("nav-label-{id}-{active}");
    let mut row = div()
        .id(id)
        .debug_selector(|| id.to_owned())
        .track_focus(focus_handle)
        .flex_shrink_0()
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
                        .child(icon(name, fg).size(unit(16.0))),
                )
                .child(
                    div()
                        .debug_selector(move || label_selector.clone())
                        .text_size(unit(13.0))
                        .text_color(fg.to_hsla())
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
    pulse_slot: &AnimationSlot,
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

    let dot = div()
        .relative()
        .size(unit(6.0))
        .rounded_full()
        .bg(dot_color)
        .child(
            pulse_slot
                .measure_overflowing(unit(RING_OUTSET))
                .absolute()
                .inset_0()
                .size_full(),
        );

    let mut row = div()
        .id("nav-sync-row")
        .debug_selector(|| "nav-sync-row".into())
        .track_focus(focus_handle)
        .flex_shrink_0()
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

fn sidebar_progress_line(
    id: &str,
    line: &SidebarProgressLine,
    phase: f32,
    shown: &str,
    previous: Option<&str>,
    fonts: &FontFamilies,
    time: &TicketTime,
) -> Div {
    let line_selector = format!("session-row-progress-{id}");
    let mut row = div()
        .debug_selector(move || line_selector.clone())
        .pl(unit(12.0))
        .h(unit(14.0))
        .min_w(unit(0.0))
        .flex()
        .items_center()
        .gap(unit(4.0))
        .text_size(unit(11.0))
        .text_color(colors::TEXT_3.to_hsla());
    if let SidebarTicket::Bound {
        number,
        stale,
        stale_tooltip,
    } = &line.ticket
    {
        let ticket_selector = format!("session-row-ticket-{id}-#{number}");
        let mut ticket = div()
            .debug_selector(move || ticket_selector.clone())
            .flex()
            .items_center()
            .gap(unit(4.0))
            .flex_shrink_0()
            .font_family(fonts.mono.clone())
            .text_color(colors::TEXT_MUTED.to_hsla())
            .child(format!("#{number}"));
        if *stale {
            let dot_id = format!("session-row-stale-{id}");
            let mut dot = div()
                .id(dot_id.clone())
                .debug_selector(move || dot_id.clone())
                .size(unit(crate::model::progress::STALE_DOT_SIZE))
                .flex_shrink_0()
                .rounded_full()
                .bg(colors::WARNING.to_hsla());
            if let Some(tooltip) = stale_tooltip {
                dot = dot.tooltip(time.tooltip(tooltip));
            }
            ticket = ticket.child(dot);
        }
        row = row.child(ticket);
    }
    if let Some(position) = &line.position {
        let position_selector = format!("session-row-position-{id}-{position}");
        row = row.child(
            div()
                .debug_selector(move || position_selector.clone())
                .flex_shrink_0()
                .font_family(fonts.mono.clone())
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child(position.clone()),
        );
    }
    let text_selector = format!("session-row-step-{id}-{shown}");
    let mut text = div()
        .relative()
        .flex_1()
        .min_w(unit(0.0))
        .h(unit(14.0))
        .overflow_hidden()
        .child(
            div()
                .debug_selector(move || text_selector.clone())
                .truncate()
                .opacity(phase)
                .child(shown.to_owned()),
        );
    if phase < 1.0
        && let Some(previous) = previous
    {
        let previous_selector = format!("session-row-previous-{id}-{previous}");
        text = text.child(
            div()
                .debug_selector(move || previous_selector.clone())
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .truncate()
                .opacity(1.0 - phase)
                .child(previous.to_owned()),
        );
    }
    row.child(text)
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
