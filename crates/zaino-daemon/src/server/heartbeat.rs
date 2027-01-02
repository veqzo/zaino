use crate::session::{Run, SessionManager};
use crate::usage::{UsageEvent, UsageManager};
mod clock;
mod delivery;
mod events;
use delivery::{Delivery, deliver};
use events::{Completion, Event, next_event};
mod handle;
mod notices;
mod pr_watch;
mod recovery;
mod registry;
mod requests;
mod result_wakes;
mod storage;
mod usage;
use clock::next_time;
pub(super) use clock::{Clock, SystemClock};
use futures_util::{StreamExt, stream::FuturesUnordered};
use registry::load_registry;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::{path::PathBuf, sync::Arc};
use storage::retry_after;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use usage::Exhaustion;
use zaino_protocol::{
    DenialReason, Heartbeat, HeartbeatCreate, HeartbeatRun, JsonRpcError as Error,
    JsonRpcNotification, Method, RunOutcome, ScheduleCreate, TimeTrigger,
};

const RETAINED_LIMIT: &str = "5 retained worktrees. Archive a worktree before resuming";
const MAX_PROMPT: usize = 32 * 1024;
#[cfg(test)]
const MAX_SCHEDULES: usize = 10;
const RUN_TIMEOUT_SECS: i64 = 2 * 60 * 60;

#[derive(Clone, Serialize, Deserialize)]
#[serde(untagged)]
enum Target {
    Session(HeartbeatCreate),
    Schedule(ScheduleCreate),
    Watch {
        #[serde(flatten)]
        config: zaino_protocol::PrWatchCreate,
        #[serde(skip)]
        prompt: String,
        #[serde(skip)]
        initial_title: Option<String>,
    },
}

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
    #[serde(skip)]
    extensions: storage::Extensions,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    budget_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    watch: Option<pr_watch::State>,
    #[serde(default)]
    reset_target: Option<String>,
    #[serde(default)]
    paused_for: Option<String>,
    item: Heartbeat<Target>,
    history: Vec<HeartbeatRun>,
}

impl Entry {
    fn owned_by(&self, session: &str) -> bool {
        self.budget_root.is_some()
            && matches!(&self.item.config, Target::Session(c) if c.session_id == session)
    }

    fn active(&self) -> bool {
        self.item.pause_reason.is_none() && self.item.runs < self.item.config.max_runs()
    }

    fn advance(&mut self, now: i64) -> Result<(), Error> {
        if let Some(state) = &mut self.watch
            && state.advance(&mut self.item, now)
        {
            return Ok(());
        }
        self.item.next_run = self.item.config.next(now)?;
        if self.item.next_run.is_none() && self.reset_target.is_none() {
            self.item
                .pause_reason
                .get_or_insert_with(|| "one-shot elapsed".into());
        }
        Ok(())
    }

    fn finish(
        &mut self,
        scheduled_at: i64,
        delivery: Delivery,
        cancelled_reason: Option<CancelReason>,
    ) {
        let Delivery {
            outcome,
            reason,
            failure_reason,
            schedule,
            cancelled,
        } = delivery;
        let Some(run) = self
            .history
            .iter_mut()
            .rev()
            .find(|r| r.scheduled_at == scheduled_at)
        else {
            return;
        };
        run.schedule = schedule;
        if run.reason.is_some() {
            run.outcome = RunOutcome::Refused;
            run.failure_reason = None;
        } else {
            run.outcome = outcome;
            run.reason = reason;
            run.failure_reason = failure_reason;
        }
        let effective_cancel =
            cancelled_reason.filter(|_| cancelled && run.outcome == RunOutcome::Failed);
        if let Some(cancel) = effective_cancel {
            run.cancelled_reason = Some(cancel.as_str().into());
            run.failure_reason = None;
        }
        let mut watch_pause = None;
        if let Some(state) = &mut self.watch {
            watch_pause = state.on_finish(&mut self.item, run.outcome);
        }
        let item = &mut self.item;
        if !matches!(run.outcome, RunOutcome::Submitted | RunOutcome::Refused)
            && effective_cancel.is_none()
        {
            item.runs -= 1;
        }
        if matches!(
            item.pause_reason.as_deref(),
            Some("manual" | "Session archived")
        ) {
            return;
        }
        let reason = match outcome {
            RunOutcome::Missing => "Session missing",
            RunOutcome::Archived => "Session archived",
            _ if watch_pause.is_some() => watch_pause.unwrap_or("PR closed"),
            _ if item.runs >= item.config.max_runs() => "run cap reached",
            _ => return,
        };
        self.paused_for = None;
        item.pause_reason = Some(reason.into());
    }
}

type Reply = Result<Value, Error>;
struct Request {
    operation: Operation,
    reply: oneshot::Sender<Reply>,
}
enum Operation {
    Archive(String),
    ResultMode(String, i64, std::sync::Weak<CancellationToken>),
    CreateSelf(HeartbeatCreate, Option<String>, String, Option<String>),
    DeleteSelf(String, String),
    Update(String, Target, Option<String>),
    Create(Target, Option<String>, Option<String>),
    StoreScheduleRequest(ScheduleCreate, String, String),
    Request(Method, Option<Value>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CancelReason {
    Deleted,
    Timeout,
}
impl CancelReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::Deleted => "deleted",
            Self::Timeout => "timeout",
        }
    }
}

struct ActiveRun {
    run: Run,
    cancel: CancellationToken,
    deadline: i64,
    reason: Option<CancelReason>,
}
#[derive(Clone)]
pub(crate) struct Handle(mpsc::Sender<Request>);

#[derive(Clone, Default, Serialize, Deserialize)]
struct Registry {
    #[serde(skip)]
    notices: Vec<JsonRpcNotification>,
    #[serde(skip)]
    limits: crate::programs::TriggerLimits,
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    budgets: HashMap<String, SelfBudget>,
    #[serde(default)]
    exhausted: HashMap<String, Exhaustion>,
    last_id: u64,
    entries: Vec<Entry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    schedule_requests: Vec<zaino_protocol::ScheduleRequest>,
}

#[derive(Clone, Serialize, Deserialize)]
struct SelfBudget {
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
    // Older registries kept ownership on the budget.
    #[serde(default, skip_serializing)]
    heartbeat_id: Option<String>,
    remaining: u32,
}

struct Engine<C> {
    result_wakes: result_wakes::ResultWakes,
    clock: C,
    path: PathBuf,
    registry: Registry,
    usage: Option<Arc<UsageManager>>,
    sessions: Option<Arc<SessionManager>>,
    notifications: Option<crate::notify::Notifier>,
}

impl<C: Clock> Engine<C> {
    async fn command(
        &mut self,
        operation: Operation,
        running: &mut HashMap<tokio::task::Id, ActiveRun>,
        recovering: &HashSet<String>,
        poll_cancels: &mut HashMap<String, CancellationToken>,
    ) -> Reply {
        let now = self.clock.now();
        let mut updated = self.registry.clone();
        let active_ids: HashSet<String> = running
            .values()
            .map(|a| &a.run.heartbeat)
            .chain(recovering)
            .cloned()
            .collect();
        let updating = matches!(operation, Operation::Update(..));
        let mut deleted: Option<String> = None;
        let ctx = requests::CommandContext {
            sessions: self.sessions.as_ref(),
            notifications: self.notifications.as_ref(),
            path: &self.path,
            previous: &self.registry,
            active_ids: &active_ids,
        };
        if let Some(res) = requests::handle_command(ctx, &mut updated, &operation, now).await {
            let (reply, changed) = res?;
            if changed {
                self.publish(updated);
            }
            return Ok(reply);
        }
        let reply = match operation {
            Operation::Archive(session) => {
                if !updated.archive(&session, &active_ids) {
                    return Ok(Value::Null);
                }
                Value::Null
            }
            Operation::ResultMode(id, start, cancel) => {
                let deadline = start.saturating_add(RUN_TIMEOUT_SECS);
                let eligible = self
                    .registry
                    .entries
                    .iter()
                    .find(|e| e.item.id == id && e.item.pause_reason.as_deref() != Some("manual"))
                    .filter(|_| (start..deadline).contains(&now));
                if eligible.is_some() {
                    self.result_wakes.register(id, deadline, cancel);
                }
                let mode = eligible.and_then(|e| e.item.config.mode());
                return Ok(serde_json::json!(mode));
            }
            Operation::CreateSelf(config, target, root, created_by) => {
                updated.create_self(config, root, target, created_by, now)?
            }
            Operation::DeleteSelf(session, id) => {
                if !updated
                    .entries
                    .iter()
                    .any(|e| e.item.id == id && e.owned_by(&session))
                {
                    return Err(Error::invalid_params("unknown self-Heartbeat"));
                }
                let item = updated.apply(
                    Method::HeartbeatDelete,
                    Some(serde_json::json!({"id":id})),
                    now,
                    &active_ids,
                )?;
                deleted = Some(id);
                item
            }
            Operation::Update(id, config, target) => {
                if active_ids.contains(&id) {
                    return Err(Error::invalid_params("trigger is running"));
                }
                updated.update(&id, config, target, now)?
            }
            Operation::Create(config, target, created_by) => {
                updated.create(config, target, created_by, now, &active_ids)?
            }
            Operation::StoreScheduleRequest(..) => unreachable!(),
            Operation::Request(method, params) => {
                let reply = updated.apply(method, params, now, &active_ids)?;
                if method == Method::ScheduleResume
                    && let Some(id) = reply["id"].as_str()
                    && self.sessions.as_ref().is_some_and(|s| s.retained_limit(id))
                {
                    return Err(Error::invalid_params(RETAINED_LIMIT));
                }
                if matches!(
                    method,
                    Method::HeartbeatHistory
                        | Method::HeartbeatList
                        | Method::ScheduleHistory
                        | Method::ScheduleList
                        | Method::PrWatchList
                        | Method::PrWatchHistory
                ) {
                    return Ok(reply);
                }
                if matches!(
                    method,
                    Method::HeartbeatDelete | Method::ScheduleDelete | Method::PrWatchDelete
                ) {
                    deleted = reply["id"].as_str().map(str::to_owned);
                }
                reply
            }
        };
        updated
            .save(self.path.clone())
            .await
            .map_err(|_| Error::internal_error("cannot save Heartbeats"))?;
        updated.command_notices(
            &self.registry,
            updating.then(|| reply["id"].as_str()).flatten(),
            &active_ids,
        );
        self.publish(updated);
        if let Some(id) = deleted {
            self.result_wakes.cancel(&id);
            if let Some(cancel) = poll_cancels.remove(&id) {
                cancel.cancel();
            }
            for active in running.values_mut() {
                if active.run.heartbeat == id {
                    active.reason.get_or_insert(CancelReason::Deleted);
                    active.cancel.cancel();
                }
            }
        }
        Ok(reply)
    }

    async fn reserve(
        &mut self,
        index: usize,
        scheduled_at: i64,
        busy: bool,
    ) -> anyhow::Result<bool> {
        let mut updated = self.registry.clone();
        let entry = &mut updated.entries[index];
        let budget = entry
            .budget_root
            .as_ref()
            .and_then(|root| updated.budgets.get_mut(root));
        let pause = if !busy
            && entry.budget_root.is_some()
            && budget.as_ref().is_none_or(|b| b.remaining == 0)
        {
            Some("self-Heartbeat budget exhausted")
        } else if entry.advance(self.clock.now().max(scheduled_at)).is_err() {
            Some("invalid Heartbeat time")
        } else {
            None
        };
        if let Some(reason) = pause {
            entry.paused_for = None;
            entry.item.pause_reason = Some(reason.into());
            updated.save(self.path.clone()).await?;
            updated
                .notices
                .push(updated.entries[index].notice(zaino_protocol::NOTIFY_TRIGGER_PAUSED));
            self.publish(updated);
            return Ok(false);
        }
        if !busy {
            entry.item.runs += 1;
            if let Some(budget) = budget {
                budget.remaining -= 1;
            }
        }
        entry.history.push(HeartbeatRun {
            scheduled_at,
            outcome: if busy {
                RunOutcome::SkippedBusy
            } else {
                RunOutcome::Pending
            },
            reason: None,
            schedule: None,
            cancelled_reason: None,
            failure_reason: None,
        });
        entry
            .history
            .drain(..entry.history.len().saturating_sub(100));
        // Reserve the tick and its cap slot before crossing the ACP boundary.
        updated.save(self.path.clone()).await?;
        let entry = &updated.entries[index];
        updated.notices.push(entry.notice(if busy {
            zaino_protocol::NOTIFY_TRIGGER_RUN_ENDED
        } else {
            zaino_protocol::NOTIFY_TRIGGER_RUN_STARTED
        }));
        if entry.item.pause_reason.is_some() {
            updated
                .notices
                .push(entry.notice(zaino_protocol::NOTIFY_TRIGGER_PAUSED));
        }
        self.publish(updated);
        Ok(!busy)
    }

    fn record_denial(&mut self, run: &Run, reason: DenialReason) -> bool {
        if let Some(item) = self
            .registry
            .entries
            .iter_mut()
            .find(|e| e.item.id == run.heartbeat)
            && let Some(attempt) = item
                .history
                .iter_mut()
                .rev()
                .find(|r| r.scheduled_at == run.scheduled_at)
            && attempt.reason.is_none()
        {
            attempt.reason = Some(reason);
            if !item.item.config.schedule() || attempt.schedule.is_some() {
                attempt.outcome = RunOutcome::Refused;
            }
            return true;
        }
        false
    }

    fn complete(
        &mut self,
        running: &mut HashMap<tokio::task::Id, ActiveRun>,
        result: Completion,
    ) -> bool {
        let (id, delivery) = result.unwrap_or_else(|error| {
            tracing::warn!("Heartbeat delivery task failed");
            (error.id(), Delivery::plain(RunOutcome::Failed))
        });
        if let Some(active) = running.remove(&id)
            && let Some(entry) = self
                .registry
                .entries
                .iter_mut()
                .find(|e| e.item.id == active.run.heartbeat)
        {
            let pause = entry.item.pause_reason.clone();
            let reserved = entry.item.runs;
            entry.finish(active.run.scheduled_at, delivery, active.reason);
            if entry.item.runs < reserved
                && let Some(root) = &entry.budget_root
                && let Some(budget) = self.registry.budgets.get_mut(root)
            {
                budget.remaining += 1;
            }
            if entry.item.config.schedule()
                && entry.item.pause_reason.as_deref() != Some("manual")
                && self
                    .sessions
                    .as_ref()
                    .is_some_and(|s| s.retained_limit(&active.run.heartbeat))
            {
                entry.paused_for = None;
                entry.item.pause_reason = Some(RETAINED_LIMIT.into());
            }
            self.registry
                .notices
                .push(entry.notice(zaino_protocol::NOTIFY_TRIGGER_RUN_ENDED));
            if pause != entry.item.pause_reason {
                self.registry
                    .notices
                    .push(entry.notice(zaino_protocol::NOTIFY_TRIGGER_PAUSED));
            }
            return true;
        }
        false
    }

    async fn wait(&mut self, retry: Option<tokio::time::Instant>, next: Option<i64>) {
        if let Some(deadline) = retry {
            tokio::time::sleep_until(deadline).await;
        } else {
            self.clock.wait(next).await;
        }
    }

    async fn flush_results(&mut self, dirty: &mut bool) -> Option<tokio::time::Instant> {
        if !*dirty {
            return None;
        }
        match self.registry.save(self.path.clone()).await {
            Ok(()) => {
                self.flush_notices();
                *dirty = false;
                None
            }
            Err(error) => Some(retry_after(&error)),
        }
    }

    async fn dispatch<F: Future<Output = Delivery> + Send + 'static>(
        &mut self,
        index: usize,
        at: i64,
        running: &mut HashMap<tokio::task::Id, ActiveRun>,
        tasks: &mut JoinSet<Delivery>,
        wake: &impl Fn(Target, Run, CancellationToken) -> F,
    ) -> anyhow::Result<()> {
        let item = &self.registry.entries[index].item;
        let busy = running.values().any(|r| r.run.heartbeat == item.id);
        if !busy
            && item.config.schedule()
            && self
                .sessions
                .as_ref()
                .is_some_and(|s| s.retained_limit(&item.id))
        {
            let mut updated = self.registry.clone();
            updated.entries[index].item.pause_reason = Some(RETAINED_LIMIT.into());
            updated.save(self.path.clone()).await?;
            updated
                .notices
                .push(updated.entries[index].notice(zaino_protocol::NOTIFY_TRIGGER_PAUSED));
            self.publish(updated);
            return Ok(());
        }
        if self.reserve(index, at, busy).await? {
            let item = &self.registry.entries[index].item;
            let started_at = self.clock.now();
            let run = Run {
                started_at: Some(started_at),
                root: None,
                mode: item.config.mode().map(str::to_owned),
                heartbeat: item.id.clone(),
                scheduled_at: at,
            };
            let mut config = item.config.clone();
            if let Target::Watch { prompt, .. } = &mut config
                && let Some(state) = &self.registry.entries[index].watch
            {
                prompt.clone_from(&state.pending);
            }
            let cancel = CancellationToken::new();
            let deadline = started_at.saturating_add(RUN_TIMEOUT_SECS);
            let task = tasks.spawn(wake(config, run.clone(), cancel.clone()));
            running.insert(
                task.id(),
                ActiveRun {
                    run,
                    cancel,
                    deadline,
                    reason: None,
                },
            );
        }
        Ok(())
    }

    fn update_usage_demand(&self, demand: &mut Option<crate::usage::UsageDemand>) {
        let waiting = self.registry.entries.iter().any(|entry| {
            entry.paused_for.is_some() || (entry.active() && entry.reset_target.is_some())
        });
        if waiting != demand.is_some() {
            *demand = self
                .usage
                .as_ref()
                .filter(|_| waiting)
                .map(|usage| usage.demand());
        }
    }

    fn next_runnable(
        &self,
        recovering: &std::collections::HashSet<String>,
        running: &HashMap<tokio::task::Id, ActiveRun>,
    ) -> Option<(i64, usize)> {
        self.registry
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                e.active()
                    && !recovering.contains(&e.item.id)
                    && e.watch.as_ref().is_none_or(|w| {
                        !w.polling && !running.values().any(|r| r.run.heartbeat == e.item.id)
                    })
            })
            .filter_map(|(i, e)| Some((e.item.next_run?, i)))
            .min()
    }

    fn expire_running(running: &mut HashMap<tokio::task::Id, ActiveRun>, now: i64) {
        for active in running.values_mut() {
            if active.deadline <= now && active.reason.is_none() {
                active.reason = Some(CancelReason::Timeout);
                active.cancel.cancel();
            }
        }
    }

    fn next_wake_at(
        next: Option<(i64, usize)>,
        running: &HashMap<tokio::task::Id, ActiveRun>,
        result_deadlines: impl Iterator<Item = i64>,
    ) -> Option<i64> {
        let earliest_deadline = running
            .values()
            .filter(|a| a.reason.is_none())
            .map(|a| a.deadline)
            .chain(result_deadlines)
            .min();
        match (next.map(|(at, _)| at), earliest_deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    async fn run<F: Future<Output = Delivery> + Send + 'static>(
        mut self,
        mut rx: mpsc::Receiver<Request>,
        mut denials: mpsc::UnboundedReceiver<(Run, DenialReason)>,
        mut usage_events: mpsc::UnboundedReceiver<UsageEvent>,
        shutdown: CancellationToken,
        wake: impl Fn(Target, Run, CancellationToken) -> F,
    ) {
        let mut tasks = JoinSet::new();
        let mut polls = FuturesUnordered::new();
        let mut poll_cancels = HashMap::<String, CancellationToken>::new();
        let mut running = HashMap::<tokio::task::Id, ActiveRun>::new();
        let mut dirty = false;
        let (mut recovery, mut recovering) = self.start_recovery();
        let mut retry = None;
        let mut demand = None;
        while !shutdown.is_cancelled() {
            let now = self.clock.now();
            self.result_wakes.expire(now);
            Self::expire_running(&mut running, now);
            if retry.is_none() {
                retry = self.flush_results(&mut dirty).await;
            }
            self.update_usage_demand(&mut demand);
            let next = self.next_runnable(&recovering, &running);
            if retry.is_none()
                && let Some((at, index)) = next
                && at <= self.clock.now()
            {
                let entry = &mut self.registry.entries[index];
                if let (Target::Watch { config, .. }, Some(state)) =
                    (&entry.item.config, &mut entry.watch)
                    && !state.ready
                {
                    state.polling = true;
                    let cancel = shutdown.child_token();
                    poll_cancels.insert(entry.item.id.clone(), cancel.clone());
                    polls.push(pr_watch::poll(
                        entry.item.id.clone(),
                        config.clone(),
                        cancel,
                    ));
                    continue;
                }
                if let Err(error) = self
                    .dispatch(index, at, &mut running, &mut tasks, &wake)
                    .await
                {
                    retry = Some(retry_after(&error));
                }
                continue;
            }
            let wake_at = Self::next_wake_at(next, &running, self.result_wakes.deadlines());
            let event = tokio::select! {
                Some(recovered) = recovery.next() => Event::Recovered(recovered),
                event = next_event(
                    &shutdown,
                    &mut denials,
                    &mut usage_events,
                    &mut tasks,
                    &mut polls,
                    self.wait(retry, wake_at),
                    &mut rx,
                ) => event,
            };
            match event {
                Event::Stop => break,
                Event::Usage(event) => {
                    dirty |= self.registry.observe_changes(event, self.clock.now());
                }
                Event::Denied(run, reason) => dirty |= self.record_denial(&run, reason),
                Event::Delivered(result) => dirty |= self.complete(&mut running, result),
                Event::Polled(result) => {
                    poll_cancels.remove(&result.0);
                    dirty |= self.registry.polled(result, self.clock.now());
                }
                Event::Timer => retry = None,
                Event::Recovered(recovered) => {
                    recovering.clear();
                    dirty |= self.finish_recovery(recovered);
                }
                Event::Command(request) => {
                    let result = self
                        .command(
                            request.operation,
                            &mut running,
                            &recovering,
                            &mut poll_cancels,
                        )
                        .await;
                    drop(request.reply.send(result));
                }
            }
        }
        while polls.next().await.is_some() {}
        tasks.shutdown().await;
        self.persist_on_shutdown(usage_events, dirty).await;
    }
}

pub(super) async fn start(
    clock: impl Clock,
    limits: crate::programs::TriggerLimits,
    path: PathBuf,
    usage: Arc<UsageManager>,
    sessions: Arc<SessionManager>,
    notifications: crate::notify::Notifier,
    shutdown: CancellationToken,
) -> anyhow::Result<(Handle, tokio::task::JoinHandle<()>)> {
    let mut registry = match load_registry(&path, clock.now()).await {
        Ok(registry) => registry,
        Err(error) => {
            tracing::error!(%error, "Triggers disabled. Check heartbeats.json and restart the Daemon");
            let (tx, _) = mpsc::channel(1);
            return Ok((Handle(tx), tokio::spawn(async {})));
        }
    };
    registry.limits = limits;
    let (sender, denials) = mpsc::unbounded_channel();
    anyhow::ensure!(
        sessions.denials.set(sender).is_ok(),
        "Heartbeat engine already started"
    );
    let (tx, usage_events) = mpsc::unbounded_channel();
    anyhow::ensure!(
        usage.events.set(tx).is_ok(),
        "Usage listener already started"
    );
    let engine = Engine {
        result_wakes: result_wakes::ResultWakes::default(),
        sessions: Some(sessions.clone()),
        usage: Some(usage),
        notifications: Some(notifications),
        clock,
        path,
        registry,
    };
    let (tx, rx) = mpsc::channel(32);
    anyhow::ensure!(
        sessions.triggers.set(Handle(tx.clone())).is_ok(),
        "trigger listener already started"
    );
    let task = tokio::spawn(engine.run(
        rx,
        denials,
        usage_events,
        shutdown,
        move |config, run, cancel| deliver(sessions.clone(), config, run, cancel),
    ));
    Ok((Handle(tx), task))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;
    use tokio::sync::watch;
    use tokio::time::timeout;

    fn engine(
        path: PathBuf,
        triggers: Vec<TimeTrigger>,
    ) -> (watch::Sender<i64>, Engine<watch::Receiver<i64>>) {
        let (clock, rx) = watch::channel(0);
        let mut registry = Registry::default();
        for trigger in triggers {
            assert!(
                registry
                    .create(
                        Target::Session(HeartbeatCreate {
                            timezone: None,
                            mode: None,
                            session_id: "s".into(),
                            prompt: "wake".into(),
                            trigger,
                            max_runs: 3
                        }),
                        None,
                        None,
                        0,
                        &HashSet::new(),
                    )
                    .is_ok()
            );
        }
        (
            clock,
            Engine {
                result_wakes: result_wakes::ResultWakes::default(),
                clock: rx,
                sessions: None,
                usage: None,
                notifications: None,
                path,
                registry,
            },
        )
    }

    #[tokio::test]
    async fn tree_budget_refunds_and_exhaustion_are_local() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let cron = TimeTrigger::Cron("* * * * *".into());
        let (_, mut engine) = engine(tmp.path().join("registry"), vec![cron.clone()]);
        for session in ["root", "child"] {
            let config = HeartbeatCreate {
                timezone: None,
                mode: None,
                session_id: session.into(),
                prompt: "wake".into(),
                trigger: cron.clone(),
                max_runs: 1,
            };
            assert!(
                engine
                    .registry
                    .create_self(config, "root".into(), None, None, 0)
                    .is_ok()
            );
        }
        let mut running = HashMap::new();
        for (at, outcome) in [
            (60, RunOutcome::Failed),
            (120, RunOutcome::SkippedBusy),
            (180, RunOutcome::Submitted),
        ] {
            assert!(engine.reserve(2, at, false).await?);
            let id = tokio::spawn(async {}).id();
            running.insert(
                id,
                ActiveRun {
                    run: Run {
                        started_at: None,
                        root: None,
                        mode: None,
                        heartbeat: engine.registry.entries[2].item.id.clone(),
                        scheduled_at: at,
                    },
                    cancel: CancellationToken::new(),
                    deadline: at + RUN_TIMEOUT_SECS,
                    reason: None,
                },
            );
            assert!(engine.complete(&mut running, Ok((id, Delivery::plain(outcome)))));
            assert_eq!(
                engine.registry.budgets["root"].remaining,
                u32::from(!matches!(outcome, RunOutcome::Submitted))
            );
        }
        engine.registry.save(engine.path.clone()).await?;
        engine.registry = load_registry(&engine.path, 0).await?;
        assert!(!engine.reserve(1, 240, false).await?);
        assert!(engine.registry.entries[1].item.pause_reason.is_some());
        assert!(engine.reserve(0, 240, false).await?);
        Ok(())
    }

    #[tokio::test]
    async fn trigger_limits() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (_, mut engine) = engine(
            dir.path().join("registry"),
            vec![TimeTrigger::Cron("* * * * *".into())],
        );
        let registry = &mut engine.registry;
        let config = registry.entries[0].item.config.clone();
        let Target::Session(mut c) = config.clone() else {
            anyhow::bail!("expected Session")
        };
        c.max_runs = 1001;
        assert!(Target::Session(c.clone()).validate().is_err());
        c.max_runs = 1000;
        c.prompt = "é".repeat(16384);
        assert!(Target::Session(c.clone()).validate().is_ok());
        c.prompt.push('x');
        assert!(Target::Session(c).validate().is_err());
        for _ in 1..50 {
            assert!(
                registry
                    .create(config.clone(), None, None, 0, &HashSet::new())
                    .is_ok()
            );
        }
        assert!(
            registry
                .create(config, None, None, 0, &HashSet::new())
                .is_err()
        );
        engine.reserve(0, 60, true).await?;
        let history = &mut engine.registry.entries[0].history;
        history.resize(100, history[0].clone());
        engine.reserve(0, 120, true).await?;
        assert_eq!(engine.registry.entries[0].history.len(), 100);
        assert_eq!(engine.registry.entries[0].history[99].scheduled_at, 120);
        Ok(())
    }

    #[tokio::test]
    async fn rollback_after_due_check_cannot_repeat_a_tick() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let (clock, mut engine) = engine(
            tmp.path().join("registry"),
            vec![TimeTrigger::At(60), TimeTrigger::Cron("* * * * *".into())],
        );
        for index in 0..2 {
            clock.send(60)?;
            let due = engine.clock.now();
            clock.send(59)?;
            engine.reserve(index, due, false).await?;
        }
        assert_eq!(engine.registry.entries[0].item.next_run, None);
        assert_eq!(engine.registry.entries[1].item.next_run, Some(120));
        Ok(())
    }

    #[tokio::test]
    async fn failed_reservation_leaves_rpc_live_and_retries_before_delivery() -> anyhow::Result<()>
    {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("registry");
        std::fs::create_dir(&path)?;
        let (clock, engine) = engine(path.clone(), vec![TimeTrigger::At(1)]);
        let (tx, rx) = mpsc::channel(2);
        let handle = Handle(tx);
        let (_deny, denials) = mpsc::unbounded_channel();
        let (sent, mut wakes) = mpsc::unbounded_channel();
        let shutdown = CancellationToken::new();
        clock.send(1)?;
        let task = tokio::spawn(engine.run(
            rx,
            denials,
            mpsc::unbounded_channel().1,
            shutdown.clone(),
            move |_, run, _| {
                drop(sent.send(run));
                async { Delivery::plain(RunOutcome::Submitted) }
            },
        ));
        let list = timeout(
            Duration::from_secs(5),
            handle.request(Method::HeartbeatList, None),
        )
        .await?;
        assert!(matches!(list,Ok(items) if items[0]["next_run"]==1 && items[0]["runs"]==0));
        assert!(wakes.is_empty());
        std::fs::remove_dir(&path)?;
        assert!(
            timeout(Duration::from_secs(5), wakes.recv())
                .await?
                .is_some()
        );
        assert!(path.is_file());
        shutdown.cancel();
        task.await?;
        Ok(())
    }

    #[tokio::test]
    async fn blocked_delivery_allows_other_ticks_and_is_reaped_on_shutdown() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let (clock, engine) = engine(
            tmp.path().join("registry"),
            vec![TimeTrigger::Cron("* * * * *".into()), TimeTrigger::At(120)],
        );
        let (tx, rx) = mpsc::channel(2);
        let handle = Handle(tx);
        let (_deny, denials) = mpsc::unbounded_channel();
        let (sent, mut wakes) = mpsc::unbounded_channel();
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(engine.run(
            rx,
            denials,
            mpsc::unbounded_channel().1,
            shutdown.clone(),
            move |_, run, _| {
                let sent = sent.clone();
                async move {
                    let (guard, dropped) = oneshot::channel::<()>();
                    drop(sent.send((run.heartbeat, dropped)));
                    std::future::pending::<()>().await;
                    drop(guard);
                    Delivery::plain(RunOutcome::Submitted)
                }
            },
        ));
        let limit = Duration::from_secs(5);
        clock.send(60)?;
        let Some((first, mut cancelled)) = timeout(limit, wakes.recv()).await? else {
            anyhow::bail!("no first wake")
        };
        assert_eq!(first, "1");
        clock.send(120)?;
        assert!(matches!(timeout(limit,wakes.recv()).await?,Some((id,_)) if id=="2"));
        let history = timeout(
            limit,
            handle.request(Method::HeartbeatHistory, Some(json!({"id":"1"}))),
        )
        .await?;
        assert!(matches!(history,Ok(runs) if runs[1]["outcome"]=="skipped_busy"));
        shutdown.cancel();
        timeout(limit, task).await??;
        assert!(matches!(
            cancelled.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
        Ok(())
    }

    #[tokio::test]
    async fn recorded_denial_clears_pr_watch_digest() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let (_, mut engine) = engine(tmp.path().join("registry"), Vec::new());
        assert!(
            engine
                .registry
                .create(
                    Target::Watch {
                        config: zaino_protocol::PrWatchCreate {
                            mode: None,
                            session_id: "s".into(),
                            repo: "owner/repo".into(),
                            number: 42,
                            max_runs: 2,
                        },
                        prompt: String::new(),
                        initial_title: None,
                    },
                    None,
                    None,
                    0,
                    &HashSet::new(),
                )
                .is_ok()
        );
        let state = engine.registry.entries[0]
            .watch
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("missing watch state"))?;
        state.pending = "digest".into();
        state.ready = true;
        assert!(engine.reserve(0, 0, false).await?);
        let run = Run {
            started_at: None,
            root: None,
            mode: None,
            heartbeat: engine.registry.entries[0].item.id.clone(),
            scheduled_at: 0,
        };
        assert!(engine.record_denial(&run, DenialReason::InteractivePermissionRequired));
        engine.registry.entries[0].finish(0, Delivery::plain(RunOutcome::Failed), None);
        let entry = &engine.registry.entries[0];
        assert!(matches!(entry.history[0].outcome, RunOutcome::Refused));
        assert_eq!(entry.item.runs, 1);
        assert!(
            entry
                .watch
                .as_ref()
                .is_some_and(|watch| watch.pending.is_empty())
        );
        Ok(())
    }

    #[tokio::test]
    async fn delete_cancels_active_run_and_pause_keeps_it_running() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let (clock, engine) = engine(
            tmp.path().join("registry"),
            vec![
                TimeTrigger::Cron("* * * * *".into()),
                TimeTrigger::Cron("* * * * *".into()),
            ],
        );
        let (tx, rx) = mpsc::channel(4);
        let handle = Handle(tx);
        let (_deny, denials) = mpsc::unbounded_channel();
        let (sent, mut wakes) = mpsc::unbounded_channel();
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(engine.run(
            rx,
            denials,
            mpsc::unbounded_channel().1,
            shutdown.clone(),
            move |_, run, cancel| {
                let sent = sent.clone();
                async move {
                    drop(sent.send((run.heartbeat, cancel.clone())));
                    cancel.cancelled().await;
                    Delivery::cancelled()
                }
            },
        ));
        let limit = Duration::from_secs(5);
        clock.send(60)?;
        let mut tokens = HashMap::new();
        for _ in 0..2 {
            let (id, cancel) = timeout(limit, wakes.recv())
                .await?
                .ok_or_else(|| anyhow::anyhow!("missing wake"))?;
            tokens.insert(id, cancel);
        }
        // Pause only stops future runs.
        assert!(
            timeout(
                limit,
                handle.request(Method::HeartbeatPause, Some(json!({"id":"1"}))),
            )
            .await?
            .is_ok()
        );
        assert!(!tokens["1"].is_cancelled());
        // Delete cancels the active run.
        assert!(
            timeout(
                limit,
                handle.request(Method::HeartbeatDelete, Some(json!({"id":"2"}))),
            )
            .await?
            .is_ok()
        );
        timeout(limit, tokens["2"].cancelled()).await?;
        assert!(!tokens["1"].is_cancelled());
        shutdown.cancel();
        timeout(limit, task).await??;
        Ok(())
    }

    #[tokio::test]
    async fn active_run_timeout_cancels_and_records_without_refund() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let (clock, engine) = engine(tmp.path().join("registry"), vec![TimeTrigger::At(60)]);
        let (tx, rx) = mpsc::channel(4);
        let handle = Handle(tx);
        let (_deny, denials) = mpsc::unbounded_channel();
        let (sent, mut wakes) = mpsc::unbounded_channel();
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(engine.run(
            rx,
            denials,
            mpsc::unbounded_channel().1,
            shutdown.clone(),
            move |_, _, cancel| {
                let sent = sent.clone();
                async move {
                    assert!(sent.send(()).is_ok());
                    cancel.cancelled().await;
                    Delivery::cancelled()
                }
            },
        ));
        let limit = Duration::from_secs(5);
        clock.send(60)?;
        timeout(limit, wakes.recv())
            .await?
            .ok_or_else(|| anyhow::anyhow!("missing wake"))?;
        // Advancing before the 2-hour limit keeps the run alive.
        clock.send(60 + RUN_TIMEOUT_SECS - 1)?;
        let running_history = timeout(
            limit,
            handle.request(Method::HeartbeatHistory, Some(json!({"id":"1"}))),
        )
        .await?
        .map_err(|e| anyhow::anyhow!(e.message))?;
        assert_eq!(running_history[0]["outcome"], "pending");
        // Reaching the 2-hour limit cancels and records without refunding `runs`.
        clock.send(60 + RUN_TIMEOUT_SECS)?;
        let mut history = running_history;
        timeout(limit, async {
            while history[0]["outcome"] == "pending" {
                tokio::task::yield_now().await;
                history = handle
                    .request(Method::HeartbeatHistory, Some(json!({"id":"1"})))
                    .await
                    .map_err(|e| anyhow::anyhow!(e.message))?;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        assert_eq!(history[0]["outcome"], "failed");
        assert_eq!(history[0]["cancelled_reason"], "timeout");
        let list = timeout(limit, handle.request(Method::HeartbeatList, None))
            .await?
            .map_err(|e| anyhow::anyhow!(e.message))?;
        assert_eq!(list[0]["runs"], 1);
        shutdown.cancel();
        timeout(limit, task).await??;
        Ok(())
    }

    #[tokio::test]
    async fn paused_schedule_with_active_run_counts_toward_cap() -> anyhow::Result<()> {
        let mut registry = Registry::default();
        let schedule = || {
            Target::Schedule(ScheduleCreate {
                timezone: None,
                mode: None,
                workspace_id: "ws-1".into(),
                role: "Default".into(),
                prompt: "audit".into(),
                trigger: TimeTrigger::Cron("* * * * *".into()),
                auto_archive: true,
                max_runs: None,
            })
        };
        let empty = HashSet::new();
        for _ in 0..MAX_SCHEDULES {
            assert!(registry.create(schedule(), None, None, 0, &empty).is_ok());
        }
        assert!(
            registry
                .apply(Method::SchedulePause, Some(json!({"id":"1"})), 0, &empty)
                .is_ok()
        );
        let running = HashSet::from([String::from("1")]);
        // Schedule 1 is manually paused, but still has an active run, so cap is still full.
        assert!(
            registry
                .create(schedule(), None, None, 0, &running)
                .is_err()
        );
        // Resuming the already-running Schedule does not need a second cap slot.
        assert!(
            registry
                .apply(Method::ScheduleResume, Some(json!({"id":"1"})), 0, &running)
                .is_ok()
        );
        // Once the active run ends and it is paused again, a slot opens.
        assert!(
            registry
                .apply(Method::SchedulePause, Some(json!({"id":"1"})), 0, &empty)
                .is_ok()
        );
        assert!(registry.create(schedule(), None, None, 0, &empty).is_ok());
        Ok(())
    }

    #[tokio::test]
    async fn legacy_registry_without_optional_fields_loads() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("heartbeats.json");
        let legacy = json!({
            "last_id": 1,
            "entries": [{
                "item": {
                    "id": "1",
                    "config": {
                        "session_id": "sess-1",
                        "prompt": "ping",
                        "trigger": { "at": 120 },
                        "max_runs": 1
                    },
                    "next_run": 120,
                    "runs": 0,
                    "pause_reason": null
                },
                "history": [{
                    "scheduled_at": 60,
                    "outcome": "failed"
                }, {"scheduled_at": 70, "outcome":"refused", "reason":"unsafe_harness"},
                {"scheduled_at": 80, "outcome":"refused", "reason":"asking_mode_unavailable"}]
            }]
        });
        std::fs::write(&path, serde_json::to_vec(&legacy)?)?;
        let loaded = load_registry(&path, 0).await?;
        assert_eq!(loaded.entries.len(), 1);
        assert_eq!(loaded.entries[0].item.created_by, None);
        assert_eq!(loaded.entries[0].history[0].cancelled_reason, None);
        for attempt in &loaded.entries[0].history[1..3] {
            assert_eq!(attempt.reason, Some(DenialReason::ModeUnavailable));
        }
        Ok(())
    }

    #[tokio::test]
    async fn finished_submitted_delivery_keeps_result_without_cancel_reason() -> anyhow::Result<()>
    {
        let tmp = tempfile::tempdir()?;
        let (_, mut engine) = engine(tmp.path().join("registry"), vec![TimeTrigger::At(60)]);
        assert!(engine.reserve(0, 60, false).await?);
        let id = tokio::spawn(async {}).id();
        let mut running = HashMap::new();
        running.insert(
            id,
            ActiveRun {
                run: Run {
                    started_at: None,
                    root: None,
                    mode: None,
                    heartbeat: engine.registry.entries[0].item.id.clone(),
                    scheduled_at: 60,
                },
                cancel: CancellationToken::new(),
                deadline: 60 + RUN_TIMEOUT_SECS,
                // Deadline fired after the delivery task had already produced `Submitted`.
                reason: Some(CancelReason::Timeout),
            },
        );
        assert!(engine.complete(
            &mut running,
            Ok((id, Delivery::plain(RunOutcome::Submitted))),
        ));
        let run = &engine.registry.entries[0].history[0];
        assert!(matches!(run.outcome, RunOutcome::Submitted));
        assert_eq!(run.cancelled_reason, None);
        Ok(())
    }

    #[tokio::test]
    async fn unknown_fields_in_registry_survive_rewrite() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("heartbeats.json");
        let input = json!({
            "future_root": { "enabled": true },
            "last_id": 1,
            "entries": [{
                "future_entry": "keep-me",
                "item": {
                    "id": "1",
                    "config": {
                        "session_id": "sess-1",
                        "prompt": "ping",
                        "trigger": { "at": 120 },
                        "max_runs": 1
                    },
                    "next_run": 120,
                    "runs": 0,
                    "pause_reason": null
                },
                "history": []
            }]
        });
        std::fs::write(&path, serde_json::to_vec(&input)?)?;
        let loaded = load_registry(&path, 0).await?;
        loaded.save(path.clone()).await?;
        let rewritten: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
        assert_eq!(rewritten["future_root"], json!({ "enabled": true }));
        assert_eq!(rewritten["entries"][0]["future_entry"], "keep-me");
        Ok(())
    }

    #[tokio::test]
    async fn startup_recovery_does_not_block_a_session_archive() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let paths = crate::DaemonPaths::resolve(&crate::PathOverrides {
            home_dir: Some(tmp.path().to_owned()),
            config_dir: Some(tmp.path().join("config")),
            ..Default::default()
        })?;
        std::fs::create_dir_all(paths.data_dir())?;
        std::fs::write(
            paths.data_dir().join("workspaces.json"),
            serde_json::to_vec(&json!({
                "by_id": {"ws": {"id": "ws", "name": "schedule-1-60", "path": tmp.path(), "created_at_ms": 0}},
                "by_path": {},
                "next_seq": 1,
                "managed_worktrees": {"ws": tmp.path()},
                "common_dirs": {}
            }))?,
        )?;
        let registry = paths.data_dir().join("heartbeats.json");
        std::fs::write(
            &registry,
            serde_json::to_vec(&json!({
                "last_id": 1,
                "entries": [{
                    "item": {
                        "id": "1",
                        "config": {"workspace_id": "source", "role": "lead", "prompt": "audit",
                            "trigger": {"cron": "* * * * *"}},
                        "next_run": 2_000_000_000,
                        "runs": 1,
                        "pause_reason": null
                    },
                    "history": [{"scheduled_at": 60, "outcome": "pending"}]
                }]
            }))?,
        )?;
        let notifications = crate::notify::Notifier::default();
        let workspaces = Arc::new(crate::workspace::WorkspaceManager::load_or_new(
            paths.data_dir(),
        )?);
        let usage = Arc::new(UsageManager::new(paths.clone(), notifications.clone()));
        let sessions = Arc::new(SessionManager::new(
            ([127, 0, 0, 1], 0).into(),
            paths,
            None,
            notifications.clone(),
            Arc::new(crate::session::adapter::HarnessRegistry::with_builtins()),
            workspaces.clone(),
            usage.clone(),
        )?);
        sessions.load_persisted().await?;
        // An archive holds a Session lock that recovery also needs, then calls the engine.
        let held = workspaces.lifecycle.write().await;
        let shutdown = CancellationToken::new();
        let (_clock, rx) = watch::channel(100);
        let (handle, task) = start(
            rx,
            crate::programs::TriggerLimits::default(),
            registry,
            usage,
            sessions,
            notifications,
            shutdown.clone(),
        )
        .await?;
        timeout(Duration::from_secs(5), handle.archive("other")).await??;
        drop(held);
        shutdown.cancel();
        task.await?;
        Ok(())
    }
}
