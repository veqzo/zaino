//! Lineup controls and per-Daemon results.

#[cfg(all(test, debug_assertions))]
mod tests;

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
};

use crate::assets::{FontFamilies, IconName};
use crate::daemon_client::{DaemonClient, DaemonClientError};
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

pub(super) struct Lineups {
    pub(super) daemons: crate::model::shared::Shared<Vec<DaemonLineups>>,
    clients: Vec<Arc<dyn DaemonClient>>,
    task: Option<gpui::Task<()>>,
    refresh_pending: bool,
    choice: Option<String>,
    pub(super) role: Option<String>,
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
            refresh_pending: false,
            choice: None,
            role: None,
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
        self.refresh_pending = false;
        self.choice = None;
        self.role = None;
        *self.highlight.borrow_mut() = None;
    }
}

impl ZainoShell {
    pub(super) fn update_lineups(&mut self, target: Option<String>, cx: &mut Context<Self>) {
        let lineups = &mut self.lineups;
        if lineups.daemons.is_empty() {
            return;
        }
        if lineups.task.is_some() {
            lineups.refresh_pending |= target.is_none();
            return;
        }
        let switching = target.is_some();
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
                if let Ok(results) = results {
                    for (daemon, result) in lineups.daemons.iter_mut().zip(results) {
                        match result {
                            Ok(status) => {
                                daemon.status = Some(status);
                                daemon.load_error = None;
                            }
                            Err(error) => {
                                let message = match error {
                                    DaemonClientError::Rpc { message, .. } => message,
                                    other => other.to_string(),
                                };
                                if switching {
                                    daemon.activation_error = Some(message);
                                    lineups.refresh_pending = true;
                                } else {
                                    daemon.load_error = Some(message);
                                }
                            }
                        }
                    }
                } else {
                    for daemon in lineups.daemons.iter_mut() {
                        daemon.load_error = Some("Lineup request stopped".into());
                    }
                }
                if let Some(status) = lineups.first_status() {
                    shell.usage.lineup_selected(status.active_id.as_deref());
                }
                let pending = std::mem::take(&mut lineups.refresh_pending);
                shell.sync_new_session(cx);
                shell.refresh_suggestion(cx);
                if pending {
                    shell.update_lineups(None, cx);
                }
                cx.notify();
            }));
        }));
        cx.notify();
    }
}

#[derive(Clone, PartialEq)]
struct LineupsSnapshot {
    daemons: Arc<Vec<DaemonLineups>>,
    choice: Option<String>,
    role: Option<String>,
    busy: bool,
    table_height: Option<f32>,
    reduce_motion: bool,
}

pub(super) struct LineupsPage {
    shell: WeakEntity<ZainoShell>,
    snapshot: Option<LineupsSnapshot>,
    highlight: Rc<RefCell<Option<Tween>>>,
    orb: Entity<Orb>,
    orb_bounds: crate::ui::animation_slot::AnimationSlot,
    usage_table: Entity<super::usage::UsageTable>,
    fonts: FontFamilies,
    _shell_subscription: Subscription,
}

fn lineups_snapshot_from(shell: &ZainoShell, reduce_motion: bool) -> LineupsSnapshot {
    LineupsSnapshot {
        daemons: shell.lineups.daemons.arc(),
        choice: shell.lineups.choice.clone(),
        role: shell.lineups.role.clone(),
        busy: shell.lineups.busy(),
        table_height: super::usage::table_height_design(&shell.usage),
        reduce_motion,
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
        cx: &mut Context<Self>,
    ) -> Self {
        let weak = shell.downgrade();
        let subscription = cx.observe(shell, |view, shell, cx| {
            let reduce_motion = cx.reduce_motion();
            let snapshot = {
                let shell = shell.read(cx);
                lineups_snapshot_from(shell, reduce_motion)
            };
            view.set_snapshot(snapshot, cx);
        });
        Self {
            shell: weak,
            snapshot: None,
            highlight,
            orb,
            orb_bounds,
            usage_table,
            fonts,
            _shell_subscription: subscription,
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

impl Render for LineupsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        crate::ui::count_render!(crate::ui::redraw_budget::View::Lineups);
        self.orb_bounds.age();
        if self.snapshot.is_none()
            && let Some(shell) = self.shell.upgrade()
        {
            let reduce_motion = cx.reduce_motion();
            let snapshot = {
                let shell = shell.read(cx);
                lineups_snapshot_from(shell, reduce_motion)
            };
            self.sync_orb(&snapshot, cx);
            self.snapshot = Some(snapshot);
        }
        let Some(snapshot) = self.snapshot.clone() else {
            return div();
        };
        let lineups = &snapshot;
        let definitions = definitions(lineups);
        let active = active_id(lineups);
        let preview = preview(lineups, &definitions);
        let busy = lineups.busy;
        let reduce_motion = lineups.reduce_motion;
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
            .gap(unit(12.0))
            .child(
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
            body = body.child(self.render_lineup_card(lineup, selected_role, cx));
        } else if busy {
            body = body.child("Loading Lineups…");
        } else if lineups.daemons.is_empty() {
            body = body.child("The connected Daemon does not support Lineups.");
        } else if lineups.daemons.iter().any(|daemon| daemon.status.is_some()) {
            body = body.child("No Lineups in the Store.");
        }

        let daemon_rows = lineups
            .daemons
            .iter()
            .enumerate()
            .map(|(index, daemon)| {
                let reported = daemon
                    .status
                    .as_ref()
                    .and_then(|status| status.active_id.as_deref());
                let name = daemon
                    .status
                    .as_ref()
                    .and_then(|status| status.machine.as_ref())
                    .unwrap_or(&daemon.label);
                let active_label = daemon.status.as_ref().map_or_else(
                    || "Unavailable".to_owned(),
                    |status| {
                        reported.map_or_else(
                            || "No active Lineup".to_owned(),
                            |id| {
                                status
                                    .lineups
                                    .iter()
                                    .find(|lineup| lineup.id == id)
                                    .map_or_else(
                                        || format!("{id} (missing from Store)"),
                                        |lineup| lineup.name.clone(),
                                    )
                            },
                        )
                    },
                );
                let active_selector =
                    format!("lineup-active-{index}-{}", reported.unwrap_or("none"));
                let active_selector_owned = active_selector.clone();
                let mut row = surface()
                    .debug_selector(move || format!("lineup-daemon-{index}"))
                    .px(unit(16.0))
                    .py(unit(12.0))
                    .flex()
                    .flex_col()
                    .gap(unit(4.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(unit(8.0))
                            .child(
                                div()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(colors::TEXT.to_hsla())
                                    .child(name.clone()),
                            )
                            .child(
                                div()
                                    .debug_selector(move || active_selector_owned.clone())
                                    .text_color(colors::TEXT_2.to_hsla())
                                    .child(active_label),
                            ),
                    );
                for error in [&daemon.activation_error, &daemon.load_error]
                    .into_iter()
                    .flatten()
                {
                    row = row.child(
                        div()
                            .debug_selector(move || format!("lineup-error-{index}"))
                            .text_size(unit(12.0))
                            .text_color(colors::DANGER.to_hsla())
                            .child(error.clone()),
                    );
                }
                row
            })
            .collect::<Vec<_>>();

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

impl LineupsPage {
    fn render_lineup_card(
        &self,
        lineup: &LineupDto,
        selected_role: Option<&str>,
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
            let (name, color, icon_name) = harness_details(&assignment.harness);
            let selected = selected_role == Some(role);
            let label = role_label(role);
            let model = assignment
                .model
                .clone()
                .unwrap_or_else(|| "Default".to_owned());
            let row_id = format!("lineup-role-{role}");
            let row_selector = row_id.clone();
            let tile_selector = format!("lineup-role-tile-{role}");
            let name_selector = format!("lineup-role-name-{role}");
            let harness_selector = format!("lineup-role-harness-{role}");
            let model_selector = format!("lineup-role-model-{role}");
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
            let tile = if let Some(name) = icon_name {
                tile.child(icon(name, color).size(unit(15.0)))
            } else {
                tile
            };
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
                    .child(
                        div()
                            .debug_selector(move || model_selector.clone())
                            .flex_none()
                            .font_family(self.fonts.mono.clone())
                            .text_size(unit(12.0))
                            .text_color(colors::TEXT_3.to_hsla())
                            .child(model),
                    ),
            );
        }

        let total = u32::try_from(roles.len()).unwrap_or(u32::MAX);
        let mut legend_items: Vec<(&str, u32)> = counts.into_iter().collect();
        legend_items.sort_by_key(|(harness, _)| (harness_rank(harness), *harness));
        let legend = div()
            .debug_selector(|| "lineup-legend".into())
            .absolute()
            .left(unit(14.0))
            .right(unit(14.0))
            .bottom(unit(10.0))
            .flex()
            .flex_wrap()
            .items_center()
            .justify_center()
            .gap(unit(10.0))
            .text_size(unit(11.0))
            .text_color(colors::TEXT_2.to_hsla())
            .children(legend_items.into_iter().map(|(harness, count)| {
                let (name, color, _) = harness_details(harness);
                let pct = (100 * count + total / 2) / total;
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(unit(6.0))
                    .child(div().size(unit(6.0)).rounded_full().bg(color.to_hsla()))
                    .child(format!("{name} {pct}%"))
            }));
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
            .overflow_hidden()
            .child(left)
            .when(total != 0, |card| card.child(orb_column))
    }
}

fn sorted_roles(lineup: &LineupDto) -> Vec<(&str, &LineupAssignmentDto)> {
    let mut roles: Vec<(&str, &LineupAssignmentDto)> = lineup
        .roles
        .iter()
        .map(|(role, assignment)| (role.as_str(), assignment))
        .collect();
    roles.sort_by_key(|(role, _)| (role_order(role), *role));
    roles
}

fn role_order(role: &str) -> u8 {
    match role.to_ascii_lowercase().as_str() {
        "planner" => 0,
        "implementer" => 1,
        "explorer" => 2,
        "reviewer" => 3,
        _ => 4,
    }
}

fn role_label(role: &str) -> String {
    let mut label = role.to_owned();
    if let Some(first) = label.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    label
}

fn harness_rank(id: &str) -> usize {
    HarnessKind::ALL
        .into_iter()
        .position(|harness| harness.as_str() == id)
        .unwrap_or(usize::MAX)
}

fn orb_roles(lineup: &LineupDto) -> Vec<OrbRole> {
    sorted_roles(lineup)
        .into_iter()
        .map(|(role, assignment)| {
            let (_, color, _) = harness_details(&assignment.harness);
            OrbRole {
                id: role.to_owned(),
                color: color.to_hsla(),
            }
        })
        .collect()
}

fn harness_details(id: &str) -> (String, ColorToken, Option<IconName>) {
    HarnessKind::ALL
        .into_iter()
        .find(|harness| harness.as_str() == id)
        .map_or_else(
            || (id.to_owned(), colors::IDLE, None),
            |harness| {
                (
                    harness.display_name().to_owned(),
                    ColorToken::opaque(harness.identity_rgb()),
                    Some(IconName::Harness(harness)),
                )
            },
        )
}
