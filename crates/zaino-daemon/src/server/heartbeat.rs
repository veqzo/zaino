use crate::{
    generate::atomic_write::write_bytes_atomic_nofollow,
    session::{SessionError, SessionManager},
};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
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

#[cfg(feature = "test-support")]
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
    fn advance(&mut self, now: i64) -> Result<(), Error> {
        self.item.next_run = next_time(&self.item.config.trigger, now)?;
        if self.item.next_run.is_none() {
            self.item
                .pause_reason
                .get_or_insert_with(|| "one-shot elapsed".into());
        }
        Ok(())
    }

    fn finish(&mut self, outcome: RunOutcome, reason: Option<zaino_protocol::DenialReason>) {
        if let Some(run) = self.history.last_mut() {
            run.outcome = outcome;
            run.reason = reason;
        }
        let item = &mut self.item;
        if !matches!(outcome, RunOutcome::Submitted | RunOutcome::Refused) {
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

struct Engine<C> {
    clock: C,
    path: PathBuf,
    registry: Registry,
    sessions: Arc<SessionManager>,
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

    async fn tick(&mut self, index: usize, scheduled_at: i64) -> anyhow::Result<()> {
        let entry = &mut self.registry.entries[index];
        let active =
            entry.item.pause_reason.is_none() && entry.item.runs < entry.item.config.max_runs;
        entry
            .advance(self.clock.now())
            .map_err(|_| anyhow::anyhow!("invalid Heartbeat time"))?;
        if active {
            entry.item.runs += 1;
            entry.history.push(HeartbeatRun {
                scheduled_at,
                outcome: RunOutcome::Pending,
                reason: None,
            });
        }
        // Reserve the tick and its cap slot before crossing the ACP boundary.
        self.registry.save(self.path.clone()).await?;
        if active {
            let config = &self.registry.entries[index].item.config;
            let mut reason = None;
            let outcome = match self
                .sessions
                .wake(
                    &config.session_id,
                    config.prompt.clone(),
                    crate::session::Run {
                        heartbeat: self.registry.entries[index].item.id.clone(),
                        scheduled_at,
                    },
                )
                .await
            {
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
            self.registry.entries[index].finish(outcome, reason);
            self.registry.save(self.path.clone()).await?;
        }
        Ok(())
    }

    async fn run(
        mut self,
        mut rx: mpsc::Receiver<Request>,
        mut denials: mpsc::UnboundedReceiver<(crate::session::Run, zaino_protocol::DenialReason)>,
        shutdown: CancellationToken,
    ) -> anyhow::Result<()> {
        while !shutdown.is_cancelled() {
            let next = self
                .registry
                .entries
                .iter()
                .enumerate()
                .filter_map(|(i, e)| Some((e.item.next_run?, i)))
                .min();
            if let Some((at, index)) = next
                && at <= self.clock.now()
            {
                self.tick(index, at).await?;
                continue;
            }
            tokio::select! {
                biased;
                () = shutdown.cancelled() => break,
                Some((run, reason)) = denials.recv() => {
                    if let Some(item) = self.registry.entries.iter_mut().find(|e| e.item.id == run.heartbeat)
                        && let Some(attempt) = item.history.iter_mut().rev().find(|r| r.scheduled_at == run.scheduled_at)
                        && attempt.reason.is_none()
                    {
                        attempt.reason = Some(reason);
                        attempt.outcome = RunOutcome::Refused;
                        self.registry.save(self.path.clone()).await?;
                    }
                }
                () = self.clock.wait(next.map(|(at, _)| at)) => {},
                request = rx.recv() => {
                    let Some(request) = request else { break };
                    let result = self.command(request.method, request.params).await;
                    drop(request.reply.send(result));
                }
            }
        }
        Ok(())
    }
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
    for entry in &mut registry.entries {
        if entry.item.next_run.is_some_and(|at| at <= now)
            || (entry.item.next_run.is_none()
                && matches!(entry.item.config.trigger, TimeTrigger::Cron(_)))
        {
            entry
                .advance(now)
                .map_err(|_| anyhow::anyhow!("invalid stored Heartbeat"))?;
        }
        if entry.item.runs >= entry.item.config.max_runs {
            entry.item.pause_reason = Some("run cap reached".into());
        }
    }
    if !registry.entries.is_empty() {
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
        sessions,
    };
    let (tx, rx) = mpsc::channel(32);
    let task = tokio::spawn(async move {
        if let Err(error) = engine.run(rx, denials, shutdown).await {
            tracing::error!(%error,"Heartbeat engine stopped");
        }
    });
    Ok((Handle(tx), task))
}
