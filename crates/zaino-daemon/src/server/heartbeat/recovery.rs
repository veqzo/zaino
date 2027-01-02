use super::{Engine, RETAINED_LIMIT, Registry, Target};
use crate::session::SessionManager;
use futures_util::{FutureExt as _, future::BoxFuture, stream::FuturesUnordered};
use std::collections::HashSet;
use std::sync::Arc;
use zaino_protocol::{NOTIFY_TRIGGER_PAUSED, NOTIFY_TRIGGER_RUN_ENDED, RunOutcome, ScheduleResult};

/// A Schedule run that a stopped Daemon left without a result.
struct PendingRun {
    schedule_id: String,
    workspace_id: String,
    auto_archive: bool,
    scheduled_at: i64,
}

pub(super) struct Recovered {
    run: PendingRun,
    schedule: Option<ScheduleResult>,
    archived: Vec<String>,
}

pub(super) type Recovery = FuturesUnordered<BoxFuture<'static, Vec<Recovered>>>;

impl<C> Engine<C> {
    /// Recovery waits for Session locks. Their holders can wait for the engine,
    /// so the engine must keep serving commands meanwhile.
    pub(super) fn start_recovery(&self) -> (Recovery, HashSet<String>) {
        let recovery = Recovery::new();
        let Some(sessions) = self.sessions.clone() else {
            return (recovery, HashSet::new());
        };
        let runs = self.registry.pending_schedule_runs();
        let schedules = runs.iter().map(|run| run.schedule_id.clone()).collect();
        if !runs.is_empty() {
            recovery.push(recover(sessions, runs).boxed());
        }
        (recovery, schedules)
    }

    pub(super) fn finish_recovery(&mut self, recovered: Vec<Recovered>) -> bool {
        let Some(sessions) = &self.sessions else {
            return false;
        };
        self.registry.apply_recovered(recovered, sessions)
    }
}

async fn recover(sessions: Arc<SessionManager>, runs: Vec<PendingRun>) -> Vec<Recovered> {
    let mut recovered = Vec::with_capacity(runs.len());
    for run in runs {
        let (schedule, archived) = sessions
            .recover_schedule_run(
                &run.workspace_id,
                run.auto_archive,
                &run.schedule_id,
                run.scheduled_at,
            )
            .await;
        recovered.push(Recovered {
            run,
            schedule,
            archived,
        });
    }
    recovered
}

impl Registry {
    fn pending_schedule_runs(&self) -> Vec<PendingRun> {
        self.entries
            .iter()
            .filter_map(|entry| match &entry.item.config {
                Target::Schedule(config) => Some((entry, config)),
                _ => None,
            })
            .flat_map(|(entry, config)| {
                entry
                    .history
                    .iter()
                    .filter(|run| run.outcome == RunOutcome::Pending)
                    .map(|run| PendingRun {
                        schedule_id: entry.item.id.clone(),
                        workspace_id: config.workspace_id.clone(),
                        auto_archive: config.auto_archive,
                        scheduled_at: run.scheduled_at,
                    })
            })
            .collect()
    }

    fn apply_recovered(&mut self, recovered: Vec<Recovered>, sessions: &SessionManager) -> bool {
        let mut changed = false;
        let mut archived_sessions = Vec::new();
        for Recovered {
            run: pending,
            schedule,
            archived,
        } in recovered
        {
            archived_sessions.extend(archived);
            let Some(entry) = self
                .entries
                .iter_mut()
                .find(|e| e.item.id == pending.schedule_id)
            else {
                continue;
            };
            let Some(run) = entry.history.iter_mut().find(|run| {
                run.scheduled_at == pending.scheduled_at && run.outcome == RunOutcome::Pending
            }) else {
                continue;
            };
            run.schedule = schedule;
            if run.reason.is_some() {
                run.outcome = RunOutcome::Refused;
                run.failure_reason = None;
            } else {
                run.outcome = RunOutcome::Failed;
                run.failure_reason = Some("Daemon restarted during run".to_owned());
            }
            changed = true;
            let previous_pause = entry.item.pause_reason.clone();
            if entry.item.pause_reason.as_deref() != Some("manual") {
                if entry.item.runs >= entry.item.config.max_runs() {
                    entry.paused_for = None;
                    entry.item.pause_reason = Some("run cap reached".into());
                } else if sessions.retained_limit(&pending.schedule_id) {
                    entry.paused_for = None;
                    entry.item.pause_reason = Some(RETAINED_LIMIT.into());
                }
            }
            self.notices.push(entry.notice(NOTIFY_TRIGGER_RUN_ENDED));
            if previous_pause != entry.item.pause_reason {
                self.notices.push(entry.notice(NOTIFY_TRIGGER_PAUSED));
            }
        }
        let running = HashSet::new();
        for session_id in archived_sessions {
            changed |= self.archive(&session_id, &running);
        }
        changed
    }
}
