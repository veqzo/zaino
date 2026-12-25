//! Executes Usage limit reads without involving ACP Sessions.

use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::header::{AUTHORIZATION, HeaderValue};
use sha2::{Digest as _, Sha256};
use tokio::io::AsyncReadExt as _;
use tokio::process::Command;
use tokio::sync::{Mutex, RwLock, watch};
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
use crate::paths::DaemonPaths;

const READ_TIMEOUT: Duration = Duration::from_secs(18);
const MAX_REPLY_BYTES: usize = 1024 * 1024;

pub(crate) struct UsageManager {
    paths: DaemonPaths,
    http: Option<reqwest::Client>,
    snapshots: RwLock<HashMap<Harness, Observation>>,
    manual_read: Mutex<()>,
    notifications: crate::notify::Notifier,
    /// Number of connected Clients and running turns.
    demand: watch::Sender<usize>,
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
                let mut demand = usage.demand.subscribe();
                let mut read_at: Option<Instant> = None;
                loop {
                    // Without a Client or a running turn there is no timer and no read.
                    tokio::select! {
                        () = shutdown.cancelled() => break,
                        () = demanded(&mut demand, true) => {}
                    }
                    if let Some(at) = read_at {
                        tokio::select! {
                            () = shutdown.cancelled() => break,
                            () = demanded(&mut demand, false) => continue,
                            () = tokio::time::sleep_until(at + interval) => {}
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
                        read_at = Some(Instant::now());
                        continue;
                    };

                    if let Some(account_reader) = harness.account_reader() {
                        account_tasks.abort_all();
                        let account_base = settings
                            .and_then(|entry| entry.base_url.as_deref())
                            .unwrap_or(account_reader.base_url)
                            .to_owned();
                        let account_usage = Arc::clone(&usage);
                        let account_shutdown = shutdown.clone();
                        let account_auth = auth.clone();
                        account_tasks.spawn(async move {
                            let account = tokio::select! {
                                () = account_shutdown.cancelled() => return,
                                account = account_usage.read_account_with_auth(
                                    account_reader,
                                    &account_base,
                                    account_auth,
                                ) => account,
                            };
                            if let Some(account) = account {
                                account_usage
                                    .publish_account(harness, account, token_digest, revision)
                                    .await;
                            }
                        });
                    }

                    let windows = tokio::select! {
                        () = shutdown.cancelled() => break,
                        windows = usage.read_http_with_auth(reader, base_url, auth) => windows,
                    };
                    usage
                        .publish_windows(
                            harness,
                            windows.unwrap_or_default(),
                            Some(token_digest),
                            revision,
                        )
                        .await;
                    read_at = Some(Instant::now());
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
        tokio::task::spawn_blocking(move || {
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
    ) -> Option<serde_json::Value> {
        let client = self.http.as_ref()?;
        // An upstream error body or an HTTP error may contain request data.
        // Publish only normalized data, and keep transport details in this function.
        let mut request = client.get(url).header(AUTHORIZATION, auth);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let mut response = request.send().await.ok()?;
        if !response.status().is_success() {
            return None;
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if body.len() + chunk.len() > MAX_REPLY_BYTES {
                return None;
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&body).ok()
    }

    #[cfg(test)]
    async fn read_http(
        &self,
        reader: &HttpUsageReader,
        base_url: &str,
    ) -> Option<Vec<UsageWindow>> {
        let (auth, _) = self.load_bearer_token(reader.token_var).await?;
        self.read_http_with_auth(reader, base_url, auth).await
    }

    async fn read_http_with_auth(
        &self,
        reader: &HttpUsageReader,
        base_url: &str,
        auth: HeaderValue,
    ) -> Option<Vec<UsageWindow>> {
        let url = Self::validated_url(base_url, reader.path)?;
        let body = self.fetch_json(url, auth, reader.headers).await?;
        Some((reader.parse)(&body))
    }

    async fn read_account_with_auth(
        &self,
        reader: &AccountReader,
        base_url: &str,
        auth: HeaderValue,
    ) -> Option<String> {
        let url = Self::validated_url(base_url, reader.path)?;
        let body = self.fetch_json(url, auth, reader.headers).await?;
        (reader.parse)(&body)
    }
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
