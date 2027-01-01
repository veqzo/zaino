use crate::session::Run;
use crate::usage::{UsageEvent, UsageManager};
use crate::{
    generate::atomic_write::write_bytes_atomic_nofollow,
    session::{SessionError, SessionManager},
};
mod clock;
mod handle;
mod registry;
use clock::next_time;
pub(super) use clock::{Clock, SystemClock};
use registry::load_registry;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use zaino_protocol::{
    DenialReason, Heartbeat, HeartbeatCreate, HeartbeatId, HeartbeatRun, JsonRpcError as Error,
    Method, RunOutcome, ScheduleCreate, ScheduleResult, TimeTrigger,
};

const RETAINED_LIMIT: &str = "5 retained worktrees. Archive a worktree before resuming";
const MAX_SCHEDULES: usize = 10;

#[derive(Clone, Serialize, Deserialize)]
#[serde(untagged)]
enum Target {
    Session(HeartbeatCreate),
    Schedule(ScheduleCreate),
}
impl Target {
    fn schedule(&self) -> bool {
        matches!(self, Self::Schedule(_))
    }
    fn max_runs(&self) -> u32 {
        match self {
            Self::Session(c) => c.max_runs,
            Self::Schedule(_) => u32::MAX,
        }
    }
    fn trigger(&self) -> &TimeTrigger {
        match self {
            Self::Session(c) => &c.trigger,
            Self::Schedule(c) => &c.trigger,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    budget_root: Option<String>,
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
        self.item.next_run = next_time(self.item.config.trigger(), now)?;
        if self.item.next_run.is_none() && self.reset_target.is_none() {
            self.item
                .pause_reason
                .get_or_insert_with(|| "one-shot elapsed".into());
        }
        Ok(())
    }

    fn finish(&mut self, scheduled_at: i64, (outcome, reason, schedule): Delivery) {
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
        } else {
            run.outcome = outcome;
            run.reason = reason;
        }
        let item = &mut self.item;
        if !matches!(run.outcome, RunOutcome::Submitted | RunOutcome::Refused) {
            item.runs -= 1;
        }
        let reason = match outcome {
            RunOutcome::Missing => "Session missing",
            RunOutcome::Archived => "Session archived",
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
    CreateSelf(HeartbeatCreate, Option<String>, String),
    DeleteSelf(String, String),
    Create(Target, Option<String>),
    Request(Method, Option<Value>),
}
#[derive(Clone)]
pub(super) struct Handle(mpsc::Sender<Request>);

#[derive(Clone, Default, Serialize, Deserialize)]
struct Registry {
    #[serde(default)]
    budgets: HashMap<String, SelfBudget>,
    #[serde(default)]
    exhausted: HashMap<String, Exhaustion>,
    last_id: u64,
    entries: Vec<Entry>,
}

#[derive(Clone, Serialize, Deserialize)]
struct SelfBudget {
    // Older registries kept ownership on the budget.
    #[serde(default, skip_serializing)]
    heartbeat_id: Option<String>,
    remaining: u32,
}

const USAGE_PAUSE: &str = "Usage limit";

#[derive(Clone, Default, Serialize, Deserialize, PartialEq)]
struct Exhaustion {
    windows: HashMap<String, Option<u64>>,
    anonymous: Option<u64>,
}

impl Exhaustion {
    fn waiting(&self) -> bool {
        !self.windows.is_empty() || self.anonymous.is_some()
    }

    fn observe(&mut self, windows: &[zaino_protocol::UsageWindowDto], now: u64) {
        let mut available = !windows.is_empty();
        for window in windows {
            let reset = window.resets_at_epoch_seconds;
            let Some(used) = window
                .used_percent
                .filter(|_| reset.is_none_or(|at| at > now))
            else {
                available = false;
                continue;
            };
            if used >= 100.0 {
                available = false;
                self.windows.insert(window.id.clone(), reset);
            } else if self
                .windows
                .get(&window.id)
                .is_some_and(|at| at.is_none_or(|t| t <= now))
            {
                self.windows.remove(&window.id);
            }
        }
        if available && self.anonymous.is_some_and(|at| at <= now) {
            self.anonymous = None;
        }
    }
}

impl Registry {
    fn observe(&mut self, event: UsageEvent, now: i64) -> bool {
        match event {
            UsageEvent::Limited {
                harness,
                window,
                reset,
                run,
            } => {
                let name = harness.as_str();
                let state = self.exhausted.entry(name.into()).or_default();
                if let Some(id) = window {
                    state.windows.insert(id, reset);
                } else {
                    state.anonymous = Some(reset.unwrap_or_default());
                }
                if let Some(run) = run
                    && let Some(entry) =
                        self.entries.iter_mut().find(|e| e.item.id == run.heartbeat)
                    && entry.active()
                {
                    entry.paused_for = Some(name.into());
                    entry.item.pause_reason = Some(USAGE_PAUSE.into());
                }
                true
            }
            UsageEvent::Read(harness, windows) => {
                let name = harness.as_str();
                let mut state = self.exhausted.get(name).cloned().unwrap_or_default();
                state.observe(&windows, now.max(0).unsigned_abs());
                if state.waiting() {
                    if self.exhausted.get(name) == Some(&state) {
                        return false;
                    }
                    self.exhausted.insert(name.into(), state);
                } else if self.exhausted.remove(name).is_some() {
                    for entry in &mut self.entries {
                        entry.reset(name, now);
                    }
                } else {
                    return false;
                }
                true
            }
        }
    }
}

impl Entry {
    fn reset(&mut self, harness: &str, now: i64) {
        if self.paused_for.as_deref() == Some(harness)
            && self.item.pause_reason.as_deref() == Some(USAGE_PAUSE)
        {
            self.paused_for = None;
            self.item.pause_reason = None;
            if self.item.next_run.is_some_and(|at| at <= now) && self.advance(now).is_err() {
                self.item.pause_reason = Some("invalid Heartbeat time".into());
            }
        }
        if self.active() && self.reset_target.as_deref() == Some(harness) {
            self.item.next_run = Some(now);
        }
    }
}

fn encode(value: impl Serialize) -> Reply {
    serde_json::to_value(value).map_err(|_| Error::internal_error("cannot encode Heartbeat"))
}

impl Registry {
    fn check_capacity(&self) -> Result<(), Error> {
        if self
            .entries
            .iter()
            .filter(|e| e.item.config.schedule() && (e.active() || e.paused_for.is_some()))
            .count()
            >= MAX_SCHEDULES
        {
            return Err(Error::invalid_params("active Schedule cap reached"));
        }
        Ok(())
    }

    fn create(&mut self, config: Target, reset_target: Option<String>, now: i64) -> Reply {
        config.validate()?;
        if config.schedule() {
            self.check_capacity()?;
        } else if self
            .entries
            .iter()
            .filter(|e| !e.item.config.schedule())
            .count()
            >= 50
        {
            return Err(Error::invalid_params("Heartbeat cap reached"));
        }
        let next_run = next_time(config.trigger(), now)?;
        if next_run.is_none() && reset_target.is_none() {
            return Err(Error::invalid_params("time must be in the future"));
        }
        self.last_id = self
            .last_id
            .checked_add(1)
            .ok_or_else(|| Error::internal_error("trigger IDs exhausted"))?;
        let item = Heartbeat {
            id: self.last_id.to_string(),
            config,
            next_run,
            runs: 0,
            pause_reason: None,
        };
        let result = encode(&item)?;
        self.entries.push(Entry {
            budget_root: None,
            reset_target,
            paused_for: None,
            item,
            history: Vec::new(),
        });
        Ok(result)
    }

    fn apply(&mut self, method: Method, params: Option<Value>, now: i64) -> Reply {
        let schedule = matches!(
            method,
            Method::ScheduleList
                | Method::ScheduleHistory
                | Method::SchedulePause
                | Method::ScheduleResume
                | Method::ScheduleDelete
        );
        if matches!(method, Method::HeartbeatList | Method::ScheduleList) {
            super::handlers::reject_unexpected_params(params)?;
            return encode(
                self.entries
                    .iter()
                    .filter(|e| e.item.config.schedule() == schedule)
                    .map(|e| &e.item)
                    .collect::<Vec<_>>(),
            );
        }
        let HeartbeatId { id } = super::handlers::parse_required_params(params)?;
        let index = self
            .entries
            .iter()
            .position(|e| e.item.id == id && e.item.config.schedule() == schedule)
            .ok_or_else(|| Error::invalid_params("unknown trigger"))?;
        if method == Method::ScheduleResume
            && !self.entries[index].active()
            && self.entries[index].paused_for.is_none()
        {
            self.check_capacity()?;
        }
        let entry = &mut self.entries[index];
        match method {
            Method::ScheduleHistory | Method::HeartbeatHistory => return encode(&entry.history),
            Method::ScheduleDelete | Method::HeartbeatDelete => {
                return encode(self.entries.remove(index).item);
            }
            Method::SchedulePause | Method::HeartbeatPause => {
                entry.paused_for = None;
                entry.item.pause_reason = Some("manual".into());
            }
            Method::ScheduleResume | Method::HeartbeatResume => {
                if entry.item.runs >= entry.item.config.max_runs()
                    || (entry.item.next_run.is_none() && entry.reset_target.is_none())
                {
                    return Err(Error::invalid_params("trigger exhausted"));
                }
                entry.paused_for = None;
                entry.item.pause_reason = None;
                if entry.item.next_run.is_some_and(|at| at <= now) {
                    entry.advance(now)?;
                }
            }
            _ => return Err(Error::invalid_params("unknown trigger operation")),
        }
        encode(&entry.item)
    }

    async fn save(&self, path: PathBuf) -> anyhow::Result<()> {
        let snapshot = self.clone();
        tokio::task::spawn_blocking(move || {
            let bytes = serde_json::to_vec(&snapshot)?;
            write_bytes_atomic_nofollow(&path, &bytes, zaino_harness::FilePermissions::UserOnly)
        })
        .await??;
        Ok(())
    }
}

type Delivery = (RunOutcome, Option<DenialReason>, Option<ScheduleResult>);

async fn deliver(sessions: Arc<SessionManager>, config: Target, run: Run) -> Delivery {
    let config = match config {
        Target::Session(config) => config,
        Target::Schedule(config) => return sessions.run_schedule(config, run).await,
    };
    let mut reason = None;
    let outcome = match sessions.wake(&config.session_id, config.prompt, run).await {
        Ok(_) => RunOutcome::Submitted,
        Err(SessionError::UnattendedRefused(denial)) => {
            reason = Some(denial);
            RunOutcome::Refused
        }
        Err(SessionError::Busy { .. }) => RunOutcome::SkippedBusy,
        Err(SessionError::NotFound { .. }) => RunOutcome::Missing,
        Err(SessionError::Archived { .. }) => RunOutcome::Archived,
        Err(_) => RunOutcome::Failed,
    };

    (outcome, reason, None)
}

type Completion = Result<(tokio::task::Id, Delivery), tokio::task::JoinError>;

enum Event {
    Stop,
    Denied(Run, DenialReason),
    Delivered(Completion),
    Timer,
    Usage(UsageEvent),
    Command(Request),
}

async fn next_event(
    shutdown: &CancellationToken,
    denials: &mut mpsc::UnboundedReceiver<(Run, DenialReason)>,
    usage: &mut mpsc::UnboundedReceiver<UsageEvent>,
    tasks: &mut JoinSet<Delivery>,
    timer: impl Future<Output = ()>,
    rx: &mut mpsc::Receiver<Request>,
) -> Event {
    tokio::select! {
        biased;
        () = shutdown.cancelled() => Event::Stop,
        Some(event) = usage.recv() => Event::Usage(event),
        Some((run, reason)) = denials.recv() => Event::Denied(run, reason),
        Some(result) = tasks.join_next_with_id(), if !tasks.is_empty() => Event::Delivered(result),
        () = timer => Event::Timer,
        request = rx.recv() => request.map_or(Event::Stop, Event::Command),
    }
}

struct Engine<C> {
    clock: C,
    path: PathBuf,
    registry: Registry,
    usage: Option<Arc<UsageManager>>,
    sessions: Option<Arc<SessionManager>>,
}

impl<C: Clock> Engine<C> {
    async fn command(&mut self, operation: Operation) -> Reply {
        let mut updated = self.registry.clone();
        let now = self.clock.now();
        let reply = match operation {
            Operation::CreateSelf(config, target, root) => {
                updated.create_self(config, root, target, now)?
            }
            Operation::DeleteSelf(session, id) => {
                if !updated
                    .entries
                    .iter()
                    .any(|e| e.item.id == id && e.owned_by(&session))
                {
                    return Err(Error::invalid_params("unknown self-Heartbeat"));
                }
                updated.apply(
                    Method::HeartbeatDelete,
                    Some(serde_json::json!({"id":id})),
                    now,
                )?
            }
            Operation::Create(config, target) => updated.create(config, target, now)?,
            Operation::Request(method, params) => {
                let reply = updated.apply(method, params, now)?;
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
                ) {
                    return Ok(reply);
                }
                reply
            }
        };
        updated
            .save(self.path.clone())
            .await
            .map_err(|_| Error::internal_error("cannot save Heartbeats"))?;
        self.registry = updated;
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
            self.registry = updated;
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
        });
        entry
            .history
            .drain(..entry.history.len().saturating_sub(100));
        // Reserve the tick and its cap slot before crossing the ACP boundary.
        updated.save(self.path.clone()).await?;
        self.registry = updated;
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
        running: &mut HashMap<tokio::task::Id, Run>,
        result: Completion,
    ) -> bool {
        let (id, delivery) = result.unwrap_or_else(|error| {
            tracing::warn!("Heartbeat delivery task failed");
            (error.id(), (RunOutcome::Failed, None, None))
        });
        if let Some(run) = running.remove(&id)
            && let Some(entry) = self
                .registry
                .entries
                .iter_mut()
                .find(|e| e.item.id == run.heartbeat)
        {
            let reserved = entry.item.runs;
            entry.finish(run.scheduled_at, delivery);
            if entry.item.runs < reserved
                && let Some(root) = &entry.budget_root
                && let Some(budget) = self.registry.budgets.get_mut(root)
            {
                budget.remaining += 1;
            }
            if entry.item.config.schedule()
                && self
                    .sessions
                    .as_ref()
                    .is_some_and(|s| s.retained_limit(&run.heartbeat))
            {
                entry.paused_for = None;
                entry.item.pause_reason = Some(RETAINED_LIMIT.into());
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
        running: &mut HashMap<tokio::task::Id, Run>,
        tasks: &mut JoinSet<Delivery>,
        wake: &impl Fn(Target, Run) -> F,
    ) -> anyhow::Result<()> {
        let item = &self.registry.entries[index].item;
        let busy = running.values().any(|r| r.heartbeat == item.id);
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
            self.registry = updated;
            return Ok(());
        }
        if self.reserve(index, at, busy).await? {
            let item = &self.registry.entries[index].item;
            let run = Run {
                heartbeat: item.id.clone(),
                scheduled_at: at,
            };
            let task = tasks.spawn(wake(item.config.clone(), run.clone()));
            running.insert(task.id(), run);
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

    async fn run<F: Future<Output = Delivery> + Send + 'static>(
        mut self,
        mut rx: mpsc::Receiver<Request>,
        mut denials: mpsc::UnboundedReceiver<(Run, DenialReason)>,
        mut usage_events: mpsc::UnboundedReceiver<UsageEvent>,
        shutdown: CancellationToken,
        wake: impl Fn(Target, Run) -> F,
    ) {
        let mut tasks = JoinSet::new();
        let mut running = HashMap::<tokio::task::Id, Run>::new();
        let mut dirty = false;
        let mut retry = None;
        let mut demand = None;
        while !shutdown.is_cancelled() {
            if retry.is_none() {
                retry = self.flush_results(&mut dirty).await;
            }
            self.update_usage_demand(&mut demand);
            let next = self
                .registry
                .entries
                .iter()
                .enumerate()
                .filter(|(_, e)| e.active())
                .filter_map(|(i, e)| Some((e.item.next_run?, i)))
                .min();
            if retry.is_none()
                && let Some((at, index)) = next
                && at <= self.clock.now()
            {
                if let Err(error) = self
                    .dispatch(index, at, &mut running, &mut tasks, &wake)
                    .await
                {
                    retry = Some(retry_after(&error));
                }
                continue;
            }
            let event = next_event(
                &shutdown,
                &mut denials,
                &mut usage_events,
                &mut tasks,
                self.wait(retry, next.map(|(at, _)| at)),
                &mut rx,
            )
            .await;
            match event {
                Event::Stop => break,
                Event::Usage(event) => dirty |= self.registry.observe(event, self.clock.now()),
                Event::Denied(run, reason) => dirty |= self.record_denial(&run, reason),
                Event::Delivered(result) => dirty |= self.complete(&mut running, result),
                Event::Timer => retry = None,
                Event::Command(request) => {
                    let result = self.command(request.operation).await;
                    drop(request.reply.send(result));
                }
            }
        }
        tasks.shutdown().await;
        self.persist_on_shutdown(usage_events, dirty).await;
    }

    async fn persist_on_shutdown(
        &mut self,
        mut events: mpsc::UnboundedReceiver<UsageEvent>,
        mut dirty: bool,
    ) {
        events.close();
        while let Ok(event) = events.try_recv() {
            dirty |= self.registry.observe(event, self.clock.now());
        }
        if dirty && let Err(error) = self.registry.save(self.path.clone()).await {
            tracing::error!(%error,"cannot persist Heartbeat results on shutdown");
        }
    }
}

fn retry_after(error: &anyhow::Error) -> tokio::time::Instant {
    tracing::warn!(%error,"Heartbeat update failed, retrying");
    tokio::time::Instant::now() + Duration::from_secs(1)
}

pub(super) async fn start(
    clock: impl Clock,
    path: PathBuf,
    usage: Arc<UsageManager>,
    sessions: Arc<SessionManager>,
    shutdown: CancellationToken,
) -> anyhow::Result<(Handle, tokio::task::JoinHandle<()>)> {
    let registry = match load_registry(&path, clock.now()).await {
        Ok(registry) => registry,
        Err(error) => {
            tracing::error!(%error, "Triggers disabled. Check heartbeats.json and restart the Daemon");
            let (tx, _) = mpsc::channel(1);
            return Ok((Handle(tx), tokio::spawn(async {})));
        }
    };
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
        sessions: Some(sessions.clone()),
        usage: Some(usage),
        clock,
        path,
        registry,
    };
    let (tx, rx) = mpsc::channel(32);
    let task = tokio::spawn(
        engine.run(rx, denials, usage_events, shutdown, move |config, run| {
            deliver(sessions.clone(), config, run)
        }),
    );
    Ok((Handle(tx), task))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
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
                            session_id: "s".into(),
                            prompt: "wake".into(),
                            trigger,
                            max_runs: 3
                        }),
                        None,
                        0
                    )
                    .is_ok()
            );
        }
        (
            clock,
            Engine {
                clock: rx,
                sessions: None,
                usage: None,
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
                session_id: session.into(),
                prompt: "wake".into(),
                trigger: cron.clone(),
                max_runs: 1,
            };
            assert!(
                engine
                    .registry
                    .create_self(config, "root".into(), None, 0)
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
                Run {
                    heartbeat: engine.registry.entries[2].item.id.clone(),
                    scheduled_at: at,
                },
            );
            assert!(engine.complete(&mut running, Ok((id, (outcome, None, None)))));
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
            assert!(registry.create(config.clone(), None, 0).is_ok());
        }
        assert!(registry.create(config, None, 0).is_err());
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
            move |_, run| {
                drop(sent.send(run));
                async { (RunOutcome::Submitted, None, None) }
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
            move |_, run| {
                let sent = sent.clone();
                async move {
                    let (guard, dropped) = oneshot::channel::<()>();
                    drop(sent.send((run.heartbeat, dropped)));
                    std::future::pending::<()>().await;
                    drop(guard);
                    (RunOutcome::Submitted, None, None)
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
}
