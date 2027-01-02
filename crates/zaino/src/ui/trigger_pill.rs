//! Composer trigger pill for the Session on screen (`DESIGN.md` §18.6).

use chrono_tz::Tz;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    BoxShadow, Div, InteractiveElement as _, ParentElement as _, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, div, point, px,
};

use crate::assets::IconName;
use crate::daemon_client::{TriggerAction, TriggerKind};
use crate::model::triggers::{
    TriggerDot, TriggerKey, TriggerSortBucket, TriggersViewModel, format::format_hh_mm,
    format_trigger_time, heartbeat_state, pr_watch_state, pr_watch_time_text,
};
use crate::theme::{colors, tabular_figures, unit};
use crate::ui::components::icon;

pub(crate) const POPOVER_WIDTH: f32 = 320.0;
pub(crate) const NARROW_COMPOSER_WIDTH: f32 = 640.0;

/// Summary displayed in the composer context row pill for one Session (§18.6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TriggerPillSummary {
    pub(crate) label: String,
    pub(crate) extra_count: usize,
    pub(crate) dot: TriggerDot,
}

/// One row shown inside the 320px composer trigger pill popover (§18.6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TriggerPillRow {
    pub(crate) key: TriggerKey,
    pub(crate) dot: TriggerDot,
    pub(crate) title: String,
    pub(crate) time_text: String,
    pub(crate) state_text: String,
    pub(crate) paused: bool,
}

impl TriggerPillRow {
    pub(crate) fn toggle_action(&self) -> TriggerAction {
        if self.paused {
            TriggerAction::Resume
        } else {
            TriggerAction::Pause
        }
    }
}

/// Collects the non-complete triggers attached to `session_id` for the popover (§18.6).
pub(crate) fn session_trigger_rows(
    model: &TriggersViewModel,
    session_id: &str,
    now_secs: i64,
) -> Vec<TriggerPillRow> {
    let mut rows = Vec::new();
    for hb in &model.snapshot.heartbeats {
        if hb.config.session_id != session_id {
            continue;
        }
        let st = heartbeat_state(hb, hb.last_run.as_ref(), now_secs, &model.client_timezone);
        if st.bucket == TriggerSortBucket::Complete {
            continue;
        }
        let (time_text, _) = format_trigger_time(
            &hb.config.trigger,
            hb.config.timezone.as_deref(),
            &model.client_timezone,
            None,
        );
        let first_line = hb.config.prompt.lines().next().unwrap_or("").trim();
        let title = if first_line.is_empty() {
            "Heartbeat".to_owned()
        } else {
            first_line.to_owned()
        };
        rows.push(TriggerPillRow {
            key: TriggerKey::new(TriggerKind::Heartbeat, &hb.id),
            dot: st.dot,
            title,
            time_text,
            state_text: st.text,
            paused: hb.pause_reason.is_some(),
        });
    }
    for watch in &model.snapshot.pr_watches {
        if watch.config.session_id != session_id {
            continue;
        }
        let st = pr_watch_state(
            watch,
            watch.last_run.as_ref(),
            now_secs,
            &model.client_timezone,
        );
        if st.bucket == TriggerSortBucket::Complete {
            continue;
        }
        let title = match &watch.title {
            Some(t) if !t.trim().is_empty() => format!("#{} {t}", watch.config.number),
            _ => format!("{}#{}", watch.config.repo, watch.config.number),
        };
        rows.push(TriggerPillRow {
            key: TriggerKey::new(TriggerKind::PrWatch, &watch.id),
            dot: st.dot,
            title,
            time_text: pr_watch_time_text().to_owned(),
            state_text: st.text,
            paused: watch.pause_reason.is_some(),
        });
    }
    rows
}

/// Renders the 320px popover above the composer trigger pill (§18.6, look of §11).
pub(crate) fn render_trigger_popover<F, G, T>(
    rows: &[TriggerPillRow],
    cx: &mut gpui::Context<T>,
    on_toggle: F,
    on_open_triggers: G,
) -> Stateful<Div>
where
    T: 'static,
    F: Fn(&mut T, TriggerKind, String, TriggerAction, &mut gpui::Context<T>) + 'static + Clone,
    G: Fn(&mut T, &mut gpui::Window, &mut gpui::Context<T>) + 'static,
{
    let mut card = div()
        .id("trigger-pill-popover")
        .debug_selector(|| "trigger-pill-popover".into())
        .w(unit(POPOVER_WIDTH))
        .p(unit(6.0))
        .rounded(unit(12.0))
        .bg(colors::BG_POPOVER.to_hsla())
        .border_1()
        .border_color(colors::BORDER_POPOVER.to_hsla())
        .shadow(vec![BoxShadow {
            color: gpui::hsla(0.0, 0.0, 0.0, 0.55),
            offset: point(px(0.0), px(18.0)), // fixed-px: popover shadow offset
            blur_radius: px(40.0),            // fixed-px: popover shadow blur
            spread_radius: px(0.0),
            inset: false,
        }])
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(|_, _, cx| cx.stop_propagation())
        .flex()
        .flex_col()
        .gap(unit(2.0));

    for (idx, row) in rows.iter().enumerate() {
        let dot_color = match row.dot {
            TriggerDot::Success | TriggerDot::SuccessPulse => Some(colors::SUCCESS),
            TriggerDot::Warning => Some(colors::WARNING),
            TriggerDot::Danger => Some(colors::DANGER),
            TriggerDot::Muted => Some(colors::TEXT_MUTED),
            TriggerDot::None => None,
        };
        let action = row.toggle_action();
        let row_kind = row.key.kind;
        let row_id = row.key.id.clone();
        let on_toggle_cb = on_toggle.clone();
        let toggle_label = if row.paused { "Resume" } else { "Pause" };
        card = card.child(
            div()
                .id(SharedString::from(format!("trigger-pill-row-{idx}")))
                .px(unit(8.0))
                .py(unit(6.0))
                .rounded(unit(8.0))
                .hover(|s| s.bg(colors::BG_HOVER.to_hsla()))
                .flex()
                .items_center()
                .gap(unit(8.0))
                .child(
                    div()
                        .flex_shrink_0()
                        .w(unit(6.0))
                        .h(unit(6.0))
                        .rounded_full()
                        .when_some(dot_color, |el, c| el.bg(c.to_hsla())),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(unit(1.0))
                        .child(
                            div()
                                .text_size(unit(12.5))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(colors::TEXT.to_hsla())
                                .overflow_hidden()
                                .text_ellipsis()
                                .child(row.title.clone()),
                        )
                        .child(
                            div()
                                .text_size(unit(11.0))
                                .font_features(tabular_figures())
                                .text_color(colors::TEXT_MUTED.to_hsla())
                                .overflow_hidden()
                                .text_ellipsis()
                                .child(format!("{} · {}", row.time_text, row.state_text)),
                        ),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("trigger-pill-toggle-{idx}")))
                        .debug_selector(move || format!("trigger-pill-toggle-{idx}"))
                        .flex_shrink_0()
                        .h(unit(26.0))
                        .px(unit(9.0))
                        .rounded(unit(8.0))
                        .border_1()
                        .border_color(colors::BORDER.to_hsla())
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .text_size(unit(11.5))
                        .text_color(colors::TEXT_2.to_hsla())
                        .hover(|s| s.bg(colors::BG_HOVER.to_hsla()))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            on_toggle_cb(this, row_kind, row_id.clone(), action, cx);
                        }))
                        .child(toggle_label),
                ),
        );
    }

    card.child(
        div()
            .h(px(1.0))
            .my(unit(4.0))
            .mx(unit(4.0))
            .bg(colors::BG_SEGMENT.to_hsla()),
    )
    .child(
        div()
            .id("trigger-pill-open-triggers")
            .debug_selector(|| "trigger-pill-open-triggers".into())
            .h(unit(30.0))
            .px(unit(8.0))
            .rounded(unit(8.0))
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_between()
            .text_size(unit(12.5))
            .text_color(colors::TEXT_2.to_hsla())
            .hover(|s| s.bg(colors::BG_HOVER.to_hsla()))
            .on_click(cx.listener(move |this, _, window, cx| {
                on_open_triggers(this, window, cx);
            }))
            .child("Open in Triggers"),
    )
}

/// Computes the composer pill summary for `session_id` from non-complete triggers.
pub(crate) fn summarize_session_triggers(
    model: &TriggersViewModel,
    session_id: &str,
    now_secs: i64,
) -> Option<TriggerPillSummary> {
    let tz: Tz = model.client_timezone.parse().unwrap_or(Tz::UTC);
    let mut entries: Vec<(bool, Option<i64>, String, TriggerDot)> = Vec::new();

    for hb in &model.snapshot.heartbeats {
        if hb.config.session_id != session_id {
            continue;
        }
        let st = heartbeat_state(hb, hb.last_run.as_ref(), now_secs, &model.client_timezone);
        if st.bucket == TriggerSortBucket::Complete {
            continue;
        }
        let label = hb
            .next_run
            .map_or_else(|| "reset".to_owned(), |ts| format_hh_mm(ts, tz));
        entries.push((false, hb.next_run, label, st.dot));
    }

    for watch in &model.snapshot.pr_watches {
        if watch.config.session_id != session_id {
            continue;
        }
        let st = pr_watch_state(
            watch,
            watch.last_run.as_ref(),
            now_secs,
            &model.client_timezone,
        );
        if st.bucket == TriggerSortBucket::Complete {
            continue;
        }
        entries.push((
            true,
            watch.next_run,
            format!("#{}", watch.config.number),
            st.dot,
        ));
    }

    if entries.is_empty() {
        return None;
    }

    // PR Watch next_run is a 30 s poll timer, not a user wake-up; prefer Heartbeats.
    entries.sort_by_key(|(is_pr_watch, next, _, _)| (*is_pr_watch, next.unwrap_or(i64::MAX)));
    let dot = if entries.iter().any(|(_, _, _, d)| *d == TriggerDot::Danger) {
        TriggerDot::Danger
    } else if entries.iter().any(|(_, _, _, d)| *d == TriggerDot::Warning) {
        TriggerDot::Warning
    } else {
        TriggerDot::None
    };
    let label = entries[0].2.clone();
    let extra_count = entries.len().saturating_sub(1);
    Some(TriggerPillSummary {
        label,
        extra_count,
        dot,
    })
}

/// Renders the 30px composer trigger pill, optionally collapsing to icon-only when space is short (§18.6).
pub(crate) fn render_trigger_pill_compact(
    summary: &TriggerPillSummary,
    icon_only: bool,
) -> Stateful<Div> {
    let dot_color = match summary.dot {
        TriggerDot::Danger => Some(colors::DANGER),
        TriggerDot::Warning => Some(colors::WARNING),
        _ => None,
    };
    let pill = div()
        .id("composer-trigger-pill")
        .debug_selector(|| "composer-trigger-pill".into())
        .h(unit(30.0))
        .px(unit(if icon_only { 8.0 } else { 10.0 }))
        .rounded(unit(9.0))
        .bg(colors::BG_INPUT.to_hsla())
        .border_1()
        .border_color(colors::BORDER.to_hsla())
        .cursor_pointer()
        .hover(|s| s.bg(colors::BG_HOVER.to_hsla()))
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap(unit(6.0))
        .text_size(unit(12.0))
        .font_features(tabular_figures())
        .text_color(colors::TEXT_2.to_hsla())
        .child(icon(IconName::Triggers, colors::TEXT_3).size(unit(13.0)))
        .when(!icon_only, |el| {
            el.child(
                div()
                    .debug_selector(|| "composer-trigger-pill-label".into())
                    .child(summary.label.clone()),
            )
            .when(summary.extra_count > 0, |el| {
                el.child(
                    div()
                        .text_size(unit(11.0))
                        .text_color(colors::TEXT_MUTED.to_hsla())
                        .child(format!("+{}", summary.extra_count)),
                )
            })
        })
        .when_some(dot_color, |el, color| {
            el.child(
                div()
                    .w(unit(6.0))
                    .h(unit(6.0))
                    .rounded_full()
                    .bg(color.to_hsla()),
            )
        });
    if icon_only {
        let tooltip = if summary.extra_count > 0 {
            format!("{} +{}", summary.label, summary.extra_count)
        } else {
            summary.label.clone()
        };
        pill.tooltip(crate::ui::sync_row::sync_tooltip(SharedString::from(
            tooltip,
        )))
    } else {
        pill
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zaino_protocol::{
        Heartbeat, HeartbeatCreate, PrState, PrWatch, PrWatchCreate, TimeTrigger,
    };

    #[test]
    fn summarizes_active_triggers_and_ignores_complete() {
        let mut model = TriggersViewModel::new();
        model.client_timezone = "UTC".to_owned();
        model.snapshot.heartbeats.push(Heartbeat {
            id: "1".into(),
            config: HeartbeatCreate {
                timezone: Some("UTC".into()),
                mode: None,
                session_id: "s1".into(),
                prompt: "Ping".into(),
                trigger: TimeTrigger::Cron("*/15 * * * *".into()),
                max_runs: 10,
            },
            next_run: Some(1_800_021_900), // 14:05 UTC
            runs: 0,
            pause_reason: None,
            usage_wait: None,
            created_by: None,
            title: None,
            pr_state: None,
            last_error: None,
            last_run: None,
        });
        model.snapshot.pr_watches.push(PrWatch {
            id: "2".into(),
            config: PrWatchCreate {
                mode: None,
                session_id: "s1".into(),
                repo: "veqzo/zaino".into(),
                number: 535,
                max_runs: 10,
            },
            next_run: Some(1_800_022_000),
            runs: 0,
            pause_reason: Some("usage limit reached".into()),
            usage_wait: None,
            created_by: None,
            title: None,
            pr_state: Some(PrState::Open),
            last_error: None,
            last_run: None,
        });
        model.snapshot.pr_watches.push(PrWatch {
            id: "3".into(),
            config: PrWatchCreate {
                mode: None,
                session_id: "s1".into(),
                repo: "veqzo/zaino".into(),
                number: 400,
                max_runs: 10,
            },
            next_run: None,
            runs: 1,
            pause_reason: None,
            usage_wait: None,
            created_by: None,
            title: None,
            pr_state: Some(PrState::Merged),
            last_error: None,
            last_run: None,
        });

        let summary = summarize_session_triggers(&model, "s1", 1_800_021_000).expect("pill");
        assert_eq!(summary.label, "14:05");
        assert_eq!(summary.extra_count, 1);
        assert_eq!(summary.dot, TriggerDot::Warning);
        assert!(summarize_session_triggers(&model, "other", 1_800_021_000).is_none());
    }

    #[test]
    fn pr_watch_poll_does_not_override_heartbeat_wake_up() {
        let mut model = TriggersViewModel::new();
        model.client_timezone = "UTC".to_owned();
        model.snapshot.heartbeats.push(Heartbeat {
            id: "hb-1".into(),
            config: HeartbeatCreate {
                timezone: Some("UTC".into()),
                mode: None,
                session_id: "s1".into(),
                prompt: "Check".into(),
                trigger: TimeTrigger::Cron("*/15 * * * *".into()),
                max_runs: 10,
            },
            next_run: Some(1_800_021_900), // 14:05 UTC (15 min away)
            runs: 0,
            pause_reason: None,
            usage_wait: None,
            created_by: None,
            title: None,
            pr_state: None,
            last_error: None,
            last_run: None,
        });
        model.snapshot.pr_watches.push(PrWatch {
            id: "pw-1".into(),
            config: PrWatchCreate {
                mode: None,
                session_id: "s1".into(),
                repo: "veqzo/zaino".into(),
                number: 535,
                max_runs: 10,
            },
            next_run: Some(1_800_021_030), // 30s poll — earlier than heartbeat!
            runs: 0,
            pause_reason: None,
            usage_wait: None,
            created_by: None,
            title: None,
            pr_state: Some(PrState::Open),
            last_error: None,
            last_run: None,
        });

        let summary = summarize_session_triggers(&model, "s1", 1_800_021_000).expect("pill");
        assert_eq!(summary.label, "14:05");
        assert_eq!(summary.extra_count, 1);

        // When only a PR Watch is attached, the pill shows the PR number.
        model.snapshot.heartbeats.clear();
        let pr_only = summarize_session_triggers(&model, "s1", 1_800_021_000).expect("pr pill");
        assert_eq!(pr_only.label, "#535");
        assert_eq!(pr_only.extra_count, 0);
    }
}
