use super::*;

impl Lineups {
    pub(super) fn apply_results(
        &mut self,
        results: Result<Vec<Result<LineupListResult, DaemonClientError>>, tokio::task::JoinError>,
        operation: LineupOperation,
    ) {
        if let Ok(results) = results {
            for (daemon, result) in self.daemons.iter_mut().zip(results) {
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
                        if matches!(operation, LineupOperation::Activate) {
                            daemon.activation_error = Some(message);
                            self.refresh_pending = true;
                        } else {
                            daemon.load_error = Some(message);
                        }
                    }
                }
            }
        } else {
            for daemon in self.daemons.iter_mut() {
                daemon.load_error = Some("Lineup request stopped".into());
            }
        }
    }
}

impl LineupsPage {
    pub(super) fn daemon_rows(lineups: &LineupsSnapshot) -> Vec<gpui::Div> {
        lineups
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
            .collect::<Vec<_>>()
    }

    pub(super) fn legend(counts: BTreeMap<&str, u32>, total: u32) -> gpui::Div {
        let mut legend_items: Vec<(&str, u32)> = counts.into_iter().collect();
        legend_items.sort_by_key(|(harness, _)| (harness_rank(harness), *harness));
        div()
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
                let (name, color, _, _) = harness_details(harness);
                let pct = (100 * count + total / 2) / total;
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(unit(6.0))
                    .child(div().size(unit(6.0)).rounded_full().bg(color.to_hsla()))
                    .child(format!("{name} {pct}%"))
            }))
    }
}

pub(super) fn sorted_roles(lineup: &LineupDto) -> Vec<(&str, &LineupAssignmentDto)> {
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

pub(super) fn role_label(role: &str) -> String {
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

pub(super) fn orb_roles(lineup: &LineupDto) -> Vec<OrbRole> {
    sorted_roles(lineup)
        .into_iter()
        .map(|(role, assignment)| {
            let (_, color, _, _) = harness_details(&assignment.harness);
            OrbRole {
                id: role.to_owned(),
                color: color.to_hsla(),
            }
        })
        .collect()
}

pub(super) fn harness_details(id: &str) -> (String, ColorToken, IconName, ColorToken) {
    HarnessKind::ALL
        .into_iter()
        .find(|harness| harness.as_str() == id)
        .map_or_else(
            || {
                (
                    id.to_owned(),
                    colors::IDLE,
                    harness_icon(id),
                    colors::TEXT_2,
                )
            },
            |harness| {
                let look = harness_look(harness);
                (
                    harness.display_name().to_owned(),
                    look.color,
                    look.icon,
                    look.icon_color,
                )
            },
        )
}
