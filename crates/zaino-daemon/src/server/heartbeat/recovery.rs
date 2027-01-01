use super::{Engine, RETAINED_LIMIT, Registry, Target};
use crate::session::SessionManager;
use tokio_util::sync::CancellationToken;
use zaino_protocol::{NOTIFY_TRIGGER_PAUSED, NOTIFY_TRIGGER_RUN_ENDED, RunOutcome};

impl<C> Engine<C> {
    pub(super) async fn recover_on_start(&mut self, shutdown: &CancellationToken) -> bool {
        let Some(sessions) = &self.sessions else {
            return false;
        };
        let recovered = tokio::select! {
            biased;
            () = shutdown.cancelled() => false,
            changed = recover_pending_schedules(&mut self.registry, sessions) => changed,
        };
        if recovered {
            self.flush_notices();
        }
        recovered
    }
}

pub(super) async fn recover_pending_schedules(
    registry: &mut Registry,
    sessions: &SessionManager,
) -> bool {
    let mut changed = false;
    let mut archived_sessions = Vec::new();
    for entry in &mut registry.entries {
        let Target::Schedule(config) = &entry.item.config else {
            continue;
        };
        let schedule_id = entry.item.id.clone();
        let previous_pause = entry.item.pause_reason.clone();
        let mut entry_changed = false;
        for run in &mut entry.history {
            if run.outcome != RunOutcome::Pending {
                continue;
            }
            let (schedule, archived) = sessions
                .recover_schedule_run(
                    &config.workspace_id,
                    config.auto_archive,
                    &schedule_id,
                    run.scheduled_at,
                )
                .await;
            run.schedule = schedule;
            archived_sessions.extend(archived);
            if run.reason.is_some() {
                run.outcome = RunOutcome::Refused;
                run.failure_reason = None;
            } else {
                run.outcome = RunOutcome::Failed;
                run.failure_reason = Some("Daemon restarted during run".to_owned());
            }
            entry_changed = true;
        }
        if entry_changed {
            changed = true;
            if entry.item.pause_reason.as_deref() != Some("manual")
                && entry.item.runs >= entry.item.config.max_runs()
            {
                entry.paused_for = None;
                entry.item.pause_reason = Some("run cap reached".into());
            } else if entry.item.pause_reason.as_deref() != Some("manual")
                && sessions.retained_limit(&schedule_id)
            {
                entry.paused_for = None;
                entry.item.pause_reason = Some(RETAINED_LIMIT.into());
            }
            registry
                .notices
                .push(entry.notice(NOTIFY_TRIGGER_RUN_ENDED));
            if previous_pause != entry.item.pause_reason {
                registry.notices.push(entry.notice(NOTIFY_TRIGGER_PAUSED));
            }
        }
    }
    let running = std::collections::HashSet::new();
    for session_id in archived_sessions {
        changed |= registry.archive(&session_id, &running);
    }
    changed
}
