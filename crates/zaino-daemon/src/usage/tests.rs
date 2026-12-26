use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::sync::Mutex as StdMutex;

use anyhow::Context as _;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

use super::*;
use crate::paths::PathOverrides;

const TOKEN: &str = "synthetic-usage-guard-value";
const TOKEN_2: &str = "synthetic-usage-guard-value-2";

fn reader() -> &'static HttpUsageReader {
    Harness::ALL
        .into_iter()
        .find_map(|harness| match harness.usage_reader() {
            UsageReader::Http(reader) => Some(reader),
            UsageReader::Command(_) | UsageReader::Unsupported => None,
        })
        .unwrap()
}

fn http_harness_id() -> &'static str {
    Harness::ALL
        .into_iter()
        .find(|harness| matches!(harness.usage_reader(), UsageReader::Http(_)))
        .unwrap()
        .as_str()
}

fn account_reader() -> &'static AccountReader {
    Harness::ALL
        .into_iter()
        .find_map(Harness::account_reader)
        .unwrap()
}

fn manager(home: &Path) -> anyhow::Result<UsageManager> {
    manager_with_settings(home, "")
}

fn manager_with_settings(home: &Path, settings: &str) -> anyhow::Result<UsageManager> {
    let config_dir = home.join("config");
    std::fs::create_dir_all(&config_dir)?;
    if !settings.is_empty() {
        std::fs::write(config_dir.join("daemon.toml"), settings)?;
    }
    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home.to_owned()),
        config_dir: Some(config_dir),
        ..PathOverrides::default()
    })?;
    write_token(&paths, TOKEN)?;
    let mut manager = UsageManager::new(paths, crate::notify::Notifier::default());
    manager.use_process_env = false;
    Ok(manager)
}

fn write_token(paths: &DaemonPaths, token: &str) -> anyhow::Result<()> {
    std::fs::write(
        paths.env_file_path(),
        format!("{}={token}\n", reader().token_var),
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(
            paths.env_file_path(),
            std::fs::Permissions::from_mode(0o600),
        )?;
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct Reply {
    status: &'static str,
    headers: Vec<(String, String)>,
    body: String,
}

impl Reply {
    fn new(status: &'static str, headers: &[(&str, &str)], body: impl Into<String>) -> Self {
        Self {
            status,
            headers: headers
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
            body: body.into(),
        }
    }

    fn with_headers(
        status: &'static str,
        headers: Vec<(String, String)>,
        body: impl Into<String>,
    ) -> Self {
        Self {
            status,
            headers,
            body: body.into(),
        }
    }

    fn ok_usage(percent: f64) -> Self {
        Self::new(
            "200 OK",
            &[],
            format!(r#"{{"five_hour":{{"utilization":{percent}}}}}"#),
        )
    }
}

#[derive(Clone)]
struct RecordedRequest {
    path: String,
    token: Option<String>,
    at: Instant,
}

impl std::fmt::Debug for RecordedRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecordedRequest")
            .field("path", &self.path)
            .field("token", &self.token.as_ref().map(|_| "[redacted]"))
            .field("at", &self.at)
            .finish()
    }
}

fn assert_token_eq(actual: Option<&str>, expected: &str, label: &str) {
    let matched = actual == Some(expected);
    let state = if actual.is_some() {
        "present (redacted)"
    } else {
        "missing"
    };
    assert!(matched, "{label} bearer token mismatch: {state}");
}

struct FakeServer {
    address: std::net::SocketAddr,
    queues: Arc<StdMutex<HashMap<String, VecDeque<Reply>>>>,
    fallback: Arc<StdMutex<HashMap<String, Reply>>>,
    reply_delay: Arc<StdMutex<Duration>>,
    requests: mpsc::UnboundedReceiver<anyhow::Result<RecordedRequest>>,
    task: tokio::task::JoinHandle<()>,
}

impl FakeServer {
    #[expect(
        clippy::disallowed_methods,
        reason = "Unit test HTTP fixture accepts raw connections"
    )]
    async fn start() -> anyhow::Result<Self> {
        let socket = TcpListener::bind("127.0.0.1:0").await?;
        let address = socket.local_addr()?;
        let queues = Arc::new(StdMutex::new(HashMap::<String, VecDeque<Reply>>::new()));
        let fallback = Arc::new(StdMutex::new(HashMap::<String, Reply>::new()));
        let reply_delay = Arc::new(StdMutex::new(Duration::ZERO));
        let (tx, requests) = mpsc::unbounded_channel();
        let queues_task = Arc::clone(&queues);
        let fallback_task = Arc::clone(&fallback);
        let delay_task = Arc::clone(&reply_delay);
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = socket.accept().await {
                let tx = tx.clone();
                let queues = Arc::clone(&queues_task);
                let fallback = Arc::clone(&fallback_task);
                let reply_delay = Arc::clone(&delay_task);
                tokio::spawn(async move {
                    if let Err(err) =
                        serve_fake_request(stream, &tx, &queues, &fallback, &reply_delay).await
                    {
                        let _sent = tx.send(Err(err));
                    }
                });
            }
        });
        Ok(Self {
            address,
            queues,
            fallback,
            reply_delay,
            requests,
            task,
        })
    }

    fn delay_replies(&self, delay: Duration) {
        *self.reply_delay.lock().unwrap() = delay;
    }

    fn base_url(&self) -> String {
        format!("http://{}", self.address)
    }

    fn reply(&self, path: &str, reply: Reply) {
        self.fallback.lock().unwrap().insert(path.to_owned(), reply);
    }

    fn push(&self, path: &str, reply: Reply) {
        self.queues
            .lock()
            .unwrap()
            .entry(path.to_owned())
            .or_default()
            .push_back(reply);
    }

    fn try_next(&mut self) -> Option<anyhow::Result<RecordedRequest>> {
        self.requests.try_recv().ok()
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "Unit test HTTP fixture reads raw request lines"
)]
async fn serve_fake_request(
    stream: tokio::net::TcpStream,
    tx: &mpsc::UnboundedSender<anyhow::Result<RecordedRequest>>,
    queues: &Arc<StdMutex<HashMap<String, VecDeque<Reply>>>>,
    fallback: &Arc<StdMutex<HashMap<String, Reply>>>,
    reply_delay: &Arc<StdMutex<Duration>>,
) -> anyhow::Result<()> {
    let mut stream = BufReader::new(stream);
    let mut line = String::new();
    stream.read_line(&mut line).await?;
    let path = line
        .split_whitespace()
        .nth(1)
        .context("missing request path")?
        .to_owned();
    let mut token = None;
    loop {
        line.clear();
        if stream.read_line(&mut line).await? == 0 || line.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("authorization")
            && let Some(value) = value.trim().strip_prefix("Bearer ")
        {
            token = Some(value.to_owned());
        }
    }
    let at = Instant::now();
    let reply = {
        let mut queues = queues.lock().unwrap();
        queues.get_mut(&path).and_then(VecDeque::pop_front)
    }
    .or_else(|| fallback.lock().unwrap().get(&path).cloned())
    .with_context(|| format!("no fake reply for {path}"))?;
    let mut response = format!("HTTP/1.1 {}\r\n", reply.status);
    for (name, value) in &reply.headers {
        write!(response, "{name}: {value}\r\n").expect("write response header");
    }
    write!(
        response,
        "Content-Length: {}\r\nConnection: close\r\n\r\n{}",
        reply.body.len(),
        reply.body
    )
    .expect("write response body");
    let _sent = tx.send(Ok(RecordedRequest { path, token, at }));
    let delay = *reply_delay.lock().unwrap();
    if !delay.is_zero() {
        // Plain OS thread + oneshot so Tokio's paused clock stays free to auto-advance
        // unless the caller guards its wait on real I/O.
        let (delay_tx, delay_rx) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            std::thread::sleep(delay);
            let _done = delay_tx.send(());
        });
        let _waited = delay_rx.await;
    }
    stream.write_all(response.as_bytes()).await?;
    stream.flush().await?;
    Ok(())
}

/// Awaits real I/O with a wall-clock guard so Tokio's paused clock cannot
/// auto-advance into `READ_TIMEOUT` while a loopback reply is still in flight.
async fn await_real_time<T>(
    label: &str,
    future: impl std::future::Future<Output = T>,
) -> anyhow::Result<T> {
    let (cancel_tx, cancel_rx) = std::sync::mpsc::channel::<()>();
    let mut guard = tokio::task::spawn_blocking(move || {
        let _waited = cancel_rx.recv_timeout(Duration::from_secs(2));
    });
    let output = tokio::select! {
        output = future => Some(output),
        _ = &mut guard => None,
    };
    let _cancelled = cancel_tx.send(());
    output.with_context(|| format!("timed out waiting for {label}"))
}

async fn expect_request(server: &mut FakeServer) -> anyhow::Result<RecordedRequest> {
    match await_real_time("a request", server.requests.recv()).await? {
        Some(request) => request,
        None => anyhow::bail!("fake server closed"),
    }
}

async fn next_pass(server: &mut FakeServer) -> anyhow::Result<(RecordedRequest, RecordedRequest)> {
    let mut usage = None;
    let mut profile = None;
    while usage.is_none() || profile.is_none() {
        let request = expect_request(server).await?;
        match request.path.as_str() {
            "/api/oauth/usage" if usage.is_none() => usage = Some(request),
            "/api/oauth/profile" if profile.is_none() => profile = Some(request),
            path => anyhow::bail!("unexpected request: {path}"),
        }
    }
    Ok((usage.unwrap(), profile.unwrap()))
}

async fn assert_no_request(server: &mut FakeServer) -> anyhow::Result<()> {
    if let Some(request) = server.try_next() {
        let request = request?;
        anyhow::bail!("unexpected request before wait ended: {request:?}");
    }
    let settle = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(80)));
    tokio::select! {
        request = server.requests.recv() => {
            let request = request.context("fake server closed")??;
            anyhow::bail!("unexpected request before wait ended: {request:?}");
        }
        result = settle => {
            result?;
            Ok(())
        }
    }
}

async fn wait_published(
    notifications: &mut tokio::sync::broadcast::Receiver<crate::notify::Outgoing>,
) -> anyhow::Result<()> {
    await_real_time("usage change notification", notifications.recv())
        .await?
        .context("missing usage change notification")?;
    Ok(())
}

fn assert_waited(actual: Duration, expected: Duration) {
    let difference = actual.abs_diff(expected);
    assert!(
        difference <= Duration::from_millis(10),
        "waited {actual:?}, expected {expected:?}"
    );
}

struct PollerFixture {
    _home: tempfile::TempDir,
    manager: Arc<UsageManager>,
    notifications: tokio::sync::broadcast::Receiver<crate::notify::Outgoing>,
    shutdown: CancellationToken,
    tasks: JoinSet<()>,
    demand: Option<UsageDemand>,
}

impl PollerFixture {
    fn start(server: &FakeServer) -> anyhow::Result<Self> {
        let home = tempfile::tempdir()?;
        let manager = Arc::new(manager_with_settings(
            home.path(),
            &format!(
                "[usage.{}]\nbase_url = \"{}\"\npoll_interval_seconds = 1\n",
                http_harness_id(),
                server.base_url()
            ),
        )?);
        let notifications = manager.notifications.subscribe();
        let shutdown = CancellationToken::new();
        let tasks = manager.start_pollers(&shutdown);
        let demand = Some(manager.demand());
        Ok(Self {
            _home: home,
            manager,
            notifications,
            shutdown,
            tasks,
            demand,
        })
    }

    fn reconnect(&mut self) {
        self.demand = None;
        self.demand = Some(self.manager.demand());
    }

    async fn wait_account_settled(&self, pass: u64) -> anyhow::Result<()> {
        let mut rx = self.manager.account_settled.subscribe();
        await_real_time(
            &format!("account read pass {pass}"),
            rx.wait_for(|&settled| settled >= pass),
        )
        .await?
        .context("account read channel closed")?;
        Ok(())
    }

    async fn finish(mut self, server: &FakeServer) {
        self.demand = None;
        self.shutdown.cancel();
        let joined = await_real_time("poller shutdown", async {
            while self.tasks.join_next().await.is_some() {}
        })
        .await;
        server.task.abort();
        assert!(joined.is_ok(), "{joined:?}");
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "Unit test HTTP fixture reads a raw authorization request"
)]
async fn authorization(socket: &TcpListener) -> anyhow::Result<(tokio::net::TcpStream, bool)> {
    let (stream, _) = socket.accept().await?;
    let mut stream = BufReader::new(stream);
    let mut authorized = false;
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).await? == 0 || line.trim().is_empty() {
            return Ok((stream.into_inner(), authorized));
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("authorization")
            && value.trim().strip_prefix("Bearer ") == Some(TOKEN)
        {
            authorized = true;
        }
    }
}

async fn refuses_base(base: &str) -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let mut manager = manager(home.path())?;
    let socket = TcpListener::bind("127.0.0.1:0").await?;
    let address = socket.local_addr()?;
    // Resolve both host names locally so removing the guard can only hit this fake.
    manager.http = Some(
        reqwest::Client::builder()
            .no_proxy()
            .resolve("usage.invalid", address)
            .resolve("localhost", address)
            .timeout(Duration::from_secs(3))
            .build()?,
    );
    let base = base.replace("PORT", &address.port().to_string());
    tokio::select! {
        biased;
        request = authorization(&socket) => {
            let (_, bearer) = request?;
            assert!(!bearer, "sent a Bearer header to a rejected base URL");
            anyhow::bail!("connected to a rejected base URL");
        }
        result = manager.read_http(reader(), &base) => assert!(result.is_none()),
    }
    Ok(())
}

#[tokio::test]
async fn refuses_plaintext_non_loopback() -> anyhow::Result<()> {
    refuses_base("http://usage.invalid:PORT").await
}

#[tokio::test]
async fn refuses_plaintext_localhost() -> anyhow::Result<()> {
    refuses_base("http://localhost:PORT").await
}

#[tokio::test]
async fn refuses_base_username() -> anyhow::Result<()> {
    refuses_base("http://synthetic@127.0.0.1:PORT").await
}

#[tokio::test]
async fn refuses_base_password() -> anyhow::Result<()> {
    refuses_base("http://:synthetic@127.0.0.1:PORT").await
}

#[tokio::test]
async fn refuses_base_query() -> anyhow::Result<()> {
    refuses_base("http://127.0.0.1:PORT?test=1").await
}

#[tokio::test]
async fn refuses_base_fragment() -> anyhow::Result<()> {
    refuses_base("http://127.0.0.1:PORT#test").await
}

#[tokio::test]
async fn does_not_follow_usage_redirect() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let manager = manager(home.path())?;
    let socket = TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", socket.local_addr()?);
    let read = manager.read_http(reader(), &base);
    let redirected = Cell::new(false);
    let serve = async {
        let (mut stream, bearer) = authorization(&socket).await?;
        assert!(
            bearer,
            "expected the synthetic Bearer header on the first request"
        );
        // A same-origin redirect would retain the Authorization header.
        stream.write_all(b"HTTP/1.1 302 Found\r\nLocation: /redirected\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await?;
        redirected.set(true);
        let (_, bearer) = authorization(&socket).await?;
        assert!(!bearer, "forwarded the Bearer header after a redirect");
        anyhow::bail!("followed the redirect");
    };
    tokio::select! {
        biased;
        result = serve => result,
        result = read => {
            assert!(redirected.get(), "the fake did not send the 302");
            assert!(result.is_none());
            Ok(())
        }
    }
}

#[tokio::test]
async fn refuses_account_plaintext_non_loopback() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let mut manager = manager(home.path())?;
    let socket = TcpListener::bind("127.0.0.1:0").await?;
    let address = socket.local_addr()?;
    manager.http = Some(
        reqwest::Client::builder()
            .no_proxy()
            .resolve("usage.invalid", address)
            .timeout(Duration::from_secs(3))
            .build()?,
    );
    let base = format!("http://usage.invalid:{}", address.port());
    let (auth, _) = manager
        .load_bearer_token(account_reader().token_var)
        .await
        .unwrap();
    tokio::select! {
        biased;
        request = authorization(&socket) => {
            let (_, bearer) = request?;
            assert!(!bearer, "sent a Bearer header to a rejected account base URL");
            anyhow::bail!("connected to a rejected account base URL");
        }
        result = manager.read_account_with_auth(account_reader(), &base, auth) => {
            assert!(matches!(result, Fetch::Failed));
        }
    }
    Ok(())
}

#[tokio::test]
async fn limit_observation_uses_the_limit_event_time() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let manager = manager(home.path())?;
    let harness = Harness::ALL
        .into_iter()
        .find(|harness| matches!(harness.usage_reader(), UsageReader::Command(_)))
        .context("missing command harness")?;
    let failure = harness
        .turn_failure("⚠ Individual quota reached. Resets in 1h.")
        .context("missing limit notice")?;
    let zaino_harness::TurnFailure::Limited(limit) = failure else {
        anyhow::bail!("expected a limited turn");
    };
    // A delayed observation must not move the reset away from the event time.
    tokio::time::sleep(Duration::from_millis(2100)).await;
    manager.observe_limit(harness, limit).await;
    let result = manager.get().await;
    let snapshot = result
        .harnesses
        .get(harness.as_str())
        .context("missing command snapshot")?;
    let observed = snapshot
        .observed_at_epoch_ms
        .context("missing observation")?
        / 1000;
    let reset = snapshot.resets_at_epoch_seconds.context("missing reset")?;
    assert!(
        reset.abs_diff(observed + 3600) <= 1,
        "reset {reset} and observation {observed} must come from the same event"
    );
    Ok(())
}

#[tokio::test]
async fn does_not_follow_account_redirect() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let manager = manager(home.path())?;
    let socket = TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", socket.local_addr()?);
    let (auth, _) = manager
        .load_bearer_token(account_reader().token_var)
        .await
        .unwrap();
    let read = manager.read_account_with_auth(account_reader(), &base, auth);
    let redirected = Cell::new(false);
    let serve = async {
        let (mut stream, bearer) = authorization(&socket).await?;
        assert!(
            bearer,
            "expected the synthetic Bearer header on the first account request"
        );
        stream.write_all(b"HTTP/1.1 302 Found\r\nLocation: /redirected\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await?;
        redirected.set(true);
        let (_, bearer) = authorization(&socket).await?;
        assert!(
            !bearer,
            "forwarded the Bearer header after an account redirect"
        );
        anyhow::bail!("followed the account redirect");
    };
    tokio::select! {
        biased;
        result = serve => result,
        result = read => {
            assert!(redirected.get(), "the fake did not send the 302");
            assert!(matches!(result, Fetch::Failed));
            Ok(())
        }
    }
}

#[tokio::test]
async fn rate_limit_retry_after_pauses_both_endpoints_until_deadline() -> anyhow::Result<()> {
    tokio::time::pause();
    let mut server = FakeServer::start().await?;
    server.reply("/api/oauth/profile", Reply::new("404 Not Found", &[], ""));
    server.reply("/api/oauth/usage", Reply::ok_usage(10.0));
    server.push(
        "/api/oauth/usage",
        Reply::new(
            "429 Too Many Requests",
            &[("Retry-After", "7")],
            format!("private reply body {TOKEN}"),
        ),
    );
    let mut fixture = PollerFixture::start(&server)?;

    let (usage, profile) = next_pass(&mut server).await.context("first pass")?;
    let started = usage.at;
    assert_eq!(profile.at, started);
    assert_token_eq(usage.token.as_deref(), TOKEN, "usage");
    assert_token_eq(profile.token.as_deref(), TOKEN, "profile");
    wait_published(&mut fixture.notifications).await?;

    let snapshot = fixture.manager.get().await;
    let entry = snapshot
        .harnesses
        .get(http_harness_id())
        .context("missing usage snapshot")?;
    assert_eq!(entry.status, UsageStatus::Unknown);
    assert_eq!(entry.windows, Vec::new());
    let snapshot_text = serde_json::to_string(&snapshot)?;
    assert!(
        !snapshot_text.contains(TOKEN),
        "usage snapshot contained the bearer token"
    );
    assert!(!snapshot_text.contains("private reply body"));

    // A reconnect and a refreshed token must not end the rate-limit wait.
    write_token(&fixture.manager.paths, TOKEN_2)?;
    fixture.reconnect();
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert_no_request(&mut server).await?;

    tokio::time::sleep(Duration::from_secs(1)).await;
    let (usage, profile) = next_pass(&mut server).await.context("after Retry-After")?;
    assert_waited(usage.at.duration_since(started), Duration::from_secs(7));
    assert_waited(profile.at.duration_since(started), Duration::from_secs(7));
    assert_token_eq(usage.token.as_deref(), TOKEN_2, "usage");
    assert_token_eq(profile.token.as_deref(), TOKEN_2, "profile");
    wait_published(&mut fixture.notifications).await?;

    fixture.finish(&server).await;
    Ok(())
}

#[tokio::test]
async fn account_rate_limit_pauses_both_endpoints_and_keeps_usage_windows() -> anyhow::Result<()> {
    tokio::time::pause();
    let mut server = FakeServer::start().await?;
    server.reply("/api/oauth/usage", Reply::ok_usage(42.5));
    server.reply(
        "/api/oauth/profile",
        Reply::new(
            "200 OK",
            &[],
            r#"{"account":{"email":"synthetic@example.com"}}"#,
        ),
    );
    server.push(
        "/api/oauth/profile",
        Reply::new(
            "429 Too Many Requests",
            &[("Retry-After", "7")],
            format!("private reply body {TOKEN}"),
        ),
    );
    let mut fixture = PollerFixture::start(&server)?;

    let (usage, profile) = next_pass(&mut server).await.context("first pass")?;
    let started = usage.at;
    assert_eq!(profile.at, started);
    wait_published(&mut fixture.notifications).await?;
    fixture.wait_account_settled(1).await?;

    let snapshot = fixture.manager.get().await;
    let entry = snapshot
        .harnesses
        .get(http_harness_id())
        .context("missing usage snapshot")?;
    assert_eq!(entry.status, UsageStatus::Available);
    assert_eq!(entry.windows.len(), 1);
    assert_eq!(entry.windows[0].used_percent, Some(42.5));

    write_token(&fixture.manager.paths, TOKEN_2)?;
    fixture.reconnect();
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert_no_request(&mut server).await?;

    tokio::time::sleep(Duration::from_secs(1)).await;
    let (usage, profile) = next_pass(&mut server)
        .await
        .context("after account Retry-After")?;
    assert_waited(usage.at.duration_since(started), Duration::from_secs(7));
    assert_waited(profile.at.duration_since(started), Duration::from_secs(7));
    assert_token_eq(usage.token.as_deref(), TOKEN_2, "usage");
    assert_token_eq(profile.token.as_deref(), TOKEN_2, "profile");
    wait_published(&mut fixture.notifications).await?;

    fixture.finish(&server).await;
    Ok(())
}

#[tokio::test]
async fn account_rate_limit_without_header_backs_off() -> anyhow::Result<()> {
    tokio::time::pause();
    let mut server = FakeServer::start().await?;
    server.reply("/api/oauth/usage", Reply::ok_usage(10.0));
    server.reply(
        "/api/oauth/profile",
        Reply::new(
            "200 OK",
            &[],
            r#"{"account":{"email":"synthetic@example.com"}}"#,
        ),
    );
    server.push(
        "/api/oauth/profile",
        Reply::new("429 Too Many Requests", &[], ""),
    );
    let mut fixture = PollerFixture::start(&server)?;

    let (usage, _) = next_pass(&mut server).await.context("first pass")?;
    let started = usage.at;
    wait_published(&mut fixture.notifications).await?;
    fixture.wait_account_settled(1).await?;

    tokio::time::sleep(Duration::from_secs(299)).await;
    assert_no_request(&mut server).await?;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let (usage, profile) = next_pass(&mut server)
        .await
        .context("after account backoff")?;
    assert_waited(usage.at.duration_since(started), Duration::from_secs(300));
    assert_waited(profile.at.duration_since(started), Duration::from_secs(300));
    wait_published(&mut fixture.notifications).await?;

    fixture.finish(&server).await;
    Ok(())
}

#[tokio::test]
async fn both_endpoints_rate_limited_in_one_pass_count_one_strike_with_longest_wait()
-> anyhow::Result<()> {
    tokio::time::pause();
    let mut server = FakeServer::start().await?;
    server.reply("/api/oauth/usage", Reply::ok_usage(10.0));
    server.reply(
        "/api/oauth/profile",
        Reply::new(
            "200 OK",
            &[],
            r#"{"account":{"email":"synthetic@example.com"}}"#,
        ),
    );
    server.push(
        "/api/oauth/usage",
        Reply::new("429 Too Many Requests", &[("Retry-After", "7")], ""),
    );
    server.push(
        "/api/oauth/profile",
        Reply::new("429 Too Many Requests", &[("Retry-After", "11")], ""),
    );
    server.push(
        "/api/oauth/usage",
        Reply::new("429 Too Many Requests", &[], ""),
    );
    server.push(
        "/api/oauth/profile",
        Reply::new("429 Too Many Requests", &[], ""),
    );
    let mut fixture = PollerFixture::start(&server)?;

    let (usage, profile) = next_pass(&mut server).await.context("first pass")?;
    let started = usage.at;
    assert_eq!(profile.at, started);
    wait_published(&mut fixture.notifications).await?;
    fixture.wait_account_settled(1).await?;

    tokio::time::sleep(Duration::from_secs(10)).await;
    assert_no_request(&mut server).await?;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let (usage, profile) = next_pass(&mut server)
        .await
        .context("after longest Retry-After")?;
    assert_waited(usage.at.duration_since(started), Duration::from_secs(11));
    assert_waited(profile.at.duration_since(started), Duration::from_secs(11));
    let second_started = usage.at;
    wait_published(&mut fixture.notifications).await?;
    fixture.wait_account_settled(2).await?;

    tokio::time::sleep(Duration::from_secs(899)).await;
    assert_no_request(&mut server).await?;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let (usage, profile) = next_pass(&mut server)
        .await
        .context("after second pass backoff")?;
    assert_waited(
        usage.at.duration_since(second_started),
        Duration::from_mins(15),
    );
    assert_waited(
        profile.at.duration_since(second_started),
        Duration::from_mins(15),
    );
    wait_published(&mut fixture.notifications).await?;

    fixture.finish(&server).await;
    Ok(())
}

#[tokio::test]
async fn retry_after_seconds_is_capped_at_one_hour() -> anyhow::Result<()> {
    tokio::time::pause();
    let mut server = FakeServer::start().await?;
    server.reply("/api/oauth/profile", Reply::new("404 Not Found", &[], ""));
    server.reply("/api/oauth/usage", Reply::ok_usage(10.0));
    server.push(
        "/api/oauth/usage",
        Reply::new("429 Too Many Requests", &[("Retry-After", "86400")], ""),
    );
    let mut fixture = PollerFixture::start(&server)?;

    let (usage, _) = next_pass(&mut server).await?;
    let started = usage.at;
    wait_published(&mut fixture.notifications).await?;

    tokio::time::sleep(Duration::from_secs(3599)).await;
    assert_no_request(&mut server).await?;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let (usage, profile) = next_pass(&mut server).await?;
    assert_waited(usage.at.duration_since(started), Duration::from_secs(3600));
    assert_waited(
        profile.at.duration_since(started),
        Duration::from_secs(3600),
    );
    wait_published(&mut fixture.notifications).await?;

    fixture.finish(&server).await;
    Ok(())
}

#[tokio::test]
async fn retry_after_accepts_an_http_date() -> anyhow::Result<()> {
    tokio::time::pause();
    let mut server = FakeServer::start().await?;
    server.reply("/api/oauth/profile", Reply::new("404 Not Found", &[], ""));
    server.reply("/api/oauth/usage", Reply::ok_usage(10.0));
    let retry_at = std::time::SystemTime::now() + Duration::from_secs(30);
    server.push(
        "/api/oauth/usage",
        Reply::with_headers(
            "429 Too Many Requests",
            vec![("Retry-After".to_owned(), httpdate::fmt_http_date(retry_at))],
            "",
        ),
    );
    let mut fixture = PollerFixture::start(&server)?;

    let (usage, _) = next_pass(&mut server).await?;
    let started = usage.at;
    wait_published(&mut fixture.notifications).await?;

    tokio::time::sleep(Duration::from_secs(20)).await;
    assert_no_request(&mut server).await?;
    tokio::time::sleep(Duration::from_secs(10)).await;
    let (usage, _) = next_pass(&mut server).await?;
    let elapsed = usage.at.duration_since(started);
    assert!(
        elapsed >= Duration::from_secs(25) && elapsed <= Duration::from_secs(31),
        "unexpected Retry-After date wait: {elapsed:?}"
    );
    wait_published(&mut fixture.notifications).await?;

    fixture.finish(&server).await;
    Ok(())
}

#[tokio::test]
async fn rate_limit_without_header_backs_off_to_one_hour() -> anyhow::Result<()> {
    tokio::time::pause();
    let mut server = FakeServer::start().await?;
    server.reply("/api/oauth/profile", Reply::new("404 Not Found", &[], ""));
    server.reply(
        "/api/oauth/usage",
        Reply::new("429 Too Many Requests", &[], ""),
    );
    let mut fixture = PollerFixture::start(&server)?;

    let (usage, _) = next_pass(&mut server).await?;
    let mut previous = usage.at;
    wait_published(&mut fixture.notifications).await?;

    for seconds in [300, 900, 1800, 3600, 3600] {
        tokio::time::sleep(Duration::from_secs(seconds - 1)).await;
        assert_no_request(&mut server).await?;
        tokio::time::sleep(Duration::from_secs(1)).await;
        let (usage, profile) = next_pass(&mut server).await?;
        assert_waited(
            usage.at.duration_since(previous),
            Duration::from_secs(seconds),
        );
        assert_waited(
            profile.at.duration_since(previous),
            Duration::from_secs(seconds),
        );
        wait_published(&mut fixture.notifications).await?;
        previous = usage.at;
    }

    fixture.finish(&server).await;
    Ok(())
}

async fn repeated_refusal_stops_polling_until_token_changes(
    status: &'static str,
) -> anyhow::Result<()> {
    tokio::time::pause();
    let mut server = FakeServer::start().await?;
    server.reply(
        "/api/oauth/profile",
        Reply::new(status, &[], format!("private reply body {TOKEN}")),
    );
    server.reply(
        "/api/oauth/usage",
        Reply::new(status, &[], format!("private reply body {TOKEN}")),
    );
    let mut fixture = PollerFixture::start(&server)?;

    let (usage, _) = next_pass(&mut server).await.context("first refusal")?;
    let started = usage.at;
    wait_published(&mut fixture.notifications).await?;
    let snapshot = fixture.manager.get().await;
    let entry = snapshot
        .harnesses
        .get(http_harness_id())
        .context("missing usage snapshot")?;
    assert_eq!(entry.status, UsageStatus::Unknown);
    assert_eq!(entry.windows, Vec::new());
    assert!(!serde_json::to_string(&snapshot)?.contains("private reply body"));

    tokio::time::sleep(Duration::from_secs(1)).await;
    let (usage, _) = next_pass(&mut server).await.context("second refusal")?;
    assert_waited(usage.at.duration_since(started), Duration::from_secs(1));
    wait_published(&mut fixture.notifications).await?;

    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_no_request(&mut server).await?;
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_no_request(&mut server).await?;

    write_token(&fixture.manager.paths, TOKEN_2)?;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let (usage, profile) = next_pass(&mut server).await.context("after token change")?;
    assert_token_eq(usage.token.as_deref(), TOKEN_2, "usage");
    assert_token_eq(profile.token.as_deref(), TOKEN_2, "profile");
    let elapsed = usage.at.duration_since(started);
    assert!(
        elapsed >= Duration::from_secs(7) && elapsed <= Duration::from_secs(9),
        "unexpected resume time after token change: {elapsed:?}"
    );
    wait_published(&mut fixture.notifications).await?;

    fixture.finish(&server).await;
    Ok(())
}

#[tokio::test]
async fn repeated_401_stops_polling_until_token_changes() -> anyhow::Result<()> {
    repeated_refusal_stops_polling_until_token_changes("401 Unauthorized").await
}

#[tokio::test]
async fn repeated_403_stops_polling_until_token_changes() -> anyhow::Result<()> {
    repeated_refusal_stops_polling_until_token_changes("403 Forbidden").await
}

#[test]
fn retry_after_parses_seconds_dates_and_caps() {
    let now = UNIX_EPOCH + Duration::from_secs(1_000_000);
    assert_eq!(parse_retry_after("7", now), Some(Duration::from_secs(7)));
    assert_eq!(parse_retry_after("0", now), None);
    assert_eq!(parse_retry_after("not-a-date", now), None);
    let date = now + Duration::from_secs(30);
    assert_eq!(
        parse_retry_after(&httpdate::fmt_http_date(date), now),
        Some(Duration::from_secs(30))
    );
    assert_eq!(
        parse_retry_after("86400", now),
        Some(Duration::from_secs(3600))
    );
    let past = now - Duration::from_secs(30);
    assert_eq!(parse_retry_after(&httpdate::fmt_http_date(past), now), None);
}

#[tokio::test]
async fn delayed_reply_does_not_advance_paused_clock_into_read_timeout() -> anyhow::Result<()> {
    tokio::time::pause();
    let mut server = FakeServer::start().await?;
    server.delay_replies(Duration::from_millis(50));
    server.reply("/api/oauth/profile", Reply::new("404 Not Found", &[], ""));
    server.reply("/api/oauth/usage", Reply::ok_usage(10.0));
    server.push(
        "/api/oauth/usage",
        Reply::new("429 Too Many Requests", &[("Retry-After", "7")], ""),
    );
    let mut fixture = PollerFixture::start(&server)?;

    let (usage, _) = next_pass(&mut server).await.context("first pass")?;
    let started = usage.at;
    wait_published(&mut fixture.notifications).await?;

    tokio::time::sleep(Duration::from_secs(6)).await;
    assert_no_request(&mut server).await?;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let (usage, profile) = next_pass(&mut server).await.context("after Retry-After")?;
    assert_waited(usage.at.duration_since(started), Duration::from_secs(7));
    assert_waited(profile.at.duration_since(started), Duration::from_secs(7));
    wait_published(&mut fixture.notifications).await?;

    fixture.finish(&server).await;
    Ok(())
}

#[tokio::test]
async fn late_rate_limit_from_older_pass_does_not_change_backoff() {
    tokio::time::pause();
    let now = Instant::now();
    let mut backoff = Backoff::default();
    let mut rate_limited_until = None;
    let mut next_read = None;

    // Pass 1 hits a 429; pass 2 succeeds and resets the backoff.
    assert!(backoff.record(1, None, now).is_some());
    backoff.reset(2);

    // A late account 429 from pass 1 must not start a new backoff.
    apply_account_outcome(
        1,
        &Fetch::RateLimited(Some(Duration::from_secs(30))),
        &mut backoff,
        &mut rate_limited_until,
        &mut next_read,
    );
    assert_eq!(backoff.strikes, 0);
    assert!(rate_limited_until.is_none());
    assert!(next_read.is_none());

    // A current account-only 429 from pass 2 still counts as strike 1 (#358).
    apply_account_outcome(
        2,
        &Fetch::RateLimited(None),
        &mut backoff,
        &mut rate_limited_until,
        &mut next_read,
    );
    assert_eq!(backoff.strikes, 1);
    assert_eq!(rate_limited_until, Some(now + Duration::from_mins(5)));
    assert_eq!(next_read, Some(now + Duration::from_mins(5)));

    // A late account 429 from pass 1 arriving after pass 2's strike must not bump strikes.
    apply_account_outcome(
        1,
        &Fetch::RateLimited(Some(Duration::from_mins(30))),
        &mut backoff,
        &mut rate_limited_until,
        &mut next_read,
    );
    assert_eq!(backoff.strikes, 1);
    assert_eq!(rate_limited_until, Some(now + Duration::from_mins(5)));
    assert_eq!(next_read, Some(now + Duration::from_mins(5)));
}
