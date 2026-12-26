use std::sync::Arc;
use std::time::Duration;

use reqwest::StatusCode;
use reqwest::header::{AUTHORIZATION, HeaderValue};
use sha2::{Digest as _, Sha256};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use zaino_harness::{AccountReader, Harness, HttpUsageReader, UsageWindow};

use super::poll_state::{Fetch, PollAction, PollState, retry_after};
use super::{MAX_REPLY_BYTES, UsageManager, demanded};

fn drain_accounts(
    account_rx: &mut mpsc::UnboundedReceiver<(u64, Fetch<()>)>,
    state: &mut PollState,
) {
    while let Ok((pass, outcome)) = account_rx.try_recv() {
        state.on_account_outcome(pass, &outcome, Instant::now());
    }
}

async fn wait_for_poll(
    shutdown: &CancellationToken,
    demand: &mut tokio::sync::watch::Receiver<usize>,
    wake: &mut tokio::sync::watch::Receiver<u64>,
    account_rx: &mut mpsc::UnboundedReceiver<(u64, Fetch<()>)>,
    state: &mut PollState,
) -> Option<bool> {
    tokio::select! {
        () = shutdown.cancelled() => return None,
        () = demanded(demand, true) => {}
    }
    drain_accounts(account_rx, state);
    if wake.has_changed().unwrap_or(false) {
        let _ = wake.borrow_and_update();
        state.on_manual_refresh();
    }
    let Some(at) = state.next_read() else {
        return Some(true);
    };
    tokio::select! {
        biased;
        () = shutdown.cancelled() => return None,
        result = wake.changed() => {
            if result.is_ok() {
                state.on_manual_refresh();
            }
            return Some(false);
        }
        outcome = account_rx.recv() => {
            if let Some((pass, outcome)) = outcome {
                state.on_account_outcome(pass, &outcome, Instant::now());
            }
            return Some(false);
        }
        () = demanded(demand, false) => return Some(false),
        () = tokio::time::sleep_until(at) => {}
    }
    drain_accounts(account_rx, state);
    Some(state.next_read().is_none_or(|at| Instant::now() >= at))
}

impl UsageManager {
    async fn start_http_pass(
        &self,
        harness: Harness,
        state: &mut PollState,
        token: Option<(HeaderValue, [u8; 32])>,
        account_tasks: &mut JoinSet<()>,
        revision: u64,
    ) -> Option<(u64, HeaderValue, [u8; 32])> {
        let now = Instant::now();
        Some(
            match state.on_token(token.as_ref().map(|(_, digest)| *digest), now) {
                PollAction::StartPass(pass) => {
                    let (auth, token_digest) = token?;
                    (pass, auth, token_digest)
                }
                PollAction::ClearAndWait(_) => {
                    account_tasks.abort_all();
                    // With nothing to clear, a Client gets no change notification.
                    if self.has_reading(harness).await {
                        self.publish_windows(harness, Vec::new(), None, revision)
                            .await;
                    }
                    return None;
                }
                PollAction::Wait(_) => {
                    account_tasks.abort_all();
                    return None;
                }
            },
        )
    }

    async fn record_account(
        &self,
        harness: Harness,
        token_digest: [u8; 32],
        revision: u64,
        outcome: Fetch<String>,
    ) -> Fetch<()> {
        match outcome {
            Fetch::Read(account) => {
                self.publish_account(harness, account, token_digest, revision)
                    .await;
                Fetch::Read(())
            }
            Fetch::RateLimited(wait) => Fetch::RateLimited(wait),
            Fetch::Refused => Fetch::Refused,
            Fetch::Failed => Fetch::Failed,
        }
    }

    pub(super) async fn run_http_poller(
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
            match wait_for_poll(
                &shutdown,
                &mut demand,
                &mut wake,
                &mut account_rx,
                &mut state,
            )
            .await
            {
                None => break,
                Some(false) => continue,
                Some(true) => {}
            }
            let revision = self.revision(harness).await;
            let token = tokio::select! {
                () = shutdown.cancelled() => break,
                token = self.load_bearer_token(reader.token_var) => token,
            };
            let Some((pass, auth, token_digest)) = self
                .start_http_pass(harness, &mut state, token, &mut account_tasks, revision)
                .await
            else {
                continue;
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
                    let result = account_usage
                        .record_account(harness, token_digest, revision, outcome)
                        .await;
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

    pub(super) async fn load_bearer_token(
        &self,
        token_var: &str,
    ) -> Option<(HeaderValue, [u8; 32])> {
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
    pub(super) async fn read_http(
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

    pub(super) async fn read_account_with_auth(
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
