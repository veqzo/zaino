//! Executes Usage limit reads without involving ACP Sessions.

use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::StatusCode;
use reqwest::header::{AUTHORIZATION, HeaderValue, RETRY_AFTER};
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::Command;
use tokio::sync::{Mutex, RwLock, mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use zaino_harness::{
    AccountReader, AppServerUsageReader, CommandUsageReader, Harness, HttpUsageReader, LimitSignal,
    LoginError, LoginInputs, UnsupportedReason, UsageErrorKind, UsageSource, UsageWindow,
};
use zaino_protocol::{
    HarnessKind, JsonRpcError, JsonRpcNotification, NOTIFY_USAGE_CHANGED, UsageGetResult,
    UsageSnapshot, UsageStatus, UsageWindowDto,
};

use crate::generate::load_secrets;
use crate::paths::DaemonPaths;

const READ_TIMEOUT: Duration = Duration::from_secs(18);
const MAX_REPLY_BYTES: usize = 1024 * 1024;
/// Longest wait after a 429, for both `Retry-After` and the no-header backoff.
const MAX_RATE_LIMIT_WAIT: Duration = Duration::from_hours(1);
/// Waits after consecutive 429 responses without `Retry-After`.
const RATE_LIMIT_WAITS: [Duration; 4] = [
    Duration::from_mins(5),
    Duration::from_mins(15),
    Duration::from_mins(30),
    Duration::from_hours(1),
];

/// Supplies Machine secrets for sessionless Usage reads.
pub(crate) type SecretSource =
    Arc<dyn Fn(&DaemonPaths) -> Option<zaino_config::SecretMap> + Send + Sync>;

#[derive(Debug)]
enum Fetch<T> {
    Read(T),
    RateLimited(Option<Duration>),
    Refused,
    Failed,
}

#[derive(Default)]
struct Backoff {
    strikes: usize,
    pass: Option<u64>,
    reset_at: Option<u64>,
}

impl Backoff {
    fn record(
        &mut self,
        pass: u64,
        retry_after: Option<Duration>,
        now: Instant,
    ) -> Option<Instant> {
        if self.reset_at.is_some_and(|reset_at| pass < reset_at) {
            return None;
        }
        if self.pass != Some(pass) {
            self.strikes = self.strikes.saturating_add(1).min(RATE_LIMIT_WAITS.len());
            self.pass = Some(pass);
        }
        let wait = retry_after.map_or(RATE_LIMIT_WAITS[self.strikes - 1], |wait| {
            wait.min(MAX_RATE_LIMIT_WAIT)
        });
        Some(now + wait)
    }

    fn reset(&mut self, pass: u64) {
        self.strikes = 0;
        self.pass = None;
        self.reset_at = Some(self.reset_at.map_or(pass, |current| current.max(pass)));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PollAction {
    StartPass(u64),
    ClearAndWait(Instant),
    Wait(Instant),
}

/// Pure state machine for polling intervals, 429 backoff, and consecutive 401/403 refusal stops.
struct PollState {
    interval: Duration,
    refusal_limit: u32,
    next_read: Option<Instant>,
    rate_limited_until: Option<Instant>,
    backoff: Backoff,
    pass_seq: u64,
    refused: Option<([u8; 32], u32)>,
}

impl PollState {
    fn new(interval: Duration, refusal_limit: u32) -> Self {
        Self {
            interval,
            refusal_limit: refusal_limit.max(1),
            next_read: None,
            rate_limited_until: None,
            backoff: Backoff::default(),
            pass_seq: 0,
            refused: None,
        }
    }

    fn on_token(&mut self, token_digest: Option<[u8; 32]>, now: Instant) -> PollAction {
        let Some(token_digest) = token_digest else {
            self.rate_limited_until = None;
            let wait = now + self.interval;
            self.next_read = Some(wait);
            return PollAction::ClearAndWait(wait);
        };
        if let Some((digest, _)) = self.refused
            && digest != token_digest
        {
            self.refused = None;
        }
        if self
            .refused
            .is_some_and(|(_, count)| count >= self.refusal_limit)
        {
            // Any refusal stop ends only after the login changes or the user requests a refresh.
            self.rate_limited_until = None;
            let wait = now + self.interval;
            self.next_read = Some(wait);
            return PollAction::Wait(wait);
        }
        self.pass_seq = self.pass_seq.wrapping_add(1);
        PollAction::StartPass(self.pass_seq)
    }

    fn on_usage_outcome<T>(
        &mut self,
        pass: u64,
        token_digest: [u8; 32],
        outcome: &Fetch<T>,
        now: Instant,
    ) {
        let next = match outcome {
            Fetch::Read(_) => {
                self.backoff.reset(pass);
                self.rate_limited_until = None;
                self.refused = None;
                now + self.interval
            }
            Fetch::RateLimited(retry_after) => {
                let deadline = self.backoff.record(pass, *retry_after, now).map_or(
                    now + self.interval,
                    |deadline| {
                        self.rate_limited_until
                            .map_or(deadline, |current| current.max(deadline))
                    },
                );
                self.rate_limited_until = Some(deadline);
                deadline
            }
            Fetch::Refused => {
                let count = match self.refused {
                    Some((digest, count)) if digest == token_digest => count.saturating_add(1),
                    _ => 1,
                };
                self.refused = Some((token_digest, count));
                self.rate_limited_until = None;
                now + self.interval
            }
            Fetch::Failed => {
                self.rate_limited_until = None;
                now + self.interval
            }
        };
        self.next_read = Some(next);
    }

    fn on_account_outcome(&mut self, pass: u64, outcome: &Fetch<()>, now: Instant) {
        match outcome {
            Fetch::RateLimited(retry_after) => {
                let Some(deadline) = self.backoff.record(pass, *retry_after, now) else {
                    return;
                };
                self.rate_limited_until = Some(
                    self.rate_limited_until
                        .map_or(deadline, |current| current.max(deadline)),
                );
                self.next_read = self.rate_limited_until;
            }
            Fetch::Read(()) | Fetch::Refused | Fetch::Failed => {}
        }
    }

    fn on_manual_refresh(&mut self) {
        self.refused = None;
        self.rate_limited_until = None;
        self.next_read = None;
    }

    fn next_read(&self) -> Option<Instant> {
        self.next_read
    }

    fn effective_deadline(&self) -> Option<Instant> {
        self.next_read
            .into_iter()
            .chain(self.rate_limited_until)
            .max()
    }

    fn sync_login(&mut self, login_digest: [u8; 32]) {
        if let Some((digest, _)) = self.refused
            && digest != login_digest
        {
            self.refused = None;
        }
    }
}

pub(crate) struct UsageManager {
    paths: DaemonPaths,
    http: Option<reqwest::Client>,
    secrets: SecretSource,
    snapshots: RwLock<HashMap<Harness, Observation>>,
    manual_read: Mutex<()>,
    notifications: crate::notify::Notifier,
    /// Number of connected Clients and running turns.
    demand: watch::Sender<usize>,
    /// Signals pollers to wake up and retry immediately (e.g. after a user refresh).
    wake: watch::Sender<u64>,
}

/// Keeps the Usage limits fresh until it is dropped.
pub(crate) struct UsageDemand(watch::Sender<usize>);

impl Drop for UsageDemand {
    fn drop(&mut self) {
        self.0.send_modify(|count| *count -= 1);
    }
}

#[derive(Default)]
struct Observation {
    snapshot: UsageSnapshot,
    revision: u64,
    account_token_digest: Option<[u8; 32]>,
}

impl UsageManager {
    pub(crate) fn new(paths: DaemonPaths, notifications: crate::notify::Notifier) -> Self {
        let secrets: SecretSource =
            Arc::new(|paths| load_secrets(paths).ok().map(|(secrets, _)| secrets));
        Self::with_secrets(paths, notifications, secrets)
    }

    pub(crate) fn with_secrets(
        paths: DaemonPaths,
        notifications: crate::notify::Notifier,
        secrets: SecretSource,
    ) -> Self {
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(READ_TIMEOUT)
            .build()
            .ok();
        let initial_secrets = secrets(&paths).unwrap_or_default();
        let snapshots = Harness::ALL
            .into_iter()
            .map(|harness| {
                let mut record = Observation::default();
                if let Some(source) =
                    resolve_machine_usage_source(harness, paths.home_dir(), &initial_secrets)
                {
                    apply_source_metadata(&mut record.snapshot, source);
                }
                (harness, record)
            })
            .collect();
        Self {
            paths,
            http,
            secrets,
            manual_read: Mutex::new(()),
            notifications,
            demand: watch::Sender::new(0),
            wake: watch::Sender::new(0),
            snapshots: RwLock::new(snapshots),
        }
    }

    /// Registers a connected Client or a running turn.
    pub(crate) fn demand(&self) -> UsageDemand {
        self.demand.send_modify(|count| *count += 1);
        UsageDemand(self.demand.clone())
    }

    pub(crate) async fn get(&self) -> UsageGetResult {
        UsageGetResult {
            harnesses: self
                .snapshots
                .read()
                .await
                .iter()
                .map(|(&harness, record)| (harness.as_str().to_owned(), record.snapshot.clone()))
                .collect(),
        }
    }

    pub(crate) fn start_pollers(self: &Arc<Self>, shutdown: &CancellationToken) -> JoinSet<()> {
        let mut tasks = JoinSet::new();
        for harness in Harness::ALL {
            let usage = Arc::clone(self);
            let shutdown = shutdown.clone();
            tasks.spawn(async move {
                let secrets = usage.load_secrets_async().await.unwrap_or_default();
                let source =
                    resolve_machine_usage_source(harness, usage.paths.home_dir(), &secrets);
                match source {
                    Some(UsageSource::Http(reader)) => {
                        usage.run_http_poller(harness, reader, shutdown).await;
                    }
                    Some(UsageSource::AppServer(reader)) => {
                        usage.run_app_server_poller(harness, reader, shutdown).await;
                    }
                    Some(UsageSource::Command(_)) => {}
                    Some(UsageSource::Unsupported(reason)) => {
                        tracing::debug!(
                            harness = harness.as_str(),
                            ?reason,
                            "Usage reader unsupported for current login"
                        );
                        usage.mark_unsupported(harness).await;
                    }
                    None => {
                        // A Harness whose login secret is missing at startup can still become
                        // available later; watch on a normal poll loop until it resolves.
                        usage.run_pending_poller(harness, shutdown).await;
                    }
                }
            });
        }
        tasks
    }

    async fn run_pending_poller(self: Arc<Self>, harness: Harness, shutdown: CancellationToken) {
        let mut demand = self.demand.subscribe();
        let mut wake = self.wake.subscribe();
        let settings = self.paths.programs().usage(harness.as_str());
        let seconds = settings
            .and_then(|entry| entry.poll_interval_seconds)
            .map_or(300, std::num::NonZeroU64::get)
            .min(86_400);
        let interval = Duration::from_secs(seconds);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                () = demanded(&mut demand, true) => {}
            }
            let secrets = tokio::select! {
                () = shutdown.cancelled() => break,
                secrets = self.load_secrets_async() => secrets.unwrap_or_default(),
            };
            if let Some(source) =
                resolve_machine_usage_source(harness, self.paths.home_dir(), &secrets)
            {
                let mut snapshots = self.snapshots.write().await;
                if let Some(record) = snapshots.get_mut(&harness) {
                    apply_source_metadata(&mut record.snapshot, source);
                }
                drop(snapshots);
                match source {
                    UsageSource::Http(reader) => {
                        self.run_http_poller(harness, reader, shutdown).await;
                        return;
                    }
                    UsageSource::AppServer(reader) => {
                        self.run_app_server_poller(harness, reader, shutdown).await;
                        return;
                    }
                    UsageSource::Command(_) => return,
                    UsageSource::Unsupported(reason) => {
                        tracing::debug!(
                            harness = harness.as_str(),
                            ?reason,
                            "Usage reader unsupported for current login"
                        );
                        self.mark_unsupported(harness).await;
                        return;
                    }
                }
            }
            tokio::select! {
                () = shutdown.cancelled() => break,
                _ = wake.changed() => {}
                () = demanded(&mut demand, false) => {}
                () = tokio::time::sleep(interval) => {}
            }
        }
    }

    async fn run_http_poller(
        self: Arc<Self>,
        harness: Harness,
        reader: HttpUsageReader,
        shutdown: CancellationToken,
    ) {
        let settings = self.paths.programs().usage(harness.as_str());
        let seconds = settings
            .and_then(|entry| entry.poll_interval_seconds)
            .map_or(reader.interval_seconds, std::num::NonZeroU64::get)
            .min(86_400);
        let base_url = settings
            .and_then(|entry| entry.base_url.as_deref())
            .unwrap_or(reader.base_url);
        let interval = Duration::from_secs(seconds);
        let mut account_tasks = JoinSet::new();
        let (account_tx, mut account_rx) = mpsc::unbounded_channel::<(u64, Fetch<()>)>();
        let mut demand = self.demand.subscribe();
        let mut wake = self.wake.subscribe();
        let mut state = PollState::new(interval, reader.refusal_limit);
        loop {
            // Without a Client or a running turn there is no timer and no read.
            tokio::select! {
                () = shutdown.cancelled() => break,
                () = demanded(&mut demand, true) => {}
            }
            while let Ok((pass, outcome)) = account_rx.try_recv() {
                state.on_account_outcome(pass, &outcome, Instant::now());
            }
            if wake.has_changed().unwrap_or(false) {
                let _ = wake.borrow_and_update();
                state.on_manual_refresh();
            }
            if let Some(at) = state.next_read() {
                tokio::select! {
                    biased;
                    () = shutdown.cancelled() => break,
                    result = wake.changed() => {
                        if result.is_ok() {
                            state.on_manual_refresh();
                        }
                        continue;
                    }
                    outcome = account_rx.recv() => {
                        if let Some((pass, outcome)) = outcome {
                            state.on_account_outcome(pass, &outcome, Instant::now());
                        }
                        continue;
                    }
                    () = demanded(&mut demand, false) => continue,
                    () = tokio::time::sleep_until(at) => {}
                }
                while let Ok((pass, outcome)) = account_rx.try_recv() {
                    state.on_account_outcome(pass, &outcome, Instant::now());
                }
                if state.next_read().is_some_and(|at| Instant::now() < at) {
                    continue;
                }
            }
            let revision = self.revision(harness).await;
            let token = tokio::select! {
                () = shutdown.cancelled() => break,
                token = self.load_bearer_token(reader.token_var) => token,
            };
            let now = Instant::now();
            let (pass, auth, token_digest) =
                match state.on_token(token.as_ref().map(|(_, digest)| *digest), now) {
                    PollAction::StartPass(pass) => {
                        let Some((auth, token_digest)) = token else {
                            continue;
                        };
                        (pass, auth, token_digest)
                    }
                    PollAction::ClearAndWait(_) => {
                        account_tasks.abort_all();
                        // With nothing to clear, a Client gets no change notification.
                        if self.has_reading(harness).await {
                            self.publish_windows(harness, Vec::new(), None, revision)
                                .await;
                        }
                        continue;
                    }
                    PollAction::Wait(_) => {
                        account_tasks.abort_all();
                        continue;
                    }
                };

            if let Some(account_reader) = harness.account_reader() {
                account_tasks.abort_all();
                let account_base = settings
                    .and_then(|entry| entry.base_url.as_deref())
                    .unwrap_or(account_reader.base_url)
                    .to_owned();
                let account_usage = Arc::clone(&self);
                let account_shutdown = shutdown.clone();
                let account_auth = auth.clone();
                let account_outcome = account_tx.clone();
                account_tasks.spawn(async move {
                    let outcome = tokio::select! {
                        () = account_shutdown.cancelled() => return,
                        outcome = account_usage.read_account_with_auth(
                            account_reader,
                            &account_base,
                            account_auth,
                        ) => outcome,
                    };
                    let result = match outcome {
                        Fetch::Read(account) => {
                            account_usage
                                .publish_account(harness, account, token_digest, revision)
                                .await;
                            Fetch::Read(())
                        }
                        Fetch::RateLimited(wait) => Fetch::RateLimited(wait),
                        Fetch::Refused => Fetch::Refused,
                        Fetch::Failed => Fetch::Failed,
                    };
                    drop(account_outcome.send((pass, result)));
                });
            }

            let result = tokio::select! {
                () = shutdown.cancelled() => break,
                result = self.read_http_with_auth(&reader, base_url, auth) => result,
            };
            state.on_usage_outcome(pass, token_digest, &result, Instant::now());
            match result {
                Fetch::Read(windows) => {
                    self.publish_windows(harness, windows, Some(token_digest), revision)
                        .await;
                }
                Fetch::RateLimited(_) | Fetch::Refused | Fetch::Failed => {
                    self.publish_failure(harness, revision).await;
                }
            }
        }
    }

    async fn run_app_server_poller(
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

    async fn run_app_server_loop(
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
        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                () = demanded(&mut demand, true) => {}
            }
            if wake.has_changed().unwrap_or(false) {
                let _ = wake.borrow_and_update();
                state.on_manual_refresh();
            }
            let login_digest = login_file_digest(reader, self.paths.home_dir());
            state.sync_login(login_digest);
            // Do not spawn while stopped by consecutive refusals.
            if state
                .refused
                .is_some_and(|(_, count)| count >= state.refusal_limit)
            {
                tokio::select! {
                    () = shutdown.cancelled() => break,
                    () = demanded(&mut demand, false) => continue,
                    result = wake.changed() => {
                        if result.is_ok() {
                            state.on_manual_refresh();
                        }
                        continue;
                    }
                    () = tokio::time::sleep(config.poll_interval) => continue,
                }
            }
            let Some(mut child) =
                spawn_app_server(program, leading_args, reader, self.paths.home_dir())
            else {
                restart_attempt = restart_attempt.wrapping_add(1);
                let revision = self.revision(harness).await;
                self.publish_failure(harness, revision).await;
                let Some(wait_until) =
                    restart_backoff.record(restart_attempt, None, Instant::now())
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
                    restart_attempt = restart_attempt.wrapping_add(1);
                    let revision = self.revision(harness).await;
                    self.publish_failure(harness, revision).await;
                    let Some(wait_until) =
                        restart_backoff.record(restart_attempt, None, Instant::now())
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
                return if state
                    .refused
                    .is_some_and(|(_, count)| count >= state.refusal_limit)
                {
                    AppServerExit::RefusedStop
                } else {
                    AppServerExit::Exited { had_success: false }
                };
            }
            Ok(Fetch::RateLimited(_) | Fetch::Failed) | Err(_) => {
                return AppServerExit::Exited { had_success: false };
            }
        }

        let mut next_id: i64 = 2;
        let mut in_flight: Option<(i64, u64, Instant)> = None;
        let mut last_full: Option<serde_json::Value> = None;
        let mut chunk = [0_u8; 4096];
        let mut had_success = false;

        // Respect any remaining next_read or rate-limit pause after restart or reconnect.
        let waiting = state
            .effective_deadline()
            .is_some_and(|at| Instant::now() < at);
        if !waiting
            && let PollAction::StartPass(pass) = state.on_token(Some(login_digest), Instant::now())
        {
            let id = next_id;
            next_id += 1;
            if write_json_line(
                &mut stdin,
                &serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": reader.read_method,
                    "params": (reader.read_params)(),
                }),
            )
            .await
            .is_err()
            {
                return AppServerExit::Exited { had_success };
            }
            in_flight = Some((id, pass, Instant::now() + config.read_timeout));
        }

        loop {
            let request_deadline = in_flight.map(|(_, _, deadline)| deadline);
            let poll_deadline = if in_flight.is_none() {
                state.effective_deadline()
            } else {
                None
            };
            tokio::select! {
                biased;
                () = shutdown.cancelled() => return AppServerExit::Shutdown,
                () = demanded(demand, false) => return AppServerExit::NoDemand,
                result = wake.changed() => {
                    if result.is_ok() {
                        state.on_manual_refresh();
                        if in_flight.is_none()
                            && let PollAction::StartPass(pass) = state.on_token(Some(login_digest), Instant::now())
                        {
                            let id = next_id;
                            next_id += 1;
                            if write_json_line(
                                &mut stdin,
                                &serde_json::json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "method": reader.read_method,
                                    "params": (reader.read_params)(),
                                }),
                            )
                            .await
                            .is_err()
                            {
                                return AppServerExit::Exited { had_success };
                            }
                            in_flight = Some((id, pass, Instant::now() + config.read_timeout));
                        }
                    }
                }
                () = sleep_until_opt(request_deadline), if request_deadline.is_some() => {
                    if let Some((_, pass, _)) = in_flight.take() {
                        state.on_usage_outcome(pass, login_digest, &Fetch::<()>::Failed, Instant::now());
                        let revision = self.revision(harness).await;
                        self.publish_failure(harness, revision).await;
                    }
                }
                () = sleep_until_opt(poll_deadline), if poll_deadline.is_some() => {
                    match state.on_token(Some(login_digest), Instant::now()) {
                        PollAction::StartPass(pass) => {
                            let id = next_id;
                            next_id += 1;
                            if write_json_line(
                                &mut stdin,
                                &serde_json::json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "method": reader.read_method,
                                    "params": (reader.read_params)(),
                                }),
                            )
                            .await
                            .is_err()
                            {
                                return AppServerExit::Exited { had_success };
                            }
                            in_flight = Some((id, pass, Instant::now() + config.read_timeout));
                        }
                        PollAction::Wait(_) | PollAction::ClearAndWait(_) => {
                            return AppServerExit::RefusedStop;
                        }
                    }
                }
                read = stdout.read(&mut chunk) => {
                    let Ok(read) = read else {
                        return AppServerExit::Exited { had_success };
                    };
                    if read == 0 {
                        return AppServerExit::Exited { had_success };
                    }
                    buffer.extend_from_slice(&chunk[..read]);
                    while let Some(newline) = buffer.iter().position(|&byte| byte == b'\n') {
                        let line: Vec<u8> = buffer.drain(..=newline).collect();
                        if line.len() > MAX_REPLY_BYTES {
                            return AppServerExit::Exited { had_success };
                        }
                        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&line) else {
                            return AppServerExit::Exited { had_success };
                        };
                        if let Some((req_id, pass, _)) = in_flight
                            && value["id"].as_i64() == Some(req_id)
                        {
                            in_flight = None;
                            if let Some(error) = value.get("error") {
                                let outcome = classify_app_server_error(reader, error);
                                state.on_usage_outcome(pass, login_digest, &outcome, Instant::now());
                                let revision = self.revision(harness).await;
                                self.publish_failure(harness, revision).await;
                                if state
                                    .refused
                                    .is_some_and(|(_, count)| count >= state.refusal_limit)
                                {
                                    return AppServerExit::RefusedStop;
                                }
                            } else {
                                had_success = true;
                                let result = value["result"].clone();
                                last_full = Some(result.clone());
                                let windows = (reader.parse)(&result);
                                state.on_usage_outcome(pass, login_digest, &Fetch::Read(()), Instant::now());
                                // Always publish with the latest revision so updates are not lost
                                // after an earlier Limited event or concurrent state change.
                                let revision = self.revision(harness).await;
                                self.publish_windows(harness, windows, None, revision).await;
                            }
                        } else if value["method"].as_str() == Some(reader.update_method) {
                            let merged = last_full.get_or_insert_with(|| serde_json::json!({}));
                            (reader.merge)(merged, &value["params"]);
                            let windows = (reader.parse)(merged);
                            let revision = self.revision(harness).await;
                            self.publish_windows(harness, windows, None, revision).await;
                        }
                    }
                    if buffer.len() > MAX_REPLY_BYTES {
                        return AppServerExit::Exited { had_success };
                    }
                }
            }
        }
    }

    async fn has_reading(&self, harness: Harness) -> bool {
        self.snapshots
            .read()
            .await
            .get(&harness)
            .is_some_and(|record| {
                record.snapshot.status != UsageStatus::Unknown || record.snapshot.account.is_some()
            })
    }

    async fn revision(&self, harness: Harness) -> u64 {
        self.snapshots
            .read()
            .await
            .get(&harness)
            .map_or(0, |record| record.revision)
    }

    pub(crate) async fn refresh(
        &self,
        harness: HarnessKind,
        cancellation: &CancellationToken,
    ) -> Result<UsageGetResult, JsonRpcError> {
        let Some(harness) = Harness::from_id(harness.as_str()) else {
            return Err(JsonRpcError::domain_error(
                "manual Usage refresh is unavailable",
            ));
        };
        let secrets = self.load_secrets_async().await.unwrap_or_default();
        let Some(source) = resolve_machine_usage_source(harness, self.paths.home_dir(), &secrets)
        else {
            return Err(JsonRpcError::domain_error(
                "manual Usage refresh is unavailable",
            ));
        };
        match source {
            UsageSource::Command(reader) => {
                let cancelled = || JsonRpcError::domain_error("Usage refresh cancelled");
                let _read = tokio::select! {
                    biased;
                    () = cancellation.cancelled() => return Err(cancelled()),
                    lock = self.manual_read.lock() => lock,
                };
                let revision = self.revision(harness).await;
                let outcome = self.read_command(harness, &reader, cancellation).await;
                if cancellation.is_cancelled() {
                    return Err(cancelled());
                }
                match outcome {
                    Fetch::Read(windows) => {
                        self.publish_windows(harness, windows, None, revision).await;
                        Ok(self.get().await)
                    }
                    Fetch::RateLimited(_) | Fetch::Refused | Fetch::Failed => {
                        self.publish_failure(harness, revision).await;
                        Err(JsonRpcError::domain_error("Usage read failed"))
                    }
                }
            }
            UsageSource::Http(_) | UsageSource::AppServer(_) => {
                // Restart automatic polling after any refusal stop.
                self.wake.send_modify(|seq| *seq = seq.wrapping_add(1));
                Ok(self.get().await)
            }
            UsageSource::Unsupported(_) => Err(JsonRpcError::domain_error(
                "Usage limits are unsupported for this login",
            )),
        }
    }

    async fn read_command(
        &self,
        harness: Harness,
        reader: &CommandUsageReader,
        cancellation: &CancellationToken,
    ) -> Fetch<Vec<UsageWindow>> {
        let Some(body) = self
            .run_command_json(harness, reader.args, cancellation)
            .await
        else {
            return Fetch::Failed;
        };
        Fetch::Read((reader.parse)(&body))
    }

    async fn run_command_json(
        &self,
        harness: Harness,
        args: &[&str],
        cancellation: &CancellationToken,
    ) -> Option<serde_json::Value> {
        let program = self
            .paths
            .programs()
            .resolve(harness, zaino_harness::ProgramPurpose::Usage)?;
        let mut command = Command::new(program.command());
        command.args(program.leading_args());
        strip_secret_env(&mut command);
        // HOME and USERPROFILE stay inherited. Usage is account-level, and the login lives under the
        // OS home. A sandboxed ZAINO_HOME would hide it and stall the read.
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command
            .args(args)
            .current_dir(self.paths.home_dir())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .ok()?;
        let result = tokio::select! {
            biased;
            () = cancellation.cancelled() => None,
            result = tokio::time::timeout(READ_TIMEOUT, async {
                let stdout = child.stdout.take()?;
                let mut bytes = Vec::new();
                stdout.take(u64::try_from(MAX_REPLY_BYTES + 1).ok()?)
                    .read_to_end(&mut bytes).await.ok()?;
                if bytes.len() > MAX_REPLY_BYTES || !child.wait().await.ok()?.success() {
                    return None;
                }
                serde_json::from_slice(&bytes).ok()
            }) => result.ok().flatten(),
        };
        if result.is_none() {
            drop(child.kill().await);
        }
        result
    }

    pub(crate) async fn observe_limit(&self, harness: Harness, limit: LimitSignal) {
        let LimitSignal {
            window,
            resets_at_epoch_seconds,
            observed_at_epoch_ms: event_at_epoch_ms,
        } = limit;
        let mut snapshots = self.snapshots.write().await;
        let Some(record) = snapshots.get_mut(&harness) else {
            return;
        };
        if let Some(window) = window {
            let windows = &mut record.snapshot.windows;
            windows.retain(|previous| previous.id != window.id);
            windows.push(wire_window(window));
        }
        record.revision += 1;
        record.snapshot.status = UsageStatus::Limited;
        record.snapshot.stale = false;
        record.snapshot.observed_at_epoch_ms = event_at_epoch_ms.or_else(observed_at_epoch_ms);
        record.snapshot.resets_at_epoch_seconds = resets_at_epoch_seconds;
        self.notify(harness);
    }

    async fn mark_unsupported(&self, harness: Harness) {
        let mut snapshots = self.snapshots.write().await;
        let Some(record) = snapshots.get_mut(&harness) else {
            return;
        };
        if record.snapshot.status == UsageStatus::Unsupported {
            return;
        }
        record.snapshot.status = UsageStatus::Unsupported;
        record.snapshot.stale = false;
        record.snapshot.windows.clear();
        self.notify(harness);
    }

    async fn publish_windows(
        &self,
        harness: Harness,
        windows: Vec<UsageWindow>,
        token_digest: Option<[u8; 32]>,
        revision: u64,
    ) {
        let mut snapshots = self.snapshots.write().await;
        let Some(record) = snapshots.get_mut(&harness) else {
            return;
        };
        // A read already in flight cannot overwrite a more recent Session limit hit.
        if revision != record.revision {
            return;
        }
        let status = if windows.is_empty() {
            UsageStatus::Unknown
        } else {
            UsageStatus::Available
        };
        record.snapshot.status = status;
        record.snapshot.stale = false;
        if token_digest.is_none() || record.account_token_digest != token_digest {
            record.snapshot.account = None;
            record.account_token_digest = None;
        }
        record.snapshot.observed_at_epoch_ms = observed_at_epoch_ms();
        record.snapshot.resets_at_epoch_seconds = None;
        record.snapshot.windows = windows.into_iter().map(wire_window).collect();
        self.notify(harness);
    }

    async fn publish_failure(&self, harness: Harness, revision: u64) {
        let mut snapshots = self.snapshots.write().await;
        let Some(record) = snapshots.get_mut(&harness) else {
            return;
        };
        if revision != record.revision {
            return;
        }
        if let Some(now_seconds) = observed_at_epoch_ms().map(|ms| ms / 1000) {
            expire_stale_snapshot(&mut record.snapshot, now_seconds);
        }
        if record.snapshot.windows.is_empty() && record.snapshot.status != UsageStatus::Limited {
            record.snapshot.status = UsageStatus::Unknown;
            record.snapshot.observed_at_epoch_ms = observed_at_epoch_ms();
            record.snapshot.resets_at_epoch_seconds = None;
        }
        record.snapshot.stale = true;
        self.notify(harness);
    }

    async fn publish_account(
        &self,
        harness: Harness,
        account: String,
        token_digest: [u8; 32],
        revision: u64,
    ) {
        let mut snapshots = self.snapshots.write().await;
        let Some(record) = snapshots.get_mut(&harness) else {
            return;
        };
        if revision != record.revision {
            return;
        }
        record.snapshot.account = Some(account);
        record.account_token_digest = Some(token_digest);
        self.notify(harness);
    }

    fn notify(&self, harness: Harness) {
        drop(self.notifications.send(JsonRpcNotification::new(
            NOTIFY_USAGE_CHANGED,
            serde_json::json!({"harness": harness.as_str()}),
        )));
    }

    async fn load_secrets_async(&self) -> Option<zaino_config::SecretMap> {
        let paths = self.paths.clone();
        let source = Arc::clone(&self.secrets);
        tokio::task::spawn_blocking(move || source(&paths))
            .await
            .ok()?
    }

    async fn load_bearer_token(&self, token_var: &str) -> Option<(HeaderValue, [u8; 32])> {
        let secrets = self.load_secrets_async().await?;
        let token = secrets.get(token_var)?.trim();
        if token.is_empty() {
            return None;
        }
        let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        let mut auth = HeaderValue::from_str(&format!("Bearer {token}")).ok()?;
        auth.set_sensitive(true);
        Some((auth, digest))
    }

    fn validated_url(base_url: &str, path: &str) -> Option<reqwest::Url> {
        let base = reqwest::Url::parse(base_url).ok()?;
        // Only a literal loopback address may use plaintext, for local fake servers.
        let loopback = base
            .host_str()?
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
        if (base.scheme() != "https" && !(base.scheme() == "http" && loopback))
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return None;
        }
        let mut url = base;
        url.path_segments_mut()
            .ok()?
            .pop_if_empty()
            .extend(path.split('/'));
        Some(url)
    }

    async fn fetch_json(
        &self,
        url: reqwest::Url,
        auth: HeaderValue,
        headers: &[(&str, &str)],
    ) -> Fetch<serde_json::Value> {
        let Some(client) = self.http.as_ref() else {
            return Fetch::Failed;
        };
        // An upstream error body or an HTTP error may contain request data.
        // Publish only normalized data, and keep transport details in this function.
        let mut request = client.get(url).header(AUTHORIZATION, auth);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let Ok(mut response) = request.send().await else {
            return Fetch::Failed;
        };
        match response.status() {
            StatusCode::TOO_MANY_REQUESTS => {
                return Fetch::RateLimited(retry_after(&response));
            }
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Fetch::Refused,
            status if !status.is_success() => return Fetch::Failed,
            _ => {}
        }
        let mut body = Vec::new();
        loop {
            let chunk = match response.chunk().await {
                Ok(Some(chunk)) => chunk,
                Ok(None) => break,
                Err(_) => return Fetch::Failed,
            };
            if body.len() + chunk.len() > MAX_REPLY_BYTES {
                return Fetch::Failed;
            }
            body.extend_from_slice(&chunk);
        }
        match serde_json::from_slice(&body) {
            Ok(value) => Fetch::Read(value),
            Err(_) => Fetch::Failed,
        }
    }

    #[cfg(test)]
    async fn read_http(
        &self,
        reader: &HttpUsageReader,
        base_url: &str,
    ) -> Option<Vec<UsageWindow>> {
        let (auth, _) = self.load_bearer_token(reader.token_var).await?;
        match self.read_http_with_auth(reader, base_url, auth).await {
            Fetch::Read(windows) => Some(windows),
            _ => None,
        }
    }

    async fn read_http_with_auth(
        &self,
        reader: &HttpUsageReader,
        base_url: &str,
        auth: HeaderValue,
    ) -> Fetch<Vec<UsageWindow>> {
        let Some(url) = Self::validated_url(base_url, reader.path) else {
            return Fetch::Failed;
        };
        match self.fetch_json(url, auth, reader.headers).await {
            Fetch::Read(body) => Fetch::Read((reader.parse)(&body)),
            Fetch::RateLimited(wait) => Fetch::RateLimited(wait),
            Fetch::Refused => Fetch::Refused,
            Fetch::Failed => Fetch::Failed,
        }
    }

    async fn read_account_with_auth(
        &self,
        reader: &AccountReader,
        base_url: &str,
        auth: HeaderValue,
    ) -> Fetch<String> {
        let Some(url) = Self::validated_url(base_url, reader.path) else {
            return Fetch::Failed;
        };
        match self.fetch_json(url, auth, reader.headers).await {
            Fetch::Read(body) => match (reader.parse)(&body) {
                Some(account) => Fetch::Read(account),
                None => Fetch::Failed,
            },
            Fetch::RateLimited(wait) => Fetch::RateLimited(wait),
            Fetch::Refused => Fetch::Refused,
            Fetch::Failed => Fetch::Failed,
        }
    }
}

fn resolve_machine_usage_source(
    harness: Harness,
    home: &Path,
    secrets: &zaino_config::SecretMap,
) -> Option<UsageSource> {
    let inputs = LoginInputs {
        home,
        root: home,
        secrets,
        mode: harness.default_login_mode(),
    };
    match harness.resolve_login(&inputs) {
        Ok(login) => Some(harness.usage_source(&login)),
        Err(LoginError::Unsupported) => {
            Some(UsageSource::Unsupported(UnsupportedReason::LoginMode))
        }
        Err(LoginError::Missing(_)) => None,
    }
}

fn apply_source_metadata(snapshot: &mut UsageSnapshot, source: UsageSource) {
    match source {
        UsageSource::Http(reader) => {
            snapshot.manual_refresh = false;
            snapshot.default_thresholds = reader
                .default_thresholds
                .iter()
                .map(|&(id, threshold)| (id.to_owned(), threshold))
                .collect();
        }
        UsageSource::Command(_) | UsageSource::AppServer(_) => {
            snapshot.manual_refresh = true;
        }
        UsageSource::Unsupported(_) => {
            snapshot.manual_refresh = false;
            snapshot.status = UsageStatus::Unsupported;
        }
    }
}

fn strip_secret_env(command: &mut Command) {
    for harness in Harness::ALL {
        for var in harness.secret_env_vars() {
            command.env_remove(var);
        }
    }
}

#[derive(Clone, Copy)]
struct AppServerConfig {
    poll_interval: Duration,
    read_timeout: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AppServerExit {
    Shutdown,
    NoDemand,
    RefusedStop,
    Exited { had_success: bool },
}

/// Computes a digest from login file metadata (identity and change time) without reading contents.
fn login_file_digest(reader: &AppServerUsageReader, home: &Path) -> [u8; 32] {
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

#[cfg(windows)]
struct AppServerChild {
    job: win32job::Job,
    process: std::process::Child,
    stdin: Option<tokio::process::ChildStdin>,
    stdout: Option<tokio::process::ChildStdout>,
}

fn spawn_app_server(
    program: &std::ffi::OsStr,
    leading_args: &[std::ffi::OsString],
    reader: &AppServerUsageReader,
    working_dir: &Path,
) -> Option<AppServerChild> {
    let mut command = Command::new(program);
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

/// Clears stale values whose reset time has already passed.
///
/// On a failed read, keeping an expired window percentage or an expired `Limited` status
/// would show an old limit forever.
fn expire_stale_snapshot(snapshot: &mut UsageSnapshot, now_epoch_seconds: u64) {
    for window in &mut snapshot.windows {
        if window
            .resets_at_epoch_seconds
            .is_some_and(|reset| reset <= now_epoch_seconds)
        {
            window.used_percent = None;
        }
    }
    if snapshot.status == UsageStatus::Limited
        && snapshot
            .resets_at_epoch_seconds
            .is_some_and(|reset| reset <= now_epoch_seconds)
    {
        snapshot.status = if snapshot.windows.is_empty() {
            UsageStatus::Unknown
        } else {
            UsageStatus::Available
        };
    }
}

/// Parses `Retry-After` as delta-seconds or an HTTP date, capped at one hour.
fn retry_after(response: &reqwest::Response) -> Option<Duration> {
    let value = response.headers().get(RETRY_AFTER)?.to_str().ok()?;
    parse_retry_after(value, SystemTime::now())
}

fn parse_retry_after(value: &str, now: SystemTime) -> Option<Duration> {
    let value = value.trim();
    let wait = if let Ok(seconds) = value.parse::<u64>() {
        Duration::from_secs(seconds)
    } else {
        let at = httpdate::parse_http_date(value).ok()?;
        at.duration_since(now).ok()?
    };
    if wait.is_zero() {
        return None;
    }
    Some(wait.min(MAX_RATE_LIMIT_WAIT))
}

/// Waits until there is demand (`wanted`), or until there is none.
async fn demanded(demand: &mut watch::Receiver<usize>, wanted: bool) {
    // The sender lives in the manager, which the poller keeps alive.
    drop(demand.wait_for(|count| (*count > 0) == wanted).await);
}

fn observed_at_epoch_ms() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
}

fn wire_window(window: UsageWindow) -> UsageWindowDto {
    UsageWindowDto {
        id: window.id,
        label: window.label,
        duration_seconds: window.duration_seconds,
        used_percent: window.used_percent,
        resets_at_epoch_seconds: window.resets_at_epoch_seconds,
    }
}

#[cfg(test)]
mod tests;
