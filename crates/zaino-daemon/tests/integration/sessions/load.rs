//! Session metadata loading at Daemon start.

use std::fs;
use std::path::Path;
use std::time::Duration;

use anyhow::Context as _;
use futures_util::{SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use zaino_config::{LocalSettings, MachineName, init_store};
use zaino_daemon::{DaemonPaths, PathOverrides, ServeConfig, ServerError, save_local_settings};
use zaino_harness::{Harness, LoginMode};
use zaino_protocol::{
    DaemonAuth, METHOD_INITIALIZE, METHOD_SESSION_CREATE, METHOD_SESSION_LIST,
    METHOD_SESSION_PROMPT, METHOD_WORKSPACE_ADD, PROTOCOL_VERSION,
};

use super::codex::{configure_fake_program, write_file};
use super::{
    SessionTestHarness, WsClient, agy_test_login, init_git_repo, initialize_v3,
    register_fake_harness, rerun_without_claude_login, send_rpc,
};

fn paths_for(tmp: &TempDir) -> anyhow::Result<DaemonPaths> {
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
    Ok(paths)
}

fn write_persisted_meta(data: &Path, id: &str) -> std::io::Result<()> {
    let dir = data.join("sessions").join(id);
    fs::create_dir_all(&dir)?;
    let meta = json!({
        "cwd": data,
        "agent_session_id": null,
        "supports_load_session": false,
        "dto": {
            "id": id,
            "workspace_id": "ws-fixture",
            "harness": "fake",
            "state": "idle",
            "latest_seq": 0,
            "created_at_ms": 1,
            "updated_at_ms": 1,
            "archived": true,
        },
    });
    fs::write(dir.join("meta.json"), serde_json::to_vec(&meta)?)
}

async fn connect_to(addr: std::net::SocketAddr, token: &str) -> anyhow::Result<WsClient> {
    let url = format!("ws://{addr}");
    let mut req = url.into_client_request()?;
    let key = req
        .headers()
        .get(http::header::SEC_WEBSOCKET_KEY)
        .context("WebSocket key")?;
    let credential = DaemonAuth::new(token.trim()).upgrade_token(key.as_bytes());
    req.headers_mut().insert(
        http::header::AUTHORIZATION,
        format!("Bearer {credential}").parse()?,
    );
    let (ws, _) = connect_async(req).await?;
    Ok(ws)
}

struct Release(std::path::PathBuf);

impl Drop for Release {
    fn drop(&mut self) {
        drop(fs::write(&self.0, b""));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn initialize_replies_before_each_session_load_and_list_waits() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let paths = paths_for(&tmp)?;
    let data = paths.data_dir().to_path_buf();
    write_persisted_meta(&data, "sess-7")?;
    fs::write(data.join("session-load-gate"), b"")?;
    let release = Release(data.join("session-load-release"));
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        listener.local_addr()?.port()
    };
    let config = ServeConfig {
        paths: paths.clone(),
        bind_addr: std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        env_role: None,
        shutdown: tokio_util::sync::CancellationToken::new(),
    };
    let bin = tmp.path().join("bin");
    let mut server_task =
        tokio::spawn(
            async move { zaino_daemon::start_server_for_github_test(config, bin, None).await },
        );

    let token_path = paths.auth_token_path();
    let entered = data.join("session-load-entered");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !token_path.exists() || !entered.exists() {
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "Daemon did not begin the Session load"
        );
        anyhow::ensure!(
            !server_task.is_finished(),
            "Daemon stopped before the Session load gate"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let token = fs::read_to_string(&token_path)?;
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let mut ws = tokio::time::timeout(Duration::from_secs(2), connect_to(addr, &token))
        .await
        .context("connect waited for the Session load")??;

    let initialize = tokio::time::timeout(
        Duration::from_secs(2),
        send_rpc(
            &mut ws,
            1,
            METHOD_INITIALIZE,
            Some(json!({
                "protocol_version": PROTOCOL_VERSION,
                "nonce": ([42_u8; 32]),
                "client_name": "zaino-load-test",
                "client_version": "0.1.0",
                "capabilities": { "live_notifications": true, "session_progress": true }
            })),
        ),
    )
    .await
    .context("initialize waited for the Session load")??;
    assert!(initialize["error"].is_null(), "{initialize}");

    ws.send(Message::Text(
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": METHOD_SESSION_LIST,
            "params": { "include_archived": true },
        })
        .to_string()
        .into(),
    ))
    .await?;
    let early_deadline = tokio::time::Instant::now() + Duration::from_millis(200);
    loop {
        let remaining = early_deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, ws.next()).await {
            Err(_) => break,
            Ok(message) => {
                let message = message.context("ws closed while the load ran")??;
                if let Message::Text(text) = message {
                    let frame: serde_json::Value = serde_json::from_str(&text)?;
                    assert_ne!(
                        frame["id"], 2,
                        "session.list answered before the load ended: {frame}"
                    );
                }
            }
        }
    }

    drop(release);
    let listed = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let message = ws.next().await.context("ws closed")??;
            let Message::Text(text) = message else {
                continue;
            };
            let frame: serde_json::Value = serde_json::from_str(&text)?;
            if frame["id"] == 2 {
                return Ok::<_, anyhow::Error>(frame);
            }
        }
    })
    .await
    .context("session.list did not reply after the load")??;
    assert_eq!(
        listed["result"]["sessions"]
            .as_array()
            .context("sessions")?
            .len(),
        1
    );

    let handle = tokio::time::timeout(Duration::from_secs(10), &mut server_task)
        .await
        .context("start_server did not finish")??;
    let handle = handle?;
    register_fake_harness(&handle, "fake", None, Vec::new());
    let repo = tmp.path().join("repo");
    init_git_repo(&repo)?;
    let added = send_rpc(
        &mut ws,
        3,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": repo})),
    )
    .await?;
    let workspace_id = added["result"]["workspace"]["id"].clone();
    let created = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_CREATE,
        Some(json!({"workspace_id": workspace_id, "harness": "fake"})),
    )
    .await?;
    assert!(created["error"].is_null(), "{created}");
    assert_eq!(created["result"]["session"]["id"], "sess-8");
    handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn one_worker_runtime_answers_initialize_while_the_load_gate_is_held() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let paths = paths_for(&tmp)?;
    let data = paths.data_dir().to_path_buf();
    write_persisted_meta(&data, "sess-7")?;
    fs::write(data.join("session-load-gate"), b"")?;
    let release = Release(data.join("session-load-release"));
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        listener.local_addr()?.port()
    };
    let shutdown = tokio_util::sync::CancellationToken::new();
    let server_shutdown = shutdown.clone();
    let config = ServeConfig {
        paths: paths.clone(),
        bind_addr: std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        env_role: None,
        shutdown: shutdown.clone(),
    };
    let bin = tmp.path().join("bin");
    let server = std::thread::spawn(move || -> anyhow::Result<()> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()?;
        runtime.block_on(async move {
            let handle = zaino_daemon::start_server_for_github_test(config, bin, None).await?;
            server_shutdown.cancelled().await;
            handle.shutdown().await;
            Ok(())
        })
    });

    let probe = async {
        let token_path = paths.auth_token_path();
        let entered = data.join("session-load-entered");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !token_path.exists() || !entered.exists() {
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "Daemon did not begin the Session load"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let token = fs::read_to_string(&token_path)?;
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        let mut ws = tokio::time::timeout(Duration::from_secs(2), connect_to(addr, &token))
            .await
            .context("connect waited for the Session load")??;
        let initialize = tokio::time::timeout(
            Duration::from_secs(2),
            send_rpc(
                &mut ws,
                1,
                METHOD_INITIALIZE,
                Some(json!({
                    "protocol_version": PROTOCOL_VERSION,
                    "nonce": ([42_u8; 32]),
                    "client_name": "zaino-load-test",
                    "client_version": "0.1.0",
                    "capabilities": { "live_notifications": true, "session_progress": true }
                })),
            ),
        )
        .await
        .context("initialize waited for the Session load")??;
        assert!(initialize["error"].is_null(), "{initialize}");
        Ok::<(), anyhow::Error>(())
    }
    .await;

    drop(release);
    shutdown.cancel();
    server
        .join()
        .map_err(|_| anyhow::anyhow!("server thread panicked"))??;
    probe
}

#[tokio::test]
async fn new_session_number_follows_a_parallel_load() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let data = tmp.path().join("data");
    for id in 1..=64 {
        write_persisted_meta(&data, &format!("sess-{id}"))?;
    }
    write_persisted_meta(&data, "sess-90")?;
    let harness = SessionTestHarness::start_in(tmp, true).await?;
    register_fake_harness(&harness.handle, "fake", None, Vec::new());
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let repo = harness.tmp.path().join("repo");
    init_git_repo(&repo)?;
    let added = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": repo})),
    )
    .await?;
    let workspace_id = added["result"]["workspace"]["id"].clone();
    let listed = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_LIST,
        Some(json!({"include_archived": true})),
    )
    .await?;
    assert_eq!(
        listed["result"]["sessions"]
            .as_array()
            .context("sessions")?
            .len(),
        65
    );
    let created = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_CREATE,
        Some(json!({"workspace_id": workspace_id, "harness": "fake"})),
    )
    .await?;
    assert!(created["error"].is_null(), "{created}");
    assert_eq!(created["result"]["session"]["id"], "sess-91");
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn damaged_workspaces_json_stops_start_and_names_file_and_next_step() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let paths = paths_for(&tmp)?;
    let file = paths.data_dir().join("workspaces.json");
    fs::create_dir_all(paths.data_dir())?;
    let broken = b"{not json".to_vec();
    fs::write(&file, &broken)?;
    let config = ServeConfig {
        paths,
        bind_addr: std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
        env_role: None,
        shutdown: tokio_util::sync::CancellationToken::new(),
    };
    let bin = tmp.path().join("bin");
    let error = match zaino_daemon::start_server_for_github_test(config, bin, None).await {
        Ok(handle) => {
            handle.shutdown().await;
            anyhow::bail!("damaged workspaces.json must fail Daemon start");
        }
        Err(error) => error,
    };
    assert!(matches!(error, ServerError::StateLoad(_)), "{error}");
    let message = error.to_string();
    assert!(
        message.contains(&file.display().to_string()),
        "message must name the file: {message}"
    );
    assert!(
        message.contains("start the Daemon again"),
        "message must name the next step: {message}"
    );
    assert_eq!(fs::read(&file)?, broken);
    Ok(())
}

#[tokio::test]
async fn session_start_resume_parity() -> anyhow::Result<()> {
    if rerun_without_claude_login("sessions::load::session_start_resume_parity")? {
        return Ok(());
    }

    for harness in Harness::ALL {
        let test = SessionTestHarness::start().await?;
        let home = test.tmp.path().to_path_buf();
        let store = home.join(".zaino");
        let launch_record = home.join("launch.json");

        write_file(
            &home.join("config/.env"),
            "CLAUDE_CODE_OAUTH_TOKEN=synthetic-fixture\n", // secret-scan:allow
        )?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(home.join("config/.env"), fs::Permissions::from_mode(0o600))?;
        }
        agy_test_login(&home)?;
        write_file(
            &store.join("roles/reviewer.toml"),
            "name = \"Reviewer\"\ninstructions = \"Parity role instructions.\"\n",
        )?;

        let program_key = harness.acp_launch_spec().program;
        let program_key = program_key
            .to_str()
            .context("ACP program name must be valid UTF-8")?;
        configure_fake_program(
            &home,
            program_key,
            &[
                "--record-launch".to_owned(),
                launch_record.display().to_string(),
            ],
        )?;

        let test = test.restart().await?;
        let repo = home.join("repo");
        init_git_repo(&repo)?;
        let mut ws = test.connect().await?;
        initialize_v3(&mut ws, 1).await?;
        let added = send_rpc(
            &mut ws,
            2,
            METHOD_WORKSPACE_ADD,
            Some(json!({"path": repo})),
        )
        .await?;
        let workspace_id = added["result"]["workspace"]["id"]
            .as_str()
            .context("workspace id")?
            .to_owned();

        let created = send_rpc(
            &mut ws,
            3,
            METHOD_SESSION_CREATE,
            Some(json!({
                "workspace_id": workspace_id,
                "harness": harness.as_str(),
                "role": "reviewer",
            })),
        )
        .await?;
        assert!(
            created["error"].is_null(),
            "{}: session.create failed: {created}",
            harness.as_str()
        );
        let session_id = created["result"]["session"]["id"]
            .as_str()
            .context("session id")?
            .to_owned();

        let start_launch: Value = serde_json::from_slice(&fs::read(&launch_record)?)?;
        fs::remove_file(&launch_record)?;

        let config_dir = home.join("data/sessions").join(&session_id).join("config");
        let sentinel = config_dir.join("parity-sentinel.txt");
        if harness.default_login_mode() == LoginMode::Private {
            assert!(
                config_dir.is_dir(),
                "{}: expected private config dir at {}",
                harness.as_str(),
                config_dir.display()
            );
            fs::write(&sentinel, "keep-across-resume\n")?;
        }
        drop(ws);

        let test = test.restart().await?;
        let mut ws = test.connect().await?;
        initialize_v3(&mut ws, 1).await?;
        let prompted = send_rpc(
            &mut ws,
            2,
            METHOD_SESSION_PROMPT,
            Some(json!({
                "session_id": session_id,
                "text": "resume parity check",
            })),
        )
        .await?;
        assert!(
            prompted["error"].is_null(),
            "{}: resume prompt failed: {prompted}",
            harness.as_str()
        );

        let resume_launch: Value = serde_json::from_slice(&fs::read(&launch_record)?)?;
        assert_eq!(
            resume_launch["argv"],
            start_launch["argv"],
            "{}: launch argv drifted on resume",
            harness.as_str()
        );
        assert_eq!(
            resume_launch["cwd"],
            start_launch["cwd"],
            "{}: launch cwd drifted on resume",
            harness.as_str()
        );
        assert_eq!(
            resume_launch["env_names"],
            start_launch["env_names"],
            "{}: launch env_names drifted on resume",
            harness.as_str()
        );
        if harness.default_login_mode() == LoginMode::Private {
            assert_eq!(
                fs::read_to_string(&sentinel)?,
                "keep-across-resume\n",
                "{}: private config dir was overwritten on resume",
                harness.as_str()
            );
        }

        drop(ws);
        test.handle.shutdown().await;
    }

    Ok(())
}
