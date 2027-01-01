use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::sync::Mutex as StdMutex;

use anyhow::Context as _;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::time::Instant;
use zaino_harness::{
    AccountReader, AppServerUsageReader, HttpUsageReader, LoginMode, UsageErrorKind,
};

use super::app_server::{AppServerConfig, login_file_digest};
use super::poll_state::{PollAction, PollState, parse_retry_after};
use super::*;
use crate::generate::load_secrets_with_env;
use crate::paths::PathOverrides;

const TOKEN: &str = "synthetic-usage-guard-value";
const TOKEN_2: &str = "synthetic-usage-guard-value-2";

fn http_harness_and_reader() -> (Harness, HttpUsageReader) {
    let mut secrets = zaino_config::SecretMap::new();
    for harness in Harness::ALL {
        for var in harness.secret_env_vars() {
            secrets.insert_env((*var).to_owned(), TOKEN.to_owned());
        }
    }
    Harness::ALL
        .into_iter()
        .find_map(|harness| {
            let login = harness
                .resolve_login(&LoginInputs {
                    home: Path::new("."),
                    root: Path::new("."),
                    secrets: &secrets,
                    mode: LoginMode::Private,
                })
                .ok()?;
            match harness.usage_source(&login) {
                UsageSource::Http(reader) => Some((harness, reader)),
                UsageSource::Command(_)
                | UsageSource::AppServer(_)
                | UsageSource::Unsupported(_) => None,
            }
        })
        .unwrap()
}

fn reader() -> HttpUsageReader {
    http_harness_and_reader().1
}

fn http_harness_id() -> &'static str {
    http_harness_and_reader().0.as_str()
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
    let secrets: SecretSource = Arc::new(|paths| {
        load_secrets_with_env(paths, [])
            .ok()
            .map(|(secrets, _)| secrets)
    });
    let manager = UsageManager::with_secrets(paths, crate::notify::Notifier::default(), secrets);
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
                let serve = async move {
                    let _reported =
                        serve_fake_request(stream, &tx, &queues, &fallback, &reply_delay)
                            .await
                            .map_err(|err| tx.send(Err(err)));
                };
                tokio::spawn(serve);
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
        let _waited = cancel_rx.recv_timeout(Duration::from_secs(10));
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
        let (harness, reader) = http_harness_and_reader();
        let manager = Arc::new(manager_with_settings(
            home.path(),
            &format!(
                "[usage.{}]\nbase_url = \"{}\"\npoll_interval_seconds = 1\n",
                harness.as_str(),
                server.base_url()
            ),
        )?);
        let notifications = manager.notifications.subscribe();
        let shutdown = CancellationToken::new();
        let mut tasks = JoinSet::new();
        // Start only the HTTP poller under test so other Harnesses never spawn
        // real CLIs from PATH or touch the host user profile.
        tasks.spawn({
            let manager = Arc::clone(&manager);
            let shutdown = shutdown.clone();
            async move {
                manager.run_http_poller(harness, reader, shutdown).await;
            }
        });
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

    async fn wait_account_settled(&self, _pass: u64) -> anyhow::Result<()> {
        // Yield to let the local loopback account task deliver its outcome without sleeping.
        for _ in 0..32 {
            tokio::task::yield_now().await;
        }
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
    let reader = reader();
    tokio::select! {
        biased;
        request = authorization(&socket) => {
            let (_, bearer) = request?;
            assert!(!bearer, "sent a Bearer header to a rejected base URL");
            anyhow::bail!("connected to a rejected base URL");
        }
        result = manager.read_http(&reader, &base) => assert!(result.is_none()),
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
    let reader = reader();
    let read = manager.read_http(&reader, &base);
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
        .find(|harness| {
            harness
                .program(zaino_harness::ProgramPurpose::Usage)
                .is_some()
        })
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
    let mut state = PollState::new(Duration::from_secs(60), 2);
    let digest = [1_u8; 32];

    // Pass 1 hits a 429; pass 2 succeeds and resets the backoff.
    assert_eq!(state.on_token(Some(digest), now), PollAction::StartPass(1));
    state.on_usage_outcome(1, digest, &Fetch::<()>::RateLimited(None), now);
    assert_eq!(state.on_token(Some(digest), now), PollAction::StartPass(2));
    state.on_usage_outcome(2, digest, &Fetch::Read(()), now);
    assert_eq!(state.backoff.strikes, 0);

    // A late account 429 from pass 1 must not start a new backoff.
    state.on_account_outcome(1, &Fetch::RateLimited(Some(Duration::from_secs(30))), now);
    assert_eq!(state.backoff.strikes, 0);
    assert!(state.rate_limited_until.is_none());

    // A current account-only 429 from pass 2 still counts as strike 1 (#358).
    state.on_account_outcome(2, &Fetch::RateLimited(None), now);
    assert_eq!(state.backoff.strikes, 1);
    assert_eq!(state.rate_limited_until, Some(now + Duration::from_mins(5)));
    assert_eq!(state.next_read(), Some(now + Duration::from_mins(5)));

    // A late account 429 from pass 1 arriving after pass 2's strike must not bump strikes.
    state.on_account_outcome(1, &Fetch::RateLimited(Some(Duration::from_mins(30))), now);
    assert_eq!(state.backoff.strikes, 1);
    assert_eq!(state.rate_limited_until, Some(now + Duration::from_mins(5)));
    assert_eq!(state.next_read(), Some(now + Duration::from_mins(5)));
}

#[tokio::test]
async fn poll_state_respects_refusal_limit_and_resets_on_login_change_or_refresh() {
    tokio::time::pause();
    let now = Instant::now();
    let token_a = [1_u8; 32];
    let token_b = [2_u8; 32];

    let mut two = PollState::new(Duration::from_secs(60), 2);
    for expected in [1, 2] {
        assert_eq!(
            two.on_token(Some(token_a), now),
            PollAction::StartPass(expected)
        );
        two.on_usage_outcome(expected, token_a, &Fetch::<()>::Refused, now);
    }
    assert!(matches!(
        two.on_token(Some(token_a), now),
        PollAction::Wait(_)
    ));

    // A login change restarts reads immediately.
    assert!(matches!(
        two.on_token(Some(token_b), now),
        PollAction::StartPass(_)
    ));

    let mut three = PollState::new(Duration::from_secs(60), 3);
    for expected in [1, 2, 3] {
        assert_eq!(
            three.on_token(Some(token_a), now),
            PollAction::StartPass(expected)
        );
        three.on_usage_outcome(expected, token_a, &Fetch::<()>::Refused, now);
    }
    assert!(matches!(
        three.on_token(Some(token_a), now),
        PollAction::Wait(_)
    ));

    // A manual refresh restarts reads even with the same login.
    three.on_manual_refresh();
    assert!(matches!(
        three.on_token(Some(token_a), now),
        PollAction::StartPass(_)
    ));
}

#[tokio::test]
async fn failed_read_keeps_last_good_windows_and_marks_stale() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let manager = manager(home.path())?;
    let harness = Harness::ALL
        .into_iter()
        .find(|harness| {
            harness
                .program(zaino_harness::ProgramPurpose::Usage)
                .is_some()
        })
        .context("missing command harness")?;
    let revision = manager.revision(harness).await;
    manager
        .publish_windows(
            harness,
            vec![UsageWindow {
                id: "five_hour".into(),
                label: "5-hour".into(),
                duration_seconds: Some(5 * 3600),
                used_percent: Some(42.0),
                resets_at_epoch_seconds: None,
            }],
            None,
            revision,
        )
        .await;
    manager.publish_failure(harness, revision).await;
    let snapshot = manager.get().await;
    let entry = snapshot
        .harnesses
        .get(harness.as_str())
        .context("missing snapshot")?;
    assert_eq!(entry.status, UsageStatus::Available);
    assert!(entry.stale);
    assert_eq!(entry.windows.len(), 1);
    assert_eq!(entry.windows[0].used_percent, Some(42.0));

    // A subsequent empty success clears windows and clears stale.
    manager
        .publish_windows(harness, Vec::new(), None, revision)
        .await;
    let snapshot = manager.get().await;
    let entry = snapshot
        .harnesses
        .get(harness.as_str())
        .context("missing snapshot")?;
    assert_eq!(entry.status, UsageStatus::Unknown);
    assert!(!entry.stale);
    assert_eq!(entry.windows, [] as [zaino_protocol::UsageWindowDto; 0]);
    Ok(())
}

#[tokio::test]
async fn usage_command_strips_other_harness_secret_env_vars() -> anyhow::Result<()> {
    let var = reader().token_var;
    let mut command = tokio::process::Command::new(node_program());
    command
        .arg("-e")
        .arg("process.stdout.write(process.argv.slice(1).some(k => k in process.env) ? 'present' : 'absent')")
        .arg(var);
    command.env(var, "synthetic-secret-sentinel");
    for harness in Harness::ALL {
        for name in harness.secret_env_vars() {
            command.arg(name).env(name, TOKEN);
        }
    }
    strip_secret_env(&mut command);
    let output = command.output().await?;
    assert!(output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stdout), "absent");
    Ok(())
}

#[test]
fn expire_stale_snapshot_clears_expired_percent_and_limited_status() {
    let now = 1_000_000;
    let mut snapshot = UsageSnapshot {
        status: UsageStatus::Limited,
        resets_at_epoch_seconds: Some(now),
        windows: vec![
            UsageWindowDto {
                id: "expired".into(),
                label: "Expired".into(),
                duration_seconds: Some(18_000),
                used_percent: Some(100.0),
                resets_at_epoch_seconds: Some(now - 1),
            },
            UsageWindowDto {
                id: "active".into(),
                label: "Active".into(),
                duration_seconds: Some(604_800),
                used_percent: Some(55.0),
                resets_at_epoch_seconds: Some(now + 3600),
            },
            UsageWindowDto {
                id: "no_reset".into(),
                label: "No reset".into(),
                duration_seconds: None,
                used_percent: Some(12.0),
                resets_at_epoch_seconds: None,
            },
        ],
        ..UsageSnapshot::default()
    };
    expire_stale_snapshot(&mut snapshot, now);
    assert_eq!(snapshot.status, UsageStatus::Available);
    assert_eq!(snapshot.windows[0].used_percent, None);
    assert_eq!(snapshot.windows[1].used_percent, Some(55.0));
    assert_eq!(snapshot.windows[2].used_percent, Some(12.0));

    let mut no_windows = UsageSnapshot {
        status: UsageStatus::Limited,
        resets_at_epoch_seconds: Some(now - 10),
        ..UsageSnapshot::default()
    };
    expire_stale_snapshot(&mut no_windows, now);
    assert_eq!(no_windows.status, UsageStatus::Unknown);

    let mut still_limited = UsageSnapshot {
        status: UsageStatus::Limited,
        resets_at_epoch_seconds: Some(now + 10),
        ..UsageSnapshot::default()
    };
    expire_stale_snapshot(&mut still_limited, now);
    assert_eq!(still_limited.status, UsageStatus::Limited);
}

fn fake_read_params() -> serde_json::Value {
    serde_json::json!({ "excludeResetCreditDetails": true })
}

fn fake_merge(target: &mut serde_json::Value, patch: &serde_json::Value) {
    if let (Some(dst), Some(src)) = (target.as_object_mut(), patch.as_object()) {
        for (key, value) in src {
            dst.insert(key.clone(), value.clone());
        }
    }
}

fn fake_parse(value: &serde_json::Value) -> Vec<UsageWindow> {
    let mut windows = Vec::new();
    if let Some(percent) = value["five_hour"].as_f64() {
        windows.push(UsageWindow {
            id: "five_hour".into(),
            label: "5-hour".into(),
            duration_seconds: Some(5 * 3600),
            used_percent: Some(percent),
            resets_at_epoch_seconds: None,
        });
    }
    if let Some(percent) = value["weekly"].as_f64() {
        windows.push(UsageWindow {
            id: "weekly".into(),
            label: "Weekly".into(),
            duration_seconds: Some(7 * 86400),
            used_percent: Some(percent),
            resets_at_epoch_seconds: None,
        });
    }
    windows
}

fn fake_classify_error(error: &serde_json::Value) -> UsageErrorKind {
    let message = error["message"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if error["code"].as_i64() == Some(-32600) && message.contains("authentication required") {
        UsageErrorKind::Refused
    } else if error["code"].as_i64() == Some(429) {
        UsageErrorKind::RateLimited
    } else {
        UsageErrorKind::Failed
    }
}

fn fake_app_server_reader() -> AppServerUsageReader {
    AppServerUsageReader {
        program: "fake-app-server",
        checked_home: |home| Ok(("TEST_HOME", home.to_owned())),
        args: &[],
        read_method: "account/rateLimits/read",
        read_params: fake_read_params,
        update_method: "account/rateLimits/updated",
        merge: fake_merge,
        parse: fake_parse,
        classify_error: fake_classify_error,
        login_path: |_| None,
        refusal_limit: 3,
    }
}

fn write_node_script(dir: &Path, name: &str, body: &str) -> anyhow::Result<std::path::PathBuf> {
    let path = dir.join(name);
    std::fs::write(&path, body)?;
    Ok(path)
}

fn node_program() -> &'static std::ffi::OsStr {
    std::ffi::OsStr::new("node")
}

#[tokio::test]
async fn refused_home_prevents_app_server_spawn() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let marker = home.path().join("spawned");
    let script = write_node_script(
        home.path(),
        "probe.mjs",
        r#"import fs from "node:fs"; fs.writeFileSync(process.argv[2], "started");"#,
    )?;
    let manager = Arc::new(manager(home.path())?);
    let mut notifications = manager.notifications.subscribe();
    let cancel = CancellationToken::new();
    let mut reader = fake_app_server_reader();
    reader.checked_home = |_| Err("synthetic_setting");
    let args = [script.into_os_string(), marker.clone().into_os_string()];
    let _demand = manager.demand();
    let poll = manager.run_app_server_loop(
        Harness::ALL[0],
        node_program(),
        &args,
        &reader,
        AppServerConfig {
            poll_interval: Duration::from_secs(60),
            handshake_timeout: Duration::from_secs(5),
            read_timeout: Duration::from_secs(5),
        },
        cancel.clone(),
    );
    let verify = async {
        let result = wait_published(&mut notifications).await;
        cancel.cancel();
        result
    };
    let ((), result) = tokio::join!(poll, verify);
    result?;
    assert!(!marker.try_exists()?);
    Ok(())
}

#[tokio::test]
async fn persistent_app_server_handshakes_merges_updates_reuses_process_and_stops()
-> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let pid_log = dir.path().join("pids.log");
    let script = write_node_script(
        dir.path(),
        "fake-persistent.mjs",
        r#"import fs from "node:fs";
import readline from "node:readline";

const pidLog = process.argv[2];
fs.appendFileSync(pidLog, `${process.pid}\n`);
// Stay alive across stdin EOF so stopping the child requires OS termination
// (Windows Job Object close or Unix kill).
setInterval(() => {}, 60_000);

let readCount = 0;
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on("line", (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === "initialize") {
    fs.writeSync(1, JSON.stringify({ jsonrpc: "2.0", id: 1, result: { ok: true } }) + "\n");
  } else if (msg.method === "account/rateLimits/read") {
    readCount += 1;
    if (readCount === 1) {
      fs.writeSync(
        1,
        JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { five_hour: 20.0, weekly: 40.0 } }) + "\n",
      );
      fs.writeSync(
        1,
        JSON.stringify({ jsonrpc: "2.0", method: "account/rateLimits/updated", params: { five_hour: 55.0 } }) + "\n",
      );
    } else {
      fs.writeSync(
        1,
        JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { five_hour: 75.0, weekly: 42.0 } }) + "\n",
      );
    }
  }
});
"#,
    )?;
    let home = tempfile::tempdir()?;
    let manager = Arc::new(manager(home.path())?);
    let harness = Harness::ALL[0];
    let mut notifications = manager.notifications.subscribe();
    let cancel = CancellationToken::new();
    let reader = fake_app_server_reader();
    let args = vec![script.into_os_string(), pid_log.clone().into_os_string()];
    let task = tokio::spawn({
        let manager = Arc::clone(&manager);
        let cancel = cancel.clone();
        async move {
            manager
                .run_app_server_loop(
                    harness,
                    node_program(),
                    &args,
                    &reader,
                    AppServerConfig {
                        poll_interval: Duration::from_secs(60),
                        handshake_timeout: Duration::from_secs(5),
                        read_timeout: Duration::from_secs(5),
                    },
                    cancel,
                )
                .await;
        }
    });
    let demand = manager.demand();

    // First read + partial update merged (weekly stays 40.0 while five_hour becomes 55.0).
    wait_published(&mut notifications).await?;
    wait_published(&mut notifications).await?;
    let snapshot = manager.get().await;
    let entry = snapshot
        .harnesses
        .get(harness.as_str())
        .context("missing")?;
    assert_eq!(entry.status, UsageStatus::Available);
    assert_eq!(entry.windows.len(), 2);
    assert_eq!(
        entry
            .windows
            .iter()
            .find(|w| w.id == "five_hour")
            .and_then(|w| w.used_percent),
        Some(55.0)
    );
    assert_eq!(
        entry
            .windows
            .iter()
            .find(|w| w.id == "weekly")
            .and_then(|w| w.used_percent),
        Some(40.0)
    );

    // Observe a Limit hit (bumps revision), then wake for a second read on the SAME process.
    manager
        .observe_limit(
            harness,
            LimitSignal {
                window: None,
                resets_at_epoch_seconds: Some(9_999_999_999),
                observed_at_epoch_ms: Some(1_000_000),
            },
        )
        .await;
    wait_published(&mut notifications).await?;
    manager.wake.send_modify(|seq| *seq = seq.wrapping_add(1));
    wait_published(&mut notifications).await?;
    let snapshot = manager.get().await;
    let entry = snapshot
        .harnesses
        .get(harness.as_str())
        .context("missing")?;
    assert_eq!(entry.status, UsageStatus::Available);
    assert_eq!(
        entry
            .windows
            .iter()
            .find(|w| w.id == "five_hour")
            .and_then(|w| w.used_percent),
        Some(75.0)
    );
    assert_eq!(
        entry
            .windows
            .iter()
            .find(|w| w.id == "weekly")
            .and_then(|w| w.used_percent),
        Some(42.0)
    );

    let pids = std::fs::read_to_string(&pid_log)?;
    assert_eq!(pids.lines().count(), 1, "expected one persistent process");
    #[cfg(unix)]
    {
        let pid = nix::unistd::Pid::from_raw(pids.trim().parse()?);
        assert_eq!(nix::unistd::getpgid(Some(pid))?, pid);
    }

    // Dropping demand stops the process, and shutdown ends the task cleanly.
    // Because the fake keeps a 60 s timer alive across stdin EOF, waiting for
    // the loop to exit proves the Job Object (Windows) or kill (Unix) stopped it.
    drop(demand);
    cancel.cancel();
    await_real_time("app-server shutdown", task).await??;
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "Keeping each fake server script beside its expected lifecycle makes failures traceable"
)]
#[tokio::test]
async fn persistent_app_server_classifies_errors_and_handles_hang_and_exit() -> anyhow::Result<()> {
    // 1. Unknown method with -32600 is Failed (not Refused); auth required is Refused (limit 3).
    let dir = tempfile::tempdir()?;
    let script = write_node_script(
        dir.path(),
        "fake-errors.mjs",
        r#"import fs from "node:fs";
import readline from "node:readline";

setInterval(() => {}, 60_000);
let count = 0;
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on("line", (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === "initialize") {
    fs.writeSync(1, JSON.stringify({ jsonrpc: "2.0", id: 1, result: {} }) + "\n");
  } else if (msg.method === "account/rateLimits/read") {
    count += 1;
    const message =
      count === 1
        ? "Invalid request: unknown variant"
        : "account authentication required";
    fs.writeSync(
      1,
      JSON.stringify({ jsonrpc: "2.0", id: msg.id, error: { code: -32600, message } }) + "\n",
    );
  }
});
"#,
    )?;
    assert_eq!(
        fake_classify_error(&serde_json::json!({
            "code": -32600,
            "message": "Invalid request: unknown variant"
        })),
        UsageErrorKind::Failed
    );
    assert_eq!(
        fake_classify_error(&serde_json::json!({
            "code": -32600,
            "message": "account authentication required to read rate limits"
        })),
        UsageErrorKind::Refused
    );

    let home = tempfile::tempdir()?;
    let manager = Arc::new(manager(home.path())?);
    let harness = Harness::ALL[0];
    let mut notifications = manager.notifications.subscribe();
    let cancel = CancellationToken::new();
    let reader = fake_app_server_reader();
    let _demand = manager.demand();
    let args = vec![script.into_os_string()];
    let task = tokio::spawn({
        let manager = Arc::clone(&manager);
        let cancel = cancel.clone();
        async move {
            manager
                .run_app_server_loop(
                    harness,
                    node_program(),
                    &args,
                    &reader,
                    AppServerConfig {
                        poll_interval: Duration::from_secs(60),
                        handshake_timeout: Duration::from_secs(5),
                        read_timeout: Duration::from_secs(5),
                    },
                    cancel,
                )
                .await;
        }
    });
    // First read fails with unknown variant (-32600 -> Failed).
    wait_published(&mut notifications).await?;
    assert!(manager.get().await.harnesses[harness.as_str()].stale);
    // Three consecutive auth refusals stop automatic reads.
    for _ in 0..3 {
        manager.wake.send_modify(|seq| *seq = seq.wrapping_add(1));
        wait_published(&mut notifications).await?;
    }
    cancel.cancel();
    await_real_time("error app-server shutdown", task).await??;

    // 2. Hang in one request times out per request, marks stale, and next wake succeeds.
    let hang_script = write_node_script(
        dir.path(),
        "fake-hang.mjs",
        r#"import fs from "node:fs";
import readline from "node:readline";

setInterval(() => {}, 60_000);
let count = 0;
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on("line", (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === "initialize") {
    fs.writeSync(1, JSON.stringify({ jsonrpc: "2.0", id: 1, result: {} }) + "\n");
  } else if (msg.method === "account/rateLimits/read") {
    count += 1;
    if (count === 1) {
      fs.writeSync(
        1,
        JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { five_hour: 30.0 } }) + "\n",
      );
    }
  }
});
"#,
    )?;
    let home2 = tempfile::tempdir()?;
    let manager2 = Arc::new(manager_with_settings(home2.path(), "")?);
    let mut notifications2 = manager2.notifications.subscribe();
    let cancel2 = CancellationToken::new();
    let _demand2 = manager2.demand();
    let hang_args = vec![hang_script.into_os_string()];
    let task2 = tokio::spawn({
        let manager = Arc::clone(&manager2);
        let cancel = cancel2.clone();
        async move {
            manager
                .run_app_server_loop(
                    harness,
                    node_program(),
                    &hang_args,
                    &reader,
                    AppServerConfig {
                        poll_interval: Duration::from_secs(60),
                        handshake_timeout: Duration::from_secs(5),
                        read_timeout: Duration::from_millis(120),
                    },
                    cancel,
                )
                .await;
        }
    });
    wait_published(&mut notifications2).await?;
    assert!(!manager2.get().await.harnesses[harness.as_str()].stale);
    manager2.wake.send_modify(|seq| *seq = seq.wrapping_add(1));
    wait_published(&mut notifications2).await?;
    let entry = &manager2.get().await.harnesses[harness.as_str()];
    assert!(entry.stale);
    assert_eq!(entry.windows[0].used_percent, Some(30.0));
    cancel2.cancel();
    await_real_time("hang app-server shutdown", task2).await??;

    // 3. Unexpected exit backs off instead of tight-loop respawning.
    let pid_log = dir.path().join("crash-pids.log");
    let crash_script = write_node_script(
        dir.path(),
        "fake-crash.mjs",
        r#"import fs from "node:fs";

fs.appendFileSync(process.argv[2], `${process.pid}\n`);
process.exit(1);
"#,
    )?;
    let home3 = tempfile::tempdir()?;
    let manager3 = Arc::new(manager_with_settings(home3.path(), "")?);
    let mut notifications3 = manager3.notifications.subscribe();
    let cancel3 = CancellationToken::new();
    let _demand3 = manager3.demand();
    let crash_args = vec![
        crash_script.into_os_string(),
        pid_log.clone().into_os_string(),
    ];
    let task3 = tokio::spawn({
        let manager = Arc::clone(&manager3);
        let cancel = cancel3.clone();
        async move {
            manager
                .run_app_server_loop(
                    harness,
                    node_program(),
                    &crash_args,
                    &reader,
                    AppServerConfig {
                        poll_interval: Duration::from_secs(60),
                        handshake_timeout: Duration::from_secs(5),
                        read_timeout: Duration::from_secs(5),
                    },
                    cancel,
                )
                .await;
        }
    });
    wait_published(&mut notifications3).await?;
    cancel3.cancel();
    await_real_time("crash app-server shutdown", task3).await??;
    assert_eq!(
        std::fs::read_to_string(&pid_log)?.lines().count(),
        1,
        "unexpected exit must back off instead of spinning"
    );
    Ok(())
}

#[tokio::test]
async fn persistent_app_server_waits_for_next_read_and_rate_limit_after_restart()
-> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let read_log = dir.path().join("reads.log");
    let script = write_node_script(
        dir.path(),
        "fake-restart-wait.mjs",
        r#"import fs from "node:fs";
import readline from "node:readline";

const readLog = process.argv[2];
setInterval(() => {}, 60_000);
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on("line", (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === "initialize") {
    fs.writeSync(1, JSON.stringify({ jsonrpc: "2.0", id: 1, result: { ok: true } }) + "\n");
  } else if (msg.method === "account/rateLimits/read") {
    fs.appendFileSync(readLog, "read\n");
    fs.writeSync(
      1,
      JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { five_hour: 12.0 } }) + "\n",
    );
  }
});
"#,
    )?;
    let home = tempfile::tempdir()?;
    let manager = Arc::new(manager(home.path())?);
    let harness = Harness::ALL[0];
    let mut notifications = manager.notifications.subscribe();
    let cancel = CancellationToken::new();
    let reader = fake_app_server_reader();
    let args = vec![script.into_os_string(), read_log.clone().into_os_string()];
    let task = tokio::spawn({
        let manager = Arc::clone(&manager);
        let cancel = cancel.clone();
        async move {
            manager
                .run_app_server_loop(
                    harness,
                    node_program(),
                    &args,
                    &reader,
                    AppServerConfig {
                        poll_interval: Duration::from_secs(60),
                        handshake_timeout: Duration::from_secs(5),
                        read_timeout: Duration::from_secs(5),
                    },
                    cancel,
                )
                .await;
        }
    });

    let demand = manager.demand();
    wait_published(&mut notifications).await?;
    assert_eq!(std::fs::read_to_string(&read_log)?.lines().count(), 1);
    drop(demand);

    let _demand = manager.demand();
    let settle = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(120)));
    tokio::select! {
        notification = notifications.recv() => {
            anyhow::bail!("unexpected read before next_read elapsed: {notification:?}");
        }
        res = settle => { res?; }
    }
    assert_eq!(
        std::fs::read_to_string(&read_log)?.lines().count(),
        1,
        "restart must respect next_read instead of reading immediately"
    );

    manager.wake.send_modify(|seq| *seq = seq.wrapping_add(1));
    wait_published(&mut notifications).await?;
    assert_eq!(std::fs::read_to_string(&read_log)?.lines().count(), 2);

    cancel.cancel();
    await_real_time("restart-wait shutdown", task).await??;
    Ok(())
}

#[tokio::test]
async fn persistent_app_server_resets_restart_backoff_after_successful_read() -> anyhow::Result<()>
{
    let dir = tempfile::tempdir()?;
    let run_log = dir.path().join("runs.log");
    let script = write_node_script(
        dir.path(),
        "fake-flaky.mjs",
        r#"import fs from "node:fs";
import readline from "node:readline";

fs.appendFileSync(process.argv[2], "run\n");
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on("line", (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === "initialize") {
    fs.writeSync(1, JSON.stringify({ jsonrpc: "2.0", id: 1, result: { ok: true } }) + "\n");
  } else if (msg.method === "account/rateLimits/read") {
    fs.writeSync(
      1,
      JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { five_hour: 20.0 } }) + "\n",
    );
    process.exit(1);
  }
});
"#,
    )?;
    let home = tempfile::tempdir()?;
    let manager = Arc::new(manager(home.path())?);
    let harness = Harness::ALL[0];
    let mut notifications = manager.notifications.subscribe();
    let cancel = CancellationToken::new();
    let reader = fake_app_server_reader();
    let _demand = manager.demand();
    let args = vec![script.into_os_string(), run_log.clone().into_os_string()];
    let task = tokio::spawn({
        let manager = Arc::clone(&manager);
        let cancel = cancel.clone();
        async move {
            manager
                .run_app_server_loop(
                    harness,
                    node_program(),
                    &args,
                    &reader,
                    AppServerConfig {
                        poll_interval: Duration::from_secs(60),
                        handshake_timeout: Duration::from_secs(5),
                        read_timeout: Duration::from_secs(5),
                    },
                    cancel,
                )
                .await;
        }
    });

    wait_published(&mut notifications).await?;
    wait_published(&mut notifications).await?;
    assert_eq!(std::fs::read_to_string(&run_log)?.lines().count(), 1);

    // Pause only while jumping the 5-minute backoff so paused-clock auto-advance
    // cannot fire `read_timeout` while the child process is starting up.
    tokio::time::pause();
    tokio::time::sleep(Duration::from_mins(5)).await;
    tokio::time::resume();
    wait_published(&mut notifications).await?;
    wait_published(&mut notifications).await?;
    assert_eq!(std::fs::read_to_string(&run_log)?.lines().count(), 2);

    tokio::time::pause();
    tokio::time::sleep(Duration::from_mins(5)).await;
    tokio::time::resume();
    wait_published(&mut notifications).await?;
    assert_eq!(
        std::fs::read_to_string(&run_log)?.lines().count(),
        3,
        "restart backoff must reset after a successful read"
    );

    cancel.cancel();
    await_real_time("backoff-reset shutdown", task).await??;
    Ok(())
}

#[tokio::test]
async fn persistent_app_server_login_file_change_ends_refusal_stop() -> anyhow::Result<()> {
    refusal_recovery(true).await
}

#[tokio::test]
async fn persistent_app_server_keyring_refresh_ends_refusal_stop() -> anyhow::Result<()> {
    refusal_recovery(false).await
}

async fn refusal_recovery(file_login: bool) -> anyhow::Result<()> {
    #[expect(
        clippy::unnecessary_wraps,
        reason = "matches AppServerUsageReader::login_path signature"
    )]
    fn test_login_path(home: &Path) -> Option<std::path::PathBuf> {
        Some(home.join("synthetic-login.json"))
    }
    let dir = tempfile::tempdir()?;
    let run_log = dir.path().join("login-runs.log");
    let home = tempfile::tempdir()?;
    let login_file = home.path().join("synthetic-login.json");
    if file_login {
        std::fs::write(&login_file, r#"{"synthetic":"v1"}"#)?;
    }

    let script = write_node_script(
        dir.path(),
        "fake-login-change.mjs",
        r#"import fs from "node:fs";
import readline from "node:readline";

const runLog = process.argv[2];
fs.appendFileSync(runLog, "run\n");
const runs = fs.readFileSync(runLog, "utf8").trim().split(/\r?\n/).length;
setInterval(() => {}, 60_000);
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on("line", (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === "initialize") {
    fs.writeSync(1, JSON.stringify({ jsonrpc: "2.0", id: 1, result: { ok: true } }) + "\n");
  } else if (msg.method === "account/rateLimits/read") {
    if (runs === 1) {
      fs.writeSync(
        1,
        JSON.stringify({
          jsonrpc: "2.0",
          id: msg.id,
          error: { code: -32600, message: "account authentication required" },
        }) + "\n",
      );
    } else {
      fs.writeSync(
        1,
        JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { five_hour: 42.0 } }) + "\n",
      );
    }
  }
});
"#,
    )?;
    let mut reader = fake_app_server_reader();
    reader.login_path = test_login_path;

    let manager = Arc::new(manager(home.path())?);
    let (kind, harness) = HarnessKind::ALL
        .into_iter()
        .find_map(|kind| {
            let harness = Harness::from_id(kind.as_str())?;
            matches!(
                resolve_machine_usage_source(harness, home.path(), &zaino_config::SecretMap::new()),
                Some(UsageSource::AppServer(_))
            )
            .then_some((kind, harness))
        })
        .context("app-server harness")?;
    let mut notifications = manager.notifications.subscribe();
    let cancel = CancellationToken::new();
    let _demand = manager.demand();
    let args = vec![script.into_os_string(), run_log.clone().into_os_string()];
    let task = tokio::spawn({
        let manager = Arc::clone(&manager);
        let cancel = cancel.clone();
        async move {
            manager
                .run_app_server_loop(
                    harness,
                    node_program(),
                    &args,
                    &reader,
                    AppServerConfig {
                        poll_interval: Duration::from_millis(80),
                        handshake_timeout: Duration::from_secs(5),
                        read_timeout: Duration::from_secs(5),
                    },
                    cancel,
                )
                .await;
        }
    });

    // Three consecutive automatic refusals (without manual refresh) stop reads.
    wait_published(&mut notifications).await?;
    for _ in 0..2 {
        wait_published(&mut notifications).await?;
    }
    assert_eq!(std::fs::read_to_string(&run_log)?.lines().count(), 1);

    // An unchanged login file stays stopped across further poll ticks.
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(
        std::fs::read_to_string(&run_log)?.lines().count(),
        1,
        "unchanged login file must stay in refusal stop"
    );

    assert!(manager.get().await.harnesses[harness.as_str()].refresh_after_sign_in);
    if file_login {
        replace_login_fixture(&reader, home.path(), &login_file)?;
    } else {
        manager
            .refresh(kind, &cancel)
            .await
            .map_err(|err| anyhow::anyhow!("{err:?}"))?;
        assert!(!login_file.exists());
    }
    wait_published(&mut notifications).await?;
    let entry = &manager.get().await.harnesses[harness.as_str()];
    assert_eq!(entry.status, UsageStatus::Available);
    assert!(!entry.refresh_after_sign_in);
    assert_eq!(entry.windows[0].used_percent, Some(42.0));
    assert_eq!(std::fs::read_to_string(&run_log)?.lines().count(), 2);

    cancel.cancel();
    await_real_time("login-change shutdown", task).await??;
    Ok(())
}

fn replace_login_fixture(
    reader: &AppServerUsageReader,
    home: &Path,
    login_file: &Path,
) -> anyhow::Result<()> {
    let digest_before = login_file_digest(reader, home);
    let replacement = home.join("synthetic-login-v2.json");
    std::fs::write(&replacement, r#"{"synthetic":"v2-updated"}"#)?;
    #[expect(
        clippy::disallowed_methods,
        reason = "unit test swaps synthetic login fixture"
    )]
    std::fs::rename(&replacement, login_file)?;
    let digest_after = login_file_digest(reader, home);
    assert_ne!(digest_before, digest_after, "login file digest must change");
    Ok(())
}

#[test]
fn resolve_machine_usage_source_returns_app_server_when_session_config_is_set() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let secrets = zaino_config::SecretMap::new();
    let app_server_count = Harness::ALL
        .into_iter()
        .filter(|harness| {
            harness.has_session_config()
                && matches!(
                    resolve_machine_usage_source(*harness, tmp.path(), &secrets),
                    Some(UsageSource::AppServer(_))
                )
        })
        .count();
    assert_eq!(app_server_count, 1);
}
