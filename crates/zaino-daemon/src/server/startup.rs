use super::{
    Arc, Duration, HarnessRegistry, HeadSource, Instant, MAX_CONCURRENT_CONNECTIONS, Notifier,
    Semaphore, ServeConfig, ServeHandle, ServerError, ServerState, SessionManager, SocketAddr,
    TcpListener, WorkspaceManager, accept_with_retry, container_paths, handle_connection, handlers,
    head_watcher, orchestration, publish_token, spawn_watcher,
};

async fn accept_connections(
    listener: &TcpListener,
    local_addr: SocketAddr,
    state: &ServerState,
    shutdown: &tokio_util::sync::CancellationToken,
    conn_semaphore: &Arc<Semaphore>,
    conn_tasks: &mut tokio::task::JoinSet<()>,
    timeouts: (Duration, Duration),
) {
    let (ping_interval, read_timeout) = timeouts;
    loop {
        while let Some(res) = conn_tasks.try_join_next() {
            if let Err(err) = res {
                tracing::debug!(?err, "connection task ended with join error");
            }
        }

        let permit = tokio::select! {
            () = shutdown.cancelled() => break,
            permit = conn_semaphore.clone().acquire_owned() => match permit {
                Ok(p) => p,
                Err(_) => break,
            }
        };

        let Some((stream, _peer)) = accept_with_retry(listener, shutdown).await else {
            drop(permit);
            break;
        };
        let conn_state = state.clone();
        let conn_shutdown = shutdown.child_token();
        conn_tasks.spawn(async move {
            let _permit = permit;
            handle_connection(
                stream,
                local_addr,
                conn_state,
                conn_shutdown,
                ping_interval,
                read_timeout,
            )
            .await;
        });
    }

    // Wait for connection tasks, active ACP sessions, and watcher to finish cleanly.
    while conn_tasks.join_next().await.is_some() {}
}

fn remove_token(
    cleanup_path: std::path::PathBuf,
    token_lock: std::fs::File,
) -> Result<(), ServerError> {
    let result = match std::fs::remove_file(&cleanup_path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(ServerError::RemoveToken {
            path: cleanup_path,
            source,
        }),
    };
    drop(token_lock);
    result
}

async fn bind_listener(addr: SocketAddr) -> Result<(TcpListener, SocketAddr), ServerError> {
    let mcp = TcpListener::bind(addr)
        .await
        .map_err(|source| ServerError::Bind { addr, source })?;
    let endpoint = mcp
        .local_addr()
        .map_err(|source| ServerError::Bind { addr, source })?;
    Ok((mcp, endpoint))
}

fn load_workspaces(config: &ServeConfig) -> Result<Arc<WorkspaceManager>, ServerError> {
    WorkspaceManager::load_or_new(config.paths.data_dir())
        .map(Arc::new)
        .map_err(|err| ServerError::StateLoad(err.to_string()))
}

pub(super) async fn start_with_github(
    config: ServeConfig,
    ping_interval: Duration,
    read_timeout: Duration,
    reader: Option<crate::session::github::ReaderConfig>,
    heads: HeadSource,
    head_intervals: head_watcher::HeadIntervals,
    clock: impl super::heartbeat::Clock,
) -> Result<ServeHandle, ServerError> {
    let started = Instant::now();
    let container_paths = container_paths()?.map(Arc::new);
    let (listener, local_addr) = bind_listener(config.bind_addr).await?;
    let (mcp, endpoint) = bind_listener(SocketAddr::from(([127, 0, 0, 1], 0))).await?;
    let bind_done = started.elapsed();
    let (auth, token_lock) = publish_token(&config.paths).await?;
    let token_done = started.elapsed();
    let token_path = config.paths.auth_token_path();
    let cleanup_path = token_path.clone();

    let notif_tx = Notifier::default();
    #[cfg(test)]
    let agent_notifications = notif_tx.clone();
    let harnesses = Arc::new(HarnessRegistry::with_builtins());
    let workspaces = load_workspaces(&config)?;
    let workspaces_done = started.elapsed();
    let usage = Arc::new(crate::usage::UsageManager::new(
        config.paths.clone(),
        notif_tx.clone(),
    ));
    let sessions = start_sessions(
        endpoint,
        &config,
        &notif_tx,
        &harnesses,
        &workspaces,
        &usage,
    )?;
    let (heartbeats, heartbeat_task) = super::heartbeat::start(
        clock,
        config.paths.programs().triggers,
        config.paths.data_dir().join("heartbeats.json"),
        usage.clone(),
        sessions.clone(),
        notif_tx.clone(),
        config.shutdown.clone(),
    )
    .await
    .map_err(|e| ServerError::StateLoad(e.to_string()))?;
    let sessions_new_done = started.elapsed();
    let run_shutdown = config.shutdown.clone();
    let load_started = Instant::now();
    // Listeners and tasks start before the load ends. Session requests wait on the
    // load gate; initialize and unrelated reads can answer at once.
    let session_load = {
        let sessions = Arc::clone(&sessions);
        tokio::spawn(async move { sessions.load_persisted().await })
    };
    let workspace_jobs = Arc::new(handlers::workspace::WorkspaceJobs::default());
    let mut usage_tasks = usage.start_pollers(&run_shutdown);
    #[cfg(feature = "test-support")]
    let test_usage = Arc::clone(&usage);
    let connections = super::Connections::default();
    let state = ServerState {
        heartbeats,
        relay_peer: None,
        connections: connections.clone(),
        completions: handlers::completion::Completions::default(),
        uploads: Arc::default(),
        orchestration: Arc::default(),
        container_paths,
        workspace_jobs: Arc::clone(&workspace_jobs),
        auth,
        paths: config.paths.clone(),
        env_role: config.env_role.clone(),
        notifications: notif_tx.clone(),
        shutdown: run_shutdown.clone(),
        rtk_probes: Arc::default(),
        mutation_lock: Arc::new(tokio::sync::Mutex::new(())),
        workspaces,
        sessions: Arc::clone(&sessions),
        usage,
    };

    let watchers = start_watchers(&state, heads, head_intervals).await;
    let shutdown = run_shutdown.clone();
    let conn_semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_CONNECTIONS));

    let agent_server = tokio::spawn(orchestration::serve(mcp, endpoint, state.clone()));
    #[cfg(test)]
    let (agent_task, relay_state) = (agent_server.abort_handle(), state.clone());
    let task = tokio::spawn(async move {
        let github = reader.map(|config| {
            let sessions = Arc::clone(&sessions);
            let stop = shutdown.clone();
            tokio::spawn(async move { sessions.read_tickets(config, stop).await })
        });
        let triggers = state.heartbeats.clone();
        let delivery = tokio::spawn(triggers.forward_results(sessions.clone(), shutdown.clone()));
        let mut conn_tasks = tokio::task::JoinSet::new();
        super::relay::spawn(&state, &mut conn_tasks);
        accept_connections(
            &listener,
            local_addr,
            &state,
            &shutdown,
            &conn_semaphore,
            &mut conn_tasks,
            (ping_interval, read_timeout),
        )
        .await;
        heartbeat_task.await.map_err(ServerError::Task)?;
        workspace_jobs.shutdown().await;
        let agent_result = agent_server
            .await
            .inspect_err(|err| tracing::error!(task = %err.id(), "MCP server task failed"));
        drop(delivery.await);
        if let Some(worker) = github {
            worker.await.map_err(ServerError::Task)?;
        }
        sessions.shutdown_all().await;
        while usage_tasks.join_next().await.is_some() {}
        watchers.join().await;
        tokio::task::spawn_blocking(move || remove_token(cleanup_path, token_lock))
            .await
            .map_err(ServerError::Task)??;
        agent_result.map_err(ServerError::Task)
    });
    let tasks_done = started.elapsed();
    let load_result = match session_load.await {
        Ok(result) => result,
        Err(error) => Err(std::io::Error::other(error)),
    };
    if let Err(error) = load_result {
        run_shutdown.cancel();
        drop(task.await);
        return Err(ServerError::StateLoad(error.to_string()));
    }
    let load_done = Instant::now();
    let millis = |duration: Duration| duration.as_secs_f64() * 1000.0;
    tracing::debug!(
        bind_ms = millis(bind_done),
        token_ms = millis(token_done.saturating_sub(bind_done)),
        workspaces_ms = millis(workspaces_done.saturating_sub(token_done)),
        sessions_init_ms = millis(sessions_new_done.saturating_sub(workspaces_done)),
        tasks_ms = millis(tasks_done.saturating_sub(sessions_new_done)),
        session_load_ms = millis(load_done.saturating_duration_since(load_started)),
        total_ms = millis(load_done.saturating_duration_since(started)),
        "Daemon start phases"
    );

    Ok(ServeHandle {
        #[cfg(test)]
        relay_state,
        connections,
        local_addr,
        token_path,
        shutdown: config.shutdown,
        #[cfg(feature = "test-support")]
        harnesses,
        #[cfg(feature = "test-support")]
        test_usage,
        #[cfg(test)]
        agent_task,
        #[cfg(test)]
        notifications: agent_notifications,
        task,
    })
}

struct Watchers {
    head_task: tokio::task::JoinHandle<()>,
    watcher_task: tokio::task::JoinHandle<()>,
}
impl Watchers {
    async fn join(self) {
        let Self {
            head_task,
            watcher_task,
        } = self;
        if let Err(err) = head_task.await {
            tracing::debug!(?err, "Git HEAD watcher ended with join error");
        }
        if let Err(err) = watcher_task.await {
            tracing::debug!(?err, "watcher task ended with join error");
        }
    }
}

async fn start_watchers(
    state: &ServerState,
    heads: HeadSource,
    head_intervals: head_watcher::HeadIntervals,
) -> Watchers {
    let head_task = head_watcher::spawn(
        Arc::clone(&state.workspaces),
        state.paths.programs().clone(),
        state.notifications.clone(),
        state.shutdown.clone(),
        heads,
        head_intervals,
    );
    let watcher_task = spawn_watcher(
        state.paths.clone(),
        state.notifications.clone(),
        state.shutdown.clone(),
    )
    .await;
    Watchers {
        head_task,
        watcher_task,
    }
}

fn start_sessions(
    endpoint: SocketAddr,
    config: &ServeConfig,
    notif_tx: &Notifier,
    harnesses: &Arc<HarnessRegistry>,
    workspaces: &Arc<WorkspaceManager>,
    usage: &Arc<crate::usage::UsageManager>,
) -> Result<Arc<SessionManager>, ServerError> {
    let sessions = Arc::new(
        SessionManager::new(
            endpoint,
            config.paths.clone(),
            config.env_role.clone(),
            notif_tx.clone(),
            Arc::clone(harnesses),
            Arc::clone(workspaces),
            Arc::clone(usage),
        )
        .map_err(|err| ServerError::StateLoad(err.to_string()))?,
    );
    Ok(sessions)
}
