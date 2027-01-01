mod appends;
mod bad_behavior;
mod codex;
mod completion;
mod display;
#[cfg(unix)]
mod github;
mod guards;
mod history;
mod lineups;
mod lists;
mod load;
mod opencode;
mod orchestration;
mod progress;
mod rtk;
mod slow_start;
mod subagents;
mod usage;

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
use tokio_util::sync::CancellationToken;
use zaino_config::{LocalSettings, MachineName, init_store};
use zaino_daemon::test_support::WATCHDOG;
use zaino_daemon::{
    DaemonPaths, FakeHarnessAdapter, PathOverrides, ServeConfig, ServeHandle, save_local_settings,
};
use zaino_protocol::{
    DOMAIN_ERROR, DaemonAuth, INCOMPATIBLE_VERSION, INVALID_PARAMS, METHOD_INITIALIZE,
    METHOD_SESSION_ARCHIVE, METHOD_SESSION_CANCEL, METHOD_SESSION_CREATE, METHOD_SESSION_GET,
    METHOD_SESSION_LIST, METHOD_SESSION_PERMISSION, METHOD_SESSION_PROMPT, METHOD_SESSION_SET_MODE,
    METHOD_SESSION_SET_MODEL, METHOD_SESSION_SUBSCRIBE, METHOD_WORKSPACE_ADD,
    METHOD_WORKSPACE_LIST, NOTIFY_SESSION_EVENT, PROTOCOL_VERSION,
};

type WsClient = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct SessionTestHarness {
    tmp: TempDir,
    handle: ServeHandle,
    token: String,
    head_intervals: Option<(Duration, Duration)>,
}

impl SessionTestHarness {
    async fn start() -> anyhow::Result<Self> {
        let tmp = TempDir::new()?;
        Self::start_in(tmp, true).await
    }

    async fn start_with_setup<F>(setup: F) -> anyhow::Result<Self>
    where
        F: FnOnce(&Path) -> anyhow::Result<()>,
    {
        let tmp = TempDir::new()?;
        Self::start_with_options_and_setup(tmp, true, None, None, None, None, Some(setup)).await
    }

    async fn start_with_head_intervals(
        head_interval: Duration,
        folder_interval: Duration,
    ) -> anyhow::Result<Self> {
        let tmp = TempDir::new()?;
        Self::start_with_options(
            tmp,
            true,
            None,
            None,
            None,
            Some((head_interval, folder_interval)),
        )
        .await
    }

    async fn restart(self) -> anyhow::Result<Self> {
        let tmp = self.tmp;
        let head_intervals = self.head_intervals;
        self.handle.shutdown().await;
        Self::start_with_options(tmp, false, None, None, None, head_intervals).await
    }

    async fn start_in(tmp: TempDir, init: bool) -> anyhow::Result<Self> {
        Self::start_with_github(tmp, init, None).await
    }

    async fn start_with_github(
        tmp: TempDir,
        init: bool,
        api: Option<SocketAddr>,
    ) -> anyhow::Result<Self> {
        Self::start_with_options(tmp, init, api, None, None, None).await
    }

    #[cfg(unix)]
    async fn start_with_github_timers(
        tmp: TempDir,
        init: bool,
        api: Option<SocketAddr>,
        merge_ms: Option<u64>,
        timer_ms: Option<u64>,
    ) -> anyhow::Result<Self> {
        Self::start_with_options(tmp, init, api, merge_ms, timer_ms, None).await
    }

    async fn start_with_options(
        tmp: TempDir,
        init: bool,
        api: Option<SocketAddr>,
        merge_ms: Option<u64>,
        timer_ms: Option<u64>,
        head_intervals: Option<(Duration, Duration)>,
    ) -> anyhow::Result<Self> {
        Self::start_with_options_and_setup(
            tmp,
            init,
            api,
            merge_ms,
            timer_ms,
            head_intervals,
            Option::<fn(&Path) -> anyhow::Result<()>>::None,
        )
        .await
    }

    async fn start_with_options_and_setup<F>(
        tmp: TempDir,
        init: bool,
        api: Option<SocketAddr>,
        merge_ms: Option<u64>,
        timer_ms: Option<u64>,
        head_intervals: Option<(Duration, Duration)>,
        setup: Option<F>,
    ) -> anyhow::Result<Self>
    where
        F: FnOnce(&Path) -> anyhow::Result<()>,
    {
        let overrides = PathOverrides {
            home_dir: Some(tmp.path().to_path_buf()),
            store_dir: Some(tmp.path().join(".zaino")),
            config_dir: Some(tmp.path().join("config")),
            data_dir: Some(tmp.path().join("data")),
            ..PathOverrides::default()
        };
        let paths = DaemonPaths::resolve(&overrides)?;
        if init {
            init_store(paths.store_root())?;
            save_local_settings(
                &paths,
                &LocalSettings {
                    machine: MachineName::new("sessions-test")?,
                    remote: None,
                    role: None,
                },
            )?;
        }
        let paths = if let Some(setup) = setup {
            setup(tmp.path())?;
            DaemonPaths::resolve(&overrides)?
        } else {
            paths
        };

        let serve_config = ServeConfig {
            paths,
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            env_role: None,
            shutdown: CancellationToken::new(),
        };
        let handle = if let Some((head, folder)) = head_intervals {
            zaino_daemon::start_server_with_head_intervals(serve_config, head, folder).await?
        } else {
            zaino_daemon::start_server_for_github_test_with_timers(
                serve_config,
                tmp.path().join("bin"),
                api,
                merge_ms,
                timer_ms,
            )
            .await?
        };

        let token = std::fs::read_to_string(&handle.token_path)?;
        Ok(Self {
            tmp,
            handle,
            token,
            head_intervals,
        })
    }

    async fn connect(&self) -> anyhow::Result<WsClient> {
        self.connect_to(self.handle.local_addr).await
    }

    /// Connects to a Daemon that uses the same token file at another address.
    async fn connect_to(&self, addr: SocketAddr) -> anyhow::Result<WsClient> {
        let url = format!("ws://{addr}");
        let mut req = url.into_client_request()?;
        let key = req
            .headers()
            .get(http::header::SEC_WEBSOCKET_KEY)
            .context("WebSocket key")?;
        let credential = DaemonAuth::new(self.token.trim()).upgrade_token(key.as_bytes());
        req.headers_mut().insert(
            http::header::AUTHORIZATION,
            format!("Bearer {credential}").parse()?,
        );
        let (ws, _) = connect_async(req).await?;
        Ok(ws)
    }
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
        let msg = tokio::time::timeout(WATCHDOG, ws.next())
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

async fn initialize_v3(ws: &mut WsClient, id: i64) -> anyhow::Result<Value> {
    send_rpc(
        ws,
        id,
        METHOD_INITIALIZE,
        Some(json!({
            "protocol_version": PROTOCOL_VERSION,
            "nonce": ([42_u8; 32]),
            "client_name": "zaino-sessions-test",
            "client_version": "0.1.0",
            "capabilities": { "live_notifications": true, "session_progress": true }
        })),
    )
    .await
}

fn init_git_repo(dir: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir)?;
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["init", "-b", "main"])
        .output()?;
    anyhow::ensure!(
        out.status.success(),
        "git init failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}

#[tokio::test]
async fn session_list_orders_sessions_by_id_number() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    register_fake_harness(&harness.handle, "slow_reply", None, Vec::new());
    let repo_dir = harness.tmp.path().join("numbered-repo");
    init_git_repo(&repo_dir)?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let added = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({ "path": repo_dir })),
    )
    .await?;
    let workspace_id = added["result"]["workspace"]["id"].clone();
    for n in 0..10 {
        let created = send_rpc(
            &mut ws,
            3 + n,
            METHOD_SESSION_CREATE,
            Some(json!({
                "workspace_id": workspace_id,
                "harness": "fake"
            })),
        )
        .await?;
        assert!(created["error"].is_null(), "create failed: {created}");
    }

    let listed = send_rpc(&mut ws, 20, METHOD_SESSION_LIST, Some(json!({}))).await?;
    let ids: Vec<String> = listed["result"]["sessions"]
        .as_array()
        .context("sessions array")?
        .iter()
        .map(|session| session["id"].as_str().expect("session id").to_owned())
        .collect();
    let expected: Vec<String> = (1..=10).map(|n| format!("sess-{n}")).collect();
    assert_eq!(ids, expected);

    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn protocol_v2_client_fails_initialize_naming_both_versions() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let mut ws = harness.connect().await?;

    let rejected = send_rpc(
        &mut ws,
        1,
        METHOD_INITIALIZE,
        Some(json!({
            "protocol_version": 2,
            "client_name": "old-client",
            "client_version": "0.1.0"
        })),
    )
    .await?;

    assert_eq!(rejected["error"]["code"], INCOMPATIBLE_VERSION);
    let message = rejected["error"]["message"]
        .as_str()
        .expect("error message");
    assert!(
        message.contains('2') && message.contains('3'),
        "expected message to name both versions 2 and 3, got: {message}"
    );

    let ok = initialize_v3(&mut ws, 2).await?;
    assert_eq!(ok["result"]["protocol_version"], 3);
    assert_eq!(ok["result"]["capabilities"]["sessions"], true);

    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn workspace_add_and_list_accept_git_repo_and_refuse_non_git_dir() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let mut ws = harness.connect().await?;
    let init = initialize_v3(&mut ws, 1).await?;
    assert_eq!(init["result"]["protocol_version"], 3);

    // Non-git directory is refused with a clear reason.
    let plain_dir = harness.tmp.path().join("plain-dir");
    std::fs::create_dir_all(&plain_dir)?;
    let refused = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({ "path": plain_dir })),
    )
    .await?;
    assert_eq!(refused["error"]["code"], DOMAIN_ERROR);
    let reason = refused["error"]["message"].as_str().expect("refusal");
    assert!(
        reason.contains("not a git repository"),
        "expected git refusal reason, got: {reason}"
    );

    // Valid git repository is added and listed.
    let repo_dir = harness.tmp.path().join("my-repo");
    init_git_repo(&repo_dir)?;
    let added = send_rpc(
        &mut ws,
        3,
        METHOD_WORKSPACE_ADD,
        Some(json!({ "path": repo_dir })),
    )
    .await?;
    assert!(added["error"].is_null(), "unexpected error: {added}");
    let ws_dto = &added["result"]["workspace"];
    assert_eq!(ws_dto["name"], "my-repo");
    assert_eq!(ws_dto["branch"], "main");
    let ws_id = ws_dto["id"].as_str().expect("workspace id");
    assert_ne!(ws_id, "");

    let listed = send_rpc(&mut ws, 4, METHOD_WORKSPACE_LIST, None).await?;
    let workspaces = listed["result"]["workspaces"]
        .as_array()
        .expect("workspaces array");
    assert_eq!(workspaces.len(), 1);
    assert_eq!(workspaces[0]["id"], ws_id);

    harness.handle.shutdown().await;
    Ok(())
}

#[test]
fn fake_acp_agent_records_argv_cwd_and_env_names_without_values() -> anyhow::Result<()> {
    use std::io::Write as _;
    use std::process::Stdio;

    let tmp = TempDir::new()?;
    let work_dir = tmp.path().join("agent-cwd");
    std::fs::create_dir_all(&work_dir)?;
    let record_path = tmp.path().join("launch-record.json");
    let secret_value = "super-secret-value-never-record"; // secret-scan:allow

    let mut child = Command::new(env!("CARGO_BIN_EXE_fake-acp-agent"))
        .args(["--fake-flag", "alpha"])
        .current_dir(&work_dir)
        .env("ZAINO_FAKE_ACP_RECORD_PATH", &record_path)
        .env("ZAINO_FAKE_TEST_SECRET", secret_value)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;

    {
        let mut stdin = child.stdin.take().expect("fake agent stdin");
        writeln!(
            stdin,
            "{}",
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "protocolVersion": 1 }
            })
        )?;
    }

    let output = child.wait_with_output()?;
    assert!(
        output.status.success(),
        "fake agent exited: {}",
        output.status
    );
    let stdout = String::from_utf8(output.stdout)?;
    let init_resp: Value = serde_json::from_str(stdout.trim())?;
    assert_eq!(init_resp["id"], 1);
    assert_eq!(
        init_resp["result"]["agentCapabilities"]["loadSession"],
        true
    );

    let recorded_raw = std::fs::read_to_string(&record_path)?;
    assert!(
        !recorded_raw.contains(secret_value),
        "launch record must never contain env values: {recorded_raw}"
    );
    let recorded: Value = serde_json::from_str(&recorded_raw)?;
    let argv = recorded["argv"].as_array().expect("argv array");
    assert!(argv.iter().any(|v| v == "--fake-flag"));
    assert!(argv.iter().any(|v| v == "alpha"));
    let expected_cwd = dunce::canonicalize(&work_dir)?;
    let recorded_cwd = recorded["cwd"]
        .as_str()
        .map(dunce::canonicalize)
        .transpose()?;
    assert_eq!(recorded_cwd, Some(expected_cwd));
    let env_names = recorded["env_names"].as_array().expect("env_names array");
    assert!(env_names.iter().any(|v| v == "ZAINO_FAKE_TEST_SECRET"));

    Ok(())
}

fn register_fake_harness(
    handle: &ServeHandle,
    scenario: &str,
    record_path: Option<&Path>,
    extra_args: Vec<String>,
) {
    let mut env = BTreeMap::new();
    env.insert("ZAINO_FAKE_ACP_SCENARIO".to_owned(), scenario.to_owned());
    env.insert(
        "ZAINO_FAKE_TEST_ENV_KEY".to_owned(),
        "fake-env-secret-value".to_owned(), // secret-scan:allow
    );
    if let Some(path) = record_path {
        env.insert(
            "ZAINO_FAKE_ACP_RECORD_PATH".to_owned(),
            path.display().to_string(),
        );
    }
    let adapter = FakeHarnessAdapter::new(env!("CARGO_BIN_EXE_fake-acp-agent"))
        .with_args(extra_args)
        .with_env(env);
    handle.register_test_harness(Arc::new(adapter));
}

#[tokio::test]
async fn attention_tracks_turn_transitions() -> anyhow::Result<()> {
    for (mode, terminal, expected) in [
        (
            "permission_after_turn",
            "needs_you",
            ["completed", "needs_you"],
        ),
        ("permission_then_fail_turn", "error", ["needs_you", "error"]),
    ] {
        let (harness, mut ws, session) = start_switch_session(mode).await?;
        let mut observer = harness.connect().await?;
        initialize_v3(&mut observer, 1).await?;
        let id = &session["id"];
        let prompt = send_rpc(
            &mut ws,
            4,
            METHOD_SESSION_PROMPT,
            Some(json!({"session_id": id, "text": "run"})),
        )
        .await?;
        assert!(prompt["error"].is_null(), "{prompt}");
        let mut notices = Vec::new();
        loop {
            let frame = tokio::time::timeout(WATCHDOG, observer.next())
                .await?
                .ok_or_else(|| anyhow::anyhow!("closed"))??;
            let Message::Text(text) = frame else { continue };
            let msg: Value = serde_json::from_str(&text)?;
            if msg["method"] == "session.attention" {
                assert_eq!(msg["params"]["session_id"], *id);
                notices.push(msg["params"]["kind"].clone());
            }
            if msg["params"]["event"]["state"] == terminal {
                break;
            }
        }
        assert_eq!(notices, expected);
    }
    Ok(())
}

/// Collects notifications on `ws` until a `session.event` with `state == terminal` arrives.
async fn collect_until_state(ws: &mut WsClient, terminal: &str) -> anyhow::Result<Vec<Value>> {
    let mut notices = Vec::new();
    loop {
        let frame = tokio::time::timeout(WATCHDOG, ws.next())
            .await?
            .ok_or_else(|| anyhow::anyhow!("closed"))??;
        let Message::Text(text) = frame else { continue };
        let msg: Value = serde_json::from_str(&text)?;
        if msg["method"] == "session.attention" {
            notices.push(msg["params"]["kind"].clone());
        }
        if msg["params"]["event"]["state"] == terminal {
            break;
        }
    }
    Ok(notices)
}

#[tokio::test]
async fn attention_goes_only_to_last_active_client() -> anyhow::Result<()> {
    let (harness, mut a, session) = start_switch_session("permission_after_turn").await?;
    let ws_id = session["workspace_id"].clone();
    let id = session["id"].clone();
    let mut b = harness.connect().await?;
    initialize_v3(&mut b, 1).await?;

    prompt_fake_session(&mut a, id.as_str().unwrap()).await?;
    let (a_notices, b_notices) = tokio::try_join!(
        collect_until_state(&mut a, "needs_you"),
        collect_until_state(&mut b, "needs_you"),
    )?;
    let expected = ["completed", "needs_you"];
    assert!(
        (a_notices == expected && b_notices.is_empty())
            || (b_notices == expected && a_notices.is_empty())
    );

    report_focus(&mut b, true).await?;
    report_focus(&mut a, true).await?;
    report_focus(&mut b, false).await?;
    prompt_new_session(&mut b, &ws_id).await?;
    let (a_notices, b_notices) = tokio::try_join!(
        collect_until_state(&mut a, "needs_you"),
        collect_until_state(&mut b, "needs_you"),
    )?;
    assert_eq!(b_notices, Vec::<Value>::new());
    assert_eq!(a_notices, expected);

    a.close(None).await?;
    drop(a);
    prompt_new_session(&mut b, &ws_id).await?;
    assert_eq!(collect_until_state(&mut b, "needs_you").await?, expected);
    Ok(())
}

async fn report_focus(ws: &mut WsClient, focused: bool) -> anyhow::Result<()> {
    let reply = send_rpc(
        ws,
        11,
        zaino_protocol::METHOD_CLIENT_FOCUS,
        Some(json!({"focused": focused})),
    )
    .await?;
    assert!(reply["error"].is_null(), "{reply}");
    Ok(())
}

async fn prompt_new_session(ws: &mut WsClient, workspace: &Value) -> anyhow::Result<()> {
    let created = send_rpc(
        ws,
        14,
        METHOD_SESSION_CREATE,
        Some(json!({"workspace_id": workspace, "harness": "fake"})),
    )
    .await?;
    assert!(created["error"].is_null(), "{created}");
    prompt_fake_session(
        ws,
        created["result"]["session"]["id"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing Session ID"))?,
    )
    .await
}

async fn next_session_event(ws: &mut WsClient) -> anyhow::Result<Value> {
    loop {
        let msg = tokio::time::timeout(WATCHDOG, ws.next())
            .await?
            .ok_or_else(|| anyhow::anyhow!("ws stream closed"))??;
        if let Message::Text(text) = msg {
            let val: Value = serde_json::from_str(&text)?;
            if val.get("method").and_then(Value::as_str) == Some(NOTIFY_SESSION_EVENT) {
                return Ok(val["params"].clone());
            }
        }
    }
}

async fn wait_for_event<F>(ws: &mut WsClient, mut pred: F) -> anyhow::Result<(Value, Vec<Value>)>
where
    F: FnMut(&Value) -> bool,
{
    let mut seen = Vec::new();
    loop {
        let ev = next_session_event(ws).await?;
        let matched = pred(&ev);
        seen.push(ev.clone());
        if matched {
            return Ok((ev, seen));
        }
    }
}

async fn agy_fixture(program: &str) -> anyhow::Result<(SessionTestHarness, WsClient, Value)> {
    agy_fixture_with_args(program, &["--record-launch", "launch-record.json"]).await
}

async fn agy_fixture_with_args(
    program: &str,
    args: &[&str],
) -> anyhow::Result<(SessionTestHarness, WsClient, Value)> {
    let args = toml::Value::try_from(args)?;
    let program = toml::Value::String(program.to_owned());
    let harness = SessionTestHarness::start_with_setup(|home| {
        let settings = home.join("config/daemon.toml");
        let existing = std::fs::read_to_string(&settings)?;
        std::fs::write(
            settings,
            format!("{existing}\n[programs.agy]\ncommand = {program}\nargs = {args}\n"),
        )?;
        Ok(())
    })
    .await?;
    let repo = harness.tmp.path().join("repo");
    init_git_repo(&repo)?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let added = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": repo})),
    )
    .await?;
    let params = json!({
        "workspace_id": added["result"]["workspace"]["id"],
        "harness": "agy",
        "title": "Build"
    });
    Ok((harness, ws, params))
}

fn agy_test_login(home: &Path) -> anyhow::Result<std::path::PathBuf> {
    let token = home.join(".gemini/antigravity-cli/antigravity-oauth-token");
    std::fs::create_dir_all(token.parent().context("token parent")?)?;
    std::fs::write(&token, b"synthetic fixture")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(token)
}

#[tokio::test]
async fn subscription_replays_launch_config_after_files_change() -> anyhow::Result<()> {
    let (harness, mut ws, params) = agy_fixture(env!("CARGO_BIN_EXE_fake-acp-agent")).await?;
    let home = harness.tmp.path();
    agy_test_login(home)?;
    let rules = home.join(".zaino/rules");
    std::fs::create_dir_all(&rules)?;
    std::fs::write(
        rules.join("launch.md"),
        "---\nroot: true\n---\nShared instructions.\n",
    )?;
    let project = home.join("repo/AGENTS.md");
    std::fs::write(&project, "Project instructions.")?;
    let created = send_rpc(&mut ws, 3, METHOD_SESSION_CREATE, Some(params)).await?;
    let id = created["result"]["session"]["id"]
        .as_str()
        .context("created Session")?;
    std::fs::remove_file(rules.join("launch.md"))?;
    let canonical_project = dunce::canonicalize(&project)?;
    std::fs::remove_file(&project)?;
    drop(ws);
    let harness = harness.restart().await?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let response = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({"session_id": id, "after_seq": 0})),
    )
    .await?;
    let config = &response["result"]["effective_config"];
    let rows = config["rows"].as_array().context("recorded config")?;
    assert!(
        rows.iter()
            .any(|row| row["source"]["store_path"] == "rules/launch.md"),
        "{rows:?}"
    );
    assert!(
        rows.iter()
            .any(|row| row["path"] == canonical_project.to_string_lossy().as_ref()),
        "{rows:?}"
    );
    assert!(config["total_at_start_tokens"].as_u64().unwrap_or_default() > 0);
    Ok(())
}

#[tokio::test]
#[expect(
    clippy::disallowed_methods,
    reason = "Integration test moves a Session config folder"
)]
async fn agy_session_isolates_role_config_and_removes_it_on_archive() -> anyhow::Result<()> {
    let (harness, mut ws, mut params) = agy_fixture(env!("CARGO_BIN_EXE_fake-acp-agent")).await?;
    let home = harness.tmp.path();
    let store = home.join(".zaino");
    std::fs::create_dir_all(store.join("roles"))?;
    std::fs::create_dir_all(store.join("rules"))?;
    std::fs::write(
        store.join("roles/build.toml"),
        "name = 'Build'\ninstructions = 'Build instructions.'\npolicy = 'readonly-audit'\n",
    )?;
    std::fs::write(
        store.join("settings.toml"),
        "default_policy = 'standard-dev'\n",
    )?;
    std::fs::write(
        store.join("rules/base.md"),
        "---\nroot: true\nroles: [build]\n---\nShared rule.\n",
    )?;
    std::fs::write(
        store.join("rules/other.md"),
        "---\nroles: [review]\n---\nReview rule.\n",
    )?;
    let token = agy_test_login(home)?;
    params["role"] = json!("build");
    let created = send_rpc(&mut ws, 3, METHOD_SESSION_CREATE, Some(params)).await?;
    assert!(created["error"].is_null(), "create failed: {created}");
    let launch: Value =
        serde_json::from_slice(&std::fs::read(home.join("repo/launch-record.json"))?)?;
    let argv = launch["argv"].as_array().context("recorded arguments")?;
    assert_eq!(argv.len(), 6);
    assert_eq!(
        &argv[1..5],
        &[
            json!("--record-launch"),
            json!("launch-record.json"),
            json!("acp"),
            json!("--gemini-dir")
        ]
    );
    let dir = Path::new(argv[5].as_str().context("Session config dir")?);
    let policy_file = dir.join("antigravity-cli/settings.json");
    let policy: Value = serde_json::from_slice(
        &std::fs::read(&policy_file).context("private agy policy settings")?,
    )?;
    assert_eq!(policy["agentMode"], "plan");
    let rule = dir.join("config/AGENTS.md");
    let instructions = std::fs::read_to_string(&rule)?;
    assert!(instructions.contains("Shared rule."));
    assert!(instructions.contains("Build instructions."));
    assert!(!dir.join("config/rules/other.md").exists());
    let link = dir.join("antigravity-cli/antigravity-oauth-token");
    #[cfg(target_os = "linux")]
    assert_eq!(std::fs::read_link(link)?, token);
    #[cfg(not(target_os = "linux"))]
    assert!(!link.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(std::fs::metadata(dir)?.permissions().mode() & 0o777, 0o700);
        assert_eq!(std::fs::metadata(rule)?.permissions().mode() & 0o777, 0o600);
    }

    let id = &created["result"]["session"]["id"];
    // Model an existing Session from before both Harnesses shared a config layout.
    let old_root = home.join("data").join("session-configs");
    std::fs::create_dir(&old_root)?;
    let legacy_dir = old_root.join(id.as_str().context("Session ID")?);
    std::fs::rename(dir, &legacy_dir)?;
    std::fs::remove_file(store.join("roles/build.toml"))?;
    let harness = harness.restart().await?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let prompt = send_rpc(
        &mut ws,
        2,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": id, "text": "resumed"})),
    )
    .await?;
    assert!(prompt["error"].is_null(), "resume failed: {prompt}");
    wait_for_event(&mut ws, |event| {
        event["event"]["kind"] == "agent_message_chunk" && event["event"]["text"] == "echo:resumed"
    })
    .await?;
    let resumed: Value = serde_json::from_slice(&std::fs::read(
        harness.tmp.path().join("repo/launch-record.json"),
    )?)?;
    let resumed = resumed["argv"].as_array().context("resumed arguments")?;
    assert_eq!(&resumed[..5], &argv[..5]);
    assert_eq!(resumed[5], json!(legacy_dir));
    let resumed_policy: Value = serde_json::from_slice(&std::fs::read(
        legacy_dir.join("antigravity-cli/settings.json"),
    )?)?;
    assert_eq!(resumed_policy["agentMode"], "plan");
    let archived = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_ARCHIVE,
        Some(json!({"session_id": id})),
    )
    .await?;
    assert_eq!(archived["result"]["session"]["archived"], true);
    assert!(!legacy_dir.exists());
    assert_eq!(std::fs::read(token)?, b"synthetic fixture");
    harness.handle.shutdown().await;
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn agy_session_refuses_missing_linux_login_without_leaving_config() -> anyhow::Result<()> {
    let (harness, mut ws, params) = agy_fixture(env!("CARGO_BIN_EXE_fake-acp-agent")).await?;
    let reply = send_rpc(&mut ws, 3, METHOD_SESSION_CREATE, Some(params)).await?;
    let error = reply["error"]["message"]
        .as_str()
        .context("expected a launch error")?;
    assert!(error.contains("antigravity-oauth-token"), "{error}");
    assert!(!harness.tmp.path().join("repo/launch-record.json").exists());
    assert!(
        !harness
            .tmp
            .path()
            .join("data/sessions/sess-1/config")
            .exists()
    );
    assert!(
        !harness.tmp.path().join("data/sessions/sess-1").exists(),
        "refused start left a Session directory"
    );
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn agy_session_spawn_failure_removes_config_and_preserves_login() -> anyhow::Result<()> {
    let (harness, mut ws, params) = agy_fixture("./nonexistent-acp-program").await?;
    let token = agy_test_login(harness.tmp.path())?;
    let reply = send_rpc(&mut ws, 3, METHOD_SESSION_CREATE, Some(params)).await?;
    let error = reply["error"]["message"]
        .as_str()
        .context("expected a spawn error")?;
    assert!(error.contains("nonexistent-acp-program"), "{error}");
    assert!(
        !harness
            .tmp
            .path()
            .join("data/sessions/sess-1/config")
            .exists()
    );
    assert!(
        !harness.tmp.path().join("data/sessions/sess-1").exists(),
        "failed spawn left a Session directory"
    );
    assert_eq!(std::fs::read(token)?, b"synthetic fixture");
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn agy_session_refuses_unapproved_commands_before_launch() -> anyhow::Result<()> {
    let (harness, mut ws, params) = agy_fixture(env!("CARGO_BIN_EXE_fake-acp-agent")).await?;
    let home = harness.tmp.path();
    let _token = agy_test_login(home)?;
    let mcp_path = home.join(".zaino/mcp/example.toml");
    std::fs::create_dir_all(mcp_path.parent().context("MCP parent")?)?;
    let original = "command = 'fixture-command'\nharnesses = ['agy']\n";
    std::fs::write(&mcp_path, original)?;

    let reply = send_rpc(&mut ws, 3, METHOD_SESSION_CREATE, Some(params.clone())).await?;
    let error = reply["error"]["message"]
        .as_str()
        .context("expected an approval error")?;
    assert!(error.contains("Machine approval"), "{error}");
    assert!(error.contains("mcp/example.toml"), "{error}");
    assert!(!home.join("repo/launch-record.json").exists());
    assert_eq!(std::fs::read_to_string(&mcp_path)?, original);
    assert!(!home.join("data/sessions/sess-1/config").exists());
    assert!(
        !home.join("data/sessions/sess-1").exists(),
        "refused start left a Session directory"
    );

    std::fs::remove_file(&mcp_path)?;
    let next = send_rpc(&mut ws, 4, METHOD_SESSION_CREATE, Some(params)).await?;
    assert!(next["error"].is_null(), "next start failed: {next}");
    let next_id = next["result"]["session"]["id"]
        .as_str()
        .context("next Session ID")?;
    assert_ne!(next_id, "sess-1");
    assert!(
        home.join("data/sessions")
            .join(next_id)
            .join("meta.json")
            .is_file()
    );
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn claude_session_reports_missing_login_before_launch() -> anyhow::Result<()> {
    if rerun_without_claude_login("sessions::claude_session_reports_missing_login_before_launch")? {
        return Ok(());
    }
    let harness = SessionTestHarness::start().await?;
    let repo = harness.tmp.path().join("repo");
    init_git_repo(&repo)?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let added = send_rpc(&mut ws, 2, METHOD_WORKSPACE_ADD, Some(json!({"path":repo}))).await?;
    let created = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_CREATE,
        Some(json!({
            "workspace_id": added["result"]["workspace"]["id"],
            "harness": "claude",
        })),
    )
    .await?;
    assert!(
        created["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("CLAUDE_CODE_OAUTH_TOKEN"),
        "{created}"
    );
    assert!(
        !harness
            .tmp
            .path()
            .join("data/sessions/sess-1/config")
            .exists()
    );
    assert!(!harness.tmp.path().join("data/sessions/sess-1").exists());
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn claude_session_uses_private_role_config_and_removes_it_on_archive() -> anyhow::Result<()> {
    if rerun_without_claude_login(
        "sessions::claude_session_uses_private_role_config_and_removes_it_on_archive",
    )? {
        return Ok(());
    }
    let harness = SessionTestHarness::start().await?;
    let root = harness.tmp.path();
    let store = root.join(".zaino");
    let main_memory = root.join(".claude/CLAUDE.md");
    std::fs::create_dir(root.join(".claude"))?;
    std::fs::write(&main_memory, b"Main config memory")?;
    std::fs::write(
        store.join("roles/reviewer.toml"),
        "instructions = 'Review the change.'\npolicy = 'review'\n",
    )?;
    std::fs::write(
        store.join("policies/review.toml"),
        "mode = 'default'\ndeny = ['${SESSION_TEST_TOOL}']\n",
    )?;
    std::fs::write(
        store.join("rules/selected.md"),
        "---\nroles: [reviewer]\nmachines: [sessions-test]\n---\nSelected rule.\n",
    )?;
    std::fs::write(
        store.join("rules/other.md"),
        "---\nroles: [implementer]\n---\nOther rule.\n",
    )?;
    let record_path = root.join("launch.json");
    let local_settings = root.join("config/daemon.toml");
    let mut settings: toml::Value = toml::from_str(&format!(
        "{}\n[usage.claude]\nbase_url = 'http://127.0.0.1:0'\n",
        std::fs::read_to_string(&local_settings)?
    ))?;
    let programs = toml::from_str(&format!(
        "[claude-agent-acp]\ncommand = {}\nargs = ['--record-launch', {}]\n",
        json!(env!("CARGO_BIN_EXE_fake-acp-agent")),
        json!(record_path),
    ))?;
    settings
        .as_table_mut()
        .context("settings table")?
        .insert("programs".to_owned(), programs);
    std::fs::write(&local_settings, toml::to_string(&settings)?)?;
    std::fs::write(
        root.join("config/.env"),
        "CLAUDE_CODE_OAUTH_TOKEN=synthetic-fixture\nSESSION_TEST_TOOL=Bash\n", // secret-scan:allow
    )?;
    let harness = harness.restart().await?;
    let workspace = harness.tmp.path().join("repo");
    init_git_repo(&workspace)?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let added = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path":workspace})),
    )
    .await?;
    let created = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_CREATE,
        Some(json!({
            "workspace_id": added["result"]["workspace"]["id"],
            "harness": "claude",
            "role": "reviewer",
        })),
    )
    .await?;
    assert!(created["error"].is_null(), "{created}");
    let record: Value = serde_json::from_slice(&std::fs::read(record_path)?)?;
    let argv = record["argv"].as_array().context("argv")?;
    let flag = argv
        .iter()
        .position(|arg| arg == "--settings")
        .context("--settings")?;
    let settings_file = Path::new(argv[flag + 1].as_str().context("settings path")?);
    let config_dir = settings_file.parent().context("Session config dir")?;
    assert!(config_dir.starts_with(harness.tmp.path().join("data")));
    let meta = std::fs::read_to_string(config_dir.parent().context("session")?.join("meta.json"))?;
    assert!(!meta.contains("synthetic-fixture"));
    assert!(!meta.contains("login_mode"));
    let env_names = record["env_names"].as_array().context("env names")?;
    assert!(env_names.contains(&json!("CLAUDE_CONFIG_DIR")));
    assert!(env_names.contains(&json!("CLAUDE_CODE_OAUTH_TOKEN")));
    let settings: Value = serde_json::from_slice(&std::fs::read(settings_file)?)?;
    assert_eq!(settings["permissions"]["deny"], json!(["Bash"]));
    assert_eq!(
        settings["claudeMdExcludes"],
        json!([format!("{}/.claude/**", harness.tmp.path().display()).replace('\\', "/")])
    );
    assert!(std::fs::read_to_string(config_dir.join("CLAUDE.md"))?.contains("Review the change."));
    assert!(config_dir.join("rules/selected.md").is_file());
    assert!(!config_dir.join("rules/other.md").exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            settings_file.metadata()?.permissions().mode() & 0o777,
            0o600
        );
    }

    let session_id = &created["result"]["session"]["id"];
    std::fs::remove_file(harness.tmp.path().join(".zaino/roles/reviewer.toml"))?;
    let harness = harness.restart().await?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let resumed = send_rpc(
        &mut ws,
        2,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": session_id, "text": "Resume the review."})),
    )
    .await?;
    assert!(resumed["error"].is_null(), "{resumed}");
    assert!(std::fs::read_to_string(config_dir.join("CLAUDE.md"))?.contains("Review the change."));

    let archived = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_ARCHIVE,
        Some(json!({
            "session_id": session_id,
        })),
    )
    .await?;
    assert_eq!(archived["result"]["session"]["archived"], true);
    assert!(!config_dir.exists());
    assert!(
        config_dir
            .parent()
            .context("Session directory")?
            .join("events.jsonl")
            .is_file()
    );
    assert_eq!(std::fs::read(main_memory)?, b"Main config memory");
    harness.handle.shutdown().await;
    Ok(())
}

fn rerun_without_claude_login(test: &str) -> anyhow::Result<bool> {
    if std::env::var_os("CLAUDE_CODE_OAUTH_TOKEN").is_none() {
        return Ok(false);
    }
    let status = Command::new(std::env::current_exe()?)
        .args(["--exact", test])
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
        .status()?;
    anyhow::ensure!(status.success(), "isolated Session test failed");
    Ok(true)
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "Linear end-to-end session lifecycle scenario; splitting obscures the RPC sequence"
)]
async fn session_create_prompt_cancel_and_archive_over_fake_acp_agent() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let record_path = harness.tmp.path().join("session-launch.json");
    register_fake_harness(
        &harness.handle,
        "slow_reply",
        Some(&record_path),
        vec!["--session-arg".to_owned()],
    );

    let repo_dir = harness.tmp.path().join("repo");
    init_git_repo(&repo_dir)?;

    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;

    let ws_added = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({ "path": repo_dir })),
    )
    .await?;
    let workspace_id = ws_added["result"]["workspace"]["id"]
        .as_str()
        .expect("workspace id")
        .to_owned();

    // Create Session -> Idle
    let created = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_CREATE,
        Some(json!({
            "workspace_id": workspace_id,
            "harness": "fake",
            "title": "Test session"
        })),
    )
    .await?;
    assert!(created["error"].is_null(), "create failed: {created}");
    let session_id = created["result"]["session"]["id"]
        .as_str()
        .expect("session id")
        .to_owned();
    assert_eq!(created["result"]["session"]["state"], "idle");

    // Verify fake agent recorded argv, cwd, and env names (never values).
    let recorded_raw = std::fs::read_to_string(&record_path)?;
    assert!(!recorded_raw.contains("fake-env-secret-value"));
    let recorded: Value = serde_json::from_str(&recorded_raw)?;
    assert!(
        recorded["argv"]
            .as_array()
            .expect("argv")
            .iter()
            .any(|v| v == "--session-arg")
    );
    assert!(
        recorded["env_names"]
            .as_array()
            .expect("env_names")
            .iter()
            .any(|v| v == "ZAINO_FAKE_TEST_ENV_KEY")
    );

    // Drain initial StateChanged(Idle) event and verify session_id + seq.
    let (created_ev, _) = wait_for_event(&mut ws, |ev| {
        ev["event"]["kind"] == "state_changed" && ev["event"]["state"] == "idle"
    })
    .await?;
    assert_eq!(created_ev["session_id"], session_id);
    assert_eq!(created_ev["seq"], 1);

    // Send prompt -> WaitingForReply -> Running -> Idle
    let prompted = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({
            "session_id": session_id,
            "text": "hello agent"
        })),
    )
    .await?;
    assert_eq!(prompted["result"]["session"]["state"], "waiting_for_reply");

    let (_, turn_events) = wait_for_event(&mut ws, |ev| {
        ev["event"]["kind"] == "state_changed" && ev["event"]["state"] == "idle"
    })
    .await?;

    // Check monotonic per-Session sequence numbers and state transitions.
    let mut prev_seq = 1_u64;
    let mut saw_waiting = false;
    let mut saw_running = false;
    let mut saw_chunk = false;
    for ev in &turn_events {
        assert_eq!(ev["session_id"], session_id);
        let seq = ev["seq"].as_u64().expect("seq");
        assert!(seq > prev_seq, "expected seq > {prev_seq}, got {seq}");
        prev_seq = seq;

        if ev["event"]["kind"] == "state_changed" && ev["event"]["state"] == "waiting_for_reply" {
            saw_waiting = true;
        }
        if ev["event"]["kind"] == "state_changed" && ev["event"]["state"] == "running" {
            saw_running = true;
        }
        if ev["event"]["kind"] == "agent_message_chunk" {
            saw_chunk = true;
        }
    }
    assert!(saw_waiting, "expected waiting_for_reply state");
    assert!(saw_running, "expected running state");
    assert!(saw_chunk, "expected agent_message_chunk event");

    // Test cancel on a hold_open scenario.
    register_fake_harness(&harness.handle, "hold_open", None, Vec::new());
    let created2 = send_rpc(
        &mut ws,
        5,
        METHOD_SESSION_CREATE,
        Some(json!({
            "workspace_id": workspace_id,
            "harness": "fake"
        })),
    )
    .await?;
    let cancel_session_id = created2["result"]["session"]["id"]
        .as_str()
        .expect("cancel session id")
        .to_owned();

    send_rpc(
        &mut ws,
        6,
        METHOD_SESSION_PROMPT,
        Some(json!({
            "session_id": cancel_session_id,
            "text": "hold"
        })),
    )
    .await?;
    wait_for_event(&mut ws, |ev| {
        ev["session_id"] == cancel_session_id
            && ev["event"]["kind"] == "state_changed"
            && ev["event"]["state"] == "running"
    })
    .await?;

    let cancelled = send_rpc(
        &mut ws,
        7,
        METHOD_SESSION_CANCEL,
        Some(json!({ "session_id": cancel_session_id })),
    )
    .await?;
    assert!(cancelled["error"].is_null(), "cancel failed: {cancelled}");
    wait_for_event(&mut ws, |ev| {
        ev["session_id"] == cancel_session_id
            && ev["event"]["kind"] == "turn_completed"
            && ev["event"]["stop_reason"] == "cancelled"
    })
    .await?;

    // Archive kills and reaps the agent process and excludes from default list.
    let archived = send_rpc(
        &mut ws,
        8,
        METHOD_SESSION_ARCHIVE,
        Some(json!({ "session_id": cancel_session_id })),
    )
    .await?;
    assert_eq!(archived["result"]["session"]["archived"], true);

    let active_list = send_rpc(&mut ws, 9, METHOD_SESSION_LIST, Some(json!({}))).await?;
    let active = active_list["result"]["sessions"]
        .as_array()
        .expect("sessions");
    assert_eq!(active.len(), 1);
    assert_eq!(active[0]["id"], session_id);

    let all_list = send_rpc(
        &mut ws,
        10,
        METHOD_SESSION_LIST,
        Some(json!({ "include_archived": true })),
    )
    .await?;
    assert_eq!(
        all_list["result"]["sessions"]
            .as_array()
            .expect("all sessions")
            .len(),
        2
    );

    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn permission_after_prompt_response_survives_turn_completion() -> anyhow::Result<()> {
    let (harness, mut ws, session) = start_switch_session("permission_after_turn").await?;
    let mut observer = harness.connect().await?;
    initialize_v3(&mut observer, 1).await?;
    let id = &session["id"];
    let prompt = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": id, "text": "run"})),
    )
    .await?;
    assert!(prompt["error"].is_null(), "{prompt}");
    let (request, events) = wait_for_event(&mut observer, |ev| {
        ev["event"]["kind"] == "permission_requested"
    })
    .await?;
    assert!(events.iter().any(|ev| ev["event"]["state"] == "idle"));
    let reply = send_rpc(
        &mut ws,
        5,
        METHOD_SESSION_PERMISSION,
        Some(json!({
            "session_id": id,
            "request_id": request["event"]["request_id"],
            "decision": "allow"
        })),
    )
    .await?;
    assert_eq!(reply["result"]["session"]["state"], "idle", "{reply}");
    wait_for_event(&mut observer, |ev| {
        ev["event"]["text"] == "permission:allow_once"
    })
    .await?;
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn permission_refuses_unknown_option_id_and_stays_pending() -> anyhow::Result<()> {
    let (harness, mut ws, session) = start_switch_session("permission_allow_deny").await?;
    let mut observer = harness.connect().await?;
    initialize_v3(&mut observer, 1).await?;
    let id = &session["id"];
    let prompt = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": id, "text": "run"})),
    )
    .await?;
    assert!(prompt["error"].is_null(), "{prompt}");
    let (request, _) = wait_for_event(&mut observer, |ev| {
        ev["session_id"] == *id && ev["event"]["kind"] == "permission_requested"
    })
    .await?;
    let request_id = request["event"]["request_id"]
        .as_str()
        .expect("request_id")
        .to_owned();

    let bad = send_rpc(
        &mut ws,
        5,
        METHOD_SESSION_PERMISSION,
        Some(json!({
            "session_id": id,
            "request_id": request_id,
            "decision": "allow",
            "option_id": "not-offered-option"
        })),
    )
    .await?;
    assert!(
        bad["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("no matching permission option")),
        "{bad}"
    );

    let good = send_rpc(
        &mut ws,
        6,
        METHOD_SESSION_PERMISSION,
        Some(json!({
            "session_id": id,
            "request_id": request_id,
            "decision": "allow",
            "option_id": "allow_once"
        })),
    )
    .await?;
    assert!(good["error"].is_null(), "{good}");
    wait_for_event(&mut observer, |ev| {
        ev["session_id"] == *id
            && ev["event"]["text"]
                .as_str()
                .is_some_and(|text| text.starts_with("permission:allow_once"))
    })
    .await?;
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn session_starts_program_shim_from_path_with_exact_arguments() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let shim_dir = harness.tmp.path().join("npm bin with spaces");
    std::fs::create_dir_all(&shim_dir)?;
    let shim = shim_dir.join("claude-agent-acp.cmd");
    #[cfg(unix)]
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_fake-acp-agent"), &shim)?;
    #[cfg(windows)]
    std::fs::write(
        &shim,
        format!(
            "@echo off\r\n\"{}\" %*\r\n",
            env!("CARGO_BIN_EXE_fake-acp-agent")
        ),
    )?;

    let record_path = harness.tmp.path().join("shim-launch.json");
    let special_args = [
        "argument with spaces",
        "amp&pipe|angle<><>caret^^bang!!quote'semi;",
    ]
    .map(str::to_owned);
    let mut path_entries = vec![shim_dir.clone()];
    if let Some(path) = std::env::var_os("PATH") {
        path_entries.extend(std::env::split_paths(&path));
    }
    let path = std::env::join_paths(path_entries)?;
    let mut env = BTreeMap::new();
    env.insert("PATH".to_owned(), path.to_string_lossy().into_owned());
    env.insert("PATHEXT".to_owned(), ".exe;.cmd".to_owned());
    env.insert("ZAINO_FAKE_ACP_SCENARIO".to_owned(), "echo".to_owned());
    env.insert(
        "ZAINO_FAKE_ACP_RECORD_PATH".to_owned(),
        record_path.display().to_string(),
    );
    let adapter = FakeHarnessAdapter::new("claude-agent-acp")
        .with_args(special_args.to_vec())
        .with_env(env);
    harness.handle.register_test_harness(Arc::new(adapter));

    let repo_dir = harness.tmp.path().join("repo");
    init_git_repo(&repo_dir)?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let added = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": repo_dir})),
    )
    .await?;
    let created = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_CREATE,
        Some(json!({
            "workspace_id": added["result"]["workspace"]["id"],
            "harness": "fake",
        })),
    )
    .await?;
    assert!(created["error"].is_null(), "create failed: {created}");

    let recorded: Value = serde_json::from_slice(&std::fs::read(&record_path)?)?;
    let argv = recorded["argv"].as_array().context("argv")?;
    for expected in &special_args {
        assert!(
            argv.iter().any(|argument| argument == expected),
            "missing {expected:?} in {argv:?}"
        );
    }
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn session_cancel_expires_only_its_own_permission() -> anyhow::Result<()> {
    let (harness, mut ws, first) = start_switch_session("permission_allow_deny").await?;
    let created = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_CREATE,
        Some(json!({"workspace_id": first["workspace_id"], "harness": "fake"})),
    )
    .await?;
    assert!(created["error"].is_null(), "{created}");
    let second = &created["result"]["session"];

    // Observe independently so an early notification cannot be lost while reading RPC replies.
    let mut observer = harness.connect().await?;
    initialize_v3(&mut observer, 1).await?;
    let mut answers = Vec::new();
    for (id, session) in [(5, &first), (6, second)] {
        let prompt = send_rpc(
            &mut ws,
            id,
            METHOD_SESSION_PROMPT,
            Some(json!({"session_id": session["id"], "text": "run"})),
        )
        .await?;
        assert!(prompt["error"].is_null(), "{prompt}");
        let (request, _) = wait_for_event(&mut observer, |ev| {
            ev["session_id"] == session["id"] && ev["event"]["kind"] == "permission_requested"
        })
        .await?;
        answers.push(json!({
            "session_id": session["id"],
            "request_id": request["event"]["request_id"],
            "decision": "allow"
        }));
    }

    let cancel = send_rpc(
        &mut ws,
        7,
        METHOD_SESSION_CANCEL,
        Some(json!({"session_id": first["id"]})),
    )
    .await?;
    assert!(cancel["error"].is_null(), "{cancel}");
    wait_for_event(&mut observer, |ev| {
        ev["session_id"] == first["id"]
            && ev["event"]["kind"] == "state_changed"
            && ev["event"]["state"] == "idle"
    })
    .await?;
    let mut answers = answers.into_iter();
    let late = send_rpc(&mut ws, 8, METHOD_SESSION_PERMISSION, answers.next()).await?;
    assert!(
        late["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("not pending")),
        "{late}"
    );
    let other = send_rpc(&mut ws, 9, METHOD_SESSION_PERMISSION, answers.next()).await?;
    assert!(other["error"].is_null(), "{other}");
    wait_for_event(&mut observer, |ev| {
        ev["session_id"] == second["id"] && ev["event"]["text"] == "permission:allow_once"
    })
    .await?;
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn cancel_answers_open_permissions() -> anyhow::Result<()> {
    let (harness, mut ws, session) = start_switch_session("permission_answer").await?;
    let id = session["id"].clone();
    let mut observer = harness.connect().await?;
    initialize_v3(&mut observer, 1).await?;
    let prompt = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": id, "text": "run"})),
    )
    .await?;
    assert!(prompt["error"].is_null(), "{prompt}");
    let (request, _) = wait_for_event(&mut observer, |ev| {
        ev["session_id"] == id && ev["event"]["kind"] == "permission_requested"
    })
    .await?;
    let request_id = request["event"]["request_id"]
        .as_str()
        .expect("request_id")
        .to_owned();
    wait_for_event(&mut observer, |ev| {
        ev["session_id"] == id
            && ev["event"]["kind"] == "state_changed"
            && ev["event"]["state"] == "needs_you"
    })
    .await?;

    let cancel = send_rpc(
        &mut ws,
        5,
        METHOD_SESSION_CANCEL,
        Some(json!({"session_id": id})),
    )
    .await?;
    assert!(cancel["error"].is_null(), "{cancel}");
    // An answer sent after cancel loses once and never reaches the Harness.
    let late = send_rpc(
        &mut ws,
        6,
        METHOD_SESSION_PERMISSION,
        Some(json!({
            "session_id": id,
            "request_id": request_id,
            "decision": "allow"
        })),
    )
    .await?;
    assert!(
        late["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("not pending")),
        "{late}"
    );

    let (chunk, _) = wait_for_event(&mut observer, |ev| {
        ev["session_id"] == id
            && ev["event"]["kind"] == "agent_message_chunk"
            && ev["event"]["text"]
                .as_str()
                .is_some_and(|text| text.starts_with("permission:"))
    })
    .await?;
    assert_eq!(
        chunk["event"]["text"], "permission:cancelled replies:1 order:permission_before_cancel",
        "{chunk}"
    );
    wait_for_event(&mut observer, |ev| {
        ev["session_id"] == id
            && ev["event"]["kind"] == "state_changed"
            && ev["event"]["state"] == "idle"
    })
    .await?;
    let current = send_rpc(
        &mut ws,
        7,
        METHOD_SESSION_GET,
        Some(json!({"session_id": id})),
    )
    .await?;
    assert_eq!(current["result"]["session"]["state"], "idle", "{current}");
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn permission_after_cancel_during_grace_is_answered_cancelled() -> anyhow::Result<()> {
    let (harness, mut ws, session) = start_switch_session("permission_after_cancel").await?;
    let id = session["id"].clone();
    let mut observer = harness.connect().await?;
    initialize_v3(&mut observer, 1).await?;
    let prompt = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": id, "text": "run"})),
    )
    .await?;
    assert!(prompt["error"].is_null(), "{prompt}");
    wait_for_event(&mut observer, |ev| {
        ev["session_id"] == id
            && ev["event"]["kind"] == "agent_message_chunk"
            && ev["event"]["text"] == "holding open"
    })
    .await?;

    tokio::time::pause();
    let hold = AutoAdvanceHold::new();
    let cancel = send_rpc(
        &mut ws,
        5,
        METHOD_SESSION_CANCEL,
        Some(json!({"session_id": id})),
    )
    .await?;
    assert!(cancel["error"].is_null(), "{cancel}");

    let (event, events) = wait_for_event(&mut observer, |ev| {
        ev["session_id"] == id
            && (ev["event"]["kind"] == "permission_requested"
                || (ev["event"]["kind"] == "agent_message_chunk"
                    && ev["event"]["text"]
                        .as_str()
                        .is_some_and(|text| text.starts_with("permission:"))))
    })
    .await?;
    drop(hold);
    tokio::time::resume();
    assert_eq!(event["event"]["kind"], "agent_message_chunk", "{events:?}");
    assert_eq!(event["event"]["text"], "permission:cancelled", "{events:?}");
    assert!(
        !events.iter().any(|ev| {
            ev["event"]["kind"] == "permission_requested" || ev["event"]["state"] == "needs_you"
        }),
        "{events:?}"
    );
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn completed_turn_answers_open_permission() -> anyhow::Result<()> {
    let (harness, mut ws, session) = start_switch_session("permission_then_end_turn").await?;
    let id = session["id"].clone();
    let mut observer = harness.connect().await?;
    initialize_v3(&mut observer, 1).await?;
    let prompt = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": id, "text": "run"})),
    )
    .await?;
    assert!(prompt["error"].is_null(), "{prompt}");
    wait_for_event(&mut observer, |ev| {
        ev["session_id"] == id && ev["event"]["kind"] == "permission_requested"
    })
    .await?;
    let (chunk, seen) = wait_for_event(&mut observer, |ev| {
        ev["session_id"] == id
            && ev["event"]["kind"] == "agent_message_chunk"
            && ev["event"]["text"] == "permission:cancelled"
    })
    .await?;
    assert!(
        seen.iter()
            .any(|ev| { ev["event"]["kind"] == "state_changed" && ev["event"]["state"] == "idle" }),
        "missing idle state before {chunk}: {seen:?}"
    );
    let current = send_rpc(
        &mut ws,
        5,
        METHOD_SESSION_GET,
        Some(json!({"session_id": id})),
    )
    .await?;
    assert_eq!(current["result"]["session"]["state"], "idle", "{current}");
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn failed_turn_answers_open_permission() -> anyhow::Result<()> {
    let (harness, mut ws, session) = start_switch_session("permission_then_fail_turn").await?;
    let id = session["id"].clone();
    let mut observer = harness.connect().await?;
    initialize_v3(&mut observer, 1).await?;
    let prompt = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": id, "text": "run"})),
    )
    .await?;
    assert!(prompt["error"].is_null(), "{prompt}");
    wait_for_event(&mut observer, |ev| {
        ev["session_id"] == id && ev["event"]["kind"] == "permission_requested"
    })
    .await?;
    let (chunk, seen) = wait_for_event(&mut observer, |ev| {
        ev["session_id"] == id
            && ev["event"]["kind"] == "agent_message_chunk"
            && ev["event"]["text"] == "permission:cancelled"
    })
    .await?;
    assert!(
        seen.iter().any(|ev| {
            ev["event"]["kind"] == "state_changed" && ev["event"]["state"] == "error"
        }),
        "missing error state before {chunk}: {seen:?}"
    );
    let current = send_rpc(
        &mut ws,
        5,
        METHOD_SESSION_GET,
        Some(json!({"session_id": id})),
    )
    .await?;
    assert_eq!(current["result"]["session"]["state"], "error", "{current}");
    harness.handle.shutdown().await;
    Ok(())
}

/// Kept in sync with the Daemon cancel grace time for paused-time tests.
const TEST_CANCEL_GRACE_TIME: Duration = Duration::from_secs(5);

async fn start_fake_with_args(
    scenario: &str,
    args: Vec<String>,
) -> anyhow::Result<(SessionTestHarness, WsClient, Value)> {
    let harness = SessionTestHarness::start().await?;
    register_fake_harness(&harness.handle, scenario, None, args);
    let repo_dir = harness.tmp.path().join("repo");
    init_git_repo(&repo_dir)?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let added = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": repo_dir})),
    )
    .await?;
    assert!(added["error"].is_null(), "{added}");
    let created = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_CREATE,
        Some(json!({"workspace_id": added["result"]["workspace"]["id"], "harness": "fake"})),
    )
    .await?;
    assert!(created["error"].is_null(), "{created}");
    Ok((harness, ws, created["result"]["session"].clone()))
}

async fn wait_agent_pid(path: &Path) -> anyhow::Result<u32> {
    let deadline = tokio::time::Instant::now() + WATCHDOG;
    loop {
        if let Ok(raw) = std::fs::read_to_string(path)
            && let Ok(pid) = raw.trim().parse()
        {
            return Ok(pid);
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {}",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn process_alive(pid: u32) -> anyhow::Result<bool> {
    #[cfg(unix)]
    {
        let raw = i32::try_from(pid)?;
        let pid = nix::unistd::Pid::from_raw(raw);
        Ok(nix::sys::signal::kill(pid, None) != Err(nix::errno::Errno::ESRCH))
    }
    #[cfg(windows)]
    {
        windows_process_exists(pid)
    }
}

fn kill_process(pid: u32) -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        let raw = i32::try_from(pid)?;
        nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(raw),
            nix::sys::signal::Signal::SIGKILL,
        )?;
    }
    #[cfg(windows)]
    {
        let output = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .output()?;
        anyhow::ensure!(output.status.success(), "taskkill failed");
    }
    Ok(())
}

async fn wait_for_file(path: &Path, limit: Duration) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + limit;
    while !path.exists() {
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {}",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Ok(())
}

async fn advance_past_cancel_grace() {
    tokio::time::pause();
    tokio::time::advance(TEST_CANCEL_GRACE_TIME + Duration::from_secs(1)).await;
    tokio::time::resume();
}

/// Keeps the paused clock from auto-advancing while an RPC waits for I/O.
struct AutoAdvanceHold {
    release: Option<std::sync::mpsc::Sender<()>>,
}

impl AutoAdvanceHold {
    fn new() -> Self {
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        drop(tokio::task::spawn_blocking(move || {
            let _ready = ready_tx.send(());
            let _released = release_rx.recv();
        }));
        let _started = ready_rx.recv();
        Self {
            release: Some(release_tx),
        }
    }
}

impl Drop for AutoAdvanceHold {
    fn drop(&mut self) {
        drop(self.release.take());
    }
}

#[tokio::test]
async fn ignored_cancel_stops_the_harness_after_the_grace_time() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let pid_path = tmp.path().join("agent.pid");
    let (harness, mut ws, session) = start_fake_with_args(
        "echo",
        vec![
            "--ignore-cancel".to_owned(),
            "--pid-file".to_owned(),
            pid_path.display().to_string(),
        ],
    )
    .await?;
    let id = session["id"].as_str().context("session id")?.to_owned();
    let old_pid = wait_agent_pid(&pid_path).await?;
    let mut observer = harness.connect().await?;
    initialize_v3(&mut observer, 1).await?;

    let prompt = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": id, "text": "first"})),
    )
    .await?;
    assert!(prompt["error"].is_null(), "{prompt}");
    wait_for_event(&mut observer, |ev| {
        ev["session_id"] == id
            && ev["event"]["kind"] == "agent_message_chunk"
            && ev["event"]["text"] == "holding open"
    })
    .await?;

    let cancel = send_rpc(
        &mut ws,
        5,
        METHOD_SESSION_CANCEL,
        Some(json!({"session_id": id})),
    )
    .await?;
    assert!(cancel["error"].is_null(), "{cancel}");
    advance_past_cancel_grace().await;

    let (_, events) = wait_for_event(&mut observer, |ev| {
        ev["session_id"] == id
            && ev["event"]["kind"] == "state_changed"
            && ev["event"]["state"] == "idle"
    })
    .await?;
    assert!(
        events.iter().any(|ev| {
            ev["event"]["kind"] == "turn_completed" && ev["event"]["stop_reason"] == "cancelled"
        }),
        "{events:?}"
    );
    assert!(
        !events.iter().any(|ev| {
            ev["event"]["kind"] == "state_changed" && ev["event"]["state"] == "error"
        }),
        "{events:?}"
    );
    let current = send_rpc(
        &mut ws,
        6,
        METHOD_SESSION_GET,
        Some(json!({"session_id": id})),
    )
    .await?;
    assert_eq!(current["result"]["session"]["state"], "idle", "{current}");
    assert!(current["result"]["session"]["error"].is_null(), "{current}");
    assert!(
        !process_alive(old_pid)?,
        "old harness process {old_pid} still alive"
    );

    let next = send_rpc(
        &mut ws,
        7,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": id, "text": "second"})),
    )
    .await?;
    assert!(next["error"].is_null(), "{next}");
    let (_, after) = wait_for_event(&mut observer, |ev| {
        ev["session_id"] == id
            && ev["event"]["kind"] == "turn_completed"
            && ev["event"]["stop_reason"] == "end_turn"
    })
    .await?;
    assert!(
        after.iter().any(|ev| {
            ev["event"]["kind"] == "agent_message_chunk" && ev["event"]["text"] == "echo:second"
        }),
        "{after:?}"
    );
    let new_pid = wait_agent_pid(&pid_path).await?;
    assert_ne!(
        new_pid, old_pid,
        "expected a new harness process after resume"
    );
    assert!(process_alive(new_pid)?);

    let history = send_rpc(
        &mut ws,
        8,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({"session_id": id, "after_seq": 0})),
    )
    .await?;
    assert!(history["error"].is_null(), "{history}");
    let texts: Vec<_> = history["result"]["events"]
        .as_array()
        .context("events")?
        .iter()
        .filter_map(|ev| ev["event"]["text"].as_str())
        .collect();
    for expected in ["first", "holding open", "second", "echo:second"] {
        assert!(
            texts.contains(&expected),
            "missing `{expected}` in history: {texts:?}"
        );
    }
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn ignored_cancel_marks_a_harness_without_session_load_read_only() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let pid_path = tmp.path().join("agent.pid");
    let (harness, mut ws, session) = start_fake_with_args(
        "no_load_session",
        vec![
            "--ignore-cancel".to_owned(),
            "--pid-file".to_owned(),
            pid_path.display().to_string(),
        ],
    )
    .await?;
    let id = session["id"].as_str().context("session id")?.to_owned();
    let mut observer = harness.connect().await?;
    initialize_v3(&mut observer, 1).await?;
    let prompt = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": id, "text": "first"})),
    )
    .await?;
    assert!(prompt["error"].is_null(), "{prompt}");
    wait_for_event(&mut observer, |ev| {
        ev["session_id"] == id
            && ev["event"]["kind"] == "agent_message_chunk"
            && ev["event"]["text"] == "holding open"
    })
    .await?;
    let cancel = send_rpc(
        &mut ws,
        5,
        METHOD_SESSION_CANCEL,
        Some(json!({"session_id": id})),
    )
    .await?;
    assert!(cancel["error"].is_null(), "{cancel}");
    advance_past_cancel_grace().await;
    wait_for_event(&mut observer, |ev| {
        ev["session_id"] == id
            && ev["event"]["kind"] == "state_changed"
            && ev["event"]["state"] == "idle"
    })
    .await?;

    let refused = send_rpc(
        &mut ws,
        6,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": id, "text": "second"})),
    )
    .await?;
    assert_eq!(refused["error"]["code"], DOMAIN_ERROR, "{refused}");
    assert!(
        refused["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("session/load")),
        "{refused}"
    );
    let current = send_rpc(
        &mut ws,
        7,
        METHOD_SESSION_GET,
        Some(json!({"session_id": id})),
    )
    .await?;
    assert_eq!(current["result"]["session"]["read_only"], true, "{current}");
    assert!(
        current["result"]["session"]["read_only_reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("session/load")),
        "{current}"
    );
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn cancel_answered_in_time_keeps_the_harness_alive() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let pid_path = tmp.path().join("agent.pid");
    let (harness, mut ws, session) = start_fake_with_args(
        "slow_reply",
        vec!["--pid-file".to_owned(), pid_path.display().to_string()],
    )
    .await?;
    let id = session["id"].as_str().context("session id")?.to_owned();
    let old_pid = wait_agent_pid(&pid_path).await?;
    let mut observer = harness.connect().await?;
    initialize_v3(&mut observer, 1).await?;
    let prompt = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": id, "text": "first"})),
    )
    .await?;
    assert!(prompt["error"].is_null(), "{prompt}");
    let cancel = send_rpc(
        &mut ws,
        5,
        METHOD_SESSION_CANCEL,
        Some(json!({"session_id": id})),
    )
    .await?;
    assert!(cancel["error"].is_null(), "{cancel}");
    let (_, events) = wait_for_event(&mut observer, |ev| {
        ev["session_id"] == id
            && ev["event"]["kind"] == "state_changed"
            && ev["event"]["state"] == "idle"
    })
    .await?;
    assert!(
        events.iter().any(|ev| {
            ev["event"]["kind"] == "turn_completed" && ev["event"]["stop_reason"] == "cancelled"
        }),
        "{events:?}"
    );

    advance_past_cancel_grace().await;
    assert!(
        process_alive(old_pid)?,
        "harness process {old_pid} died after its turn ended"
    );
    let next = send_rpc(
        &mut ws,
        6,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": id, "text": "second"})),
    )
    .await?;
    assert!(next["error"].is_null(), "{next}");
    wait_for_event(&mut observer, |ev| {
        ev["session_id"] == id
            && ev["event"]["kind"] == "state_changed"
            && ev["event"]["state"] == "idle"
    })
    .await?;
    assert_eq!(wait_agent_pid(&pid_path).await?, old_pid);
    assert!(process_alive(old_pid)?);
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn second_cancel_during_grace_keeps_the_first_timer() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let pid_path = tmp.path().join("agent.pid");
    let (harness, mut ws, session) = start_fake_with_args(
        "echo",
        vec![
            "--ignore-cancel".to_owned(),
            "--pid-file".to_owned(),
            pid_path.display().to_string(),
        ],
    )
    .await?;
    let id = session["id"].as_str().context("session id")?.to_owned();
    let mut observer = harness.connect().await?;
    initialize_v3(&mut observer, 1).await?;
    let prompt = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": id, "text": "first"})),
    )
    .await?;
    assert!(prompt["error"].is_null(), "{prompt}");
    wait_for_event(&mut observer, |ev| {
        ev["session_id"] == id
            && ev["event"]["kind"] == "agent_message_chunk"
            && ev["event"]["text"] == "holding open"
    })
    .await?;

    tokio::time::pause();
    let hold = AutoAdvanceHold::new();
    let first = send_rpc(
        &mut ws,
        5,
        METHOD_SESSION_CANCEL,
        Some(json!({"session_id": id})),
    )
    .await?;
    assert!(first["error"].is_null(), "{first}");
    tokio::time::advance(TEST_CANCEL_GRACE_TIME.saturating_sub(Duration::from_secs(1))).await;
    let second = send_rpc(
        &mut ws,
        6,
        METHOD_SESSION_CANCEL,
        Some(json!({"session_id": id})),
    )
    .await?;
    assert!(second["error"].is_null(), "{second}");
    tokio::time::advance(Duration::from_secs(1) + Duration::from_millis(100)).await;
    drop(hold);
    tokio::time::resume();

    let (_, events) = wait_for_event(&mut observer, |ev| {
        ev["session_id"] == id
            && ev["event"]["kind"] == "state_changed"
            && ev["event"]["state"] == "idle"
    })
    .await?;
    let cancelled = events
        .iter()
        .filter(|ev| {
            ev["event"]["kind"] == "turn_completed" && ev["event"]["stop_reason"] == "cancelled"
        })
        .count();
    assert_eq!(cancelled, 1, "{events:?}");
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn harness_exit_during_admission_does_not_leave_the_session_busy() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let pid_path = tmp.path().join("agent.pid");
    let (harness, mut ws, session) = start_fake_with_args(
        "echo",
        vec!["--pid-file".to_owned(), pid_path.display().to_string()],
    )
    .await?;
    let id = session["id"].as_str().context("session id")?.to_owned();
    let old_pid = wait_agent_pid(&pid_path).await?;
    let mut observer = harness.connect().await?;
    initialize_v3(&mut observer, 1).await?;
    let mut prompt_ws = harness.connect().await?;
    initialize_v3(&mut prompt_ws, 1).await?;
    let data_dir = harness.tmp.path().join("data");
    std::fs::write(data_dir.join("session-admission-gate"), b"")?;

    let prompt_id = id.clone();
    let prompt_task = tokio::spawn(async move {
        send_rpc(
            &mut prompt_ws,
            4,
            METHOD_SESSION_PROMPT,
            Some(json!({"session_id": prompt_id, "text": "first"})),
        )
        .await
    });
    wait_for_file(
        &data_dir.join("session-admission-entered"),
        Duration::from_secs(10),
    )
    .await?;

    kill_process(old_pid)?;
    wait_for_event(&mut observer, |ev| {
        ev["session_id"] == id
            && ev["event"]["kind"] == "state_changed"
            && ev["event"]["state"] == "error"
            && ev["event"]["reason"] == "agent_exited"
    })
    .await?;

    std::fs::remove_file(data_dir.join("session-admission-gate"))?;
    std::fs::write(data_dir.join("session-admission-release"), b"")?;

    let prompt = tokio::time::timeout(Duration::from_secs(10), prompt_task)
        .await
        .context("prompt stayed blocked after admission release")???;
    assert!(prompt["error"].is_null(), "{prompt}");
    tokio::time::timeout(
        Duration::from_secs(10),
        wait_for_event(&mut observer, |ev| {
            ev["session_id"] == id
                && ev["event"]["kind"] == "state_changed"
                && ev["event"]["state"] == "idle"
                && ev["event"]["reason"] == "turn_completed"
        }),
    )
    .await
    .context("harness exit during admission left the Session busy")??;

    let new_pid = wait_agent_pid(&pid_path).await?;
    assert_ne!(new_pid, old_pid, "expected a new harness process");
    assert!(process_alive(new_pid)?);
    let current = send_rpc(
        &mut ws,
        5,
        METHOD_SESSION_GET,
        Some(json!({"session_id": id})),
    )
    .await?;
    assert_eq!(current["result"]["session"]["state"], "idle", "{current}");
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn session_permission_round_trip_allow_and_deny_covers_needs_you_state() -> anyhow::Result<()>
{
    let harness = SessionTestHarness::start().await?;
    register_fake_harness(&harness.handle, "permission_allow_deny", None, Vec::new());

    let repo_dir = harness.tmp.path().join("perm-repo");
    init_git_repo(&repo_dir)?;

    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let ws_added = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({ "path": repo_dir })),
    )
    .await?;
    let workspace_id = ws_added["result"]["workspace"]["id"]
        .as_str()
        .expect("ws id")
        .to_owned();

    let created = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_CREATE,
        Some(json!({ "workspace_id": workspace_id, "harness": "fake" })),
    )
    .await?;
    let session_id = created["result"]["session"]["id"]
        .as_str()
        .expect("session id")
        .to_owned();

    for (rpc_base, decision, expected_text) in [
        (10, "allow", "permission:allow_once"),
        (20, "deny", "permission:reject_once"),
    ] {
        send_rpc(
            &mut ws,
            rpc_base,
            METHOD_SESSION_PROMPT,
            Some(json!({ "session_id": session_id, "text": "run" })),
        )
        .await?;

        let (perm_ev, _) = wait_for_event(&mut ws, |ev| {
            ev["session_id"] == session_id && ev["event"]["kind"] == "permission_requested"
        })
        .await?;
        let req_id = perm_ev["event"]["request_id"]
            .as_str()
            .expect("request_id")
            .to_owned();

        wait_for_event(&mut ws, |ev| {
            ev["session_id"] == session_id
                && ev["event"]["kind"] == "state_changed"
                && ev["event"]["state"] == "needs_you"
        })
        .await?;

        let current = send_rpc(
            &mut ws,
            rpc_base + 1,
            METHOD_SESSION_GET,
            Some(json!({ "session_id": session_id })),
        )
        .await?;
        assert_eq!(current["result"]["session"]["state"], "needs_you");

        let answered = send_rpc(
            &mut ws,
            rpc_base + 2,
            METHOD_SESSION_PERMISSION,
            Some(json!({
                "session_id": session_id,
                "request_id": req_id,
                "decision": decision
            })),
        )
        .await?;
        assert!(answered["error"].is_null(), "permission failed: {answered}");

        let (_, after) = wait_for_event(&mut ws, |ev| {
            ev["session_id"] == session_id
                && ev["event"]["kind"] == "state_changed"
                && ev["event"]["state"] == "idle"
        })
        .await?;
        assert!(
            after.iter().any(|ev| {
                ev["event"]["kind"] == "agent_message_chunk" && ev["event"]["text"] == expected_text
            }),
            "expected `{expected_text}` chunk in {after:?}"
        );
    }

    harness.handle.shutdown().await;
    Ok(())
}

async fn run_acp_check(scenario: &str) -> anyhow::Result<SessionTestHarness> {
    let (harness, mut ws, session) = start_switch_session(scenario).await?;
    let prompted = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": session["id"], "text": "check"})),
    )
    .await?;
    assert!(prompted["error"].is_null(), "{prompted}");
    let (event, _) = wait_for_event(&mut ws, |ev| {
        ev["session_id"] == session["id"]
            && ev["event"]["kind"] == "agent_message_chunk"
            && ev["event"]["text"]
                .as_str()
                .is_some_and(|text| text.starts_with("acp-check:"))
    })
    .await?;
    assert_eq!(event["event"]["text"], "acp-check:ok", "{event}");
    Ok(harness)
}

#[tokio::test]
async fn unknown_harness_request_gets_method_not_found() -> anyhow::Result<()> {
    use std::io::{Read as _, Seek as _};

    let mut capture = tempfile::tempfile()?;
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(std::sync::Mutex::new(capture.try_clone()?))
        .finish();
    let _capture_guard = tracing::subscriber::set_default(subscriber);

    let harness = run_acp_check("unknown_request").await?;
    let mut log = String::new();
    capture.rewind()?;
    capture.read_to_string(&mut log)?;
    assert!(
        log.contains("fs/read_text_file"),
        "missing method log: {log}"
    );
    assert!(log.contains("terminal/create"), "missing method log: {log}");
    assert!(
        !log.contains("do-not-log-params-marker"),
        "logged parameters: {log}"
    );
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn unknown_harness_notification_gets_no_reply() -> anyhow::Result<()> {
    let harness = run_acp_check("unknown_notification").await?;
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn invalid_permission_request_gets_invalid_params() -> anyhow::Result<()> {
    let harness = run_acp_check("invalid_permission").await?;
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn startup_exit_reports_redacted_stderr() -> anyhow::Result<()> {
    use std::io::{Read as _, Seek as _};

    let mut capture = tempfile::tempfile()?;
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(std::sync::Mutex::new(capture.try_clone()?))
        .finish();
    let _capture_guard = tracing::subscriber::set_default(subscriber);
    let (harness, mut ws, session) = start_switch_session("echo").await?;
    for (id, method) in [(4, "initialize"), (5, "session/new")] {
        register_fake_harness(&harness.handle, &format!("exit_on_{method}"), None, vec![]);
        let response = send_rpc(
            &mut ws,
            id,
            METHOD_SESSION_CREATE,
            Some(json!({"workspace_id": session["workspace_id"], "harness": "fake"})),
        )
        .await?;
        assert_startup_error(&response, method)?;
    }
    drop(ws);
    let harness = harness.restart().await?;
    register_fake_harness(&harness.handle, "exit_on_session/load", None, vec![]);
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let response = send_rpc(
        &mut ws,
        2,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": session["id"], "text": "resume"})),
    )
    .await?;
    assert_startup_error(&response, "session/load")?;
    harness.handle.shutdown().await;
    let mut log = String::new();
    capture.rewind()?;
    capture.read_to_string(&mut log)?;
    assert_ne!(log, "");
    assert!(!log.contains("synthetic123456789"));
    Ok(())
}

fn assert_startup_error(response: &Value, method: &str) -> anyhow::Result<()> {
    let message = response["error"]["message"].as_str().context("RPC error")?;
    assert!(message.contains(method), "{message}");
    assert!(message.contains("connection refused"), "{message}");
    assert!(message.contains("[redacted]"), "{message}");
    assert!(!message.contains("obsolete diagnostic"));
    assert!(!response.to_string().contains("synthetic123456789"));
    Ok(())
}

#[tokio::test]
async fn session_agent_crash_sets_error_state_with_exit_status() -> anyhow::Result<()> {
    check_agent_exit("crash").await
}

#[tokio::test]
async fn session_clean_exit_omits_stderr() -> anyhow::Result<()> {
    check_agent_exit("clean_exit").await
}

async fn prompt_fake_session(ws: &mut WsClient, session_id: &str) -> anyhow::Result<()> {
    let prompted = send_rpc(
        ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": session_id, "text": "check"})),
    )
    .await?;
    assert!(prompted["error"].is_null(), "{prompted}");
    Ok(())
}

#[tokio::test]
async fn session_skips_invalid_utf8_line_and_logs_no_text() -> anyhow::Result<()> {
    use std::io::{Read as _, Seek as _};

    let mut capture = tempfile::tempfile()?;
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(std::sync::Mutex::new(capture.try_clone()?))
        .finish();
    let _capture_guard = tracing::subscriber::set_default(subscriber);

    let (harness, mut ws, session) = start_switch_session("invalid_utf8_line").await?;
    let id = session["id"].as_str().context("session id")?.to_owned();
    prompt_fake_session(&mut ws, &id).await?;
    let (_, seen) = tokio::time::timeout(
        Duration::from_secs(10),
        wait_for_event(&mut ws, |ev| {
            ev["session_id"] == id
                && ev["event"]["kind"] == "turn_completed"
                && ev["event"]["stop_reason"] == "end_turn"
        }),
    )
    .await??;
    assert!(
        seen.iter().any(|ev| {
            ev["event"]["kind"] == "agent_message_chunk" && ev["event"]["text"] == "echo:check"
        }),
        "{seen:?}"
    );

    let mut log = String::new();
    capture.rewind()?;
    capture.read_to_string(&mut log)?;
    assert_eq!(
        log.matches("skipping invalid UTF-8 line").count(),
        1,
        "{log}"
    );
    assert!(!log.contains("invalid-utf8-line-marker"), "{log}");
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn session_drops_oversized_line_and_handles_next_response() -> anyhow::Result<()> {
    let (harness, mut ws, session) = start_switch_session("oversized_line").await?;
    let id = session["id"].as_str().context("session id")?.to_owned();
    prompt_fake_session(&mut ws, &id).await?;
    let (_, seen) = tokio::time::timeout(
        Duration::from_secs(10),
        wait_for_event(&mut ws, |ev| {
            ev["session_id"] == id
                && ev["event"]["kind"] == "turn_completed"
                && ev["event"]["stop_reason"] == "end_turn"
        }),
    )
    .await??;
    assert!(
        !seen.iter().any(|ev| {
            ev["event"]["text"]
                .as_str()
                .is_some_and(|text| text.contains("oversized-marker"))
        }),
        "oversized line reached the Session"
    );
    assert!(
        seen.iter().any(|ev| {
            ev["event"]["kind"] == "agent_message_chunk" && ev["event"]["text"] == "echo:check"
        }),
        "{seen:?}"
    );
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn session_oversized_request_gets_error_reply() -> anyhow::Result<()> {
    let (harness, mut ws, session) = start_switch_session("oversized_request").await?;
    let id = session["id"].as_str().context("session id")?.to_owned();
    prompt_fake_session(&mut ws, &id).await?;
    let (_, seen) = tokio::time::timeout(
        Duration::from_secs(10),
        wait_for_event(&mut ws, |ev| {
            ev["session_id"] == id
                && ev["event"]["kind"] == "turn_completed"
                && ev["event"]["stop_reason"] == "end_turn"
        }),
    )
    .await??;
    assert!(
        seen.iter().any(|ev| {
            ev["event"]["kind"] == "agent_message_chunk"
                && ev["event"]["text"] == "oversized-reply:-32600"
        }),
        "{seen:?}"
    );
    assert!(
        !seen.iter().any(|ev| {
            ev["event"]["kind"] == "state_changed" && ev["event"]["state"] == "needs_you"
        }),
        "oversized request was delivered to the Session: {seen:?}"
    );
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn session_oversized_response_errors_pending_prompt() -> anyhow::Result<()> {
    let (harness, mut ws, session) = start_switch_session("oversized_response").await?;
    let id = session["id"].as_str().context("session id")?.to_owned();
    prompt_fake_session(&mut ws, &id).await?;
    let (event, _) = tokio::time::timeout(
        Duration::from_secs(10),
        wait_for_event(&mut ws, |ev| {
            ev["session_id"] == id
                && ev["event"]["kind"] == "state_changed"
                && ev["event"]["state"] == "error"
        }),
    )
    .await??;
    let error = event["event"]["error"]
        .as_str()
        .context("error state message")?;
    assert!(error.contains("byte limit"), "{error}");
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn session_oversized_unknown_response_errors_prompt_and_closes_connection()
-> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let pid_path = tmp.path().join("agent.pid");
    let (harness, mut ws, session) = start_fake_with_args(
        "oversized_response_unknown",
        vec!["--pid-file".to_owned(), pid_path.display().to_string()],
    )
    .await?;
    let id = session["id"].as_str().context("session id")?.to_owned();
    let pid = wait_agent_pid(&pid_path).await?;
    prompt_fake_session(&mut ws, &id).await?;
    let (event, seen) = tokio::time::timeout(
        Duration::from_secs(10),
        wait_for_event(&mut ws, |ev| {
            ev["session_id"] == id
                && ev["event"]["kind"] == "state_changed"
                && ev["event"]["state"] == "error"
                && ev["event"]["reason"] == "agent_exited"
        }),
    )
    .await??;
    let error = event["event"]["error"]
        .as_str()
        .context("error state message")?;
    assert!(error.contains("agent exited"), "{error}");
    assert!(
        !seen
            .iter()
            .any(|ev| ev["event"]["kind"] == "turn_completed"),
        "{seen:?}"
    );
    assert!(
        !process_alive(pid)?,
        "connection did not close the agent process {pid}"
    );
    harness.handle.shutdown().await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn session_stops_live_process_after_stdout_closes() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let pid_path = tmp.path().join("agent.pid");
    let (harness, mut ws, session) = start_fake_with_args(
        "close_stdout",
        vec!["--pid-file".to_owned(), pid_path.display().to_string()],
    )
    .await?;
    let id = session["id"].as_str().context("session id")?.to_owned();
    let pid = wait_agent_pid(&pid_path).await?;
    prompt_fake_session(&mut ws, &id).await?;
    let (event, _) = tokio::time::timeout(
        Duration::from_secs(10),
        wait_for_event(&mut ws, |ev| {
            ev["session_id"] == id
                && ev["event"]["kind"] == "state_changed"
                && ev["event"]["state"] == "error"
        }),
    )
    .await??;
    let error = event["event"]["error"]
        .as_str()
        .context("error state message")?;
    assert!(error.contains("agent exited"), "{error}");
    assert!(!process_alive(pid)?, "harness process {pid} survived");
    harness.handle.shutdown().await;
    Ok(())
}

async fn check_agent_exit(scenario: &str) -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    register_fake_harness(&harness.handle, scenario, None, Vec::new());

    let repo_dir = harness.tmp.path().join("crash-repo");
    init_git_repo(&repo_dir)?;

    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let ws_added = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({ "path": repo_dir })),
    )
    .await?;
    let workspace_id = ws_added["result"]["workspace"]["id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("ws id"))?
        .to_owned();

    let created = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_CREATE,
        Some(json!({ "workspace_id": workspace_id, "harness": "fake" })),
    )
    .await?;
    let session_id = created["result"]["session"]["id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("session id"))?
        .to_owned();

    send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({ "session_id": session_id, "text": "boom" })),
    )
    .await?;

    let (err_ev, _) = wait_for_event(&mut ws, |ev| {
        ev["session_id"] == session_id
            && ev["event"]["kind"] == "state_changed"
            && ev["event"]["state"] == "error"
    })
    .await?;
    let err_msg = err_ev["event"]["error"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("error state message"))?;
    if scenario == "clean_exit" {
        assert!(!err_msg.contains("clean diagnostic"));
        harness.handle.shutdown().await;
        return Ok(());
    }
    assert!(
        err_msg.ends_with("\n[redacted]\n[redacted]\nconnection refused\\u{1b}"),
        "{err_msg}"
    );
    assert!(!err_msg.contains("discarded suffix"));
    assert!(!err_msg.contains("fake-env-secret-value"));
    assert!(!err_msg.contains("synthetic123456789"));
    assert!(
        err_msg.contains("42"),
        "expected exit status 42 in error message, got: {err_msg}"
    );

    let got = send_rpc(
        &mut ws,
        5,
        METHOD_SESSION_GET,
        Some(json!({ "session_id": session_id })),
    )
    .await?;
    assert_eq!(got["result"]["session"]["state"], "error");
    assert_eq!(got["result"]["session"]["error"], err_msg);
    assert!(
        got["result"]["session"]["error"]
            .as_str()
            .unwrap_or("")
            .contains("42")
    );

    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn session_store_persists_across_daemon_restart_and_normalizes_state() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    register_fake_harness(&harness.handle, "echo", None, Vec::new());

    let repo_dir = harness.tmp.path().join("persist-repo");
    init_git_repo(&repo_dir)?;

    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let ws_added = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({ "path": repo_dir })),
    )
    .await?;
    let workspace_id = ws_added["result"]["workspace"]["id"]
        .as_str()
        .expect("ws id")
        .to_owned();

    // Session 1: completes normally -> idle
    let s1 = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_CREATE,
        Some(json!({ "workspace_id": workspace_id, "harness": "fake", "title": "Normal" })),
    )
    .await?;
    let s1_id = s1["result"]["session"]["id"]
        .as_str()
        .expect("s1 id")
        .to_owned();
    send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({ "session_id": s1_id, "text": "hi" })),
    )
    .await?;
    wait_for_event(&mut ws, |ev| {
        ev["session_id"] == s1_id
            && ev["event"]["kind"] == "state_changed"
            && ev["event"]["state"] == "idle"
            && ev["seq"].as_u64().unwrap_or(0) > 1
    })
    .await?;

    // Session 2: crashes -> error
    register_fake_harness(&harness.handle, "crash", None, Vec::new());
    let s2 = send_rpc(
        &mut ws,
        5,
        METHOD_SESSION_CREATE,
        Some(json!({ "workspace_id": workspace_id, "harness": "fake", "title": "Crashed" })),
    )
    .await?;
    let s2_id = s2["result"]["session"]["id"]
        .as_str()
        .expect("s2 id")
        .to_owned();
    send_rpc(
        &mut ws,
        6,
        METHOD_SESSION_PROMPT,
        Some(json!({ "session_id": s2_id, "text": "boom" })),
    )
    .await?;
    wait_for_event(&mut ws, |ev| {
        ev["session_id"] == s2_id
            && ev["event"]["kind"] == "state_changed"
            && ev["event"]["state"] == "error"
    })
    .await?;

    // Verify metadata and event logs live in Daemon data_dir, outside .zaino Store.
    let data_sessions = harness.tmp.path().join("data").join("sessions");
    assert!(data_sessions.join(&s1_id).join("meta.json").is_file());
    assert!(data_sessions.join(&s1_id).join("events.jsonl").is_file());
    assert!(!harness.tmp.path().join(".zaino").join("sessions").exists());

    // Restart Daemon.
    drop(ws);
    let harness = harness.restart().await?;
    let mut ws2 = harness.connect().await?;
    initialize_v3(&mut ws2, 10).await?;

    let workspaces = send_rpc(&mut ws2, 11, METHOD_WORKSPACE_LIST, None).await?;
    assert_eq!(
        workspaces["result"]["workspaces"]
            .as_array()
            .expect("workspaces")
            .len(),
        1
    );

    let sessions = send_rpc(&mut ws2, 12, METHOD_SESSION_LIST, Some(json!({}))).await?;
    let list = sessions["result"]["sessions"].as_array().expect("sessions");
    assert_eq!(list.len(), 2);
    let loaded_s1 = list.iter().find(|s| s["id"] == s1_id).expect("s1 loaded");
    let loaded_s2 = list.iter().find(|s| s["id"] == s2_id).expect("s2 loaded");
    assert_eq!(loaded_s1["state"], "idle");
    assert_eq!(loaded_s2["state"], "error");

    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn session_store_drops_torn_last_log_line_on_load() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    register_fake_harness(&harness.handle, "echo", None, Vec::new());

    let repo_dir = harness.tmp.path().join("torn-repo");
    init_git_repo(&repo_dir)?;

    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let ws_added = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({ "path": repo_dir })),
    )
    .await?;
    let workspace_id = ws_added["result"]["workspace"]["id"]
        .as_str()
        .expect("ws id")
        .to_owned();

    let created = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_CREATE,
        Some(json!({ "workspace_id": workspace_id, "harness": "fake" })),
    )
    .await?;
    let session_id = created["result"]["session"]["id"]
        .as_str()
        .expect("session id")
        .to_owned();
    send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({ "session_id": session_id, "text": "hello" })),
    )
    .await?;
    let (done_ev, _) = wait_for_event(&mut ws, |ev| {
        ev["session_id"] == session_id
            && ev["event"]["kind"] == "state_changed"
            && ev["event"]["state"] == "idle"
            && ev["seq"].as_u64().unwrap_or(0) > 1
    })
    .await?;
    let valid_latest_seq = done_ev["seq"].as_u64().expect("seq");

    drop(ws);
    let tmp_dir = harness.tmp;
    harness.handle.shutdown().await;

    // Append a torn (truncated) last line to events.jsonl.
    let log_path = tmp_dir
        .path()
        .join("data")
        .join("sessions")
        .join(&session_id)
        .join("events.jsonl");
    {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new().append(true).open(&log_path)?;
        file.write_all(b"{\"session_id\":\"sess-1\",\"seq\":999,\"broken")?;
    }

    let harness2 = SessionTestHarness::start_in(tmp_dir, false).await?;
    let mut ws2 = harness2.connect().await?;
    initialize_v3(&mut ws2, 10).await?;

    let sub = send_rpc(
        &mut ws2,
        11,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({ "session_id": session_id })),
    )
    .await?;
    assert!(sub["error"].is_null(), "subscribe failed: {sub}");
    assert_eq!(sub["result"]["latest_seq"], valid_latest_seq);
    let events = sub["result"]["events"].as_array().expect("events");
    assert_eq!(
        events.last().and_then(|e| e["seq"].as_u64()),
        Some(valid_latest_seq)
    );

    harness2.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn session_reattach_two_clients_has_no_gap_and_no_duplicate() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    register_fake_harness(&harness.handle, "multi_chunk", None, Vec::new());

    let repo_dir = harness.tmp.path().join("reattach-repo");
    init_git_repo(&repo_dir)?;

    let mut ws1 = harness.connect().await?;
    initialize_v3(&mut ws1, 1).await?;
    let ws_added = send_rpc(
        &mut ws1,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({ "path": repo_dir })),
    )
    .await?;
    let workspace_id = ws_added["result"]["workspace"]["id"]
        .as_str()
        .expect("ws id")
        .to_owned();

    let created = send_rpc(
        &mut ws1,
        3,
        METHOD_SESSION_CREATE,
        Some(json!({ "workspace_id": workspace_id, "harness": "fake" })),
    )
    .await?;
    let session_id = created["result"]["session"]["id"]
        .as_str()
        .expect("session id")
        .to_owned();

    // Drain initial event (seq 1).
    let (ev1, _) = wait_for_event(&mut ws1, |ev| ev["session_id"] == session_id).await?;
    let mut client1_events = vec![ev1];

    // Start multi_chunk prompt.
    send_rpc(
        &mut ws1,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({ "session_id": session_id, "text": "stream" })),
    )
    .await?;

    // Client 1 reads until seq 5 (partway through chunks).
    while client1_events
        .last()
        .and_then(|e| e["seq"].as_u64())
        .unwrap_or(0)
        < 5
    {
        let ev = next_session_event(&mut ws1).await?;
        if ev["session_id"] == session_id {
            client1_events.push(ev);
        }
    }
    let client2_start_after = client1_events
        .last()
        .and_then(|e| e["seq"].as_u64())
        .expect("last seq");

    // Client 2 connects and subscribes after `client2_start_after` while turn is still streaming.
    let mut ws2 = harness.connect().await?;
    initialize_v3(&mut ws2, 10).await?;

    // Send subscribe and buffer any live notifications that arrive before the RPC response.
    let sub_req = json!({
        "jsonrpc": "2.0",
        "id": 11,
        "method": METHOD_SESSION_SUBSCRIBE,
        "params": {
            "session_id": session_id,
            "after_seq": client2_start_after
        }
    });
    ws2.send(Message::Text(sub_req.to_string().into())).await?;

    let mut client2_live_buffer = Vec::new();
    let sub_resp = loop {
        let msg = tokio::time::timeout(WATCHDOG, ws2.next())
            .await?
            .ok_or_else(|| anyhow::anyhow!("ws2 closed"))??;
        if let Message::Text(text) = msg {
            let val: Value = serde_json::from_str(&text)?;
            if val.get("id").and_then(Value::as_i64) == Some(11) {
                break val;
            }
            if val.get("method").and_then(Value::as_str) == Some(NOTIFY_SESSION_EVENT) {
                client2_live_buffer.push(val["params"].clone());
            }
        }
    };

    let snapshot_latest_seq = sub_resp["result"]["latest_seq"]
        .as_u64()
        .expect("latest_seq");
    let mut client2_seqs: Vec<u64> = (1..=client2_start_after).collect();
    for ev in sub_resp["result"]["events"].as_array().expect("replayed") {
        client2_seqs.push(ev["seq"].as_u64().expect("seq"));
    }
    for ev in client2_live_buffer {
        let seq = ev["seq"].as_u64().expect("seq");
        if seq > snapshot_latest_seq {
            client2_seqs.push(seq);
        }
    }

    // Both clients read until turn completes (Idle).
    let (_, rest1) = wait_for_event(&mut ws1, |ev| {
        ev["session_id"] == session_id
            && ev["event"]["kind"] == "state_changed"
            && ev["event"]["state"] == "idle"
    })
    .await?;
    client1_events.extend(rest1);

    if client2_seqs.last().copied().unwrap_or(0)
        < client1_events
            .last()
            .and_then(|e| e["seq"].as_u64())
            .unwrap_or(0)
    {
        let (_, rest2) = wait_for_event(&mut ws2, |ev| {
            ev["session_id"] == session_id
                && ev["event"]["kind"] == "state_changed"
                && ev["event"]["state"] == "idle"
        })
        .await?;
        for ev in rest2 {
            let seq = ev["seq"].as_u64().expect("seq");
            if seq > snapshot_latest_seq {
                client2_seqs.push(seq);
            }
        }
    }

    let client1_seqs: Vec<u64> = client1_events
        .iter()
        .map(|e| e["seq"].as_u64().expect("seq"))
        .collect();
    let expected: Vec<u64> = (1..=client1_seqs.len() as u64).collect();
    assert_eq!(client1_seqs, expected, "client 1 had gap or duplicate");
    assert_eq!(client2_seqs, expected, "client 2 had gap or duplicate");

    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn session_after_restart_uses_session_load_or_marks_read_only() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    register_fake_harness(&harness.handle, "echo", None, Vec::new());

    let repo_dir = harness.tmp.path().join("resume-repo");
    init_git_repo(&repo_dir)?;

    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let ws_added = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({ "path": repo_dir })),
    )
    .await?;
    let workspace_id = ws_added["result"]["workspace"]["id"]
        .as_str()
        .expect("ws id")
        .to_owned();

    // Session 1: supports session/load
    let s1 = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_CREATE,
        Some(json!({ "workspace_id": workspace_id, "harness": "fake" })),
    )
    .await?;
    let s1_id = s1["result"]["session"]["id"]
        .as_str()
        .expect("s1 id")
        .to_owned();

    send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({ "session_id": s1_id, "text": "original" })),
    )
    .await?;
    wait_for_event(&mut ws, |ev| {
        ev["session_id"] == s1_id
            && ev["event"]["kind"] == "state_changed"
            && ev["event"]["state"] == "idle"
    })
    .await?;

    // Session 2: does not support session/load
    register_fake_harness(&harness.handle, "no_load_session", None, Vec::new());
    let s2 = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_CREATE,
        Some(json!({ "workspace_id": workspace_id, "harness": "fake" })),
    )
    .await?;
    let s2_id = s2["result"]["session"]["id"]
        .as_str()
        .expect("s2 id")
        .to_owned();

    drop(ws);
    let harness = harness.restart().await?;
    let mut ws2 = harness.connect().await?;
    initialize_v3(&mut ws2, 10).await?;

    // send_rpc skips notifications before the response. Observe the entire resume
    // on a separate connection so an early duplicate cannot escape the assertion.
    let mut observer = harness.connect().await?;
    initialize_v3(&mut observer, 1).await?;
    let history = send_rpc(
        &mut observer,
        2,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({ "session_id": s1_id, "after_seq": 0 })),
    )
    .await?;
    let stored: Vec<_> = history["result"]["events"]
        .as_array()
        .expect("stored events")
        .iter()
        .filter_map(|ev| ev["event"]["text"].as_str())
        .collect();
    assert_eq!(stored, ["original", "echo:original"]);

    // Path 1: agent advertises loadSession: true -> session/load succeeds and prompt runs.
    register_fake_harness(&harness.handle, "replay_on_load", None, Vec::new());
    let resumed = send_rpc(
        &mut ws2,
        11,
        METHOD_SESSION_PROMPT,
        Some(json!({ "session_id": s1_id, "text": "resumed" })),
    )
    .await?;
    assert!(
        resumed["error"].is_null(),
        "resume prompt failed: {resumed}"
    );
    let (_, after_resume) = wait_for_event(&mut observer, |ev| {
        ev["session_id"] == s1_id
            && ev["event"]["kind"] == "state_changed"
            && ev["event"]["state"] == "idle"
    })
    .await?;
    let updates: Vec<_> = after_resume
        .iter()
        .filter(|ev| ev["session_id"] == s1_id)
        .filter_map(|ev| ev["event"]["text"].as_str())
        .collect();
    assert_eq!(updates, ["resumed", "echo:resumed"]);
    assert!(after_resume.iter().any(|ev| {
        ev["event"]["kind"] == "agent_message_chunk" && ev["event"]["text"] == "echo:resumed"
    }));

    let replay = send_rpc(
        &mut ws2,
        13,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({ "session_id": s1_id, "after_seq": 0 })),
    )
    .await?;
    let messages: Vec<_> = replay["result"]["events"]
        .as_array()
        .expect("replayed events")
        .iter()
        .filter_map(|ev| ev["event"]["text"].as_str())
        .collect();
    assert_eq!(
        messages,
        ["original", "echo:original", "resumed", "echo:resumed"]
    );

    // Path 2: agent advertises loadSession: false -> read-only with reason.
    register_fake_harness(&harness.handle, "no_load_session", None, Vec::new());
    let refused = send_rpc(
        &mut ws2,
        12,
        METHOD_SESSION_PROMPT,
        Some(json!({ "session_id": s2_id, "text": "cannot resume" })),
    )
    .await?;
    assert_eq!(refused["error"]["code"], DOMAIN_ERROR);
    let err_msg = refused["error"]["message"].as_str().expect("error msg");
    assert!(
        err_msg.contains("session/load"),
        "expected session/load reason, got: {err_msg}"
    );

    let got_s2 = send_rpc(
        &mut ws2,
        13,
        METHOD_SESSION_GET,
        Some(json!({ "session_id": s2_id })),
    )
    .await?;
    assert_eq!(got_s2["result"]["session"]["read_only"], true);
    assert!(
        got_s2["result"]["session"]["read_only_reason"]
            .as_str()
            .unwrap_or("")
            .contains("session/load")
    );

    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn archived_session_list_keeps_search_metadata() -> anyhow::Result<()> {
    let (harness, mut ws, session) = start_switch_session("config_options").await?;
    let archived = send_rpc(
        &mut ws,
        4,
        "session.archive",
        Some(json!({"session_id": session["id"]})),
    )
    .await?;
    assert!(archived["error"].is_null(), "{archived}");
    let list = send_rpc(
        &mut ws,
        5,
        "session.list",
        Some(json!({"include_archived": true})),
    )
    .await?;
    let row = &list["result"]["sessions"][0];
    assert_eq!(row["archived"], true);
    assert_eq!(row["branch"], "main");
    assert_eq!(row["project"], "repo");
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn session_list_retains_model_catalog_after_archive() -> anyhow::Result<()> {
    let (harness, mut ws, session) = start_switch_session("config_options").await?;
    let archived = send_rpc(
        &mut ws,
        4,
        "session.archive",
        Some(json!({"session_id": session["id"]})),
    )
    .await?;
    assert!(archived["error"].is_null(), "{archived}");
    let list = send_rpc(&mut ws, 5, "session.list", Some(json!({}))).await?;
    assert_eq!(
        list["result"]["model_catalogs"][session["harness"].as_str().unwrap()],
        json!(["fast", "deep"]),
        "{list}"
    );
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn session_switches_model_advertised_as_config_option() -> anyhow::Result<()> {
    let (harness, mut ws, session) = start_switch_session("config_options").await?;
    assert_eq!(session["model"]["current_id"], "fast");
    assert!(session["mode"].is_null());
    let reply = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_SET_MODEL,
        Some(json!({"session_id": session["id"], "model_id": "deep"})),
    )
    .await?;
    assert_eq!(
        reply["result"]["session"]["model"]["current_id"], "deep",
        "{reply}"
    );
    harness.handle.shutdown().await;
    Ok(())
}

async fn start_switch_session(
    scenario: &str,
) -> anyhow::Result<(SessionTestHarness, WsClient, Value)> {
    start_switch_in(SessionTestHarness::start().await?, scenario).await
}

async fn start_switch_in(
    harness: SessionTestHarness,
    scenario: &str,
) -> anyhow::Result<(SessionTestHarness, WsClient, Value)> {
    register_fake_harness(&harness.handle, scenario, None, Vec::new());
    let repo_dir = harness.tmp.path().join("repo");
    init_git_repo(&repo_dir)?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let added = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": repo_dir})),
    )
    .await?;
    let created = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_CREATE,
        Some(json!({"workspace_id": added["result"]["workspace"]["id"], "harness": "fake"})),
    )
    .await?;
    assert!(created["error"].is_null(), "{created}");
    Ok((harness, ws, created["result"]["session"].clone()))
}

#[tokio::test]
async fn session_switches_advertised_model_and_mode() -> anyhow::Result<()> {
    let (harness, mut ws, session) = start_switch_session("model_mode").await?;
    let id = &session["id"];
    assert_eq!(session["model"]["current_id"], "fast");
    assert_eq!(session["mode"]["current_id"], "default");
    assert_eq!(session["model"]["available"][1]["id"], "deep");
    assert_eq!(session["mode"]["available"][1]["id"], "plan");
    let mut listener = harness.connect().await?;
    initialize_v3(&mut listener, 1).await?;
    let subscribed = send_rpc(
        &mut listener,
        2,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({"session_id": id, "after_seq": session["latest_seq"]})),
    )
    .await?;
    assert!(subscribed["error"].is_null(), "{subscribed}");
    let model = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_SET_MODEL,
        Some(json!({"session_id": id, "model_id": "deep"})),
    )
    .await?;
    assert_eq!(
        model["result"]["session"]["model"]["current_id"], "deep",
        "{model}"
    );
    let mode = send_rpc(
        &mut ws,
        5,
        METHOD_SESSION_SET_MODE,
        Some(json!({"session_id": id, "mode_id": "plan"})),
    )
    .await?;
    assert_eq!(
        mode["result"]["session"]["mode"]["current_id"], "plan",
        "{mode}"
    );
    let (model, _) = wait_for_event(&mut listener, |event| {
        event["event"]["kind"] == "model_mode_changed"
    })
    .await?;
    let (mode, _) = wait_for_event(&mut listener, |event| {
        event["event"]["kind"] == "model_mode_changed"
    })
    .await?;
    assert_eq!(model["event"]["model"]["current_id"], "deep");
    assert_eq!(mode["event"]["mode"]["current_id"], "plan");
    assert_eq!(
        mode["seq"].as_u64(),
        model["seq"].as_u64().map(|seq| seq + 1)
    );
    for (request, requested, reason) in [
        (6, "unknown", "did not advertise"),
        (7, "unavailable", "selection rejected by fake agent"),
    ] {
        let reply = send_rpc(
            &mut ws,
            request,
            METHOD_SESSION_SET_MODEL,
            Some(json!({"session_id": id, "model_id": requested})),
        )
        .await?;
        assert_eq!(reply["error"]["code"], DOMAIN_ERROR);
        assert!(
            reply["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains(reason),
            "{reply}"
        );
    }
    let persisted = harness.restart().await?;
    let mut ws = persisted.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let reply = send_rpc(
        &mut ws,
        2,
        METHOD_SESSION_GET,
        Some(json!({"session_id": id})),
    )
    .await?;
    let stored = &reply["result"]["session"];
    assert_eq!(stored["latest_seq"], mode["seq"]);
    assert_eq!(
        stored["model"],
        json!({"current_id": "deep", "current_name": "Deep", "available": []})
    );
    assert_eq!(
        stored["mode"],
        json!({"current_id": "plan", "current_name": "Plan", "available": []})
    );
    let subscription = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({"session_id": id, "after_seq": model["seq"]})),
    )
    .await?;
    assert_eq!(subscription["result"]["events"], json!([mode]));
    persisted.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn resumed_session_reapplies_stored_model_and_mode() -> anyhow::Result<()> {
    let (harness, mut ws, session) = start_switch_session("model_mode").await?;
    let id = session["id"].as_str().context("session id")?.to_owned();
    let model = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_SET_MODEL,
        Some(json!({"session_id": id, "model_id": "deep"})),
    )
    .await?;
    assert_eq!(
        model["result"]["session"]["model"]["current_id"], "deep",
        "{model}"
    );
    let mode = send_rpc(
        &mut ws,
        5,
        METHOD_SESSION_SET_MODE,
        Some(json!({"session_id": id, "mode_id": "plan"})),
    )
    .await?;
    assert_eq!(
        mode["result"]["session"]["mode"]["current_id"], "plan",
        "{mode}"
    );
    drop(ws);

    let harness = harness.restart().await?;
    register_fake_harness(&harness.handle, "model_mode", None, Vec::new());
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let prompt = send_rpc(
        &mut ws,
        2,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": id, "text": "resumed"})),
    )
    .await?;
    assert!(prompt["error"].is_null(), "{prompt}");
    assert_eq!(
        prompt["result"]["session"]["model"]["current_id"], "deep",
        "{prompt}"
    );
    assert_eq!(
        prompt["result"]["session"]["mode"]["current_id"], "plan",
        "{prompt}"
    );
    wait_for_event(&mut ws, |event| {
        event["session_id"] == id.as_str()
            && event["event"]["kind"] == "agent_message_chunk"
            && event["event"]["text"] == "echo:resumed model=deep mode=plan"
    })
    .await?;
    let replay = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({"session_id": id, "after_seq": 0})),
    )
    .await?;
    let events = replay["result"]["events"].as_array().context("events")?;
    assert!(
        events.iter().any(|event| {
            event["event"]["kind"] == "model_mode_changed"
                && event["event"]["model"]["current_id"] == "deep"
                && event["event"]["mode"]["current_id"] == "plan"
                && event["event"]["model"]["available"]
                    .as_array()
                    .is_some_and(|available| !available.is_empty())
        }),
        "missing restored model and mode advertisement: {replay}"
    );
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn model_catalog_preserves_unknown_fields() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    let path = harness.tmp.path().join("data/model-catalog.json");
    let file = json!({"catalogs":{"other":["custom"]}, "future":{"enabled":true}});
    std::fs::write(&path, file.to_string())?;
    let (harness, _ws, _) = start_switch_in(harness.restart().await?, "config_options").await?;
    let saved: Value = serde_json::from_slice(&std::fs::read(path)?)?;
    assert_eq!(saved["future"], file["future"]);
    assert_eq!(saved["catalogs"]["other"], json!(["custom"]));
    assert_eq!(saved["catalogs"]["fake"], json!(["fast", "deep"]));
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn model_catalog_ignores_invalid_and_oversized_files() -> anyhow::Result<()> {
    let mut harness = SessionTestHarness::start().await?;
    let path = harness.tmp.path().join("data/model-catalog.json");
    let oversized = json!({"catalogs":{"fake":["old"]}, "padding":"x".repeat(256 * 1024)});
    for bytes in ["{".to_owned(), oversized.to_string()] {
        std::fs::write(&path, &bytes)?;
        harness = harness.restart().await?;
        let mut ws = harness.connect().await?;
        initialize_v3(&mut ws, 1).await?;
        let list = send_rpc(&mut ws, 2, METHOD_SESSION_LIST, Some(json!({}))).await?;
        assert!(list["result"]["sessions"].is_array());
        assert!(list["result"]["model_catalogs"].is_null());
        assert_eq!(std::fs::read_to_string(&path)?, bytes);
    }
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn restarted_daemon_keeps_model_catalog_without_a_live_session() -> anyhow::Result<()> {
    let (harness, ws, _) = start_switch_session("config_options").await?;
    drop(ws);
    let harness = harness.restart().await?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let list = send_rpc(&mut ws, 2, METHOD_SESSION_LIST, Some(json!({}))).await?;
    assert_eq!(
        list["result"]["model_catalogs"]["fake"],
        json!(["fast", "deep"])
    );
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn restarted_daemon_keeps_selection_names_without_available_list() -> anyhow::Result<()> {
    let (harness, mut ws, session) = start_switch_session("model_mode").await?;
    let id = session["id"].as_str().context("session id")?.to_owned();
    let model = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_SET_MODEL,
        Some(json!({"session_id": id, "model_id": "deep"})),
    )
    .await?;
    assert_eq!(model["result"]["session"]["model"]["current_id"], "deep");
    let mode = send_rpc(
        &mut ws,
        5,
        METHOD_SESSION_SET_MODE,
        Some(json!({"session_id": id, "mode_id": "plan"})),
    )
    .await?;
    assert_eq!(mode["result"]["session"]["mode"]["current_id"], "plan");
    drop(ws);

    let harness = harness.restart().await?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let fetched = send_rpc(
        &mut ws,
        2,
        METHOD_SESSION_GET,
        Some(json!({"session_id": id})),
    )
    .await?;
    assert!(fetched["error"].is_null(), "{fetched}");
    let restarted = &fetched["result"]["session"];
    assert_eq!(restarted["model"]["current_id"], "deep", "{restarted}");
    assert_eq!(restarted["model"]["current_name"], "Deep", "{restarted}");
    assert_eq!(restarted["model"]["available"], json!([]), "{restarted}");
    assert_eq!(restarted["mode"]["current_id"], "plan", "{restarted}");
    assert_eq!(restarted["mode"]["current_name"], "Plan", "{restarted}");
    assert_eq!(restarted["mode"]["available"], json!([]), "{restarted}");
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn resumed_session_reapplies_model_advertised_as_config_option() -> anyhow::Result<()> {
    let (harness, mut ws, session) = start_switch_session("config_options").await?;
    let id = session["id"].as_str().context("session id")?.to_owned();
    let model = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_SET_MODEL,
        Some(json!({"session_id": id, "model_id": "deep"})),
    )
    .await?;
    assert_eq!(
        model["result"]["session"]["model"]["current_id"], "deep",
        "{model}"
    );
    drop(ws);

    let harness = harness.restart().await?;
    register_fake_harness(&harness.handle, "config_options", None, Vec::new());
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let prompt = send_rpc(
        &mut ws,
        2,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": id, "text": "resumed"})),
    )
    .await?;
    assert!(prompt["error"].is_null(), "{prompt}");
    assert_eq!(
        prompt["result"]["session"]["model"]["current_id"], "deep",
        "{prompt}"
    );
    wait_for_event(&mut ws, |event| {
        event["session_id"] == id.as_str()
            && event["event"]["kind"] == "agent_message_chunk"
            && event["event"]["text"] == "echo:resumed model=deep"
    })
    .await?;
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn resumed_session_falls_back_when_stored_model_is_unavailable() -> anyhow::Result<()> {
    let (harness, mut ws, session) = start_switch_session("model_mode").await?;
    let id = session["id"].as_str().context("session id")?.to_owned();
    let model = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_SET_MODEL,
        Some(json!({"session_id": id, "model_id": "deep"})),
    )
    .await?;
    assert_eq!(
        model["result"]["session"]["model"]["current_id"], "deep",
        "{model}"
    );
    drop(ws);

    let harness = harness.restart().await?;
    register_fake_harness(&harness.handle, "fast_only_resume", None, Vec::new());
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let prompt = send_rpc(
        &mut ws,
        2,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": id, "text": "resumed"})),
    )
    .await?;
    assert!(prompt["error"].is_null(), "{prompt}");
    assert_eq!(
        prompt["result"]["session"]["model"]["current_id"], "fast",
        "{prompt}"
    );
    wait_for_event(&mut ws, |event| {
        event["session_id"] == id.as_str()
            && event["event"]["kind"] == "agent_message_chunk"
            && event["event"]["text"] == "echo:resumed model=fast"
    })
    .await?;
    let replay = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({"session_id": id, "after_seq": 0})),
    )
    .await?;
    let events = replay["result"]["events"].as_array().context("events")?;
    assert!(
        events.iter().any(|event| {
            event["event"]["kind"] == "agent_update"
                && event["event"]["update"]["sessionUpdate"] == "warning"
                && event["event"]["update"]["message"]
                    .as_str()
                    .is_some_and(|message| message.contains("deep") && message.contains("fast"))
        }),
        "missing unavailable-model warning: {replay}"
    );
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn resumed_session_without_advertised_selections_works_as_before() -> anyhow::Result<()> {
    let (harness, mut ws, session) = start_switch_session("model_mode").await?;
    let id = session["id"].as_str().context("session id")?.to_owned();
    let model = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_SET_MODEL,
        Some(json!({"session_id": id, "model_id": "deep"})),
    )
    .await?;
    assert_eq!(
        model["result"]["session"]["model"]["current_id"], "deep",
        "{model}"
    );
    drop(ws);

    let harness = harness.restart().await?;
    register_fake_harness(&harness.handle, "echo", None, Vec::new());
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let prompt = send_rpc(
        &mut ws,
        2,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": id, "text": "resumed"})),
    )
    .await?;
    assert!(prompt["error"].is_null(), "{prompt}");
    assert_eq!(
        prompt["result"]["session"]["model"]["current_id"], "deep",
        "{prompt}"
    );
    wait_for_event(&mut ws, |event| {
        event["session_id"] == id.as_str()
            && event["event"]["kind"] == "agent_message_chunk"
            && event["event"]["text"] == "echo:resumed"
    })
    .await?;
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn session_switches_only_when_harness_advertises_choices() -> anyhow::Result<()> {
    let (harness, mut ws, session) = start_switch_session("basic").await?;
    assert!(session["model"].is_null());
    assert!(session["mode"].is_null());
    for (request, method, params, kind) in [
        (
            4,
            METHOD_SESSION_SET_MODEL,
            json!({"session_id": session["id"], "model_id": "deep"}),
            "model",
        ),
        (
            5,
            METHOD_SESSION_SET_MODE,
            json!({"session_id": session["id"], "mode_id": "plan"}),
            "mode",
        ),
    ] {
        let reply = send_rpc(&mut ws, request, method, Some(params)).await?;
        assert_eq!(reply["error"]["code"], DOMAIN_ERROR);
        assert_eq!(
            reply["error"]["message"],
            format!("Harness did not advertise the requested {kind}")
        );
    }
    harness.handle.shutdown().await;
    Ok(())
}

#[path = "worktrees.rs"]
mod worktrees;

#[cfg(target_os = "linux")]
fn recorded_session_dir(home: &Path) -> anyhow::Result<std::path::PathBuf> {
    let launch: Value =
        serde_json::from_slice(&std::fs::read(home.join("repo/launch-record.json"))?)?;
    let dir = launch["argv"][5].as_str().context("Session config dir")?;
    Ok(std::path::PathBuf::from(dir))
}

#[cfg(target_os = "linux")]
async fn wait_until(mut done: impl FnMut() -> bool) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + WATCHDOG;
    while !done() {
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "condition not reached"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn failed_resume_final_pass() -> anyhow::Result<()> {
    let (harness, mut ws, params) = agy_fixture_with_args(
        env!("CARGO_BIN_EXE_fake-acp-agent"),
        &["--scenario", "refresh_then_fail"],
    )
    .await?;
    let token = agy_test_login(harness.tmp.path())?;
    let created = send_rpc(&mut ws, 3, METHOD_SESSION_CREATE, Some(params)).await?;
    let id = created["result"]["session"]["id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("create failed"))?;
    drop(ws);
    let harness = harness.restart().await?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let prompt = send_rpc(
        &mut ws,
        2,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id":id,"text":"resume"})),
    )
    .await?;
    assert!(!prompt["error"].is_null());
    assert_eq!(std::fs::read(token)?, br#"{"token":"synthetic-refreshed"}"#);
    harness.handle.shutdown().await;
    Ok(())
}

/// #172: the native CLI replaces the linked login file when it saves a refresh.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn agy_session_relays_a_replaced_login_and_restores_its_link() -> anyhow::Result<()> {
    let (harness, mut ws, params) = agy_fixture(env!("CARGO_BIN_EXE_fake-acp-agent")).await?;
    let home = harness.tmp.path().to_owned();
    let token = agy_test_login(&home)?;
    let created = send_rpc(&mut ws, 3, METHOD_SESSION_CREATE, Some(params.clone())).await?;
    let first = created["result"]["session"]["id"].clone();
    let first_dir = recorded_session_dir(&home)?;
    let created = send_rpc(&mut ws, 4, METHOD_SESSION_CREATE, Some(params)).await?;
    assert!(created["error"].is_null(), "create failed: {created}");
    let second_dir = recorded_session_dir(&home)?;
    let link = |dir: &Path| dir.join("antigravity-cli/antigravity-oauth-token");
    let is_link = |path: &Path| {
        std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
            && std::fs::read_link(path).is_ok_and(|target| target == token)
    };

    let prompt = send_rpc(
        &mut ws,
        5,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": first, "text": "replace_login"})),
    )
    .await?;
    assert!(prompt["error"].is_null(), "prompt failed: {prompt}");
    wait_until(|| {
        std::fs::read(&token).is_ok_and(|bytes| bytes == br#"{"token":"synthetic-refreshed"}"#)
            && is_link(&link(&first_dir))
    })
    .await?;
    assert!(is_link(&link(&second_dir)));
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            std::fs::metadata(&token)?.permissions().mode() & 0o777,
            0o600
        );
    }

    // A crash can leave a private copy in an idle Session. Startup drops it.
    drop(ws);
    let tmp = harness.tmp;
    harness.handle.shutdown().await;
    std::fs::remove_file(link(&second_dir))?;
    std::fs::write(link(&second_dir), br#"{"token":"synthetic-stale"}"#)?;
    let harness = SessionTestHarness::start_in(tmp, false).await?;
    assert!(is_link(&link(&second_dir)));
    assert_eq!(
        std::fs::read(&token)?,
        br#"{"token":"synthetic-refreshed"}"#
    );
    harness.handle.shutdown().await;
    Ok(())
}

#[cfg(windows)]
fn register_background_harness(handle: &ServeHandle, pid_path: &Path) {
    let args = vec![
        "--scenario".to_owned(),
        "background_child".to_owned(),
        "--background-pid".to_owned(),
        pid_path.display().to_string(),
    ];
    register_fake_harness(handle, "background_child", None, args);
}

#[cfg(windows)]
fn windows_process_exists(pid: u32) -> anyhow::Result<bool> {
    let output = Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .output()?;
    anyhow::ensure!(output.status.success(), "tasklist failed");
    let pid = pid.to_string();
    Ok(String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .any(|word| word == pid))
}

#[cfg(windows)]
async fn wait_for_windows_process_gone(pid: u32) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + WATCHDOG;
    while windows_process_exists(pid)? {
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "process {pid} is still alive after archive"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    Ok(())
}

#[cfg(windows)]
async fn read_background_pid(path: &Path) -> anyhow::Result<u32> {
    let deadline = tokio::time::Instant::now() + WATCHDOG;
    loop {
        match std::fs::read_to_string(path) {
            Ok(raw) => {
                if let Ok(pid) = raw.trim().parse::<u32>() {
                    return Ok(pid);
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {}",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[cfg(windows)]
struct BackgroundCleanup(Vec<u32>);

#[cfg(windows)]
impl Drop for BackgroundCleanup {
    fn drop(&mut self) {
        for pid in self.0.drain(..) {
            let _taskkill = Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .output();
        }
    }
}

#[cfg(windows)]
async fn start_background_session(
    harness: &SessionTestHarness,
    ws: &mut WsClient,
    workspace_id: &str,
    pid_path: &Path,
    request_id: i64,
) -> anyhow::Result<(String, u32)> {
    register_background_harness(&harness.handle, pid_path);
    let created = send_rpc(
        ws,
        request_id,
        METHOD_SESSION_CREATE,
        Some(json!({"workspace_id": workspace_id, "harness": "fake"})),
    )
    .await?;
    assert!(created["error"].is_null(), "create failed: {created}");
    let session_id = created["result"]["session"]["id"]
        .as_str()
        .context("session id")?
        .to_owned();
    wait_for_event(ws, |ev| {
        ev["session_id"].as_str() == Some(session_id.as_str())
            && ev["event"]["kind"] == "state_changed"
            && ev["event"]["state"] == "idle"
    })
    .await?;
    let prompted = send_rpc(
        ws,
        request_id + 1,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": &session_id, "text": "start background child"})),
    )
    .await?;
    assert!(prompted["error"].is_null(), "prompt failed: {prompted}");
    wait_for_event(ws, |ev| {
        ev["session_id"].as_str() == Some(session_id.as_str())
            && ev["event"]["kind"] == "state_changed"
            && ev["event"]["state"] == "idle"
    })
    .await?;
    let pid = read_background_pid(pid_path).await?;
    Ok((session_id, pid))
}

/// Closing the Session job stops the Harness's background grandchild, and leaves
/// another Session's Harness processes untouched.
#[cfg(windows)]
#[tokio::test]
async fn archive_kills_background_grandchild_without_affecting_other_sessions() -> anyhow::Result<()>
{
    let harness = SessionTestHarness::start().await?;
    let repo_dir = harness.tmp.path().join("repo");
    init_git_repo(&repo_dir)?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let added = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": repo_dir})),
    )
    .await?;
    assert!(added["error"].is_null(), "workspace add failed: {added}");
    let workspace_id = added["result"]["workspace"]["id"]
        .as_str()
        .expect("workspace id")
        .to_owned();

    let archived_pid_path = harness.tmp.path().join("archived-background.pid");
    let (session_to_archive, archived_grandchild) =
        start_background_session(&harness, &mut ws, &workspace_id, &archived_pid_path, 3).await?;
    let mut cleanup = BackgroundCleanup(vec![archived_grandchild]);
    assert!(
        windows_process_exists(archived_grandchild)?,
        "archived Session background grandchild must be running"
    );

    let surviving_pid_path = harness.tmp.path().join("surviving-background.pid");
    let (surviving_session, surviving_grandchild) =
        start_background_session(&harness, &mut ws, &workspace_id, &surviving_pid_path, 5).await?;
    cleanup.0.push(surviving_grandchild);
    assert!(
        windows_process_exists(surviving_grandchild)?,
        "surviving Session background grandchild must be running"
    );

    let archived = send_rpc(
        &mut ws,
        7,
        METHOD_SESSION_ARCHIVE,
        Some(json!({"session_id": session_to_archive})),
    )
    .await?;
    assert_eq!(archived["result"]["session"]["archived"], true);
    wait_for_windows_process_gone(archived_grandchild).await?;

    assert!(
        windows_process_exists(surviving_grandchild)?,
        "archiving one Session killed another Session's background process"
    );
    let second = send_rpc(
        &mut ws,
        8,
        METHOD_SESSION_GET,
        Some(json!({"session_id": &surviving_session})),
    )
    .await?;
    assert_eq!(second["result"]["session"]["archived"], false);
    assert_eq!(second["result"]["session"]["state"], "idle");

    let archived_second = send_rpc(
        &mut ws,
        9,
        METHOD_SESSION_ARCHIVE,
        Some(json!({"session_id": &surviving_session})),
    )
    .await?;
    assert_eq!(archived_second["result"]["session"]["archived"], true);
    wait_for_windows_process_gone(surviving_grandchild).await?;

    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn empty_prompt_id_is_invalid_and_records_no_prompt() -> anyhow::Result<()> {
    let (harness, mut ws, session) = start_switch_session("echo").await?;
    let id = session["id"].as_str().context("session id")?.to_owned();
    for (request_id, prompt_id) in [(4, ""), (5, " \t\n ")] {
        let rejected = send_rpc(
            &mut ws,
            request_id,
            METHOD_SESSION_PROMPT,
            Some(json!({"session_id": id, "text": "run", "prompt_id": prompt_id})),
        )
        .await?;
        assert_eq!(rejected["error"]["code"], INVALID_PARAMS, "{rejected}");
        assert!(
            rejected["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("prompt_id must not be empty")),
            "{rejected}"
        );
    }
    let history = send_rpc(
        &mut ws,
        6,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({"session_id": id, "after_seq": 0})),
    )
    .await?;
    assert!(history["error"].is_null(), "{history}");
    let events = history["result"]["events"].as_array().context("events")?;
    let prompts: Vec<_> = events
        .iter()
        .filter(|event| event["event"]["kind"] == "prompt_submitted")
        .collect();
    assert!(
        prompts.is_empty(),
        "invalid prompt_id recorded a prompt: {prompts:?}"
    );
    assert_eq!(
        history["result"]["latest_seq"], session["latest_seq"],
        "invalid prompt_id advanced the event log: {history}"
    );
    assert_eq!(
        events.len(),
        1,
        "invalid prompt_id recorded an event: {events:?}"
    );
    assert_eq!(events[0]["event"]["kind"], "state_changed", "{events:?}");
    assert_eq!(events[0]["event"]["reason"], "created", "{events:?}");
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn repeated_prompt_id_submits_one_turn() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    register_fake_harness(&harness.handle, "echo", None, Vec::new());

    let repo_dir = harness.tmp.path().join("prompt-id-repo");
    init_git_repo(&repo_dir)?;

    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let ws_added = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({ "path": repo_dir })),
    )
    .await?;
    let workspace_id = ws_added["result"]["workspace"]["id"]
        .as_str()
        .expect("ws id")
        .to_owned();

    let created = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_CREATE,
        Some(json!({ "workspace_id": workspace_id, "harness": "fake" })),
    )
    .await?;
    let session_id = created["result"]["session"]["id"]
        .as_str()
        .expect("session id")
        .to_owned();

    let prompt_id = "prompt-id-1";
    let first = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({
            "session_id": session_id,
            "text": "hello once",
            "prompt_id": prompt_id,
        })),
    )
    .await?;
    assert!(first.get("error").is_none(), "first prompt failed: {first}");
    wait_for_event(&mut ws, |ev| {
        ev["session_id"] == session_id
            && ev["event"]["kind"] == "state_changed"
            && ev["event"]["state"] == "idle"
    })
    .await?;

    // Repeat while the Session is still live.
    let second = send_rpc(
        &mut ws,
        5,
        METHOD_SESSION_PROMPT,
        Some(json!({
            "session_id": session_id,
            "text": "hello once",
            "prompt_id": prompt_id,
        })),
    )
    .await?;
    assert!(
        second.get("error").is_none(),
        "repeat prompt failed: {second}"
    );
    assert_eq!(second["result"]["session"]["state"], "idle");

    // Restart the Daemon and repeat the same prompt_id again.
    drop(ws);
    let harness = harness.restart().await?;
    register_fake_harness(&harness.handle, "echo", None, Vec::new());
    let mut ws2 = harness.connect().await?;
    initialize_v3(&mut ws2, 10).await?;

    let after_restart = send_rpc(
        &mut ws2,
        11,
        METHOD_SESSION_PROMPT,
        Some(json!({
            "session_id": session_id,
            "text": "hello once",
            "prompt_id": prompt_id,
        })),
    )
    .await?;
    assert!(
        after_restart.get("error").is_none(),
        "repeat after restart failed: {after_restart}"
    );
    assert_eq!(after_restart["result"]["session"]["state"], "idle");

    let history = send_rpc(
        &mut ws2,
        12,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({ "session_id": session_id, "after_seq": 0 })),
    )
    .await?;
    let prompts: Vec<_> = history["result"]["events"]
        .as_array()
        .expect("events")
        .iter()
        .filter(|ev| ev["event"]["kind"] == "prompt_submitted")
        .collect();
    assert_eq!(
        prompts.len(),
        1,
        "expected one prompt_submitted: {prompts:?}"
    );

    // A prompt without prompt_id still works for older Clients.
    let legacy = send_rpc(
        &mut ws2,
        13,
        METHOD_SESSION_PROMPT,
        Some(json!({
            "session_id": session_id,
            "text": "legacy prompt",
        })),
    )
    .await?;
    assert!(
        legacy.get("error").is_none(),
        "legacy prompt failed: {legacy}"
    );
    wait_for_event(&mut ws2, |ev| {
        ev["session_id"] == session_id
            && ev["event"]["kind"] == "state_changed"
            && ev["event"]["state"] == "idle"
    })
    .await?;

    let history2 = send_rpc(
        &mut ws2,
        14,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({ "session_id": session_id, "after_seq": 0 })),
    )
    .await?;
    let prompts2: Vec<_> = history2["result"]["events"]
        .as_array()
        .expect("events")
        .iter()
        .filter(|ev| ev["event"]["kind"] == "prompt_submitted")
        .collect();
    assert_eq!(
        prompts2.len(),
        2,
        "expected two prompt_submitted: {prompts2:?}"
    );

    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn prompt_id_must_fit_history_limit() -> anyhow::Result<()> {
    let harness = SessionTestHarness::start().await?;
    register_fake_harness(&harness.handle, "echo", None, Vec::new());

    let repo_dir = harness.tmp.path().join("prompt-id-length-repo");
    init_git_repo(&repo_dir)?;

    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let ws_added = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({ "path": repo_dir })),
    )
    .await?;
    let workspace_id = ws_added["result"]["workspace"]["id"]
        .as_str()
        .expect("ws id")
        .to_owned();

    let created = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_CREATE,
        Some(json!({ "workspace_id": workspace_id, "harness": "fake" })),
    )
    .await?;
    let session_id = created["result"]["session"]["id"]
        .as_str()
        .expect("session id")
        .to_owned();

    let rejected_id = "r".repeat(129);
    let rejected = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({
            "session_id": session_id,
            "text": "too long",
            "prompt_id": rejected_id,
        })),
    )
    .await?;
    assert_eq!(
        rejected["error"]["code"],
        zaino_protocol::INVALID_PARAMS,
        "129-byte prompt_id was not rejected: {rejected}"
    );

    let accepted_id = "a".repeat(128);
    let accepted = send_rpc(
        &mut ws,
        5,
        METHOD_SESSION_PROMPT,
        Some(json!({
            "session_id": session_id,
            "text": "fits",
            "prompt_id": accepted_id,
        })),
    )
    .await?;
    assert!(
        accepted.get("error").is_none(),
        "128-byte prompt_id failed: {accepted}"
    );
    wait_for_event(&mut ws, |ev| {
        ev["session_id"] == session_id
            && ev["event"]["kind"] == "state_changed"
            && ev["event"]["state"] == "idle"
    })
    .await?;

    let history = send_rpc(
        &mut ws,
        6,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({ "session_id": session_id, "after_seq": 0 })),
    )
    .await?;
    let prompts: Vec<_> = history["result"]["events"]
        .as_array()
        .expect("events")
        .iter()
        .filter(|ev| ev["event"]["kind"] == "prompt_submitted")
        .collect();
    assert_eq!(
        prompts.len(),
        1,
        "expected one prompt_submitted: {prompts:?}"
    );
    assert_eq!(prompts[0]["event"]["prompt_id"], accepted_id);

    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn uploads_on_one_connection_are_independent() -> anyhow::Result<()> {
    let (_harness, mut ws, first) = start_fake_with_args("slow_reply", vec![]).await?;
    let created = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_CREATE,
        Some(json!({"workspace_id":first["workspace_id"], "harness":"fake"})),
    )
    .await?;
    let second = &created["result"]["session"];
    assert!(second["id"].is_string(), "{created}");
    let chunk = |session: &Value, offset: usize| {
        json!({
            "session_id":session["id"], "name":"notes.txt", "mime":"text/plain",
            "offset":offset, "total":2, "data": if session == &first {"YQ=="} else {"Yg=="}
        })
    };
    for (id, params) in [(5, chunk(&first, 0)), (6, chunk(second, 0))] {
        let reply = send_rpc(&mut ws, id, "session.upload", Some(params)).await?;
        assert!(reply["error"].is_null(), "{reply}");
    }
    for (id, session, expected) in [(10, &first, "aa"), (11, second, "bb")] {
        let reply = send_rpc(&mut ws, id, "session.upload", Some(chunk(session, 1))).await?;
        assert!(reply["error"].is_null(), "{reply}");
        assert_eq!(
            std::fs::read_to_string(reply["result"]["path"].as_str().unwrap())?,
            expected
        );
    }
    send_rpc(&mut ws, 12, "session.upload", Some(chunk(&first, 0))).await?;
    send_rpc(&mut ws, 13, "session.upload", Some(chunk(second, 0))).await?;
    let cancel = json!({"cancel":true,"session_id":first["id"]});
    let reply = send_rpc(&mut ws, 14, "session.upload", Some(cancel)).await?;
    assert!(reply["error"].is_null(), "{reply}");
    let refused = send_rpc(&mut ws, 15, "session.upload", Some(chunk(&first, 1))).await?;
    assert!(refused["error"].is_object());
    let saved = send_rpc(&mut ws, 16, "session.upload", Some(chunk(second, 1))).await?;
    assert!(saved["result"]["path"].is_string(), "{saved}");
    Ok(())
}

#[tokio::test]
async fn upload_security_contract() -> anyhow::Result<()> {
    let (harness, mut ws, session) = start_fake_with_args("slow_reply", vec![]).await?;
    let valid = json!({"session_id":session["id"],"name":"notes.txt","mime":"text/plain","offset":0,"total":1,"data":"YQ=="});
    let mut accepted = Vec::new();
    for (i, (key, value)) in [
        ("name", json!("../notes.txt")),
        ("name", json!("C:\\notes.txt")),
        ("name", json!("run.exe")),
        ("mime", json!("application/octet-stream")),
        ("data", json!("AA==")),
        ("total", json!(10_485_761)),
        ("total", json!(0)),
    ]
    .into_iter()
    .enumerate()
    {
        let mut bad = valid.clone();
        bad[key] = value.clone();
        let reply = send_rpc(&mut ws, 10 + i64::try_from(i)?, "session.upload", Some(bad)).await?;
        if reply["error"]["code"] != -32602 {
            accepted.push(value);
        }
    }
    assert!(accepted.is_empty(), "{accepted:?}");
    let mut partial = valid.clone();
    partial["total"] = json!(2);
    let mut next = partial.clone();
    next["offset"] = json!(1);
    send_rpc(&mut ws, 17, "session.upload", Some(partial.clone())).await?;
    let cancelled = send_rpc(&mut ws, 18, "session.upload", Some(json!({"cancel":true}))).await?;
    assert!(cancelled["error"].is_null());
    assert!(
        send_rpc(&mut ws, 19, "session.upload", Some(next.clone())).await?["error"].is_object()
    );
    let reply = send_rpc(&mut ws, 20, "session.upload", Some(valid.clone())).await?;
    let path = std::path::Path::new(reply["result"]["path"].as_str().unwrap());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(path.metadata()?.permissions().mode() & 0o777, 0o600);
        assert_eq!(
            path.parent().unwrap().metadata()?.permissions().mode() & 0o077,
            0
        );
    }
    send_rpc(&mut ws, 22, "session.upload", Some(partial)).await?;
    drop(ws);
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    assert!(send_rpc(&mut ws, 23, "session.upload", Some(next)).await?["error"].is_object());
    let root = path.parent().unwrap();
    assert_eq!(root.read_dir()?.count(), 1);
    #[cfg(unix)]
    {
        let foreign = tempfile::tempdir()?;
        let moved = root.with_extension("moved");
        #[expect(
            clippy::disallowed_methods,
            reason = "Move the attachment directory aside for symlink substitution"
        )]
        std::fs::rename(root, &moved)?;
        std::os::unix::fs::symlink(foreign.path(), root)?;
        let refused = send_rpc(&mut ws, 24, "session.upload", Some(valid)).await?;
        std::fs::remove_file(root)?;
        #[expect(
            clippy::disallowed_methods,
            reason = "Restore the original directory before archive"
        )]
        std::fs::rename(moved, root)?;
        assert!(refused["error"].is_object());
        assert_eq!(foreign.path().read_dir()?.count(), 0);
    }
    send_rpc(
        &mut ws,
        21,
        METHOD_SESSION_ARCHIVE,
        Some(json!({"session_id":session["id"]})),
    )
    .await?;
    assert!(!path.exists());

    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn upload_large_text_attachment() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let receipt = dir.path().join("receipt");
    let (harness, mut ws, session) = start_fake_with_args(
        "slow_reply",
        vec!["--receipt".into(), receipt.display().to_string()],
    )
    .await?;
    let mut path = String::new();
    for index in 0..5 {
        let reply = send_rpc(&mut ws, 10 + index, "session.upload", Some(json!({
            "session_id":session["id"], "name":"notes.txt", "mime":"text/plain",
            "offset":index * 250_000, "total":1_250_000, "data":base64::Engine::encode(&base64::engine::general_purpose::STANDARD, "a".repeat(250_000))
        }))).await?;
        assert!(reply["error"].is_null(), "{reply}");
        if index == 4 {
            path = reply["result"]["path"].as_str().unwrap().to_owned();
        }
    }
    assert_eq!(std::fs::read_to_string(&path)?, "a".repeat(1_250_000));
    let mut observer = harness.connect().await?;
    initialize_v3(&mut observer, 1).await?;
    let other = send_rpc(
        &mut ws,
        17,
        METHOD_SESSION_CREATE,
        Some(json!({
            "workspace_id":session["workspace_id"], "harness":"fake"
        })),
    )
    .await?;
    let other_id = other["result"]["session"]["id"].as_str().unwrap();
    let uploaded = Path::new(&path);
    let root = uploaded.parent().unwrap();
    let alias = root
        .join("..")
        .join(root.file_name().unwrap())
        .join(uploaded.file_name().unwrap());
    for (target, invalid) in [
        (session["id"].as_str().unwrap(), alias.to_str().unwrap()),
        (other_id, path.as_str()),
    ] {
        let reply = send_rpc(
            &mut ws,
            9,
            METHOD_SESSION_PROMPT,
            Some(json!({
                "session_id":target, "text":"review","mode":"queue",
                "attachments":[{"name":"notes.txt","path":invalid}]
            })),
        )
        .await?;
        assert!(
            reply["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("attachment")),
            "{reply}"
        );
    }
    #[cfg(unix)]
    {
        let copy = harness.tmp.path().join("same-bytes");
        std::fs::copy(&path, &copy)?;
        std::fs::remove_file(&path)?;
        std::os::unix::fs::symlink(&copy, &path)?;
        let reply = send_rpc(
            &mut ws,
            18,
            METHOD_SESSION_PROMPT,
            Some(json!({
                "session_id":session["id"], "text":"review","mode":"interrupt",
                "attachments":[{"name":"notes.txt","path":path}]
            })),
        )
        .await?;
        assert!(reply["error"].is_object(), "{reply}");
        std::fs::remove_file(&path)?;
        std::fs::copy(copy, &path)?;
    }
    std::fs::write(receipt, &path)?;
    for (number, text, attachments) in [
        (15, "first", json!([])),
        (16, "review", json!([{"name":"notes.txt","path":path}])),
    ] {
        let reply = send_rpc(
            &mut ws,
            number,
            METHOD_SESSION_PROMPT,
            Some(json!({"session_id":session["id"],"text":text,"mode":"queue","attachments":attachments})),
        )
        .await?;
        assert!(reply["error"].is_null(), "{reply}");
    }
    drop(ws);
    tokio::time::timeout(
        std::time::Duration::from_secs(8),
        wait_for_event(&mut observer, |ev| {
            ev["event"]["text"] == "read 1250000 bytes"
        }),
    )
    .await??;
    drop(observer);
    let harness = harness.restart().await?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let history = send_rpc(
        &mut ws,
        2,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({"session_id":session["id"],"after_seq":0})),
    )
    .await?;
    assert!(
        history["result"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|ev| ev["event"]["text"] == "review\n\nAttached file: notes.txt")
    );
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn prompt_queue_survives_disconnect_in_order() -> anyhow::Result<()> {
    let (harness, mut ws, session) = start_fake_with_args("slow_reply", vec![]).await?;
    let id = &session["id"];
    let mut observer = harness.connect().await?;
    initialize_v3(&mut observer, 1).await?;
    for (number, text) in [(4, "first"), (5, "second"), (6, "third")] {
        let reply = send_rpc(
            &mut ws,
            number,
            METHOD_SESSION_PROMPT,
            Some(json!({"session_id":id,"text":text,"mode":"queue"})),
        )
        .await?;
        assert!(reply["error"].is_null(), "{reply}");
    }
    drop(ws);
    let (_, events) = wait_for_event(&mut observer, |ev| {
        ev["session_id"] == *id && ev["event"]["text"] == "third"
    })
    .await?;
    let submitted: Vec<_> = events
        .iter()
        .filter(|ev| ev["event"]["kind"] == "prompt_submitted")
        .map(|ev| &ev["event"]["text"])
        .collect();
    assert_eq!(submitted, vec!["first", "second", "third"]);
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn prompt_queue_cancel_and_archive_release_callers() -> anyhow::Result<()> {
    for method in [METHOD_SESSION_CANCEL, "session.archive"] {
        let (harness, mut ws, session) = start_fake_with_args("hold_open", vec![]).await?;
        let id = &session["id"];
        let mut observer = harness.connect().await?;
        initialize_v3(&mut observer, 1).await?;
        for number in 4..7 {
            let reply = send_rpc(
                &mut ws,
                number,
                METHOD_SESSION_PROMPT,
                Some(json!({"session_id":id,"text":"wait","mode":"queue"})),
            )
            .await?;
            assert!(reply["error"].is_null(), "{reply}");
        }
        let reply = send_rpc(&mut ws, 7, method, Some(json!({"session_id":id}))).await?;
        assert!(reply["error"].is_null(), "{reply}");
        if method == METHOD_SESSION_CANCEL {
            wait_for_event(&mut observer, |ev| ev["event"]["state"] == "idle").await?;
        }
        let reply = send_rpc(
            &mut ws,
            8,
            METHOD_SESSION_PROMPT,
            Some(json!({"session_id":id,"text":"fresh"})),
        )
        .await?;
        assert_eq!(
            reply["error"].is_null(),
            method == METHOD_SESSION_CANCEL,
            "{reply}"
        );
        harness.handle.shutdown().await;
    }
    Ok(())
}

#[tokio::test]
async fn prompt_interrupt_cancels_then_submits() -> anyhow::Result<()> {
    let (harness, mut ws, session) = start_fake_with_args("hold_open", vec![]).await?;
    let id = &session["id"];
    let mut observer = harness.connect().await?;
    initialize_v3(&mut observer, 1).await?;
    for (number, mode) in [(4, "immediate"), (5, "interrupt")] {
        let reply = send_rpc(
            &mut ws,
            number,
            METHOD_SESSION_PROMPT,
            Some(json!({"session_id":id,"text":mode,"mode":mode})),
        )
        .await?;
        assert!(reply["error"].is_null(), "{reply}");
    }
    let (_, events) =
        wait_for_event(&mut observer, |ev| ev["event"]["text"] == "interrupt").await?;
    assert!(
        events
            .iter()
            .any(|ev| ev["event"]["stop_reason"] == "cancelled")
    );
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn queued_admission_failure_preserves_unsent_text() -> anyhow::Result<()> {
    let (harness, mut ws, session) = start_fake_with_args("slow_reply", vec![]).await?;
    let id = &session["id"];
    let mut observer = harness.connect().await?;
    initialize_v3(&mut observer, 1).await?;
    for (number, text) in [(4, "first"), (5, "retry this")] {
        let reply = send_rpc(
            &mut ws,
            number,
            METHOD_SESSION_PROMPT,
            Some(json!({"session_id":id,"text":text,"mode":"queue","prompt_id":text})),
        )
        .await?;
        assert!(reply["error"].is_null(), "{reply}");
    }
    let repo = harness.tmp.path().join("repo");
    #[expect(
        clippy::disallowed_methods,
        reason = "Move the fixture Git directory to simulate loss of Workspace identity during a turn"
    )]
    std::fs::rename(repo.join(".git"), repo.join("moved-git"))?;
    let (failure, _) =
        wait_for_event(&mut observer, |ev| ev["event"]["prompt_id"] == "retry this").await?;
    assert_eq!(failure["event"]["kind"], "queued_prompt_failed");
    assert_eq!(failure["event"]["text"], "retry this");
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn harness_death_reports_queued_prompts() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let pid_path = tmp.path().join("agent.pid");
    let (harness, mut ws, session) = start_fake_with_args(
        "hold_open",
        vec!["--pid-file".to_owned(), pid_path.display().to_string()],
    )
    .await?;
    let pid = wait_agent_pid(&pid_path).await?;
    let mut observer = harness.connect().await?;
    initialize_v3(&mut observer, 1).await?;
    for (number, text) in [(4, "first"), (5, "second"), (6, "third")] {
        let reply = send_rpc(
            &mut ws,
            number,
            METHOD_SESSION_PROMPT,
            Some(json!({"session_id":session["id"],"text":text,"mode":"queue","prompt_id":text})),
        )
        .await?;
        assert!(reply["error"].is_null(), "{reply}");
    }
    kill_process(pid)?;
    for text in ["second", "third"] {
        let (failure, _) = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            wait_for_event(&mut observer, |ev| ev["event"]["prompt_id"] == text),
        )
        .await??;
        assert_eq!(failure["event"]["kind"], "queued_prompt_failed");
        assert_eq!(failure["event"]["text"], text);
    }
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn attachment_delivery_modes_and_image_fallback() -> anyhow::Result<()> {
    for (scenario, mode, image_file) in [
        ("images", "immediate", true),
        ("text_only", "immediate", true),
        ("reject_image", "immediate", true),
        ("images", "queue", true),
        ("images", "interrupt", true),
        ("images", "interrupt", false),
        ("images", "immediate", false),
    ] {
        let dir = tempfile::tempdir()?;
        let output = dir.path().join("prompt");
        let (harness, mut ws, session) = start_fake_with_args(
            scenario,
            vec!["--record-prompt".into(), output.display().to_string()],
        )
        .await?;
        let image = json!({"session_id":session["id"],"name":"screen.png","mime":"image/png","offset":0,"total":68,"data":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="});
        let (name, upload) = if image_file {
            ("screen.png", image)
        } else {
            (
                "notes.txt",
                json!({"session_id":session["id"],"name":"notes.txt","mime":"text/plain","offset":0,"total":5,"data":"bm90ZXM="}),
            )
        };
        let reply = send_rpc(&mut ws, 10, "session.upload", Some(upload)).await?;
        let path = reply["result"]["path"].as_str().expect("uploaded file");
        if mode != "immediate" {
            let first = send_rpc(
                &mut ws,
                11,
                METHOD_SESSION_PROMPT,
                Some(json!({"session_id":session["id"],"text":"hold"})),
            )
            .await?;
            assert!(first["error"].is_null(), "{first}");
        }
        let text = "review";
        let reply = send_rpc(
            &mut ws,
            12,
            METHOD_SESSION_PROMPT,
            Some(json!({"session_id":session["id"],"text":text,"mode":mode,"attachments":[{"name":name,"path":path}]})),
        )
        .await?;
        assert!(reply["error"].is_null(), "{reply}");
        wait_for_event(&mut ws, |ev| ev["event"]["text"] == "echo:review").await?;
        let params: Value = serde_json::from_slice(&std::fs::read(&output)?)?;
        if scenario == "reject_image" {
            assert_eq!(std::fs::read(output.with_extension("rejected"))?, b"image");
        }
        if scenario == "images" && image_file {
            assert_eq!(
                params["prompt"][1],
                json!({"type":"image","mimeType":"image/png","data":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="})
            );
        } else {
            assert_eq!(
                params["prompt"],
                json!([{"type":"text","text":text},{"type":"text","text":format!("\n\nAttachment ({name}): {path}")}])
            );
            assert_eq!(std::fs::read(path)?.len(), if image_file { 68 } else { 5 });
        }
        harness.handle.shutdown().await;
    }
    Ok(())
}

#[tokio::test]
async fn upload_refuses_invalid_images() -> anyhow::Result<()> {
    let (harness, mut ws, session) = start_fake_with_args("slow_reply", vec![]).await?;
    for (name, mime, data, total) in [
        (
            "screen.png",
            "image/png",
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB",
            24,
        ),
        (
            "screen.jpg",
            "image/jpeg",
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=",
            68,
        ),
        (
            "screen.png",
            "image/jpeg",
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=",
            68,
        ),
        (
            "screen.png",
            "image/png",
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=",
            10_485_761,
        ),
    ] {
        let reply = send_rpc(&mut ws, 10, "session.upload", Some(json!({
            "session_id":session["id"],"name":name,"mime":mime,"offset":0,"total":total,"data":data
        }))).await?;
        assert!(
            reply["error"]["message"]
                .as_str()
                .is_some_and(|msg| msg.contains("image") || msg.contains("Image")),
            "{reply}"
        );
    }
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn changed_image_is_refused_before_the_turn() -> anyhow::Result<()> {
    let (harness, mut ws, session) = start_fake_with_args("images", vec![]).await?;
    let image = json!({"session_id":session["id"],"name":"screen.png","mime":"image/png","offset":0,"total":68,"data":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="});
    let reply = send_rpc(&mut ws, 10, "session.upload", Some(image)).await?;
    let path = reply["result"]["path"].as_str().expect("uploaded image");
    std::fs::write(path, "replacement")?;
    let text = "review";
    let reply = send_rpc(
        &mut ws,
        11,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id":session["id"],"text":text,"attachments":[{"name":"screen.png","path":path}]})),
    )
    .await?;
    assert!(
        reply["error"]["message"]
            .as_str()
            .is_some_and(|msg| msg.contains("Attach the image again")),
        "{reply}"
    );
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn steer_running_turn_once() -> anyhow::Result<()> {
    let (harness, mut ws, session) = start_fake_with_args("steering", vec![]).await?;
    assert_eq!(session["supports_steer"], true, "{session}");
    let id = &session["id"];
    for (number, text, mode) in [
        (4, "first", "immediate"),
        (5, "adjust", "steer"),
        (6, "adjust", "steer"),
    ] {
        let reply = send_rpc(
            &mut ws,
            number,
            METHOD_SESSION_PROMPT,
            Some(json!({"session_id":id,"text":text,"mode":mode,"prompt_id":text})),
        )
        .await?;
        assert!(reply["error"].is_null(), "{reply}");
    }
    let history = send_rpc(
        &mut ws,
        7,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({"session_id":id,"after_seq":0})),
    )
    .await?;
    let events = history["result"]["events"].as_array().expect("events");
    assert_eq!(
        events
            .iter()
            .filter(|ev| ev["event"]["kind"] == "prompt_submitted")
            .count(),
        2
    );
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn steer_refused_without_capability() -> anyhow::Result<()> {
    let (harness, mut ws, session) = start_fake_with_args("hold_open", vec![]).await?;
    assert_eq!(session["supports_steer"], false, "{session}");
    let id = &session["id"];
    let first = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": id, "text": "first", "mode": "immediate", "prompt_id": "first"})),
    )
    .await?;
    assert!(first["error"].is_null(), "{first}");
    let refused = send_rpc(
        &mut ws,
        5,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": id, "text": "adjust", "mode": "steer", "prompt_id": "adjust"})),
    )
    .await?;
    let message = refused["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("steering"),
        "expected steering refusal error, got: {refused}"
    );
    let history = send_rpc(
        &mut ws,
        7,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({"session_id":id,"after_seq":0})),
    )
    .await?;
    let events = history["result"]["events"].as_array().expect("events");
    assert_eq!(
        events
            .iter()
            .filter(|ev| ev["event"]["kind"] == "prompt_submitted")
            .count(),
        1
    );
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn steer_rejected_by_harness_is_not_recorded() -> anyhow::Result<()> {
    let (harness, mut ws, session) = start_fake_with_args("steering", vec![]).await?;
    let id = &session["id"];
    let first = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": id, "text": "first", "mode": "immediate", "prompt_id": "first"})),
    )
    .await?;
    assert!(first["error"].is_null(), "{first}");
    let rejected = send_rpc(
        &mut ws,
        5,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": id, "text": "reject", "mode": "steer", "prompt_id": "reject"})),
    )
    .await?;
    assert!(!rejected["error"].is_null(), "expected error: {rejected}");
    let history = send_rpc(
        &mut ws,
        7,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({"session_id":id,"after_seq":0})),
    )
    .await?;
    let events = history["result"]["events"].as_array().expect("events");
    assert_eq!(
        events
            .iter()
            .filter(|ev| ev["event"]["kind"] == "prompt_submitted")
            .count(),
        1
    );
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn steer_requires_running_turn() -> anyhow::Result<()> {
    let (harness, mut ws, session) = start_fake_with_args("steering", vec![]).await?;
    let id = &session["id"];
    let reply = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": id, "text": "adjust", "mode": "steer", "prompt_id": "adjust"})),
    )
    .await?;
    assert!(!reply["error"].is_null(), "expected error: {reply}");
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn steer_refused_with_image_attachment_and_allows_text_attachment() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let receipt = dir.path().join("receipt");
    let (harness, mut ws, session) = start_fake_with_args(
        "steering",
        vec!["--receipt".into(), receipt.display().to_string()],
    )
    .await?;
    assert_eq!(session["supports_steer"], true, "{session}");
    let id = &session["id"];
    let first = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": id, "text": "first", "mode": "immediate", "prompt_id": "first"})),
    )
    .await?;
    assert!(first["error"].is_null(), "{first}");

    let image = json!({
        "session_id": id,
        "name": "screen.png",
        "mime": "image/png",
        "offset": 0,
        "total": 68,
        "data": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
    });
    let uploaded = send_rpc(&mut ws, 5, "session.upload", Some(image)).await?;
    let image_path = uploaded["result"]["path"].as_str().expect("uploaded image");
    let refused = send_rpc(
        &mut ws,
        6,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": id, "text":"adjust","attachments":[{"name":"screen.png","path":image_path}], "mode": "steer", "prompt_id": "img"})),
    )
    .await?;
    let message = refused["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.to_lowercase().contains("image"),
        "expected image refusal error, got: {refused}"
    );

    let note_data = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, b"notes");
    let note = json!({
        "session_id": id,
        "name": "notes.txt",
        "mime": "text/plain",
        "offset": 0,
        "total": 5,
        "data": note_data
    });
    let uploaded_note = send_rpc(&mut ws, 7, "session.upload", Some(note)).await?;
    let note_path = uploaded_note["result"]["path"]
        .as_str()
        .expect("uploaded note");
    std::fs::write(receipt, note_path)?;
    let accepted = send_rpc(
        &mut ws,
        8,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": id, "text":"adjust with note","attachments":[{"name":"notes.txt","path":note_path}], "mode": "steer", "prompt_id": "note"})),
    )
    .await?;
    assert!(accepted["error"].is_null(), "{accepted}");

    let history = send_rpc(
        &mut ws,
        9,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({"session_id": id, "after_seq": 0})),
    )
    .await?;
    let events = history["result"]["events"].as_array().expect("events");
    assert_eq!(
        events
            .iter()
            .filter(|ev| ev["event"]["kind"] == "prompt_submitted")
            .count(),
        2
    );
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn changed_queued_attachment_fails_before_submission() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let output = dir.path().join("prompt");
    let (harness, mut ws, session) = start_fake_with_args(
        "slow_reply",
        vec!["--record-prompt".into(), output.display().to_string()],
    )
    .await?;
    let id = &session["id"];
    let mut observer = harness.connect().await?;
    initialize_v3(&mut observer, 1).await?;
    let upload = send_rpc(&mut ws,4,"session.upload",Some(json!({"session_id":id,"name":"notes.txt","mime":"text/plain","offset":0,"total":5,"data":"bm90ZXM="}))).await?;
    let path = upload["result"]["path"].as_str().expect("uploaded note");
    let first = send_rpc(
        &mut ws,
        5,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id":id,"text":"first"})),
    )
    .await?;
    assert!(first["error"].is_null(), "{first}");
    let queued=send_rpc(&mut ws,6,METHOD_SESSION_PROMPT,Some(json!({"session_id":id,"text":"review","mode":"queue","prompt_id":"queued","attachments":[{"name":"notes.txt","path":path}]}))).await?;
    assert!(queued["error"].is_null(), "{queued}");
    std::fs::write(path, b"other")?;
    let (failure, events) =
        wait_for_event(&mut observer, |ev| ev["event"]["prompt_id"] == "queued").await?;
    assert_eq!(failure["event"]["kind"], "queued_prompt_failed");
    assert_eq!(
        failure["event"]["text"],
        "review\n\nAttached file: notes.txt"
    );
    assert_eq!(
        events
            .iter()
            .filter(|ev| ev["event"]["kind"] == "prompt_submitted")
            .count(),
        1
    );
    let params: Value = serde_json::from_slice(&std::fs::read(output)?)?;
    assert_eq!(params["prompt"][0]["text"], "first");
    harness.handle.shutdown().await;
    Ok(())
}
