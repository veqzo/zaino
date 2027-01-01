use std::sync::Arc;
use std::time::{Duration, Instant};

use super::{UsageGetResult, UsageSidebarSnapshot, UsageStatus, UsageTableSnapshot, ZainoShell};

fn resets(usage: Option<&UsageGetResult>) -> impl Iterator<Item = u64> {
    usage
        .into_iter()
        .flat_map(|usage| usage.harnesses.values())
        .flat_map(|entry| {
            entry.resets_at_epoch_seconds.into_iter().chain(
                entry
                    .windows
                    .iter()
                    .filter_map(|window| window.resets_at_epoch_seconds),
            )
        })
}

impl ZainoShell {
    pub(in crate::ui::shell) fn next_label_change(
        &self,
        now: Instant,
        millis: u64,
    ) -> Option<Instant> {
        let reset = resets(self.usage.observed.as_ref())
            .filter(|reset| *reset > millis / 1000)
            .min()
            .and_then(|reset| {
                now.checked_add(Duration::from_millis(reset.checked_mul(1000)? - millis))
            });
        self.sync.next_change(now).into_iter().chain(reset).min()
    }
}

fn displayed_usage(
    mut observed: Arc<Option<UsageGetResult>>,
    now: u64,
) -> Arc<Option<UsageGetResult>> {
    if resets(observed.as_ref().as_ref()).any(|reset| reset <= now)
        && let Some(usage) = Arc::make_mut(&mut observed)
    {
        for entry in usage.harnesses.values_mut() {
            let mut expired_limit = false;
            let mut active_limit = false;
            for window in &mut entry.windows {
                let full = window.used_percent.is_some_and(|used| used >= 100.0);
                if window.resets_at_epoch_seconds.is_some_and(|at| at <= now) {
                    expired_limit |= full;
                    window.used_percent = window.used_percent.map(|_| 0.0);
                } else {
                    active_limit |= full;
                }
            }
            if entry.status == UsageStatus::Limited
                && entry
                    .resets_at_epoch_seconds
                    .map_or(expired_limit && !active_limit, |at| at <= now)
            {
                entry.status = UsageStatus::Available;
            }
        }
    }
    observed
}

pub(in crate::ui::shell) fn snapshots(
    shell: &ZainoShell,
    reduce_motion: bool,
    pins: Option<Vec<String>>,
    now_epoch_seconds: u64,
) -> (UsageSidebarSnapshot, UsageTableSnapshot) {
    let observed = displayed_usage(shell.usage.observed.arc(), now_epoch_seconds);
    let sidebar = UsageSidebarSnapshot {
        observed: observed.clone(),
        pins,
        pins_open: shell.usage.pins_open,
        pin_selected: shell.usage.pin_selected,
        now_epoch_seconds,
        reduce_motion,
    };
    let table = UsageTableSnapshot {
        observed,
        refresh: shell.usage.refresh,
        task_busy: shell.usage.task.is_some(),
        reduce_motion,
        visible: shell.state.route == crate::model::NavRoute::Lineups,
        #[cfg(test)]
        frozen_fill: shell.usage.frozen_fill,
    };
    (sidebar, table)
}
