use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use anyhow::Context as _;
use futures_util::{SinkExt, StreamExt};
use http::StatusCode;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::handshake::client::Request;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
use tokio_util::sync::CancellationToken;
use zaino_config::{LocalSettings, MachineName, init_store};
use zaino_daemon::{
    DEFAULT_DAEMON_PORT, DaemonPaths, PathOverrides, ServeConfig, ServeHandle, ServerError,
    load_local_settings, resolve_bind_addr, save_local_settings, start_server,
    start_server_for_read_timeout_test,
};
use zaino_protocol::{
    DOMAIN_ERROR, DaemonAuth, INCOMPATIBLE_VERSION, INVALID_PARAMS, INVALID_REQUEST,
    MAX_FRAME_SIZE_BYTES, METHOD_CONFIG_ADOPT, METHOD_CONFIG_ADOPT_INTO_SOURCE,
    METHOD_CONFIG_IMPORT_FILE, METHOD_CONFIG_LIST, METHOD_CONFIG_READ, METHOD_CONFIG_REGENERATE,
    METHOD_DAEMON_RESTART, METHOD_DAEMON_SHUTDOWN, METHOD_DAEMON_STATUS,
    METHOD_DIRECTORIES_SUGGEST, METHOD_EFFECTIVE_COMPUTE, METHOD_INITIALIZE, METHOD_NOT_FOUND,
    METHOD_PACKAGES_ADD, METHOD_PACKAGES_CHECK_UPDATES, METHOD_PACKAGES_DISCOVER,
    METHOD_PACKAGES_LIST, METHOD_PACKAGES_REMOVE, METHOD_PACKAGES_UPDATE, METHOD_SETTINGS_GET,
    METHOD_SETTINGS_UPDATE, METHOD_SYNC_RUN, METHOD_SYNC_STATUS, NOT_INITIALIZED,
    NOTIFY_CONFIG_CHANGED, NOTIFY_PACKAGES_CHANGED, NOTIFY_SYNC_STATUS_CHANGED, PARSE_ERROR,
    PROTOCOL_VERSION,
};

type WsClient = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[tokio::test]
async fn close_one_connection_keeps_the_other_client_attached() -> anyhow::Result<()> {
    let harness = TestHarness::start().await?;
    let mut first = harness.connect().await?;
    initialize_client(&mut first, 1).await?;
    let id = harness
        .handle
        .connection_ids()
        .pop()
        .context("first connection")?;
    let mut second = harness.connect().await?;
    initialize_client(&mut second, 1).await?;
    assert_eq!(harness.handle.connection_ids().len(), 2);
    harness.handle.close_connection(id);
    let close = wait_for_close_ignoring_usage_changed(&mut first, Duration::from_secs(5)).await?;
    assert!(matches!(close, Some(Ok(Message::Close(_)))));
    let status = send_rpc(&mut second, 2, METHOD_DAEMON_STATUS, None).await?;
    assert_eq!(status["result"]["machine"], "ws-test");
    Ok(())
}

#[tokio::test]
async fn bridge_authenticates_on_the_daemon_machine() -> anyhow::Result<()> {
    use std::process::Stdio;
    use tokio_tungstenite::tungstenite::protocol::Role;
    let harness = TestHarness::start().await?;
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_zaino-daemon"))
        .arg("bridge")
        .env("ZAINO_DATA_DIR", harness.tmp.path().join("data"))
        .env("ZAINO_BIND", harness.handle.local_addr.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let pipes = tokio::io::join(
        child.stdout.take().context("stdout")?,
        child.stdin.take().context("stdin")?,
    );
    let mut client = WebSocketStream::from_raw_socket(pipes, Role::Client, None).await;
    let request = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocol_version": PROTOCOL_VERSION,"nonce": ([42_u8;32]),"client_name":"test",
        "client_version":"1","capabilities":{"live_notifications":true}
    }});
    client.send(Message::text(request.to_string())).await?;
    let response = tokio::time::timeout(Duration::from_secs(5), client.next())
        .await?
        .context("initialize")??;
    let text = response.to_text()?;
    assert!(!text.contains(harness.token.trim()));
    assert_eq!(
        serde_json::from_str::<Value>(text)?["result"]["protocol_version"],
        PROTOCOL_VERSION
    );
    client.close(None).await?;
    assert!(
        tokio::time::timeout(Duration::from_secs(5), child.wait())
            .await??
            .success()
    );
    Ok(())
}

struct TestHarness {
    tmp: TempDir,
    paths: DaemonPaths,
    handle: ServeHandle,
    token: String,
}

impl TestHarness {
    async fn start() -> anyhow::Result<Self> {
        Self::start_with_env_role(None).await
    }

    async fn start_with_env_role(env_role: Option<String>) -> anyhow::Result<Self> {
        Self::start_with_all(env_role, None, |_| Ok(())).await
    }

    async fn start_with_options(
        env_role: Option<String>,
        read_timeout: Option<Duration>,
    ) -> anyhow::Result<Self> {
        Self::start_with_all(env_role, read_timeout, |_| Ok(())).await
    }

    async fn start_with_prepare(
        env_role: Option<String>,
        prepare: impl FnOnce(&Path) -> anyhow::Result<()>,
    ) -> anyhow::Result<Self> {
        Self::start_with_all(env_role, None, prepare).await
    }

    async fn start_with_all(
        env_role: Option<String>,
        read_timeout: Option<Duration>,
        prepare: impl FnOnce(&Path) -> anyhow::Result<()>,
    ) -> anyhow::Result<Self> {
        let tmp = TempDir::new()?;
        let overrides = PathOverrides {
            home_dir: Some(tmp.path().to_path_buf()),
            store_dir: Some(tmp.path().join(".zaino")),
            config_dir: Some(tmp.path().join("config")),
            data_dir: Some(tmp.path().join("data")),
            ..PathOverrides::default()
        };
        let paths = DaemonPaths::resolve(&overrides)?;
        init_store(paths.store_root())?;
        save_local_settings(
            &paths,
            &LocalSettings {
                machine: MachineName::new("ws-test")?,
                remote: None,
                role: None,
            },
        )?;
        prepare(tmp.path())?;

        let config = ServeConfig {
            paths: paths.clone(),
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            env_role,
            shutdown: CancellationToken::new(),
        };
        let handle = match read_timeout {
            Some(timeout) => start_server_for_read_timeout_test(config, timeout).await?,
            None => start_server(config).await?,
        };

        let token = std::fs::read_to_string(&handle.token_path)?;
        Ok(Self {
            tmp,
            paths,
            handle,
            token,
        })
    }

    fn ws_url(&self) -> String {
        format!("ws://{}", self.handle.local_addr)
    }

    async fn connect(&self) -> anyhow::Result<WsClient> {
        connect_with_token(&self.ws_url(), &self.token).await
    }
}

#[tokio::test]
async fn websocket_read_timeout_closes_silent_peer_and_accepts_pong() -> anyhow::Result<()> {
    use tokio::io::AsyncReadExt as _;

    let read_timeout = Duration::from_secs(2);
    let harness = TestHarness::start_with_options(None, Some(read_timeout)).await?;
    let mut silent = harness.connect().await?;
    let mut responsive = harness.connect().await?;

    tokio::time::timeout(read_timeout * 3, async {
        for _ in 0..3 {
            let frame = responsive.next().await.context("expected heartbeat")??;
            let Message::Ping(payload) = frame else {
                anyhow::bail!("expected heartbeat, received {frame:?}");
            };
            responsive.send(Message::Pong(payload)).await?;
        }
        assert!(
            initialize_client(&mut responsive, 1)
                .await?
                .get("result")
                .is_some()
        );
        Ok::<(), anyhow::Error>(())
    })
    .await??;

    // Read the silent peer's frames without Tungstenite's automatic Pong.
    tokio::time::timeout(read_timeout, async {
        loop {
            let mut frame = [0; 2];
            silent.get_mut().read_exact(&mut frame).await?;
            match frame {
                [0x88, 0] => return Ok::<(), anyhow::Error>(()),
                [0x89, 0] => {}
                other => anyhow::bail!("unexpected frame header on silent socket: {other:?}"),
            }
        }
    })
    .await??;
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn sync_cancels_git_helpers_on_disconnect_and_shutdown() -> anyhow::Result<()> {
    use std::fs;

    for shutdown in [false, true] {
        let harness = TestHarness::start().await?;
        let mut ws = harness.connect().await?;
        assert!(initialize_client(&mut ws, 1).await?.get("result").is_some());

        let store = harness.paths.store_root().as_path();
        let remote = harness.tmp.path().join("remote.git");
        super::sync::init_bare_remote(&remote);
        save_local_settings(
            &harness.paths,
            &LocalSettings {
                machine: MachineName::new("ws-test")?,
                remote: Some(remote.to_str().context("UTF-8 remote")?.to_owned()),
                role: None,
            },
        )?;
        super::sync::git_cmd(store, &["init", "-b", "main"]);
        super::sync::git_cmd(store, &["config", "user.name", "Integration Test"]);
        super::sync::git_cmd(store, &["config", "user.email", "integration@example.test"]);
        super::sync::git_cmd(
            store,
            &["config", "core.hooksPath", ".git/zaino-test-hooks"],
        );
        let git_dir = store.join(".git");
        let hooks = git_dir.join("zaino-test-hooks");
        fs::create_dir(&hooks)?;
        let hook = hooks.join("pre-commit");
        fs::write(&hook, b"#!/bin/sh\n(\n  : > .git/helper-started\n  for i in $(seq 1 600); do\n    if test -f .git/helper-release; then : > .git/helper-escaped; exit 0; fi\n    sleep 0.1\n  done\n) &\nwait\n")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&hook, fs::Permissions::from_mode(0o700))?;
        }
        fs::write(store.join("rules/pending.md"), "# Pending\n")?;
        ws.send(Message::Text(
            json!({"jsonrpc": "2.0", "id": 2, "method": METHOD_SYNC_RUN})
                .to_string()
                .into(),
        ))
        .await?;
        wait_for_sync_helper(&mut ws, &git_dir).await?;

        let home = harness.tmp.path();
        let concurrent = super::import::daemon_cmd(home).arg("sync").output()?;
        assert!(!concurrent.status.success());
        assert!(
            String::from_utf8_lossy(&concurrent.stderr).contains("another sync is already running")
        );
        let lock_path = harness.paths.data_dir().join("sync.lock");
        let lock = fs::File::options().write(true).open(lock_path)?;
        assert!(matches!(lock.try_lock(), Err(fs::TryLockError::WouldBlock)));

        if shutdown {
            harness.handle.shutdown.cancel();
        } else {
            ws.send(Message::Close(None)).await?;
        }
        let closed = wait_for_close_ignoring_usage_changed(&mut ws, Duration::from_secs(3)).await?;
        assert!(matches!(closed, Some(Ok(Message::Close(_)))), "{closed:?}");
        wait_for_sync_unlock(&lock).await?;
        drop(lock);
        fs::write(git_dir.join("helper-release"), b"")?;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!git_dir.join("helper-escaped").exists());
        assert!(!git_dir.join("refs/heads/main").exists());
        assert!(store.join("rules/pending.md").exists());
        assert!(!home.join(".claude/rules/pending.md").exists());

        harness.handle.shutdown().await;
        fs::remove_file(hook)?;
        let retry = super::import::daemon_cmd(home)
            .arg("sync")
            .env("GIT_AUTHOR_NAME", "Integration Test")
            .env("GIT_AUTHOR_EMAIL", "integration@example.test")
            .env("GIT_COMMITTER_NAME", "Integration Test")
            .env("GIT_COMMITTER_EMAIL", "integration@example.test")
            .output()?;
        assert!(
            retry.status.success(),
            "{}",
            String::from_utf8_lossy(&retry.stderr)
        );
        assert!(home.join(".claude/rules/pending.md").exists());
    }
    Ok(())
}

async fn connect_with_token(url: &str, token: &str) -> anyhow::Result<WsClient> {
    let mut req = url.into_client_request()?;
    authorize(&mut req, token)?;
    let (ws, _) = connect_async(req).await?;
    Ok(ws)
}

fn authorize(req: &mut Request, token: &str) -> anyhow::Result<()> {
    let key = req
        .headers()
        .get(http::header::SEC_WEBSOCKET_KEY)
        .context("WebSocket key")?;
    let credential = DaemonAuth::new(token.trim()).upgrade_token(key.as_bytes());
    req.headers_mut().insert(
        http::header::AUTHORIZATION,
        format!("Bearer {credential}").parse()?,
    );
    Ok(())
}

async fn send_rpc(
    ws: &mut WsClient,
    id: i64,
    method: &str,
    params: Option<Value>,
) -> anyhow::Result<Value> {
    let mut payload = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
    });
    if let Some(p) = params {
        payload["params"] = p;
    }
    ws.send(Message::Text(payload.to_string().into())).await?;

    loop {
        let msg = tokio::time::timeout(Duration::from_secs(20), ws.next())
            .await?
            .ok_or_else(|| anyhow::anyhow!("ws stream closed"))??;
        if let Message::Text(text) = msg {
            let val: Value = serde_json::from_str(&text)?;
            if val.get("id").and_then(Value::as_i64) == Some(id) {
                return Ok(val);
            }
        }
    }
}

async fn initialize_client(ws: &mut WsClient, id: i64) -> anyhow::Result<Value> {
    send_rpc(
        ws,
        id,
        METHOD_INITIALIZE,
        Some(json!({
            "protocol_version": PROTOCOL_VERSION,
            "nonce": ([42_u8; 32]),
            "client_name": "zaino-test",
            "client_version": "0.1.0",
            "capabilities": { "live_notifications": true }
        })),
    )
    .await
}

async fn confirm_import(
    ws: &mut WsClient,
    id: i64,
    source: &Path,
    expected: &str,
) -> anyhow::Result<Value> {
    let preview = send_rpc(
        ws,
        id,
        METHOD_CONFIG_IMPORT_FILE,
        Some(json!({ "source_path": source })),
    )
    .await?;
    let data = &preview["error"]["data"];
    assert_eq!(data["store_paths"], json!([expected]), "{preview}");
    send_rpc(
        ws,
        id,
        METHOD_CONFIG_IMPORT_FILE,
        Some(json!({
            "source_path": source,
            "overwrite": true,
            "confirmed_paths": data["store_paths"],
            "confirmed_preview": data["preview"],
        })),
    )
    .await
}

pub(super) async fn assert_project_probe_opt_in(
    project: &Path,
    marker: &Path,
) -> anyhow::Result<()> {
    let harness = TestHarness::start().await?;
    let mut ws = harness.connect().await?;
    let init = initialize_client(&mut ws, 1).await?;
    assert!(init.get("result").is_some(), "{init}");

    let mut params = json!({ "dir": project, "harness": "claude" });
    let default = send_rpc(&mut ws, 2, METHOD_EFFECTIVE_COMPUTE, Some(params.clone())).await?;
    assert!(default.get("result").is_some(), "{default}");
    assert!(
        !marker.exists(),
        "Project MCP command ran without RPC opt-in"
    );

    params["probe_project_mcp"] = json!(true);
    let opted_in = send_rpc(&mut ws, 3, METHOD_EFFECTIVE_COMPUTE, Some(params)).await?;
    assert!(opted_in.get("result").is_some(), "{opted_in}");
    assert_eq!(
        std::fs::read_to_string(marker)?.replace("\r\n", "\n"),
        "ran\n",
        "RPC launch count"
    );
    harness.handle.shutdown().await;
    Ok(())
}

async fn recv_notification(ws: &mut WsClient, expected_method: &str) -> anyhow::Result<Value> {
    recv_notification_matching(ws, expected_method, |_| true).await
}

async fn recv_notification_matching(
    ws: &mut WsClient,
    expected_method: &str,
    matches_params: impl Fn(&Value) -> bool,
) -> anyhow::Result<Value> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            anyhow::bail!("timed out waiting for `{expected_method}`");
        }
        let msg = tokio::time::timeout(remaining, ws.next())
            .await?
            .ok_or_else(|| anyhow::anyhow!("ws stream closed"))??;
        if let Message::Text(text) = msg {
            let val: Value = serde_json::from_str(&text)?;
            if val.get("method").and_then(Value::as_str) == Some(expected_method)
                && matches_params(&val["params"])
            {
                return Ok(val);
            }
        }
    }
}

fn git_cmd(cwd: &Path, args: &[&str]) -> anyhow::Result<()> {
    let out = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Zaino Test")
        .env("GIT_AUTHOR_EMAIL", "test@zaino.local")
        .env("GIT_COMMITTER_NAME", "Zaino Test")
        .env("GIT_COMMITTER_EMAIL", "test@zaino.local")
        .output()?;
    anyhow::ensure!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}

fn assert_http_status(err: tokio_tungstenite::tungstenite::Error, expected: StatusCode) {
    match err {
        tokio_tungstenite::tungstenite::Error::Http(resp) => {
            assert_eq!(resp.status(), expected);
        }
        other => {
            assert_eq!(format!("{other:?}"), format!("Http({expected})"));
        }
    }
}

#[test]
fn bind_address_defaults_to_loopback_and_accepts_explicit_override() {
    let default_addr = resolve_bind_addr(None, false).expect("default bind addr");
    assert_eq!(
        default_addr,
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), DEFAULT_DAEMON_PORT)
    );

    let rejected = resolve_bind_addr(Some("0.0.0.0"), false)
        .expect_err("non-loopback bind without opt-in must be rejected");
    assert!(matches!(rejected, ServerError::RemoteBindDisallowed { .. }));

    let ip_only = resolve_bind_addr(Some("0.0.0.0"), true).expect("ip-only override with opt-in");
    assert_eq!(
        ip_only,
        SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), DEFAULT_DAEMON_PORT)
    );

    let sock = resolve_bind_addr(Some("127.0.0.1:9001"), false).expect("socket override");
    assert_eq!(sock, SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9001));
}

#[tokio::test]
async fn non_loopback_bind_rejects_localhost_host_header() {
    let tmp = TempDir::new().expect("temp dir");
    let overrides = PathOverrides {
        home_dir: Some(tmp.path().to_path_buf()),
        store_dir: Some(tmp.path().join(".zaino")),
        config_dir: Some(tmp.path().join("config")),
        data_dir: Some(tmp.path().join("data")),
        ..PathOverrides::default()
    };
    let paths = DaemonPaths::resolve(&overrides).expect("resolve paths");
    init_store(paths.store_root()).expect("init store");

    let bind_addr = resolve_bind_addr(Some("0.0.0.0:0"), true).expect("opt-in non-loopback");
    let handle = start_server(ServeConfig {
        paths,
        bind_addr,
        env_role: None,
        shutdown: CancellationToken::new(),
    })
    .await
    .expect("start server");
    let token = std::fs::read_to_string(&handle.token_path).expect("read token");

    let mut req = format!("ws://127.0.0.1:{}", handle.local_addr.port())
        .into_client_request()
        .expect("build req");
    authorize(&mut req, &token).expect("authorize");
    req.headers_mut().insert(
        http::header::HOST,
        format!("localhost:{}", handle.local_addr.port())
            .parse()
            .expect("host"),
    );
    let err = connect_async(req)
        .await
        .expect_err("localhost Host must be rejected on non-loopback bind");
    assert_http_status(err, StatusCode::FORBIDDEN);

    handle.shutdown().await;
}

#[tokio::test]
async fn cli_serve_requires_tokens_on_default_and_explicit_remote_binds() -> anyhow::Result<()> {
    for (args, ip) in [
        (&[][..], Ipv4Addr::LOCALHOST),
        (
            &["--bind", "0.0.0.0:0", "--allow-remote-bind"][..],
            Ipv4Addr::UNSPECIFIED,
        ),
    ] {
        let home = TempDir::new()?;
        let logs = tempfile::NamedTempFile::new()?;
        let (mut child, addr) = start_cli_daemon(home.path(), &logs, args).await?;
        assert_eq!(addr.ip(), IpAddr::V4(ip));
        if ip.is_loopback() {
            assert_eq!(addr.port(), DEFAULT_DAEMON_PORT);
        }

        let url = format!("ws://127.0.0.1:{}", addr.port());
        let mut req = url.as_str().into_client_request()?;
        req.headers_mut()
            .insert(http::header::HOST, addr.to_string().parse()?);
        let err = connect_async(req.clone())
            .await
            .expect_err("missing token accepted");
        assert_http_status(err, StatusCode::UNAUTHORIZED);
        req.headers_mut()
            .insert(http::header::AUTHORIZATION, "Bearer wrong".parse()?);
        let err = connect_async(req.clone())
            .await
            .expect_err("wrong token accepted");
        assert_http_status(err, StatusCode::UNAUTHORIZED);

        let token_path = home.path().join("data/auth-token");
        let token = std::fs::read_to_string(&token_path)?;
        authorize(&mut req, &token)?;
        let (mut ws, _) = connect_async(req).await?;
        let pre_init = send_rpc(&mut ws, 1, METHOD_DAEMON_SHUTDOWN, None).await?;
        assert_eq!(pre_init["error"]["code"], NOT_INITIALIZED);
        let init = initialize_client(&mut ws, 1).await?;
        assert_eq!(init["result"]["machine"], "audit");
        let proof: [u8; 32] = serde_json::from_value(init["result"]["daemon_proof"].clone())?;
        assert!(DaemonAuth::new(&token).verify_daemon_proof(&[42; 32], &proof));
        let invalid = send_rpc(&mut ws, 2, METHOD_DAEMON_SHUTDOWN, Some(json!([true]))).await?;
        assert_eq!(invalid["error"]["code"], INVALID_PARAMS);
        let shutdown = send_rpc(&mut ws, 3, METHOD_DAEMON_SHUTDOWN, None).await?;
        assert_eq!(shutdown["result"]["accepted"], true);
        let status = tokio::time::timeout(Duration::from_secs(5), child.wait()).await??;
        assert!(status.success(), "Daemon shutdown returned {status}");
        assert!(
            !token_path.try_exists()?,
            "shutdown must remove the token file"
        );
    }
    Ok(())
}

#[tokio::test]
async fn cli_serve_reads_zaino_bind_and_cli_flag_overrides_it() -> anyhow::Result<()> {
    for (bind_env, args) in [
        (Some("127.0.0.1:0"), &[][..]),
        (Some("not-an-address"), &["--bind", "127.0.0.1:0"][..]),
    ] {
        let home = TempDir::new()?;
        let logs = tempfile::NamedTempFile::new()?;
        let (mut child, addr) =
            start_cli_daemon_with_bind(home.path(), &logs, args, bind_env, None).await?;
        assert!(addr.ip().is_loopback(), "bind env/flag was ignored: {addr}");
        assert_ne!(addr.port(), 0, "an ephemeral port must be reported");

        let token = std::fs::read_to_string(home.path().join("data/auth-token"))?;
        let mut ws = connect_with_token(&format!("ws://{addr}"), token.trim()).await?;
        let init = initialize_client(&mut ws, 1).await?;
        assert_eq!(init["result"]["machine"], "audit");
        assert_eq!(init["result"]["container"], false);
        assert_eq!(init["result"]["host_paths"], json!({}));
        let shutdown = send_rpc(&mut ws, 2, METHOD_DAEMON_RESTART, None).await?;
        assert_eq!(shutdown["result"]["accepted"], true);
        let status = tokio::time::timeout(Duration::from_secs(5), child.wait()).await??;
        assert!(status.success(), "Daemon shutdown returned {status}");
    }
    Ok(())
}

#[tokio::test]
async fn token_file_permissions_and_upgrade_security_rejections() {
    let harness = TestHarness::start().await.expect("start harness");

    assert_eq!(harness.token.len(), 64);
    assert!(harness.token.chars().all(|c| c.is_ascii_hexdigit()));

    #[cfg(windows)]
    super::structured_generate::permissions::assert_windows_user_only(&harness.handle.token_path);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&harness.handle.token_path)
            .expect("stat token file")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    // 1. Missing Authorization header -> 401
    let no_auth = harness.ws_url().into_client_request().expect("build req");
    let err = connect_async(no_auth)
        .await
        .expect_err("missing token must fail");
    assert_http_status(err, StatusCode::UNAUTHORIZED);

    // 2. Invalid Bearer token -> 401
    let mut bad_auth = harness.ws_url().into_client_request().expect("build req");
    bad_auth.headers_mut().insert(
        http::header::AUTHORIZATION,
        "Bearer 0000000000000000".parse().expect("header"),
    );
    let err = connect_async(bad_auth)
        .await
        .expect_err("wrong token must fail");
    assert_http_status(err, StatusCode::UNAUTHORIZED);

    // 3. Cross-origin Origin header -> 403
    let mut bad_origin = harness.ws_url().into_client_request().expect("build req");
    authorize(&mut bad_origin, &harness.token).expect("authorize");
    bad_origin.headers_mut().insert(
        http::header::ORIGIN,
        "https://evil.example".parse().expect("origin"),
    );
    let err = connect_async(bad_origin)
        .await
        .expect_err("origin header must be rejected");
    assert_http_status(err, StatusCode::FORBIDDEN);

    // 4. Non-loopback Host header -> 403
    let mut bad_host = harness.ws_url().into_client_request().expect("build req");
    authorize(&mut bad_host, &harness.token).expect("authorize");
    bad_host.headers_mut().insert(
        http::header::HOST,
        "evil.example:7432".parse().expect("host"),
    );
    let err = connect_async(bad_host)
        .await
        .expect_err("non-loopback host must be rejected");
    assert_http_status(err, StatusCode::FORBIDDEN);

    let token_path = harness.handle.token_path.clone();
    harness.handle.shutdown().await;
    assert!(!token_path.try_exists().expect("check token path"));
    let placeholder = ["old", "token", "fixture"].join("-");
    std::fs::write(&token_path, &placeholder).expect("seed replacement with inherited permissions");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&token_path, std::fs::Permissions::from_mode(0o644))
            .expect("seed group-readable token fixture");
    }
    let restarted = start_server(ServeConfig {
        paths: harness.paths,
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        env_role: None,
        shutdown: CancellationToken::new(),
    })
    .await
    .expect("restart with existing token file");
    assert_eq!(restarted.token_path, token_path);
    let replaced = std::fs::read_to_string(&token_path).expect("read replacement token");
    assert_eq!(replaced.len(), 64);
    assert!(replaced != harness.token, "restart must rotate the token");
    #[cfg(windows)]
    super::structured_generate::permissions::assert_windows_user_only(&token_path);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            std::fs::metadata(token_path)
                .expect("stat replacement token")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    restarted.shutdown().await;
}

#[tokio::test]
async fn jsonrpc_validation_and_initialize_handshake() {
    let harness = TestHarness::start().await.expect("start harness");
    let mut ws = harness.connect().await.expect("connect ws");

    // Calling method before initialize -> -32001
    let pre_init = send_rpc(&mut ws, 1, METHOD_DAEMON_STATUS, None)
        .await
        .expect("rpc");
    assert_eq!(pre_init["error"]["code"], NOT_INITIALIZED);

    // Malformed JSON -> -32700
    ws.send(Message::Text("{not-json".into()))
        .await
        .expect("send malformed json");
    let msg = ws.next().await.expect("stream").expect("msg");
    let val: Value = serde_json::from_str(&msg.into_text().expect("text")).expect("json");
    assert_eq!(val["error"]["code"], PARSE_ERROR);

    // Valid JSON that is not a request ({}, []) -> -32600
    for non_request in ["{}", "[]"] {
        ws.send(Message::Text(non_request.into()))
            .await
            .expect("send non-request json");
        let msg = ws.next().await.expect("stream").expect("msg");
        let val: Value = serde_json::from_str(&msg.into_text().expect("text")).expect("json");
        assert_eq!(
            val["error"]["code"], INVALID_REQUEST,
            "expected -32600 for {non_request}"
        );
        assert!(val["id"].is_null());
    }

    // Request with explicit "id": null -> -32600 with id: null (not silently dropped as notification)
    ws.send(Message::Text(
        json!({"jsonrpc": "2.0", "id": null, "method": "daemon.status"})
            .to_string()
            .into(),
    ))
    .await
    .expect("send null id request");
    let msg = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .expect("must respond to id: null")
        .expect("stream")
        .expect("msg");
    let val: Value = serde_json::from_str(&msg.into_text().expect("text")).expect("json");
    assert_eq!(val["error"]["code"], INVALID_REQUEST);
    assert!(val["id"].is_null());

    // Invalid JSON-RPC version -> -32600
    ws.send(Message::Text(
        json!({"jsonrpc": "1.0", "id": 2, "method": "daemon.status"})
            .to_string()
            .into(),
    ))
    .await
    .expect("send invalid version");
    let msg = ws.next().await.expect("stream").expect("msg");
    let val: Value = serde_json::from_str(&msg.into_text().expect("text")).expect("json");
    assert_eq!(val["error"]["code"], INVALID_REQUEST);

    // Incompatible protocol version on initialize -> -32002
    let bad_ver = send_rpc(
        &mut ws,
        3,
        METHOD_INITIALIZE,
        Some(json!({
            "protocol_version": 999,
            "client_name": "zaino-test",
            "client_version": "0.1.0"
        })),
    )
    .await
    .expect("rpc");
    assert_eq!(bad_ver["error"]["code"], INCOMPATIBLE_VERSION);

    // A stale protocol version 1 from an old Client is rejected before any RPC runs.
    let stale_ver = send_rpc(
        &mut ws,
        30,
        METHOD_INITIALIZE,
        Some(json!({
            "protocol_version": 1,
            "client_name": "zaino-test",
            "client_version": "0.1.0"
        })),
    )
    .await
    .expect("rpc");
    assert_eq!(stale_ver["error"]["code"], INCOMPATIBLE_VERSION);
    let message = stale_ver["error"]["message"]
        .as_str()
        .expect("version mismatch message");
    assert!(message.contains("client=1"), "{message}");
    assert!(
        message.contains(&format!("daemon={PROTOCOL_VERSION}")),
        "{message}"
    );

    // Valid initialize
    let init = initialize_client(&mut ws, 4).await.expect("init");
    assert_eq!(init["result"]["protocol_version"], PROTOCOL_VERSION);
    assert_eq!(init["result"]["machine"], "ws-test");
    assert_eq!(init["result"]["capabilities"]["live_notifications"], true);

    // Unknown method -> -32601
    let unknown = send_rpc(&mut ws, 5, "no.such.method", None)
        .await
        .expect("rpc");
    assert_eq!(
        unknown,
        json!({"jsonrpc":"2.0","id":5,"error":{"code":METHOD_NOT_FOUND,"message":"method `no.such.method` not found"}})
    );

    // Invalid params -> -32602
    let bad_params = send_rpc(&mut ws, 6, METHOD_CONFIG_READ, Some(json!({})))
        .await
        .expect("rpc");
    assert_eq!(bad_params["error"]["code"], INVALID_PARAMS);

    // Path traversal rejected -> -32602
    let traversal = send_rpc(
        &mut ws,
        7,
        METHOD_CONFIG_READ,
        Some(json!({"path": "../secret.txt"})),
    )
    .await
    .expect("rpc");
    assert_eq!(traversal["error"]["code"], INVALID_PARAMS);

    harness.handle.shutdown().await;
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "Linear RPC parity and live-notification scenario over one shared daemon fixture"
)]
async fn phase1_rpc_parity_and_live_notifications() {
    // Register native watches at startup. Otherwise regeneration can upgrade them
    // in the Store edit's batch, which sends a full refresh without individual paths.
    let harness = TestHarness::start_with_prepare(None, |home| {
        let native_paths = zaino_harness::NativeOverridePaths::new(
            home.join(".claude"),
            home.join(".claude.json"),
        );
        for harness in zaino_harness::Harness::ALL {
            std::fs::create_dir_all(harness.native_root(home, &native_paths))?;
        }
        Ok(())
    })
    .await
    .expect("start harness");
    let mut ws = harness.connect().await.expect("connect ws");
    let init = initialize_client(&mut ws, 1).await.expect("init");
    assert!(init.get("result").is_some(), "init failed: {init}");

    // daemon.status
    let status = send_rpc(&mut ws, 2, METHOD_DAEMON_STATUS, None)
        .await
        .expect("rpc");
    assert_eq!(status["result"]["machine"], "ws-test");

    // settings.get & settings.update + directories.suggest
    let repo_root = harness.tmp.path().join("repos");
    let sample_repo = repo_root.join("alpha-project");
    std::fs::create_dir_all(sample_repo.join(".git")).expect("create fake git repo");
    let recent_dir = harness.tmp.path().join("recent-ws");
    std::fs::create_dir_all(&recent_dir).expect("create recent dir");

    let updated = send_rpc(
        &mut ws,
        3,
        METHOD_SETTINGS_UPDATE,
        Some(json!({
            "search_roots": [repo_root.display().to_string()],
            "recent_directories": [recent_dir.display().to_string()]
        })),
    )
    .await
    .expect("rpc");
    assert_eq!(
        updated["result"]["search_roots"][0],
        repo_root.display().to_string()
    );

    let got_settings = send_rpc(&mut ws, 4, METHOD_SETTINGS_GET, None)
        .await
        .expect("rpc");
    assert_eq!(got_settings["result"]["machine"], "ws-test");

    let suggested = send_rpc(&mut ws, 5, METHOD_DIRECTORIES_SUGGEST, None)
        .await
        .expect("rpc");
    let dirs = suggested["result"]["directories"]
        .as_array()
        .expect("directories array");
    assert_eq!(dirs.len(), 2);

    // config.import_file + config.adopt + config.list + config.read + config.regenerate
    let import_src = harness.tmp.path().join("external-rule.md");
    std::fs::write(
        &import_src,
        "---\nroot: true\n---\n# Imported Rule\nHello.\n",
    )
    .expect("write external rule");
    let imported = send_rpc(
        &mut ws,
        6,
        METHOD_CONFIG_IMPORT_FILE,
        Some(json!({
            "source_path": import_src.display().to_string(),
            "overwrite": true
        })),
    )
    .await
    .expect("rpc");
    assert_eq!(imported["result"]["store_path"], "rules/external-rule.md");
    recv_notification_matching(&mut ws, NOTIFY_CONFIG_CHANGED, |params| {
        params["reason"] == "import_file"
            && params["paths"]
                .as_array()
                .is_some_and(|paths| paths.iter().any(|path| path == "rules/external-rule.md"))
    })
    .await
    .expect("notif");

    let adopt_src = harness.tmp.path().join("native-rule.md");
    std::fs::write(&adopt_src, "# Adopted Rule\nBody.\n").expect("write native rule");
    let adopted = send_rpc(
        &mut ws,
        7,
        METHOD_CONFIG_IMPORT_FILE,
        Some(json!({
            "source_path": adopt_src.display().to_string(),
            "overwrite": true
        })),
    )
    .await
    .expect("rpc");
    assert_eq!(adopted["result"]["store_path"], "rules/native-rule.md");
    recv_notification_matching(&mut ws, NOTIFY_CONFIG_CHANGED, |params| {
        params["reason"] == "import_file"
            && params["paths"]
                .as_array()
                .is_some_and(|paths| paths.iter().any(|path| path == "rules/native-rule.md"))
    })
    .await
    .expect("notif");

    let listed = send_rpc(
        &mut ws,
        8,
        METHOD_CONFIG_LIST,
        Some(json!({"category": "rules"})),
    )
    .await
    .expect("rpc");
    assert_eq!(
        listed["result"]["entries"].as_array().expect("arr").len(),
        2
    );

    let read_back = send_rpc(
        &mut ws,
        9,
        METHOD_CONFIG_READ,
        Some(json!({"path": "rules/external-rule.md"})),
    )
    .await
    .expect("rpc");
    assert!(
        read_back["result"]["content"]
            .as_str()
            .expect("content")
            .contains("# Imported Rule")
    );

    let regen = send_rpc(&mut ws, 10, METHOD_CONFIG_REGENERATE, None)
        .await
        .expect("rpc");
    assert_eq!(regen["result"]["machine"], "ws-test");
    assert_ne!(
        regen["result"]["written_files"]
            .as_array()
            .expect("written_files")
            .len(),
        0
    );
    recv_notification_matching(&mut ws, NOTIFY_CONFIG_CHANGED, |params| {
        params["reason"] == "regenerate"
    })
    .await
    .expect("notif");

    // effective.compute
    let eff = send_rpc(
        &mut ws,
        11,
        METHOD_EFFECTIVE_COMPUTE,
        Some(json!({
            "dir": sample_repo.display().to_string(),
            "harness": "claude"
        })),
    )
    .await
    .expect("rpc");
    assert_eq!(eff["result"]["machine"], "ws-test");
    assert_eq!(eff["result"]["policy_id"], "standard-dev");
    assert!(eff["result"]["total_at_start_tokens"].as_u64().is_some());

    // Live file-watcher notification when Store file changes on disk
    let watched_file = harness
        .paths
        .store_root()
        .as_path()
        .join("rules/03-watched.md");
    std::fs::write(&watched_file, "# Watched\nDisk edit.\n").expect("write watched file");
    recv_notification_matching(&mut ws, NOTIFY_CONFIG_CHANGED, |params| {
        params["reason"] == "filesystem"
            && params["paths"]
                .as_array()
                .is_some_and(|paths| paths.iter().any(|path| path == "rules/03-watched.md"))
    })
    .await
    .expect("notif");

    // Skill packages RPCs against a real temp git repo
    let pkg_repo = harness.tmp.path().join("demo-skills");
    std::fs::create_dir_all(pkg_repo.join("skills/hello-skill")).expect("mkdir skill");
    std::fs::write(
        pkg_repo.join("skills/hello-skill/SKILL.md"),
        "---\nname: hello-skill\ndescription: Demo skill\n---\nHello!\n",
    )
    .expect("write skill");
    git_cmd(&pkg_repo, &["init"]).expect("git init");
    git_cmd(&pkg_repo, &["add", "-A"]).expect("git add");
    git_cmd(&pkg_repo, &["commit", "-m", "initial skill"]).expect("git commit");

    let discovered = send_rpc(
        &mut ws,
        12,
        METHOD_PACKAGES_DISCOVER,
        Some(json!({"repo": pkg_repo.display().to_string()})),
    )
    .await
    .expect("rpc");
    assert_eq!(discovered["result"]["skills"][0]["name"], "hello-skill");

    let added = send_rpc(
        &mut ws,
        13,
        METHOD_PACKAGES_ADD,
        Some(json!({"repo": pkg_repo.display().to_string()})),
    )
    .await
    .expect("rpc");
    assert_eq!(added["result"]["name"], "demo-skills");
    recv_notification_matching(&mut ws, NOTIFY_PACKAGES_CHANGED, |params| {
        params["reason"] == "add"
    })
    .await
    .expect("notif");

    let pkg_list = send_rpc(&mut ws, 14, METHOD_PACKAGES_LIST, None)
        .await
        .expect("rpc");
    assert_eq!(
        pkg_list["result"]["packages"]
            .as_array()
            .expect("arr")
            .len(),
        1
    );

    let check_updates = send_rpc(&mut ws, 15, METHOD_PACKAGES_CHECK_UPDATES, None)
        .await
        .expect("rpc");
    assert_eq!(
        check_updates["result"]["packages"][0]["upstream"]["kind"],
        "up_to_date"
    );

    let pkg_update = send_rpc(&mut ws, 16, METHOD_PACKAGES_UPDATE, None)
        .await
        .expect("rpc");
    assert_eq!(pkg_update["result"]["outcomes"][0]["updated"], false);
    assert!(
        tokio::time::timeout(
            Duration::from_millis(200),
            recv_notification_matching(&mut ws, NOTIFY_PACKAGES_CHANGED, |params| {
                params["reason"] == "update"
            }),
        )
        .await
        .is_err(),
        "packages.update with updated=false must not emit packages.changed"
    );

    // packages.remove refuses local edits without force and succeeds with it
    let skill_md = harness
        .paths
        .store_root()
        .as_path()
        .join("skills/hello-skill/SKILL.md");
    std::fs::write(
        &skill_md,
        "---\nname: hello-skill\ndescription: Demo skill\n---\nEdited!\n",
    )
    .expect("edit skill");
    let refused = send_rpc(
        &mut ws,
        170,
        METHOD_PACKAGES_REMOVE,
        Some(json!({"name": "demo-skills"})),
    )
    .await
    .expect("rpc");
    assert!(
        refused.get("error").is_some(),
        "expected removal refusal: {refused}"
    );
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("require force"),
        "error: {refused}"
    );

    let pkg_remove = send_rpc(
        &mut ws,
        17,
        METHOD_PACKAGES_REMOVE,
        Some(json!({"name": "demo-skills", "force": true})),
    )
    .await
    .expect("rpc");
    assert_eq!(pkg_remove["result"]["name"], "demo-skills");
    recv_notification_matching(&mut ws, NOTIFY_PACKAGES_CHANGED, |params| {
        params["reason"] == "remove"
    })
    .await
    .expect("notif");

    // sync.status & sync.run against a git-initialized Store
    let store = harness.paths.store_root().as_path();
    git_cmd(store, &["init"]).expect("git init store");
    git_cmd(store, &["config", "user.name", "Zaino Test"]).expect("git config");
    git_cmd(store, &["config", "user.email", "test@zaino.local"]).expect("git config");

    let s_status = send_rpc(&mut ws, 18, METHOD_SYNC_STATUS, None)
        .await
        .expect("rpc");
    assert_eq!(s_status["result"]["initialized"], true);
    assert_eq!(s_status["result"]["dirty"], true);

    let s_run = send_rpc(&mut ws, 19, METHOD_SYNC_RUN, None)
        .await
        .expect("rpc");
    assert_eq!(s_run["result"]["committed"], true);
    // The watcher can emit multiple dirty notifications while Git initializes the Store.
    recv_notification_matching(&mut ws, NOTIFY_SYNC_STATUS_CHANGED, |params| {
        params["status"]["dirty"] == false
    })
    .await
    .expect("sync.status_changed with dirty=false");

    // daemon.restart triggers clean shutdown
    let restart = send_rpc(&mut ws, 20, METHOD_DAEMON_RESTART, None)
        .await
        .expect("rpc");
    assert_eq!(restart["result"]["accepted"], true);

    harness.handle.shutdown().await;
}

#[derive(Clone, Copy, Debug)]
enum ParityImport {
    Bulk,
    Single,
    Adopt,
}

#[tokio::test]
async fn native_rule_identity_and_effective_role_agree_after_all_import_paths() -> anyhow::Result<()>
{
    let mut baseline = None;
    for mode in [
        ParityImport::Bulk,
        ParityImport::Single,
        ParityImport::Adopt,
    ] {
        let harness = TestHarness::start().await?;
        let home = harness.tmp.path();
        let store = harness.paths.store_root().as_path();
        let mut ws = harness.connect().await?;
        let init = initialize_client(&mut ws, 1).await?;
        assert!(init.get("result").is_some(), "{init}");

        run_parity_cli(
            home,
            &["init", "--machine", "ws-test", "--role", "implementer"],
        )?;
        std::fs::write(
            store.join("roles/implementer.toml"),
            "name = \"Implementer\"\n",
        )?;
        std::fs::write(store.join("roles/reviewer.toml"), "name = \"Reviewer\"\n")?;
        std::fs::write(
            store.join("rules/review.md"),
            "---\nroles: [reviewer]\n---\n\n# Review only\n",
        )?;
        let sources = [
            (
                "claude",
                "rules/coding-style.md",
                ".claude/rules/coding-style.md",
                "",
            ),
            (
                "agy",
                "rules/coding-style-agy.md",
                ".gemini/config/rules/coding-style.md",
                "native_name: coding-style\n",
            ),
        ];
        for (harness_name, source, _, native_name) in sources {
            std::fs::write(
                store.join(source),
                format!("---\nharnesses: [{harness_name}]\n{native_name}---\n\n# Before\n"),
            )?;
        }
        run_parity_cli(home, &["generate"])?;

        for (harness_name, _, native_path, _) in sources {
            let path = home.join(native_path);
            let prior = std::fs::read_to_string(&path)?;
            assert!(prior.contains("# Before"), "{prior}");
            std::fs::write(
                &path,
                prior.replace("# Before", &format!("# Edited {harness_name}")),
            )?;
        }
        if matches!(mode, ParityImport::Bulk) {
            run_parity_cli(home, &["import", "--force", "--non-interactive"])?;
        }

        let project = home.join("workspace");
        std::fs::create_dir(&project)?;
        let mut normalized = Vec::new();
        for (index, (harness_name, source, native_path, _)) in sources.into_iter().enumerate() {
            let path = home.join(native_path);
            let path_arg = path.to_str().expect("UTF-8 test path");
            let id = 10 + i64::try_from(index)? * 10;
            match mode {
                ParityImport::Bulk => {}
                ParityImport::Single => {
                    run_parity_cli(home, &["import", "--non-interactive", path_arg])?;
                }
                ParityImport::Adopt => {
                    let adopted = send_rpc(
                        &mut ws,
                        id,
                        METHOD_CONFIG_ADOPT,
                        Some(json!({"source_path": path, "store_path": source})),
                    )
                    .await?;
                    assert_eq!(adopted["result"]["store_path"], source, "{adopted}");
                }
            }
            let store_rule = std::fs::read_to_string(store.join(source))?;
            assert!(
                store_rule.contains(&format!("# Edited {harness_name}")),
                "{mode:?}: {store_rule}"
            );
            let document = zaino_config::parse_markdown_document(&store_rule)?;
            let native_name = document.frontmatter.get_native_name()?;
            assert_eq!(
                native_name.as_deref(),
                (harness_name == "agy").then_some("coding-style")
            );

            run_parity_cli(home, &["generate", "--overwrite", path_arg])?;
            let generated = std::fs::read_to_string(&path)?;
            assert!(
                generated.contains(&format!("# Edited {harness_name}")),
                "{mode:?}: {generated}"
            );
            assert!(!path.with_file_name("coding-style-agy.md").exists());
            normalized.push((native_name, generated));

            let mut params = json!({"dir": project, "harness": harness_name});
            let effective = send_rpc(
                &mut ws,
                id + 1,
                METHOD_EFFECTIVE_COMPUTE,
                Some(params.clone()),
            )
            .await?;
            assert_eq!(effective["result"]["role_id"], "implementer", "{effective}");
            assert_effective_rule(&effective, native_path)?;
            let rows = effective["result"]["rows"]
                .as_array()
                .expect("Effective config rows");
            assert!(!rows.iter().any(|row| row["name"] == "review.md"));

            params["role"] = json!("reviewer");
            let explicit =
                send_rpc(&mut ws, id + 2, METHOD_EFFECTIVE_COMPUTE, Some(params)).await?;
            assert_eq!(explicit["result"]["role_id"], "reviewer", "{explicit}");
            assert_effective_rule(&explicit, native_path)?;
            let rows = explicit["result"]["rows"]
                .as_array()
                .expect("Effective config rows");
            assert!(
                rows.iter().any(|row| row["name"] == "review.md"),
                "{explicit}"
            );
        }
        let review = home.join(".claude/rules/review.md");
        assert!(!review.exists(), "Machine Role excludes reviewer rule");
        let override_role = super::import::daemon_cmd(home)
            .arg("generate")
            .env(zaino_daemon::ENV_ROLE, "reviewer")
            .output()?;
        assert!(
            override_role.status.success(),
            "{}",
            String::from_utf8_lossy(&override_role.stderr)
        );
        assert!(std::fs::read_to_string(&review)?.contains("# Review only"));
        assert_native_hook_parity(home, store).await?;
        assert!(!review.exists(), "generate returned to the Machine Role");
        if let Some(expected) = &baseline {
            assert_eq!(&normalized, expected, "{mode:?}");
        } else {
            baseline = Some(normalized);
        }
        harness.handle.shutdown().await;
    }
    Ok(())
}

async fn assert_native_hook_parity(home: &Path, store: &Path) -> anyhow::Result<()> {
    let (script, body) = if cfg!(windows) {
        (
            "check argv.ps1",
            "foreach ($arg in $args) { [Console]::WriteLine($arg) }; exit 17",
        )
    } else {
        ("check argv.sh", "printf '%s\n' \"$@\"\nexit 17\n")
    };
    let source_args = ["--agent={harness}", "${ZAINO_TEST_OPERAND}", "it's literal"];
    let config = format!(
        "event = \"PreToolUse\"\ntool = \"shell\"\n[command]\nscript = {script:?}\nargs = {source_args:?}\n"
    );
    std::fs::create_dir_all(store.join("hooks/scripts"))?;
    std::fs::write(store.join("hooks/scripts").join(script), body)?;
    let hook_path = store.join("hooks/parity.toml");
    std::fs::write(&hook_path, config)?;
    let loaded = zaino_harness::load_store(&zaino_config::StoreRoot::new(store.to_path_buf()))?;
    let hook = loaded
        .structured
        .hooks
        .iter()
        .find(|hook| hook.name == "parity")
        .context("Store hook")?;
    let zaino_config::HookCommand::Script(spec) = &hook.command else {
        anyhow::bail!("expected a script hook");
    };
    assert_eq!(spec.args, source_args);
    let operand = "--label=two words";
    let settings = home.join(".claude/settings.json");
    // Bulk import adopts settings keys. Install this unrelated native key after import
    // so it remains foreign to the Store when generate merges the hook.
    let foreign = json!({"rates": [0.123_456_789_012_345_68, 30, null], "enabled": true});
    std::fs::write(&settings, serde_json::to_vec(&json!({"foreign": foreign}))?)?;
    let output = super::with_fixture_approval(
        super::import::daemon_cmd(home)
            .args(["generate", "--overwrite"])
            .arg(&settings)
            .env("ZAINO_TEST_OPERAND", operand),
        super::import::daemon_cmd(home),
    )?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let claude: Value = serde_json::from_slice(&std::fs::read(settings)?)?;
    assert_eq!(claude["foreign"], foreign);
    let agy: Value =
        serde_json::from_slice(&std::fs::read(home.join(".gemini/config/hooks.json"))?)?;
    let claude_hook = &claude["hooks"]["PreToolUse"][0]["hooks"][0];
    assert!(
        claude_hook.is_object(),
        "settings: {claude}; stdout: {}; stderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let agy_hook = agy["parity"]["PreToolUse"][0]["hooks"][0]["command"]
        .as_str()
        .context("agy command")?;
    let mut claude_cmd =
        tokio::process::Command::new(claude_hook["command"].as_str().context("Claude program")?);
    claude_cmd.args(serde_json::from_value::<Vec<String>>(
        claude_hook["args"].clone(),
    )?);
    let mut agy_cmd = if cfg!(windows) {
        let mut tokens = agy_hook.split_whitespace();
        let mut cmd = tokio::process::Command::new(tokens.next().context("PowerShell program")?);
        cmd.args(tokens);
        cmd
    } else {
        let mut cmd = tokio::process::Command::new("sh");
        cmd.args(["-c", agy_hook]);
        cmd
    };
    for (name, cmd) in [("claude", &mut claude_cmd), ("agy", &mut agy_cmd)] {
        cmd.kill_on_drop(true);
        let output = tokio::time::timeout(Duration::from_secs(10), cmd.output()).await??;
        assert_eq!(
            output.status.code(),
            Some(17),
            "{name}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let captured = String::from_utf8(output.stdout)?;
        assert_eq!(
            captured.lines().collect::<Vec<_>>(),
            [
                format!("--agent={name}"),
                operand.to_owned(),
                source_args[2].to_owned()
            ]
        );
    }
    Ok(())
}

fn run_parity_cli(home: &Path, args: &[&str]) -> anyhow::Result<()> {
    let output = if args.first() == Some(&"generate") {
        super::with_fixture_approval(
            super::import::daemon_cmd(home).args(args),
            super::import::daemon_cmd(home),
        )?
    } else {
        super::import::daemon_cmd(home).args(args).output()?
    };
    anyhow::ensure!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

fn assert_effective_rule(response: &Value, suffix: &str) -> anyhow::Result<()> {
    let rows = response["result"]["rows"]
        .as_array()
        .context("Effective config rows")?;
    assert!(
        rows.iter().any(|row| row["name"] == "coding-style.md"
            && row["path"]
                .as_str()
                .is_some_and(|path| path.replace('\\', "/").ends_with(suffix))),
        "{response}"
    );
    Ok(())
}

#[tokio::test]
async fn generate_read_failure_reports_path_and_cause_without_writes() -> anyhow::Result<()> {
    let harness = TestHarness::start().await?;
    let home = harness.tmp.path();
    let store = harness.paths.store_root().as_path();
    let mut ws = harness.connect().await?;
    assert!(initialize_client(&mut ws, 1).await?.get("result").is_some());

    let store_rule = store.join("rules/read-error.md");
    let native_rule = home.join(".claude").join("rules").join("read-error.md");
    std::fs::write(&store_rule, "---\nharnesses: [claude]\n---\n\n# Original\n")?;
    let generated = send_rpc(&mut ws, 2, METHOD_CONFIG_REGENERATE, None).await?;
    assert_eq!(generated["result"]["written_files"], json!([native_rule]));
    let written = recv_notification_matching(&mut ws, NOTIFY_CONFIG_CHANGED, |params| {
        params["reason"] == "regenerate"
    })
    .await?;
    assert_eq!(written["params"]["paths"], json!([native_rule]));
    let before = std::fs::read(&native_rule)?;

    std::fs::write(&store_rule, "---\nharnesses: [claude]\n---\n\n# Pending\n")?;
    let manifest = harness.paths.state_manifest_path();
    let manifest_bytes = std::fs::read(&manifest)?;
    std::fs::remove_file(&manifest)?;
    std::fs::create_dir(&manifest)?;
    let cause = std::fs::read_to_string(&manifest).expect_err("cannot read a directory");
    let output = super::import::daemon_cmd(home).arg("generate").output()?;
    assert!(!output.status.success(), "CLI reported successful generate");
    assert!(output.stdout.is_empty(), "CLI reported writes");
    assert_manifest_read_error(&String::from_utf8_lossy(&output.stderr), &manifest, &cause);

    let failed = send_rpc(&mut ws, 3, METHOD_CONFIG_REGENERATE, None).await?;
    assert_eq!(failed["error"]["code"], DOMAIN_ERROR, "{failed}");
    assert_manifest_read_error(
        failed["error"]["message"].as_str().expect("RPC diagnostic"),
        &manifest,
        &cause,
    );
    assert_eq!(std::fs::read(&native_rule)?, before);
    assert!(manifest.is_dir());
    assert_no_change_notification(&mut ws, "regenerate").await?;
    std::fs::remove_dir(&manifest)?;
    std::fs::write(&manifest, manifest_bytes)?;
    harness.handle.shutdown().await;
    Ok(())
}

fn assert_manifest_read_error(message: &str, path: &Path, cause: &std::io::Error) {
    assert!(
        message.contains("failed to read state manifest"),
        "{message}"
    );
    assert!(message.contains(&path.display().to_string()), "{message}");
    assert!(message.contains(&cause.to_string()), "{message}");
}

async fn assert_no_change_notification(ws: &mut WsClient, reason: &str) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(300);
    while let Ok(message) = tokio::time::timeout_at(deadline, ws.next()).await {
        if let Message::Text(text) = message.ok_or_else(|| anyhow::anyhow!("socket closed"))?? {
            let value: Value = serde_json::from_str(&text)?;
            assert!(
                value["method"] != NOTIFY_CONFIG_CHANGED || value["params"]["reason"] != reason,
                "false success notification: {value}"
            );
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProbeStop {
    Disconnect,
    Shutdown,
    Deadline,
    StartupFailure,
}

#[tokio::test]
async fn project_probe_reaps_pipe_waiters_after_disconnect() -> anyhow::Result<()> {
    check_probe_cleanup(ProbeStop::Disconnect).await
}

#[tokio::test]
async fn project_probe_reaps_pipe_waiters_after_shutdown() -> anyhow::Result<()> {
    check_probe_cleanup(ProbeStop::Shutdown).await
}

#[tokio::test]
async fn project_probe_reaps_pipe_waiters_after_deadline() -> anyhow::Result<()> {
    check_probe_cleanup(ProbeStop::Deadline).await
}

#[tokio::test]
async fn project_probe_reaps_pipe_waiters_after_startup_failure() -> anyhow::Result<()> {
    check_probe_cleanup(ProbeStop::StartupFailure).await
}

async fn check_probe_cleanup(stop: ProbeStop) -> anyhow::Result<()> {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let harness = TestHarness::start().await?;
    let project = harness.tmp.path().join("workspace");
    std::fs::create_dir(&project)?;
    let monitor = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    std::fs::write(
        project.join(".mcp.json"),
        serde_json::to_vec(&json!({
            "mcpServers": {"pipe-wait": {
                "command": std::env::current_exe()?,
                "args": ["--ignored", "--exact", "status::pipe_wait_fixture"],
                "env": {
                    "ZAINO_TEST_PIPE_MONITOR": monitor.local_addr()?.to_string(),
                    "ZAINO_TEST_PIPE_STOP": format!("{stop:?}")
                }
            }}
        }))?,
    )?;
    let mut ws = harness.connect().await?;
    assert!(initialize_client(&mut ws, 1).await?.get("result").is_some());
    ws.send(Message::Text(
        json!({
            "jsonrpc": "2.0", "id": 2, "method": METHOD_EFFECTIVE_COMPUTE,
            "params": {"dir": project, "harness": "claude", "probe_project_mcp": true}
        })
        .to_string()
        .into(),
    ))
    .await?;
    let mut waiters =
        tokio::time::timeout(Duration::from_secs(3), accept_pipe_waiters(&monitor)).await??;
    let mut handle = Some(harness.handle);
    let cleanup = async {
        let expected_hint = if stop == ProbeStop::StartupFailure {
            waiters[0].1.get_mut().write_all(b"!").await?;
            "fixture startup failed"
        } else {
            "timed out"
        };
        match stop {
            ProbeStop::Disconnect => {
                // A ping and a second pipelined request arrive while the probe
                // runs. Neither may hide the following disconnect from the
                // server's read loop.
                ws.send(Message::Ping(b"probe-prefetch".to_vec().into()))
                    .await?;
                ws.send(Message::Text(
                    json!({
                        "jsonrpc": "2.0", "id": 3, "method": METHOD_DAEMON_STATUS
                    })
                    .to_string()
                    .into(),
                ))
                .await?;
                ws.send(Message::Close(None)).await?;
            }
            ProbeStop::Shutdown => handle.take().context("server handle")?.shutdown().await,
            ProbeStop::Deadline | ProbeStop::StartupFailure => loop {
                let message = ws
                    .next()
                    .await
                    .ok_or_else(|| anyhow::anyhow!("no deadline response"))??;
                let Message::Text(text) = message else {
                    continue;
                };
                let response: Value = serde_json::from_str(&text)?;
                if response["id"] == 2 {
                    assert!(
                        response["result"]["rows"]
                            .as_array()
                            .context("Effective config rows")?
                            .iter()
                            .any(|row| row["name"] == "pipe-wait"
                                && row["tokens"]["hint"]
                                    .as_str()
                                    .is_some_and(|hint| hint.contains(expected_hint))),
                        "{response}"
                    );
                    break;
                }
            },
        }
        if matches!(stop, ProbeStop::Disconnect | ProbeStop::Shutdown) {
            check_probe_disconnect(&mut ws, stop).await?;
        }
        for (label, (pid, stream)) in ["parent", "child"].into_iter().zip(&mut waiters) {
            let closed = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut [0]))
                .await
                .with_context(|| {
                    format!("{stop:?}: readiness socket stayed open for {label} {pid}")
                })?;
            match closed {
                Ok(count) => assert_eq!(count, 0, "waiter readiness socket must close"),
                Err(err) if err.kind() == std::io::ErrorKind::ConnectionReset => {}
                Err(err) => return Err(err.into()),
            }
        }
        Ok::<(), anyhow::Error>(())
    };
    let budget = if stop == ProbeStop::Deadline { 8 } else { 3 };
    tokio::time::timeout(Duration::from_secs(budget), cleanup)
        .await
        .map_err(|_| anyhow::anyhow!("{stop:?}: caller or process cleanup timed out"))??;
    // Check the process table separately from the socket cleanup deadline.
    // On Windows this includes starting a PowerShell process.
    tokio::time::timeout(
        Duration::from_secs(10),
        assert_pipe_waiters_exited(&waiters),
    )
    .await
    .with_context(|| format!("{stop:?}: process exit check timed out"))??;
    if let Some(handle) = handle {
        handle.shutdown().await;
    }
    Ok(())
}

async fn wait_for_sync_helper(ws: &mut WsClient, git_dir: &std::path::Path) -> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if git_dir.join("helper-started").exists() {
                    break Ok::<(), anyhow::Error>(());
                }
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_millis(20)) => {}
                    frame = ws.next() => {
                        match frame.context("socket closed before helper startup")?? {
                            Message::Text(text) => {
                                let response: Value = serde_json::from_str(&text)?;
                                anyhow::ensure!(response["id"] != 2, "sync finished before helper startup: {response}");
                            }
                            Message::Close(_) => anyhow::bail!("socket closed before helper startup"),
                            _ => {}
                        }
                    }
                }
            }
        })
        .await
        .context("pre-commit helper did not start")??;
    Ok(())
}

async fn wait_for_sync_unlock(lock: &std::fs::File) -> anyhow::Result<()> {
    use std::fs;
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match lock.try_lock() {
                Ok(()) => break Ok::<(), std::io::Error>(()),
                Err(fs::TryLockError::WouldBlock) => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(fs::TryLockError::Error(err)) => break Err(err),
            }
        }
    })
    .await
    .context("sync failed to release its Machine-local lock")??;
    Ok(())
}

fn is_usage_changed_notification(message: &Message) -> bool {
    let Message::Text(text) = message else {
        return false;
    };
    serde_json::from_str::<Value>(text).is_ok_and(|value| {
        value.get("id").is_none()
            && value.get("method").and_then(Value::as_str)
                == Some(zaino_protocol::NOTIFY_USAGE_CHANGED)
    })
}

async fn wait_for_close_ignoring_usage_changed(
    ws: &mut WsClient,
    limit: Duration,
) -> anyhow::Result<Option<Result<Message, tokio_tungstenite::tungstenite::Error>>> {
    tokio::time::timeout(limit, async {
        loop {
            match ws.next().await {
                Some(Ok(message)) if is_usage_changed_notification(&message) => {}
                other => break other,
            }
        }
    })
    .await
    .map_err(Into::into)
}

async fn check_probe_disconnect(ws: &mut WsClient, stop: ProbeStop) -> anyhow::Result<()> {
    let drained = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match ws.next().await {
                None | Some(Ok(Message::Close(_))) => break Ok(()),
                Some(Ok(Message::Pong(_))) if stop == ProbeStop::Disconnect => {}
                Some(Ok(message)) if is_usage_changed_notification(&message) => {}
                Some(Ok(message)) => {
                    break Err(anyhow::anyhow!(
                        "{stop:?}: expected connection close before {message:?}"
                    ));
                }
                Some(Err(err)) => {
                    break Err(anyhow::anyhow!("{stop:?}: read error: {err}"));
                }
            }
        }
    })
    .await;
    match drained {
        Ok(result) => result?,
        Err(_) => {
            return Err(anyhow::anyhow!(
                "{stop:?}: server did not close the connection after the prefetched frame"
            ));
        }
    }
    Ok(())
}

#[expect(
    clippy::disallowed_methods,
    reason = "Integration test accepts and reads raw pipe waiter connections"
)]
async fn accept_pipe_waiters(
    monitor: &tokio::net::TcpListener,
) -> anyhow::Result<Vec<(u32, tokio::io::BufReader<TcpStream>)>> {
    use tokio::io::AsyncBufReadExt as _;

    let mut waiters = Vec::new();
    for expected in ["parent", "child"] {
        let (stream, _) = monitor.accept().await?;
        let mut stream = tokio::io::BufReader::new(stream);
        let mut line = String::new();
        stream.read_line(&mut line).await?;
        let (label, pid) = line
            .trim_end()
            .split_once(' ')
            .context("waiter readiness")?;
        assert_eq!(label, expected);
        waiters.push((pid.parse()?, stream));
    }
    assert_ne!(waiters[0].0, waiters[1].0);
    Ok(waiters)
}

async fn assert_pipe_waiters_exited(
    waiters: &[(u32, tokio::io::BufReader<TcpStream>)],
) -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        use nix::sys::signal::kill;
        use nix::{errno::Errno, unistd::Pid};

        for (pid, _) in waiters {
            let pid = Pid::from_raw(i32::try_from(*pid)?);
            while kill(pid, None) != Err(Errno::ESRCH) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }
    #[cfg(windows)]
    {
        let script = format!(
            "while (Get-Process -Id {},{} -ErrorAction SilentlyContinue) {{ Start-Sleep -Milliseconds 25 }}",
            waiters[0].0, waiters[1].0
        );
        let status = tokio::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            // PowerShell 7 module paths break module autoload in Windows PowerShell.
            .env_remove("PSModulePath")
            .kill_on_drop(true)
            .status()
            .await?;
        assert!(status.success(), "waiter PIDs still present: {waiters:?}");
    }
    Ok(())
}

#[tokio::test]
async fn sync_reports_failed_git_exit_and_failed_rollback_at_both_boundaries() -> anyhow::Result<()>
{
    let remote_home = TempDir::new()?;
    let remote = remote_home.path().join("remote.git");
    super::sync::init_bare_remote(&remote);
    let upstream = setup_sync_machine(remote_home.path(), "upstream", &remote)?;
    let expected_remote_head = git_head(&upstream);

    let mut pull_code = None;
    for rpc in [false, true] {
        let harness = TestHarness::start().await?;
        let home = harness.tmp.path();
        let store = setup_sync_machine(home, "ws-test", &remote)?;
        let pre_sync_head = git_head(&store);
        let pending = "rules/--pending note.md";
        let local = store.join(pending);
        let native = home.join(".claude").join(pending);
        let upstream_rule = upstream.join("rules/upstream.md");
        std::fs::write(&upstream_rule, format!("# Upstream change {rpc}\n"))?;
        run_parity_cli(remote_home.path(), &["sync"])?;
        let remote_head = git_head(&upstream);
        assert_ne!(remote_head, expected_remote_head);
        std::fs::write(&local, "# Pending work\n")?;

        let hook = store.join(".git/hooks/pre-rebase");
        super::sync::git_cmd(&store, &["config", "core.hooksPath", ".git/hooks"]);
        let body =
            "#!/bin/sh\nprintf 'fixture refused rebase\\n' >&2\n: > .git/index.lock\nexit 17\n";
        std::fs::write(&hook, body)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o700))?;
        }

        let diagnostic = if rpc {
            let mut ws = harness.connect().await?;
            assert!(initialize_client(&mut ws, 1).await?.get("result").is_some());
            let failed = send_rpc(&mut ws, 2, METHOD_SYNC_RUN, None).await?;
            assert_eq!(failed["error"]["code"], DOMAIN_ERROR, "{failed}");
            assert_no_change_notification(&mut ws, "sync").await?;
            failed["error"]["message"]
                .as_str()
                .expect("RPC diagnostic")
                .to_owned()
        } else {
            let trace = home.join("git-trace.json");
            let output = super::import::daemon_cmd(home)
                .arg("sync")
                .env("GIT_TRACE2_EVENT", &trace)
                .output()?;
            assert!(!output.status.success(), "CLI reported successful sync");
            assert!(
                output.stdout.is_empty(),
                "CLI reported generate or sync success"
            );
            let diagnostic = String::from_utf8(output.stderr)?;
            assert!(
                diagnostic.contains("fixture refused rebase"),
                "{diagnostic}"
            );
            pull_code = Some(assert_sync_git_trace(&trace, &pre_sync_head, pending)?);
            diagnostic
        };
        let pull_code = pull_code.expect("the CLI run records the pull exit code first");
        assert!(
            diagnostic.contains(&format!(
                "pull --rebase origin -- refs/heads/main` failed ({pull_code})"
            )),
            "{diagnostic}"
        );
        assert!(
            diagnostic.contains("fixture refused rebase"),
            "{diagnostic}"
        );
        assert!(
            diagnostic.contains("rollback could not restore Store"),
            "{diagnostic}"
        );
        assert!(
            diagnostic.contains(&store.display().to_string()),
            "{diagnostic}"
        );
        assert!(diagnostic.contains("index.lock"), "{diagnostic}");
        assert!(
            diagnostic.contains(&format!("reset --mixed {pre_sync_head} --")),
            "{diagnostic}"
        );
        assert_eq!(std::fs::read_to_string(local)?, "# Pending work\n");
        let committed = super::sync::git_cmd(&store, &["show", &format!("HEAD:{pending}")]);
        assert_eq!(committed.stdout, b"# Pending work\n");
        assert_ne!(
            git_head(&store),
            pre_sync_head,
            "local commit survives failed rollback"
        );
        assert_eq!(git_head(&remote), remote_head, "failed sync must not push");
        assert!(!native.exists(), "failed sync must not generate");
        assert!(store.join(".git/index.lock").is_file());
        harness.handle.shutdown().await;
    }
    Ok(())
}

fn setup_sync_machine(
    home: &Path,
    machine: &str,
    remote: &Path,
) -> anyhow::Result<std::path::PathBuf> {
    run_parity_cli(
        home,
        &[
            "init",
            "--machine",
            machine,
            "--remote",
            remote.to_str().context("UTF-8 remote")?,
        ],
    )?;
    let store = home.join(".zaino");
    super::sync::git_cmd(&store, &["init", "-b", "main"]);
    super::sync::git_cmd(&store, &["config", "user.name", "Integration Test"]);
    super::sync::git_cmd(
        &store,
        &["config", "user.email", "integration@example.test"],
    );
    if machine == "upstream" {
        std::fs::write(store.join("rules/base.md"), "# Base\n")?;
    }
    run_parity_cli(home, &["sync"])?;
    Ok(store)
}

fn git_head(dir: &Path) -> String {
    let output = super::sync::git_cmd(dir, &["rev-parse", "HEAD"]);
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// Checks the git trace of a failed sync and returns the exit code of `git pull`.
///
/// Git reports a refused `pre-rebase` hook as 1 or 128 depending on its version.
fn assert_sync_git_trace(trace: &Path, pre_sync_head: &str, pending: &str) -> anyhow::Result<i64> {
    let raw = std::fs::read_to_string(trace)?;
    let events = raw
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    let started: Vec<_> = events
        .iter()
        .filter(|event| event["event"] == "start")
        .collect();
    let args_match = |event: &&Value, expected: &[&str]| {
        event["argv"]
            .as_array()
            .and_then(|argv| argv.get(1..))
            .is_some_and(|args| args == expected)
    };
    let pull = started
        .iter()
        .copied()
        .find(|event| {
            args_match(
                event,
                &[
                    "-c",
                    "core.autocrlf=false",
                    "pull",
                    "--rebase",
                    "origin",
                    "--",
                    "refs/heads/main",
                ],
            )
        })
        .ok_or_else(|| {
            anyhow::anyhow!(
                "expected exact pull arguments in {:?}",
                started
                    .iter()
                    .map(|event| &event["argv"])
                    .collect::<Vec<_>>()
            )
        })?;
    let exit = events
        .iter()
        .find(|event| event["event"] == "exit" && event["sid"] == pull["sid"]);
    let pull_code = exit
        .and_then(|event| event["code"].as_i64())
        .filter(|code| *code != 0)
        .ok_or_else(|| anyhow::anyhow!("expected a failed pull exit, got {exit:?}"))?;
    assert!(
        events
            .iter()
            .any(|event| event["event"] == "child_exit" && event["code"] == 17)
    );
    assert!(
        started
            .iter()
            .any(|event| args_match(event, &["reset", "--mixed", pre_sync_head, "--"]))
    );
    assert!(
        started.iter().any(|event| args_match(
            event,
            &[
                "commit",
                "-m",
                &format!("sync(ws-test): update {pending}"),
                "-m",
                &format!("Machine: ws-test\nChanged paths:\n- {pending}"),
            ]
        )),
        "commit message must stay in two arguments"
    );
    Ok(pull_code)
}

#[tokio::test]
async fn config_import_file_classifies_converts_and_rejects_unsafe_sources() {
    let harness = TestHarness::start().await.expect("start harness");
    let mut ws = harness.connect().await.expect("connect ws");
    let init = initialize_client(&mut ws, 1).await.expect("init");
    assert!(init.get("result").is_some());

    let store_rules = harness.paths.store_root().as_path().join("rules");
    let rule_src = harness.tmp.path().join(".claude/rules/project-rule.md");
    std::fs::create_dir_all(rule_src.parent().expect("parent")).expect("create rules dir");
    std::fs::write(
        &rule_src,
        "<!-- claude-only -->\nUse Claude.\n<!-- /claude-only -->\n",
    )
    .expect("write project rule");

    let imported = send_rpc(
        &mut ws,
        10,
        METHOD_CONFIG_IMPORT_FILE,
        Some(json!({ "source_path": rule_src.display().to_string() })),
    )
    .await
    .expect("rpc");
    assert_eq!(imported["result"]["store_path"], "rules/project-rule.md");
    let stored =
        std::fs::read_to_string(store_rules.join("project-rule.md")).expect("read imported rule");
    assert!(stored.contains("<!-- harness: claude -->"));
    assert!(!stored.contains("claude-only"));

    let before = std::fs::read_dir(&store_rules)
        .expect("read rules dir")
        .count();
    let unsupported_src = harness.tmp.path().join("random.txt");
    std::fs::write(&unsupported_src, "not Agent config\n").expect("write unsupported");
    let rejected = send_rpc(
        &mut ws,
        11,
        METHOD_CONFIG_IMPORT_FILE,
        Some(json!({ "source_path": unsupported_src.display().to_string() })),
    )
    .await
    .expect("rpc");
    assert_eq!(rejected["error"]["code"], INVALID_PARAMS);
    assert_eq!(
        std::fs::read_dir(&store_rules)
            .expect("read rules dir")
            .count(),
        before
    );

    let secret_src = harness.tmp.path().join(".claude/rules/secret-rule.md");
    std::fs::write(
        &secret_src,
        "api_key = sk-fake-000000000000\nKeep this line.\n",
    )
    .expect("write secret rule");
    let secret_import = send_rpc(
        &mut ws,
        12,
        METHOD_CONFIG_IMPORT_FILE,
        Some(json!({ "source_path": secret_src.display().to_string() })),
    )
    .await
    .expect("rpc");
    assert_eq!(secret_import["error"]["code"], INVALID_PARAMS);
    assert!(
        secret_import["error"]["message"]
            .as_str()
            .is_some_and(|msg| msg.contains("secret")),
        "expected secret-skip error message, got: {secret_import}"
    );
    assert!(
        !store_rules.join("secret-rule.md").exists(),
        "skipped markdown file must not be written to Store"
    );

    let mismatch_src = harness.tmp.path().join(".claude/rules/mismatch.md");
    std::fs::write(&mismatch_src, "# Mismatch\n").expect("write mismatch rule");
    let mismatch = send_rpc(
        &mut ws,
        13,
        METHOD_CONFIG_IMPORT_FILE,
        Some(json!({
            "source_path": mismatch_src.display().to_string(),
            "store_path": "policies/mismatch.toml"
        })),
    )
    .await
    .expect("rpc");
    assert_eq!(mismatch["error"]["code"], INVALID_PARAMS);
    assert!(!store_rules.join("mismatch.md").exists());

    harness.handle.shutdown().await;
}

#[tokio::test]
async fn config_import_file_handles_mcp_and_settings_destinations() {
    let harness = TestHarness::start().await.expect("start harness");
    let mut ws = harness.connect().await.expect("connect ws");
    let init = initialize_client(&mut ws, 1).await.expect("init");
    assert!(init.get("result").is_some());

    let mcp_source = harness.tmp.path().join(".claude.json");
    std::fs::write(
        &mcp_source,
        r#"{
  "mcpServers": {
    "github": {
      "command": "npx",
      "args": ["-y", "server-github"],
      "env": { "GITHUB_TOKEN": "ghp_neverwrite000000" }
    }
  }
}"#,
    )
    .expect("write mcp source");
    let mcp_import = send_rpc(
        &mut ws,
        10,
        METHOD_CONFIG_IMPORT_FILE,
        Some(json!({ "source_path": mcp_source.display().to_string() })),
    )
    .await
    .expect("rpc");
    assert_eq!(mcp_import["result"]["store_path"], "mcp/github.toml");
    assert_eq!(
        mcp_import["result"]["skipped_secret_count"], 1,
        "partial skip must be reported in the response: {mcp_import}"
    );
    let mcp_path = harness.paths.store_root().as_path().join("mcp/github.toml");
    let mcp = std::fs::read_to_string(&mcp_path).expect("read imported mcp");
    assert!(!mcp.contains("ghp_neverwrite000000"));
    assert!(mcp.contains("command"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&mcp_path)
            .expect("mcp metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "new MCP file mode was {mode:o}");
    }

    let settings_source = harness.tmp.path().join(".claude/settings.json");
    std::fs::create_dir_all(settings_source.parent().expect("parent")).expect("settings dir");
    let original_settings = r#"{
  "permissions": { "allow": ["Bash(git status*)"] },
  "env": { "OPENAI_API_KEY": "sk-fake-000000000000" }
}"#;
    std::fs::write(&settings_source, original_settings).expect("write settings source");
    let settings_import = send_rpc(
        &mut ws,
        11,
        METHOD_CONFIG_IMPORT_FILE,
        Some(json!({ "source_path": settings_source.display().to_string() })),
    )
    .await
    .expect("rpc");
    let store_path = settings_import["result"]["store_path"]
        .as_str()
        .expect("store_path");
    assert!(
        ["policies/imported.toml", "settings.toml"].contains(&store_path),
        "unexpected settings destination {store_path}"
    );
    let store = harness.paths.store_root().as_path();
    assert!(store.join("policies/imported.toml").is_file());
    let settings = std::fs::read_to_string(store.join("settings.toml")).expect("read settings");
    assert!(!settings.contains("sk-fake-000000000000"));

    let noop = send_rpc(
        &mut ws,
        12,
        METHOD_CONFIG_IMPORT_FILE,
        Some(json!({ "source_path": settings_source.display().to_string() })),
    )
    .await
    .expect("rpc");
    assert!(noop.get("error").is_none(), "{noop}");
    assert_eq!(
        std::fs::read_to_string(store.join("settings.toml")).expect("read settings"),
        settings
    );

    std::fs::write(
        &settings_source,
        r#"{
  "permissions": { "allow": ["Bash(git status*)"] },
  "env": { "OPENAI_API_KEY": "sk-fake-000000000000", "OTHER": "value" }
}"#,
    )
    .expect("write changed settings source");
    let rejected = send_rpc(
        &mut ws,
        13,
        METHOD_CONFIG_IMPORT_FILE,
        Some(json!({ "source_path": settings_source.display().to_string() })),
    )
    .await
    .expect("rpc");
    assert_eq!(rejected["error"]["code"], INVALID_PARAMS);
    assert_eq!(rejected["error"]["data"]["kind"], "destination_exists");
    assert!(
        rejected["error"]["data"]["store_paths"]
            .as_array()
            .expect("store_paths")
            .iter()
            .any(|path| path == "settings.toml")
    );
    assert_eq!(
        std::fs::read_to_string(store.join("settings.toml")).expect("read settings"),
        settings
    );

    harness.handle.shutdown().await;
}

#[tokio::test]
async fn config_import_file_reports_real_mcp_renames_and_removals() {
    let harness = TestHarness::start().await.expect("start harness");
    let mut ws = harness.connect().await.expect("connect ws");
    let init = initialize_client(&mut ws, 1).await.expect("init");
    assert!(init.get("result").is_some());

    let store = harness.paths.store_root().as_path();
    std::fs::write(
        store.join("mcp/github.toml"),
        "transport = \"stdio\"\ncommand = \"old\"\nharnesses = [\"agy\"]\n",
    )
    .expect("write existing mcp");
    let source = harness.tmp.path().join(".claude.json");
    std::fs::write(
        &source,
        r#"{
  "mcpServers": {
    "github": { "command": "npx", "args": ["-y", "server-github"] }
  }
}"#,
    )
    .expect("write mcp source");

    let imported = confirm_import(&mut ws, 10, &source, "mcp/github.toml")
        .await
        .expect("confirm import");
    let store_path = imported["result"]["store_path"]
        .as_str()
        .expect("store_path");
    assert_ne!(store_path, "mcp/github.toml");
    assert!(
        ["mcp/github-claude.toml", "mcp/github-agy.toml"].contains(&store_path),
        "unexpected real destination {store_path}"
    );
    assert!(!store.join("mcp/github.toml").exists());
    assert!(store.join("mcp/github-claude.toml").is_file());
    assert!(store.join("mcp/github-agy.toml").is_file());

    let notification = loop {
        let notif = recv_notification(&mut ws, NOTIFY_CONFIG_CHANGED)
            .await
            .expect("notif");
        if notif["params"]["reason"] == "import_file" {
            break notif;
        }
    };
    let paths = notification["params"]["paths"]
        .as_array()
        .expect("paths")
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    assert!(
        paths.contains(&"mcp/github.toml"),
        "removed path missing: {paths:?}"
    );
    assert!(paths.contains(&"mcp/github-claude.toml"));
    assert!(paths.contains(&"mcp/github-agy.toml"));

    harness.handle.shutdown().await;
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "Linear guard-matrix test covering path validation, symlink confinement, and size caps"
)]
async fn store_path_guards_symlink_confinement_and_size_caps() {
    let harness = TestHarness::start().await.expect("start harness");
    let mut ws = harness.connect().await.expect("connect ws");
    let init = initialize_client(&mut ws, 1).await.expect("init");
    assert!(init.get("result").is_some());

    // 1. Invalid paths are rejected before resolving the Store destination.
    let source_ok = harness.tmp.path().join("ok.md");
    std::fs::write(&source_ok, "# ok\n").expect("write source");
    let sentinel = harness.tmp.path().join("outside.md");
    std::fs::write(&sentinel, b"outside sentinel").expect("seed outside sentinel");
    for bad_path in [
        sentinel.to_str().expect("absolute sentinel"),
        "../outside.md",
        "-option.md",
        "rules/./ok.md",
        "rules/ok.md.",
        ".git/config",
        "sub/.GIT/HEAD",
        "sub/.git. /config",
        "sub/.g\u{200c}it/config",
        "sub/GIT~1/config",
        "rules/foo:bar.md",
    ] {
        let resp = send_rpc(
            &mut ws,
            10,
            METHOD_CONFIG_IMPORT_FILE,
            Some(json!({
                "source_path": source_ok.display().to_string(),
                "store_path": bad_path,
                "overwrite": true
            })),
        )
        .await
        .expect("rpc");
        assert_eq!(
            resp["error"]["code"], INVALID_PARAMS,
            "expected INVALID_PARAMS for {bad_path}"
        );

        let read_resp = send_rpc(
            &mut ws,
            11,
            METHOD_CONFIG_READ,
            Some(json!({ "path": bad_path })),
        )
        .await
        .expect("rpc");
        assert_eq!(
            read_resp["error"]["code"], INVALID_PARAMS,
            "expected INVALID_PARAMS for config.read {bad_path}"
        );

        let adopt_resp = send_rpc(
            &mut ws,
            12,
            METHOD_CONFIG_ADOPT,
            Some(json!({ "source_path": source_ok, "store_path": bad_path })),
        )
        .await
        .expect("rpc");
        assert_eq!(adopt_resp["error"]["code"], INVALID_PARAMS);
        assert_eq!(
            adopt_resp["error"]["message"],
            "invalid Store-relative path"
        );
    }
    assert_eq!(
        std::fs::read(&sentinel).expect("outside sentinel"),
        b"outside sentinel"
    );

    // 2. Symlink at intermediate or leaf component below Store root is rejected on read and write
    #[cfg(any(unix, windows))]
    {
        let outside_dir = harness.tmp.path().join("outside_dir");
        std::fs::create_dir_all(&outside_dir).expect("create outside_dir");
        let outside_file = outside_dir.join("keep.md");
        std::fs::write(&outside_file, "keep outside").expect("write outside");

        let rules_dir = harness.paths.store_root().as_path().join("rules");
        link_test_directory(&outside_dir, &rules_dir.join("linked_dir"))
            .expect("link rules directory");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside_file, rules_dir.join("linked_file.md"))
            .expect("symlink file");

        let read_dir_link = send_rpc(
            &mut ws,
            20,
            METHOD_CONFIG_READ,
            Some(json!({ "path": "rules/linked_dir/keep.md" })),
        )
        .await
        .expect("rpc");
        assert_eq!(read_dir_link["error"]["code"], DOMAIN_ERROR);
        assert!(
            read_dir_link["error"]["message"]
                .as_str()
                .expect("diagnostic")
                .contains("linked_dir")
        );

        let skill_src = harness
            .tmp
            .path()
            .join(".claude/skills/demo/references/escaped.md");
        std::fs::create_dir_all(skill_src.parent().expect("parent")).expect("create skill dir");
        std::fs::write(&skill_src, "# Escaped\n").expect("write skill source");
        let skills_dir = harness.paths.store_root().as_path().join("skills");
        if skills_dir.exists() {
            std::fs::remove_dir_all(&skills_dir).expect("remove skills dir");
        }
        link_test_directory(&outside_dir, &skills_dir).expect("link skills directory");

        let write_dir_link = send_rpc(
            &mut ws,
            21,
            METHOD_CONFIG_IMPORT_FILE,
            Some(json!({
                "source_path": skill_src.display().to_string(),
                "overwrite": true
            })),
        )
        .await
        .expect("rpc");
        assert!(write_dir_link.get("error").is_some());
        assert!(!outside_dir.join("escaped.md").exists());

        #[cfg(unix)]
        {
            let linked_src = harness.tmp.path().join("linked_file.md");
            std::fs::write(&linked_src, "# Linked\n").expect("write linked source");
            let write_file_link = send_rpc(
                &mut ws,
                22,
                METHOD_CONFIG_IMPORT_FILE,
                Some(json!({
                    "source_path": linked_src.display().to_string(),
                    "overwrite": true
                })),
            )
            .await
            .expect("rpc");
            assert!(write_file_link.get("error").is_some());
        }
        assert_eq!(
            std::fs::read_to_string(&outside_file).expect("read outside"),
            "keep outside"
        );
    }

    // 3. Files larger than 1 MiB are rejected by config.read and config.import_file
    let big_src = harness.tmp.path().join("big.md");
    std::fs::write(&big_src, vec![b'a'; 1024 * 1024 + 1]).expect("write big src");
    let big_import = send_rpc(
        &mut ws,
        30,
        METHOD_CONFIG_IMPORT_FILE,
        Some(json!({
            "source_path": big_src.display().to_string(),
            "store_path": "rules/big.md",
            "overwrite": true
        })),
    )
    .await
    .expect("rpc");
    assert!(big_import.get("error").is_some());

    let big_store = harness
        .paths
        .store_root()
        .as_path()
        .join("rules/big_store.md");
    std::fs::write(&big_store, vec![b'b'; 1024 * 1024 + 1]).expect("write big store");
    let big_read = send_rpc(
        &mut ws,
        31,
        METHOD_CONFIG_READ,
        Some(json!({ "path": "rules/big_store.md" })),
    )
    .await
    .expect("rpc");
    assert!(big_read.get("error").is_some());

    harness.handle.shutdown().await;

    // 4. Auth token writer refuses to overwrite a symlink at token_path
    #[cfg(unix)]
    {
        let tmp2 = TempDir::new().expect("temp dir");
        let overrides = PathOverrides {
            home_dir: Some(tmp2.path().to_path_buf()),
            store_dir: Some(tmp2.path().join(".zaino")),
            config_dir: Some(tmp2.path().join("config")),
            data_dir: Some(tmp2.path().join("data")),
            ..PathOverrides::default()
        };
        let paths2 = DaemonPaths::resolve(&overrides).expect("resolve paths");
        std::fs::create_dir_all(paths2.data_dir()).expect("create data dir");
        let decoy = tmp2.path().join("decoy");
        std::fs::write(&decoy, "keep").expect("write decoy");
        std::os::unix::fs::symlink(&decoy, paths2.auth_token_path()).expect("symlink token");

        let err = start_server(ServeConfig {
            paths: paths2,
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            env_role: None,
            shutdown: CancellationToken::new(),
        })
        .await
        .err()
        .expect("server start must fail when token_path is a symlink");
        assert!(matches!(err, ServerError::WriteToken { .. }));
        assert_eq!(std::fs::read_to_string(&decoy).expect("read decoy"), "keep");
    }
}

#[cfg(any(unix, windows))]
fn link_test_directory(target: &Path, link: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    super::junctions::create_junction(target, link)
}

#[tokio::test]
async fn stalled_handshake_does_not_block_shutdown_and_bind_failure_preserves_token() {
    let harness = TestHarness::start().await.expect("start harness");

    // 1. Bind failure on already-bound port must not overwrite the running server's token file.
    let err = start_server(ServeConfig {
        paths: harness.paths.clone(),
        bind_addr: harness.handle.local_addr,
        env_role: None,
        shutdown: CancellationToken::new(),
    })
    .await
    .err()
    .expect("binding to already-bound address must fail");
    assert!(matches!(err, ServerError::Bind { .. }));
    let unchanged =
        std::fs::read_to_string(&harness.handle.token_path).expect("read token") == harness.token;
    assert!(unchanged, "a bind failure must preserve the token");

    // A Daemon on a different port still cannot replace the same data directory's token.
    let conflicting = start_server(ServeConfig {
        paths: harness.paths.clone(),
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        env_role: None,
        shutdown: CancellationToken::new(),
    })
    .await;
    assert!(matches!(conflicting, Err(ServerError::TokenLockBusy)));
    let unchanged =
        std::fs::read_to_string(&harness.handle.token_path).expect("read token") == harness.token;
    assert!(unchanged, "a lock conflict must preserve the token");

    // 2. A stalled TCP client that never sends an HTTP upgrade must not deadlock shutdown.
    let _stalled = TcpStream::connect(harness.handle.local_addr)
        .await
        .expect("connect raw tcp");

    tokio::time::timeout(Duration::from_secs(2), harness.handle.shutdown())
        .await
        .expect("shutdown must not hang on stalled upgrade");
}

#[tokio::test]
async fn settings_update_rejects_embedded_credentials_and_serializes_mutations() {
    let harness = TestHarness::start().await.expect("start harness");
    let mut ws1 = harness.connect().await.expect("connect ws1");
    let mut ws2 = harness.connect().await.expect("connect ws2");
    assert!(
        initialize_client(&mut ws1, 1)
            .await
            .expect("init1")
            .get("result")
            .is_some()
    );
    assert!(
        initialize_client(&mut ws2, 1)
            .await
            .expect("init2")
            .get("result")
            .is_some()
    );

    let bad_remote = send_rpc(
        &mut ws1,
        2,
        METHOD_SETTINGS_UPDATE,
        Some(json!({ "remote": "https://user:secret@example.com/store.git" })),
    )
    .await
    .expect("rpc");
    assert_eq!(bad_remote["error"]["code"], INVALID_PARAMS);

    // Concurrent settings.update across two connections must serialize and leave valid preferences.json.
    let (r1, r2) = tokio::join!(
        send_rpc(
            &mut ws1,
            3,
            METHOD_SETTINGS_UPDATE,
            Some(json!({ "search_roots": ["/tmp/a"] })),
        ),
        send_rpc(
            &mut ws2,
            3,
            METHOD_SETTINGS_UPDATE,
            Some(json!({ "search_roots": ["/tmp/b"] })),
        ),
    );
    assert!(r1.expect("r1").get("result").is_some());
    assert!(r2.expect("r2").get("result").is_some());

    let prefs_raw =
        std::fs::read_to_string(harness.paths.preferences_path()).expect("read preferences.json");
    let prefs_val: Value = serde_json::from_str(&prefs_raw).expect("valid preferences.json");
    assert!(prefs_val["search_roots"].is_array());

    harness.handle.shutdown().await;
}

#[tokio::test]
async fn settings_update_keeps_the_stored_machine_role() {
    let harness = TestHarness::start().await.expect("start harness");
    save_local_settings(
        &harness.paths,
        &LocalSettings {
            machine: MachineName::new("ws-test").expect("valid machine"),
            remote: None,
            role: Some("planner".to_owned()),
        },
    )
    .expect("save local settings with role");

    let mut ws = harness.connect().await.expect("connect ws");
    assert!(
        initialize_client(&mut ws, 1)
            .await
            .expect("init")
            .get("result")
            .is_some()
    );

    let updated = send_rpc(
        &mut ws,
        2,
        METHOD_SETTINGS_UPDATE,
        Some(json!({ "machine": "ws-test" })),
    )
    .await
    .expect("rpc");
    assert_eq!(updated["result"]["machine"], "ws-test");

    let settings = load_local_settings(&harness.paths)
        .expect("load local settings")
        .expect("local settings exist");
    assert_eq!(settings.role.as_deref(), Some("planner"));

    harness.handle.shutdown().await;
}

#[tokio::test]
async fn effective_compute_uses_the_server_env_role() {
    let harness = TestHarness::start_with_env_role(Some("planner".to_owned()))
        .await
        .expect("start harness");
    std::fs::write(
        harness
            .paths
            .store_root()
            .as_path()
            .join("roles")
            .join("planner.toml"),
        "name = \"Planner\"\n",
    )
    .expect("write planner role");

    let mut ws = harness.connect().await.expect("connect ws");
    assert!(
        initialize_client(&mut ws, 1)
            .await
            .expect("init")
            .get("result")
            .is_some()
    );

    let computed = send_rpc(
        &mut ws,
        2,
        METHOD_EFFECTIVE_COMPUTE,
        Some(json!({
            "dir": harness.tmp.path().display().to_string(),
            "harness": "claude"
        })),
    )
    .await
    .expect("rpc");
    assert_eq!(computed["result"]["role_id"], "planner");

    harness.handle.shutdown().await;
}

#[tokio::test]
async fn effective_compute_explicit_default_previews_shared_config_under_env_role() {
    let harness = TestHarness::start_with_env_role(Some("planner".to_owned()))
        .await
        .expect("start harness");
    let store = harness.paths.store_root().as_path();
    std::fs::write(
        store.join("roles/planner.toml"),
        "name = \"Planner\"\ninstructions = \"Plan carefully.\"\n",
    )
    .expect("write planner role");
    std::fs::write(
        store.join("rules/planner-only.md"),
        "---\nroles: [planner]\n---\n# Planner only\n",
    )
    .expect("write planner rule");

    let mut ws = harness.connect().await.expect("connect ws");
    assert!(
        initialize_client(&mut ws, 1)
            .await
            .expect("init")
            .get("result")
            .is_some()
    );

    let computed = send_rpc(
        &mut ws,
        2,
        METHOD_EFFECTIVE_COMPUTE,
        Some(json!({
            "dir": harness.tmp.path().display().to_string(),
            "harness": "claude",
            "role": "Default"
        })),
    )
    .await
    .expect("rpc");
    assert!(computed.get("error").is_none(), "{computed}");
    assert_eq!(computed["result"]["role_id"], Value::Null);
    let rows = computed["result"]["rows"].as_array().expect("rows");
    assert!(
        !rows.iter().any(|row| row["name"]
            .as_str()
            .is_some_and(|name| name.starts_with("role:planner instructions"))),
        "Default preview leaked Machine Role instructions: {computed}"
    );

    harness.handle.shutdown().await;
}

#[tokio::test]
async fn effective_compute_matches_cli_status_for_role_and_unprobed_project_mcp()
-> anyhow::Result<()> {
    let harness = TestHarness::start().await?;
    let store = harness.paths.store_root().as_path();
    std::fs::write(
        store.join("roles/planner.toml"),
        "name = \"Planner\"\ninstructions = \"Plan carefully.\"\n",
    )?;
    let project = harness.tmp.path().join("workspace");
    std::fs::create_dir_all(&project)?;
    std::fs::write(
        project.join(".mcp.json"),
        json!({
            "mcpServers": {
                "untested-project": {
                    "command": "definitely-not-a-real-mcp-command",
                    "args": []
                }
            }
        })
        .to_string(),
    )?;

    let mut ws = harness.connect().await?;
    assert!(initialize_client(&mut ws, 1).await?.get("result").is_some());
    let computed = send_rpc(
        &mut ws,
        2,
        METHOD_EFFECTIVE_COMPUTE,
        Some(json!({
            "dir": project.display().to_string(),
            "harness": "claude",
            "role": "planner"
        })),
    )
    .await?;
    assert!(computed.get("error").is_none(), "{computed}");
    assert_eq!(computed["result"]["role_id"], "planner");
    assert_eq!(computed["result"]["policy_id"], "standard-dev");
    let rows = computed["result"]["rows"].as_array().expect("rows");
    let mcp_row = rows
        .iter()
        .find(|row| row["name"] == "untested-project")
        .expect("project MCP row");
    assert_eq!(mcp_row["source"]["kind"], "project");
    assert_eq!(mcp_row["tokens"]["kind"], "unknown");
    let rpc_hint = mcp_row["tokens"]["hint"].as_str().expect("hint");
    assert!(rpc_hint.contains("not probed"), "{computed}");

    let cli = super::import::daemon_cmd(harness.tmp.path())
        .args(["status"])
        .arg(&project)
        .args(["--harness", "claude", "--role", "planner"])
        .output()?;
    anyhow::ensure!(
        cli.status.success(),
        "status failed: {}",
        String::from_utf8_lossy(&cli.stderr)
    );
    let stdout = String::from_utf8(cli.stdout)?;
    assert!(stdout.contains("role: planner"), "{stdout}");
    assert!(stdout.contains("untested-project"), "{stdout}");
    assert!(
        stdout.contains(rpc_hint),
        "CLI hint differs from RPC: {stdout}"
    );

    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn regenerate_reports_only_completed_writes_and_allows_retry() {
    let harness = TestHarness::start().await.expect("start");
    let mut ws = harness.connect().await.expect("connect");
    initialize_client(&mut ws, 1).await.expect("initialize");
    let rules = harness.paths.store_root().as_path().join("rules");
    let first_bytes = b"# First\n";
    let second_bytes = b"# Second\n";
    for (name, body) in [("01.md", first_bytes.as_slice()), ("02.md", second_bytes)] {
        let contents = [b"---\nharnesses: [claude]\n---\n".as_slice(), body].concat();
        std::fs::write(rules.join(name), contents).expect("write Store rule");
    }
    let first = harness
        .tmp
        .path()
        .join(".claude")
        .join("rules")
        .join("01.md");
    let second = harness
        .tmp
        .path()
        .join(".claude")
        .join("rules")
        .join("02.md");
    let blocker = second.join("sentinel");
    std::fs::create_dir_all(&second).expect("obstruct second write");
    std::fs::write(&blocker, b"keep").expect("write sentinel");

    let failed = send_rpc(&mut ws, 2, METHOD_CONFIG_REGENERATE, None)
        .await
        .expect("regenerate with blocker");
    assert_eq!(
        failed["error"]["data"]["written_files"],
        json!([first]),
        "{failed}"
    );
    assert_eq!(failed["error"]["data"]["removed_files"], json!([]));
    let event = recv_notification_matching(&mut ws, NOTIFY_CONFIG_CHANGED, |params| {
        params["reason"] == "regenerate"
    })
    .await
    .expect("partial write notification");
    assert_eq!(event["params"]["paths"], json!([first]));
    assert_eq!(std::fs::read(&first).expect("first write"), first_bytes);
    assert_eq!(std::fs::read(&blocker).expect("unchanged blocker"), b"keep");
    let manifest = || {
        let contents =
            std::fs::read_to_string(harness.paths.state_manifest_path()).expect("read manifest");
        zaino_config::StateManifest::from_json_str(&contents).expect("parse manifest")
    };
    let partial = manifest();
    assert_eq!(partial.entries.len(), 1);
    assert_eq!(
        partial.entries[&first].content_hash,
        zaino_config::sha256_hex(first_bytes)
    );
    assert_eq!(partial.entries[&first].sources, ["rules/01.md"]);

    std::fs::remove_file(&blocker).expect("unblock file");
    std::fs::remove_dir(&second).expect("unblock target");
    let retried = send_rpc(&mut ws, 3, METHOD_CONFIG_REGENERATE, None)
        .await
        .expect("retry");
    assert!(retried["error"].is_null(), "{retried}");
    assert_eq!(retried["result"]["written_files"], json!([first, second]));
    assert_eq!(retried["result"]["removed_files"], json!([]));
    let retry_event = recv_notification_matching(&mut ws, NOTIFY_CONFIG_CHANGED, |params| {
        params["reason"] == "regenerate"
    })
    .await
    .expect("retry notification");
    assert_eq!(retry_event["params"]["paths"], json!([first, second]));
    assert_eq!(
        std::fs::read(&first).expect("first after retry"),
        first_bytes
    );
    assert_eq!(
        std::fs::read(&second).expect("second after retry"),
        second_bytes
    );
    let retried_manifest = manifest();
    std::fs::remove_file(&first).expect("reset first");
    std::fs::remove_file(&second).expect("reset second");
    std::fs::remove_file(harness.paths.state_manifest_path()).expect("reset manifest");
    let clean = send_rpc(&mut ws, 4, METHOD_CONFIG_REGENERATE, None)
        .await
        .expect("clean generation");
    assert_eq!(clean["result"], retried["result"]);
    assert_eq!(manifest(), retried_manifest);
    assert_eq!(std::fs::read(&first).expect("clean first"), first_bytes);
    assert_eq!(std::fs::read(&second).expect("clean second"), second_bytes);
    harness.handle.shutdown().await;
}

#[tokio::test]
async fn config_regenerate_uses_the_server_env_role() {
    let harness = TestHarness::start_with_env_role(Some("planner".to_owned()))
        .await
        .expect("start harness");
    let store = harness.paths.store_root().as_path();
    std::fs::write(store.join("roles/planner.toml"), "name = \"Planner\"\n")
        .expect("write planner role");
    std::fs::write(
        store.join("rules/01-root.md"),
        "---\nroot: true\n---\nShared.\n<!-- role: planner -->\nPlanner only.\n<!-- /role -->\n<!-- role: reviewer -->\nReviewer only.\n<!-- /role -->\n",
    )
    .expect("write root rule");

    let mut ws = harness.connect().await.expect("connect ws");
    assert!(
        initialize_client(&mut ws, 1)
            .await
            .expect("init")
            .get("result")
            .is_some()
    );

    let regenerate = send_rpc(&mut ws, 2, METHOD_CONFIG_REGENERATE, None)
        .await
        .expect("regenerate");
    assert!(regenerate.get("error").is_none(), "{regenerate}");

    let claude_md = std::fs::read_to_string(harness.tmp.path().join(".claude/CLAUDE.md"))
        .expect("read CLAUDE.md");
    assert!(claude_md.contains("Shared."), "{claude_md}");
    assert!(claude_md.contains("Planner only."), "{claude_md}");
    assert!(!claude_md.contains("Reviewer only."), "{claude_md}");
    assert!(!claude_md.contains("<!-- role:"), "{claude_md}");

    harness.handle.shutdown().await;
}

#[tokio::test]
async fn config_approve_lists_and_records_the_exact_reviewed_mcp_url() -> anyhow::Result<()> {
    let harness = TestHarness::start().await?;
    let store = harness.paths.store_root().as_path();
    let source = store.join("mcp/remote.toml");
    let native = harness.tmp.path().join(".gemini/config/mcp_config.json");
    let secret = ["synthetic", "query", "marker"].join("-");
    let write = |path| {
        std::fs::write(
            &source,
            format!(
                "harnesses = [\"agy\"]\ntransport = \"http\"\nurl = \"https://example.invalid/{path}?fixture={secret}\"\n",
            ),
        )
    };
    write("first")?;
    let mut ws = harness.connect().await?;
    assert!(initialize_client(&mut ws, 1).await?.get("result").is_some());

    let first = send_rpc(&mut ws, 2, METHOD_CONFIG_REGENERATE, None).await?;
    let entry = &first["result"]["pending_approvals"][0];
    let id = entry["id"].as_str().expect("pending ID");
    assert!(entry["new"].as_str().expect("preview").contains("/first"));
    assert!(!first.to_string().contains(&secret));
    assert!(!native.exists());

    let pending = send_rpc(&mut ws, 3, zaino_protocol::METHOD_CONFIG_APPROVE, None).await?;
    assert_eq!(pending["result"]["pending_approvals"][0], *entry);
    write("second")?;
    let stale = send_rpc(
        &mut ws,
        8,
        zaino_protocol::METHOD_CONFIG_APPROVE,
        Some(json!({"ids": [id]})),
    )
    .await?;
    assert!(stale.to_string().contains("changed or is gone"), "{stale}");
    write("first")?;
    let approved = send_rpc(
        &mut ws,
        4,
        zaino_protocol::METHOD_CONFIG_APPROVE,
        Some(json!({"ids": [id]})),
    )
    .await?;
    assert_eq!(approved["result"]["approved"], 1);
    write("second")?;
    let second = send_rpc(&mut ws, 5, METHOD_CONFIG_REGENERATE, None).await?;
    let next_id = second["result"]["pending_approvals"][0]["id"]
        .as_str()
        .expect("new ID");
    assert_ne!(id, next_id);
    assert!(!native.exists());

    let approved = send_rpc(
        &mut ws,
        6,
        zaino_protocol::METHOD_CONFIG_APPROVE,
        Some(json!({"ids": [next_id]})),
    )
    .await?;
    assert_eq!(approved["result"]["approved"], 1);
    let applied = send_rpc(&mut ws, 7, METHOD_CONFIG_REGENERATE, None).await?;
    assert_eq!(applied["result"]["pending_approvals"], json!([]));
    assert!(std::fs::read_to_string(native)?.contains("/second"));
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn config_approve_lists_only_entries_that_exist_in_the_store() -> anyhow::Result<()> {
    let harness = TestHarness::start().await?;
    let store = harness.paths.store_root().as_path();
    let source = store.join("mcp/listed.toml");
    let write = |command| {
        std::fs::write(
            &source,
            format!("harnesses = [\"claude\"]\ncommand = \"{command}\"\n"),
        )
    };
    write("first")?;
    let mut ws = harness.connect().await?;
    assert!(initialize_client(&mut ws, 1).await?.get("result").is_some());
    let first = send_rpc(&mut ws, 2, METHOD_CONFIG_REGENERATE, None).await?;
    let entry = first["result"]["pending_approvals"][0].clone();
    let approve = zaino_protocol::METHOD_CONFIG_APPROVE;
    let ids = json!({"ids": [entry["id"]]});

    std::fs::write(&source, "harnesses = [")?;
    let broken = send_rpc(&mut ws, 3, approve, None).await?;
    let shown = &broken["result"]["pending_approvals"][0];
    assert_eq!(shown["id"], entry["id"]);
    assert_eq!(shown["redacted"], true);
    assert!(
        shown["new"]
            .as_str()
            .expect("error")
            .contains("Cannot read Store file")
    );
    let refused = send_rpc(&mut ws, 4, approve, Some(ids.clone())).await?;
    assert!(
        refused.to_string().contains("cannot be approved"),
        "{refused}"
    );

    write("first")?;
    let restored = send_rpc(&mut ws, 5, approve, None).await?;
    assert_eq!(restored["result"]["pending_approvals"], json!([entry]));

    for (rpc_id, change) in [(6, Some("second")), (8, None)] {
        match change {
            Some(command) => write(command)?,
            None => std::fs::remove_file(&source)?,
        }
        let list = send_rpc(&mut ws, rpc_id, approve, None).await?;
        assert_eq!(list["result"]["pending_approvals"], json!([]));
        let refused = send_rpc(&mut ws, rpc_id + 1, approve, Some(ids.clone())).await?;
        assert!(
            refused.to_string().contains("changed or is gone"),
            "{refused}"
        );
    }
    assert!(!harness.tmp.path().join(".claude.json").exists());
    harness.handle.shutdown().await;
    Ok(())
}

async fn generate_approved_rpc_fixture(ws: &mut WsClient, id: i64) -> anyhow::Result<Value> {
    let first = send_rpc(ws, id, METHOD_CONFIG_REGENERATE, None).await?;
    let ids: Vec<_> = first["result"]["pending_approvals"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| &entry["id"])
        .collect();
    anyhow::ensure!(
        !ids.is_empty(),
        "expected pending command fixtures: {first}"
    );
    let result = send_rpc(
        ws,
        id + 100,
        zaino_protocol::METHOD_CONFIG_APPROVE,
        Some(json!({ "ids": ids })),
    )
    .await?;
    anyhow::ensure!(
        result["result"]["approved"] == ids.len(),
        "could not approve fixtures: {result}"
    );
    send_rpc(ws, id + 101, METHOD_CONFIG_REGENERATE, None).await
}

#[tokio::test]
async fn config_regenerate_reports_entry_errors_while_cli_generate_fails() -> anyhow::Result<()> {
    let harness = TestHarness::start().await?;
    std::fs::write(
        harness.paths.store_root().as_path().join("settings.toml"),
        "[claude]\nspinnerTipsEnabled = true\n\n[claude.env]\nBROKEN = \"${MISSING_ENTRY_VAR}\"\n",
    )?;

    let cli = super::import::daemon_cmd(harness.tmp.path())
        .arg("generate")
        .output()?;
    assert!(
        !cli.status.success(),
        "CLI generate must fail on entry errors"
    );
    let stderr = String::from_utf8(cli.stderr)?;
    assert!(stderr.contains("MISSING_ENTRY_VAR"), "{stderr}");
    assert!(stderr.contains("failed to generate"), "{stderr}");

    let mut ws = harness.connect().await?;
    assert!(initialize_client(&mut ws, 1).await?.get("result").is_some());
    let regenerate = send_rpc(&mut ws, 2, METHOD_CONFIG_REGENERATE, None).await?;
    assert!(regenerate.get("error").is_none(), "{regenerate}");
    let entry_errors = regenerate["result"]["entry_errors"]
        .as_array()
        .expect("entry_errors array");
    assert!(!entry_errors.is_empty(), "{regenerate}");
    assert!(
        entry_errors.iter().any(|error| error
            .as_str()
            .is_some_and(|text| text.contains("MISSING_ENTRY_VAR"))),
        "{regenerate}"
    );

    let settings: Value = serde_json::from_str(&std::fs::read_to_string(
        harness
            .paths
            .native_override_paths()
            .root_dir
            .join("settings.json"),
    )?)?;
    assert_eq!(settings["spinnerTipsEnabled"], true);
    assert!(settings["env"].get("BROKEN").is_none(), "{settings}");

    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn watcher_upgrades_when_store_is_created_after_startup() {
    let tmp = TempDir::new().expect("temp dir");
    let overrides = PathOverrides {
        home_dir: Some(tmp.path().to_path_buf()),
        store_dir: Some(tmp.path().join(".zaino")),
        config_dir: Some(tmp.path().join("config")),
        data_dir: Some(tmp.path().join("data")),
        ..PathOverrides::default()
    };
    let paths = DaemonPaths::resolve(&overrides).expect("resolve paths");
    // Intentionally start server before store_root exists.
    let handle = start_server(ServeConfig {
        paths: paths.clone(),
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        env_role: None,
        shutdown: CancellationToken::new(),
    })
    .await
    .expect("start server");
    let token = std::fs::read_to_string(&handle.token_path).expect("read token");

    let mut req = format!("ws://{}", handle.local_addr)
        .into_client_request()
        .expect("req");
    authorize(&mut req, &token).expect("authorize");
    let (mut ws, _) = connect_async(req).await.expect("connect");
    assert!(
        initialize_client(&mut ws, 1)
            .await
            .expect("init")
            .get("result")
            .is_some()
    );

    // Now create the Store and write a rule file; watcher must upgrade to recursive watch.
    init_store(paths.store_root()).expect("init store");
    let first_notif = recv_notification(&mut ws, NOTIFY_CONFIG_CHANGED)
        .await
        .expect("initial config.changed");
    assert_eq!(first_notif["params"]["reason"], "filesystem");

    std::fs::write(
        paths.store_root().as_path().join("rules/late.md"),
        "# Late\n",
    )
    .expect("write late rule");
    let late_notif = recv_notification(&mut ws, NOTIFY_CONFIG_CHANGED)
        .await
        .expect("late config.changed");
    assert_eq!(late_notif["params"]["reason"], "filesystem");
    assert!(
        late_notif["params"]["paths"]
            .as_array()
            .expect("paths")
            .iter()
            .any(|p| p == "rules/late.md")
    );

    handle.shutdown().await;
}

#[tokio::test]
async fn native_harness_file_changes_emit_config_changed() -> anyhow::Result<()> {
    let harness = TestHarness::start_with_prepare(None, |home| {
        std::fs::create_dir_all(home.join(".claude/rules"))?;
        std::fs::create_dir_all(home.join(".gemini/config/rules"))?;
        Ok(())
    })
    .await?;
    let mut ws = harness.connect().await?;
    let init = initialize_client(&mut ws, 1).await?;
    assert!(init.get("result").is_some(), "{init}");

    let claude_rule = harness
        .paths
        .native_override_paths()
        .root_dir
        .join("rules/native.md");
    std::fs::write(&claude_rule, "# Native\n")?;
    let created = recv_notification_matching(&mut ws, NOTIFY_CONFIG_CHANGED, |params| {
        params["paths"].as_array().is_some_and(|paths| {
            paths.iter().any(|path| {
                path.as_str()
                    .is_some_and(|path| path.ends_with("native.md"))
            })
        })
    })
    .await
    .context("claude native create notification")?;
    assert_eq!(created["params"]["reason"], "filesystem");

    std::fs::write(&claude_rule, "# Native edited\n")?;
    recv_notification_matching(&mut ws, NOTIFY_CONFIG_CHANGED, |params| {
        params["paths"].as_array().is_some_and(|paths| {
            paths.iter().any(|path| {
                path.as_str()
                    .is_some_and(|path| path.ends_with("native.md"))
            })
        })
    })
    .await
    .context("claude native modify notification")?;

    let agy_rule = harness
        .paths
        .home_dir()
        .join(".gemini")
        .join("config")
        .join("rules")
        .join("native-agy.md");
    std::fs::write(&agy_rule, "# Native AGY\n")?;
    recv_notification_matching(&mut ws, NOTIFY_CONFIG_CHANGED, |params| {
        params["paths"].as_array().is_some_and(|paths| {
            paths.iter().any(|path| {
                path.as_str()
                    .is_some_and(|path| path.ends_with("native-agy.md"))
            })
        })
    })
    .await
    .context("agy native create notification")?;

    std::fs::write(
        harness.paths.native_override_paths().mcp_config_path,
        "{}\n",
    )?;
    recv_notification_matching(&mut ws, NOTIFY_CONFIG_CHANGED, |params| {
        params["paths"].as_array().is_some_and(|paths| {
            paths.iter().any(|path| {
                path.as_str()
                    .is_some_and(|path| path.ends_with(".claude.json"))
            })
        })
    })
    .await
    .context("claude.json notification")?;

    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn sync_run_aborts_failed_rebase_and_skips_config_changed_when_unchanged() {
    let harness = TestHarness::start().await.expect("start harness");
    let mut ws = harness.connect().await.expect("connect");
    assert!(
        initialize_client(&mut ws, 1)
            .await
            .expect("init")
            .get("result")
            .is_some()
    );

    let store = harness.paths.store_root().as_path();
    let bare = harness.tmp.path().join("remote.git");
    git_cmd(
        harness.tmp.path(),
        &["init", "--bare", bare.to_str().expect("utf8")],
    )
    .expect("init bare");

    git_cmd(store, &["init", "-b", "main"]).expect("git init");
    git_cmd(store, &["config", "user.name", "Zaino Test"]).expect("git config");
    git_cmd(store, &["config", "user.email", "test@zaino.local"]).expect("git config");
    git_cmd(
        store,
        &["remote", "add", "origin", bare.to_str().expect("utf8")],
    )
    .expect("add remote");

    std::fs::write(store.join("rules/shared.md"), "# Base\n").expect("write base");
    git_cmd(store, &["add", "-A"]).expect("add");
    git_cmd(store, &["commit", "-m", "base"]).expect("commit");
    git_cmd(store, &["push", "-u", "origin", "main"]).expect("push");

    // Second sync.run with no changes and already-generated files must not emit config.changed ("sync").
    let first_sync = send_rpc(&mut ws, 2, METHOD_SYNC_RUN, None)
        .await
        .expect("first sync");
    assert!(
        first_sync.get("result").is_some(),
        "first_sync={first_sync}"
    );
    // Drain notifications from setup.
    while tokio::time::timeout(Duration::from_millis(200), ws.next())
        .await
        .is_ok()
    {}

    let noop_sync = send_rpc(&mut ws, 3, METHOD_SYNC_RUN, None)
        .await
        .expect("noop sync");
    assert_eq!(noop_sync["result"]["committed"], false);
    assert_eq!(noop_sync["result"]["rebased"], false);

    let mut saw_sync_config_changed = false;
    while let Ok(Some(Ok(Message::Text(text)))) =
        tokio::time::timeout(Duration::from_millis(200), ws.next()).await
    {
        let val: Value = serde_json::from_str(&text).expect("json");
        if val.get("method").and_then(Value::as_str) == Some(NOTIFY_CONFIG_CHANGED)
            && val["params"]["reason"] == "sync"
        {
            saw_sync_config_changed = true;
        }
    }
    assert!(!saw_sync_config_changed);

    // Create a conflicting upstream commit in a peer clone, and a local conflicting commit.
    let peer = harness.tmp.path().join("peer");
    git_cmd(
        harness.tmp.path(),
        &[
            "clone",
            "-b",
            "main",
            bare.to_str().expect("utf8"),
            peer.to_str().expect("utf8"),
        ],
    )
    .expect("clone peer");
    git_cmd(&peer, &["config", "user.name", "Peer"]).expect("peer config");
    git_cmd(&peer, &["config", "user.email", "peer@zaino.local"]).expect("peer config");
    std::fs::write(peer.join("rules/shared.md"), "# Peer Change\n").expect("write peer");
    git_cmd(&peer, &["add", "-A"]).expect("peer add");
    git_cmd(&peer, &["commit", "-m", "peer change"]).expect("peer commit");
    git_cmd(&peer, &["push", "origin", "main"]).expect("peer push");

    std::fs::write(store.join("rules/shared.md"), "# Local Change\n").expect("write local");
    let conflict_sync = send_rpc(&mut ws, 4, METHOD_SYNC_RUN, None)
        .await
        .expect("conflict sync");
    assert!(conflict_sync.get("error").is_some());
    assert!(!store.join(".git/rebase-merge").exists());
    assert!(!store.join(".git/rebase-apply").exists());

    harness.handle.shutdown().await;
}

#[tokio::test]
async fn sync_run_with_remote_commits_pushes_and_pulls_peer_changes() -> anyhow::Result<()> {
    let harness = TestHarness::start().await?;
    let mut ws = harness.connect().await?;
    assert!(initialize_client(&mut ws, 1).await?.get("result").is_some());

    let store = harness.paths.store_root().as_path().to_path_buf();
    let bare = harness.tmp.path().join("remote.git");
    git_cmd(
        harness.tmp.path(),
        &["init", "--bare", "-b", "main", bare.to_str().expect("utf8")],
    )?;
    git_cmd(&store, &["init", "-b", "main"])?;
    git_cmd(&store, &["config", "user.name", "Zaino Test"])?;
    git_cmd(&store, &["config", "user.email", "test@zaino.local"])?;
    let settings = LocalSettings {
        machine: MachineName::new("ws-test")?,
        remote: Some(bare.display().to_string()),
        role: None,
    };
    std::fs::write(
        harness.paths.local_settings_path(),
        settings.to_toml_string()?,
    )?;

    std::fs::write(store.join("rules/from-rpc.md"), "# From RPC\n")?;
    let first = send_rpc(&mut ws, 2, METHOD_SYNC_RUN, None)
        .await
        .context("first sync.run")?;
    assert!(first.get("error").is_none(), "{first}");
    assert_eq!(first["result"]["committed"], true);
    assert_eq!(first["result"]["rebased"], false);
    assert_eq!(first["result"]["pushed"], true);
    assert!(
        first["result"]["generated_files"]
            .as_u64()
            .is_some_and(|files| files >= 1),
        "{first}"
    );
    let remote_log = Command::new("git")
        .current_dir(&bare)
        .args(["log", "-1", "--pretty=%B", "main"])
        .output()?;
    anyhow::ensure!(
        remote_log.status.success(),
        "git log failed: {}",
        String::from_utf8_lossy(&remote_log.stderr)
    );
    let remote_log = String::from_utf8(remote_log.stdout)?;
    assert!(remote_log.contains("rules/from-rpc.md"), "{remote_log}");

    let peer = harness.tmp.path().join("peer");
    git_cmd(
        harness.tmp.path(),
        &[
            "clone",
            "-b",
            "main",
            bare.to_str().expect("utf8"),
            peer.to_str().expect("utf8"),
        ],
    )?;
    git_cmd(&peer, &["config", "user.name", "Peer"])?;
    git_cmd(&peer, &["config", "user.email", "peer@zaino.local"])?;
    std::fs::write(peer.join("rules/from-peer.md"), "# From Peer\n")?;
    std::fs::write(
        peer.join("settings.toml"),
        "[claude.enabledPlugins]\n\"demo@fixture\" = true\n",
    )?;
    std::fs::create_dir_all(peer.join("mcp"))?;
    std::fs::write(
        peer.join("mcp/peer.toml"),
        "harnesses = [\"claude\"]\ncommand = \"peer-fixture\"\n",
    )?;
    git_cmd(&peer, &["add", "-A"])?;
    git_cmd(&peer, &["commit", "-m", "peer change"])?;
    git_cmd(&peer, &["push", "origin", "main"])?;

    let second = send_rpc(&mut ws, 3, METHOD_SYNC_RUN, None)
        .await
        .context("second sync.run")?;
    assert!(second.get("error").is_none(), "{second}");
    assert_eq!(second["result"]["rebased"], true);
    let pending = second["result"]["pending_approvals"]
        .as_array()
        .expect("pending approvals");
    assert_eq!(pending.len(), 2);
    assert!(
        pending
            .iter()
            .any(|entry| entry["store_path"] == "mcp/peer.toml")
    );
    assert!(pending.iter().any(|entry| {
        entry["store_path"] == "settings.toml"
            && entry["new"]
                .as_str()
                .is_some_and(|text| text.contains("enabledPlugins"))
    }));
    let native_settings = harness
        .paths
        .native_override_paths()
        .root_dir
        .join("settings.json");
    assert!(!native_settings.exists());
    let regenerate = send_rpc(&mut ws, 4, METHOD_CONFIG_REGENERATE, None).await?;
    assert_eq!(
        regenerate["result"]["pending_approvals"],
        second["result"]["pending_approvals"]
    );
    assert!(!native_settings.exists());
    assert!(
        !harness
            .paths
            .native_override_paths()
            .mcp_config_path
            .exists()
    );
    assert_eq!(
        std::fs::read_to_string(store.join("rules/from-peer.md"))?,
        "# From Peer\n"
    );
    assert_eq!(
        std::fs::read_to_string(
            harness
                .paths
                .native_override_paths()
                .root_dir
                .join("rules/from-peer.md")
        )?,
        "# From Peer\n"
    );

    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn config_adopt_into_source_round_trips_a_role_selected_root_rule() {
    let harness = TestHarness::start_with_env_role(Some("planner".to_owned()))
        .await
        .expect("start harness");
    let mut ws = harness.connect().await.expect("connect");
    initialize_client(&mut ws, 1).await.expect("initialize");
    let store = harness.paths.store_root().as_path();
    let source = store.join("rules/01-core.md");
    let initial = "---\nroot: true\nharnesses: [claude]\n---\n# Core\n<!-- role: planner -->\nPlan first.\n<!-- /role -->\n<!-- role: implementer -->\nImplement first.\n<!-- /role -->\n";
    std::fs::write(&source, initial).expect("write Store source");
    std::fs::write(store.join("roles/planner.toml"), "name = \"Planner\"\n").expect("write Role");
    let generated = send_rpc(&mut ws, 2, METHOD_CONFIG_REGENERATE, None)
        .await
        .expect("generate");
    assert!(generated.get("result").is_some(), "{generated}");
    let native = harness.tmp.path().join(".claude/CLAUDE.md");
    let edited = std::fs::read_to_string(&native)
        .expect("read native file")
        .replace("Plan first.", "Plan carefully.");
    assert!(edited.contains("Plan carefully."));
    std::fs::write(&native, &edited).expect("write native edit");
    let list = send_rpc(
        &mut ws,
        3,
        METHOD_CONFIG_LIST,
        Some(json!({"category":"rules"})),
    )
    .await
    .expect("list");
    let entry = &list["result"]["entries"][0];
    assert_eq!(entry["one_to_one"], false);
    assert_eq!(entry["adopt_into_source"], true);

    let refused = send_rpc(
        &mut ws,
        4,
        METHOD_CONFIG_ADOPT_INTO_SOURCE,
        Some(json!({
            "source_path": native, "store_path": "rules/claude.md",
        })),
    )
    .await
    .expect("refused");
    assert!(
        refused["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("does not match")),
        "{refused}"
    );
    assert_eq!(
        std::fs::read_to_string(&source).expect("source after refusal"),
        initial
    );

    let adopted = send_rpc(
        &mut ws,
        5,
        METHOD_CONFIG_ADOPT_INTO_SOURCE,
        Some(json!({
            "source_path": native, "store_path": "rules/01-core.md",
        })),
    )
    .await
    .expect("adopt");
    assert_eq!(
        adopted["result"]["store_path"], "rules/01-core.md",
        "{adopted}"
    );
    assert_eq!(
        std::fs::read_to_string(&source).expect("adopted Store rule"),
        initial.replace("Plan first.", "Plan carefully.")
    );
    assert_eq!(
        std::fs::read_to_string(&native).expect("native rule"),
        edited
    );
    assert!(!store.join("rules/claude.md").exists());
    harness.handle.shutdown().await;
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "Linear drift and lossless-adopt scenario over one fixture store"
)]
async fn config_drift_and_adopt_are_lossless_and_guarded() {
    let harness = TestHarness::start().await.expect("start harness");
    let mut ws = harness.connect().await.expect("connect ws");
    let init = initialize_client(&mut ws, 1).await.expect("init");
    assert!(init.get("result").is_some(), "init failed: {init}");

    let store = harness.paths.store_root().as_path().to_path_buf();
    std::fs::create_dir_all(store.join("rules")).expect("create rules dir");
    std::fs::create_dir_all(store.join("mcp")).expect("create mcp dir");
    std::fs::write(
        store.join("rules/01-root.md"),
        "---\nroot: true\n---\n# Root\nRoot body.\n",
    )
    .expect("write root rule");
    std::fs::write(
        store.join("rules/02-topic.md"),
        "---\nname: topic\ndescription: Topic rule\n---\n# Topic\nBody.\n",
    )
    .expect("write topic rule");
    std::fs::write(
        store.join("rules/03-machine.md"),
        "---\nname: machine-rule\nmachines: [ws-test]\n---\n# Machine\nOnly here.\n",
    )
    .expect("write machine rule");
    std::fs::write(
        store.join("rules/04-conditional.md"),
        "---\nname: conditional\n---\n# Conditional\n<!-- harness: claude -->\nClaude only.\n<!-- /harness -->\n",
    )
    .expect("write conditional rule");
    std::fs::write(
        store.join("rules/05-clean.md"),
        "---\nname: clean\n---\n# Clean\nStable.\n",
    )
    .expect("write clean rule");
    std::fs::write(store.join("mcp/demo.toml"), "command = \"npx\"\n").expect("write mcp");
    std::fs::write(
        store.join("settings.toml"),
        "default_policy = \"standard-dev\"\n",
    )
    .expect("write settings");

    generate_approved_rpc_fixture(&mut ws, 2)
        .await
        .expect("generate baseline");

    // Root rule concatenation is never 1:1, even with a single source.
    let native_root = harness.tmp.path().join(".claude/CLAUDE.md");
    std::fs::write(&native_root, "# Hand-edited root\n").expect("drift root rule");
    let root_list = send_rpc(
        &mut ws,
        3,
        METHOD_CONFIG_LIST,
        Some(json!({"category": "rules"})),
    )
    .await
    .expect("list root");
    let root_entry = root_list["result"]["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .find(|entry| entry["path"] == "rules/01-root.md")
        .expect("root entry");
    assert_eq!(root_entry["drifted"], true);
    assert_eq!(root_entry["one_to_one"], false);
    let root_adopt = send_rpc(
        &mut ws,
        4,
        METHOD_CONFIG_ADOPT,
        Some(json!({
            "source_path": native_root.display().to_string(),
            "store_path": "rules/01-root.md"
        })),
    )
    .await
    .expect("adopt root");
    assert_eq!(root_adopt["error"]["code"], INVALID_PARAMS);

    // A plain topic rule round-trips losslessly and becomes clean after Adopt.
    let native_topic = harness.tmp.path().join(".claude/rules/02-topic.md");
    let topic_text = std::fs::read_to_string(&native_topic).expect("read topic rule");
    std::fs::write(&native_topic, topic_text.replace("Body.", "Edited body."))
        .expect("drift topic rule");
    let topic_list = send_rpc(
        &mut ws,
        5,
        METHOD_CONFIG_LIST,
        Some(json!({"category": "rules"})),
    )
    .await
    .expect("list topic");
    let topic_entry = topic_list["result"]["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .find(|entry| entry["path"] == "rules/02-topic.md")
        .expect("topic entry");
    assert_eq!(topic_entry["drifted"], true);
    assert_eq!(topic_entry["one_to_one"], true);
    let topic_adopt = send_rpc(
        &mut ws,
        6,
        METHOD_CONFIG_ADOPT,
        Some(json!({
            "source_path": native_topic.display().to_string(),
            "store_path": "rules/02-topic.md"
        })),
    )
    .await
    .expect("adopt topic");
    assert_eq!(topic_adopt["result"]["store_path"], "rules/02-topic.md");
    let after_adopt = send_rpc(
        &mut ws,
        7,
        METHOD_CONFIG_LIST,
        Some(json!({"category": "rules"})),
    )
    .await
    .expect("list after adopt");
    let after_entry = after_adopt["result"]["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .find(|entry| entry["path"] == "rules/02-topic.md")
        .expect("topic entry");
    assert_eq!(after_entry["drifted"], false);
    assert!(
        std::fs::read_to_string(store.join("rules/02-topic.md"))
            .expect("read adopted topic")
            .contains("Edited body.")
    );

    // In-sync targets are rejected: Adopt is only a Drift action.
    let native_clean = harness.tmp.path().join(".claude/rules/05-clean.md");
    let clean_adopt = send_rpc(
        &mut ws,
        8,
        METHOD_CONFIG_ADOPT,
        Some(json!({
            "source_path": native_clean.display().to_string(),
            "store_path": "rules/05-clean.md"
        })),
    )
    .await
    .expect("adopt clean");
    assert_eq!(clean_adopt["error"]["code"], INVALID_PARAMS);

    // Machine-scoped rules keep their frontmatter when adopted.
    let native_machine = harness.tmp.path().join(".claude/rules/03-machine.md");
    let machine_text = std::fs::read_to_string(&native_machine).expect("read machine rule");
    std::fs::write(
        &native_machine,
        machine_text.replace("Only here.", "Only here edited."),
    )
    .expect("drift machine rule");
    let machine_list = send_rpc(
        &mut ws,
        9,
        METHOD_CONFIG_LIST,
        Some(json!({"category": "rules"})),
    )
    .await
    .expect("list machine");
    let machine_entry = machine_list["result"]["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .find(|entry| entry["path"] == "rules/03-machine.md")
        .expect("machine entry");
    assert_eq!(machine_entry["drifted"], true);
    assert_eq!(machine_entry["one_to_one"], true);
    let machine_adopt = send_rpc(
        &mut ws,
        10,
        METHOD_CONFIG_ADOPT,
        Some(json!({
            "source_path": native_machine.display().to_string(),
            "store_path": "rules/03-machine.md"
        })),
    )
    .await
    .expect("adopt machine");
    assert!(
        machine_adopt["error"].is_null(),
        "machine adopt should preserve frontmatter: {machine_adopt}"
    );
    let machine_store =
        std::fs::read_to_string(store.join("rules/03-machine.md")).expect("read machine store");
    assert!(
        machine_store.contains("machines:") && machine_store.contains("ws-test"),
        "Store must keep machines frontmatter:\n{machine_store}"
    );
    assert!(machine_store.contains("Only here edited."));

    // Conditional rules are 1:1 adoptable, but an edit that spans a conditional boundary fails.
    let native_conditional = harness.tmp.path().join(".claude/rules/04-conditional.md");
    let conditional_text =
        std::fs::read_to_string(&native_conditional).expect("read conditional rule");
    let conditional_header_end = conditional_text
        .find("\n---\n")
        .map(|idx| idx + "\n---\n".len())
        .expect("conditional frontmatter");
    std::fs::write(
        &native_conditional,
        format!(
            "{}# Completely rewritten\n",
            &conditional_text[..conditional_header_end]
        ),
    )
    .expect("drift conditional rule");
    let conditional_list = send_rpc(
        &mut ws,
        11,
        METHOD_CONFIG_LIST,
        Some(json!({"category": "rules"})),
    )
    .await
    .expect("list conditional");
    let conditional_entry = conditional_list["result"]["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .find(|entry| entry["path"] == "rules/04-conditional.md")
        .expect("conditional entry");
    assert_eq!(conditional_entry["drifted"], true);
    assert_eq!(conditional_entry["one_to_one"], true);
    let conditional_adopt = send_rpc(
        &mut ws,
        12,
        METHOD_CONFIG_ADOPT,
        Some(json!({
            "source_path": native_conditional.display().to_string(),
            "store_path": "rules/04-conditional.md"
        })),
    )
    .await
    .expect("adopt conditional");
    assert!(
        !conditional_adopt["error"].is_null(),
        "unmappable conditional adopt must fail: {conditional_adopt}"
    );

    // `paths` frontmatter is preserved when adopting a drifted 1:1 rule.
    std::fs::write(
        store.join("rules/06-paths.md"),
        "---\nname: paths-rule\npaths: ['**/*.rs']\n---\n# Paths\nScoped.\n",
    )
    .expect("write paths rule");
    send_rpc(&mut ws, 18, METHOD_CONFIG_REGENERATE, None)
        .await
        .expect("regenerate paths");
    let native_paths = harness.tmp.path().join(".claude/rules/06-paths.md");
    let paths_text = std::fs::read_to_string(&native_paths).expect("read paths rule");
    std::fs::write(&native_paths, paths_text.replace("Scoped.", "Scoped edit."))
        .expect("drift paths rule");
    let paths_list = send_rpc(
        &mut ws,
        19,
        METHOD_CONFIG_LIST,
        Some(json!({"category": "rules"})),
    )
    .await
    .expect("list paths");
    let paths_entry = paths_list["result"]["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .find(|entry| entry["path"] == "rules/06-paths.md")
        .expect("paths entry");
    assert_eq!(paths_entry["drifted"], true);
    assert_eq!(paths_entry["one_to_one"], true);
    let paths_adopt = send_rpc(
        &mut ws,
        20,
        METHOD_CONFIG_ADOPT,
        Some(json!({
            "source_path": native_paths.display().to_string(),
            "store_path": "rules/06-paths.md"
        })),
    )
    .await
    .expect("adopt paths");
    assert!(
        paths_adopt["error"].is_null(),
        "paths adopt should preserve frontmatter: {paths_adopt}"
    );
    let paths_store =
        std::fs::read_to_string(store.join("rules/06-paths.md")).expect("read paths store");
    assert!(paths_store.contains("paths:"));
    assert!(paths_store.contains("Scoped edit."));

    // Partial JSON MCP and settings targets are rejected without touching the Store.
    let native_mcp = harness.tmp.path().join(".claude.json");
    let mut mcp_json: Value =
        serde_json::from_str(&std::fs::read_to_string(&native_mcp).expect("read claude json"))
            .expect("parse claude json");
    mcp_json["mcpServers"]["demo"]["command"] = json!("other");
    std::fs::write(&native_mcp, mcp_json.to_string()).expect("drift mcp");
    let mcp_list = send_rpc(
        &mut ws,
        13,
        METHOD_CONFIG_LIST,
        Some(json!({"category": "mcp"})),
    )
    .await
    .expect("list mcp");
    let mcp_entry = mcp_list["result"]["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .find(|entry| entry["path"] == "mcp/demo.toml")
        .expect("mcp entry");
    assert_eq!(mcp_entry["drifted"], true);
    assert_eq!(mcp_entry["one_to_one"], false);
    let mcp_adopt = send_rpc(
        &mut ws,
        14,
        METHOD_CONFIG_ADOPT,
        Some(json!({
            "source_path": native_mcp.display().to_string(),
            "store_path": "mcp/demo.toml"
        })),
    )
    .await
    .expect("adopt mcp");
    assert_eq!(mcp_adopt["error"]["code"], INVALID_PARAMS);
    assert_eq!(
        std::fs::read_to_string(store.join("mcp/demo.toml")).expect("read mcp"),
        "command = \"npx\"\n"
    );

    let native_settings = harness.tmp.path().join(".claude/settings.json");
    std::fs::write(&native_settings, "{\"permissions\":{\"allow\":[]}}\n").expect("drift settings");
    let settings_list = send_rpc(
        &mut ws,
        15,
        METHOD_CONFIG_LIST,
        Some(json!({"category": "settings"})),
    )
    .await
    .expect("list settings");
    let settings_entry = settings_list["result"]["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .find(|entry| entry["path"] == "settings.toml")
        .expect("settings entry");
    assert_eq!(settings_entry["drifted"], true);
    assert_eq!(settings_entry["one_to_one"], false);
    let settings_adopt = send_rpc(
        &mut ws,
        16,
        METHOD_CONFIG_ADOPT,
        Some(json!({
            "source_path": native_settings.display().to_string(),
            "store_path": "settings.toml"
        })),
    )
    .await
    .expect("adopt settings");
    assert_eq!(settings_adopt["error"]["code"], INVALID_PARAMS);
    assert_eq!(
        std::fs::read_to_string(store.join("settings.toml")).expect("read settings"),
        "default_policy = \"standard-dev\"\n"
    );

    // Non-UTF-8 supporting skill files are copied byte-for-byte and must not break config.list.
    let skill_dir = store.join("skills/binary-skill");
    std::fs::create_dir_all(skill_dir.join("assets")).expect("create skill dirs");
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: binary-skill\ndescription: Binary assets\n---\n# Binary\n",
    )
    .expect("write binary skill");
    std::fs::write(
        skill_dir.join("assets/logo.png"),
        [0x89, 0x50, 0x4e, 0x47, 0x00, 0xff],
    )
    .expect("write binary asset");
    send_rpc(&mut ws, 21, METHOD_CONFIG_REGENERATE, None)
        .await
        .expect("regenerate binary skill");
    let native_png = harness
        .tmp
        .path()
        .join(".claude/skills/binary-skill/assets/logo.png");
    std::fs::write(&native_png, [0x00, 0xff, 0x10]).expect("drift binary asset");
    let skills_list = send_rpc(
        &mut ws,
        22,
        METHOD_CONFIG_LIST,
        Some(json!({"category": "skills"})),
    )
    .await
    .expect("list skills");
    assert!(
        skills_list.get("result").is_some(),
        "config.list must not fail on binary skill assets: {skills_list}"
    );

    // Imported Claude agents carry `harnesses: [claude]`; that is still a lossless Adopt target.
    std::fs::create_dir_all(store.join("agents")).expect("create agents dir");
    std::fs::write(
        store.join("agents/reviewer.md"),
        "---\nharnesses: [claude]\nmodel: sonnet\n---\n\nReview carefully.\n",
    )
    .expect("write Claude agent");
    send_rpc(&mut ws, 23, METHOD_CONFIG_REGENERATE, None)
        .await
        .expect("regenerate agent");
    let native_agent = harness.tmp.path().join(".claude/agents/reviewer.md");
    let agent_text = std::fs::read_to_string(&native_agent).expect("read agent");
    std::fs::write(
        &native_agent,
        agent_text.replace("Review carefully.", "Review very carefully."),
    )
    .expect("drift agent");
    let agent_list = send_rpc(
        &mut ws,
        24,
        METHOD_CONFIG_LIST,
        Some(json!({"category": "agents"})),
    )
    .await
    .expect("list agents");
    let agent_entry = agent_list["result"]["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .find(|entry| entry["path"] == "agents/reviewer.md")
        .expect("agent entry");
    assert_eq!(agent_entry["drifted"], true);
    assert_eq!(agent_entry["one_to_one"], true);
    let agent_adopt = send_rpc(
        &mut ws,
        25,
        METHOD_CONFIG_ADOPT,
        Some(json!({
            "source_path": native_agent.display().to_string(),
            "store_path": "agents/reviewer.md"
        })),
    )
    .await
    .expect("adopt agent");
    assert_eq!(agent_adopt["result"]["store_path"], "agents/reviewer.md");

    let relative_overwrite = send_rpc(
        &mut ws,
        17,
        METHOD_CONFIG_REGENERATE,
        Some(json!({"overwrite": ["relative-native.md"]})),
    )
    .await
    .expect("regenerate relative");
    assert_eq!(relative_overwrite["error"]["code"], INVALID_PARAMS);

    harness.handle.shutdown().await;
}

#[tokio::test]
#[expect(
    clippy::disallowed_methods,
    reason = "Integration test replaces a native path with a link fixture"
)]
async fn config_adopt_refuses_a_tracked_native_path_redirected_by_a_link() -> anyhow::Result<()> {
    let harness = TestHarness::start().await?;
    let mut ws = harness.connect().await?;
    let init = initialize_client(&mut ws, 1).await?;
    assert!(init.get("result").is_some(), "{init}");
    let source = harness
        .paths
        .store_root()
        .as_path()
        .join("rules/adopt-demo.md");
    let original = b"# Original fixture\n";
    std::fs::write(&source, original)?;
    let generated = send_rpc(&mut ws, 2, METHOD_CONFIG_REGENERATE, None).await?;
    assert!(generated.get("error").is_none(), "{generated}");

    let manifest = harness.paths.state_manifest_path();
    let before = std::fs::read(&manifest)?;
    let native_dir = harness.paths.native_override_paths().root_dir.join("rules");
    let native = native_dir.join("adopt-demo.md");
    let foreign_dir = harness.tmp.path().join("foreign");
    let foreign = foreign_dir.join("adopt-demo.md");
    let edited = b"# Foreign fixture\n";

    #[cfg(windows)]
    {
        std::fs::rename(&native_dir, &foreign_dir)?;
        super::junctions::create_junction(&foreign_dir, &native_dir)?;
    }
    #[cfg(unix)]
    {
        std::fs::create_dir(&foreign_dir)?;
        std::fs::rename(&native, &foreign)?;
        std::os::unix::fs::symlink(&foreign, &native)?;
    }
    std::fs::write(&foreign, edited)?;
    let adopt = send_rpc(
        &mut ws,
        3,
        METHOD_CONFIG_ADOPT,
        Some(json!({
            "source_path": native,
            "store_path": "rules/adopt-demo.md"
        })),
    )
    .await?;
    assert_eq!(adopt["error"]["code"], DOMAIN_ERROR, "{adopt}");
    assert!(
        adopt["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("resolves through a link")),
        "{adopt}"
    );
    assert_eq!(std::fs::read(&source)?, original);
    assert_eq!(std::fs::read(&foreign)?, edited);
    assert_eq!(std::fs::read(&manifest)?, before);
    assert_eq!(native.canonicalize()?, foreign.canonicalize()?);
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn failed_config_adopt_leaves_the_store_unchanged() {
    let harness = TestHarness::start().await.expect("start harness");
    let mut ws = harness.connect().await.expect("connect ws");
    let init = initialize_client(&mut ws, 1).await.expect("init");
    assert!(init.get("result").is_some(), "init failed: {init}");

    let store = harness.paths.store_root().as_path().to_path_buf();
    let store_file = store.join("skills/demo/credentials.json");
    let store_content = "{\"token\":\"store\"}\n";
    std::fs::create_dir_all(store_file.parent().expect("skill parent")).expect("create skill dir");
    std::fs::write(
        store.join("skills/demo/SKILL.md"),
        "---\nname: demo\n---\n# Demo\n",
    )
    .expect("write skill");
    std::fs::write(&store_file, store_content).expect("write support file");

    let regenerate = send_rpc(&mut ws, 2, METHOD_CONFIG_REGENERATE, None)
        .await
        .expect("regenerate");
    assert!(regenerate.get("error").is_none(), "{regenerate}");

    let native = harness
        .tmp
        .path()
        .join(".claude/skills/demo/credentials.json");
    assert!(native.is_file(), "generated support file missing");
    std::fs::write(&native, "{\"token\":\"drift\"}\n").expect("drift support file");

    let adopt = send_rpc(
        &mut ws,
        3,
        METHOD_CONFIG_ADOPT,
        Some(json!({
            "source_path": native.display().to_string(),
            "store_path": "skills/demo/credentials.json"
        })),
    )
    .await
    .expect("adopt");
    assert_eq!(adopt["error"]["code"], DOMAIN_ERROR);
    assert!(
        adopt["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("did not write the requested Store file")),
        "adopt error: {adopt}"
    );
    assert_eq!(
        std::fs::read_to_string(&store_file).expect("read support file"),
        store_content,
        "failed Adopt must not change the Store"
    );

    harness.handle.shutdown().await;
}

#[tokio::test]
async fn config_adopt_reports_partial_and_whole_secret_skips() {
    use crate::import_security::audit_cases::{AuditDecision, paired_decisions};

    for case in paired_decisions() {
        let logs = tempfile::NamedTempFile::new().expect("create log capture");
        let home = TempDir::new().expect("create audit home");
        let store = home.path().join(".zaino");
        init_store(&zaino_config::StoreRoot::new(store.clone())).expect("initialize Store");
        case.prepare(&store).expect("prepare Store");
        let (mut child, mut ws) = start_adopt_audit_daemon(home.path(), &logs)
            .await
            .expect("start audit Daemon");
        assert!(
            initialize_client(&mut ws, 1)
                .await
                .expect("init")
                .get("result")
                .is_some()
        );
        let regenerate = send_rpc(&mut ws, 2, METHOD_CONFIG_REGENERATE, None)
            .await
            .expect("regenerate");
        assert!(regenerate.get("result").is_some(), "{}", case.name);

        let native = home.path().join(case.source);
        std::fs::write(&native, &case.input).expect("write audit fixture");
        let response = send_rpc(
            &mut ws,
            3,
            METHOD_CONFIG_ADOPT,
            Some(json!({"source_path": native, "store_path": case.target})),
        )
        .await
        .expect("Adopt");
        child.kill().await.expect("stop audit Daemon");
        let logs = std::fs::read_to_string(logs.path()).expect("captured logs");
        if let Some(secret) = &case.secret {
            assert!(
                !response.to_string().contains(secret) && !logs.contains(secret),
                "{}",
                case.name
            );
        }
        let refused = matches!(
            case.decision,
            AuditDecision::ReplaceOrRefuse | AuditDecision::RefuseFile
        );
        if refused {
            assert_eq!(response["error"]["code"], INVALID_PARAMS, "{}", case.name);
            assert!(
                response["error"]["message"]
                    .as_str()
                    .is_some_and(|message| {
                        message.contains("skipped because it contains a secret")
                    }),
                "{}",
                case.name
            );
        } else {
            let warning_count = if case.decision == AuditDecision::OmitBlock {
                "warning_count=1"
            } else {
                "warning_count=0"
            };
            assert!(
                logs.lines().any(|line| {
                    line.contains("processed Adopt") && line.contains(warning_count)
                }),
                "{}",
                case.name
            );
            let bytes_written = if case.seed() == case.expected {
                0
            } else {
                case.expected.len()
            };
            assert_eq!(
                response["result"],
                json!({
                    "store_path": case.target,
                    "bytes_written": bytes_written,
                    "skipped_secret_count": usize::from(case.decision == AuditDecision::OmitBlock),
                }),
                "{}",
                case.name
            );
        }
        let expected = if refused { case.seed() } else { &case.expected };
        assert_eq!(
            std::fs::read(store.join(case.target)).expect("Store bytes"),
            expected.as_bytes(),
            "{}",
            case.name
        );
        assert_eq!(
            std::fs::read(native).expect("native bytes"),
            case.input.as_bytes(),
            "{}",
            case.name
        );
    }
}

async fn start_adopt_audit_daemon(
    home: &Path,
    logs: &tempfile::NamedTempFile,
) -> anyhow::Result<(tokio::process::Child, WsClient)> {
    let (child, addr) = start_cli_daemon(home, logs, &["--bind", "127.0.0.1:0"]).await?;
    let token = std::fs::read_to_string(home.join("data/auth-token"))?;
    let ws = connect_with_token(&format!("ws://{addr}"), token.trim()).await?;
    Ok((child, ws))
}

async fn start_cli_daemon(
    home: &Path,
    logs: &tempfile::NamedTempFile,
    args: &[&str],
) -> anyhow::Result<(tokio::process::Child, SocketAddr)> {
    start_cli_daemon_with_bind(home, logs, args, None, None).await
}

#[tokio::test]
async fn cli_serve_container_refuses_ambiguous_paths_before_publishing_token() -> anyhow::Result<()>
{
    for paths in [
        "relative=/srv",
        "/work=relative",
        "/work=/a,/work=/b",
        "/work=",
    ] {
        let home = TempDir::new()?;
        let logs = tempfile::NamedTempFile::new()?;
        if let Ok((mut child, _)) =
            start_cli_daemon_with_bind(home.path(), &logs, &[], Some("127.0.0.1:0"), Some(paths))
                .await
        {
            child.kill().await?;
            anyhow::bail!("accepted invalid path map");
        }
        assert!(std::fs::read_to_string(logs.path())?.contains("ZAINO_HOST_PATHS"));
        assert!(!home.path().join("data/auth-token").try_exists()?);
    }
    Ok(())
}

#[tokio::test]
async fn cli_serve_container_reports_host_paths() -> anyhow::Result<()> {
    let home = TempDir::new()?;
    let logs = tempfile::NamedTempFile::new()?;
    let (mut child, addr) = start_cli_daemon_with_bind(
        home.path(),
        &logs,
        &["--allow-remote-bind"],
        Some("0.0.0.0:0"),
        Some("/workspaces=/srv/repos,/other=/srv/team files"),
    )
    .await?;
    let token = std::fs::read_to_string(home.path().join("data/auth-token"))?;
    let url = format!("ws://127.0.0.1:{}", addr.port());
    let err = connect_async(&url)
        .await
        .expect_err("missing token accepted");
    assert_http_status(err, StatusCode::UNAUTHORIZED);
    let mut ws = connect_with_token(&url, token.trim()).await?;
    let init = initialize_client(&mut ws, 1).await?;
    assert_eq!(init["result"]["container"], true);
    assert_eq!(
        init["result"]["host_paths"],
        json!({
            "/workspaces": "/srv/repos", "/other": "/srv/team files"
        })
    );
    send_rpc(&mut ws, 2, METHOD_DAEMON_SHUTDOWN, None).await?;
    assert!(
        tokio::time::timeout(Duration::from_secs(5), child.wait())
            .await??
            .success()
    );
    Ok(())
}

async fn start_cli_daemon_with_bind(
    home: &Path,
    logs: &tempfile::NamedTempFile,
    args: &[&str],
    bind_env: Option<&str>,
    container_paths: Option<&str>,
) -> anyhow::Result<(tokio::process::Child, SocketAddr)> {
    start_cli_with_relay(home, logs, args, bind_env, container_paths, None).await
}

#[tokio::test]
async fn relay_start_failure_keeps_local_rpc_available() -> anyhow::Result<()> {
    let addr = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    let url = format!("ws://{addr}");
    for damaged in [
        None,
        Some("relay_identity.json"),
        Some("paired_clients.json"),
    ] {
        let home = TempDir::new()?;
        let data = home.path().join("data");
        std::fs::create_dir(&data)?;
        if let Some(name) = damaged {
            std::fs::write(data.join(name), b"broken")?;
        }
        let logs = tempfile::NamedTempFile::new()?;
        let (mut child, local) = start_cli_with_relay(
            home.path(),
            &logs,
            &[],
            Some("127.0.0.1:0"),
            None,
            Some(&url),
        )
        .await?;
        let token = std::fs::read_to_string(data.join("auth-token"))?;
        let mut ws = connect_with_token(&format!("ws://{local}"), token.trim()).await?;
        assert_eq!(
            initialize_client(&mut ws, 1).await?["result"]["machine"],
            "audit"
        );
        wait_for_relay_error(&logs).await?;
        if let Some(name) = damaged {
            assert_eq!(std::fs::read(data.join(name))?, b"broken");
        }
        child.kill().await?;
    }
    Ok(())
}

async fn wait_for_relay_error(logs: &tempfile::NamedTempFile) -> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let output = std::fs::read_to_string(logs.path())?;
            assert!(!output.contains("synthetic-relay-token"));
            if output.contains("Relay startup failed") {
                return Ok::<_, std::io::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await??;
    Ok(())
}

async fn start_cli_with_relay(
    home: &Path,
    logs: &tempfile::NamedTempFile,
    args: &[&str],
    bind_env: Option<&str>,
    container_paths: Option<&str>,
    relay: Option<&str>,
) -> anyhow::Result<(tokio::process::Child, SocketAddr)> {
    let data = home.join("data");
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_zaino-daemon"));
    if let Some(url) = relay {
        command
            .env("ZAINO_RELAY_URL", url)
            .env("ZAINO_RELAY_TOKEN", "synthetic-relay-token");
    }
    command
        .arg("serve")
        .args(args)
        .env(zaino_daemon::ENV_HOME, home)
        .env(zaino_daemon::ENV_STORE_DIR, home.join(".zaino"))
        .env(zaino_daemon::ENV_CONFIG_DIR, home.join("config"))
        .env(zaino_daemon::ENV_DATA_DIR, &data)
        .env(zaino_daemon::ENV_MACHINE, "audit")
        .env_remove("ZAINO_CONTAINER")
        .env_remove("ZAINO_HOST_PATHS")
        .env_remove(zaino_daemon::ENV_ROLE)
        .env_remove(zaino_daemon::ENV_NATIVE_CONFIG_DIR)
        .env("RUST_LOG", "zaino_daemon=debug")
        .env("NO_COLOR", "1")
        .stderr(logs.reopen()?)
        .kill_on_drop(true);
    if let Some(paths) = container_paths {
        command
            .env("ZAINO_CONTAINER", "1")
            .env("ZAINO_HOST_PATHS", paths);
    }
    match bind_env {
        Some(bind) => {
            command.env("ZAINO_BIND", bind);
        }
        None => {
            command.env_remove("ZAINO_BIND");
        }
    }
    let mut child = command.spawn()?;
    let addr = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let Some(status) = child.try_wait()? {
                anyhow::bail!("audit Daemon exited with {status}");
            }
            let output = std::fs::read_to_string(logs.path())?;
            if let Some(addr) = output
                .lines()
                .find(|line| line.contains("WebSocket server listening"))
                .and_then(|line| line.split_once("addr="))
                .and_then(|(_, addr)| addr.trim().parse::<SocketAddr>().ok())
            {
                return Ok(addr);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await??;
    Ok((child, addr))
}

#[tokio::test]
async fn config_import_file_rejects_unconfirmed_overwrite_paths() {
    let harness = TestHarness::start().await.expect("start harness");
    let mut ws = harness.connect().await.expect("connect ws");
    let init = initialize_client(&mut ws, 1).await.expect("init");
    assert!(init.get("result").is_some(), "init failed: {init}");

    let store = harness.paths.store_root().as_path();
    std::fs::create_dir_all(store.join("mcp")).expect("create mcp dir");
    std::fs::write(
        store.join("mcp/first.toml"),
        "transport = \"stdio\"\ncommand = \"old-first\"\nharnesses = [\"claude\"]\n",
    )
    .expect("write first mcp");
    std::fs::write(
        store.join("mcp/second.toml"),
        "transport = \"stdio\"\ncommand = \"old-second\"\nharnesses = [\"claude\"]\n",
    )
    .expect("write second mcp");

    let source = harness.tmp.path().join(".claude.json");
    std::fs::write(
        &source,
        r#"{"mcpServers":{"first":{"command":"new-first"}}}"#,
    )
    .expect("write first source");
    let first = send_rpc(
        &mut ws,
        2,
        METHOD_CONFIG_IMPORT_FILE,
        Some(json!({
            "source_path": source.display().to_string(),
            "overwrite": false
        })),
    )
    .await
    .expect("first import");
    assert_eq!(first["error"]["code"], INVALID_PARAMS);
    assert_eq!(first["error"]["data"]["kind"], "destination_exists");
    let confirmed = first["error"]["data"]["store_paths"].clone();
    assert_eq!(confirmed, json!(["mcp/first.toml"]));

    std::fs::write(
        &source,
        r#"{"mcpServers":{"second":{"command":"new-second"}}}"#,
    )
    .expect("write second source");
    let second = send_rpc(
        &mut ws,
        3,
        METHOD_CONFIG_IMPORT_FILE,
        Some(json!({
            "source_path": source.display().to_string(),
            "overwrite": true,
            "confirmed_paths": confirmed
        })),
    )
    .await
    .expect("second import");
    assert_eq!(second["error"]["code"], INVALID_PARAMS);
    assert_eq!(second["error"]["data"]["kind"], "unconfirmed_changes");
    assert_eq!(
        second["error"]["data"]["store_paths"],
        json!(["mcp/second.toml"])
    );
    assert_eq!(
        std::fs::read_to_string(store.join("mcp/first.toml")).expect("first mcp"),
        "transport = \"stdio\"\ncommand = \"old-first\"\nharnesses = [\"claude\"]\n"
    );
    assert_eq!(
        std::fs::read_to_string(store.join("mcp/second.toml")).expect("second mcp"),
        "transport = \"stdio\"\ncommand = \"old-second\"\nharnesses = [\"claude\"]\n"
    );

    harness.handle.shutdown().await;
}

#[tokio::test]
async fn config_import_file_distinguishes_oversized_existing_file_from_missing_file() {
    let harness = TestHarness::start().await.expect("start harness");
    let mut ws = harness.connect().await.expect("connect ws");
    let init = initialize_client(&mut ws, 1).await.expect("init");
    assert!(init.get("result").is_some(), "init failed: {init}");

    let source = harness.tmp.path().join(".claude.json");
    std::fs::write(&source, r#"{"mcpServers":{"demo":{"command":"new-demo"}}}"#)
        .expect("write source");

    let missing = send_rpc(
        &mut ws,
        2,
        METHOD_CONFIG_IMPORT_FILE,
        Some(json!({
            "source_path": source.display().to_string(),
            "overwrite": true,
            "confirmed_preview": "stale"
        })),
    )
    .await
    .expect("missing preview");
    assert_eq!(missing["error"]["code"], INVALID_PARAMS, "{missing}");
    assert_eq!(missing["error"]["data"]["kind"], "unconfirmed_changes");
    assert_eq!(
        missing["error"]["data"]["store_paths"],
        json!(["mcp/demo.toml"])
    );
    let missing_preview = missing["error"]["data"]["preview"]
        .as_str()
        .expect("missing preview id")
        .to_owned();

    let target = harness.paths.store_root().as_path().join("mcp/demo.toml");
    std::fs::create_dir_all(target.parent().expect("target parent")).expect("create mcp dir");
    let oversized = vec![b'A'; MAX_FRAME_SIZE_BYTES + 1];
    std::fs::write(&target, &oversized).expect("write oversized target");

    let stale = send_rpc(
        &mut ws,
        3,
        METHOD_CONFIG_IMPORT_FILE,
        Some(json!({
            "source_path": source.display().to_string(),
            "overwrite": true,
            "confirmed_paths": ["mcp/demo.toml"],
            "confirmed_preview": missing_preview
        })),
    )
    .await
    .expect("stale confirmation");
    assert_eq!(stale["error"]["code"], INVALID_PARAMS, "{stale}");
    assert_eq!(
        stale["error"]["data"]["kind"], "unconfirmed_changes",
        "{stale}"
    );
    let oversized_preview = stale["error"]["data"]["preview"]
        .as_str()
        .expect("oversized preview id");
    assert_ne!(oversized_preview, missing_preview.as_str());
    assert_eq!(
        std::fs::read(&target).expect("read oversized target"),
        oversized
    );

    harness.handle.shutdown().await;
}

#[tokio::test]
async fn config_import_file_confirms_two_changed_paths_in_one_step() {
    let harness = TestHarness::start().await.expect("start harness");
    let mut ws = harness.connect().await.expect("connect ws");
    let init = initialize_client(&mut ws, 1).await.expect("init");
    assert!(init.get("result").is_some(), "init failed: {init}");

    let store = harness.paths.store_root().as_path();
    std::fs::create_dir_all(store.join("mcp")).expect("create mcp dir");
    std::fs::write(
        store.join("mcp/first.toml"),
        "transport = \"stdio\"\ncommand = \"old-first\"\nharnesses = [\"claude\"]\n",
    )
    .expect("write first mcp");
    std::fs::write(
        store.join("mcp/second.toml"),
        "transport = \"stdio\"\ncommand = \"old-second\"\nharnesses = [\"claude\"]\n",
    )
    .expect("write second mcp");

    let source = harness.tmp.path().join(".claude.json");
    std::fs::write(
        &source,
        r#"{"mcpServers":{"first":{"command":"new-first"}}}"#,
    )
    .expect("write first source");
    let first = send_rpc(
        &mut ws,
        2,
        METHOD_CONFIG_IMPORT_FILE,
        Some(json!({
            "source_path": source.display().to_string(),
            "overwrite": false
        })),
    )
    .await
    .expect("first import");
    assert_eq!(first["error"]["data"]["kind"], "destination_exists");
    let confirmed = first["error"]["data"]["store_paths"].clone();
    assert_eq!(confirmed, json!(["mcp/first.toml"]));

    std::fs::write(
        &source,
        r#"{"mcpServers":{"first":{"command":"new-first"},"second":{"command":"new-second"}}}"#,
    )
    .expect("write both sources");
    let unconfirmed = send_rpc(
        &mut ws,
        3,
        METHOD_CONFIG_IMPORT_FILE,
        Some(json!({
            "source_path": source.display().to_string(),
            "overwrite": true,
            "confirmed_paths": confirmed
        })),
    )
    .await
    .expect("unconfirmed import");
    assert_eq!(unconfirmed["error"]["code"], INVALID_PARAMS);
    assert_eq!(unconfirmed["error"]["data"]["kind"], "unconfirmed_changes");
    assert_eq!(
        unconfirmed["error"]["data"]["store_paths"],
        json!(["mcp/first.toml", "mcp/second.toml"])
    );

    let confirmed = unconfirmed["error"]["data"]["store_paths"].clone();
    let finished = send_rpc(
        &mut ws,
        4,
        METHOD_CONFIG_IMPORT_FILE,
        Some(json!({
            "source_path": source.display().to_string(),
            "overwrite": true,
            "confirmed_paths": confirmed,
            "confirmed_preview": unconfirmed["error"]["data"]["preview"]
        })),
    )
    .await
    .expect("confirmed import");
    assert!(finished.get("error").is_none(), "{finished}");
    assert!(
        std::fs::read_to_string(store.join("mcp/first.toml"))
            .expect("first mcp")
            .contains("new-first")
    );
    assert!(
        std::fs::read_to_string(store.join("mcp/second.toml"))
            .expect("second mcp")
            .contains("new-second")
    );

    harness.handle.shutdown().await;
}

#[tokio::test]
async fn config_import_file_rejects_a_changed_path_that_was_never_confirmed() {
    let harness = TestHarness::start().await.expect("start harness");
    let mut ws = harness.connect().await.expect("connect ws");
    let init = initialize_client(&mut ws, 1).await.expect("init");
    assert!(init.get("result").is_some(), "init failed: {init}");

    let store = harness.paths.store_root().as_path();
    std::fs::create_dir_all(store.join("mcp")).expect("create mcp dir");
    for name in ["first", "second", "third"] {
        std::fs::write(
            store.join(format!("mcp/{name}.toml")),
            format!("transport = \"stdio\"\ncommand = \"old-{name}\"\nharnesses = [\"claude\"]\n"),
        )
        .expect("write mcp");
    }

    let source = harness.tmp.path().join(".claude.json");
    std::fs::write(
        &source,
        r#"{"mcpServers":{"first":{"command":"new-first"}}}"#,
    )
    .expect("write first source");
    let first = send_rpc(
        &mut ws,
        2,
        METHOD_CONFIG_IMPORT_FILE,
        Some(json!({
            "source_path": source.display().to_string(),
            "overwrite": false
        })),
    )
    .await
    .expect("first import");
    assert_eq!(
        first["error"]["data"]["store_paths"],
        json!(["mcp/first.toml"])
    );

    std::fs::write(
        &source,
        r#"{"mcpServers":{"first":{"command":"new-first"},"second":{"command":"new-second"}}}"#,
    )
    .expect("write both sources");
    let unconfirmed = send_rpc(
        &mut ws,
        3,
        METHOD_CONFIG_IMPORT_FILE,
        Some(json!({
            "source_path": source.display().to_string(),
            "overwrite": true,
            "confirmed_paths": first["error"]["data"]["store_paths"].clone()
        })),
    )
    .await
    .expect("unconfirmed import");
    assert_eq!(
        unconfirmed["error"]["data"]["store_paths"],
        json!(["mcp/first.toml", "mcp/second.toml"])
    );

    std::fs::write(
        &source,
        r#"{"mcpServers":{"first":{"command":"new-first"},"second":{"command":"new-second"},"third":{"command":"new-third"}}}"#,
    )
    .expect("write three sources");
    let rejected = send_rpc(
        &mut ws,
        4,
        METHOD_CONFIG_IMPORT_FILE,
        Some(json!({
            "source_path": source.display().to_string(),
            "overwrite": true,
            "confirmed_paths": unconfirmed["error"]["data"]["store_paths"].clone()
        })),
    )
    .await
    .expect("rejected import");
    assert_eq!(rejected["error"]["code"], INVALID_PARAMS);
    assert_eq!(rejected["error"]["data"]["kind"], "unconfirmed_changes");
    assert_eq!(
        rejected["error"]["data"]["store_paths"],
        json!(["mcp/first.toml", "mcp/second.toml", "mcp/third.toml"])
    );
    for name in ["first", "second", "third"] {
        assert!(
            std::fs::read_to_string(store.join(format!("mcp/{name}.toml")))
                .expect("mcp")
                .contains(&format!("old-{name}")),
            "rejected import changed {name}"
        );
    }

    harness.handle.shutdown().await;
}

#[tokio::test]
async fn config_import_confirmation_refuses_changed_owned_bytes_at_the_same_path() {
    let harness = TestHarness::start().await.expect("start harness");
    let mut ws = harness.connect().await.expect("connect");
    initialize_client(&mut ws, 1).await.expect("initialize");
    let target = harness.paths.store_root().as_path().join("mcp/demo.toml");
    std::fs::write(
        &target,
        b"transport = \"stdio\"\ncommand = \"original\"\nharnesses = [\"claude\"]\n",
    )
    .expect("seed Store");
    let generated = generate_approved_rpc_fixture(&mut ws, 2)
        .await
        .expect("generate baseline");
    assert!(generated["error"].is_null(), "{generated}");
    let source = harness.tmp.path().join(".claude.json");
    let manifest = harness.paths.state_manifest_path();
    let before = std::fs::read(&target).expect("Store baseline");
    let baseline_manifest = std::fs::read(&manifest).expect("manifest baseline");
    let source_permissions = || {
        std::fs::metadata(&source)
            .expect("source metadata")
            .permissions()
    };
    let mode = source_permissions();
    let preview_bytes =
        b"{\"mcpServers\":{\"demo\":{\"command\":\"preview\"}},\"foreign\":\"first\"}";
    std::fs::write(&source, preview_bytes).expect("edit shared source");
    let preview = send_rpc(
        &mut ws,
        3,
        METHOD_CONFIG_IMPORT_FILE,
        Some(json!({
            "source_path": source, "overwrite": false
        })),
    )
    .await
    .expect("preview");
    let data = &preview["error"]["data"];
    assert_eq!(data["store_paths"], json!(["mcp/demo.toml"]), "{preview}");
    assert_eq!(std::fs::read(&target).expect("preview Store"), before);
    assert_eq!(
        std::fs::read(&manifest).expect("preview manifest"),
        baseline_manifest
    );
    assert_eq!(
        std::fs::read(&source).expect("preview source"),
        preview_bytes
    );
    assert_eq!(source_permissions(), mode);

    let latest = b"{\"mcpServers\":{\"demo\":{\"command\":\"latest\"}},\"foreign\":\"second\"}";
    std::fs::write(&source, latest).expect("edit again");
    let confirm = |data: &Value| {
        json!({
            "source_path": source, "overwrite": true,
            "confirmed_paths": data["store_paths"],
            "confirmed_preview": data["preview"]
        })
    };
    let rejected = send_rpc(&mut ws, 4, METHOD_CONFIG_IMPORT_FILE, Some(confirm(data)))
        .await
        .expect("stale confirmation");
    let refreshed = &rejected["error"]["data"];
    assert_eq!(refreshed["kind"], "unconfirmed_changes", "{rejected}");
    assert_eq!(refreshed["store_paths"], json!(["mcp/demo.toml"]));
    assert_eq!(std::fs::read(&target).expect("refused Store"), before);
    assert_eq!(
        std::fs::read(&manifest).expect("refused manifest"),
        baseline_manifest
    );
    assert_eq!(std::fs::read(&source).expect("refused source"), latest);
    assert_eq!(source_permissions(), mode);
    let notification = tokio::time::timeout(
        Duration::from_millis(200),
        recv_notification_matching(&mut ws, NOTIFY_CONFIG_CHANGED, |params| {
            params["reason"] == "import_file"
        }),
    )
    .await;
    assert!(
        notification.is_err(),
        "preview and refusal must not report a write"
    );

    let result = send_rpc(
        &mut ws,
        5,
        METHOD_CONFIG_IMPORT_FILE,
        Some(confirm(refreshed)),
    )
    .await
    .expect("fresh confirmation");
    assert_eq!(result["result"]["store_path"], "mcp/demo.toml", "{result}");
    let stored = std::fs::read_to_string(&target).expect("confirmed Store");
    assert!(stored.contains("command = \"latest\""), "{stored}");
    assert!(!stored.contains("foreign"), "{stored}");
    assert_eq!(std::fs::read(&source).expect("confirmed source"), latest);
    assert_eq!(source_permissions(), mode);
    let manifest_after = std::fs::read(&manifest).expect("confirmed manifest");
    assert_ne!(manifest_after, baseline_manifest);
    let parsed = zaino_config::StateManifest::from_json_str(
        std::str::from_utf8(&manifest_after).expect("manifest UTF-8"),
    )
    .expect("parse manifest");
    let entry = &parsed.entries[&source];
    assert_eq!(entry.sources, ["mcp/demo.toml"]);
    assert_eq!(
        entry.content_hash,
        zaino_config::sha256_hex(br#"{"mcpServers":{"demo":{"command":"latest"}}}"#)
    );
    let sections = entry.owned_sections.as_ref().expect("owned sections");
    assert_eq!(sections.len(), 1);
    assert_eq!(
        sections["mcpServers"],
        zaino_config::sha256_hex(br#"{"demo":{"command":"latest"}}"#)
    );
    let event = recv_notification_matching(&mut ws, NOTIFY_CONFIG_CHANGED, |params| {
        params["reason"] == "import_file"
    })
    .await
    .expect("import notification");
    assert_eq!(event["params"]["paths"], json!(["mcp/demo.toml"]));
    harness.handle.shutdown().await;
}

#[tokio::test]
async fn config_import_confirmation_refuses_a_destination_changed_before_promotion() {
    let harness = TestHarness::start().await.expect("start harness");
    let mut ws = harness.connect().await.expect("connect ws");
    initialize_client(&mut ws, 1).await.expect("initialize");

    let store = harness.paths.store_root().as_path();
    let target = store.join("mcp/demo.toml");
    std::fs::write(
        &target,
        b"transport = \"stdio\"\ncommand = \"original\"\nharnesses = [\"claude\"]\n",
    )
    .expect("seed Store");

    let source = harness.tmp.path().join(".claude.json");
    std::fs::write(&source, r#"{"mcpServers":{"demo":{"command":"preview"}}}"#)
        .expect("write source");
    let preview = send_rpc(
        &mut ws,
        2,
        METHOD_CONFIG_IMPORT_FILE,
        Some(json!({
            "source_path": source,
            "overwrite": false
        })),
    )
    .await
    .expect("preview");
    let data = &preview["error"]["data"];
    assert_eq!(data["store_paths"], json!(["mcp/demo.toml"]), "{preview}");

    // Model a CLI or editor process that saves the destination after the fingerprint check.
    let newer = b"transport = \"stdio\"\ncommand = \"newer\"\nharnesses = [\"claude\"]\n";
    zaino_daemon::intercept_next_import_promotion(target.clone(), newer.to_vec());

    let refused = send_rpc(
        &mut ws,
        3,
        METHOD_CONFIG_IMPORT_FILE,
        Some(json!({
            "source_path": source,
            "overwrite": true,
            "confirmed_paths": data["store_paths"],
            "confirmed_preview": data["preview"]
        })),
    )
    .await
    .expect("confirmed import");
    assert_eq!(refused["error"]["code"], INVALID_PARAMS, "{refused}");
    assert!(
        refused["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("changed after the import preview")),
        "stale promotion must name the changed destination: {refused}"
    );
    assert_eq!(
        std::fs::read(&target).expect("Store after refusal"),
        newer,
        "the newer destination bytes must survive"
    );

    harness.handle.shutdown().await;
}

#[tokio::test]
async fn config_import_file_adopt_failure_notifies_written_paths() {
    let harness = TestHarness::start().await.expect("start harness");
    let mut ws = harness.connect().await.expect("connect ws");
    let init = initialize_client(&mut ws, 1).await.expect("init");
    assert!(init.get("result").is_some(), "init failed: {init}");

    let store = harness.paths.store_root().as_path().to_path_buf();
    std::fs::create_dir_all(store.join("hooks")).expect("create hooks dir");

    let source = harness.tmp.path().join(".claude/settings.json");
    std::fs::create_dir_all(source.parent().expect("settings parent"))
        .expect("create settings dir");
    std::fs::write(
        &source,
        r#"{
  "model": "sonnet",
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "Bash",
        "hooks": [{ "type": "command", "command": "echo ok" }]
      }
    ]
  }
}"#,
    )
    .expect("write settings source");

    // A directory at the manifest path makes the post-write adopt step fail for every user.
    // The preview uses its own data directory, so the Store writes already succeeded.
    let manifest_path = harness.paths.state_manifest_path();
    std::fs::create_dir(&manifest_path).expect("create manifest obstacle");

    let response = send_rpc(
        &mut ws,
        2,
        METHOD_CONFIG_IMPORT_FILE,
        Some(json!({
            "source_path": source.display().to_string(),
            "overwrite": true
        })),
    )
    .await
    .expect("rpc");
    assert!(
        response["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("state manifest")),
        "expected a promotion failure after the preview: {response}"
    );

    let notification = loop {
        let notif = recv_notification(&mut ws, NOTIFY_CONFIG_CHANGED)
            .await
            .expect("notification");
        if notif["params"]["reason"] == "import_file" {
            break notif;
        }
    };
    let paths = notification["params"]["paths"]
        .as_array()
        .expect("paths")
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    assert!(
        paths.iter().any(|path| path.starts_with("hooks/")),
        "written hook path missing from notification: {paths:?}"
    );
    assert!(
        paths.contains(&"settings.toml"),
        "written settings path missing from notification: {paths:?}"
    );

    // Remove the obstruction and retry the identical request. The Store bytes are already
    // identical, so the retry skips the writes; the manifest update must still run.
    std::fs::remove_dir(&manifest_path).expect("remove manifest obstacle");
    let retried = send_rpc(
        &mut ws,
        3,
        METHOD_CONFIG_IMPORT_FILE,
        Some(json!({
            "source_path": source.display().to_string(),
            "overwrite": true
        })),
    )
    .await
    .expect("retry");
    assert!(retried.get("error").is_none(), "retry failed: {retried}");

    let retry_manifest = zaino_config::StateManifest::from_json_str(
        &std::fs::read_to_string(&manifest_path).expect("retry manifest"),
    )
    .expect("parse retry manifest");
    let retry_entry = retry_manifest
        .entries
        .values()
        .next()
        .cloned()
        .expect("retry manifest entry");
    assert_eq!(retry_manifest.entries.len(), 1, "{retry_manifest:?}");

    let drift = zaino_daemon::detect_drift(&harness.paths).expect("drift after retry");
    assert!(
        drift.drifted.is_empty(),
        "retry left drifted ownership: {:?}",
        drift.drifted
    );
    assert!(
        drift.in_sync.iter().any(|status| status.path == source),
        "settings must be in sync after retry: {:?}",
        drift.in_sync
    );

    // A clean import of the same source bytes must produce the same manifest entry.
    let clean = TestHarness::start().await.expect("start clean harness");
    let clean_source = clean.tmp.path().join(".claude/settings.json");
    std::fs::create_dir_all(clean_source.parent().expect("clean settings parent"))
        .expect("create clean settings dir");
    std::fs::copy(&source, &clean_source).expect("copy settings source");
    let mut clean_ws = clean.connect().await.expect("connect clean ws");
    initialize_client(&mut clean_ws, 1)
        .await
        .expect("initialize clean");
    let clean_import = send_rpc(
        &mut clean_ws,
        2,
        METHOD_CONFIG_IMPORT_FILE,
        Some(json!({
            "source_path": clean_source.display().to_string(),
            "overwrite": true
        })),
    )
    .await
    .expect("clean import");
    assert!(
        clean_import.get("error").is_none(),
        "clean import failed: {clean_import}"
    );
    let clean_manifest = zaino_config::StateManifest::from_json_str(
        &std::fs::read_to_string(clean.paths.state_manifest_path()).expect("clean manifest"),
    )
    .expect("parse clean manifest");
    let clean_entry = clean_manifest
        .entries
        .values()
        .next()
        .cloned()
        .expect("clean manifest entry");
    assert_eq!(
        retry_entry, clean_entry,
        "retry manifest entry must match a clean run"
    );
    clean.handle.shutdown().await;

    harness.handle.shutdown().await;
}

#[tokio::test]
async fn config_adopt_keeps_frontmatter_and_conditional_blocks_and_rejects_unmappable() {
    let harness = TestHarness::start().await.expect("start harness");
    let mut ws = harness.connect().await.expect("connect ws");
    let init = initialize_client(&mut ws, 1).await.expect("init");
    assert!(init.get("result").is_some(), "init failed: {init}");
    let store = harness.paths.store_root().as_path().to_path_buf();
    std::fs::create_dir_all(store.join("rules")).expect("create rules dir");

    let claude_only_rule = store.join("rules/git-workflow.md");
    std::fs::write(
        &claude_only_rule,
        "\
---
harnesses: [claude]
---
# Git Workflow

<!-- harness: claude -->
Use gh CLI for GitHub operations.
<!-- /harness -->
",
    )
    .expect("write git-workflow rule");

    let mixed_rule = store.join("rules").join("mixed.md");
    std::fs::write(
        &mixed_rule,
        "\
# Mixed

Shared intro.

<!-- harness: agy -->
Agy-only instruction.
<!-- /harness -->

Shared outro.
",
    )
    .expect("write mixed rule");

    let regen = send_rpc(&mut ws, 2, METHOD_CONFIG_REGENERATE, None)
        .await
        .expect("regenerate");
    assert!(regen["error"].is_null(), "regen failed: {regen}");

    let native_git_workflow = harness.tmp.path().join(".claude/rules/git-workflow.md");
    let agy_git_workflow = harness
        .tmp
        .path()
        .join(".gemini/antigravity/rules/git-workflow.md");
    assert!(native_git_workflow.exists());
    assert!(!agy_git_workflow.exists());

    let mut gw_text = std::fs::read_to_string(&native_git_workflow).expect("read git-workflow");
    gw_text.push_str("Hand-appended via ws.\n");
    std::fs::write(&native_git_workflow, gw_text).expect("append git-workflow");

    let adopt_gw = send_rpc(
        &mut ws,
        2,
        METHOD_CONFIG_ADOPT,
        Some(json!({
            "source_path": native_git_workflow.display().to_string(),
            "store_path": "rules/git-workflow.md"
        })),
    )
    .await
    .expect("adopt git-workflow");
    assert!(adopt_gw["error"].is_null(), "adopt failed: {adopt_gw}");

    let adopted_gw = std::fs::read_to_string(&claude_only_rule).expect("read adopted git-workflow");
    assert!(adopted_gw.contains("harnesses:") && adopted_gw.contains("claude"));
    assert!(adopted_gw.contains("<!-- harness: claude -->"));
    assert!(adopted_gw.contains("<!-- /harness -->"));
    assert!(adopted_gw.contains("Hand-appended via ws."));

    let regen = send_rpc(&mut ws, 3, METHOD_CONFIG_REGENERATE, None)
        .await
        .expect("regenerate");
    assert!(regen["error"].is_null(), "regen failed: {regen}");
    assert!(!agy_git_workflow.exists());

    // Edit mixed rule in Claude and adopt -> agy block stays intact.
    let native_mixed = harness.tmp.path().join(".claude/rules/mixed.md");
    let mixed_text = std::fs::read_to_string(&native_mixed).expect("read mixed");
    std::fs::write(
        &native_mixed,
        mixed_text.replace("Shared intro.", "Shared intro edited."),
    )
    .expect("edit mixed");
    let adopt_mixed = send_rpc(
        &mut ws,
        4,
        METHOD_CONFIG_ADOPT,
        Some(json!({
            "source_path": native_mixed.display().to_string(),
            "store_path": "rules/mixed.md"
        })),
    )
    .await
    .expect("adopt mixed");
    assert!(
        adopt_mixed["error"].is_null(),
        "mixed adopt failed: {adopt_mixed}"
    );
    let adopted_mixed = std::fs::read_to_string(&mixed_rule).expect("read adopted mixed");
    assert!(adopted_mixed.contains("Shared intro edited."));
    assert!(
        adopted_mixed.contains("<!-- harness: agy -->\nAgy-only instruction.\n<!-- /harness -->")
    );

    // Unmappable edit via config.adopt -> fails with file name + generate --overwrite, Store unchanged.
    let before_unmappable = adopted_mixed.clone();
    std::fs::write(&native_mixed, "# Completely rewritten\n").expect("write unmappable edit");
    let adopt_bad = send_rpc(
        &mut ws,
        5,
        METHOD_CONFIG_ADOPT,
        Some(json!({
            "source_path": native_mixed.display().to_string(),
            "store_path": "rules/mixed.md"
        })),
    )
    .await
    .expect("adopt unmappable");
    let err_msg = adopt_bad["error"]["message"]
        .as_str()
        .expect("error message");
    let real_store_path = mixed_rule.display().to_string();
    assert!(
        err_msg.contains(&real_store_path),
        "missing real Store path: {err_msg}"
    );
    assert!(err_msg.contains("mixed.md"), "missing file name: {err_msg}");
    assert!(
        err_msg.contains("generate --overwrite"),
        "missing generate --overwrite hint: {err_msg}"
    );
    assert_eq!(
        std::fs::read_to_string(&mixed_rule).expect("read mixed after failure"),
        before_unmappable
    );

    harness.handle.shutdown().await;
}

#[tokio::test]
async fn config_import_file_routes_agy_variant_to_the_disambiguated_store_entry() {
    let harness = TestHarness::start().await.expect("start harness");
    let mut ws = harness.connect().await.expect("connect ws");
    let init = initialize_client(&mut ws, 1).await.expect("init");
    assert!(init.get("result").is_some());

    let store = harness.paths.store_root().as_path();
    std::fs::create_dir_all(store.join("rules")).expect("create store rules");
    std::fs::write(
        store.join("rules/coding-style.md"),
        "---\nharnesses: [claude]\n---\n\n# Claude style\n",
    )
    .expect("write claude rule");
    std::fs::write(
        store.join("rules/coding-style-agy.md"),
        "---\nharnesses: [agy]\nnative_name: coding-style\n---\n\n# Agy style\n",
    )
    .expect("write agy rule");

    let agy_skill_dir = store.join("skills/paseo-advisor-agy");
    std::fs::create_dir_all(agy_skill_dir.join("references")).expect("create agy skill");
    std::fs::create_dir_all(store.join("skills/paseo-advisor")).expect("create claude skill");
    std::fs::write(
        store.join("skills/paseo-advisor/SKILL.md"),
        "---\nname: paseo-advisor\nharnesses: [claude]\n---\n\n# Claude Advisor\n",
    )
    .expect("write claude skill");
    std::fs::write(
        agy_skill_dir.join("SKILL.md"),
        "---\nname: paseo-advisor\nharnesses: [agy]\nnative_name: paseo-advisor\n---\n\n# Agy Advisor\n",
    )
    .expect("write agy skill");
    std::fs::write(agy_skill_dir.join("references/guide.md"), "Agy guide\n")
        .expect("write agy guide");

    let claude_rule_before = std::fs::read_to_string(store.join("rules/coding-style.md"))
        .expect("read claude rule before");
    let claude_skill_before = std::fs::read_to_string(store.join("skills/paseo-advisor/SKILL.md"))
        .expect("read claude skill before");

    let native_rule = harness
        .tmp
        .path()
        .join(".gemini/config/rules/coding-style.md");
    std::fs::create_dir_all(native_rule.parent().expect("parent")).expect("create agy rules");
    std::fs::write(
        &native_rule,
        "---\ntrigger: always_on\n---\n\n# Updated Agy style\n",
    )
    .expect("write agy rule");

    let native_skill = harness
        .tmp
        .path()
        .join(".gemini/config/skills/paseo-advisor/SKILL.md");
    std::fs::create_dir_all(native_skill.parent().expect("parent")).expect("create agy skill");
    std::fs::write(
        &native_skill,
        "---\nname: paseo-advisor\ndescription: Updated Agy advisor\n---\n\n# Updated Agy Advisor\n",
    )
    .expect("write agy skill");
    let native_guide = harness
        .tmp
        .path()
        .join(".gemini/config/skills/paseo-advisor/references/guide.md");
    std::fs::create_dir_all(native_guide.parent().expect("parent")).expect("create agy refs");
    std::fs::write(&native_guide, "Updated Agy guide\n").expect("write agy guide");

    let imported_rule = confirm_import(&mut ws, 10, &native_rule, "rules/coding-style-agy.md")
        .await
        .expect("confirm rule import");
    assert_eq!(
        imported_rule["result"]["store_path"],
        "rules/coding-style-agy.md"
    );

    let imported_skill = confirm_import(
        &mut ws,
        11,
        &native_skill,
        "skills/paseo-advisor-agy/SKILL.md",
    )
    .await
    .expect("confirm skill import");
    assert_eq!(
        imported_skill["result"]["store_path"],
        "skills/paseo-advisor-agy/SKILL.md"
    );

    let imported_guide = confirm_import(
        &mut ws,
        12,
        &native_guide,
        "skills/paseo-advisor-agy/references/guide.md",
    )
    .await
    .expect("confirm guide import");
    assert_eq!(
        imported_guide["result"]["store_path"],
        "skills/paseo-advisor-agy/references/guide.md"
    );

    let agy_rule = std::fs::read_to_string(store.join("rules/coding-style-agy.md"))
        .expect("read agy rule after");
    assert!(agy_rule.contains("Updated Agy style"));
    assert_eq!(
        std::fs::read_to_string(store.join("rules/coding-style.md")).expect("read claude rule"),
        claude_rule_before,
        "agy import must not touch the Claude rule"
    );
    let agy_skill = std::fs::read_to_string(store.join("skills/paseo-advisor-agy/SKILL.md"))
        .expect("read agy skill after");
    assert!(agy_skill.contains("Updated Agy Advisor"));
    assert_eq!(
        std::fs::read_to_string(store.join("skills/paseo-advisor/SKILL.md"))
            .expect("read claude skill"),
        claude_skill_before,
        "agy import must not touch the Claude skill"
    );
    assert_eq!(
        std::fs::read_to_string(store.join("skills/paseo-advisor-agy/references/guide.md"))
            .expect("read agy guide"),
        "Updated Agy guide\n"
    );

    zaino_harness::load_store(harness.paths.store_root()).expect("store still loads");

    harness.handle.shutdown().await;
}

#[tokio::test]
async fn config_import_file_reimports_a_generated_skill_support_file_without_nesting() {
    let harness = TestHarness::start().await.expect("start harness");
    let mut ws = harness.connect().await.expect("connect ws");
    let init = initialize_client(&mut ws, 1).await.expect("init");
    assert!(init.get("result").is_some());

    let claude_skill = harness.tmp.path().join(".claude/skills/foo/SKILL.md");
    let agy_skill = harness
        .tmp
        .path()
        .join(".gemini/config/skills/foo/SKILL.md");
    let support = harness
        .tmp
        .path()
        .join(".gemini/config/skills/foo/scripts/run.sh");
    std::fs::create_dir_all(claude_skill.parent().expect("parent")).expect("mkdir Claude skill");
    std::fs::create_dir_all(agy_skill.parent().expect("parent")).expect("mkdir agy skill");
    std::fs::create_dir_all(support.parent().expect("parent")).expect("mkdir skill dirs");
    std::fs::write(&claude_skill, "---\nname: foo\n---\n\n# Claude Foo\n")
        .expect("write Claude skill");
    std::fs::write(&agy_skill, "---\nname: foo\n---\n\n# Agy Foo\n").expect("write agy skill");
    std::fs::write(&support, "#!/bin/sh\necho original\n").expect("write support file");

    let mut prompter = zaino_daemon::NonInteractiveSecretPrompter;
    zaino_daemon::run_import(&harness.paths, &mut prompter).expect("seed store");
    let machine = MachineName::new("ws-test").expect("machine");
    zaino_daemon::run_generate_with_options(
        &harness.paths,
        &machine,
        &zaino_daemon::GenerateOptions {
            overwrite: vec![claude_skill.clone(), agy_skill.clone(), support.clone()],
            role: None,
        },
    )
    .expect("generate");

    std::fs::write(&support, "#!/bin/sh\necho updated\n").expect("edit support file");

    let imported = confirm_import(&mut ws, 10, &support, "skills/foo-agy/scripts/run.sh")
        .await
        .expect("confirm support file import");
    assert_eq!(
        imported["result"]["store_path"],
        "skills/foo-agy/scripts/run.sh"
    );

    let store = harness.paths.store_root().as_path();
    assert_eq!(
        std::fs::read_to_string(store.join("skills/foo-agy/scripts/run.sh"))
            .expect("read Store support file"),
        "#!/bin/sh\necho updated\n"
    );
    assert!(
        !store.join("skills/foo-agy/scripts/scripts/run.sh").exists(),
        "re-import must not append the relative path twice"
    );
    assert!(
        !store.join("skills/foo/scripts/run.sh").exists(),
        "re-import must not write the agy support file into the Claude skill"
    );
    zaino_harness::load_store(harness.paths.store_root()).expect("store still loads");

    harness.handle.shutdown().await;
}

#[tokio::test]
async fn config_adopt_accepts_a_skill_support_file_over_the_store_file_limit() {
    fn write_skill(store: &Path, name: &str, files: &[(&str, &[u8])]) {
        let dir = store.join("skills").join(name);
        for (relative, bytes) in files {
            let path = dir.join(relative);
            std::fs::create_dir_all(path.parent().expect("skill file parent"))
                .expect("create skill directory");
            std::fs::write(path, bytes).expect("write skill file");
        }
    }

    let harness = TestHarness::start().await.expect("start harness");
    let mut ws = harness.connect().await.expect("connect ws");
    initialize_client(&mut ws, 1).await.expect("initialize");

    let store = harness.paths.store_root().as_path().to_path_buf();
    let big_support = vec![b'A'; 2 * 1024 * 1024];
    let foo_skill = b"---\nname: foo\n---\n\n# Foo\n";
    let bar_skill = b"---\nname: bar\n---\n\n# Bar\n";
    write_skill(
        &store,
        "foo",
        &[
            ("SKILL.md", foo_skill),
            ("references/big.bin", &big_support),
        ],
    );
    write_skill(
        &store,
        "bar",
        &[("SKILL.md", bar_skill), ("references/small.bin", b"small")],
    );

    let machine = MachineName::new("ws-test").expect("machine");
    zaino_daemon::run_generate_with_options(
        &harness.paths,
        &machine,
        &zaino_daemon::GenerateOptions {
            overwrite: Vec::new(),
            role: None,
        },
    )
    .expect("generate skills");

    let native_foo = harness.tmp.path().join(".claude/skills/foo/SKILL.md");
    let mut edited_foo = std::fs::read_to_string(&native_foo).expect("read native foo");
    edited_foo.push_str("\nAdopted through RPC.\n");
    std::fs::write(&native_foo, edited_foo).expect("edit native foo");

    let adopted = send_rpc(
        &mut ws,
        2,
        METHOD_CONFIG_ADOPT,
        Some(json!({
            "source_path": native_foo.display().to_string(),
            "store_path": "skills/foo/SKILL.md"
        })),
    )
    .await
    .expect("adopt foo");
    assert!(adopted.get("error").is_none(), "adopt failed: {adopted}");
    let store_foo =
        std::fs::read_to_string(store.join("skills/foo/SKILL.md")).expect("read Store foo");
    assert!(
        store_foo.contains("Adopted through RPC."),
        "adopted body missing: {store_foo}"
    );
    assert_eq!(
        std::fs::read(store.join("skills/foo/references/big.bin")).expect("read support"),
        big_support,
        "adopt must not rewrite an unchanged support file"
    );

    // The CLI single-file path does not copy the skill directory; the RPC result must match it.
    let clean = TestHarness::start().await.expect("start clean harness");
    let clean_store = clean.paths.store_root().as_path().to_path_buf();
    write_skill(
        &clean_store,
        "foo",
        &[
            ("SKILL.md", foo_skill),
            ("references/big.bin", &big_support),
        ],
    );
    zaino_daemon::run_generate_with_options(
        &clean.paths,
        &machine,
        &zaino_daemon::GenerateOptions {
            overwrite: Vec::new(),
            role: None,
        },
    )
    .expect("generate clean skill");
    let clean_native = clean.tmp.path().join(".claude/skills/foo/SKILL.md");
    let mut clean_edit = std::fs::read_to_string(&clean_native).expect("read clean native");
    clean_edit.push_str("\nAdopted through RPC.\n");
    std::fs::write(&clean_native, clean_edit).expect("edit clean native");
    let mut prompter = zaino_daemon::NonInteractiveSecretPrompter;
    zaino_daemon::import_path(&clean.paths, &clean_native, &mut prompter).expect("CLI import");
    let clean_foo = std::fs::read_to_string(clean_store.join("skills/foo/SKILL.md"))
        .expect("read clean Store foo");
    assert_eq!(
        store_foo, clean_foo,
        "RPC adopt must produce the same Store bytes as the CLI path"
    );

    // A support file above the package per-file limit is still refused.
    let bar_support = store.join("skills/bar/references/small.bin");
    let oversized = vec![b'B'; 5 * 1024 * 1024 + 1];
    std::fs::write(&bar_support, &oversized).expect("write oversized support");
    let store_bar_before =
        std::fs::read_to_string(store.join("skills/bar/SKILL.md")).expect("read Store bar");
    let native_bar = harness.tmp.path().join(".claude/skills/bar/SKILL.md");
    let mut edited_bar = std::fs::read_to_string(&native_bar).expect("read native bar");
    edited_bar.push_str("\nAdopted through RPC.\n");
    std::fs::write(&native_bar, edited_bar).expect("edit native bar");
    let refused = send_rpc(
        &mut ws,
        3,
        METHOD_CONFIG_ADOPT,
        Some(json!({
            "source_path": native_bar.display().to_string(),
            "store_path": "skills/bar/SKILL.md"
        })),
    )
    .await
    .expect("adopt bar");
    assert!(
        refused.get("error").is_some(),
        "oversized support file must be refused: {refused}"
    );
    assert_eq!(
        std::fs::read_to_string(store.join("skills/bar/SKILL.md")).expect("Store bar after"),
        store_bar_before
    );
    assert_eq!(
        std::fs::read(&bar_support).expect("oversized support after"),
        oversized
    );

    clean.handle.shutdown().await;
    harness.handle.shutdown().await;
}

#[tokio::test]
async fn config_import_file_reports_store_load_errors_and_leaves_the_store_untouched() {
    let harness = TestHarness::start().await.expect("start harness");
    let mut ws = harness.connect().await.expect("connect ws");
    let init = initialize_client(&mut ws, 1).await.expect("init");
    assert!(init.get("result").is_some());

    let store = harness.paths.store_root().as_path();
    std::fs::create_dir_all(store.join("rules")).expect("mkdir rules");
    std::fs::write(
        store.join("rules/broken.md"),
        "---\nnative_name: \"a/b\"\n---\n\n# Broken\n",
    )
    .expect("write invalid rule");

    let store_skill = store.join("skills/demo/SKILL.md");
    std::fs::create_dir_all(store_skill.parent().expect("parent")).expect("mkdir store skill");
    std::fs::write(&store_skill, "---\nname: demo\n---\n\n# Original\n")
        .expect("write store skill");
    let before = std::fs::read_to_string(&store_skill).expect("read store skill before");

    let native_skill = harness.tmp.path().join(".claude/skills/demo/SKILL.md");
    std::fs::create_dir_all(native_skill.parent().expect("parent")).expect("mkdir native skill");
    std::fs::write(&native_skill, "---\nname: demo\n---\n\n# Updated\n")
        .expect("write native skill");

    let response = send_rpc(
        &mut ws,
        10,
        METHOD_CONFIG_IMPORT_FILE,
        Some(json!({
            "source_path": native_skill.display().to_string(),
            "overwrite": true,
            "confirmed_paths": ["skills/demo/SKILL.md"]
        })),
    )
    .await
    .expect("rpc");
    assert_eq!(response["error"]["code"], DOMAIN_ERROR);
    let message = response["error"]["message"]
        .as_str()
        .expect("error message");
    assert!(
        message.contains("Store failed to load"),
        "error must say the Store failed to load: {message}"
    );
    assert!(
        message.contains("rules/broken.md"),
        "error must name the bad Store file: {message}"
    );
    assert_eq!(
        std::fs::read_to_string(&store_skill).expect("read store skill after"),
        before,
        "a Store load error must leave the Claude skill untouched"
    );

    harness.handle.shutdown().await;
}

#[tokio::test]
async fn settings_import_preserves_machine_overrides() -> anyhow::Result<()> {
    let foreign = "[machines.vps]\ndefault_policy = 'remote' # keep\n[machines.vps.claude]\nmodel = 'remote'\n[future]\nflag = true\n";
    for mode in ["bulk", "single", "rpc", "phase1"] {
        let foreign = if mode == "phase1" { "" } else { foreign };
        let harness = TestHarness::start().await?;
        let home = harness.tmp.path();
        let store = harness.paths.store_root().as_path();
        std::fs::create_dir_all(store)?;
        let target = store.join("settings.toml");
        std::fs::write(
            &target,
            format!("default_policy = 'local'\n[agy]\nmodel = 'other'\n{foreign}"),
        )?;
        std::fs::create_dir_all(home.join(".claude"))?;
        let source = home.join(".claude/settings.json");
        std::fs::write(&source, r#"{"model":"new"}"#)?;
        match mode {
            "bulk" | "phase1" => run_parity_cli(home, &["import", "--force", "--non-interactive"])?,
            "single" => run_parity_cli(
                home,
                &[
                    "import",
                    "--non-interactive",
                    source.to_str().context("path")?,
                ],
            )?,
            _ => {
                let mut ws = harness.connect().await?;
                initialize_client(&mut ws, 1).await?;
                let result = confirm_import(&mut ws, 2, &source, "settings.toml").await?;
                assert!(result.get("result").is_some(), "{result}");
            }
        }
        let raw = std::fs::read_to_string(target)?;
        assert!(raw.contains(foreign), "{mode}: {raw}");
        if mode == "phase1" {
            assert_eq!(
                raw,
                "default_policy = \"local\"\n\n[claude]\nmodel = \"new\"\n\n[agy]\nmodel = \"other\"\n"
            );
        }
        let parsed: toml::Table = toml::from_str(&raw)?;
        assert_eq!(parsed["claude"]["model"].as_str(), Some("new"));
        assert_eq!(parsed["agy"]["model"].as_str(), Some("other"));
        assert_eq!(parsed["default_policy"].as_str(), Some("local"));
    }
    Ok(())
}
