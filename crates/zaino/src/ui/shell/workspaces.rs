use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, AppContext as _, Bounds, Context, Div, Element, ElementId, FocusHandle,
    GlobalElementId, InspectorElementId, InteractiveElement as _, IntoElement as _, KeyDownEvent,
    LayoutId, MouseButton, ParentElement as _, Pixels, ScrollHandle,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use zaino_protocol::{
    SessionSelection, SessionSetModeParams, SessionSetModelParams, SessionStateKind,
};

use super::ZainoShell;
use crate::assets::{FontFamilies, IconName};
use crate::daemon_client::DaemonClient;
use crate::model::progress::{
    SessionProgressView, SidebarProgressLine, SidebarRowMotion, SidebarTicket,
};
use crate::model::workspaces::{ListFeed, Tab, TabLayout, WorkspaceSnapshot, Workspaces};
use crate::model::{ConnectionState, NavRoute};
use crate::motion::Tween;
use crate::theme::{colors, layout, unit};
use crate::ui::KeyboardControl as _;
use crate::ui::components::{Button, button as shared_button, icon};
use crate::ui::sync_row::sync_tooltip;
use crate::ui::title_bar::TitleBar;

mod diff;
mod new_session;
mod session;

const TAB_WIDTH: f32 = 160.0;
const TAB_INSET: f32 = 16.0;
const WORKSPACE_REFRESH: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(super) struct WorkspaceShell {
    pub(super) model: crate::model::shared::Shared<Workspaces>,
    new_session: new_session::Draft,
    drawer: diff::Drawer,
    pub(super) collapsed: BTreeSet<String>,
    group_motion: BTreeMap<String, Tween>,
    tab_scroll: ScrollHandle,
    scroll_target: Option<(String, usize)>,
    tab_viewport_width: Rc<Cell<Option<Pixels>>>,
    tab_active: Rc<Cell<Option<usize>>>,
    underline: Option<Tween>,
    underline_position: Option<Tween>,
    pub(super) path: Option<PathBuf>,
    loaded: bool,
    pub(super) watch: Option<gpui::Task<()>>,
    pub(super) save: Option<tokio::task::JoinHandle<()>>,
    selection_menu: Option<(String, SelectionControl)>,
    selection_index: usize,
    selection_scroll: ScrollHandle,
    pub(super) session_focus: BTreeMap<String, FocusHandle>,
    session_bounds: Rc<RefCell<BTreeMap<String, Bounds<gpui::Pixels>>>>,
    pub(super) sessions: session::Sessions,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SelectionControl {
    Model,
    Mode,
}

impl SelectionControl {
    fn label(self) -> &'static str {
        match self {
            Self::Model => "Model",
            Self::Mode => "Mode",
        }
    }
}

/// Tells `scroll` to reveal `active` when the tab strip changes width.
///
/// It wraps the scrolling strip so prepaint reads the viewport width from the layout
/// before the strip applies scroll offsets. The `active` cell changes only during render,
/// so a strip that the developer scrolled by hand stays put while the width stays the same.
struct TabViewport {
    scroll: ScrollHandle,
    active: Rc<Cell<Option<usize>>>,
    width: Rc<Cell<Option<Pixels>>>,
    child: AnyElement,
}

impl Element for TabViewport {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut gpui::App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut gpui::App,
    ) {
        let width = bounds.size.width;
        if self.width.replace(Some(width)) != Some(width)
            && let Some(index) = self.active.get()
        {
            self.scroll.scroll_to_item(index);
        }
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        (): &mut (),
        window: &mut Window,
        cx: &mut gpui::App,
    ) {
        self.child.paint(window, cx);
    }
}

impl ZainoShell {
    pub(super) fn session_row_bounds(&self, session_id: &str) -> Option<Bounds<gpui::Pixels>> {
        self.workspace_shell
            .session_bounds
            .borrow()
            .get(session_id)
            .copied()
    }

    pub(super) fn watch_workspaces(
        &mut self,
        client: Arc<dyn DaemonClient>,
        cx: &mut Context<Self>,
    ) {
        let daemon = self.daemon.clone();
        let path = self.workspace_shell.path.clone();
        let load = !self.workspace_shell.loaded;
        let runtime = self.tokio_rt.clone();
        let executor = cx.background_executor().clone();
        let announces = matches!(
            &*self.connection,
            ConnectionState::Connected { capabilities, .. } if capabilities.list_notifications
        );
        let mut lists = ListFeed::new(client.as_ref(), announces);
        self.workspace_shell.watch = Some(cx.spawn(async move |this, cx| {
            if load {
                let restored = match path {
                    Some(path) => runtime.spawn_blocking(move || TabLayout::load(&path)).await,
                    None => Ok(Ok(TabLayout::default())),
                };
                if this
                    .update(cx, |shell, cx| {
                        let workspace = &mut shell.workspace_shell;
                        match restored {
                            Ok(Ok(layout)) => {
                                workspace.model.replace(Workspaces::with_layout(layout));
                            }
                            Ok(Err(err)) => {
                                tracing::warn!(%err, "could not restore Workspace tabs");
                                workspace.path = None;
                            }
                            Err(err) => tracing::warn!(%err, "Workspace tab reader stopped"),
                        }
                        workspace.loaded = true;
                        workspace.model.publish(cx);
                    })
                    .is_err()
                {
                    return;
                }
            }

            // List RPCs are authoritative for new and archived Sessions even when no
            // Client subscribed to that Session's stream. A current Daemon announces
            // each change. An older one is asked on every tick. The tick also keeps
            // the diff and the selected Session current.
            let mut tick = executor.timer(WORKSPACE_REFRESH);
            let mut stale = true;
            loop {
                let read = if stale {
                    lists.start_read();
                    let daemon = daemon.clone();
                    let client = client.clone();
                    let result = runtime
                        .spawn(
                            async move { WorkspaceSnapshot::fetch(client.as_ref(), &daemon).await },
                        )
                        .await;
                    tick = executor.timer(WORKSPACE_REFRESH);
                    Some(result)
                } else {
                    None
                };
                let update = this.update(cx, |shell, cx| {
                    match read {
                        None => {}
                        Some(Ok(Ok(snapshot))) => {
                            let previous = shell.workspace_shell.model.layout.clone();
                            if shell.workspace_shell.model.apply(snapshot) {
                                let ids: BTreeSet<String> = shell
                                    .workspace_shell
                                    .model
                                    .workspaces()
                                    .iter()
                                    .flat_map(|ws| {
                                        shell
                                            .workspace_shell
                                            .model
                                            .sessions_in(&ws.id)
                                            .map(|session| session.id.clone())
                                    })
                                    .collect();
                                shell
                                    .workspace_shell
                                    .session_focus
                                    .retain(|id, _| ids.contains(id));
                                shell.sidebar_rows.retain(|id, _| ids.contains(id));
                                shell.sidebar_pulses.retain(|id, _| ids.contains(id));
                                for id in ids {
                                    let debug_id = format!("session-pulse-{id}");
                                    shell.sidebar_pulses.entry(id.clone()).or_insert_with(|| {
                                        cx.new(|_| {
                                            crate::ui::sync_row::PulseRing::new(
                                                debug_id,
                                                colors::SUCCESS,
                                            )
                                        })
                                    });
                                    shell
                                        .workspace_shell
                                        .session_focus
                                        .entry(id)
                                        .or_insert_with(|| cx.focus_handle().tab_stop(true));
                                }
                                if previous != shell.workspace_shell.model.layout {
                                    shell.save_workspace_tabs();
                                }
                                cx.notify();
                            }
                        }
                        Some(Ok(Err(err))) => {
                            tracing::warn!(%err, "could not list Workspaces and Sessions");
                            return false;
                        }
                        Some(Err(err)) => {
                            tracing::warn!(%err, "Workspace refresh worker stopped");
                            return false;
                        }
                    }
                    shell.watch_selected_session(cx);
                    shell.report_shown_sessions();
                    true
                });
                let Ok(current) = update else {
                    break;
                };
                // A failed read is tried again on the next tick.
                stale &= !current;
                tokio::select! {
                    () = lists.changed() => stale = true,
                    () = &mut tick => {
                        tick = executor.timer(WORKSPACE_REFRESH);
                        stale |= !lists.announces();
                    }
                }
            }
        }));
    }

    pub(super) fn workspace_archived(
        &mut self,
        workspace_id: &str,
        name: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let previous = self.workspace_shell.model.layout.clone();
        if !self.workspace_shell.model.remove_workspace(workspace_id) {
            return false;
        }
        self.workspace_shell.collapsed.remove(workspace_id);
        self.workspace_shell.group_motion.remove(workspace_id);
        let ids: BTreeSet<String> = self
            .workspace_shell
            .model
            .workspaces()
            .iter()
            .flat_map(|workspace| {
                self.workspace_shell
                    .model
                    .sessions_in(&workspace.id)
                    .map(|session| session.id.clone())
            })
            .collect();
        self.workspace_shell
            .session_focus
            .retain(|id, _| ids.contains(id));
        self.sidebar_rows.retain(|id, _| ids.contains(id));
        self.sidebar_pulses.retain(|id, _| ids.contains(id));
        if previous != self.workspace_shell.model.layout {
            self.save_workspace_tabs();
        }
        self.watch_selected_session(cx);
        self.report_shown_sessions();
        let name = name.to_owned();
        if !name.is_empty() {
            self.show_toast(format!("Worktree {name} archived"), false, cx);
        }
        cx.notify();
        true
    }

    pub(super) fn save_workspace_tabs(&mut self) {
        let workspace = &mut self.workspace_shell;
        let Some(path) = workspace.path.clone() else {
            return;
        };
        let layout = workspace.model.layout.clone();
        let previous = workspace.save.take();
        workspace.save = Some(self.tokio_rt.spawn(async move {
            if let Some(previous) = previous
                && let Err(err) = previous.await
            {
                tracing::warn!(%err, "Workspace tab writer stopped");
            }
            match tokio::task::spawn_blocking(move || layout.save(&path)).await {
                Ok(Ok(())) => {}
                Ok(Err(err)) => tracing::warn!(%err, "could not save Workspace tabs"),
                Err(err) => tracing::warn!(%err, "Workspace tab writer stopped"),
            }
        }));
    }

    pub(super) fn change_workspace_tabs(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Workspaces) -> bool,
    ) {
        let previous = self.workspace_shell.model.layout.clone();
        if change(&mut self.workspace_shell.model) {
            if self.workspace_shell.model.active() == Some(&Tab::NewSession) {
                self.workspace_shell.new_session.dismiss_started_notice();
            }
            self.state.navigate(NavRoute::Workspace);
            self.watch_selected_session(cx);
            if previous != self.workspace_shell.model.layout {
                self.save_workspace_tabs();
            }
            cx.notify();
        }
    }

    pub(super) fn open_new_session_tab(&mut self, cx: &mut Context<Self>) {
        if self.connection.is_connected() {
            self.change_workspace_tabs(cx, |model| model.open(Tab::NewSession));
            self.update_lineups(None, cx);
        }
    }

    pub(super) fn render_workspace_rows(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
        frame_time: Instant,
    ) -> Div {
        let content = div().flex_1().min_h(unit(0.0)).flex().flex_col();
        if !self.connection.is_connected() {
            return content;
        }
        let show_progress = self
            .settings_page
            .read(cx)
            .show_session_progress_in_sidebar();
        let animate = session::motion_enabled(window, cx);
        let now_ms = self.clock.read(cx).millis(frame_time);
        let daemon_count = self.daemon_count;
        let daemon_label = self.daemon_label.clone();
        let now = cx.background_executor().now();
        let reduce_motion = cx.reduce_motion();
        let model = &self.workspace_shell.model;

        let mut tree = div()
            .id("workspace-tree")
            .flex_1()
            .min_h(unit(0.0))
            .overflow_y_scroll();
        for workspace in model.workspaces() {
            let id = workspace.id.clone();
            let collapsed = self.workspace_shell.collapsed.contains(&id);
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
                let motion = self
                    .workspace_shell
                    .group_motion
                    .entry(id.clone())
                    .or_insert_with(|| {
                        Tween::settled_at(
                            group_target,
                            Duration::from_millis(220),
                            reduce_motion,
                            now,
                        )
                    });
                motion.set_reduce_motion(reduce_motion);
                motion.retarget_at(group_target, now);
                if motion.active_at(now) && window.is_visible() {
                    window.request_animation_frame();
                }
                motion.value_at(now)
            };
            let chevron_selector = format!("workspace-chevron-{id}");
            let rotation = -std::f32::consts::FRAC_PI_2 * (1.0 - progress);
            let mut group = div().mb(unit(8.0));
            let header = div()
                .id(gpui::SharedString::from(format!("workspace-{id}")))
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
                .on_click(cx.listener(move |shell, _, _, cx| {
                    if !shell.workspace_shell.collapsed.remove(&toggle_id) && current {
                        shell.workspace_shell.collapsed.insert(toggle_id.clone());
                    }
                    shell.report_shown_sessions();
                    shell.change_workspace_tabs(cx, |model| model.select_workspace(&toggle_id));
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
                                .child(workspace.name.clone()),
                        )
                        .children(workspace.branch.as_ref().map(|branch| {
                            div()
                                .truncate()
                                .text_size(unit(10.0))
                                .font_family(self.fonts.mono.clone())
                                .text_color(colors::TEXT_MUTED.to_hsla())
                                .child(branch.clone())
                        })),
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
                    let details_id = id.clone();
                    let middle_id = id.clone();
                    let right_id = id.clone();
                    let key_id = id.clone();
                    let selected = self.state.route == NavRoute::Workspace
                        && model.active().and_then(Tab::session_id) == Some(id.as_str());
                    let menu_open = self.context_menu.target() == Some(id.as_str());
                    let (dot, tag, tag_color) = session_status(session.state);
                    let title = session_title(session);
                    let progress_view = SessionProgressView::from_session(
                        session.progress.as_ref(),
                        session.state,
                        &title,
                        now_ms,
                        self.show_github_tickets(cx),
                    );
                    let progress_line = progress_view.sidebar_line();
                    let has_binding = progress_view.ticket.has_binding();
                    let motion = self
                        .sidebar_rows
                        .entry(id.clone())
                        .or_insert_with(|| SidebarRowMotion::new_at(show_progress, !animate, now));
                    motion.prepare(show_progress, Some(&progress_line), animate, now);
                    let row_height = motion.height_at(now);
                    let row_active = motion.active_at(now);
                    let phase = motion.fade().phase_at(now);
                    let shown = motion.fade().shown().map(str::to_owned);
                    let previous = motion.fade().previous().map(str::to_owned);
                    if row_active && window.is_visible() {
                        window.request_animation_frame();
                    }
                    content_height += row_height;
                    let dot_color = dot.to_hsla();
                    let running = session.state == SessionStateKind::Running;
                    let dot: AnyElement = if let Some(pulse) = self.sidebar_pulses.get(&id) {
                        pulse.update(cx, |ring, cx| ring.configure(running, dot, cx));
                        pulse.clone().into_any_element()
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
                        .id(gpui::SharedString::from(format!("session-{id}")))
                        .debug_selector(|| format!("session-{id}"))
                        .keyboard_control();
                    if let Some(focus) = self.workspace_shell.session_focus.get(&id) {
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
                            &crate::ui::relative_clock::TicketTime(
                                self.clock.clone(),
                                session
                                    .progress
                                    .as_ref()
                                    .and_then(|p| p.github.last_updated_ms),
                            ),
                        ));
                    }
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
                            .on_click(cx.listener(move |shell, event: &gpui::ClickEvent, window, cx| {
                                let modifiers = event.modifiers();
                                let in_new_tab = if cfg!(target_os = "macos") {
                                    modifiers.platform
                                } else {
                                    modifiers.control
                                };
                                if selected && has_binding && !in_new_tab {
                                    shell.open_ticket_details(
                                        &details_id,
                                        crate::ui::views::ticket_details::TicketDetailsAnchor::Sidebar,
                                        event.position(),window,
                                        cx,
                                    );
                                } else {
                                    shell.change_workspace_tabs(cx, |model| {
                                        model.open_session(&click_id, in_new_tab)
                                    });
                                }
                            }))
                            .on_mouse_down(
                                MouseButton::Middle,
                                cx.listener(move |shell, _, _, cx| {
                                    shell.change_workspace_tabs(cx, |model| {
                                        model.open_session(&middle_id, true)
                                    });
                                    cx.stop_propagation();
                                }),
                            )
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(
                                    move |shell, event: &gpui::MouseDownEvent, window, cx| {
                                        shell.open_context_menu(
                                            &right_id,
                                            Some(event.position),
                                            window,
                                            cx,
                                        );
                                        cx.stop_propagation();
                                    },
                                ),
                            )
                            .on_key_down(cx.listener(
                                move |shell, event: &KeyDownEvent, window, cx| {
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
                                        let position = shell
                                            .session_row_bounds(&key_id)
                                            .map(|bounds| bounds.origin);
                                        shell.open_context_menu(
                                            &key_id, position, window, cx,
                                        );
                                        cx.stop_propagation();
                                    }
                                },
                            )),
                    );
                }
                let session_bounds = self.workspace_shell.session_bounds.clone();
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
        let daemon_label = crate::ui::sidebar::daemon_count_label(daemon_count);
        let count_selector = format!("workspaces-daemon-count-{daemon_label}");
        content
            .child(
                crate::theme::typography(crate::theme::TextRole::Section)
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
            )
            .child(crate::ui::scrollbar::scrolled("workspace-tree", tree))
    }

    pub(super) fn render_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        crate::ui::count_render!(crate::ui::redraw_budget::View::TabBar);
        let now = cx.background_executor().now();
        let workspace = &mut self.workspace_shell;
        let model = &workspace.model;
        let remembered = model.active();
        let active = remembered.filter(|_| self.state.route == NavRoute::Workspace);
        let underline = workspace.underline.get_or_insert_with(|| {
            Tween::settled(0.0, Duration::from_millis(120), self.state.reduce_motion)
        });
        underline.set_reduce_motion(self.state.reduce_motion);
        underline.retarget_at(f32::from(active.is_some()), now);
        let opacity = underline.value_at(now);
        if underline.active_at(now) {
            window.request_animation_frame();
        }
        let target = active.and_then(|tab| {
            let idx = model.tabs().iter().position(|item| item == tab)?;
            Some((model.current()?.to_owned(), idx))
        });
        let remembered_left = remembered.map_or(0.0, |tab| {
            model
                .tabs()
                .iter()
                .take_while(|item| *item != tab)
                .fold(0.0, |left, _| left + TAB_WIDTH)
        });
        let workspace_changed = target.as_ref().is_some_and(|(id, _)| {
            workspace
                .scroll_target
                .as_ref()
                .is_none_or(|(previous, _)| id != previous)
        });
        if workspace_changed {
            workspace.underline_position = None;
        }
        let position = workspace.underline_position.get_or_insert_with(|| {
            Tween::settled(
                remembered_left,
                Duration::from_millis(200),
                self.state.reduce_motion,
            )
        });
        position.set_reduce_motion(self.state.reduce_motion);
        position.retarget_at(remembered_left, now);
        let underline_left = TAB_INSET + position.value_at(now) - remembered_left;
        if opacity > 0.0 && position.active_at(now) {
            window.request_animation_frame();
        }
        if target != workspace.scroll_target {
            if let Some((_, idx)) = &target {
                workspace.tab_scroll.scroll_to_item(*idx);
            }
            workspace.scroll_target = target;
        }
        workspace
            .tab_active
            .set(workspace.scroll_target.as_ref().map(|(_, index)| *index));

        let mut strip = div()
            .id("workspace-tabs")
            .debug_selector(|| "workspace-tabs".into())
            .h(unit(46.0))
            .flex_shrink_0()
            .flex()
            .overflow_x_scroll()
            .track_scroll(&workspace.tab_scroll)
            .border_b_1()
            .border_color(colors::BORDER_FAINT.to_hsla());
        for (index, tab) in model.tabs().iter().enumerate() {
            let is_active = Some(tab) == active;
            let focus_tab = tab.clone();
            let close_tab = tab.clone();
            let session = tab.session_id().and_then(|id| model.session(id));
            let foreign = session.and_then(|session| {
                (Some(session.workspace_id.as_str()) != model.current())
                    .then(|| model.workspace(&session.workspace_id))
                    .flatten()
            });
            let title = match tab {
                Tab::Session(_) => {
                    session.map_or_else(|| "Session".into(), |session| session_title(session))
                }
                Tab::Diff { path, .. } => {
                    path.rsplit(['/', '\\']).next().unwrap_or(path).to_owned()
                }
                Tab::NewSession => "New session".into(),
            };
            let mut label = div()
                .id(("tab-label", index))
                .debug_selector(|| format!("tab-label-{index}"))
                .keyboard_control()
                .flex_1()
                .min_w(px(0.0))
                .h_full()
                .flex()
                .flex_col()
                .justify_center()
                .cursor_pointer()
                .on_click(cx.listener(move |shell, _, _, cx| {
                    shell.change_workspace_tabs(cx, |model| model.open(focus_tab.clone()));
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(unit(7.0))
                        .children(matches!(tab, Tab::Diff { .. }).then(|| {
                            icon(
                                IconName::FileDiff,
                                if is_active {
                                    colors::TEXT
                                } else {
                                    colors::TEXT_2
                                },
                            )
                            .size(unit(12.0))
                            .flex_shrink_0()
                        }))
                        .child(div().min_w(px(0.0)).truncate().child(title)),
                )
                .children(foreign.map(|ws| {
                    div()
                        .truncate()
                        .text_size(unit(10.0))
                        .line_height(unit(13.0))
                        .font_family(self.fonts.mono.clone())
                        .text_color(workspace_color(&ws.id))
                        .child(ws.name.clone())
                }));
            if let Tab::Diff { path, .. } = tab {
                label = label
                    .font_family(self.fonts.mono.clone())
                    .text_size(unit(12.0))
                    .tooltip(sync_tooltip(path.clone().into()));
            }
            strip = strip.child(
                div()
                    .debug_selector(move || format!("tab-{index}"))
                    .relative()
                    .flex()
                    .items_center()
                    .gap(unit(4.0))
                    .w(unit(TAB_WIDTH))
                    .flex_shrink_0()
                    .px(unit(TAB_INSET))
                    .text_size(unit(13.0))
                    .text_color(
                        if is_active {
                            colors::TEXT
                        } else {
                            colors::TEXT_3
                        }
                        .to_hsla(),
                    )
                    .child(label)
                    .child(
                        div()
                            .id(("close-tab", index))
                            .debug_selector(|| format!("close-tab-{index}"))
                            .keyboard_control()
                            .cursor_pointer()
                            .px(unit(2.0))
                            .hover(|style| style.text_color(colors::TEXT.to_hsla()))
                            .on_click(cx.listener(move |shell, _, _, cx| {
                                if shell.workspace_shell.model.close(&close_tab) {
                                    shell.watch_selected_session(cx);
                                    shell.save_workspace_tabs();
                                    cx.notify();
                                }
                            }))
                            .child("×"),
                    )
                    .children((Some(tab) == remembered && opacity > 0.0).then(|| {
                        div()
                            .absolute()
                            .bottom(px(0.0))
                            .left(unit(underline_left))
                            .w(unit(128.0))
                            .opacity(opacity)
                            .h(unit(2.0))
                            .bg(colors::TEXT.to_hsla())
                    })),
            );
        }
        let free_area = TitleBar::new(window, cx).drag_area("title-drag-tabs", window, cx);
        strip = strip.children(free_area.map(|area| area.flex_1().h_full()));
        div()
            .flex()
            .items_center()
            .child(crate::ui::scrollbar::scrollbars_for(
                "workspace-tabs",
                crate::ui::scrollbar::ScrollSource::Handle(workspace.tab_scroll.clone()),
                TabViewport {
                    scroll: workspace.tab_scroll.clone(),
                    active: workspace.tab_active.clone(),
                    width: workspace.tab_viewport_width.clone(),
                    child: strip.flex_1().min_w_0().into_any_element(),
                },
            ))
            .child(self.panel_button(window, cx))
    }

    fn switch_selection(
        &mut self,
        session_id: String,
        control: SelectionControl,
        id: String,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.workspace_shell.selection_menu = None;
        self.workspace_shell.selection_index = 0;
        cx.notify();
        let request = self.tokio_rt.spawn(async move {
            match control {
                SelectionControl::Model => client
                    .session_set_model(SessionSetModelParams {
                        session_id,
                        model_id: id,
                    })
                    .await
                    .map(|reply| reply.session),
                SelectionControl::Mode => client
                    .session_set_mode(SessionSetModeParams {
                        session_id,
                        mode_id: id,
                    })
                    .await
                    .map(|reply| reply.session),
            }
        });
        cx.spawn(async move |this, cx| {
            let result = request.await;
            drop(this.update(cx, |shell, cx| {
                match result {
                    Ok(Ok(session)) => shell.workspace_shell.model.refresh_session(session),
                    Ok(Err(err)) => shell.show_toast(err.to_string(), true, cx),
                    Err(err) => shell.show_toast(err.to_string(), true, cx),
                }
                cx.notify();
            }));
        })
        .detach();
    }

    fn render_selection_control(
        &self,
        session_id: &str,
        control: SelectionControl,
        selection: &SessionSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let menu = (session_id.to_owned(), control);
        let open = self.workspace_shell.selection_menu.as_ref() == Some(&menu);
        let label = control.label();
        let current = selection
            .available
            .iter()
            .find(|option| option.id == selection.current_id)
            .map_or(selection.current_id.as_str(), |option| option.name.as_str());
        let current_selector = format!("session-current-{label}-{}", selection.current_id);
        let trigger = shared_button(label, Button::Quiet, true, window, cx)
            .debug_selector(move || format!("session-select-{label}"))
            .h(unit(28.0))
            .px(unit(11.0))
            .rounded_full()
            .gap(unit(4.0))
            .child(
                div()
                    .id("current-choice")
                    .debug_selector(move || current_selector)
                    .child(format!("{current} ▾")),
            )
            .on_click(cx.listener(move |shell, _, _, cx| {
                shell.workspace_shell.selection_menu = (!open).then(|| menu.clone());
                shell.workspace_shell.selection_index = 0;
                shell.workspace_shell.selection_scroll = ScrollHandle::new();
                cx.notify();
            }));
        let option_ids: Vec<String> = selection
            .available
            .iter()
            .map(|option| option.id.clone())
            .collect();
        let option_count = option_ids.len();
        let highlighted = self
            .workspace_shell
            .selection_index
            .min(option_count.saturating_sub(1));
        let key_session_id = session_id.to_owned();
        let mut anchor = div().relative().child(trigger).on_key_down(cx.listener(
            move |shell, event: &KeyDownEvent, window, cx| {
                if !open {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "escape" => {
                        shell.workspace_shell.selection_menu = None;
                        cx.notify();
                        cx.stop_propagation();
                        window.prevent_default();
                    }
                    "down" if option_count > 0 => {
                        let next = (highlighted + 1) % option_count;
                        shell.workspace_shell.selection_index = next;
                        shell.workspace_shell.selection_scroll.scroll_to_item(next);
                        cx.notify();
                        cx.stop_propagation();
                        window.prevent_default();
                    }
                    "up" if option_count > 0 => {
                        let previous = (highlighted + option_count - 1) % option_count;
                        shell.workspace_shell.selection_index = previous;
                        shell
                            .workspace_shell
                            .selection_scroll
                            .scroll_to_item(previous);
                        cx.notify();
                        cx.stop_propagation();
                        window.prevent_default();
                    }
                    "enter" | "space" => {
                        if let Some(id) = option_ids.get(highlighted).cloned() {
                            shell.workspace_shell.selection_menu = None;
                            shell.workspace_shell.selection_index = 0;
                            shell.switch_selection(key_session_id.clone(), control, id, cx);
                            if let Some(focus) =
                                shell.workspace_shell.sessions.draft_focus(&key_session_id)
                            {
                                window.focus(&focus, cx);
                            }
                            cx.stop_propagation();
                            window.prevent_default();
                        }
                    }
                    _ => {}
                }
            },
        ));
        if open {
            let list_name = format!("session-selection-options-{label}");
            let mut list = div()
                .id(gpui::SharedString::from(list_name.clone()))
                .flex()
                .flex_col()
                .gap(unit(1.0));
            for (index, option) in selection.available.iter().enumerate() {
                let id = option.id.clone();
                let name = option.name.clone();
                let current = option.id == selection.current_id;
                let selector = format!("session-option-{label}-{id}");
                let session_id = session_id.to_owned();
                list = list.child(
                    div()
                        .id(gpui::ElementId::named_usize(
                            match control {
                                SelectionControl::Model => "session-model-option",
                                SelectionControl::Mode => "session-mode-option",
                            },
                            index,
                        ))
                        .debug_selector(move || selector)
                        .keyboard_control()
                        .cursor_pointer()
                        .h(unit(30.0))
                        .px(unit(10.0))
                        .rounded(unit(8.0))
                        .flex()
                        .items_center()
                        .bg(if index == highlighted {
                            colors::BG_HOVER.to_hsla()
                        } else {
                            colors::TRANSPARENT.to_hsla()
                        })
                        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                        .child(if current { format!("✓ {name}") } else { name })
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            shell.switch_selection(session_id.clone(), control, id.clone(), cx);
                        })),
                );
            }
            let popover = div()
                .id(gpui::SharedString::from(format!(
                    "session-selection-{label}"
                )))
                .debug_selector(move || format!("session-selection-{label}"))
                .on_mouse_down_out(cx.listener(|shell, _, _, cx| {
                    if shell.workspace_shell.selection_menu.take().is_some() {
                        cx.notify();
                    }
                }))
                .absolute()
                .left(unit(0.0))
                .bottom(unit(34.0))
                .w(unit(220.0))
                .p(unit(5.0))
                .flex()
                .flex_col()
                .child(crate::ui::scrollbar::scrollbars_for(
                    list_name,
                    crate::ui::scrollbar::ScrollSource::Handle(
                        self.workspace_shell.selection_scroll.clone(),
                    ),
                    list.max_h(unit(220.0))
                        .overflow_y_scroll()
                        .track_scroll(&self.workspace_shell.selection_scroll),
                ));
            anchor = anchor.child(gpui::deferred(crate::ui::components::Popover(
                match control {
                    SelectionControl::Model => "model-entry",
                    SelectionControl::Mode => "mode-entry",
                },
                popover,
            )));
        }
        anchor
    }

    fn render_role_button(
        session: &zaino_protocol::SessionDto,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let label = session.role.as_deref().unwrap_or("Default").to_owned();
        div().child(
            shared_button("session-role", Button::Quiet, true, window, cx)
                .debug_selector(|| "session-role".into())
                .h(unit(28.0))
                .px(unit(11.0))
                .rounded_full()
                .child(label)
                .on_click(cx.listener(|shell, _, _, cx| {
                    shell.workspace_shell.selection_menu = None;
                    shell.open_effective_panel(cx);
                })),
        )
    }

    pub(super) fn render_workspace_content(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        now: Instant,
    ) -> Div {
        div().size_full().flex().child(
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(self.workspace_body(window, cx, now)),
        )
    }

    fn workspace_body(&mut self, window: &mut Window, cx: &mut Context<Self>, now: Instant) -> Div {
        let active = self.workspace_shell.model.active().cloned();
        if matches!(active, Some(Tab::Diff { .. })) {
            return self.render_diff(window, cx);
        }
        if let Some(Tab::Session(id)) = active.as_ref()
            && let Some(session) = self.workspace_shell.model.session(id).cloned()
        {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .child(self.render_session_metadata(&session, cx))
                .children(session.policy_rules_unenforced.then(|| {
                    div()
                        .debug_selector(|| "session-policy-rules-notice".into())
                        .w_full()
                        .max_w(unit(660.0))
                        .px(unit(20.0))
                        .py(unit(6.0))
                        .text_size(unit(12.0))
                        .text_color(colors::WARNING.to_hsla())
                        .child(
                            "This Harness may skip some policy rules. Use Store hooks for required checks.",
                        )
                }))
                .child(self.render_session_timeline(
                    &session,
                    window, cx,
                ))
                .children(session.error.as_ref().map(|error| {
                    div()
                        .w_full()
                        .max_w(unit(660.0))
                        .px(unit(20.0))
                        .pb(unit(10.0))
                        .text_color(colors::DANGER.to_hsla())
                        .child(error.clone())
                }))
                .child(self.render_composer(&session, window, cx, now));
        }
        let text = match active {
            Some(Tab::Session(id)) => self
                .workspace_shell
                .model
                .session(&id)
                .map_or_else(|| "Session".into(), |session| session_title(session)),
            Some(Tab::Diff { path, .. }) => path,
            Some(Tab::NewSession) => return self.render_new_session(window, cx),
            None => "No open tabs. Pick a session on the left.".into(),
        };
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .flex_col()
            .gap(unit(12.0))
            .text_color(colors::TEXT_2.to_hsla())
            .child(
                div()
                    .id("workspace-placeholder")
                    .debug_selector(|| "workspace-no-tabs".to_owned())
                    .child(text),
            )
    }

    fn render_session_selections(
        &self,
        session: &zaino_protocol::SessionDto,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut controls = div().flex().items_center().gap(unit(6.0));
        for (control, selection) in [
            (SelectionControl::Model, &session.model),
            (SelectionControl::Mode, &session.mode),
        ] {
            if let Some(selection) = selection.as_ref().filter(|s| !s.available.is_empty()) {
                controls = controls.child(self.render_selection_control(
                    &session.id,
                    control,
                    selection,
                    window,
                    cx,
                ));
            }
        }
        controls.child(Self::render_role_button(session, window, cx))
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
impl ZainoShell {
    pub(in crate::ui::shell) fn screenshot_open_selection_menu(
        &mut self,
        model: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(Tab::Session(id)) = self.workspace_shell.model.active().cloned() else {
            return;
        };
        self.workspace_shell.selection_menu = Some((
            id,
            if model {
                SelectionControl::Model
            } else {
                SelectionControl::Mode
            },
        ));
        self.workspace_shell.selection_index = 0;
        cx.notify();
    }

    pub(in crate::ui::shell) fn screenshot_close_selection_menu(&mut self, cx: &mut Context<Self>) {
        self.workspace_shell.selection_menu = None;
        cx.notify();
    }
}

fn sidebar_progress_line(
    id: &str,
    line: &SidebarProgressLine,
    phase: f32,
    shown: &str,
    previous: Option<&str>,
    fonts: &FontFamilies,
    time: &crate::ui::relative_clock::TicketTime,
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

fn workspace_color(id: &str) -> gpui::Hsla {
    let palette = colors::WORKSPACE_PALETTE;
    let hash = id.bytes().fold(0usize, |hash, byte| {
        hash.wrapping_mul(31).wrapping_add(usize::from(byte))
    });
    palette[hash % palette.len()].to_hsla()
}

pub(super) fn session_title(session: &zaino_protocol::SessionDto) -> String {
    session.title.clone().unwrap_or_else(|| session.id.clone())
}

fn session_status(
    state: SessionStateKind,
) -> (
    crate::theme::ColorToken,
    Option<&'static str>,
    crate::theme::ColorToken,
) {
    match state {
        SessionStateKind::NeedsYou => (colors::ACCENT, Some("Allow?"), colors::ACCENT_TEXT),
        SessionStateKind::Running => (colors::SUCCESS, Some("now"), colors::TEXT_MUTED),
        SessionStateKind::WaitingForReply => (colors::INFO, Some("Reply"), colors::TEXT_MUTED),
        SessionStateKind::Error => (colors::DANGER, Some("Error"), colors::DANGER),
        SessionStateKind::Idle => (colors::IDLE, None, colors::TEXT_MUTED),
    }
}

#[cfg(all(test, debug_assertions))]
mod tests;
