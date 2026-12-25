//! Executes Usage limit reads without involving ACP Sessions.

use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::StatusCode;
use reqwest::header::{AUTHORIZATION, HeaderValue, RETRY_AFTER};
use sha2::{Digest as _, Sha256};
use tokio::io::AsyncReadExt as _;
use tokio::process::Command;
use tokio::sync::{Mutex, RwLock, mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use zaino_harness::{
    AccountReader, CommandUsageReader, Harness, HttpUsageReader, LimitSignal, UsageReader,
    UsageWindow,
};
use zaino_protocol::{
    HarnessKind, JsonRpcError, JsonRpcNotification, NOTIFY_USAGE_CHANGED, UsageGetResult,
    UsageSnapshot, UsageStatus, UsageWindowDto,
};

use crate::generate::load_secrets;
#[cfg(test)]
use crate::generate::load_secrets_with_env;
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
/// Consecutive 401 or 403 responses for one token that stop automatic reads.
const REFUSAL_LIMIT: u32 = 2;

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

fn apply_account_outcome(
    pass: u64,
    outcome: &Fetch<()>,
    backoff: &mut Backoff,
    rate_limited_until: &mut Option<Instant>,
    next_read: &mut Option<Instant>,
) {
    match outcome {
        Fetch::RateLimited(retry_after) => {
            let Some(deadline) = backoff.record(pass, *retry_after, Instant::now()) else {
                return;
            };
            *rate_limited_until =
                Some(rate_limited_until.map_or(deadline, |current| current.max(deadline)));
            *next_read = *rate_limited_until;
        }
        Fetch::Read(()) | Fetch::Refused | Fetch::Failed => {}
    }
}

pub(crate) struct UsageManager {
    paths: DaemonPaths,
    http: Option<reqwest::Client>,
    snapshots: RwLock<HashMap<Harness, Observation>>,
    manual_read: Mutex<()>,
    notifications: crate::notify::Notifier,
    /// Number of connected Clients and running turns.
    demand: watch::Sender<usize>,
    #[cfg(test)]
    use_process_env: bool,
    /// Latest pass whose concurrent account read has been applied by the poller.
    #[cfg(test)]
    account_settled: watch::Sender<u64>,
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
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(READ_TIMEOUT)
            .build()
            .ok();
        Self {
            paths,
            http,
            manual_read: Mutex::new(()),
            notifications,
            demand: watch::Sender::new(0),
            #[cfg(test)]
            use_process_env: true,
            #[cfg(test)]
            account_settled: watch::Sender::new(0),
            snapshots: RwLock::new(
                Harness::ALL
                    .into_iter()
                    .map(|harness| {
                        let mut record = Observation::default();
                        match harness.usage_reader() {
                            UsageReader::Http(reader) => {
                                record.snapshot.default_thresholds = reader
                                    .default_thresholds
                                    .iter()
                                    .map(|&(id, threshold)| (id.to_owned(), threshold))
                                    .collect();
                            }
                            UsageReader::Command(_) => record.snapshot.manual_refresh = true,
                        }
                        (harness, record)
                    })
                    .collect(),
            ),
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
            let UsageReader::Http(reader) = harness.usage_reader() else {
                continue;
            };
            let usage = Arc::clone(self);
            let shutdown = shutdown.clone();
            tasks.spawn(async move {
                let settings = usage.paths.programs().usage(harness.as_str());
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
                let mut demand = usage.demand.subscribe();
                let mut next_read: Option<Instant> = None;
                let mut rate_limited_until: Option<Instant> = None;
                let mut backoff = Backoff::default();
                let mut pass_seq: u64 = 0;
                let mut refused: Option<([u8; 32], u32)> = None;
                loop {
                    // Without a Client or a running turn there is no timer and no read.
                    tokio::select! {
                        () = shutdown.cancelled() => break,
                        () = demanded(&mut demand, true) => {}
                    }
                    while let Ok((pass, outcome)) = account_rx.try_recv() {
                        apply_account_outcome(
                            pass,
                            &outcome,
                            &mut backoff,
                            &mut rate_limited_until,
                            &mut next_read,
                        );
                        #[cfg(test)]
                        usage.account_settled.send_modify(|settled| {
                            *settled = (*settled).max(pass);
                        });
                    }
                    if let Some(at) = next_read {
                        tokio::select! {
                            biased;
                            () = shutdown.cancelled() => break,
                            outcome = account_rx.recv() => {
                                if let Some((pass, outcome)) = outcome {
                                    apply_account_outcome(
                                        pass,
                                        &outcome,
                                        &mut backoff,
                                        &mut rate_limited_until,
                                        &mut next_read,
                                    );
                                    #[cfg(test)]
                                    usage.account_settled.send_modify(|settled| {
                                        *settled = (*settled).max(pass);
                                    });
                                }
                                continue;
                            }
                            () = demanded(&mut demand, false) => continue,
                            () = tokio::time::sleep_until(at) => {}
                        }
                        while let Ok((pass, outcome)) = account_rx.try_recv() {
                            apply_account_outcome(
                                pass,
                                &outcome,
                                &mut backoff,
                                &mut rate_limited_until,
                                &mut next_read,
                            );
                            #[cfg(test)]
                            usage.account_settled.send_modify(|settled| {
                                *settled = (*settled).max(pass);
                            });
                        }
                        if next_read.is_some_and(|at| Instant::now() < at) {
                            continue;
                        }
                    }
                    let revision = usage.revision(harness).await;
                    let token = tokio::select! {
                        () = shutdown.cancelled() => break,
                        token = usage.load_bearer_token(reader.token_var) => token,
                    };
                    let Some((auth, token_digest)) = token else {
                        account_tasks.abort_all();
                        // With nothing to clear, a Client gets no change notification.
                        if usage.has_reading(harness).await {
                            usage
                                .publish_windows(harness, Vec::new(), None, revision)
                                .await;
                        }
                        rate_limited_until = None;
                        next_read = Some(Instant::now() + interval);
                        continue;
                    };
                    if let Some((digest, _)) = refused
                        && digest != token_digest
                    {
                        refused = None;
                    }
                    if refused.is_some_and(|(_, count)| count >= REFUSAL_LIMIT) {
                        account_tasks.abort_all();
                        // Any 401 or 403 stop ends only after the token changes.
                        rate_limited_until = None;
                        next_read = Some(Instant::now() + interval);
                        continue;
                    }
                    pass_seq = pass_seq.wrapping_add(1);
                    let pass = pass_seq;

                    if let Some(account_reader) = harness.account_reader() {
                        account_tasks.abort_all();
                        let account_base = settings
                            .and_then(|entry| entry.base_url.as_deref())
                            .unwrap_or(account_reader.base_url)
                            .to_owned();
                        let account_usage = Arc::clone(&usage);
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
                        result = usage.read_http_with_auth(reader, base_url, auth) => result,
                    };
                    let now = Instant::now();
                    let (windows, next) = match result {
                        Fetch::Read(windows) => {
                            backoff.reset(pass);
                            rate_limited_until = None;
                            refused = None;
                            (windows, now + interval)
                        }
                        Fetch::RateLimited(retry_after) => {
                            let deadline = backoff.record(pass, retry_after, now).map_or(
                                now + interval,
                                |deadline| {
                                    rate_limited_until
                                        .map_or(deadline, |current| current.max(deadline))
                                },
                            );
                            rate_limited_until = Some(deadline);
                            (Vec::new(), deadline)
                        }
                        Fetch::Refused => {
                            let count = match refused {
                                Some((digest, count)) if digest == token_digest => {
                                    count.saturating_add(1)
                                }
                                _ => 1,
                            };
                            refused = Some((token_digest, count));
                            rate_limited_until = None;
                            (Vec::new(), now + interval)
                        }
                        Fetch::Failed => {
                            rate_limited_until = None;
                            (Vec::new(), now + interval)
                        }
                    };
                    usage
                        .publish_windows(harness, windows, Some(token_digest), revision)
                        .await;
                    next_read = Some(next);
                }
            });
        }
        tasks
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
        let UsageReader::Command(reader) = harness.usage_reader() else {
            return Err(JsonRpcError::domain_error(
                "manual Usage refresh is unavailable",
            ));
        };
        let cancelled = || JsonRpcError::domain_error("Usage refresh cancelled");
        let _read = tokio::select! {
            biased;
            () = cancellation.cancelled() => return Err(cancelled()),
            lock = self.manual_read.lock() => lock,
        };
        let revision = self.revision(harness).await;
        let windows = self.read_command(reader, cancellation).await;
        if cancellation.is_cancelled() {
            return Err(cancelled());
        }
        self.publish_windows(harness, windows.unwrap_or_default(), None, revision)
            .await;
        Ok(self.get().await)
    }

    async fn read_command(
        &self,
        reader: &CommandUsageReader,
        cancellation: &CancellationToken,
    ) -> Option<Vec<UsageWindow>> {
        let body = self
            .run_command_json(reader.program, reader.args, cancellation)
            .await?;
        Some((reader.parse)(&body))
    }

    async fn run_command_json(
        &self,
        program: &str,
        args: &[&str],
        cancellation: &CancellationToken,
    ) -> Option<serde_json::Value> {
        let mut command = self
            .paths
            .programs()
            .session_override(Path::new(program))
            .map_or_else(
                || Command::new(program),
                |program| {
                    let mut command = Command::new(program.command());
                    command.args(program.leading_args());
                    command
                },
            );
        for harness in Harness::ALL {
            if let UsageReader::Http(http) = harness.usage_reader() {
                command.env_remove(http.token_var);
            }
        }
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
        record.snapshot.observed_at_epoch_ms = event_at_epoch_ms.or_else(observed_at_epoch_ms);
        record.snapshot.resets_at_epoch_seconds = resets_at_epoch_seconds;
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
        if token_digest.is_none() || record.account_token_digest != token_digest {
            record.snapshot.account = None;
            record.account_token_digest = None;
        }
        record.snapshot.observed_at_epoch_ms = observed_at_epoch_ms();
        record.snapshot.resets_at_epoch_seconds = None;
        record.snapshot.windows = windows.into_iter().map(wire_window).collect();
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

    async fn load_bearer_token(&self, token_var: &str) -> Option<(HeaderValue, [u8; 32])> {
        let paths = self.paths.clone();
        let token_var = token_var.to_owned();
        #[cfg(test)]
        let use_process_env = self.use_process_env;
        tokio::task::spawn_blocking(move || {
            #[cfg(test)]
            let (secrets, _) = if use_process_env {
                load_secrets(&paths).ok()?
            } else {
                load_secrets_with_env(&paths, []).ok()?
            };
            #[cfg(not(test))]
            let (secrets, _) = load_secrets(&paths).ok()?;
            let token = secrets.get(&token_var)?.trim();
            if token.is_empty() {
                return None;
            }
            let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
            let mut auth = HeaderValue::from_str(&format!("Bearer {token}")).ok()?;
            auth.set_sensitive(true);
            Some((auth, digest))
        })
        .await
        .ok()?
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
