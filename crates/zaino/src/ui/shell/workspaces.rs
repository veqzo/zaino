use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, Bounds, Context, Div, Element, ElementId, FocusHandle, GlobalElementId,
    InspectorElementId, InteractiveElement as _, IntoElement as _, KeyDownEvent, LayoutId,
    ParentElement as _, Pixels, ScrollHandle, StatefulInteractiveElement as _, Styled as _, Window,
    div, px,
};
use zaino_protocol::{
    SessionSelection, SessionSetModeParams, SessionSetModelParams, SessionStateKind,
};

use super::ZainoShell;
use crate::assets::IconName;
use crate::daemon_client::DaemonClient;
use crate::model::workspaces::{ListFeed, Tab, TabLayout, WorkspaceSnapshot, Workspaces};
use crate::model::{ConnectionState, NavRoute};
use crate::motion::Tween;
use crate::theme::{colors, unit};
use crate::ui::KeyboardControl as _;
use crate::ui::components::{Button, button as shared_button, icon};
use crate::ui::sync_row::sync_tooltip;
use crate::ui::title_bar::TitleBar;

mod diff;
mod new_session;
pub(super) mod session;
pub(super) use diff::{RightPanel, RightPanelModel, right_panel_key, right_panel_snapshot};
pub(in crate::ui::shell) use session::island::IslandView;

const TAB_WIDTH: f32 = 160.0;
const TAB_INSET: f32 = 16.0;
const WORKSPACE_REFRESH: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(super) struct WorkspaceShell {
    pub(super) model: crate::model::shared::Shared<Workspaces>,
    new_session: new_session::Draft,
    drawer: diff::Drawer,
    pub(super) collapsed: BTreeSet<String>,
    tab_scroll: ScrollHandle,
    scroll_target: Option<(String, usize)>,
    tab_viewport_width: Rc<Cell<Option<Pixels>>>,
    tab_active: Rc<Cell<Option<usize>>>,
    underline: Option<Tween>,
    underline_position: Option<Tween>,
    pub(super) path: Option<PathBuf>,
    loaded: bool,
    #[cfg(all(test, debug_assertions))]
    layout_load: Option<tokio::sync::oneshot::Receiver<()>>,
    pub(super) watch: Option<gpui::Task<()>>,
    pub(super) save: Option<tokio::task::JoinHandle<()>>,
    selection_menu: Option<(String, SelectionControl)>,
    selection_index: usize,
    selection_scroll: ScrollHandle,
    pub(super) session_focus: BTreeMap<String, FocusHandle>,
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
    pub(super) fn watch_workspaces(
        &mut self,
        client: Arc<dyn DaemonClient>,
        cx: &mut Context<Self>,
    ) {
        let daemon = self.daemon.clone();
        self.workspace_shell.model.mark_reconnected();
        let path = self.workspace_shell.path.clone();
        let load = !self.workspace_shell.loaded;
        let runtime = self.tokio_rt.clone();
        let executor = cx.background_executor().clone();
        let announces = matches!(
            &*self.connection,
            ConnectionState::Connected { capabilities, .. } if capabilities.list_notifications
        );
        let mut lists = ListFeed::new(client.as_ref(), announces);
        #[cfg(all(test, debug_assertions))]
        let layout_load = self.workspace_shell.layout_load.take();
        self.workspace_shell.watch = Some(cx.spawn(async move |this, cx| {
            if load {
                #[cfg(all(test, debug_assertions))]
                if let Some(held) = layout_load {
                    drop(held.await);
                }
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
                                for id in ids {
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
                    shell.flush_deferred_session_events(cx);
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
        let previous_workspace = self.workspace_shell.model.current().map(str::to_owned);
        if !self.workspace_shell.model.remove_workspace(workspace_id) {
            return false;
        }
        if previous_workspace.as_deref() != self.workspace_shell.model.current() {
            self.workspace_shell.new_session.clear_status();
        }
        self.workspace_shell.collapsed.remove(workspace_id);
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

    pub(crate) fn change_workspace_tabs(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Workspaces) -> bool,
    ) {
        let previous = self.workspace_shell.model.layout.clone();
        let previous_workspace = self.workspace_shell.model.current().map(str::to_owned);
        if change(&mut self.workspace_shell.model) {
            if previous_workspace.as_deref() != self.workspace_shell.model.current() {
                self.workspace_shell.new_session.clear_status();
            }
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

    pub(crate) fn toggle_workspace_group(&mut self, id: &str, cx: &mut Context<Self>) {
        let current = self.workspace_shell.model.current() == Some(id);
        if !self.workspace_shell.collapsed.remove(id) && current {
            self.workspace_shell.collapsed.insert(id.to_owned());
        }
        self.report_shown_sessions();
        self.change_workspace_tabs(cx, |model| model.select_workspace(id));
    }

    pub(crate) fn sidebar_click_session(
        &mut self,
        id: &str,
        in_new_tab: bool,
        position: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected = self.state.route == NavRoute::Workspace
            && self
                .workspace_shell
                .model
                .active()
                .and_then(Tab::session_id)
                == Some(id);
        let has_binding = self.show_github_tickets(cx)
            && self
                .workspace_shell
                .model
                .session(id)
                .and_then(|session| session.progress.as_ref())
                .and_then(|progress| progress.binding.as_ref())
                .is_some();
        if selected && has_binding && !in_new_tab {
            self.open_ticket_details(
                id,
                crate::ui::views::ticket_details::TicketDetailsAnchor::Sidebar,
                position,
                window,
                cx,
            );
        } else {
            self.change_workspace_tabs(cx, |model| model.open_session(id, in_new_tab));
        }
    }

    pub(super) fn open_new_session_tab(&mut self, cx: &mut Context<Self>) {
        if self.connection.is_connected() {
            self.change_workspace_tabs(cx, |model| model.open(Tab::NewSession));
            self.update_lineups(None, cx);
        }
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
            crate::ui::next_motion_frame(window);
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
            crate::ui::next_motion_frame(window);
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

    fn selection_display_name(selection: &SessionSelection) -> &str {
        selection
            .available
            .iter()
            .find(|option| option.id == selection.current_id)
            .map(|option| option.name.as_str())
            .or_else(|| selection.current_name.as_deref().filter(|n| !n.is_empty()))
            .unwrap_or(selection.current_id.as_str())
    }

    fn render_stored_selection(
        control: SelectionControl,
        selection: &SessionSelection,
    ) -> gpui::Stateful<Div> {
        let label = control.label();
        let text = format!("{} ▾", Self::selection_display_name(selection));
        let arrow = (text.len() - "▾".len())..text.len();
        let highlight = gpui::HighlightStyle {
            color: Some(colors::TRANSPARENT.to_hsla()),
            ..Default::default()
        };
        div()
            .id(gpui::SharedString::from(format!("session-stored-{label}")))
            .debug_selector(move || format!("session-stored-{label}"))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .h(unit(28.0))
            .px(unit(11.0))
            .rounded_full()
            .text_size(unit(12.0))
            .text_color(colors::TEXT_MUTED.to_hsla())
            .child(
                gpui::StyledText::new(gpui::SharedString::from(text))
                    .with_highlights([(arrow, highlight)]),
            )
            .tooltip(sync_tooltip(
                "You can change this after the next message starts the agent".into(),
            ))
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
        let current = Self::selection_display_name(selection);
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
            anchor = anchor.child(crate::ui::layers::Layer::Popover.raise(
                crate::ui::components::Popover(
                    match control {
                        SelectionControl::Model => "model-entry",
                        SelectionControl::Mode => "mode-entry",
                    },
                    popover,
                ),
            ));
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

    fn workspace_body(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        _now: Instant,
    ) -> Div {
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
                .child(self.message_view(cx))
                .children(session.error.as_ref().map(|error| {
                    div()
                        .w_full()
                        .max_w(unit(660.0))
                        .px(unit(20.0))
                        .pb(unit(10.0))
                        .text_color(colors::DANGER.to_hsla())
                        .child(error.clone())
                }))
                .child(self.composer_view(cx));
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
            let Some(selection) = selection.as_ref() else {
                continue;
            };
            if selection.available.is_empty() {
                if !selection.current_id.is_empty() {
                    controls = controls.child(Self::render_stored_selection(control, selection));
                }
            } else {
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

pub(crate) fn workspace_color(id: &str) -> gpui::Hsla {
    let palette = colors::WORKSPACE_PALETTE;
    let hash = id.bytes().fold(0usize, |hash, byte| {
        hash.wrapping_mul(31).wrapping_add(usize::from(byte))
    });
    palette[hash % palette.len()].to_hsla()
}

pub(crate) fn session_title(session: &zaino_protocol::SessionDto) -> String {
    session.title.clone().unwrap_or_else(|| session.id.clone())
}

pub(crate) fn session_status(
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
