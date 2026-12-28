//! Lineup controls and per-Daemon results.

mod rows;
#[cfg(all(test, debug_assertions))]
mod tests;

use rows::{harness_details, orb_roles, role_label, sorted_roles};

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::future::join_all;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement as _,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Subscription,
    WeakEntity, Window, div,
};
use zaino_protocol::{
    HarnessKind, LineupActivateParams, LineupAssignmentDto, LineupDto, LineupListResult,
    LineupUpdateParams,
};

use crate::assets::{FontFamilies, IconName};
use crate::daemon_client::{DaemonClient, DaemonClientError};
use crate::harness_look::{harness_icon, harness_look};
use crate::motion::Tween;
use crate::motion::orb::{BOX_HEIGHT, BOX_WIDTH};
use crate::theme::{ColorToken, colors, unit};
use crate::ui::KeyboardControl as _;
use crate::ui::components::{icon, surface};
use crate::ui::orb::{Orb, OrbRole};

use super::ZainoShell;

const CELL_WIDTH: f32 = 156.0;
const CELL_HEIGHT: f32 = 30.0;
const SWITCH_PADDING: f32 = 3.0;
const HIGHLIGHT_DURATION: Duration = Duration::from_millis(240);

use crate::model::shared::DaemonLineups;

fn error_message(error: DaemonClientError) -> String {
    match error {
        DaemonClientError::Rpc { message, .. } => message,
        other => other.to_string(),
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct RoleEditor {
    lineup_id: String,
    role: String,
    harness: String,
    model: String,
    saving: bool,
    error: Option<String>,
}

pub(super) struct Lineups {
    pub(super) daemons: crate::model::shared::Shared<Vec<DaemonLineups>>,
    clients: Vec<Arc<dyn DaemonClient>>,
    task: Option<gpui::Task<()>>,
    save_task: Option<gpui::Task<()>>,
    refresh_pending: bool,
    pending_switch: Option<String>,
    choice: Option<String>,
    pub(super) role: Option<String>,
    editor: Option<RoleEditor>,
    pub(super) highlight: Rc<RefCell<Option<Tween>>>,
    pub(super) orb: Entity<Orb>,
    pub(super) orb_bounds: crate::ui::animation_slot::AnimationSlot,
}

impl Lineups {
    pub(super) fn new(
        cx: &mut Context<ZainoShell>,
        orb_bounds: crate::ui::animation_slot::AnimationSlot,
    ) -> Self {
        Self {
            daemons: crate::model::shared::Shared::default(),
            clients: Vec::new(),
            task: None,
            save_task: None,
            refresh_pending: false,
            pending_switch: None,
            choice: None,
            role: None,
            editor: None,
            highlight: Rc::new(RefCell::new(None)),
            orb: cx.new(|_| Orb::new()),
            orb_bounds,
        }
    }

    pub(super) fn set_page_visible(&mut self, visible: bool, cx: &mut Context<ZainoShell>) {
        let changed = self.orb.update(cx, |orb, _| orb.set_page_visible(visible));
        if changed {
            self.orb.update(cx, |_, cx| cx.notify());
        }
    }

    pub(super) fn refresh_orb(&self, cx: &mut Context<ZainoShell>) {
        self.orb.update(cx, |_, cx| cx.notify());
    }

    pub(super) fn toggle_role(&mut self, role: &str) {
        self.role = if self.role.as_deref() == Some(role) {
            None
        } else {
            Some(role.to_owned())
        };
    }

    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(super) fn freeze_orb(
        &mut self,
        angle: f32,
        sweep: Option<f32>,
        cx: &mut Context<ZainoShell>,
    ) {
        self.orb
            .update(cx, |orb, _| orb.freeze_for_screenshot(angle, sweep));
    }

    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(super) fn settle_highlight_for_screenshot(&mut self) {
        *self.highlight.borrow_mut() = None;
    }

    pub(super) fn first_error(&self) -> Option<&str> {
        let daemon = self.daemons.first()?;
        daemon
            .load_error
            .as_deref()
            .or(daemon.activation_error.as_deref())
    }

    pub(super) fn first_status(&self) -> Option<&LineupListResult> {
        self.daemons.first()?.status.as_ref()
    }

    pub(super) fn busy(&self) -> bool {
        self.task.is_some()
    }

    pub(super) fn set_daemons(&mut self, daemons: Vec<(String, Arc<dyn DaemonClient>)>) {
        self.clients = daemons.iter().map(|(_, client)| client.clone()).collect();
        self.daemons.replace(
            daemons
                .into_iter()
                .map(|(label, _)| DaemonLineups {
                    label,
                    status: None,
                    load_error: None,
                    activation_error: None,
                })
                .collect(),
        );
        self.task = None;
        self.save_task = None;
        self.refresh_pending = false;
        self.pending_switch = None;
        self.choice = None;
        self.role = None;
        self.editor = None;
        *self.highlight.borrow_mut() = None;
    }
}

impl ZainoShell {
    pub(super) fn open_lineup_editor(
        &mut self,
        lineup_id: String,
        role: String,
        harness: String,
        model: String,
        cx: &mut Context<Self>,
    ) {
        self.lineups.editor = Some(RoleEditor {
            lineup_id,
            role,
            harness,
            model,
            saving: false,
            error: None,
        });
        self.workspace_shell.refresh_lists.notify_one();
        cx.notify();
    }

    pub(super) fn set_lineup_editor_model(&mut self, model: &str, cx: &mut Context<Self>) {
        if let Some(editor) = &mut self.lineups.editor {
            model.clone_into(&mut editor.model);
            editor.error = None;
            cx.notify();
        }
    }

    pub(super) fn close_lineup_editor(&mut self, cx: &mut Context<Self>) {
        if self.lineups.editor.take().is_some() {
            cx.notify();
        }
    }

    pub(super) fn set_lineup_editor_harness(&mut self, harness: &str, cx: &mut Context<Self>) {
        if let Some(editor) = &mut self.lineups.editor {
            harness.clone_into(&mut editor.harness);
            editor.model.clear();
            editor.error = None;
            cx.notify();
        }
    }

    fn fail_lineup_editor(&mut self, message: String, cx: &mut Context<Self>) {
        if let Some(editor) = &mut self.lineups.editor {
            editor.saving = false;
            editor.error = Some(message);
        }
        cx.notify();
    }

    pub(super) fn save_lineup_editor(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.lineups.editor.clone() else {
            return;
        };
        if editor.saving {
            return;
        }
        let Some(index) = self.lineups.daemons.iter().position(|daemon| {
            daemon.status.as_ref().is_some_and(|status| {
                status
                    .lineups
                    .iter()
                    .any(|lineup| lineup.id == editor.lineup_id)
            })
        }) else {
            self.fail_lineup_editor("Lineup is no longer available".into(), cx);
            return;
        };
        let Some(client) = self.lineups.clients.get(index).cloned() else {
            self.fail_lineup_editor("Lineup Daemon is not connected".into(), cx);
            return;
        };
        let model = editor.model.trim().to_owned();
        let params = LineupUpdateParams {
            id: editor.lineup_id,
            role: editor.role,
            harness: editor.harness,
            model: (!model.is_empty()).then_some(model),
        };
        if let Some(editor) = &mut self.lineups.editor {
            editor.saving = true;
            editor.error = None;
        }
        cx.notify();
        let request = self
            .tokio_rt
            .spawn(async move { client.lineup_update(params).await });
        self.lineups.save_task = Some(cx.spawn(async move |this, cx| {
            let result = request.await;
            drop(this.update(cx, |shell, cx| {
                shell.lineups.save_task = None;
                match result {
                    Ok(Ok(status)) => {
                        if let Some(daemon) = shell.lineups.daemons.get_mut(index) {
                            daemon.status = Some(status);
                            daemon.load_error = None;
                            daemon.activation_error = None;
                        }
                        shell.lineups.editor = None;
                        shell.sync_new_session(cx);
                        cx.notify();
                    }
                    Ok(Err(error)) => shell.fail_lineup_editor(error_message(error), cx),
                    Err(_) => shell.fail_lineup_editor("Lineup update stopped".into(), cx),
                }
            }));
        }));
    }

    pub(super) fn update_lineups(&mut self, target: Option<String>, cx: &mut Context<Self>) {
        let lineups = &mut self.lineups;
        if lineups.daemons.is_empty() {
            return;
        }
        if lineups.task.is_some() {
            if let Some(target) = target {
                lineups.pending_switch = Some(target);
            } else {
                lineups.refresh_pending = true;
            }
            return;
        }
        let switching = target.is_some();
        let operation = if switching {
            LineupOperation::Activate
        } else {
            LineupOperation::Refresh
        };
        if switching {
            lineups.choice.clone_from(&target);
            lineups.role = None;
            for daemon in lineups.daemons.iter_mut() {
                daemon.activation_error = None;
            }
        }
        let clients = lineups.clients.clone();
        let request = self.tokio_rt.spawn(async move {
            join_all(clients.iter().map(|client| async {
                if let Some(id) = &target {
                    client
                        .lineup_activate(LineupActivateParams { id: id.clone() })
                        .await
                } else {
                    client.lineup_list().await
                }
            }))
            .await
        });
        lineups.task = Some(cx.spawn(async move |this, cx| {
            let results = request.await;
            drop(this.update(cx, |shell, cx| {
                let lineups = &mut shell.lineups;
                lineups.task = None;
                lineups.apply_results(results, operation);
                if matches!(operation, LineupOperation::Activate)
                    && let Some(status) = lineups.first_status()
                {
                    shell.usage.lineup_selected(status.active_id.as_deref());
                }
                let refresh_pending = std::mem::take(&mut lineups.refresh_pending);
                let pending_switch = lineups.pending_switch.take();
                shell.sync_new_session(cx);
                if refresh_pending {
                    if pending_switch.is_some() {
                        shell.lineups.pending_switch = pending_switch;
                    }
                    shell.update_lineups(None, cx);
                } else if let Some(target) = pending_switch {
                    shell.update_lineups(Some(target), cx);
                }
                cx.notify();
            }));
        }));
        cx.notify();
    }
}

#[derive(Clone, PartialEq)]
pub(super) struct LineupsSnapshot {
    daemons: Arc<Vec<DaemonLineups>>,
    choice: Option<String>,
    role: Option<String>,
    editor: Option<RoleEditor>,
    models: BTreeMap<String, Vec<String>>,
    busy: bool,
    table_height: Option<f32>,
    reduce_motion: bool,
    suggestion: Option<super::usage::QuietSuggestion>,
}

pub(super) struct LineupsPage {
    shell: WeakEntity<ZainoShell>,
    snapshot: Option<LineupsSnapshot>,
    highlight: Rc<RefCell<Option<Tween>>>,
    orb: Entity<Orb>,
    orb_bounds: crate::ui::animation_slot::AnimationSlot,
    usage_table: Entity<super::usage::UsageTable>,
    fonts: FontFamilies,
    model: Option<Subscription>,
    edit_focus: Option<gpui::FocusHandle>,
}

pub(super) fn lineups_snapshot_from(shell: &ZainoShell, reduce_motion: bool) -> LineupsSnapshot {
    LineupsSnapshot {
        daemons: shell.lineups.daemons.arc(),
        choice: shell.lineups.choice.clone(),
        role: shell.lineups.role.clone(),
        editor: shell.lineups.editor.clone(),
        models: shell.workspace_shell.model.model_catalogs().clone(),
        busy: shell.lineups.busy(),
        table_height: super::usage::table_height_design(&shell.usage),
        reduce_motion,
        suggestion: shell.usage.suggestion(&shell.lineups),
    }
}

/// Each Lineup once, in the order of the Daemons.
fn definitions(snapshot: &LineupsSnapshot) -> Vec<&LineupDto> {
    let mut definitions: Vec<&LineupDto> = Vec::new();
    for status in snapshot
        .daemons
        .iter()
        .filter_map(|daemon| daemon.status.as_ref())
    {
        for lineup in &status.lineups {
            if !definitions.iter().any(|existing| existing.id == lineup.id) {
                definitions.push(lineup);
            }
        }
    }
    definitions
}

/// The Lineup that every Daemon has active.
fn active_id(snapshot: &LineupsSnapshot) -> Option<&str> {
    snapshot
        .daemons
        .first()
        .and_then(|daemon| daemon.status.as_ref())
        .and_then(|status| status.active_id.as_deref())
        .filter(|id| {
            snapshot.daemons.iter().all(|daemon| {
                daemon
                    .status
                    .as_ref()
                    .and_then(|status| status.active_id.as_deref())
                    == Some(*id)
            })
        })
}

fn preview<'a>(snapshot: &LineupsSnapshot, definitions: &[&'a LineupDto]) -> Option<&'a LineupDto> {
    active_id(snapshot)
        .or(snapshot.choice.as_deref())
        .and_then(|id| definitions.iter().find(|lineup| lineup.id == id).copied())
        .or_else(|| definitions.first().copied())
}

fn selected_role<'a>(snapshot: &'a LineupsSnapshot, lineup: &LineupDto) -> Option<&'a str> {
    snapshot
        .role
        .as_deref()
        .filter(|role| lineup.roles.contains_key(*role))
}

impl LineupsPage {
    pub(super) fn new(
        shell: &Entity<ZainoShell>,
        fonts: FontFamilies,
        orb: Entity<Orb>,
        orb_bounds: crate::ui::animation_slot::AnimationSlot,
        highlight: Rc<RefCell<Option<Tween>>>,
        usage_table: Entity<super::usage::UsageTable>,
    ) -> Self {
        Self {
            shell: shell.downgrade(),
            snapshot: None,
            highlight,
            orb,
            orb_bounds,
            usage_table,
            fonts,
            model: None,
            edit_focus: None,
        }
    }

    pub(super) fn attach(
        &mut self,
        model: &Entity<Arc<Option<LineupsSnapshot>>>,
        cx: &mut Context<Self>,
    ) {
        self.model = Some(cx.observe(model, |view, model, cx| {
            if let Some(snapshot) = model.read(cx).as_ref().clone() {
                view.set_snapshot(snapshot, cx);
            }
        }));
        if let Some(snapshot) = model.read(cx).as_ref().clone() {
            self.set_snapshot(snapshot, cx);
        }
    }

    fn set_snapshot(&mut self, snapshot: LineupsSnapshot, cx: &mut Context<Self>) {
        if self.snapshot.as_ref() != Some(&snapshot) {
            self.sync_orb(&snapshot, cx);
            self.snapshot = Some(snapshot);
            cx.notify();
        }
    }

    /// Outside of a draw, because GPUI drops a notification from a draw.
    fn sync_orb(&self, snapshot: &LineupsSnapshot, cx: &mut Context<Self>) {
        let definitions = definitions(snapshot);
        let Some(lineup) = preview(snapshot, &definitions) else {
            return;
        };
        let selected = selected_role(snapshot, lineup).map(str::to_owned);
        let now = cx.background_executor().now();
        self.orb.update(cx, |orb, cx| {
            if orb.sync(orb_roles(lineup), selected, now) {
                cx.notify();
            }
        });
    }
}

impl ZainoShell {
    pub(super) fn render_lineups(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
        _now: Instant,
    ) -> gpui::Div {
        let _ = cx;
        div().size_full().child(
            self.lineups_page
                .clone()
                .cached(gpui::StyleRefinement::default().size_full()),
        )
    }
}

impl LineupsPage {
    fn highlight_switch(
        &self,
        mut switch: gpui::Stateful<gpui::Div>,
        definitions: &[&LineupDto],
        lineups: &LineupsSnapshot,
        motion_now: std::time::Instant,
        window: &mut Window,
    ) -> gpui::Stateful<gpui::Div> {
        let active = active_id(lineups);
        let reduce_motion = lineups.reduce_motion;
        if let Some(target) = active.and_then(|id| {
            definitions.iter().enumerate().find_map(|(index, lineup)| {
                (lineup.id == id)
                    .then(|| f32::from(u16::try_from(index).unwrap_or(u16::MAX)) * CELL_WIDTH)
            })
        }) {
            let mut highlight_state = self.highlight.borrow_mut();
            let highlight = highlight_state.get_or_insert_with(|| {
                Tween::settled_at(
                    SWITCH_PADDING + target,
                    HIGHLIGHT_DURATION,
                    reduce_motion,
                    motion_now,
                )
            });
            highlight.set_reduce_motion(reduce_motion);
            highlight.retarget_at(SWITCH_PADDING + target, motion_now);
            if highlight.active_at(motion_now) && window.is_visible() {
                crate::ui::next_motion_frame(window);
            }
            switch = switch.child(
                div()
                    .debug_selector(|| "lineup-switch-highlight".into())
                    .absolute()
                    .left(unit(highlight.value_at(motion_now)))
                    .top(unit(SWITCH_PADDING))
                    .w(unit(CELL_WIDTH))
                    .h(unit(CELL_HEIGHT))
                    .rounded(unit(9.0))
                    .bg(colors::BG_SEGMENT.to_hsla()),
            );
        } else {
            *self.highlight.borrow_mut() = None;
        }
        switch
    }
}

impl Render for LineupsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        crate::ui::count_render!(crate::ui::redraw_budget::View::Lineups);
        self.orb_bounds.age();
        let Some(snapshot) = self.snapshot.clone() else {
            return div();
        };
        if snapshot.editor.is_none() {
            self.edit_focus = None;
        }
        let lineups = &snapshot;
        let definitions = definitions(lineups);
        let active = active_id(lineups);
        let preview = preview(lineups, &definitions);
        let busy = lineups.busy;

        let motion_now = cx.background_executor().now();

        let mut switch = div()
            .id("lineup-switch")
            .debug_selector(|| "lineup-switch".into())
            .relative()
            .flex()
            .max_w_full()
            .flex_none()
            .overflow_x_scroll()
            .p(unit(SWITCH_PADDING))
            .rounded(unit(12.0))
            .border_1()
            .border_color(colors::BORDER_CARD.to_hsla())
            .bg(colors::BG_RAISED.to_hsla());
        switch = self.highlight_switch(switch, &definitions, lineups, motion_now, window);
        for lineup in &definitions {
            let id = lineup.id.as_str();
            let target = id.to_owned();
            let active_cell = active == Some(id);
            let cell_selector = format!("lineup-choice-{id}");
            let shell = self.shell.clone();
            let button = div()
                .id(cell_selector.clone())
                .debug_selector(move || cell_selector.clone())
                .w(unit(CELL_WIDTH))
                .flex_shrink_0()
                .h(unit(CELL_HEIGHT))
                .flex()
                .items_center()
                .justify_center()
                .rounded(unit(9.0))
                .text_size(unit(13.0))
                .truncate()
                .text_color(if active_cell {
                    colors::TEXT.to_hsla()
                } else {
                    colors::TEXT_3.to_hsla()
                })
                .when(!busy, |button| {
                    button
                        .tab_stop(true)
                        .keyboard_control()
                        .cursor_pointer()
                        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            if let Some(shell) = shell.upgrade() {
                                shell.update(cx, |shell, cx| {
                                    shell.update_lineups(Some(target.clone()), cx);
                                });
                            }
                        }))
                })
                .child(lineup.name.clone());
            switch = switch.child(button);
        }

        let mut body = div()
            .w_full()
            .max_w(unit(900.0))
            .mx_auto()
            .flex()
            .flex_col()
            .gap(unit(12.0));
        if let Some(suggestion) = &lineups.suggestion {
            let key = suggestion.key().clone();
            let target = suggestion.target();
            let shell = self.shell.clone();
            body = body.child(super::usage::render_quiet_suggestion(
                suggestion,
                cx.listener(move |_, _, _, cx| {
                    if let Some(shell) = shell.upgrade() {
                        shell.update(cx, |shell, cx| {
                            shell.confirm_suggestion(&key, &target, cx);
                        });
                    }
                }),
            ));
        }
        body = body.child(
            div()
                .flex()
                .justify_between()
                .items_center()
                .gap(unit(8.0))
                .child(
                    div()
                        .debug_selector(|| "lineup-title".into())
                        .flex_none()
                        .text_size(unit(22.0))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(colors::TEXT.to_hsla())
                        .child("Lineups"),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(unit(0.0))
                        .flex()
                        .justify_end()
                        .child(crate::ui::scrollbar::scrolled("lineup-switch", switch)),
                ),
        );
        if let Some(lineup) = preview {
            let selected_role = selected_role(lineups, lineup);
            body = body.child(self.render_lineup_card(lineup, selected_role, lineups, cx));
        } else if busy {
            body = body.child("Loading Lineups…");
        } else if lineups.daemons.is_empty() {
            body = body.child("The connected Daemon does not support Lineups.");
        } else if lineups.daemons.iter().any(|daemon| daemon.status.is_some()) {
            body = body.child("No Lineups in the Store.");
        }

        let daemon_rows = Self::daemon_rows(lineups);

        if let Some(height) = lineups.table_height {
            body = body.child(
                div().w_full().h(unit(height)).child(
                    self.usage_table
                        .clone()
                        .cached(gpui::StyleRefinement::default().size_full()),
                ),
            );
        }
        body = body.children(daemon_rows);

        div().size_full().child(crate::ui::scrollbar::scrolled(
            "lineup-page",
            div()
                .id("lineup-page")
                .debug_selector(|| "lineup-page".into())
                .size_full()
                .overflow_y_scroll()
                .px(unit(24.0))
                .py(unit(20.0))
                .text_size(unit(13.0))
                .line_height(gpui::relative(1.5))
                .text_color(colors::TEXT.to_hsla())
                .child(body),
        ))
    }
}

impl ZainoShell {
    pub(super) fn render_lineups_overlay(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        // An offline page replaces the cached Lineups page without rendering it.
        if self.state.route != crate::model::NavRoute::Lineups || !self.connection.is_connected() {
            return None;
        }
        let view = self
            .lineups
            .orb
            .clone()
            .cached(crate::ui::animation_slot::fill())
            .into_any_element();
        let _ = cx;
        crate::ui::animation_slot::overlay(&self.lineups.orb_bounds, || view)
    }
}

#[derive(Clone, Copy)]
enum LineupOperation {
    Activate,
    Refresh,
}

impl LineupsPage {
    fn model_editor_cell(
        &self,
        lineup: &LineupDto,
        role: &str,
        assignment: &LineupAssignmentDto,
        model: String,
        lineups: &LineupsSnapshot,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let model_selector = format!("lineup-role-model-{role}");
        let lineup_id = lineup.id.clone();
        let edit_role = role.to_owned();
        let edit_harness = assignment.harness.clone();
        let edit_model = assignment.model.clone().unwrap_or_default();
        let open_shell = self.shell.clone();
        let button = div()
            .id(format!("lineup-model-open-{role}"))
            .debug_selector(move || model_selector.clone())
            .keyboard_control()
            .cursor_pointer()
            .flex_none()
            .font_family(self.fonts.mono.clone())
            .font_features(crate::theme::mono_no_ligatures())
            .text_size(unit(12.0))
            .text_color(colors::TEXT_3.to_hsla())
            .hover(|style| style.text_color(colors::TEXT_2.to_hsla()))
            .child(model)
            .on_click(cx.listener(move |page, _, window, cx| {
                let focus = cx.focus_handle().tab_stop(true);
                page.edit_focus = Some(focus.clone());
                if let Some(shell) = open_shell.upgrade() {
                    let lineup_id = lineup_id.clone();
                    let role = edit_role.clone();
                    let harness = edit_harness.clone();
                    let model = edit_model.clone();
                    shell.update(cx, |shell, cx| {
                        shell.open_lineup_editor(lineup_id, role, harness, model, cx);
                    });
                }
                window.focus(&focus, cx);
            }));
        let mut cell = div().relative().flex_none().child(button);
        if let Some(editor) = lineups
            .editor
            .as_ref()
            .filter(|editor| editor.lineup_id == lineup.id && editor.role == role)
        {
            let models = lineups
                .models
                .get(&editor.harness)
                .map_or(&[][..], Vec::as_slice);
            let popover = self.model_editor_popover(role, editor, models, cx);
            cell = cell.child(crate::ui::layers::Layer::Popover.raise(
                crate::ui::components::Popover("lineup-model-entry", popover),
            ));
        }
        cell
    }

    fn model_editor_popover(
        &self,
        role: &str,
        editor: &RoleEditor,
        models: &[String],
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let close_shell = self.shell.clone();
        let choose_shell = self.shell.clone();
        let editor_selector = format!("lineup-editor-{role}");
        let mut popover = div()
            .id(editor_selector.clone())
            .debug_selector(move || editor_selector.clone())
            .on_mouse_down_out(cx.listener(move |page, _, _, cx| {
                page.edit_focus = None;
                if let Some(shell) = close_shell.upgrade() {
                    shell.update(cx, ZainoShell::close_lineup_editor);
                }
            }))
            .absolute()
            .right(unit(0.0))
            .top(unit(24.0))
            .w(unit(240.0))
            .p(unit(5.0))
            .flex()
            .flex_col()
            .gap(unit(4.0));
        popover = popover.child(self.harness_choices(&editor.harness, cx));
        if let Some(focus) = self.edit_focus.as_ref() {
            popover = popover.child(self.model_input_field(role, &editor.model, focus));
        }
        popover = popover.children(crate::ui::components::model_choices(
            "lineup-model-options",
            models,
            move |id, _window, cx| {
                if let Some(shell) = choose_shell.upgrade() {
                    let id = id.to_owned();
                    shell.update(cx, |shell, cx| {
                        shell.set_lineup_editor_model(&id, cx);
                    });
                }
            },
        ));
        if let Some(error) = &editor.error {
            let error_selector = format!("lineup-role-error-{role}");
            popover = popover.child(
                div()
                    .debug_selector(move || error_selector.clone())
                    .text_size(unit(11.0))
                    .text_color(colors::DANGER.to_hsla())
                    .child(error.clone()),
            );
        }
        popover.child(self.model_editor_actions(role, editor.saving, cx))
    }

    fn harness_choices(&self, selected: &str, cx: &mut Context<Self>) -> gpui::Div {
        let mut choices = div().flex().flex_wrap().gap(unit(3.0));
        for harness in HarnessKind::ALL {
            let harness_id = harness.as_str();
            let choice_selector = format!("lineup-harness-choice-{harness_id}");
            let is_selected = selected == harness_id;
            let choose_shell = self.shell.clone();
            let target = harness_id.to_owned();
            choices = choices.child(
                div()
                    .id(choice_selector.clone())
                    .debug_selector(move || choice_selector.clone())
                    .keyboard_control()
                    .cursor_pointer()
                    .px(unit(7.0))
                    .py(unit(3.0))
                    .rounded(unit(6.0))
                    .text_size(unit(11.0))
                    .when(is_selected, |choice| {
                        choice
                            .bg(colors::ACCENT_PILL_BG.to_hsla())
                            .text_color(colors::ACCENT_TEXT.to_hsla())
                    })
                    .when(!is_selected, |choice| {
                        choice
                            .text_color(colors::TEXT_2.to_hsla())
                            .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                    })
                    .child(harness.display_name())
                    .on_click(cx.listener(move |_, _, _, cx| {
                        if let Some(shell) = choose_shell.upgrade() {
                            let target = target.clone();
                            shell.update(cx, |shell, cx| {
                                shell.set_lineup_editor_harness(&target, cx);
                            });
                        }
                    })),
            );
        }
        choices
    }

    fn model_input_field(
        &self,
        role: &str,
        model: &str,
        focus: &gpui::FocusHandle,
    ) -> gpui::Stateful<gpui::Div> {
        let change_shell = self.shell.clone();
        let input_selector = format!("lineup-model-input-{role}");
        crate::ui::text_input::text_field(
            div()
                .id(input_selector.clone())
                .debug_selector(move || input_selector.clone())
                .track_focus(focus)
                .flex()
                .items_center()
                .w_full()
                .h(unit(30.0))
                .px(unit(8.0))
                .rounded(unit(7.0))
                .border_1()
                .border_color(colors::BORDER.to_hsla())
                .bg(colors::BG_INPUT.to_hsla())
                .text_size(unit(12.0)),
            model,
            "Model ID (empty for Default)",
            focus,
            move |text, _, cx| {
                if let Some(shell) = change_shell.upgrade() {
                    shell.update(cx, |shell, cx| {
                        shell.set_lineup_editor_model(text, cx);
                    });
                }
            },
        )
    }

    fn model_editor_actions(&self, role: &str, saving: bool, cx: &mut Context<Self>) -> gpui::Div {
        let cancel_shell = self.shell.clone();
        let save_shell = self.shell.clone();
        let save_selector = format!("lineup-role-save-{role}");
        let cancel_selector = format!("lineup-role-cancel-{role}");
        div()
            .flex()
            .items_center()
            .justify_end()
            .gap(unit(4.0))
            .child(
                div()
                    .id(cancel_selector.clone())
                    .debug_selector(move || cancel_selector.clone())
                    .keyboard_control()
                    .cursor_pointer()
                    .px(unit(8.0))
                    .py(unit(4.0))
                    .rounded(unit(7.0))
                    .text_size(unit(12.0))
                    .text_color(colors::TEXT_2.to_hsla())
                    .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                    .child("Cancel")
                    .on_click(cx.listener(move |page, _, _, cx| {
                        page.edit_focus = None;
                        if let Some(shell) = cancel_shell.upgrade() {
                            shell.update(cx, ZainoShell::close_lineup_editor);
                        }
                    })),
            )
            .child(
                div()
                    .id(save_selector.clone())
                    .debug_selector(move || save_selector.clone())
                    .keyboard_control()
                    .cursor_pointer()
                    .px(unit(8.0))
                    .py(unit(4.0))
                    .rounded(unit(7.0))
                    .bg(colors::PRIMARY_BG.to_hsla())
                    .text_size(unit(12.0))
                    .text_color(colors::PRIMARY_FG.to_hsla())
                    .when(!saving, |button| {
                        button
                            .opacity(1.0)
                            .on_click(cx.listener(move |_, _, _, cx| {
                                if let Some(shell) = save_shell.upgrade() {
                                    shell.update(cx, |shell, cx| {
                                        shell.save_lineup_editor(cx);
                                    });
                                }
                            }))
                    })
                    .when(saving, |button| button.opacity(0.5))
                    .child(if saving { "Saving…" } else { "Save" }),
            )
    }

    fn render_lineup_card(
        &self,
        lineup: &LineupDto,
        selected_role: Option<&str>,
        lineups: &LineupsSnapshot,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let roles = sorted_roles(lineup);
        let mut left = div()
            .debug_selector(|| "lineup-card-left".into())
            .flex_1()
            .min_w(unit(0.0))
            .px(unit(16.0))
            .py(unit(14.0))
            .flex()
            .flex_col();
        if !lineup.description.is_empty() {
            left = left.child(
                div()
                    .px(unit(8.0))
                    .pb(unit(8.0))
                    .text_color(colors::TEXT_3.to_hsla())
                    .child(lineup.description.clone()),
            );
        }
        let mut counts: BTreeMap<&str, u32> = BTreeMap::new();
        for &(role, assignment) in &roles {
            *counts.entry(assignment.harness.as_str()).or_insert(0_u32) += 1;
            let (name, _, icon_name, icon_color) = harness_details(&assignment.harness);
            let selected = selected_role == Some(role);
            let label = role_label(role);
            let model = assignment
                .model
                .clone()
                .unwrap_or_else(|| "Default".to_owned());
            let row_id = format!("lineup-role-{role}");
            let row_selector = row_id.clone();
            let tile_selector = format!("lineup-role-tile-{role}");
            let icon_selector = format!("lineup-role-icon-{role}");
            let name_selector = format!("lineup-role-name-{role}");
            let harness_selector = format!("lineup-role-harness-{role}");
            let click_role = role.to_owned();
            let shell = self.shell.clone();
            let tile = div()
                .debug_selector(move || tile_selector.clone())
                .size(unit(30.0))
                .flex_none()
                .rounded(unit(9.0))
                .bg(colors::BG_HOVER.to_hsla())
                .flex()
                .items_center()
                .justify_center();
            let tile = tile.child(
                icon(icon_name, icon_color)
                    .debug_selector(move || icon_selector.clone())
                    .size(unit(15.0)),
            );
            left = left.child(
                div()
                    .id(row_id)
                    .debug_selector(move || row_selector.clone())
                    .h(unit(52.0))
                    .flex_none()
                    .px(unit(8.0))
                    .flex()
                    .items_center()
                    .gap(unit(12.0))
                    .rounded(unit(10.0))
                    .border_t_1()
                    .border_color(colors::BORDER_FAINT.to_hsla())
                    .tab_stop(true)
                    .keyboard_control()
                    .cursor_pointer()
                    .when(selected, |row| row.bg(colors::BG_HOVER.to_hsla()))
                    .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        if let Some(shell) = shell.upgrade() {
                            shell.update(cx, |shell, cx| {
                                shell.lineups.toggle_role(&click_role);
                                cx.notify();
                            });
                        }
                    }))
                    .child(tile)
                    .child(
                        // A narrow card moves the Harness under the Role instead of cutting it.
                        div()
                            .flex_1()
                            .min_w(unit(0.0))
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_x(unit(12.0))
                            .child(
                                div()
                                    .debug_selector(move || name_selector.clone())
                                    .w(unit(110.0))
                                    .flex_none()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(colors::TEXT.to_hsla())
                                    .truncate()
                                    .child(label),
                            )
                            .child(
                                div()
                                    .debug_selector(move || harness_selector.clone())
                                    .flex_1()
                                    .min_w(unit(80.0))
                                    .truncate()
                                    .text_color(colors::TEXT.to_hsla())
                                    .child(name),
                            ),
                    )
                    .child(self.model_editor_cell(lineup, role, assignment, model, lineups, cx)),
            );
        }

        let total = u32::try_from(roles.len()).unwrap_or(u32::MAX);
        let legend = Self::legend(counts, total);
        let orb_column = div()
            .debug_selector(|| "lineup-card-right".into())
            .relative()
            .self_stretch()
            .w(unit(BOX_WIDTH))
            .flex_none()
            .border_l_1()
            .border_color(colors::BORDER_FAINT.to_hsla())
            .child(
                self.orb_bounds
                    .measure()
                    .w(unit(BOX_WIDTH))
                    .h(unit(BOX_HEIGHT)),
            )
            .child(legend);
        surface()
            .debug_selector(|| "lineup-card".into())
            .min_h(unit(274.0))
            .flex()
            .items_stretch()
            .child(left)
            .when(total != 0, |card| card.child(orb_column))
    }
}
