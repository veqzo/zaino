//! Compact trigger rows, inline delete confirmation, menu, and details (`DESIGN.md` §18.2–§18.4).

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, Div, InteractiveElement as _, MouseButton, ParentElement as _, ScrollAnchor,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
};
use zaino_protocol::{Heartbeat, PrWatch, Schedule};

use crate::assets::FontFamilies;
use crate::daemon_client::{TriggerAction, TriggerKind};
use crate::model::triggers::{
    TriggerDot, TriggerKey, TriggerSortBucket, TriggerStateView, TriggersViewModel,
    format::usage_wait_harness_name, format_trigger_time, heartbeat_state, pr_watch_state,
    pr_watch_time_text, schedule_state, trigger_time_tooltip,
};
use crate::theme::{colors, tabular_figures, unit};
use crate::ui::components::{Button, button};

use super::details::render_details;
use super::{TriggersEvent, TriggersPage};

pub(super) struct RowItem<'a> {
    pub(super) key: TriggerKey,
    pub(super) name: String,
    pub(super) name_found: bool,
    pub(super) subtitle: String,
    pub(super) time_text: String,
    pub(super) time_is_mono: bool,
    pub(super) time_tooltip: String,
    pub(super) state: TriggerStateView,
    pub(super) prompt: Option<&'a str>,
    pub(super) mode: Option<&'a str>,
    pub(super) runs_summary: String,
    pub(super) created_by: Option<&'a str>,
    pub(super) paused: bool,
    pub(super) session_id: Option<&'a str>,
    pub(super) anchor: Option<ScrollAnchor>,
}

pub(super) fn collect_heartbeat_items<'a>(
    model: &'a TriggersViewModel,
    now_secs: i64,
) -> Vec<RowItem<'a>> {
    let mut items: Vec<RowItem<'a>> = model
        .snapshot
        .heartbeats
        .iter()
        .map(|item| heartbeat_row_item(item, model, now_secs))
        .collect();
    sort_items(&mut items, model);
    items
}

pub(super) fn collect_schedule_items<'a>(
    model: &'a TriggersViewModel,
    now_secs: i64,
) -> Vec<RowItem<'a>> {
    let mut items: Vec<RowItem<'a>> = model
        .snapshot
        .schedules
        .iter()
        .map(|item| schedule_row_item(item, model, now_secs))
        .collect();
    sort_items(&mut items, model);
    items
}

pub(super) fn collect_pr_watch_items<'a>(
    model: &'a TriggersViewModel,
    now_secs: i64,
) -> Vec<RowItem<'a>> {
    let mut items: Vec<RowItem<'a>> = model
        .snapshot
        .pr_watches
        .iter()
        .map(|item| pr_watch_row_item(item, model, now_secs))
        .collect();
    sort_items(&mut items, model);
    items
}

fn sort_items(items: &mut [RowItem<'_>], model: &TriggersViewModel) {
    items.sort_by(|a, b| {
        a.state.bucket.cmp(&b.state.bucket).then_with(|| {
            if a.state.bucket == TriggerSortBucket::Active {
                let next_a = next_run_of(&a.key, model);
                let next_b = next_run_of(&b.key, model);
                next_a.unwrap_or(i64::MAX).cmp(&next_b.unwrap_or(i64::MAX))
            } else {
                a.key.id.cmp(&b.key.id)
            }
        })
    });
}

fn next_run_of(key: &TriggerKey, model: &TriggersViewModel) -> Option<i64> {
    match key.kind {
        TriggerKind::Heartbeat => model
            .snapshot
            .heartbeats
            .iter()
            .find(|h| h.id == key.id)
            .and_then(|h| h.next_run),
        TriggerKind::Schedule => model
            .snapshot
            .schedules
            .iter()
            .find(|s| s.id == key.id)
            .and_then(|s| s.next_run),
        TriggerKind::PrWatch => model
            .snapshot
            .pr_watches
            .iter()
            .find(|w| w.id == key.id)
            .and_then(|w| w.next_run),
    }
}

fn heartbeat_row_item<'a>(
    item: &'a Heartbeat,
    model: &'a TriggersViewModel,
    now_secs: i64,
) -> RowItem<'a> {
    let key = TriggerKey::new(TriggerKind::Heartbeat, &item.id);
    let (name, name_found) = model.session_title(&item.config.session_id);
    let first_line = item.config.prompt.lines().next().unwrap_or("").to_owned();
    let harness_name = usage_wait_harness_name(item.usage_wait.as_ref());
    let (time_text, time_is_mono) = format_trigger_time(
        &item.config.trigger,
        item.config.timezone.as_deref(),
        &model.client_timezone,
        harness_name.as_deref(),
    );
    let time_tooltip = trigger_time_tooltip(
        &item.config.trigger,
        item.config.timezone.as_deref(),
        &model.client_timezone,
    );
    let state = heartbeat_state(
        item,
        model.latest_run(&key),
        now_secs,
        &model.client_timezone,
    );
    RowItem {
        key,
        name: name.to_owned(),
        name_found,
        subtitle: first_line,
        time_text,
        time_is_mono,
        time_tooltip,
        state,
        prompt: Some(&item.config.prompt),
        mode: item.config.mode.as_deref(),
        runs_summary: format!("{} of {} runs", item.runs, item.config.max_runs),
        created_by: item.created_by.as_deref(),
        paused: item.pause_reason.is_some(),
        session_id: Some(&item.config.session_id),
        anchor: None,
    }
}

fn schedule_row_item<'a>(
    item: &'a Schedule,
    model: &'a TriggersViewModel,
    now_secs: i64,
) -> RowItem<'a> {
    let key = TriggerKey::new(TriggerKind::Schedule, &item.id);
    let (ws_name, found) = model.workspace_name(&item.config.workspace_id);
    let first_line = item.config.prompt.lines().next().unwrap_or("").to_owned();
    let harness_name = usage_wait_harness_name(item.usage_wait.as_ref());
    let (time_text, time_is_mono) = format_trigger_time(
        &item.config.trigger,
        item.config.timezone.as_deref(),
        &model.client_timezone,
        harness_name.as_deref(),
    );
    let time_tooltip = trigger_time_tooltip(
        &item.config.trigger,
        item.config.timezone.as_deref(),
        &model.client_timezone,
    );
    let state = schedule_state(
        item,
        model.latest_run(&key),
        now_secs,
        &model.client_timezone,
    );
    let runs_summary = match item.config.max_runs {
        Some(max) => format!("{} of {max} runs", item.runs),
        None => format!("{} runs", item.runs),
    };
    RowItem {
        key,
        name: format!("{ws_name} · {}", item.config.role),
        name_found: found,
        subtitle: first_line,
        time_text,
        time_is_mono,
        time_tooltip,
        state,
        prompt: Some(&item.config.prompt),
        mode: item.config.mode.as_deref(),
        runs_summary,
        created_by: item.created_by.as_deref(),
        paused: item.pause_reason.is_some(),
        session_id: None,
        anchor: None,
    }
}

fn pr_watch_row_item<'a>(
    item: &'a PrWatch,
    model: &'a TriggersViewModel,
    now_secs: i64,
) -> RowItem<'a> {
    let key = TriggerKey::new(TriggerKind::PrWatch, &item.id);
    let name = match &item.title {
        Some(title) if !title.trim().is_empty() => format!("#{} {title}", item.config.number),
        _ => format!("{}#{}", item.config.repo, item.config.number),
    };
    let (sess_title, found) = model.session_title(&item.config.session_id);
    let state = pr_watch_state(
        item,
        model.latest_run(&key),
        now_secs,
        &model.client_timezone,
    );
    RowItem {
        key,
        name,
        name_found: found,
        subtitle: sess_title.to_owned(),
        time_text: pr_watch_time_text().to_owned(),
        time_is_mono: false,
        time_tooltip: format!("{}#{}", item.config.repo, item.config.number),
        state,
        prompt: None,
        mode: item.config.mode.as_deref(),
        runs_summary: format!("{} of {} runs", item.runs, item.config.max_runs),
        created_by: item.created_by.as_deref(),
        paused: item.pause_reason.is_some(),
        session_id: Some(&item.config.session_id),
        anchor: None,
    }
}

pub(super) fn render_section(
    kind: TriggerKind,
    items: Vec<RowItem<'_>>,
    model: &TriggersViewModel,
    fonts: &FontFamilies,
    connected: bool,
    window: &mut Window,
    cx: &mut Context<TriggersPage>,
) -> Option<Div> {
    if items.is_empty() {
        return None;
    }
    let count = items.len();
    let mut section = div().flex().flex_col().gap(unit(4.0)).child(
        div()
            .pt(unit(6.0))
            .pb(unit(2.0))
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
                    .child(count.to_string()),
            ),
    );
    for item in items {
        section = section.child(render_row(&item, model, fonts, connected, window, cx));
    }
    Some(section)
}

fn render_row(
    item: &RowItem<'_>,
    model: &TriggersViewModel,
    fonts: &FontFamilies,
    connected: bool,
    window: &mut Window,
    cx: &mut Context<TriggersPage>,
) -> Div {
    let key = item.key.clone();
    let confirming = model
        .confirm_delete
        .as_ref()
        .is_some_and(|pending| pending.kind == key.kind && pending.id == key.id);
    if confirming {
        let busy = model.busy.as_ref() == Some(&key);
        let running = item.state.dot == TriggerDot::SuccessPulse;
        return render_inline_delete(&key, running, busy, window, cx);
    }

    let expanded = model.expanded.as_ref() == Some(&key);
    let menu_open = model.row_menu.as_ref() == Some(&key);
    let row_err = model
        .row_error
        .as_ref()
        .filter(|(k, _)| k == &key)
        .map(|(_, msg)| msg.clone());

    let toggle_key = key.clone();
    let menu_key = key.clone();
    let right_click_key = key.clone();
    let selector_id = key.id.clone();

    let dot = render_dot(item.state.dot);
    let name_color = if item.name_found {
        colors::TEXT
    } else {
        colors::TEXT_MUTED
    };
    let state_color = match item.state.dot {
        TriggerDot::Danger => colors::DANGER,
        TriggerDot::Warning => colors::WARNING,
        TriggerDot::Success | TriggerDot::SuccessPulse => colors::TEXT_2,
        TriggerDot::Muted | TriggerDot::None => colors::TEXT_MUTED,
    };

    let time_selector = format!("trigger-time-{}", key.id);
    let mut time_el = div()
        .id(SharedString::from(format!(
            "trigger-time-{:?}-{}",
            key.kind, key.id
        )))
        .debug_selector(move || time_selector)
        .flex_shrink_0()
        .text_size(unit(if item.time_is_mono { 11.0 } else { 12.0 }))
        .text_color(colors::TEXT_2.to_hsla())
        .child(item.time_text.clone());
    if item.time_is_mono {
        time_el = time_el.font_family(fonts.mono.clone());
    }
    let time_el = time_el.tooltip(crate::ui::sync_row::sync_tooltip(SharedString::from(
        item.time_tooltip.clone(),
    )));

    let mut row = div()
        .id(SharedString::from(format!(
            "trigger-row-{:?}-{}",
            key.kind, key.id
        )))
        .debug_selector(move || format!("trigger-card-{selector_id}"))
        .anchor_scroll(item.anchor.clone())
        .relative()
        .h(unit(44.0))
        .px(unit(10.0))
        .rounded(unit(9.0))
        .when(menu_open, |el| el.bg(colors::BG_HOVER.to_hsla()))
        .when(!connected, |el| el.opacity(0.5))
        .when(connected, |el| {
            el.cursor_pointer()
                .hover(|s| s.bg(colors::BG_HOVER.to_hsla()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.toggle_history(toggle_key.kind, toggle_key.id.clone(), cx);
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, _, _, cx| {
                        this.open_row_menu(right_click_key.clone(), cx);
                        cx.stop_propagation();
                    }),
                )
        })
        .flex()
        .items_center()
        .gap(unit(10.0))
        .child(dot)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .justify_center()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(unit(6.0))
                        .min_w_0()
                        .child(
                            div()
                                .text_size(unit(13.0))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(name_color.to_hsla())
                                .overflow_hidden()
                                .text_ellipsis()
                                .child(item.name.clone()),
                        )
                        .when_some(model.daemon_tag.as_ref(), |el, tag| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .px(unit(5.0))
                                    .rounded(unit(5.0))
                                    .bg(colors::BG_HOVER.to_hsla())
                                    .text_size(unit(10.0))
                                    .text_color(colors::TEXT_MUTED.to_hsla())
                                    .child(tag.clone()),
                            )
                        }),
                )
                .when(!item.subtitle.is_empty(), |el| {
                    el.child(
                        div()
                            .text_size(unit(11.5))
                            .text_color(colors::TEXT_MUTED.to_hsla())
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(item.subtitle.clone()),
                    )
                }),
        )
        .child(time_el)
        .child(render_row_state(item, state_color));

    if connected {
        row = row.child(render_row_menu_button(&key, menu_key, cx));
    }

    let mut wrapper = div().relative().flex().flex_col().child(row);
    if menu_open {
        wrapper = wrapper.child(render_row_menu(item, cx));
    }
    if let Some(err) = row_err {
        wrapper = wrapper.child(
            div()
                .pl(unit(26.0))
                .pt(unit(2.0))
                .child(super::error_line(err)),
        );
    }
    if expanded {
        wrapper = wrapper.child(render_details(item, model, fonts, window, cx));
    }
    wrapper
}

fn render_row_state(item: &RowItem<'_>, state_color: crate::theme::ColorToken) -> Div {
    div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(unit(6.0))
        .text_size(unit(12.0))
        .font_features(tabular_figures())
        .text_color(state_color.to_hsla())
        .child(item.state.text.clone())
        .when_some(item.state.secondary.as_ref(), |el, sec| {
            el.child(
                div()
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child(sec.clone()),
            )
        })
}

fn render_row_menu_button(
    key: &TriggerKey,
    menu_key: TriggerKey,
    cx: &mut Context<TriggersPage>,
) -> gpui::Stateful<Div> {
    let menu_sel = key.id.clone();
    div()
        .id(SharedString::from(format!(
            "trigger-menu-btn-{:?}-{}",
            key.kind, key.id
        )))
        .debug_selector(move || format!("trigger-menu-{menu_sel}"))
        .w(unit(28.0))
        .h(unit(28.0))
        .rounded(unit(7.0))
        .flex()
        .items_center()
        .justify_center()
        .text_size(unit(14.0))
        .text_color(colors::TEXT_3.to_hsla())
        .hover(|s| {
            s.bg(colors::BG_SELECTED.to_hsla())
                .text_color(colors::TEXT.to_hsla())
        })
        .on_click(cx.listener(move |this, _, _, cx| {
            this.open_row_menu(menu_key.clone(), cx);
            cx.stop_propagation();
        }))
        .child("⋯")
}

fn render_dot(dot: TriggerDot) -> Div {
    let color = match dot {
        TriggerDot::None => colors::TRANSPARENT,
        TriggerDot::Muted => colors::IDLE,
        TriggerDot::Success | TriggerDot::SuccessPulse => colors::SUCCESS,
        TriggerDot::Warning => colors::WARNING,
        TriggerDot::Danger => colors::DANGER,
    };
    div()
        .flex_shrink_0()
        .w(unit(6.0))
        .h(unit(6.0))
        .rounded_full()
        .bg(color.to_hsla())
}

fn render_inline_delete(
    key: &TriggerKey,
    running: bool,
    busy: bool,
    window: &mut Window,
    cx: &mut Context<TriggersPage>,
) -> Div {
    let kind = key.kind;
    let id = key.id.clone();
    let sel_id = id.clone();
    let confirm_sel = id.clone();
    let cancel_sel = id.clone();
    let mut text = format!("Delete this {} and its history?", kind.label());
    if running {
        text.push_str(" The current run stops.");
    }
    div()
        .debug_selector(move || format!("trigger-delete-confirm-{sel_id}"))
        .h(unit(44.0))
        .px(unit(10.0))
        .rounded(unit(9.0))
        .bg(colors::DANGER_BG.to_hsla())
        .border_1()
        .border_color(colors::DANGER_BORDER.to_hsla())
        .flex()
        .items_center()
        .justify_between()
        .gap(unit(10.0))
        .child(
            div()
                .text_size(unit(12.5))
                .text_color(colors::TEXT.to_hsla())
                .child(text),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(unit(8.0))
                .child(
                    button(
                        SharedString::from(format!("trigger-cancel-delete-{kind:?}-{id}")),
                        Button::Bordered,
                        true,
                        window,
                        cx,
                    )
                    .debug_selector(move || format!("trigger-cancel-delete-{cancel_sel}"))
                    .on_click(cx.listener(|this, _, _, cx| this.cancel_delete(cx)))
                    .child("Cancel"),
                )
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "trigger-confirm-delete-{kind:?}-{id}"
                        )))
                        .debug_selector(move || format!("trigger-confirm-delete-{confirm_sel}"))
                        .px(unit(10.0))
                        .h(unit(28.0))
                        .rounded(unit(8.0))
                        .flex()
                        .items_center()
                        .text_size(unit(12.5))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(colors::DANGER.to_hsla())
                        .when(!busy, |el| {
                            el.cursor_pointer()
                                .hover(|s| s.bg(colors::BG_HOVER.to_hsla()))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.run_action(kind, id.clone(), TriggerAction::Delete, cx);
                                }))
                        })
                        .child("Delete"),
                ),
        )
}

fn render_row_menu(item: &RowItem<'_>, cx: &mut Context<TriggersPage>) -> gpui::Deferred {
    let key = item.key.clone();
    let edit_key = key.clone();
    let toggle_key = key.clone();
    let delete_key = key.clone();
    let delete_label = item.name.clone();
    let delete_running = item.state.dot == TriggerDot::SuccessPulse;
    let toggle_action = if item.paused {
        TriggerAction::Resume
    } else {
        TriggerAction::Pause
    };
    let open_session_id = item
        .session_id
        .filter(|_| key.kind != TriggerKind::Schedule)
        .map(str::to_owned);

    let mut menu = div()
        .debug_selector(|| "trigger-row-menu".into())
        .w(unit(180.0))
        .p(unit(5.0))
        .rounded(unit(12.0))
        .bg(colors::BG_POPOVER.to_hsla())
        .border_1()
        .border_color(colors::BORDER_POPOVER.to_hsla())
        .flex()
        .flex_col()
        .child(menu_item(
            "row-menu-edit",
            "Edit…",
            false,
            cx.listener(move |this, _, window, cx| {
                this.open_edit(&edit_key, window, cx);
                cx.stop_propagation();
            }),
        ))
        .child(menu_item(
            "row-menu-toggle",
            if item.paused { "Resume" } else { "Pause" },
            false,
            cx.listener(move |this, _, _, cx| {
                this.close_row_menu(cx);
                this.run_action(toggle_key.kind, toggle_key.id.clone(), toggle_action, cx);
                cx.stop_propagation();
            }),
        ));

    if let Some(sid) = open_session_id {
        menu = menu.child(menu_item(
            "row-menu-open-session",
            "Open Session",
            false,
            cx.listener(move |this, _, _, cx| {
                this.close_row_menu(cx);
                cx.emit(TriggersEvent::OpenSession(sid.clone()));
                cx.stop_propagation();
            }),
        ));
    }

    menu = menu
        .child(
            div()
                .my(unit(4.0))
                .h(unit(1.0))
                .bg(colors::BG_SEGMENT.to_hsla()),
        )
        .child(menu_item(
            "row-menu-delete",
            "Delete…",
            true,
            cx.listener(move |this, _, _, cx| {
                this.close_row_menu(cx);
                this.request_delete(
                    delete_key.kind,
                    delete_key.id.clone(),
                    delete_label.clone(),
                    delete_running,
                    cx,
                );
                cx.stop_propagation();
            }),
        ));

    crate::ui::layers::Layer::Popover.raise(
        div()
            .absolute()
            .top(unit(38.0))
            .right(unit(8.0))
            .child(menu),
    )
}

fn menu_item(
    id: &'static str,
    label: &'static str,
    danger: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .h(unit(30.0))
        .px(unit(10.0))
        .rounded(unit(8.0))
        .cursor_pointer()
        .flex()
        .items_center()
        .text_size(unit(12.5))
        .text_color(if danger {
            colors::DANGER.to_hsla()
        } else {
            colors::TEXT_BODY.to_hsla()
        })
        .hover(|s| s.bg(colors::BG_HOVER.to_hsla()))
        .on_click(on_click)
        .child(label)
}
