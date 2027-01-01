use super::{Entry, MAX_SCHEDULES, Method, Reply, Value, pr_watch};
use super::{Error, Registry, Target, TimeTrigger, next_time};
use serde::Serialize;
use zaino_protocol::{Heartbeat, HeartbeatId};
pub(super) async fn load_registry(path: &std::path::Path, now: i64) -> anyhow::Result<Registry> {
    let mut registry: Registry = match tokio::fs::symlink_metadata(path).await {
        Ok(meta) if meta.is_file() => serde_json::from_slice(&tokio::fs::read(path).await?)?,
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
            .validate()
            .map_err(|_| anyhow::anyhow!("invalid trigger"))?;
        anyhow::ensure!(
            ids.insert(entry.item.id.clone()) && entry.item.id.parse::<u64>()? <= registry.last_id
        );
        anyhow::ensure!(matches!(entry.item.config, Target::Watch { .. }) == entry.watch.is_some());
        if let Some(state) = &entry.watch {
            anyhow::ensure!(state.pending.len() <= super::MAX_PROMPT);
        }
        if let Some(rule @ TimeTrigger::Cron(_)) = entry.item.config.trigger() {
            next_time(rule, now).map_err(|_| anyhow::anyhow!("invalid cron"))?;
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
        Target::Session(config.clone()).validate()?;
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
        let item = self.create(
            Target::Session(config),
            target,
            created_by,
            now,
            &std::collections::HashSet::new(),
        )?;
        self.budgets
            .entry(root.clone())
            .or_insert(super::SelfBudget {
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
    pub(super) fn mode(&self) -> Option<&str> {
        match self {
            Self::Watch { config, .. } => config.mode.as_deref(),
            Self::Session(c) => c.mode.as_deref(),
            Self::Schedule(c) => c.mode.as_deref(),
        }
    }

    pub(super) fn validate(&self) -> Result<(), Error> {
        zaino_protocol::heartbeat::validate_trigger_mode(self.mode())
            .map_err(Error::invalid_params)?;
        let prompt = match self {
            Self::Watch { config, .. } => return super::pr_watch::validate(config),
            Self::Session(c) => {
                if !(1..=1000).contains(&c.max_runs) || c.session_id.trim().is_empty() {
                    return Err(Error::invalid_params(
                        "Session and max_runs between 1 and 1000 required",
                    ));
                }
                &c.prompt
            }
            Self::Schedule(c) => {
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

impl Registry {
    fn check_capacity(&self, running: &std::collections::HashSet<String>) -> Result<(), Error> {
        if self
            .entries
            .iter()
            .filter(|e| {
                e.item.config.schedule()
                    && (e.active() || e.paused_for.is_some() || running.contains(&e.item.id))
            })
            .count()
            >= MAX_SCHEDULES
        {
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
        let item = Heartbeat {
            id: self.last_id.to_string(),
            config,
            next_run,
            runs: 0,
            pause_reason: None,
            created_by,
        };
        let result = encode(&item)?;
        self.entries.push(Entry {
            budget_root: None,
            watch,
            reset_target,
            paused_for: None,
            item,
            history: Vec::new(),
        });
        Ok(result)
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
                    .map(|e| &e.item)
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
                entry.paused_for = None;
                entry.item.pause_reason = Some("manual".into());
            }
            Method::PrWatchResume | Method::ScheduleResume | Method::HeartbeatResume => {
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
}
