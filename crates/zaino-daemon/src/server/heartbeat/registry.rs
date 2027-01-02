use super::{Entry, Method, Reply, Value, pr_watch};
use super::{Error, Registry, Target, TimeTrigger, next_time};
use serde::Serialize;
use zaino_protocol::{Heartbeat, HeartbeatId};

const MAX_NAME: usize = 256;
const MAX_ZONE: usize = 64;
pub(super) async fn load_registry(path: &std::path::Path, now: i64) -> anyhow::Result<Registry> {
    let mut registry: Registry = match tokio::fs::symlink_metadata(path).await {
        Ok(meta) if meta.is_file() => super::storage::decode(&tokio::fs::read(path).await?)?,
        Ok(_) => anyhow::bail!("expected a regular Heartbeat file"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Registry::default(),
        Err(e) => return Err(e.into()),
    };
    anyhow::ensure!(
        registry
            .entries
            .iter()
            .filter(|e| !e.item.config.schedule())
            .count()
            <= 50
    );
    let mut changed = false;
    let mut ids = std::collections::HashSet::new();
    for entry in &mut registry.entries {
        if entry.budget_root.is_none()
            && let Target::Session(config) = &entry.item.config
            && registry
                .budgets
                .get(&config.session_id)
                .and_then(|b| b.heartbeat_id.as_ref())
                == Some(&entry.item.id)
        {
            entry.budget_root = Some(config.session_id.clone());
            changed = true;
        }
        entry
            .item
            .config
            .validate_limit(if entry.budget_root.is_some() {
                u32::MAX
            } else {
                1000
            })
            .map_err(|_| anyhow::anyhow!("invalid trigger"))?;
        anyhow::ensure!(
            ids.insert(entry.item.id.clone()) && entry.item.id.parse::<u64>()? <= registry.last_id
        );
        anyhow::ensure!(matches!(entry.item.config, Target::Watch { .. }) == entry.watch.is_some());
        let active = entry.active();
        if let Some(state) = &mut entry.watch {
            anyhow::ensure!(state.pending.len() <= super::MAX_PROMPT);
            if active && !state.pending.is_empty() {
                state.ready = true;
            }
        }
        if let Some(rule) = entry.item.config.trigger() {
            next_time(rule, entry.item.config.timezone(), now)
                .map_err(|_| anyhow::anyhow!("invalid cron"))?;
        }
        if entry.history.len() > 100 {
            entry.history.drain(..entry.history.len() - 100);
            changed = true;
        }
        if entry.item.runs >= entry.item.config.max_runs() && entry.item.pause_reason.is_none() {
            entry.item.pause_reason = Some("run cap reached".into());
            changed = true;
        }
        if !entry.active() || entry.reset_target.is_some() {
            continue;
        }
        if let Some(TimeTrigger::At(at)) = entry.item.config.trigger()
            && *at <= now
            && entry.item.next_run == Some(*at)
        {
            entry.history.push(zaino_protocol::HeartbeatRun {
                scheduled_at: *at,
                outcome: zaino_protocol::RunOutcome::Missed,
                schedule: None,
                reason: None,
                cancelled_reason: None,
                failure_reason: None,
            });
            entry
                .history
                .drain(..entry.history.len().saturating_sub(100));
        }
        if entry.item.next_run.is_some_and(|at| at <= now)
            || (entry.item.next_run.is_none()
                && matches!(
                    entry.item.config.trigger(),
                    Some(TimeTrigger::Cron(_)) | None
                ))
        {
            entry
                .advance(now)
                .map_err(|_| anyhow::anyhow!("invalid stored Heartbeat"))?;
            changed = true;
        }
    }
    super::requests::validate_requests(&registry.schedule_requests, registry.last_id, &mut ids)?;
    if changed {
        registry.save(path.to_owned()).await?;
    }
    Ok(registry)
}

impl Registry {
    pub(super) fn create_self(
        &mut self,
        mut config: zaino_protocol::HeartbeatCreate,
        root: String,
        target: Option<String>,
        created_by: Option<String>,
        now: i64,
    ) -> super::Reply {
        Target::Session(config.clone()).validate_limit(self.limits.self_runs())?;
        if self
            .entries
            .iter()
            .any(|entry| entry.owned_by(&config.session_id))
        {
            return Err(Error::invalid_params(
                "delete existing self-Heartbeat first",
            ));
        }
        let remaining = self
            .budgets
            .get(&root)
            .map_or(config.max_runs, |budget| budget.remaining);
        if remaining == 0 {
            return Err(Error::invalid_params("self-Heartbeat run cap reached"));
        }
        config.max_runs = config.max_runs.min(remaining);
        let item = self.insert(
            Target::Session(config),
            target,
            created_by,
            now,
            &std::collections::HashSet::new(),
        )?;
        self.budgets
            .entry(root.clone())
            .or_insert(super::SelfBudget {
                extra: serde_json::Map::default(),
                remaining,
                heartbeat_id: None,
            });
        if let Some(entry) = self.entries.last_mut() {
            entry.budget_root = Some(root);
        }
        Ok(item)
    }
}

impl Target {
    pub(super) fn schedule(&self) -> bool {
        matches!(self, Self::Schedule(_))
    }
    pub(super) fn max_runs(&self) -> u32 {
        match self {
            Self::Session(c) => c.max_runs,
            Self::Watch { config, .. } => config.max_runs,
            Self::Schedule(c) => c.max_runs.unwrap_or(u32::MAX),
        }
    }
    pub(super) fn next(&self, now: i64) -> Result<Option<i64>, Error> {
        match self.trigger() {
            Some(rule) => next_time(rule, self.timezone(), now),
            None => Ok(Some(pr_watch::next_poll(now))),
        }
    }
    pub(super) fn timezone(&self) -> Option<&str> {
        match self {
            Self::Session(c) => c.timezone.as_deref(),
            Self::Schedule(c) => c.timezone.as_deref(),
            Self::Watch { .. } => None,
        }
    }
    pub(super) fn kind_name(&self) -> &'static str {
        match self {
            Self::Session(_) => "heartbeat",
            Self::Schedule(_) => "schedule",
            Self::Watch { .. } => "pr_watch",
        }
    }
    pub(super) fn trigger(&self) -> Option<&TimeTrigger> {
        match self {
            Self::Session(c) => Some(&c.trigger),
            Self::Schedule(c) => Some(&c.trigger),
            Self::Watch { .. } => None,
        }
    }

    pub(super) fn mode(&self) -> Option<&str> {
        match self {
            Self::Watch { config, .. } => config.mode.as_deref(),
            Self::Session(c) => c.mode.as_deref(),
            Self::Schedule(c) => c.mode.as_deref(),
        }
    }

    /// Applied to new values only: an older stored trigger must still load.
    pub(super) fn check_field_sizes(&self) -> Result<(), Error> {
        let (role, workspace) = match self {
            Self::Schedule(c) => (c.role.as_str(), c.workspace_id.as_str()),
            _ => ("", ""),
        };
        let cron = match self.trigger() {
            Some(TimeTrigger::Cron(pattern)) => pattern.as_str(),
            _ => "",
        };
        let fields = [
            ("Role", role, MAX_NAME),
            ("Workspace ID", workspace, MAX_NAME),
            ("time zone", self.timezone().unwrap_or_default(), MAX_ZONE),
            ("cron", cron, MAX_NAME),
        ];
        match fields.iter().find(|(_, value, limit)| value.len() > *limit) {
            Some((name, _, limit)) => Err(Error::invalid_params(format!(
                "Expected a {name} of at most {limit} bytes"
            ))),
            None => Ok(()),
        }
    }

    pub(super) fn validate(&self) -> Result<(), Error> {
        self.validate_limit(1000)
    }

    fn validate_limit(&self, limit: u32) -> Result<(), Error> {
        zaino_protocol::heartbeat::validate_trigger_mode(self.mode())
            .map_err(Error::invalid_params)?;
        let prompt = match self {
            Self::Watch { config, .. } => return super::pr_watch::validate(config),
            Self::Session(c) => {
                if !(1..=limit).contains(&c.max_runs) || c.session_id.trim().is_empty() {
                    return Err(Error::invalid_params(format!(
                        "Session and max_runs between 1 and {limit} required"
                    )));
                }
                &c.prompt
            }
            Self::Schedule(c) => {
                if c.max_runs.is_some_and(|n| !(1..=1000).contains(&n)) {
                    return Err(Error::invalid_params("max_runs must be between 1 and 1000"));
                }
                if c.role.trim().is_empty() {
                    return Err(Error::invalid_params("Role required"));
                }
                &c.prompt
            }
        };
        if prompt.trim().is_empty() || prompt.len() > super::MAX_PROMPT {
            return Err(Error::invalid_params(
                "Expected a nonempty prompt of at most 32 KiB",
            ));
        }
        Ok(())
    }
}

fn encode(value: impl Serialize) -> Reply {
    serde_json::to_value(value).map_err(|_| Error::internal_error("cannot encode Heartbeat"))
}

/// A list must stay within one frame, so long failure texts wait for the history.
fn bounded(mut run: zaino_protocol::HeartbeatRun) -> zaino_protocol::HeartbeatRun {
    const MAX_REASON_BYTES: usize = 1024;
    if let Some(reason) = &mut run.failure_reason {
        reason.truncate(reason.floor_char_boundary(MAX_REASON_BYTES));
    }
    run
}

impl Registry {
    /// The active Schedule cap, when no further Schedule fits under it.
    pub(super) fn reached_schedule_cap(
        &self,
        running: &std::collections::HashSet<String>,
    ) -> Option<usize> {
        let active = self
            .entries
            .iter()
            .filter(|e| {
                e.item.config.schedule()
                    && (e.active() || e.paused_for.is_some() || running.contains(&e.item.id))
            })
            .count();
        let cap = self.limits.schedules();
        (active >= cap).then_some(cap)
    }

    fn check_capacity(&self, running: &std::collections::HashSet<String>) -> Result<(), Error> {
        if self.reached_schedule_cap(running).is_some() {
            return Err(Error::invalid_params("active Schedule cap reached"));
        }
        Ok(())
    }

    pub(super) fn create(
        &mut self,
        config: Target,
        reset_target: Option<String>,
        created_by: Option<String>,
        now: i64,
        running: &std::collections::HashSet<String>,
    ) -> Reply {
        config.validate()?;
        self.insert(config, reset_target, created_by, now, running)
    }

    fn insert(
        &mut self,
        config: Target,
        reset_target: Option<String>,
        created_by: Option<String>,
        now: i64,
        running: &std::collections::HashSet<String>,
    ) -> Reply {
        config.check_field_sizes()?;
        if config.schedule() {
            self.check_capacity(running)?;
        } else if self
            .entries
            .iter()
            .filter(|e| !e.item.config.schedule())
            .count()
            >= 50
        {
            return Err(Error::invalid_params("Heartbeat cap reached"));
        }
        let watch = matches!(config, Target::Watch { .. }).then(pr_watch::State::default);
        let next_run = if watch.is_some() {
            Some(now)
        } else {
            config.next(now)?
        };
        if next_run.is_none() && reset_target.is_none() {
            return Err(Error::invalid_params("time must be in the future"));
        }
        self.last_id = self
            .last_id
            .checked_add(1)
            .ok_or_else(|| Error::internal_error("trigger IDs exhausted"))?;
        let initial_title = match &config {
            Target::Watch { initial_title, .. } => initial_title.clone(),
            _ => None,
        };
        let pr_state = watch.is_some().then_some(zaino_protocol::PrState::Open);
        let item = Heartbeat {
            id: self.last_id.to_string(),
            config,
            next_run,
            runs: 0,
            pause_reason: None,
            usage_wait: None,
            created_by,
            title: initial_title,
            pr_state,
            last_error: None,
            last_run: None,
        };
        let result = encode(&item)?;
        self.entries.push(Entry {
            extra: serde_json::Map::default(),
            extensions: super::storage::Extensions::default(),
            budget_root: None,
            watch,
            reset_target,
            paused_for: None,
            item,
            history: Vec::new(),
        });
        Ok(result)
    }

    pub(super) fn archive(
        &mut self,
        session: &str,
        running: &std::collections::HashSet<String>,
    ) -> bool {
        let mut changed = false;
        for entry in &mut self.entries {
            let item = &mut entry.item;
            let owner = match &item.config {
                Target::Session(c) => &c.session_id,
                Target::Watch { config, .. } => &config.session_id,
                Target::Schedule(_) => continue,
            };
            if owner != session || item.pause_reason.as_deref() == Some("Session archived") {
                continue;
            }
            if let Some(scheduled_at) = item.next_run.take()
                && !running.contains(&item.id)
                && item.pause_reason.is_none()
            {
                entry.history.push(zaino_protocol::HeartbeatRun {
                    scheduled_at,
                    outcome: zaino_protocol::RunOutcome::Archived,
                    schedule: None,
                    reason: None,
                    cancelled_reason: None,
                    failure_reason: None,
                });
                entry
                    .history
                    .drain(..entry.history.len().saturating_sub(100));
            }
            item.pause_reason = Some("Session archived".into());
            entry.paused_for = None;
            entry.reset_target = None;
            changed = true;
        }
        changed
    }

    pub(super) fn update(
        &mut self,
        id: &str,
        config: Target,
        target: Option<String>,
        now: i64,
    ) -> Reply {
        let entry = self
            .entries
            .iter_mut()
            .find(|e| e.item.id == id && e.item.config.kind_name() == config.kind_name())
            .ok_or_else(|| Error::invalid_params("unknown trigger"))?;
        config.validate_limit(if entry.budget_root.is_some() {
            self.limits.self_runs()
        } else {
            1000
        })?;
        config.check_field_sizes()?;
        if entry.item.pause_reason.as_deref() == Some("Session archived") {
            return Err(Error::invalid_params("Session archived"));
        }
        if entry.budget_root.is_some()
            && !matches!(&config,Target::Session(c) if entry.owned_by(&c.session_id))
        {
            return Err(Error::invalid_params("cannot transfer self-Heartbeat"));
        }
        if config.max_runs() < entry.item.runs {
            return Err(Error::invalid_params("max_runs below run count"));
        }
        let old = &entry.item.config;
        if old.trigger() != config.trigger()
            || old.timezone() != config.timezone()
            || entry.reset_target != target
        {
            let next = config.next(now)?;
            if next.is_none() && target.is_none() {
                return Err(Error::invalid_params("time must be in the future"));
            }
            entry.item.next_run = next;
            entry.reset_target = target;
        }
        if let (Target::Watch { config: a, .. }, Target::Watch { config: b, .. }) = (old, &config)
            && (a.repo != b.repo || a.number != b.number || a.session_id != b.session_id)
        {
            if entry.watch.as_ref().is_some_and(|s| s.polling) {
                return Err(Error::invalid_params("PR Watch poll in progress"));
            }
            entry.watch = Some(pr_watch::State::default());
            entry.item.next_run = Some(now);
            entry.item.title = match &config {
                Target::Watch { initial_title, .. } => initial_title.clone(),
                _ => None,
            };
            entry.item.pr_state = Some(zaino_protocol::PrState::Open);
            entry.item.last_error = None;
        }
        if config.max_runs() == entry.item.runs && entry.item.pause_reason.is_none() {
            entry.item.pause_reason = Some("run cap reached".into());
        }
        entry.item.config = config;
        encode(&entry.item)
    }

    pub(super) fn apply(
        &mut self,
        method: Method,
        params: Option<Value>,
        now: i64,
        running: &std::collections::HashSet<String>,
    ) -> Reply {
        let watch = matches!(
            method,
            Method::PrWatchList
                | Method::PrWatchHistory
                | Method::PrWatchPause
                | Method::PrWatchResume
                | Method::PrWatchDelete
        );
        let schedule = matches!(
            method,
            Method::ScheduleList
                | Method::ScheduleHistory
                | Method::SchedulePause
                | Method::ScheduleResume
                | Method::ScheduleDelete
        );
        if matches!(
            method,
            Method::PrWatchList | Method::HeartbeatList | Method::ScheduleList
        ) {
            crate::server::handlers::reject_unexpected_params(params)?;
            return encode(
                self.entries
                    .iter()
                    .filter(|e| e.item.config.schedule() == schedule && e.watch.is_some() == watch)
                    .map(|entry| Heartbeat {
                        usage_wait: self.usage_wait(entry),
                        last_run: entry.history.last().cloned().map(bounded),
                        ..entry.item.clone()
                    })
                    .collect::<Vec<_>>(),
            );
        }
        let HeartbeatId { id } = crate::server::handlers::parse_required_params(params)?;
        let index = self
            .entries
            .iter()
            .position(|e| {
                e.item.id == id
                    && e.item.config.schedule() == schedule
                    && e.watch.is_some() == watch
            })
            .ok_or_else(|| Error::invalid_params("unknown trigger"))?;
        if method == Method::ScheduleResume
            && !self.entries[index].active()
            && self.entries[index].paused_for.is_none()
            && !running.contains(&id)
        {
            self.check_capacity(running)?;
        }
        let entry = &mut self.entries[index];
        match method {
            Method::PrWatchHistory | Method::ScheduleHistory | Method::HeartbeatHistory => {
                return encode(&entry.history);
            }
            Method::PrWatchDelete | Method::ScheduleDelete | Method::HeartbeatDelete => {
                return encode(self.entries.remove(index).item);
            }
            Method::PrWatchPause | Method::SchedulePause | Method::HeartbeatPause => {
                if entry.item.pause_reason.as_deref() == Some("Session archived") {
                    return Err(Error::invalid_params("Session archived"));
                }
                entry.paused_for = None;
                entry.item.pause_reason = Some("manual".into());
            }
            Method::PrWatchResume | Method::ScheduleResume | Method::HeartbeatResume => {
                if entry.item.runs >= entry.item.config.max_runs()
                    || (entry.item.next_run.is_none() && entry.reset_target.is_none())
                    || entry.watch.as_ref().is_some_and(pr_watch::State::spent)
                {
                    return Err(Error::invalid_params("trigger exhausted"));
                }
                entry.paused_for = None;
                entry.item.pause_reason = None;
                // An ended PR still has its last summary to deliver.
                if entry.watch.as_ref().is_some_and(|w| w.ended.is_some()) {
                    entry.item.next_run = Some(now);
                }
                if entry.item.next_run.is_some_and(|at| at <= now) {
                    entry.advance(now)?;
                }
            }
            _ => return Err(Error::invalid_params("unknown trigger operation")),
        }
        encode(&entry.item)
    }
}
