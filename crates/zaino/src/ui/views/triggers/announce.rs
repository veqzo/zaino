//! Decides which Daemon changes are worth a desktop notification (`DESIGN.md` §18.8).

use std::collections::{BTreeMap, BTreeSet};

use crate::daemon_client::TriggerKind;
use crate::model::triggers::format::{is_completion_reason, is_usage_limit_pause};
use crate::model::triggers::{
    TriggerKey, TriggersViewModel, heartbeat_state, pr_watch_state, schedule_state,
};

use super::{TriggerNotice, TriggerNoticeTarget};

/// What the Daemon already showed this Client. It outlives reconnects, so that one event gives
/// one notification.
#[derive(Default)]
pub(super) struct Announced {
    seen: Option<Seen>,
}

#[derive(Default)]
struct Seen {
    pauses: BTreeMap<TriggerKey, String>,
    requests: BTreeSet<String>,
}

struct Paused<'a> {
    key: TriggerKey,
    reason: &'a str,
    state_text: String,
}

impl Announced {
    /// Returns the notifications for a loaded snapshot. The first load only records it.
    pub(super) fn notices(
        &mut self,
        model: &TriggersViewModel,
        now_secs: i64,
    ) -> Vec<TriggerNotice> {
        let paused = paused_triggers(model, now_secs);
        let requests = &model.snapshot.schedule_requests;
        let next = Seen {
            pauses: paused
                .iter()
                .map(|p| (p.key.clone(), p.reason.to_owned()))
                .collect(),
            requests: requests.iter().map(|r| r.id.clone()).collect(),
        };
        let Some(seen) = self.seen.replace(next) else {
            return Vec::new();
        };
        let pause_notices = paused
            .into_iter()
            .filter(|p| seen.pauses.get(&p.key).map(String::as_str) != Some(p.reason))
            .filter(|p| is_news(p.reason))
            .map(pause_notice);
        let request_notices = requests
            .iter()
            .filter(|r| !seen.requests.contains(&r.id))
            .map(|r| TriggerNotice {
                message: "Schedule needs approval".to_owned(),
                target: TriggerNoticeTarget::ScheduleRequest(r.id.clone()),
            });
        pause_notices.chain(request_notices).collect()
    }
}

/// The user's own pause and a normal completion are not worth a notification.
fn is_news(reason: &str) -> bool {
    reason != "manual" && !is_completion_reason(reason)
}

fn pause_notice(paused: Paused<'_>) -> TriggerNotice {
    let label = paused.key.kind.label();
    let verb = if paused.key.kind != TriggerKind::PrWatch && is_usage_limit_pause(paused.reason) {
        "paused"
    } else {
        "stopped"
    };
    TriggerNotice {
        message: format!("{label} {verb}: {}", paused.state_text),
        target: TriggerNoticeTarget::Trigger(paused.key),
    }
}

fn paused_triggers(model: &TriggersViewModel, now_secs: i64) -> Vec<Paused<'_>> {
    let zone = &model.client_timezone;
    let snapshot = &model.snapshot;
    let heartbeats = snapshot.heartbeats.iter().filter_map(|item| {
        Some(Paused {
            key: TriggerKey::new(TriggerKind::Heartbeat, &item.id),
            reason: item.pause_reason.as_deref()?,
            state_text: heartbeat_state(item, None, now_secs, zone).text,
        })
    });
    let schedules = snapshot.schedules.iter().filter_map(|item| {
        Some(Paused {
            key: TriggerKey::new(TriggerKind::Schedule, &item.id),
            reason: item.pause_reason.as_deref()?,
            state_text: schedule_state(item, None, now_secs, zone).text,
        })
    });
    let pr_watches = snapshot.pr_watches.iter().filter_map(|item| {
        Some(Paused {
            key: TriggerKey::new(TriggerKind::PrWatch, &item.id),
            reason: item.pause_reason.as_deref()?,
            state_text: pr_watch_state(item, None, now_secs, zone).text,
        })
    });
    heartbeats.chain(schedules).chain(pr_watches).collect()
}
