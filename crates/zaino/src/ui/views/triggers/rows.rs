//! Row cards, delete confirmation, and history rendering for Triggers (`#519`).

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, Div, InteractiveElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};
use zaino_protocol::{Heartbeat, HeartbeatRun, PrWatch, RunOutcome, Schedule};

use crate::assets::FontFamilies;
use crate::daemon_client::{TriggerAction, TriggerKind};
use crate::model::triggers::{
    TriggerKey, TriggersViewModel, denial_reason_text, format_time_trigger, format_unix_seconds,
    outcome_label,
};
use crate::theme::{colors, layout, tabular_figures, unit};
use crate::ui::components::{Button, button, surface};

use super::{TriggersPage, error_line};

pub(super) fn render_section(kind: TriggerKind, rows: Vec<Div>, empty: &'static str) -> Div {
    let mut section = div().flex().flex_col().gap(unit(8.0)).child(
        div()
            .pt(unit(6.0))
            .flex()
            .items_center()
            .gap(unit(8.0))
            .child(
                div()
                    .text_size(unit(10.5))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child(kind.heading().to_uppercase()),
            )
            .child(
                div()
                    .text_size(unit(10.5))
                    .font_features(tabular_figures())
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child(rows.len().to_string()),
            ),
    );
    if rows.is_empty() {
        return section.child(
            div()
                .text_size(unit(12.0))
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child(empty),
        );
    }
    for row in rows {
        section = section.child(row);
    }
    section
}

fn mode_label(mode: Option<&str>) -> String {
    mode.map_or_else(|| "Default mode".into(), |id| format!("Mode {id}"))
}

pub(super) fn render_heartbeat_row(
    item: &Heartbeat,
    model: &TriggersViewModel,
    fonts: &FontFamilies,
    window: &mut Window,
    cx: &mut Context<TriggersPage>,
) -> Div {
    render_trigger_card(
        TriggerKind::Heartbeat,
        &item.id,
        &format!(
            "Session {} · {}",
            item.config.session_id,
            mode_label(item.config.mode.as_deref())
        ),
        &format!(
            "{} · {}",
            format_time_trigger(&item.config.trigger),
            item.config.prompt
        ),
        item.next_run,
        item.pause_reason.as_deref(),
        item.created_by.as_deref(),
        &format!("{}/{} runs", item.runs, item.config.max_runs),
        model,
        fonts,
        window,
        cx,
    )
}

pub(super) fn render_schedule_row(
    item: &Schedule,
    model: &TriggersViewModel,
    fonts: &FontFamilies,
    window: &mut Window,
    cx: &mut Context<TriggersPage>,
) -> Div {
    let archive = if item.config.auto_archive {
        "auto-archive"
    } else {
        "keep worktree"
    };
    render_trigger_card(
        TriggerKind::Schedule,
        &item.id,
        &format!(
            "{} · {} · {}",
            item.config.workspace_id,
            item.config.role,
            mode_label(item.config.mode.as_deref())
        ),
        &format!(
            "{} · {archive} · {}",
            format_time_trigger(&item.config.trigger),
            item.config.prompt
        ),
        item.next_run,
        item.pause_reason.as_deref(),
        item.created_by.as_deref(),
        &format!("{} runs", item.runs),
        model,
        fonts,
        window,
        cx,
    )
}

pub(super) fn render_pr_watch_row(
    item: &PrWatch,
    model: &TriggersViewModel,
    fonts: &FontFamilies,
    window: &mut Window,
    cx: &mut Context<TriggersPage>,
) -> Div {
    render_trigger_card(
        TriggerKind::PrWatch,
        &item.id,
        &format!("{}#{}", item.config.repo, item.config.number),
        &format!(
            "Session {} · {}",
            item.config.session_id,
            mode_label(item.config.mode.as_deref())
        ),
        item.next_run,
        item.pause_reason.as_deref(),
        item.created_by.as_deref(),
        &format!("{}/{} wakes", item.runs, item.config.max_runs),
        model,
        fonts,
        window,
        cx,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "Shared row renderer for all three trigger DTOs"
)]
fn render_trigger_card(
    kind: TriggerKind,
    id: &str,
    title: &str,
    subtitle: &str,
    next_run: Option<i64>,
    pause_reason: Option<&str>,
    created_by: Option<&str>,
    runs_label: &str,
    model: &TriggersViewModel,
    fonts: &FontFamilies,
    window: &mut Window,
    cx: &mut Context<TriggersPage>,
) -> Div {
    let key = TriggerKey::new(kind, id);
    let busy = model.busy.as_ref() == Some(&key);
    let expanded = model.expanded.as_ref() == Some(&key);
    let confirming = model
        .confirm_delete
        .as_ref()
        .is_some_and(|pending| pending.kind == kind && pending.id == id);
    let paused = pause_reason.is_some();
    let latest_refusal = model.latest_refusal(&key);
    let (state_label, state_color) = if paused {
        ("Paused", colors::WARNING)
    } else if latest_refusal.is_some() {
        ("Refused", colors::DANGER)
    } else {
        ("Active", colors::SUCCESS)
    };
    let next_label = next_run.map_or_else(|| "—".to_owned(), format_unix_seconds);
    let mut card = surface()
        .debug_selector({
            let selector = format!("trigger-card-{id}");
            move || selector.clone()
        })
        .px(unit(16.0))
        .py(unit(14.0))
        .rounded(unit(layout::CARD_RADIUS))
        .flex()
        .flex_col()
        .gap(unit(8.0))
        .child(
            div()
                .flex()
                .items_start()
                .justify_between()
                .gap(unit(12.0))
                .child(
                    div()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(unit(3.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(unit(8.0))
                                .child(
                                    div()
                                        .w(unit(6.0))
                                        .h(unit(6.0))
                                        .rounded_full()
                                        .bg(state_color.to_hsla()),
                                )
                                .child(
                                    div()
                                        .text_size(unit(13.5))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(colors::TEXT.to_hsla())
                                        .child(title.to_owned()),
                                )
                                .child(
                                    div()
                                        .text_size(unit(11.0))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(state_color.to_hsla())
                                        .child(state_label),
                                ),
                        )
                        .child(
                            div()
                                .text_size(unit(12.0))
                                .text_color(colors::TEXT_3.to_hsla())
                                .child(subtitle.to_owned()),
                        ),
                )
                .child(render_card_actions(
                    kind, id, title, paused, model, window, cx,
                )),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(unit(14.0))
                .text_size(unit(11.5))
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child(format!("Next run: {next_label}"))
                .child(
                    div()
                        .font_family(fonts.mono.clone())
                        .font_features(tabular_figures())
                        .child(runs_label.to_owned()),
                )
                .when_some(created_by, |el, creator| {
                    el.child(format!("Created by: {creator}"))
                })
                .when_some(pause_reason, |el, reason| {
                    el.child(
                        div()
                            .text_color(colors::WARNING.to_hsla())
                            .child(format!("Paused: {reason}")),
                    )
                })
                .when_some(latest_refusal, |el, reason| {
                    el.child(
                        div()
                            .text_color(colors::DANGER.to_hsla())
                            .child(format!("Last refusal: {}", denial_reason_text(reason))),
                    )
                }),
        );
    if confirming {
        card = card.child(render_delete_confirm(kind, id, title, busy, window, cx));
    }
    if expanded {
        card = card.child(render_history_box(&key, model, fonts));
    }
    card
}

fn render_card_actions(
    kind: TriggerKind,
    id: &str,
    title: &str,
    paused: bool,
    model: &TriggersViewModel,
    window: &mut Window,
    cx: &mut Context<TriggersPage>,
) -> Div {
    let key = TriggerKey::new(kind, id);
    let busy = model.busy.as_ref() == Some(&key);
    let expanded = model.expanded.as_ref() == Some(&key);
    let confirming = model
        .confirm_delete
        .as_ref()
        .is_some_and(|pending| pending.kind == kind && pending.id == id);
    let toggle_action = if paused {
        TriggerAction::Resume
    } else {
        TriggerAction::Pause
    };
    let toggle_id = id.to_owned();
    let history_id = id.to_owned();
    let delete_id = id.to_owned();
    let delete_label = title.to_owned();
    div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(unit(6.0))
        .child(
            button(
                SharedString::from(format!("trigger-history-{kind:?}-{id}")),
                Button::Bordered,
                true,
                window,
                cx,
            )
            .debug_selector({
                let selector = format!("trigger-history-{id}");
                move || selector.clone()
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_history(kind, history_id.clone(), cx);
            }))
            .child(if expanded { "Hide history" } else { "History" }),
        )
        .child(
            button(
                SharedString::from(format!("trigger-toggle-{kind:?}-{id}")),
                Button::Bordered,
                !busy,
                window,
                cx,
            )
            .debug_selector({
                let selector = format!("trigger-toggle-{id}");
                move || selector.clone()
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.run_action(kind, toggle_id.clone(), toggle_action, cx);
            }))
            .child(if paused { "Resume" } else { "Pause" }),
        )
        .child(
            button(
                SharedString::from(format!("trigger-delete-{kind:?}-{id}")),
                Button::Bordered,
                !busy && !confirming,
                window,
                cx,
            )
            .debug_selector({
                let selector = format!("trigger-delete-{id}");
                move || selector.clone()
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.request_delete(kind, delete_id.clone(), delete_label.clone(), cx);
            }))
            .child("Delete"),
        )
}

fn render_delete_confirm(
    kind: TriggerKind,
    id: &str,
    title: &str,
    busy: bool,
    window: &mut Window,
    cx: &mut Context<TriggersPage>,
) -> Div {
    let confirm_id = id.to_owned();
    div()
        .debug_selector({
            let selector = format!("trigger-delete-confirm-{id}");
            move || selector.clone()
        })
        .p(unit(12.0))
        .rounded(unit(10.0))
        .bg(colors::DANGER_BG.to_hsla())
        .border_1()
        .border_color(colors::DANGER_BORDER.to_hsla())
        .flex()
        .items_center()
        .justify_between()
        .gap(unit(12.0))
        .child(
            div()
                .text_size(unit(12.0))
                .text_color(colors::TEXT.to_hsla())
                .child(format!(
                    "Delete {} \"{title}\"? This cannot be undone.",
                    kind.label()
                )),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(unit(6.0))
                .child(
                    button(
                        SharedString::from(format!("trigger-cancel-delete-{kind:?}-{id}")),
                        Button::Bordered,
                        true,
                        window,
                        cx,
                    )
                    .debug_selector({
                        let selector = format!("trigger-cancel-delete-{id}");
                        move || selector.clone()
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.cancel_delete(cx)))
                    .child("Cancel"),
                )
                .child(
                    button(
                        SharedString::from(format!("trigger-confirm-delete-{kind:?}-{id}")),
                        Button::Primary,
                        !busy,
                        window,
                        cx,
                    )
                    .debug_selector({
                        let selector = format!("trigger-confirm-delete-{id}");
                        move || selector.clone()
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.run_action(kind, confirm_id.clone(), TriggerAction::Delete, cx);
                    }))
                    .child("Confirm delete"),
                ),
        )
}

fn render_history_box(key: &TriggerKey, model: &TriggersViewModel, fonts: &FontFamilies) -> Div {
    let mut box_el = div()
        .debug_selector({
            let selector = format!("trigger-history-box-{}", key.id);
            move || selector.clone()
        })
        .p(unit(10.0))
        .rounded(unit(10.0))
        .bg(colors::BG_WINDOW.to_hsla())
        .border_1()
        .border_color(colors::BORDER_CARD.to_hsla())
        .flex()
        .flex_col()
        .gap(unit(6.0));
    if model.history_loading.as_ref() == Some(key) {
        return box_el.child(
            div()
                .text_size(unit(12.0))
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child("Loading history…"),
        );
    }
    if let Some((err_key, message)) = &model.history_error
        && err_key == key
    {
        return box_el.child(error_line(format!("Could not load history: {message}")));
    }
    let Some(runs) = model.histories.get(key).filter(|r| !r.is_empty()) else {
        return box_el.child(
            div()
                .text_size(unit(12.0))
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child("No runs recorded yet."),
        );
    };
    for run in runs.iter().rev() {
        box_el = box_el.child(render_history_entry(run, fonts));
    }
    box_el
}

fn render_history_entry(run: &HeartbeatRun, fonts: &FontFamilies) -> Div {
    let outcome_color = match run.outcome {
        RunOutcome::Submitted => colors::SUCCESS,
        RunOutcome::Refused | RunOutcome::Failed | RunOutcome::Missing => colors::DANGER,
        RunOutcome::Missed
        | RunOutcome::SkippedBusy
        | RunOutcome::Pending
        | RunOutcome::Archived => colors::TEXT_MUTED,
    };
    let mut row = div().flex().flex_col().gap(unit(2.0)).child(
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap(unit(10.0))
            .text_size(unit(11.5))
            .child(
                div()
                    .font_family(fonts.mono.clone())
                    .font_features(tabular_figures())
                    .text_color(colors::TEXT_2.to_hsla())
                    .child(format_unix_seconds(run.scheduled_at)),
            )
            .child(
                div()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(outcome_color.to_hsla())
                    .child(outcome_label(run.outcome)),
            ),
    );
    if let Some(reason) = run.reason {
        row = row.child(
            div()
                .text_size(unit(11.5))
                .text_color(colors::DANGER.to_hsla())
                .child(denial_reason_text(reason)),
        );
    }
    if let Some(reason) = &run.cancelled_reason {
        row = row.child(
            div()
                .text_size(unit(11.5))
                .text_color(colors::WARNING.to_hsla())
                .child(format!("Cancelled: {reason}")),
        );
    }
    if let Some(schedule) = &run.schedule {
        row = row.child(
            div()
                .text_size(unit(11.0))
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child(format!(
                    "Workspace {} · {}",
                    schedule.workspace_id, schedule.archive
                )),
        );
    }
    row
}
#[cfg(test)]
#[test]
fn row_distinguishes_explicit_mode_from_default() {
    assert_eq!(mode_label(Some("plan")), "Mode plan");
    assert_eq!(mode_label(None), "Default mode");
}
