use super::{
    Arc, Error, Handle, HeartbeatCreate, Method, Operation, Reply, Request, ScheduleCreate,
    SessionManager, Target, TimeTrigger, Value, oneshot,
};
use crate::server::handlers::parse_required_params;

impl Handle {
    pub(crate) async fn archive(&self, session: &str) -> anyhow::Result<()> {
        self.send(Operation::Archive(session.to_owned()))
            .await
            .map(|_| ())
            .map_err(|e| anyhow::anyhow!(e.message))
    }
    pub(in crate::server) async fn forward_results(
        self,
        sessions: Arc<SessionManager>,
        shutdown: super::CancellationToken,
    ) {
        sessions
            .forward_results(shutdown, async move |run, cancel| {
                self.result_mode(run, cancel).await
            })
            .await;
    }

    async fn result_mode(
        &self,
        run: &super::Run,
        cancel: std::sync::Weak<super::CancellationToken>,
    ) -> Option<String> {
        self.send(Operation::ResultMode(
            run.heartbeat.clone(),
            run.started_at.unwrap_or(run.scheduled_at),
            cancel,
        ))
        .await
        .ok()?
        .as_str()
        .filter(|id| Some(*id) == run.mode.as_deref())
        .map(str::to_owned)
    }

    pub(in crate::server) async fn request(&self, method: Method, params: Option<Value>) -> Reply {
        self.send(Operation::Request(method, params)).await
    }

    pub(in crate::server) async fn update(
        &self,
        sessions: &SessionManager,
        method: Method,
        params: Option<Value>,
    ) -> Reply {
        self.available()?;
        let zaino_protocol::TriggerUpdate { id, mut config }: zaino_protocol::TriggerUpdate<
            Target,
        > = parse_required_params(params)?;
        let reset = matches!(config.trigger(), Some(TimeTrigger::OnUsageLimitReset));
        let target = match (&config, method) {
            (Target::Schedule(c), Method::ScheduleUpdate) => {
                let harness = sessions.schedule_harness(c).await.ok_or_else(|| {
                    Error::invalid_params(
                        "expected a registered Workspace and a Role in the active Lineup",
                    )
                })?;
                reset.then_some(harness)
            }
            (Target::Session(c), Method::HeartbeatUpdate) if !reset && !c.session_id.is_empty() => {
                None
            }
            (Target::Session(HeartbeatCreate { session_id, .. }), Method::HeartbeatUpdate)
            | (
                Target::Watch {
                    config: zaino_protocol::PrWatchCreate { session_id, .. },
                    ..
                },
                Method::PrWatchUpdate,
            ) => {
                let session = sessions
                    .get(session_id)
                    .await
                    .map_err(|_| Error::invalid_params("unknown Session"))?;
                reset.then_some(session.harness)
            }
            _ => return Err(Error::invalid_params("wrong trigger kind")),
        };
        if method == Method::PrWatchUpdate {
            self.check_new_pr(&id, &mut config).await?;
        }
        self.send(Operation::Update(id, config, target)).await
    }

    /// A changed pull request must pass the checks of `create`.
    async fn check_new_pr(&self, id: &str, target: &mut Target) -> Result<(), Error> {
        let Target::Watch {
            config,
            initial_title,
            ..
        } = target
        else {
            return Ok(());
        };
        super::pr_watch::validate(config)?;
        let watches = self.request(Method::PrWatchList, None).await?;
        let unchanged = watches.as_array().into_iter().flatten().any(|watch| {
            watch["id"] == id
                && watch["config"]["repo"] == config.repo.as_str()
                && watch["config"]["number"] == config.number
        });
        if !unchanged {
            *initial_title = super::pr_watch::check_open(config).await?;
        }
        Ok(())
    }

    pub(in crate::server) async fn create_trigger(
        &self,
        sessions: &SessionManager,
        method: Method,
        params: Option<Value>,
        created_by: Option<String>,
    ) -> Reply {
        match method {
            Method::HeartbeatCreate => self.create(sessions, params, created_by).await,
            Method::ScheduleCreate => self.schedule(sessions, params, created_by).await,
            Method::PrWatchCreate => self.watch(sessions, params, created_by).await,
            _ => Err(Error::invalid_params("unknown trigger kind")),
        }
    }

    async fn create(
        &self,
        sessions: &SessionManager,
        params: Option<Value>,
        created_by: Option<String>,
    ) -> Reply {
        self.available()?;
        let config: HeartbeatCreate = parse_required_params(params)?;
        let target = if matches!(config.trigger, TimeTrigger::OnUsageLimitReset) {
            Some(
                sessions
                    .get(&config.session_id)
                    .await
                    .map_err(|_| Error::invalid_params("unknown Session"))?
                    .harness,
            )
        } else {
            None
        };
        self.send(Operation::Create(
            Target::Session(config),
            target,
            created_by,
        ))
        .await
    }

    pub(in crate::server) async fn create_self(
        &self,
        limit: u32,
        sessions: &SessionManager,
        caller: &zaino_protocol::SessionDto,
        mut args: Value,
    ) -> Reply {
        let fields = args
            .as_object_mut()
            .ok_or_else(|| Error::invalid_params("expected arguments"))?;
        if fields
            .insert("session_id".into(), Value::String(caller.id.clone()))
            .is_some()
        {
            return Err(Error::invalid_params("Session is implicit"));
        }
        fields
            .entry("max_runs")
            .or_insert(Value::from(limit.min(10)));
        let config: HeartbeatCreate = parse_required_params(Some(args))?;
        let target = matches!(config.trigger, TimeTrigger::OnUsageLimitReset)
            .then(|| caller.harness.clone());
        let root = sessions
            .session_root(&caller.id)
            .await
            .ok_or_else(|| Error::invalid_params("unknown Session tree"))?;
        self.send(Operation::CreateSelf(
            config,
            target,
            root,
            Some(format!("mcp:{}", caller.id)),
        ))
        .await
    }

    pub(in crate::server) async fn request_schedule(
        &self,
        caller: &zaino_protocol::SessionDto,
        mut input: Value,
        repo: String,
    ) -> Reply {
        self.available()?;
        let fields = input
            .as_object_mut()
            .ok_or_else(|| Error::invalid_params("Expected Schedule arguments"))?;
        if fields
            .insert(
                "workspace_id".into(),
                Value::String(caller.workspace_id.clone()),
            )
            .is_some()
        {
            return Err(Error::invalid_params("Workspace is implicit"));
        }
        let config: ScheduleCreate = parse_required_params(Some(input))?;
        self.send(Operation::StoreScheduleRequest(
            config,
            repo,
            caller.id.clone(),
        ))
        .await
    }

    pub(in crate::server) async fn delete_self(&self, caller: &str, args: &Value) -> Reply {
        let id = args["id"]
            .as_str()
            .filter(|_| args.as_object().is_some_and(|fields| fields.len() == 1))
            .ok_or_else(|| Error::invalid_params("Expected only a Heartbeat id"))?;
        self.send(Operation::DeleteSelf(caller.to_owned(), id.to_owned()))
            .await
    }

    pub(in crate::server) async fn schedule(
        &self,
        sessions: &SessionManager,
        params: Option<Value>,
        created_by: Option<String>,
    ) -> Reply {
        self.available()?;
        let config: ScheduleCreate = parse_required_params(params)?;
        let harness = sessions.schedule_harness(&config).await.ok_or_else(|| {
            Error::invalid_params("expected a registered Workspace and a Role in the active Lineup")
        })?;
        let target = matches!(config.trigger, TimeTrigger::OnUsageLimitReset).then_some(harness);
        self.send(Operation::Create(
            Target::Schedule(config),
            target,
            created_by,
        ))
        .await
    }

    async fn watch(
        &self,
        sessions: &SessionManager,
        params: Option<Value>,
        created_by: Option<String>,
    ) -> Reply {
        self.available()?;
        let config: zaino_protocol::PrWatchCreate = parse_required_params(params)?;
        super::pr_watch::validate(&config)?;
        sessions
            .get(&config.session_id)
            .await
            .map_err(|_| Error::invalid_params("unknown Session"))?;
        let initial_title = super::pr_watch::check_open(&config).await?;
        self.send(Operation::Create(
            Target::Watch {
                config,
                prompt: String::new(),
                initial_title,
            },
            None,
            created_by,
        ))
        .await
    }

    fn available(&self) -> Result<(), Error> {
        if self.0.is_closed() {
            return Err(Error::internal_error(
                "Triggers disabled. Check heartbeats.json and restart the Daemon",
            ));
        }
        Ok(())
    }
    async fn send(&self, operation: Operation) -> Reply {
        let unavailable = || {
            Error::internal_error("Triggers disabled. Check heartbeats.json and restart the Daemon")
        };
        let (reply, rx) = oneshot::channel();
        self.0
            .send(Request { operation, reply })
            .await
            .map_err(|_| unavailable())?;
        rx.await.map_err(|_| unavailable())?
    }
}
