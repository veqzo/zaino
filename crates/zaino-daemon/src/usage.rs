//! Executes Usage limit reads without involving ACP Sessions.

use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::io::AsyncReadExt as _;
use tokio::sync::{Mutex, RwLock, watch};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use zaino_harness::{
    CommandUsageReader, Harness, LimitSignal, LoginError, LoginInputs, UnsupportedReason,
    UsageSource, UsageWindow,
};
use zaino_protocol::{
    HarnessKind, JsonRpcError, JsonRpcNotification, NOTIFY_USAGE_CHANGED, UsageGetResult,
    UsageSnapshot, UsageStatus, UsageWindowDto,
};

use self::app_server::strip_secret_env;
use self::poll_state::{Fetch, expire_stale_snapshot};
use crate::generate::load_secrets;
use crate::paths::DaemonPaths;

mod app_server;
mod http;
mod poll_state;

const READ_TIMEOUT: Duration = Duration::from_secs(18);
const MAX_REPLY_BYTES: usize = 1024 * 1024;

/// Supplies Machine secrets for sessionless Usage reads.
pub(crate) type SecretSource =
    Arc<dyn Fn(&DaemonPaths) -> Option<zaino_config::SecretMap> + Send + Sync>;

pub(crate) enum UsageEvent {
    Limited {
        harness: Harness,
        window: Option<String>,
        reset: Option<u64>,
        run: Option<crate::session::Run>,
    },
    Read(Harness, Vec<UsageWindowDto>),
}

pub(crate) struct UsageManager {
    pub(crate) events: std::sync::OnceLock<tokio::sync::mpsc::UnboundedSender<UsageEvent>>,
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
            events: std::sync::OnceLock::new(),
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
                return self.run_resolved_poller(harness, source, shutdown).await;
            }
            tokio::select! {
                () = shutdown.cancelled() => break,
                _ = wake.changed() => {}
                () = demanded(&mut demand, false) => {}
                () = tokio::time::sleep(interval) => {}
            }
        }
    }

    async fn run_resolved_poller(
        self: Arc<Self>,
        harness: Harness,
        source: UsageSource,
        shutdown: CancellationToken,
    ) {
        let mut snapshots = self.snapshots.write().await;
        if let Some(record) = snapshots.get_mut(&harness) {
            apply_source_metadata(&mut record.snapshot, source);
        }
        drop(snapshots);
        match source {
            UsageSource::Http(reader) => {
                self.run_http_poller(harness, reader, shutdown).await;
            }
            UsageSource::AppServer(reader) => {
                self.run_app_server_poller(harness, reader, shutdown).await;
            }
            UsageSource::Command(_) => (),
            UsageSource::Unsupported(reason) => {
                tracing::debug!(
                    harness = harness.as_str(),
                    ?reason,
                    "Usage reader unsupported for current login"
                );
                self.mark_unsupported(harness).await;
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
        let mut command = crate::arena::async_child(program.command());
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

    #[cfg(test)]
    pub(crate) async fn observe_limit(&self, harness: Harness, limit: LimitSignal) {
        self.turn_limit(harness, limit, None).await;
    }

    pub(crate) async fn turn_limit(
        &self,
        harness: Harness,
        limit: LimitSignal,
        run: Option<crate::session::Run>,
    ) {
        let LimitSignal {
            window,
            resets_at_epoch_seconds,
            observed_at_epoch_ms: event_at_epoch_ms,
        } = limit;
        let mut snapshots = self.snapshots.write().await;
        let Some(record) = snapshots.get_mut(&harness) else {
            return;
        };
        if let Some(tx) = self.events.get() {
            drop(tx.send(UsageEvent::Limited {
                harness,
                window: window.as_ref().map(|w| w.id.clone()),
                reset: resets_at_epoch_seconds,
                run,
            }));
        }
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
        record.snapshot.refresh_after_sign_in = false;
        if token_digest.is_none() || record.account_token_digest != token_digest {
            record.snapshot.account = None;
            record.account_token_digest = None;
        }
        record.snapshot.observed_at_epoch_ms = observed_at_epoch_ms();
        record.snapshot.resets_at_epoch_seconds = None;
        record.snapshot.windows = windows.into_iter().map(wire_window).collect();
        if status == UsageStatus::Available
            && let Some(tx) = self.events.get()
        {
            drop(tx.send(UsageEvent::Read(harness, record.snapshot.windows.clone())));
        }
        self.notify(harness);
    }

    async fn publish_failure(&self, harness: Harness, revision: u64) {
        self.publish_stale(harness, revision, false).await;
    }

    async fn publish_stale(&self, harness: Harness, revision: u64, refresh_after_sign_in: bool) {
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
        record.snapshot.refresh_after_sign_in = refresh_after_sign_in;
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

#[test]
fn relay_token_absent_in_usage_processes() {
    let mut command = crate::arena::async_child("unused");
    command.env("ZAINO_RELAY_TOKEN", "synthetic");
    strip_secret_env(&mut command);
    assert!(
        !command
            .as_std()
            .get_envs()
            .any(|(name, value)| name == "ZAINO_RELAY_TOKEN" && value.is_some())
    );
}
