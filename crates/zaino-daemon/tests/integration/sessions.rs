use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
use tokio_util::sync::CancellationToken;
use zaino_config::{LocalSettings, MachineName, init_store};
use zaino_daemon::{
    DaemonPaths, PathOverrides, ServeConfig, ServeHandle, save_local_settings, start_server,
};
use zaino_protocol::{
    DOMAIN_ERROR, INCOMPATIBLE_VERSION, METHOD_INITIALIZE, METHOD_WORKSPACE_ADD,
    METHOD_WORKSPACE_LIST, PROTOCOL_VERSION,
};

type WsClient = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct SessionTestHarness {
    tmp: TempDir,
    handle: ServeHandle,
    token: String,
}

impl SessionTestHarness {
    async fn start() -> anyhow::Result<Self> {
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
                machine: MachineName::new("sessions-test")?,
                remote: None,
                role: None,
            },
        )?;

        let handle = start_server(ServeConfig {
            paths,
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            env_role: None,
            shutdown: CancellationToken::new(),
        })
        .await?;

        let token = std::fs::read_to_string(&handle.token_path)?;
        Ok(Self { tmp, handle, token })
    }

    async fn connect(&self) -> anyhow::Result<WsClient> {
        let url = format!("ws://{}", self.handle.local_addr);
        let mut req = url.into_client_request()?;
        req.headers_mut().insert(
            http::header::AUTHORIZATION,
            format!("Bearer {}", self.token).parse()?,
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

async fn initialize_v3(ws: &mut WsClient, id: i64) -> anyhow::Result<Value> {
    send_rpc(
        ws,
        id,
        METHOD_INITIALIZE,
        Some(json!({
            "protocol_version": PROTOCOL_VERSION,
            "client_name": "zaino-sessions-test",
            "client_version": "0.1.0",
            "capabilities": { "live_notifications": true }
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
    assert_eq!(
        recorded["cwd"].as_str().map(Path::new),
        Some(work_dir.as_path())
    );
    let env_names = recorded["env_names"].as_array().expect("env_names array");
    assert!(env_names.iter().any(|v| v == "ZAINO_FAKE_TEST_SECRET"));

    Ok(())
}
