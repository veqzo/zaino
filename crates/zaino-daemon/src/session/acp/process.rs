use super::*;

const REAP_TIMEOUT: Duration = Duration::from_secs(2);

impl AcpProcess {
    pub(super) fn new(child: Child) -> Self {
        #[cfg(unix)]
        let pid = child.id();
        Self {
            reaper: tokio::sync::Mutex::new(None),
            state: Arc::new(StdMutex::new(AcpProcessState {
                child: Some(child),
                #[cfg(unix)]
                reaped: false,
            })),
            #[cfg(unix)]
            pid,
        }
    }

    pub(super) fn take_child(&self) -> Option<Child> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .child
            .take()
    }

    /// Waits for the leader and reaps it.
    pub(super) async fn wait_leader(&self) -> Option<ExitStatus> {
        self.join_reaper(false).await
    }

    async fn join_reaper(&self, kill: bool) -> Option<ExitStatus> {
        // Keep the handle if a caller drops its wait, so cancellation can still join it.
        let mut reaper = self.reaper.lock().await;
        if reaper.is_none() {
            *reaper = Some(self.spawn_reaper(self.take_child()?, kill));
        }
        let result = reaper.as_mut()?.await;
        *reaper = None;
        match result {
            Ok(Ok(status)) => Some(status),
            Ok(Err(err)) => {
                tracing::debug!(error = %err, "failed to wait on ACP child");
                None
            }
            Err(err) => {
                tracing::debug!(error = %err, "ACP wait task failed");
                None
            }
        }
    }

    fn spawn_reaper(&self, mut child: Child, kill: bool) -> Reaper {
        if kill && let Err(err) = child.kill() {
            tracing::debug!(?err, "failed to kill ACP child");
        }
        let state = Arc::clone(&self.state);
        #[cfg(any(
            windows,
            target_os = "linux",
            target_os = "android",
            target_os = "freebsd"
        ))]
        let waiter = tokio::task::spawn_blocking(move || reap(&mut child, &state));
        // A task, so a dropped caller does not lose the unreaped child.
        #[cfg(all(
            unix,
            not(any(target_os = "linux", target_os = "android", target_os = "freebsd"))
        ))]
        let waiter = tokio::spawn(reap_on_sigchld(child, state));
        waiter
    }

    #[cfg(unix)]
    pub(super) fn kill_process_group(&self) {
        let Ok(raw_pid) = i32::try_from(self.pid) else {
            return;
        };
        if raw_pid <= 0 {
            return;
        }
        // Hold the state lock across the check and signal so a concurrent reap
        // cannot free the PID between them.
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.reaped {
            return;
        }
        if let Err(err) = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(-raw_pid),
            nix::sys::signal::Signal::SIGKILL,
        ) {
            tracing::debug!(?err, "failed to kill ACP process group");
        }
    }
}

/// Waits for the leader. It reaps and sets the reaped flag under one lock, so no
/// group signal can reach a reused PID.
///
/// Without `waitid` (macOS) the lock is held while the leader still runs, so call
/// this there only for a killed leader.
#[cfg(unix)]
fn reap(child: &mut Child, state: &StdMutex<AcpProcessState>) -> std::io::Result<ExitStatus> {
    #[cfg(any(target_os = "linux", target_os = "android", target_os = "freebsd"))]
    wait_without_reaping(child);
    let mut state = state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let result = child.wait();
    // After an error the PID can be gone, so signals stop too.
    state.reaped = true;
    result
}

/// Blocks until the leader exits and keeps its PID taken.
#[cfg(any(target_os = "linux", target_os = "android", target_os = "freebsd"))]
fn wait_without_reaping(child: &Child) {
    use nix::sys::wait::{Id, WaitPidFlag, waitid};
    let Ok(pid) = i32::try_from(child.id()) else {
        return;
    };
    let pid = nix::unistd::Pid::from_raw(pid);
    let flags = WaitPidFlag::WEXITED | WaitPidFlag::WNOWAIT;
    // Other errors mean there is nothing to wait for. The reap reports them.
    while waitid(Id::Pid(pid), flags) == Err(nix::errno::Errno::EINTR) {}
}

/// Reaps the leader after a `SIGCHLD`, for systems without `waitid`.
#[cfg(all(
    unix,
    any(
        test,
        not(any(target_os = "linux", target_os = "android", target_os = "freebsd"))
    )
))]
pub(super) async fn reap_on_sigchld(
    mut child: Child,
    state: Arc<StdMutex<AcpProcessState>>,
) -> std::io::Result<ExitStatus> {
    use tokio::signal::unix::{SignalKind, signal};
    // Listen before the first check, so no exit is missed.
    let mut exits = signal(SignalKind::child())?;
    loop {
        {
            let mut state = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let result = child.try_wait();
            state.reaped = !matches!(result, Ok(None));
            if let Some(status) = result? {
                return Ok(status);
            }
        }
        if exits.recv().await.is_none() {
            return Err(std::io::Error::other("SIGCHLD stream closed"));
        }
    }
}

/// Windows stops the process tree with the Job Object, not with a PID.
#[cfg(not(unix))]
fn reap(child: &mut Child, _state: &StdMutex<AcpProcessState>) -> std::io::Result<ExitStatus> {
    child.wait()
}

fn respond_to_request(
    request: AcpRequest,
    reader_pending: &SharedPendingResponses,
    in_tx: &mpsc::UnboundedSender<AcpIncoming>,
) {
    let AcpRequest {
        method,
        params,
        reply,
    } = request;
    if method == "session/request_permission" {
        handle_permission_request(&method, params, reply, reader_pending, in_tx);
    } else {
        reject_unknown_request(&method, reply);
    }
}

fn handle_permission_request(
    method: &str,
    params: Value,
    reply: AcpReply,
    reader_pending: &SharedPendingResponses,
    in_tx: &mpsc::UnboundedSender<AcpIncoming>,
) {
    if let Err(detail) = validate_permission_request(&params) {
        reject_invalid_request(method, detail, reply);
        return;
    }
    let in_turn = reader_pending
        .lock()
        .is_ok_and(|pending| pending.any_method("session/prompt"));
    let message = AcpIncoming::PermissionRequest {
        reply,
        params,
        in_turn,
    };
    if let Err(err) = in_tx.send(message)
        && let AcpIncoming::PermissionRequest { reply, .. } = err.0
    {
        reply_error_logged(
            reply,
            -32603,
            "Internal error",
            "failed to answer undelivered ACP request",
        );
    }
}

fn reject_invalid_request(method: &str, detail: &'static str, reply: AcpReply) {
    tracing::debug!(method = %method, detail, "rejecting invalid ACP request");
    reply_error_logged(
        reply,
        -32602,
        "Invalid params",
        "failed to reject invalid ACP request",
    );
}

fn reject_unknown_request(method: &str, reply: AcpReply) {
    tracing::debug!(method = %method, "rejecting unknown ACP request");
    reply_error_logged(
        reply,
        -32601,
        "Method not found",
        "failed to reject unknown ACP request",
    );
}

fn reply_error_logged(reply: AcpReply, code: i64, message: &str, log_message: &str) {
    if let Err(err) = reply.error(code, message) {
        tracing::debug!(?err, "{log_message}");
    }
}

fn forward_notification(
    notification: AcpNotification,
    harness: Option<Harness>,
    reader_pending: &SharedPendingResponses,
    in_tx: &mpsc::UnboundedSender<AcpIncoming>,
) {
    let AcpNotification { method, mut params } = notification;
    if method == "session/update" {
        // The Daemon already replays history from its event log. Bound
        // ACP replay by the response on this same ordered stdout stream.
        if matches!(
            params["update"]["sessionUpdate"].as_str(),
            Some(
                "user_message_chunk"
                    | "agent_message_chunk"
                    | "agent_thought_chunk"
                    | "tool_call"
                    | "tool_call_update"
                    | "plan"
            )
        ) && reader_pending
            .lock()
            .is_ok_and(|pending| pending.any_method("session/load"))
        {
            return;
        }
        if let Some(harness) = harness
            && let Some(update) = params.get_mut("update")
        {
            harness.normalize_acp_update(update);
        }
        drop(in_tx.send(AcpIncoming::Update(params)));
    } else {
        tracing::debug!(method = %method, "ignoring unknown ACP notification");
    }
}

fn resolve_response(
    response: AcpResponse,
    harness: Option<Harness>,
    reader_pending: &SharedPendingResponses,
    in_tx: &mpsc::UnboundedSender<AcpIncoming>,
    secrets: Option<&zaino_config::SecretMap>,
    launch: &zaino_config::SecretMap,
) {
    let AcpResponse { id, payload } = response;
    if let Some(resp_id) = id
        && let Ok(mut guard) = reader_pending.lock()
        && let PendingResponses::Open(requests) = &mut *guard
        && let Some(PendingResponse {
            reply, selection, ..
        }) = requests.remove(&resp_id)
    {
        if let Some(err_obj) = payload.get("error") {
            let code = err_obj
                .get("code")
                .and_then(Value::as_i64)
                .unwrap_or(-32603);
            let message = public_error_message(
                err_obj
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("ACP error"),
                &err_obj["data"],
                secrets,
                launch,
            );
            let message = harness
                .and_then(|harness| harness.auth_error_message(code, &message))
                .map_or(message, str::to_owned);
            let limit = harness
                .and_then(|harness| harness.limit_signal(code, &err_obj["data"]))
                .map(Box::new);
            drop(reply.send(Err(RejectedRequest {
                code,
                message,
                limit,
            })));
        } else {
            send_result(&payload, selection, reply, in_tx);
        }
    }
}

fn send_result(
    payload: &Value,
    selection: Option<SelectionChange>,
    reply: oneshot::Sender<Result<Value, RejectedRequest>>,
    in_tx: &mpsc::UnboundedSender<AcpIncoming>,
) {
    let result = payload.get("result").cloned().unwrap_or(Value::Null);
    if let Some(mut selection) = selection {
        if let SelectionUpdate::ConfigOptions(options) = &mut selection.update {
            *options = result["configOptions"].clone();
            if !options.is_array() {
                drop(reply.send(Err(RejectedRequest {
                    code: -32603,
                    message: "missing ACP configOptions".into(),
                    limit: None,
                })));
                return;
            }
        }
        drop(in_tx.send(AcpIncoming::SelectionChanged(selection)));
    }
    drop(reply.send(Ok(result)));
}

enum InputLine {
    Text(String),
    Skip,
    Stop,
}

fn classify_line(
    event: lines::Line,
    reader_pending: &SharedPendingResponses,
    reply_outbound: &mpsc::UnboundedSender<String>,
) -> InputLine {
    match event {
        lines::Line::Text(line) => InputLine::Text(line),
        lines::Line::InvalidUtf8 { bytes } => {
            tracing::warn!(bytes, "skipping invalid UTF-8 line from ACP agent");
            InputLine::Skip
        }
        lines::Line::TooLong { frame, bytes } => {
            if settle_oversized_line(frame, bytes, reader_pending, reply_outbound) {
                InputLine::Stop
            } else {
                InputLine::Skip
            }
        }
    }
}

fn decode_frame(
    line: &str,
    input_limit: Option<usize>,
    reply_outbound: &mpsc::UnboundedSender<String>,
) -> Option<AcpFrame> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
        tracing::debug!("ignoring non-JSON line from ACP agent");
        return None;
    };
    let Some(frame) = parse_frame(msg, input_limit, reply_outbound) else {
        tracing::debug!("ignoring non-object JSON-RPC message from ACP agent");
        return None;
    };
    Some(frame)
}

impl AcpClient {
    /// Spawns the ACP subprocess described by `spec` in `cwd` and starts its stdio pumps.
    pub(crate) fn spawn(
        spec: &AcpLaunchSpec,
        cwd: &Path,
        secrets: Option<zaino_config::SecretMap>,
        authorization: Option<&str>,
        harness: Option<Harness>,
    ) -> Result<(Self, mpsc::UnboundedReceiver<AcpIncoming>), AcpError> {
        // Resolve command scripts ourselves: Windows lookup uses PATHEXT, and `Command`
        // runs a resolved `.cmd`/`.bat` through `cmd.exe` with its batch-safe quoting.
        // Arguments stay in `Command::args`; never assemble a shell command line here.
        let program = resolve_program_in_env(&spec.program, &spec.env);
        let executable = program.as_deref().unwrap_or(spec.program.as_path());
        #[cfg(windows)]
        check_windows_command(executable, &spec.args)?;
        let mut cmd = crate::arena::child(executable);
        cmd.args(&spec.args)
            .current_dir(cwd)
            .envs(&spec.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for var in &spec.remove_env {
            cmd.env_remove(var);
        }
        cmd.env_remove("ZAINO_RELAY_TOKEN");
        crate::arena::restore(&mut cmd);

        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            cmd.process_group(0);
        }

        // On Windows the Harness process joins a kill-on-close Job Object before it can
        // run, so Archive and Daemon death stop every descendant process it starts.
        #[cfg(windows)]
        let (mut child, job) = {
            use std::os::windows::io::AsRawHandle as _;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            let program = spec.program.display().to_string();
            let job =
                crate::windows_job::create_kill_on_close().map_err(|source| AcpError::Spawn {
                    program: program.clone(),
                    source,
                })?;
            crate::windows_job::spawn_with_flags(
                &mut cmd,
                job,
                CREATE_NEW_PROCESS_GROUP,
                |job, child| job.assign_process(child.as_raw_handle() as isize),
            )
            .map_err(|source| AcpError::Spawn { program, source })?
        };
        #[cfg(not(windows))]
        let mut child = cmd.spawn().map_err(|source| AcpError::Spawn {
            program: spec.program.display().to_string(),
            source,
        })?;

        let stdin = child.stdin.take().ok_or(AcpError::MissingPipe)?;
        let stdout = child.stdout.take().ok_or(AcpError::MissingPipe)?;
        let stdin =
            tokio::process::ChildStdin::from_std(stdin).map_err(|source| AcpError::Spawn {
                program: spec.program.display().to_string(),
                source,
            })?;
        let stdout =
            tokio::process::ChildStdout::from_std(stdout).map_err(|source| AcpError::Spawn {
                program: spec.program.display().to_string(),
                source,
            })?;
        let stderr = child.stderr.take().ok_or(AcpError::MissingPipe)?;
        let process = AcpProcess::new(child);
        // Keep overrides separate so shadowed config values remain protected.
        let mut launch = zaino_config::SecretMap::from_map(spec.env.clone());
        if let Some(token) = authorization
            .and_then(|auth| auth.strip_prefix("Bearer "))
            .filter(|token| !token.is_empty())
        {
            launch.insert_env("ZAINO_SESSION_MCP_TOKEN".to_owned(), token.to_owned());
        }
        let stderr = stderr::Tail::start(stderr, secrets.clone(), launch.clone());

        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
        tokio::spawn(async move {
            let mut stdin = stdin;
            while let Some(line) = out_rx.recv().await {
                if stdin.write_all(line.as_bytes()).await.is_err()
                    || stdin.write_all(b"\n").await.is_err()
                    || stdin.flush().await.is_err()
                {
                    break;
                }
            }
        });

        let pending: SharedPendingResponses =
            Arc::new(StdMutex::new(PendingResponses::Open(HashMap::new())));
        let (in_tx, in_rx) = mpsc::unbounded_channel::<AcpIncoming>();
        let incoming = in_tx.clone();
        let reader_pending = Arc::clone(&pending);

        let input_limit = harness.and_then(Harness::acp_input_limit);
        let reply_outbound = out_tx.clone();
        tokio::spawn(async move {
            let mut lines = lines::Lines::new(BufReader::new(stdout));
            while let Ok(Some(event)) = lines.next_event().await {
                let line = match classify_line(event, &reader_pending, &reply_outbound) {
                    InputLine::Text(line) => line,
                    InputLine::Skip => continue,
                    InputLine::Stop => break,
                };
                let Some(frame) = decode_frame(&line, input_limit, &reply_outbound) else {
                    continue;
                };
                match frame {
                    AcpFrame::Request(request) => {
                        respond_to_request(request, &reader_pending, &in_tx);
                    }
                    AcpFrame::Notification(notification) => {
                        forward_notification(notification, harness, &reader_pending, &in_tx);
                    }
                    AcpFrame::Response(response) => resolve_response(
                        response,
                        harness,
                        &reader_pending,
                        &in_tx,
                        secrets.as_ref(),
                        &launch,
                    ),
                }
            }

            {
                let mut guard = reader_pending
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                *guard = PendingResponses::Closed;
            }
            drop(in_tx.send(AcpIncoming::Exited));
        });

        Ok((
            Self {
                steering: std::sync::OnceLock::new(),
                next_id: AtomicI64::new(1),
                prompt_images: std::sync::atomic::AtomicBool::new(false),
                input_limit,
                outbound: out_tx,
                pending,
                incoming,
                process,
                stderr,
                #[cfg(windows)]
                job: StdMutex::new(Some(job)),
            },
            in_rx,
        ))
    }

    /// Closes the Windows Job Object, terminating every process the Session started.
    #[cfg(windows)]
    fn close_job(&self) {
        let job = self
            .job
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        drop(job);
    }

    /// Waits for the child process to exit (reaping it).
    ///
    /// On Unix a Harness that exits by itself leaves its background process
    /// group alive, as before. Only [`Self::kill_and_reap`] (Archive, Daemon
    /// shutdown or failed start) or dropping an unreaped client signals it. On
    /// Windows closing the Job Object after the leader exits also stops leftover
    /// descendants.
    pub(crate) async fn wait_exit(&self) -> (Option<ExitStatus>, String) {
        let wait = self.process.wait_leader();
        tokio::pin!(wait);
        let deadline = tokio::time::sleep(STDOUT_CLOSE_GRACE);
        tokio::pin!(deadline);
        let status = tokio::select! {
            status = wait.as_mut() => status,
            () = deadline.as_mut() => {
                tracing::warn!(
                    grace_ms = STDOUT_CLOSE_GRACE.as_millis(),
                    "ACP stdout closed while the process kept running; stopping it"
                );
                #[cfg(unix)]
                self.process.kill_process_group();
                #[cfg(windows)]
                self.close_job();
                wait.await
            }
        };
        #[cfg(windows)]
        self.close_job();
        let tail = if status.is_some_and(|s| !s.success()) {
            self.finish_stderr().await
        } else {
            String::new()
        };
        (status, tail)
    }

    /// Collects the redacted tail once, after the process stops.
    pub(crate) async fn finish_stderr(&self) -> String {
        self.stderr.finish().await
    }

    /// Stops the process tree and leaves a slow reaper available for a later join.
    pub(crate) async fn kill_and_reap(&self) -> Option<ExitStatus> {
        // Closing the job first terminates every descendant the Session started,
        // including when the direct child was already reaped.
        #[cfg(windows)]
        self.close_job();
        #[cfg(unix)]
        self.process.kill_process_group();
        if let Ok(status) = tokio::time::timeout(REAP_TIMEOUT, self.process.join_reaper(true)).await
        {
            status
        } else {
            tracing::warn!(
                timeout_ms = REAP_TIMEOUT.as_millis(),
                "ACP cancellation timed out waiting for the child reaper"
            );
            None
        }
    }
}

impl Drop for AcpClient {
    fn drop(&mut self) {
        #[cfg(windows)]
        self.close_job();
        #[cfg(unix)]
        self.process.kill_process_group();
        let Some(mut child) = self.process.take_child() else {
            return;
        };
        if let Err(err) = child.kill() {
            tracing::debug!(?err, "failed to kill ACP child on drop");
        }
        if let Err(err) = reap(&mut child, &self.process.state) {
            tracing::debug!(?err, "failed to reap ACP child on drop");
        }
    }
}
