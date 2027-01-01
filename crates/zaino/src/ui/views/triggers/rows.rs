//! Compact trigger rows, inline delete confirmation, menu, and details (`DESIGN.md` §18.2–§18.4).

use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::time::Instant;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AppContext as _, Context, Div, Entity, FocusHandle, InteractiveElement as _, MouseButton,
    ParentElement as _, ScrollAnchor, SharedString, StatefulInteractiveElement as _, Styled as _,
    Window, div,
};
use zaino_protocol::{Heartbeat, PrWatch, Schedule};

use crate::assets::FontFamilies;
use crate::daemon_client::TriggerKind;
use crate::model::triggers::{
    TriggerDot, TriggerKey, TriggerSortBucket, TriggerStateView, TriggersViewModel,
    format::usage_wait_harness_name, format_trigger_time, heartbeat_state, pr_watch_state,
    pr_watch_time_text, schedule_state, trigger_time_tooltip,
};
use crate::theme::{colors, tabular_figures, unit};
use crate::ui::sync_row::PulseRing;

use super::details::render_details;
use super::motion;
use super::row_menu::{render_inline_delete, render_row_menu};
use super::TriggersPage;

#[derive(Clone, Copy)]
pub(super) struct RowAnim<'a> {
    pub(super) now: Instant,
    pub(super) animate: bool,
    pub(super) details_progress: f32,
    pub(super) closing: Option<&'a (TriggerKey, f32)>,
}

fn row_signature(item: &RowItem<'_>) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    item.name.hash(&mut hasher);
    item.subtitle.hash(&mut hasher);
    item.time_text.hash(&mut hasher);
    item.state.text.hash(&mut hasher);
    item.state.secondary.hash(&mut hasher);
    (item.state.dot as u8).hash(&mut hasher);
    hasher.finish()
}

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

#[expect(clippy::too_many_arguments, reason = "Row state, focus, and animation maps live on TriggersPage")]
pub(super) fn render_section(
    kind: TriggerKind,
    items: Vec<RowItem<'_>>,
    model: &TriggersViewModel,
    fonts: &FontFamilies,
    connected: bool,
    row_focus: &mut BTreeMap<TriggerKey, FocusHandle>,
    pulses: &mut BTreeMap<TriggerKey, Entity<PulseRing>>,
    row_fades: &mut BTreeMap<TriggerKey, (u64, Instant)>,
    anim: RowAnim<'_>,
    window: &mut Window,
    cx: &mut Context<TriggersPage>,
) -> Option<(Div, bool)> {
    if items.is_empty() {
        return None;
    }
    let count = items.len();
    let mut needs_frame = false;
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
        let (row, active) = render_row(
            &item, model, fonts, connected, row_focus, pulses, row_fades, anim, window, cx,
        );
        needs_frame |= active;
        section = section.child(row);
    }
    Some((section, needs_frame))
}

#[expect(clippy::too_many_arguments, reason = "Row state, focus, and animation maps live on TriggersPage")]
fn render_row(
    item: &RowItem<'_>,
    model: &TriggersViewModel,
    fonts: &FontFamilies,
    connected: bool,
    row_focus: &mut BTreeMap<TriggerKey, FocusHandle>,
    pulses: &mut BTreeMap<TriggerKey, Entity<PulseRing>>,
    row_fades: &mut BTreeMap<TriggerKey, (u64, Instant)>,
    anim: RowAnim<'_>,
    window: &mut Window,
    cx: &mut Context<TriggersPage>,
) -> (Div, bool) {
    let key = item.key.clone();
    let confirming = model
        .confirm_delete
        .as_ref()
        .is_some_and(|pending| pending.kind == key.kind && pending.id == key.id);
    if confirming {
        let busy = model.busy.as_ref() == Some(&key);
        let running = item.state.dot == TriggerDot::SuccessPulse;
        return (render_inline_delete(&key, running, busy, window, cx), false);
    }

    let sig = row_signature(item);
    let fade_start = match row_fades.get(&key) {
        Some((prev_sig, started)) if *prev_sig == sig => *started,
        _ => {
            row_fades.insert(key.clone(), (sig, anim.now));
            anim.now
        }
    };
    let (fade_progress, fade_active) =
        motion::eased_progress(Some(fade_start), anim.now, motion::ROW_FADE_DURATION, anim.animate);
    let row_opacity = fade_progress * if connected { 1.0 } else { 0.5 };

    let expanded = model.expanded.as_ref() == Some(&key);
    let menu_open = model.row_menu.as_ref() == Some(&key);
    let row_err = model
        .row_error
        .as_ref()
        .filter(|(k, _)| k == &key)
        .map(|(_, msg)| msg.clone());

    let focus_handle = row_focus
        .entry(key.clone())
        .or_insert_with(|| cx.focus_handle().tab_stop(true))
        .clone();
    let row_focused = focus_handle.is_focused(window);
    let group_name = SharedString::from(format!("trigger-row-group-{:?}-{}", key.kind, key.id));

    let toggle_key = key.clone();
    let menu_key = key.clone();
    let key_menu_key = key.clone();
    let right_click_key = key.clone();
    let selector_id = key.id.clone();

    let dot = render_dot(&key, item.state.dot, pulses, cx);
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
        .group(group_name.clone())
        .track_focus(&focus_handle)
        .debug_selector(move || format!("trigger-card-{selector_id}"))
        .anchor_scroll(item.anchor.clone())
        .relative()
        .h(unit(44.0))
        .px(unit(10.0))
        .rounded(unit(9.0))
        .opacity(row_opacity)
        .when(menu_open, |el| el.bg(colors::BG_HOVER.to_hsla()))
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
                .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                    let m = event.keystroke.modifiers;
                    let shift_f10 = event.keystroke.key == "f10"
                        && m.shift
                        && !m.control
                        && !m.platform
                        && !m.alt;
                    let menu_key_pressed = event.keystroke.key == "menu"
                        && !m.shift
                        && !m.control
                        && !m.platform
                        && !m.alt;
                    if shift_f10 || menu_key_pressed {
                        this.open_row_menu(key_menu_key.clone(), cx);
                        cx.stop_propagation();
                    } else if event.keystroke.key == "escape" && menu_open {
                        this.close_row_menu(cx);
                        cx.stop_propagation();
                    }
                }))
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
        row = row.child(render_row_menu_button(
            &key,
            menu_key,
            group_name,
            menu_open || row_focused,
            cx,
        ));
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
        wrapper = wrapper.child(render_details(
            item,
            model,
            fonts,
            anim.details_progress,
            window,
            cx,
        ));
    } else if let Some((closing_key, progress)) = anim.closing
        && closing_key == &key
    {
        wrapper = wrapper.child(render_details(item, model, fonts, *progress, window, cx));
    }
    (wrapper, fade_active)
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
    group_name: SharedString,
    visible: bool,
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
        .opacity(if visible { 1.0 } else { 0.0 })
        .group_hover(group_name, |s| s.opacity(1.0))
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

fn render_dot(
    key: &TriggerKey,
    dot: TriggerDot,
    pulses: &mut BTreeMap<TriggerKey, Entity<PulseRing>>,
    cx: &mut Context<TriggersPage>,
) -> Div {
    if dot == TriggerDot::SuccessPulse {
        let debug_id = format!("trigger-pulse-{}", key.id);
        let entity = pulses
            .entry(key.clone())
            .or_insert_with(|| cx.new(|_| PulseRing::new(debug_id, colors::SUCCESS)))
            .clone();
        entity.update(cx, |ring, cx| ring.configure(true, colors::SUCCESS, cx));
        return div().flex_shrink_0().child(entity);
    }
    if let Some(entity) = pulses.get(key) {
        entity.update(cx, |ring, cx| ring.configure(false, colors::SUCCESS, cx));
    }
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
