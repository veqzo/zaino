//! Composer trigger pill for the Session on screen (`DESIGN.md` §18.6).

use chrono_tz::Tz;
use gpui::prelude::FluentBuilder as _;
use gpui::{Div, InteractiveElement as _, ParentElement as _, Stateful, Styled as _, div};

use crate::assets::IconName;
use crate::model::triggers::{
    TriggerDot, TriggerSortBucket, TriggersViewModel, format::format_hh_mm, heartbeat_state,
    pr_watch_state,
};
use crate::theme::{colors, tabular_figures, unit};
use crate::ui::components::icon;

/// Summary displayed in the composer context row pill for one Session (§18.6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TriggerPillSummary {
    pub(crate) label: String,
    pub(crate) extra_count: usize,
    pub(crate) dot: TriggerDot,
}

/// Computes the composer pill summary for `session_id` from non-complete triggers.
pub(crate) fn summarize_session_triggers(
    model: &TriggersViewModel,
    session_id: &str,
    now_secs: i64,
) -> Option<TriggerPillSummary> {
    let tz: Tz = model.client_timezone.parse().unwrap_or(Tz::UTC);
    let mut entries: Vec<(Option<i64>, String, TriggerDot)> = Vec::new();

    for hb in &model.snapshot.heartbeats {
        if hb.config.session_id != session_id {
            continue;
        }
        let st = heartbeat_state(hb, None, now_secs, &model.client_timezone);
        if st.bucket == TriggerSortBucket::Complete {
            continue;
        }
        let label = hb
            .next_run
            .map_or_else(|| "reset".to_owned(), |ts| format_hh_mm(ts, tz));
        entries.push((hb.next_run, label, st.dot));
    }

    for watch in &model.snapshot.pr_watches {
        if watch.config.session_id != session_id {
            continue;
        }
        let st = pr_watch_state(watch, None, now_secs, &model.client_timezone);
        if st.bucket == TriggerSortBucket::Complete {
            continue;
        }
        entries.push((watch.next_run, format!("#{}", watch.config.number), st.dot));
    }

    if entries.is_empty() {
        return None;
    }

    entries.sort_by_key(|(next, _, _)| next.unwrap_or(i64::MAX));
    let dot = if entries.iter().any(|(_, _, d)| *d == TriggerDot::Danger) {
        TriggerDot::Danger
    } else if entries.iter().any(|(_, _, d)| *d == TriggerDot::Warning) {
        TriggerDot::Warning
    } else {
        TriggerDot::None
    };
    let label = entries[0].1.clone();
    let extra_count = entries.len().saturating_sub(1);
    Some(TriggerPillSummary {
        label,
        extra_count,
        dot,
    })
}

/// Renders the 30px composer trigger pill (§18.6).
pub(crate) fn render_trigger_pill(summary: &TriggerPillSummary) -> Stateful<Div> {
    let dot_color = match summary.dot {
        TriggerDot::Danger => Some(colors::DANGER),
        TriggerDot::Warning => Some(colors::WARNING),
        _ => None,
    };
    div()
        .id("composer-trigger-pill")
        .debug_selector(|| "composer-trigger-pill".into())
        .h(unit(30.0))
        .px(unit(10.0))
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
        .child(summary.label.clone())
        .when(summary.extra_count > 0, |el| {
            el.child(
                div()
                    .text_size(unit(11.0))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child(format!("+{}", summary.extra_count)),
            )
        })
        .when_some(dot_color, |el, color| {
            el.child(
                div()
                    .w(unit(6.0))
                    .h(unit(6.0))
                    .rounded_full()
                    .bg(color.to_hsla()),
            )
        })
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
        });

        let summary = summarize_session_triggers(&model, "s1", 1_800_021_000).expect("pill");
        assert_eq!(summary.label, "14:05");
        assert_eq!(summary.extra_count, 1);
        assert_eq!(summary.dot, TriggerDot::Warning);
        assert!(summarize_session_triggers(&model, "other", 1_800_021_000).is_none());
    }
}
