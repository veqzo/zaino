use crate::session::Run;
use crate::{
    generate::atomic_write::write_bytes_atomic_nofollow,
    session::{SessionError, SessionManager},
};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use zaino_protocol::DenialReason;
use zaino_protocol::{
    Heartbeat, HeartbeatCreate, HeartbeatId, HeartbeatRun, JsonRpcError as Error, Method,
    RunOutcome, TimeTrigger,
};

pub(super) trait Clock: Send + 'static {
    fn now(&self) -> i64;
    fn wait(&mut self, next: Option<i64>) -> impl Future<Output = ()> + Send;
}

pub(super) struct SystemClock;
impl Clock for SystemClock {
    fn now(&self) -> i64 {
        Local::now().timestamp()
    }
    async fn wait(&mut self, next: Option<i64>) {
        let Some(next) = next else {
            return std::future::pending().await;
        };
        // Recheck wall time after suspend or a clock adjustment.
        let delay = next.saturating_sub(self.now()).clamp(0, 60);
        tokio::time::sleep(Duration::from_secs(delay.unsigned_abs())).await;
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Clock for tokio::sync::watch::Receiver<i64> {
    fn now(&self) -> i64 {
        *self.borrow()
    }
    async fn wait(&mut self, _: Option<i64>) {
        if self.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

fn next_time(trigger: &TimeTrigger, now: i64) -> Result<Option<i64>, Error> {
    match trigger {
        TimeTrigger::At(at) => Ok((*at > now).then_some(*at)),
        TimeTrigger::Cron(pattern) => {
            let invalid =
                || Error::invalid_params("expected a five-field cron with a future occurrence");
            if pattern.len() > 256 || pattern.split_whitespace().count() != 5 {
                return Err(invalid());
            }
            let cron = pattern.parse::<croner::Cron>().map_err(|_| invalid())?;
            let start = DateTime::from_timestamp(now, 0)
                .ok_or_else(invalid)?
                .with_timezone(&Local);
            let next = cron
                .find_next_occurrence(&start, false)
                .map_err(|_| invalid())?;
            Ok(Some(next.timestamp()))
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    item: Heartbeat,
    history: Vec<HeartbeatRun>,
}

impl Entry {
    fn active(&self) -> bool {
        self.item.pause_reason.is_none() && self.item.runs < self.item.config.max_runs
    }

    fn advance(&mut self, now: i64) -> Result<(), Error> {
        self.item.next_run = next_time(&self.item.config.trigger, now)?;
        if self.item.next_run.is_none() {
            self.item
                .pause_reason
                .get_or_insert_with(|| "one-shot elapsed".into());
        }
        Ok(())
    }

    fn finish(&mut self, scheduled_at: i64, (outcome, reason): Delivery) {
        let Some(run) = self
            .history
            .iter_mut()
            .rev()
            .find(|r| r.scheduled_at == scheduled_at)
        else {
            return;
        };
        if run.reason.is_none() {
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
            _ if item.runs >= item.config.max_runs => "run cap reached",
            _ => return,
        };
        item.pause_reason = Some(reason.into());
    }
}

type Reply = Result<Value, Error>;
struct Request {
    method: Method,
    params: Option<Value>,
    reply: oneshot::Sender<Reply>,
}
#[derive(Clone)]
pub(super) struct Handle(mpsc::Sender<Request>);
impl Handle {
    pub(super) async fn request(&self, method: Method, params: Option<Value>) -> Reply {
        let unavailable = || Error::internal_error("Heartbeat engine unavailable");
        let (reply, rx) = oneshot::channel();
        self.0
            .send(Request {
                method,
                params,
                reply,
            })
            .await
            .map_err(|_| unavailable())?;
        rx.await.map_err(|_| unavailable())?
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Registry {
    last_id: u64,
    entries: Vec<Entry>,
}

fn encode(value: impl Serialize) -> Reply {
    serde_json::to_value(value).map_err(|_| Error::internal_error("cannot encode Heartbeat"))
}

impl Registry {
    fn create(&mut self, config: HeartbeatCreate, now: i64) -> Reply {
        if config.session_id.trim().is_empty()
            || config.prompt.trim().is_empty()
            || config.max_runs == 0
        {
            return Err(Error::invalid_params(
                "Session, prompt and positive max_runs required",
            ));
        }
        let next_run = next_time(&config.trigger, now)?;
        if next_run.is_none() {
            return Err(Error::invalid_params("time must be in the future"));
        }
        self.last_id += 1;
        let item = Heartbeat {
            id: self.last_id.to_string(),
            config,
            next_run,
            runs: 0,
            pause_reason: None,
        };
        let result = encode(&item)?;
        self.entries.push(Entry {
            item,
            history: Vec::new(),
        });
        Ok(result)
    }

    fn apply(&mut self, method: Method, params: Option<Value>, now: i64) -> Reply {
        if method == Method::HeartbeatList {
            super::handlers::reject_unexpected_params(params)?;
            return encode(self.entries.iter().map(|e| &e.item).collect::<Vec<_>>());
        }
        if method == Method::HeartbeatCreate {
            return self.create(super::handlers::parse_required_params(params)?, now);
        }
        let HeartbeatId { id } = super::handlers::parse_required_params(params)?;
        let index = self
            .entries
            .iter()
            .position(|e| e.item.id == id)
            .ok_or_else(|| Error::invalid_params("unknown Heartbeat"))?;
        let entry = &mut self.entries[index];
        match method {
            Method::HeartbeatHistory => return encode(&entry.history),
            Method::HeartbeatDelete => return encode(self.entries.remove(index).item),
            Method::HeartbeatPause => {
                entry.item.pause_reason = Some("manual".into());
            }
            Method::HeartbeatResume => {
                if entry.item.runs >= entry.item.config.max_runs || entry.item.next_run.is_none() {
                    return Err(Error::invalid_params("Heartbeat exhausted"));
                }
                entry.item.pause_reason = None;
                if entry.item.next_run.is_some_and(|at| at <= now) {
                    entry.advance(now)?;
                }
            }
            _ => return Err(Error::invalid_params("unknown Heartbeat operation")),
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

type Delivery = (RunOutcome, Option<DenialReason>);

async fn deliver(sessions: Arc<SessionManager>, config: HeartbeatCreate, run: Run) -> Delivery {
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

    (outcome, reason)
}

type Completion = Result<(tokio::task::Id, Delivery), tokio::task::JoinError>;

enum Event {
    Stop,
    Denied(Run, DenialReason),
    Delivered(Completion),
    Timer,
    Command(Request),
}

async fn next_event(
    shutdown: &CancellationToken,
    denials: &mut mpsc::UnboundedReceiver<(Run, DenialReason)>,
    tasks: &mut JoinSet<Delivery>,
    timer: impl Future<Output = ()>,
    rx: &mut mpsc::Receiver<Request>,
) -> Event {
    tokio::select! {
        biased;
        () = shutdown.cancelled() => Event::Stop,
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
}

impl<C: Clock> Engine<C> {
    async fn command(&mut self, method: Method, params: Option<Value>) -> Reply {
        let mut updated = self.registry.clone();
        let reply = updated.apply(method, params, self.clock.now())?;
        if !matches!(method, Method::HeartbeatHistory | Method::HeartbeatList) {
            updated
                .save(self.path.clone())
                .await
                .map_err(|_| Error::internal_error("cannot save Heartbeats"))?;
            self.registry = updated;
        }
        Ok(reply)
    }

    async fn reserve(&mut self, index: usize, scheduled_at: i64, busy: bool) -> anyhow::Result<()> {
        let mut updated = self.registry.clone();
        let entry = &mut updated.entries[index];
        entry
            .advance(self.clock.now().max(scheduled_at))
            .map_err(|_| anyhow::anyhow!("invalid Heartbeat time"))?;
        if !busy {
            entry.item.runs += 1;
        }
        entry.history.push(HeartbeatRun {
            scheduled_at,
            outcome: if busy {
                RunOutcome::SkippedBusy
            } else {
                RunOutcome::Pending
            },
            reason: None,
        });
        // Reserve the tick and its cap slot before crossing the ACP boundary.
        updated.save(self.path.clone()).await?;
        self.registry = updated;
        Ok(())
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
            attempt.outcome = RunOutcome::Refused;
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
            (error.id(), (RunOutcome::Failed, None))
        });
        if let Some(run) = running.remove(&id)
            && let Some(entry) = self
                .registry
                .entries
                .iter_mut()
                .find(|e| e.item.id == run.heartbeat)
        {
            entry.finish(run.scheduled_at, delivery);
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
        wake: &impl Fn(HeartbeatCreate, Run) -> F,
    ) -> anyhow::Result<()> {
        let item = &self.registry.entries[index].item;
        let busy = running.values().any(|r| r.heartbeat == item.id);
        self.reserve(index, at, busy).await?;
        if !busy {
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

    async fn run<F: Future<Output = Delivery> + Send + 'static>(
        mut self,
        mut rx: mpsc::Receiver<Request>,
        mut denials: mpsc::UnboundedReceiver<(Run, DenialReason)>,
        shutdown: CancellationToken,
        wake: impl Fn(HeartbeatCreate, Run) -> F,
    ) {
        let mut tasks = JoinSet::new();
        let mut running = HashMap::<tokio::task::Id, Run>::new();
        let mut dirty = false;
        let mut retry = None;
        while !shutdown.is_cancelled() {
            if retry.is_none() {
                retry = self.flush_results(&mut dirty).await;
            }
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
                &mut tasks,
                self.wait(retry, next.map(|(at, _)| at)),
                &mut rx,
            )
            .await;
            match event {
                Event::Stop => break,
                Event::Denied(run, reason) => dirty |= self.record_denial(&run, reason),
                Event::Delivered(result) => dirty |= self.complete(&mut running, result),
                Event::Timer => retry = None,
                Event::Command(request) => {
                    let result = self.command(request.method, request.params).await;
                    drop(request.reply.send(result));
                }
            }
        }
        tasks.shutdown().await;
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
    sessions: Arc<SessionManager>,
    shutdown: CancellationToken,
) -> anyhow::Result<(Handle, tokio::task::JoinHandle<()>)> {
    let mut registry: Registry = match tokio::fs::symlink_metadata(&path).await {
        Ok(meta) if meta.is_file() => serde_json::from_slice(&tokio::fs::read(&path).await?)?,
        Ok(_) => anyhow::bail!("expected a regular Heartbeat file"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Registry::default(),
        Err(e) => return Err(e.into()),
    };
    let now = clock.now();
    let mut changed = false;
    for entry in &mut registry.entries {
        if entry.item.runs >= entry.item.config.max_runs && entry.item.pause_reason.is_none() {
            entry.item.pause_reason = Some("run cap reached".into());
            changed = true;
        }
        if !entry.active() {
            continue;
        }
        if entry.item.next_run.is_some_and(|at| at <= now)
            || (entry.item.next_run.is_none()
                && matches!(entry.item.config.trigger, TimeTrigger::Cron(_)))
        {
            entry
                .advance(now)
                .map_err(|_| anyhow::anyhow!("invalid stored Heartbeat"))?;
            changed = true;
        }
    }
    if changed {
        registry.save(path.clone()).await?;
    }
    let (sender, denials) = mpsc::unbounded_channel();
    anyhow::ensure!(
        sessions.denials.set(sender).is_ok(),
        "Heartbeat engine already started"
    );
    let engine = Engine {
        clock,
        path,
        registry,
    };
    let (tx, rx) = mpsc::channel(32);
    let task = tokio::spawn(engine.run(rx, denials, shutdown, move |config, run| {
        deliver(sessions.clone(), config, run)
    }));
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
                        HeartbeatCreate {
                            session_id: "s".into(),
                            prompt: "wake".into(),
                            trigger,
                            max_runs: 3
                        },
                        0
                    )
                    .is_ok()
            );
        }
        (
            clock,
            Engine {
                clock: rx,
                path,
                registry,
            },
        )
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
        let task = tokio::spawn(engine.run(rx, denials, shutdown.clone(), move |_, run| {
            drop(sent.send(run));
            async { (RunOutcome::Submitted, None) }
        }));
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
        let task = tokio::spawn(engine.run(rx, denials, shutdown.clone(), move |_, run| {
            let sent = sent.clone();
            async move {
                let (guard, dropped) = oneshot::channel::<()>();
                drop(sent.send((run.heartbeat, dropped)));
                std::future::pending::<()>().await;
                drop(guard);
                (RunOutcome::Submitted, None)
            }
        }));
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
