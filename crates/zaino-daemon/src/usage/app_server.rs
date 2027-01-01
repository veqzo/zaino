use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
#[cfg(not(unix))]
use std::time::UNIX_EPOCH;

use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::Command;
use tokio::sync::watch;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use zaino_harness::{AppServerUsageReader, Harness, UsageErrorKind};

use super::poll_state::{Backoff, Fetch, PollAction, PollState};
use super::{MAX_REPLY_BYTES, READ_TIMEOUT, UsageManager, demanded};

impl UsageManager {
    pub(super) async fn run_app_server_poller(
        self: Arc<Self>,
        harness: Harness,
        reader: AppServerUsageReader,
        shutdown: CancellationToken,
    ) {
        let Some(program) = self
            .paths
            .programs()
            .resolve(harness, zaino_harness::ProgramPurpose::Usage)
        else {
            return;
        };
        let settings = self.paths.programs().usage(harness.as_str());
        let seconds = settings
            .and_then(|entry| entry.poll_interval_seconds)
            .map_or(300, std::num::NonZeroU64::get)
            .min(86_400);
        let config = AppServerConfig {
            poll_interval: Duration::from_secs(seconds),
            read_timeout: READ_TIMEOUT,
        };
        self.run_app_server_loop(
            harness,
            program.command(),
            program.leading_args(),
            &reader,
            config,
            shutdown,
        )
        .await;
    }

    pub(super) async fn run_app_server_loop(
        self: Arc<Self>,
        harness: Harness,
        program: &std::ffi::OsStr,
        leading_args: &[std::ffi::OsString],
        reader: &AppServerUsageReader,
        config: AppServerConfig,
        shutdown: CancellationToken,
    ) {
        let mut demand = self.demand.subscribe();
        let mut wake = self.wake.subscribe();
        let mut state = PollState::new(config.poll_interval, reader.refusal_limit);
        let mut restart_backoff = Backoff::default();
        let mut restart_attempt: u64 = 0;
        let mut refusal_logged = false;
        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                () = demanded(&mut demand, true) => {}
            }
            apply_manual_refresh(&mut wake, &mut state);
            let login_digest = login_file_digest(reader, self.paths.home_dir());
            state.sync_login(login_digest);
            // Do not spawn while stopped by consecutive refusals.
            if state
                .refused
                .is_some_and(|(_, count)| count >= state.refusal_limit)
            {
                if wait_after_refusal(
                    &shutdown,
                    &mut demand,
                    &mut wake,
                    &mut state,
                    config.poll_interval,
                )
                .await
                {
                    continue;
                }
                break;
            }
            let Some(mut child) = spawn_app_server(
                program,
                leading_args,
                reader,
                self.paths.home_dir(),
                &mut refusal_logged,
            )
            .await
            else {
                let Some(wait_until) = self
                    .record_restart(harness, &mut restart_attempt, &mut restart_backoff)
                    .await
                else {
                    continue;
                };
                if !wait_restart_or_wake(wait_until, &shutdown, &mut demand, &mut wake, &mut state)
                    .await
                {
                    break;
                }
                continue;
            };
            let exit = self
                .drive_persistent_app_server(
                    harness,
                    &mut child,
                    reader,
                    config,
                    login_digest,
                    &mut state,
                    &mut demand,
                    &mut wake,
                    &shutdown,
                )
                .await;
            #[cfg(not(windows))]
            {
                drop(child.kill().await);
                drop(child.wait().await);
            }
            #[cfg(windows)]
            {
                drop(child.job);
                drop(tokio::task::spawn_blocking(move || child.process.wait()).await);
            }
            match exit {
                AppServerExit::Shutdown => break,
                AppServerExit::NoDemand | AppServerExit::RefusedStop => {
                    restart_backoff.reset(restart_attempt.wrapping_add(1));
                }
                AppServerExit::Exited { had_success } => {
                    if had_success {
                        restart_backoff.reset(restart_attempt.wrapping_add(1));
                    }
                    let Some(wait_until) = self
                        .record_restart(harness, &mut restart_attempt, &mut restart_backoff)
                        .await
                    else {
                        continue;
                    };
                    if !wait_restart_or_wake(
                        wait_until,
                        &shutdown,
                        &mut demand,
                        &mut wake,
                        &mut state,
                    )
                    .await
                    {
                        break;
                    }
                }
            }
        }
    }

    async fn record_restart(
        &self,
        harness: Harness,
        attempt: &mut u64,
        backoff: &mut Backoff,
    ) -> Option<Instant> {
        *attempt = attempt.wrapping_add(1);
        let revision = self.revision(harness).await;
        self.publish_failure(harness, revision).await;
        backoff.record(*attempt, None, Instant::now())
    }

    async fn handle_handshake(
        &self,
        harness: Harness,
        state: &mut PollState,
        login_digest: [u8; 32],
        handshake: Result<Fetch<()>, tokio::time::error::Elapsed>,
    ) -> Result<(), AppServerExit> {
        match handshake {
            Ok(Fetch::Read(())) => {}
            Ok(Fetch::Refused) => {
                if let PollAction::StartPass(pass) =
                    state.on_token(Some(login_digest), Instant::now())
                {
                    state.on_usage_outcome(
                        pass,
                        login_digest,
                        &Fetch::<()>::Refused,
                        Instant::now(),
                    );
                }
                let revision = self.revision(harness).await;
                self.publish_failure(harness, revision).await;
                return Err(
                    if state
                        .refused
                        .is_some_and(|(_, count)| count >= state.refusal_limit)
                    {
                        AppServerExit::RefusedStop
                    } else {
                        AppServerExit::Exited { had_success: false }
                    },
                );
            }
            Ok(Fetch::RateLimited(_) | Fetch::Failed) | Err(_) => {
                return Err(AppServerExit::Exited { had_success: false });
            }
        }
        Ok(())
    }

    async fn expire_request(
        &self,
        harness: Harness,
        state: &mut PollState,
        login_digest: [u8; 32],
        replies: &mut Replies,
    ) {
        if let Some((_, pass, _)) = replies.in_flight.take() {
            state.on_usage_outcome(pass, login_digest, &Fetch::<()>::Failed, Instant::now());
            let revision = self.revision(harness).await;
            self.publish_failure(harness, revision).await;
        }
    }
    #[expect(
        clippy::too_many_arguments,
        reason = "keeps persistent app-server connection state explicit without a wrapper struct"
    )]
    async fn drive_persistent_app_server(
        &self,
        harness: Harness,
        child: &mut AppServerChild,
        reader: &AppServerUsageReader,
        config: AppServerConfig,
        login_digest: [u8; 32],
        state: &mut PollState,
        demand: &mut watch::Receiver<usize>,
        wake: &mut watch::Receiver<u64>,
        shutdown: &CancellationToken,
    ) -> AppServerExit {
        // The leader remains unreaped until this future returns, so its PGID cannot be reused.
        #[cfg(unix)]
        let _group = child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .map(ProbeGroup);
        let (Some(mut stdin), Some(mut stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return AppServerExit::Exited { had_success: false };
        };
        let mut buffer = Vec::new();
        let handshake = tokio::select! {
            biased;
            () = shutdown.cancelled() => return AppServerExit::Shutdown,
            () = demanded(demand, false) => return AppServerExit::NoDemand,
            result = tokio::time::timeout(
                config.read_timeout,
                app_server_handshake(&mut stdin, &mut stdout, &mut buffer, reader),
            ) => result,
        };
        if let Err(exit) = self
            .handle_handshake(harness, state, login_digest, handshake)
            .await
        {
            return exit;
        }

        let mut next_id: i64 = 2;
        let mut replies = Replies::default();
        let mut chunk = [0_u8; 4096];

        // Respect a rate-limit pause after reconnect.
        if state
            .effective_deadline()
            .is_none_or(|at| Instant::now() >= at)
            && !try_start_request(
                &mut stdin,
                reader,
                &mut next_id,
                config,
                state,
                login_digest,
                &mut replies,
            )
            .await
        {
            return AppServerExit::Exited {
                had_success: replies.had_success,
            };
        }

        loop {
            let request_deadline = replies.in_flight.map(|(_, _, deadline)| deadline);
            let poll_deadline = replies
                .in_flight
                .is_none()
                .then(|| state.effective_deadline())
                .flatten();
            tokio::select! {
                biased;
                () = shutdown.cancelled() => return AppServerExit::Shutdown,
                () = demanded(demand, false) => return AppServerExit::NoDemand,
                result = wake.changed() => {
                    if result.is_ok() {
                        state.on_manual_refresh();
                        if replies.in_flight.is_none() && !try_start_request(
                            &mut stdin, reader, &mut next_id, config, state, login_digest, &mut replies,
                        ).await {
                            return AppServerExit::Exited { had_success: replies.had_success };
                        }
                    }
                }
                () = sleep_until_opt(request_deadline), if request_deadline.is_some() => {
                    self.expire_request(harness, state, login_digest, &mut replies).await;
                }
                () = sleep_until_opt(poll_deadline), if poll_deadline.is_some() => {
                    match state.on_token(Some(login_digest), Instant::now()) {
                        PollAction::StartPass(pass) => {
                            let Some(request) = send_usage_request(
                                &mut stdin, reader, &mut next_id, pass, config.read_timeout,
                            ).await else {
                                return AppServerExit::Exited { had_success: replies.had_success };
                            };
                            replies.in_flight = Some(request);
                        }
                        PollAction::Wait(_) | PollAction::ClearAndWait(_) => {
                            return AppServerExit::RefusedStop;
                        }
                    }
                }
                read = stdout.read(&mut chunk) => {
                    let Ok(read @ 1..) = read else {
                        return AppServerExit::Exited { had_success: replies.had_success };
                    };
                    buffer.extend_from_slice(&chunk[..read]);
                    if let Err(exit) = self.process_replies(
                        harness, reader, login_digest, state, &mut buffer, &mut replies,
                    ).await {
                        return exit;
                    }
                }
            }
        }
    }

    async fn record_reply_error(
        &self,
        harness: Harness,
        reader: &AppServerUsageReader,
        login_digest: [u8; 32],
        state: &mut PollState,
        pass: u64,
        error: &serde_json::Value,
    ) -> Result<(), AppServerExit> {
        let outcome = classify_app_server_error(reader, error);
        state.on_usage_outcome(pass, login_digest, &outcome, Instant::now());
        let revision = self.revision(harness).await;
        self.publish_failure(harness, revision).await;
        if state
            .refused
            .is_some_and(|(_, count)| count >= state.refusal_limit)
        {
            return Err(AppServerExit::RefusedStop);
        }
        Ok(())
    }

    async fn process_replies(
        &self,
        harness: Harness,
        reader: &AppServerUsageReader,
        login_digest: [u8; 32],
        state: &mut PollState,
        buffer: &mut Vec<u8>,
        replies: &mut Replies,
    ) -> Result<(), AppServerExit> {
        while let Some(newline) = buffer.iter().position(|&byte| byte == b'\n') {
            let line: Vec<u8> = buffer.drain(..=newline).collect();
            if line.len() > MAX_REPLY_BYTES {
                return Err(AppServerExit::Exited {
                    had_success: replies.had_success,
                });
            }
            let Ok(value) = serde_json::from_slice::<serde_json::Value>(&line) else {
                return Err(AppServerExit::Exited {
                    had_success: replies.had_success,
                });
            };
            if let Some((req_id, pass, _)) = replies.in_flight
                && value["id"].as_i64() == Some(req_id)
            {
                replies.in_flight = None;
                if let Some(error) = value.get("error") {
                    self.record_reply_error(harness, reader, login_digest, state, pass, error)
                        .await?;
                } else {
                    replies.had_success = true;
                    let result = value["result"].clone();
                    replies.last_full = Some(result.clone());
                    let windows = (reader.parse)(&result);
                    state.on_usage_outcome(pass, login_digest, &Fetch::Read(()), Instant::now());
                    // Always publish with the latest revision so updates are not lost
                    // after an earlier Limited event or concurrent state change.
                    let revision = self.revision(harness).await;
                    self.publish_windows(harness, windows, None, revision).await;
                }
            } else if value["method"].as_str() == Some(reader.update_method) {
                let merged = replies
                    .last_full
                    .get_or_insert_with(|| serde_json::json!({}));
                (reader.merge)(merged, &value["params"]);
                let windows = (reader.parse)(merged);
                let revision = self.revision(harness).await;
                self.publish_windows(harness, windows, None, revision).await;
            }
        }
        if buffer.len() > MAX_REPLY_BYTES {
            return Err(AppServerExit::Exited {
                had_success: replies.had_success,
            });
        }
        Ok(())
    }
}

#[derive(Default)]
struct Replies {
    in_flight: Option<(i64, u64, Instant)>,
    last_full: Option<serde_json::Value>,
    had_success: bool,
}

async fn wait_after_refusal(
    shutdown: &CancellationToken,
    demand: &mut watch::Receiver<usize>,
    wake: &mut watch::Receiver<u64>,
    state: &mut PollState,
    interval: Duration,
) -> bool {
    tokio::select! {
        () = shutdown.cancelled() => false,
        () = demanded(demand, false) => true,
        result = wake.changed() => {
            if result.is_ok() {
                state.on_manual_refresh();
            }
            true
        }
        () = tokio::time::sleep(interval) => true,
    }
}

fn apply_manual_refresh(wake: &mut watch::Receiver<u64>, state: &mut PollState) {
    if wake.has_changed().unwrap_or(false) {
        let _ = wake.borrow_and_update();
        state.on_manual_refresh();
    }
}

async fn send_usage_request(
    stdin: &mut tokio::process::ChildStdin,
    reader: &AppServerUsageReader,
    next_id: &mut i64,
    pass: u64,
    timeout: Duration,
) -> Option<(i64, u64, Instant)> {
    let id = *next_id;
    *next_id += 1;
    write_json_line(
        stdin,
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": reader.read_method,
            "params": (reader.read_params)(),
        }),
    )
    .await
    .ok()?;
    Some((id, pass, Instant::now() + timeout))
}

pub(super) fn strip_secret_env(command: &mut Command) {
    command.env_remove("ZAINO_RELAY_TOKEN");
    for harness in Harness::ALL {
        for var in harness.secret_env_vars() {
            command.env_remove(var);
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct AppServerConfig {
    pub(super) poll_interval: Duration,
    pub(super) read_timeout: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AppServerExit {
    Shutdown,
    NoDemand,
    RefusedStop,
    Exited { had_success: bool },
}

/// Computes a digest from login file metadata (identity and change time) without reading contents.
pub(super) fn login_file_digest(reader: &AppServerUsageReader, home: &Path) -> [u8; 32] {
    let Some(path) = (reader.login_path)(home) else {
        return [0_u8; 32];
    };
    let mut hasher = Sha256::new();
    match std::fs::metadata(&path) {
        Ok(meta) => {
            hasher.update(b"present");
            hasher.update(meta.len().to_le_bytes());
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt as _;
                hasher.update(meta.dev().to_le_bytes());
                hasher.update(meta.ino().to_le_bytes());
                hasher.update(meta.mtime().to_le_bytes());
                hasher.update(meta.mtime_nsec().to_le_bytes());
                hasher.update(meta.ctime().to_le_bytes());
                hasher.update(meta.ctime_nsec().to_le_bytes());
            }
            #[cfg(not(unix))]
            {
                if let Ok(modified) = meta.modified()
                    && let Ok(duration) = modified.duration_since(UNIX_EPOCH)
                {
                    hasher.update(duration.as_secs().to_le_bytes());
                    hasher.update(duration.subsec_nanos().to_le_bytes());
                }
            }
        }
        Err(_) => {
            hasher.update(b"absent");
        }
    }
    hasher.finalize().into()
}

#[cfg(not(windows))]
type AppServerChild = tokio::process::Child;

#[cfg(unix)]
struct ProbeGroup(i32);

#[cfg(unix)]
impl Drop for ProbeGroup {
    fn drop(&mut self) {
        if let Err(err) = nix::sys::signal::killpg(
            nix::unistd::Pid::from_raw(self.0),
            nix::sys::signal::Signal::SIGKILL,
        ) {
            tracing::debug!(?err, "failed to kill Usage probe process group");
        }
    }
}

#[cfg(windows)]
struct AppServerChild {
    job: win32job::Job,
    process: std::process::Child,
    stdin: Option<tokio::process::ChildStdin>,
    stdout: Option<tokio::process::ChildStdout>,
}

async fn spawn_app_server(
    program: &std::ffi::OsStr,
    leading_args: &[std::ffi::OsString],
    reader: &AppServerUsageReader,
    working_dir: &Path,
    refusal_logged: &mut bool,
) -> Option<AppServerChild> {
    let check = reader.checked_home;
    let home = working_dir.to_owned();
    let (name, root) = match tokio::task::spawn_blocking(move || check(&home))
        .await
        .ok()?
    {
        Ok(binding) => binding,
        Err(key) => {
            if !*refusal_logged {
                tracing::warn!(key, "Usage probe refused");
                *refusal_logged = true;
            }
            return None;
        }
    };
    *refusal_logged = false;
    let mut command = crate::arena::async_child(program);
    command.env(name, root);
    command.args(leading_args);
    command.args(reader.args);
    strip_secret_env(&mut command);
    command
        .current_dir(working_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(not(windows))]
    {
        #[cfg(unix)]
        command.process_group(0);
        command.kill_on_drop(true).spawn().ok()
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle as _;

        let job = crate::windows_job::create_kill_on_close().ok()?;
        let (mut process, job) =
            crate::windows_job::spawn(command.as_std_mut(), job, |job, child| {
                job.assign_process(child.as_raw_handle() as isize)
            })
            .ok()?;
        let stdin = tokio::process::ChildStdin::from_std(process.stdin.take()?).ok()?;
        let stdout = tokio::process::ChildStdout::from_std(process.stdout.take()?).ok()?;
        Some(AppServerChild {
            job,
            process,
            stdin: Some(stdin),
            stdout: Some(stdout),
        })
    }
}

async fn write_json_line(
    stdin: &mut tokio::process::ChildStdin,
    value: &serde_json::Value,
) -> std::io::Result<()> {
    let mut encoded = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    encoded.push(b'\n');
    stdin.write_all(&encoded).await?;
    stdin.flush().await
}

async fn app_server_handshake(
    stdin: &mut tokio::process::ChildStdin,
    stdout: &mut tokio::process::ChildStdout,
    buffer: &mut Vec<u8>,
    reader: &AppServerUsageReader,
) -> Fetch<()> {
    let init = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "clientInfo": {
                "name": "zaino",
                "version": env!("CARGO_PKG_VERSION"),
            }
        }
    });
    if write_json_line(stdin, &init).await.is_err() {
        return Fetch::Failed;
    }
    let mut chunk = [0_u8; 4096];
    loop {
        let Ok(read) = stdout.read(&mut chunk).await else {
            return Fetch::Failed;
        };
        if read == 0 {
            return Fetch::Failed;
        }
        buffer.extend_from_slice(&chunk[..read]);
        while let Some(newline) = buffer.iter().position(|&byte| byte == b'\n') {
            let line: Vec<u8> = buffer.drain(..=newline).collect();
            if line.len() > MAX_REPLY_BYTES {
                return Fetch::Failed;
            }
            let Ok(value) = serde_json::from_slice::<serde_json::Value>(&line) else {
                return Fetch::Failed;
            };
            if value["id"].as_i64() == Some(1) {
                if let Some(error) = value.get("error") {
                    return classify_app_server_error(reader, error);
                }
                let initialized = serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "initialized",
                });
                return if write_json_line(stdin, &initialized).await.is_ok() {
                    Fetch::Read(())
                } else {
                    Fetch::Failed
                };
            }
        }
        if buffer.len() > MAX_REPLY_BYTES {
            return Fetch::Failed;
        }
    }
}

fn classify_app_server_error(
    reader: &AppServerUsageReader,
    error: &serde_json::Value,
) -> Fetch<()> {
    match (reader.classify_error)(error) {
        UsageErrorKind::Refused => Fetch::Refused,
        UsageErrorKind::RateLimited => Fetch::RateLimited(None),
        UsageErrorKind::Failed => Fetch::Failed,
    }
}

async fn wait_restart_or_wake(
    wait_until: Instant,
    shutdown: &CancellationToken,
    demand: &mut watch::Receiver<usize>,
    wake: &mut watch::Receiver<u64>,
    state: &mut PollState,
) -> bool {
    tokio::select! {
        biased;
        () = shutdown.cancelled() => false,
        () = demanded(demand, false) => true,
        result = wake.changed() => {
            if result.is_ok() {
                state.on_manual_refresh();
            }
            true
        }
        () = tokio::time::sleep_until(wait_until) => true,
    }
}

async fn sleep_until_opt(deadline: Option<Instant>) {
    if let Some(at) = deadline {
        tokio::time::sleep_until(at).await;
    } else {
        std::future::pending::<()>().await;
    }
}

async fn try_start_request(
    stdin: &mut tokio::process::ChildStdin,
    reader: &AppServerUsageReader,
    next_id: &mut i64,
    config: AppServerConfig,
    state: &mut PollState,
    login_digest: [u8; 32],
    replies: &mut Replies,
) -> bool {
    if let PollAction::StartPass(pass) = state.on_token(Some(login_digest), Instant::now()) {
        let Some(request) =
            send_usage_request(stdin, reader, next_id, pass, config.read_timeout).await
        else {
            return false;
        };
        replies.in_flight = Some(request);
    }
    true
}
