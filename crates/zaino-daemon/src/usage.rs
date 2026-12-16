//! Executes Usage limit reads without involving ACP Sessions.

use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::header::{AUTHORIZATION, HeaderValue};
use tokio::io::AsyncReadExt as _;
use tokio::process::Command;
use tokio::sync::{Mutex, RwLock, broadcast};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use zaino_harness::{
    CommandUsageReader, Harness, HttpUsageReader, LimitSignal, UsageReader, UsageWindow,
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
    notifications: broadcast::Sender<JsonRpcNotification>,
}

#[derive(Default)]
struct Observation {
    snapshot: UsageSnapshot,
    revision: u64,
}

impl UsageManager {
    pub(crate) fn new(
        paths: DaemonPaths,
        notifications: broadcast::Sender<JsonRpcNotification>,
    ) -> Self {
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
                loop {
                    let revision = usage.revision(harness).await;
                    let (windows, account) = tokio::select! {
                        () = shutdown.cancelled() => break,
                        result = async {
                            tokio::join!(
                                usage.read_http(reader, base_url),
                                usage.read_account(harness, &shutdown),
                            )
                        } => result,
                    };
                    usage
                        .publish(harness, windows.unwrap_or_default(), account, revision)
                        .await;
                    tokio::select! {
                        () = shutdown.cancelled() => break,
                        () = tokio::time::sleep(Duration::from_secs(seconds)) => {}
                    }
                }
            });
        }
        tasks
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
        let (windows, account) = tokio::join!(
            self.read_command(reader, cancellation),
            self.read_account(harness, cancellation),
        );
        if cancellation.is_cancelled() {
            return Err(cancelled());
        }
        self.publish(harness, windows.unwrap_or_default(), account, revision)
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

    async fn read_account(
        &self,
        harness: Harness,
        cancellation: &CancellationToken,
    ) -> Option<String> {
        let reader = harness.account_reader()?;
        let body = self
            .run_command_json(reader.program, reader.args, cancellation)
            .await?;
        (reader.parse)(&body)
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
        let home = self.paths.home_dir();
        let mut child = command
            .args(args)
            .current_dir(home)
            .env("HOME", home)
            .env("USERPROFILE", home)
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
        let mut snapshots = self.snapshots.write().await;
        let Some(record) = snapshots.get_mut(&harness) else {
            return;
        };
        if let Some(window) = limit.window {
            let windows = &mut record.snapshot.windows;
            windows.retain(|previous| previous.id != window.id);
            windows.push(wire_window(window));
        }
        record.revision += 1;
        record.snapshot.status = UsageStatus::Limited;
        record.snapshot.observed_at_epoch_ms = observed_at_epoch_ms();
        record.snapshot.resets_at_epoch_seconds = limit.resets_at_epoch_seconds;
        self.notify(harness);
    }

    async fn publish(
        &self,
        harness: Harness,
        windows: Vec<UsageWindow>,
        account: Option<String>,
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
        record.snapshot.account = account;
        record.snapshot.observed_at_epoch_ms = observed_at_epoch_ms();
        record.snapshot.resets_at_epoch_seconds = None;
        record.snapshot.windows = windows.into_iter().map(wire_window).collect();
        self.notify(harness);
    }

    fn notify(&self, harness: Harness) {
        drop(self.notifications.send(JsonRpcNotification::new(
            NOTIFY_USAGE_CHANGED,
            serde_json::json!({"harness": harness.as_str()}),
        )));
    }

    async fn read_http(
        &self,
        reader: &HttpUsageReader,
        base_url: &str,
    ) -> Option<Vec<UsageWindow>> {
        let client = self.http.as_ref()?;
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
            .extend(reader.path.split('/'));
        let paths = self.paths.clone();
        let token_var = reader.token_var;
        let auth = tokio::task::spawn_blocking(move || {
            let (secrets, _) = load_secrets(&paths).ok()?;
            let token = secrets.get(token_var)?.trim();
            if token.is_empty() {
                return None;
            }
            let mut auth = HeaderValue::from_str(&format!("Bearer {token}")).ok()?;
            auth.set_sensitive(true);
            Some(auth)
        })
        .await
        .ok()??;

        // An upstream error body or an HTTP error may contain request data.
        // Publish only normalized windows, and keep transport details in this function.
        let mut request = client.get(url).header(AUTHORIZATION, auth);
        for (name, value) in reader.headers {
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
        let body = serde_json::from_slice(&body).ok()?;
        Some((reader.parse)(&body))
    }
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
