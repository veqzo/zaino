use super::{Error, Registry, Target, TimeTrigger, next_time};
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
        entry
            .item
            .config
            .validate()
            .map_err(|_| anyhow::anyhow!("invalid trigger"))?;
        anyhow::ensure!(
            ids.insert(entry.item.id.clone()) && entry.item.id.parse::<u64>()? <= registry.last_id
        );
        if matches!(entry.item.config.trigger(), TimeTrigger::Cron(_)) {
            next_time(entry.item.config.trigger(), now)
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
        if entry.item.next_run.is_some_and(|at| at <= now)
            || (entry.item.next_run.is_none()
                && matches!(entry.item.config.trigger(), TimeTrigger::Cron(_)))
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
        target: Option<String>,
        now: i64,
    ) -> super::Reply {
        Target::Session(config.clone()).validate()?;
        let session = config.session_id.clone();
        let remaining = if let Some(budget) = self.budgets.get(&session) {
            if self
                .entries
                .iter()
                .any(|entry| entry.item.id == budget.heartbeat_id)
            {
                return Err(Error::invalid_params(
                    "delete existing self-Heartbeat first",
                ));
            }
            if budget.remaining == 0 {
                return Err(Error::invalid_params("self-Heartbeat run cap reached"));
            }
            budget.remaining
        } else {
            config.max_runs
        };
        config.max_runs = config.max_runs.min(remaining);
        let item = self.create(Target::Session(config), target, now)?;
        self.budgets.insert(
            session,
            super::SelfBudget {
                heartbeat_id: self.last_id.to_string(),
                remaining,
            },
        );
        Ok(item)
    }
}

impl Target {
    pub(super) fn validate(&self) -> Result<(), Error> {
        let prompt = match self {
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
        if prompt.trim().is_empty() || prompt.len() > 32 * 1024 {
            return Err(Error::invalid_params(
                "Expected a nonempty prompt of at most 32 KiB",
            ));
        }
        Ok(())
    }
}
