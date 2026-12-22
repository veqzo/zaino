//! Lineup controls and per-Daemon results.

#[cfg(all(test, debug_assertions))]
mod tests;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::future::join_all;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AppContext as _, Context, Entity, InteractiveElement as _, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px, rems, rgb, svg,
};
use zaino_protocol::{HarnessKind, LineupActivateParams, LineupDto, LineupListResult};

use crate::assets::FontFamilies;
use crate::daemon_client::{DaemonClient, DaemonClientError};
use crate::motion::Tween;
use crate::motion::orb::BOX_WIDTH;
use crate::theme::colors;
use crate::ui::KeyboardControl as _;
use crate::ui::orb::{Orb, OrbRole};

use super::ZainoShell;

const CELL_WIDTH: f32 = 156.0;

struct DaemonLineups {
    label: String,
    client: Arc<dyn DaemonClient>,
    status: Option<LineupListResult>,
    load_error: Option<String>,
    activation_error: Option<String>,
}

pub(super) struct Lineups {
    daemons: Vec<DaemonLineups>,
    task: Option<gpui::Task<()>>,
    refresh_pending: bool,
    choice: Option<String>,
    role: Option<String>,
    highlight: Option<Tween>,
    orb: Entity<Orb>,
}

impl Lineups {
    pub(super) fn new(cx: &mut Context<ZainoShell>) -> Self {
        Self {
            daemons: Vec::new(),
            task: None,
            refresh_pending: false,
            choice: None,
            role: None,
            highlight: None,
            orb: cx.new(|_| Orb::new()),
        }
    }

    pub(super) fn set_page_visible(&mut self, visible: bool, cx: &mut Context<ZainoShell>) {
        self.orb.update(cx, |orb, _| orb.set_page_visible(visible));
    }

    pub(super) fn toggle_role(&mut self, role: &str) {
        self.role = if self.role.as_deref() == Some(role) {
            None
        } else {
            Some(role.to_owned())
        };
    }

    #[cfg(test)]
    pub(super) fn freeze_orb(
        &mut self,
        angle: f32,
        sweep: Option<f32>,
        cx: &mut Context<ZainoShell>,
    ) {
        self.orb
            .update(cx, |orb, _| orb.freeze_for_screenshot(angle, sweep));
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
        self.daemons = daemons
            .into_iter()
            .map(|(label, client)| DaemonLineups {
                label,
                client,
                status: None,
                load_error: None,
                activation_error: None,
            })
            .collect();
        self.task = None;
        self.refresh_pending = false;
        self.choice = None;
        self.role = None;
        self.highlight = None;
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
            for daemon in &mut lineups.daemons {
                daemon.activation_error = None;
            }
        }
        let clients: Vec<_> = lineups
            .daemons
            .iter()
            .map(|daemon| daemon.client.clone())
            .collect();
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
                    for daemon in &mut lineups.daemons {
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

    pub(super) fn render_lineups(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        now: Instant,
    ) -> gpui::Div {
        let lineups = &mut self.lineups;
        let definitions: BTreeMap<_, _> = lineups
            .daemons
            .iter()
            .filter_map(|daemon| daemon.status.as_ref())
            .flat_map(|status| {
                status
                    .lineups
                    .iter()
                    .map(|lineup| (lineup.id.as_str(), lineup))
            })
            .collect();
        let active = lineups
            .daemons
            .first()
            .and_then(|daemon| daemon.status.as_ref())
            .and_then(|status| status.active_id.as_deref())
            .filter(|id| {
                lineups.daemons.iter().all(|daemon| {
                    daemon
                        .status
                        .as_ref()
                        .and_then(|status| status.active_id.as_deref())
                        == Some(*id)
                })
            });
        let preview = active
            .or(lineups.choice.as_deref())
            .and_then(|id| definitions.get(id).copied())
            .or_else(|| definitions.values().next().copied());
        let busy = lineups.task.is_some();

        let mut switch = div()
            .id("lineup-switch")
            .relative()
            .flex()
            .max_w_full()
            .overflow_x_scroll()
            .rounded(px(9.0))
            .bg(colors::BG_INPUT.to_hsla());
        if let Some(target) = active.and_then(|id| {
            definitions.keys().enumerate().find_map(|(index, key)| {
                (*key == id)
                    .then(|| f32::from(u16::try_from(index).unwrap_or(u16::MAX)) * CELL_WIDTH)
            })
        }) {
            let reduce_motion = self.state.reduce_motion;
            let highlight = lineups.highlight.get_or_insert_with(|| {
                Tween::settled(target, Duration::from_millis(200), reduce_motion)
            });
            highlight.set_reduce_motion(reduce_motion);
            highlight.retarget_at(target, now);
            if highlight.active_at(now) {
                window.request_animation_frame();
            }
            switch = switch.child(
                div()
                    .absolute()
                    .left(px(highlight.value_at(now)))
                    .top_0()
                    .w(px(CELL_WIDTH))
                    .h(px(30.0))
                    .rounded(px(7.0))
                    .bg(colors::BG_SEGMENT.to_hsla()),
            );
        } else {
            lineups.highlight = None;
        }
        for (&id, lineup) in &definitions {
            let target = id.to_owned();
            let button = div()
                .id(format!("lineup-choice-{id}"))
                .debug_selector(|| format!("lineup-choice-{id}"))
                .w(px(CELL_WIDTH))
                .flex_shrink_0()
                .h(px(30.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(7.0))
                .text_size(px(12.0))
                .truncate()
                .when(!busy, |button| {
                    button
                        .tab_stop(true)
                        .keyboard_control()
                        .cursor_pointer()
                        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            shell.update_lineups(Some(target.clone()), cx);
                        }))
                })
                .child(lineup.name.clone());
            switch = switch.child(button);
        }

        let mut body = div()
            .w_full()
            .max_w(px(900.0))
            .mx_auto()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_between()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(22.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("Lineups"),
                    )
                    .child(switch),
            );
        if let Some(lineup) = preview {
            let selected_role = lineups
                .role
                .as_deref()
                .filter(|role| lineup.roles.contains_key(*role));
            lineups.orb.update(cx, |orb, cx| {
                if orb.sync(orb_roles(lineup), selected_role.map(str::to_owned), now) {
                    cx.notify();
                }
            });
            body = body.child(Self::render_lineup_card(
                lineup,
                selected_role,
                &lineups.orb,
                &self.fonts,
                cx,
            ));
        } else if busy {
            body = body.child("Loading Lineups…");
        } else if lineups.daemons.is_empty() {
            body = body.child("The connected Daemon does not support Lineups.");
        } else if lineups.daemons.iter().any(|daemon| daemon.status.is_some()) {
            body = body.child("No Lineups in the Store.");
        }

        for (index, daemon) in lineups.daemons.iter().enumerate() {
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

            let mut row = div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .p(px(12.0))
                .rounded(px(9.0))
                .bg(colors::BG_CARD.to_hsla())
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .gap(px(8.0))
                        .child(name.clone())
                        .child(
                            div()
                                .debug_selector(|| {
                                    format!("lineup-active-{index}-{}", reported.unwrap_or("none"))
                                })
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
                        .debug_selector(|| format!("lineup-error-{index}"))
                        .text_color(colors::DANGER.to_hsla())
                        .child(error.clone()),
                );
            }
            body = body.child(row);
        }
        div().size_full().child(
            div()
                .id("lineup-page")
                .size_full()
                .overflow_y_scroll()
                .px(px(24.0))
                .py(px(20.0))
                .text_size(px(13.0))
                .child(body.children(self.render_usage_table(cx))),
        )
    }

    fn render_lineup_card(
        lineup: &LineupDto,
        selected_role: Option<&str>,
        orb: &Entity<Orb>,
        fonts: &FontFamilies,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let mut rows = div().flex_1().min_w(px(0.0)).flex().flex_col().gap(px(4.0));
        if !lineup.description.is_empty() {
            rows = rows.child(
                div()
                    .text_color(colors::TEXT_2.to_hsla())
                    .child(lineup.description.clone()),
            );
        }
        let mut counts = BTreeMap::new();
        for (role, assignment) in &lineup.roles {
            *counts.entry(assignment.harness.as_str()).or_insert(0_u32) += 1;
            let (name, color, icon) = harness_details(&assignment.harness);
            let selected = selected_role == Some(role.as_str());
            let role = role.clone();
            let selector_role = role.clone();
            rows = rows.child(
                div()
                    .id(format!("lineup-role-{role}"))
                    .debug_selector(move || format!("lineup-role-{selector_role}"))
                    .h(px(52.0))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .rounded(px(9.0))
                    .when(selected, |row| row.bg(colors::BG_SELECTED.to_hsla()))
                    .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                    .cursor_pointer()
                    .on_click(cx.listener({
                        let role = role.clone();
                        move |shell, _, _, cx| {
                            shell.lineups.toggle_role(&role);
                            cx.notify();
                        }
                    }))
                    .when_some(icon, |row, path| {
                        row.child(svg().path(path).size(px(16.0)).text_color(color))
                    })
                    .child(div().flex_1().truncate().child(role))
                    .child(div().text_color(colors::TEXT_2.to_hsla()).child(name))
                    .child(
                        div()
                            .font_family(fonts.mono.clone())
                            .text_size(px(11.0))
                            .child(assignment.model.clone().unwrap_or_else(|| "Default".into())),
                    ),
            );
        }

        let total: u32 = counts.values().sum();
        let legend = div()
            .flex()
            .flex_wrap()
            .justify_center()
            .gap(px(8.0))
            .children(counts.into_iter().map(|(harness, count)| {
                let (name, color, _) = harness_details(harness);
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .text_size(px(11.0))
                    .child(div().size(px(6.0)).rounded_full().bg(color))
                    .child(format!("{name} {}%", 100 * count / total))
            }));
        let orb_column = div()
            .relative()
            .w(rems(BOX_WIDTH / 16.0))
            .max_w_full()
            .child(orb.clone())
            .child(legend.absolute().bottom(px(2.0)).left_0().right_0());
        div()
            .min_h(px(274.0))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(14.0))
            .p(px(16.0))
            .rounded(px(16.0))
            .border_1()
            .border_color(colors::BORDER_CARD.to_hsla())
            .bg(colors::BG_CARD.to_hsla())
            .child(rows)
            .when(total != 0, |card| card.child(orb_column))
    }
}

fn orb_roles(lineup: &LineupDto) -> Vec<OrbRole> {
    lineup
        .roles
        .iter()
        .map(|(role, assignment)| {
            let (_, color, _) = harness_details(&assignment.harness);
            OrbRole {
                id: role.clone(),
                color,
            }
        })
        .collect()
}

fn harness_details(id: &str) -> (String, gpui::Hsla, Option<&'static str>) {
    HarnessKind::ALL
        .into_iter()
        .find(|harness| harness.as_str() == id)
        .map_or_else(
            || (id.to_owned(), colors::IDLE.to_hsla(), None),
            |harness| {
                (
                    harness.display_name().to_owned(),
                    rgb(harness.identity_rgb()).into(),
                    Some(harness.icon_path()),
                )
            },
        )
}
