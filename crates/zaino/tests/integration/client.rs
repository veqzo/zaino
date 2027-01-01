use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio_tungstenite::tungstenite::Message;
use zaino::daemon_client::{
    DaemonClient, DaemonClientError, DaemonNotification, MockDaemonClient, WsDaemonClient,
};
use zaino::daemon_launcher::{
    DaemonLaunchConfig, DaemonLaunchError, connect_after_restart, connect_or_launch,
};
use zaino::model::ConnectionState;
use zaino::model::agent_config::FilesModel;
use zaino_protocol::{
    ConfigCategoryKind, ConfigListParams, ConfigListResult, ConfigReadParams, DaemonAuth,
    JSONRPC_VERSION, JsonRpcRequest, MAX_FRAME_SIZE_BYTES, METHOD_INITIALIZE,
    METHOD_SESSION_PROMPT, PROTOCOL_VERSION, RequestId, SessionPromptParams, StoreEntrySummary,
};

#[test]
fn client_time_limits_are_longer_than_daemon_limits() {
    let mut limited = 0;
    for rule in zaino_protocol::METHOD_RULES {
        let Some(daemon) = rule.daemon_timeout else {
            continue;
        };
        let client = rule.client_timeout();
        assert!(
            client > daemon,
            "{}: Client limit {client:?} must be longer than Daemon limit {daemon:?}",
            rule.method
        );
        limited += 1;
    }
    assert_eq!(limited, 4, "expected four Daemon-limited methods");
}

#[test]
fn timeout_message_depends_on_repeat_rule() {
    let timeout = |method: &str| {
        DaemonClientError::Timeout {
            operation: method.to_owned(),
        }
        .to_string()
    };
    let read = timeout(zaino_protocol::METHOD_SESSION_GET);
    let idempotent = timeout(zaino_protocol::METHOD_SESSION_CANCEL);
    let needs_id = timeout(zaino_protocol::METHOD_SESSION_PROMPT);
    assert!(needs_id.contains("can still run"), "{needs_id}");
    assert_ne!(read, idempotent);
    assert_ne!(idempotent, needs_id);
    assert_ne!(read, needs_id);
}

#[test]
fn client_uses_current_protocol_version() {
    assert_eq!(zaino::protocol_version().as_u32(), PROTOCOL_VERSION);
}

#[tokio::test]
async fn silent_daemon_becomes_offline() -> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_secs(300), async {
        let (last_frame_tx, last_frame_rx) = tokio::sync::oneshot::channel();
        let (addr, server) = silent_daemon(last_frame_tx).await?;
        let (client, init) = WsDaemonClient::connect_with_token(addr, "client-it-token").await?;
        let mut state = ConnectionState::default();
        state.mark_connected(init);
        let mut notifications = client.subscribe_notifications();
        // A paused clock can skip past the handshake deadlines while loopback I/O is pending.
        let started = last_frame_rx.await?;
        tokio::time::pause();
        let error = client
            .workspace_archive(zaino_protocol::WorkspaceArchiveParams {
                workspace_id: "ws-1".to_owned(),
                confirmation: None,
                force: false,
            })
            .await
            .expect_err("an open request must fail when the Daemon goes silent");
        let elapsed = started.elapsed();
        assert!(
            elapsed >= zaino_protocol::WS_READ_TIMEOUT,
            "closed before the read limit: {elapsed:?}"
        );
        assert!(
            matches!(error, DaemonClientError::Transport { .. }),
            "expected a transport error, got {error:?}"
        );
        let closed = notifications.recv().await?;
        state.apply_notification(&closed);
        let ConnectionState::Offline { reason, .. } = state else {
            anyhow::bail!("expected Offline state, got {state:?}");
        };
        assert!(reason.contains("frame"), "unexpected reason: {reason}");
        server.abort();
        anyhow::Ok(())
    })
    .await??;
    Ok(())
}

/// Accepts one connection, answers `initialize`, then sends no more frames.
#[expect(
    clippy::disallowed_methods,
    reason = "Integration test WebSocket server accepts raw connections"
)]
async fn silent_daemon(
    last_frame: tokio::sync::oneshot::Sender<tokio::time::Instant>,
) -> anyhow::Result<(SocketAddr, tokio::task::JoinHandle<anyhow::Result<()>>)> {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await?;
        let mut socket = tokio_tungstenite::accept_async(stream).await?;
        let frame = socket.next().await.context("initialize request")??;
        let request: Value = serde_json::from_str(frame.to_text()?)?;
        let nonce: [u8; 32] = serde_json::from_value(request["params"]["nonce"].clone())?;
        let result = json!({
            "protocol_version": PROTOCOL_VERSION,
            "daemon_version": "test",
            "capabilities": {
                "live_notifications": true, "agent_config": true,
                "skill_packages": true, "store_sync": true,
                "supported_harnesses": []
            },
            "daemon_proof": DaemonAuth::new("client-it-token").daemon_proof(&nonce),
        });
        let sent_at = tokio::time::Instant::now();
        socket
            .send(Message::Text(
                json!({"jsonrpc": "2.0", "id": request["id"], "result": result})
                    .to_string()
                    .into(),
            ))
            .await?;
        if last_frame.send(sent_at).is_err() {
            return Ok(());
        }
        std::future::pending::<()>().await;
        drop(socket);
        anyhow::Ok(())
    });
    Ok((addr, server))
}

fn prompt_request(params: &SessionPromptParams, id: i64) -> anyhow::Result<String> {
    Ok(serde_json::to_string(&JsonRpcRequest {
        jsonrpc: JSONRPC_VERSION.to_owned(),
        id: Some(RequestId::Number(id)),
        method: METHOD_SESSION_PROMPT.to_owned(),
        params: Some(serde_json::to_value(params)?),
    })?)
}

fn prompt_text_with_encoded_request_size(id: i64, size: usize) -> anyhow::Result<String> {
    let mut params = SessionPromptParams {
        attachments: Vec::new(),
        mode: zaino_protocol::PromptMode::Immediate,
        session_id: "sess-1".to_owned(),
        text: String::new(),
        paths: Vec::new(),
        prompt_id: None,
    };
    let base = prompt_request(&params, id)?.len();
    let encoded_text = size
        .checked_sub(base)
        .context("target request size smaller than envelope")?;
    let mut text = String::new();
    let mut used = 0;
    // A quote encodes as `\"` (2 bytes) and `é` as 2 UTF-8 bytes.
    while used + 4 <= encoded_text {
        text.push_str("\"é");
        used += 4;
    }
    while used < encoded_text {
        text.push('a');
        used += 1;
    }
    params.text.clone_from(&text);
    assert_eq!(prompt_request(&params, id)?.len(), size);
    assert!(
        text.chars().count() < MAX_FRAME_SIZE_BYTES,
        "the limit must count encoded JSON, not characters"
    );
    Ok(text)
}

async fn send_test_frame<S>(sink: &mut S, value: Value) -> anyhow::Result<()>
where
    S: futures_util::Sink<Message> + Unpin,
    S::Error: std::error::Error + Send + Sync + 'static,
{
    sink.send(Message::Text(value.to_string().into())).await?;
    Ok(())
}

#[tokio::test]
#[expect(
    clippy::disallowed_methods,
    reason = "Integration test WebSocket server accepts raw connections"
)]
async fn request_above_the_frame_limit_is_refused_and_keeps_the_connection() -> anyhow::Result<()> {
    let token = "client-it-token";
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let addr = listener.local_addr()?;
    let (seen_tx, mut seen_rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await?;
        let mut socket = tokio_tungstenite::accept_async(stream).await?;
        let frame = socket.next().await.context("initialize request")??;
        let request: Value = serde_json::from_str(frame.to_text()?)?;
        let nonce: [u8; 32] = serde_json::from_value(request["params"]["nonce"].clone())?;
        let result = json!({
            "protocol_version": PROTOCOL_VERSION,
            "daemon_version": "test",
            "capabilities": {
                "live_notifications": true, "agent_config": true,
                "skill_packages": true, "store_sync": true,
                "supported_harnesses": []
            },
            "daemon_proof": DaemonAuth::new(token).daemon_proof(&nonce),
        });
        send_test_frame(
            &mut socket,
            json!({"jsonrpc": "2.0", "id": request["id"], "result": result}),
        )
        .await?;

        let (mut sink, mut stream) = socket.split();
        let (req_tx, mut req_rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
        let reader = tokio::spawn(async move {
            while let Some(frame) = stream.next().await {
                let frame = frame?;
                if let Message::Text(text) = frame {
                    let request: Value = serde_json::from_str(&text)?;
                    if req_tx.send(request).is_err() {
                        break;
                    }
                }
            }
            anyhow::Ok(())
        });

        let mut open_id = None;
        let mut released = false;
        tokio::pin!(release_rx);
        loop {
            tokio::select! {
                result = &mut release_rx, if !released => {
                    result.context("release sender")?;
                    released = true;
                    if let Some(id) = open_id.take() {
                        send_test_frame(&mut sink, json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {"packages": []},
                        })).await?;
                    }
                }
                request = req_rx.recv() => {
                    let Some(request) = request else { break };
                    let id = request["id"].clone();
                    let method = request["method"].as_str().unwrap_or_default().to_owned();
                    drop(seen_tx.send(request));
                    match method.as_str() {
                        "packages.list" if !released => open_id = Some(id),
                        "packages.list" => {
                            send_test_frame(&mut sink, json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {"packages": []},
                            })).await?;
                        }
                        "session.prompt" => {
                            send_test_frame(&mut sink, json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "session": {
                                        "id": "sess-1",
                                        "workspace_id": "ws-1",
                                        "harness": "fake",
                                        "state": "waiting_for_reply",
                                        "latest_seq": 1,
                                        "created_at_ms": 0,
                                        "updated_at_ms": 0,
                                    }
                                },
                            })).await?;
                        }
                        _ => {}
                    }
                }
            }
        }
        reader.abort();
        anyhow::Ok(())
    });

    let (client, _) = WsDaemonClient::connect_with_token(addr, token).await?;
    let client = std::sync::Arc::new(client);
    let open_client = std::sync::Arc::clone(&client);
    let open = tokio::spawn(async move { open_client.packages_list().await });
    let first = seen_rx.recv().await.context("open request")?;
    assert_eq!(first["method"], "packages.list");

    let too_large_text = prompt_text_with_encoded_request_size(3, MAX_FRAME_SIZE_BYTES + 1)?;
    let error = client
        .session_prompt(SessionPromptParams {
            attachments: Vec::new(),
            mode: zaino_protocol::PromptMode::Immediate,
            session_id: "sess-1".to_owned(),
            text: too_large_text,
            paths: Vec::new(),
            prompt_id: None,
        })
        .await
        .expect_err("a request above the frame limit must be refused");
    match error {
        DaemonClientError::RequestTooLarge {
            method,
            size,
            limit,
        } => {
            assert_eq!(method, METHOD_SESSION_PROMPT);
            assert_eq!(size, MAX_FRAME_SIZE_BYTES + 1);
            assert_eq!(limit, MAX_FRAME_SIZE_BYTES);
        }
        other => anyhow::bail!("expected RequestTooLarge, got {other:?}"),
    }

    if release_tx.send(()).is_err() {
        anyhow::bail!("open request finished early");
    }
    let open = tokio::time::timeout(Duration::from_secs(5), open).await???;
    assert_eq!(open.packages.len(), 0);

    let at_limit_text = prompt_text_with_encoded_request_size(4, MAX_FRAME_SIZE_BYTES)?;
    client
        .session_prompt(SessionPromptParams {
            attachments: Vec::new(),
            mode: zaino_protocol::PromptMode::Immediate,
            session_id: "sess-1".to_owned(),
            text: at_limit_text.clone(),
            paths: Vec::new(),
            prompt_id: None,
        })
        .await?;
    let next = seen_rx.recv().await.context("prompt at the limit")?;
    assert_eq!(next["method"], METHOD_SESSION_PROMPT);
    assert_eq!(next["params"]["text"], at_limit_text);

    drop(client);
    server.abort();
    Ok(())
}

#[tokio::test]
#[expect(
    clippy::disallowed_methods,
    reason = "Integration test WebSocket server accepts raw connections"
)]
async fn client_rejects_missing_or_wrong_nonce_daemon_proof() -> anyhow::Result<()> {
    let token = "synthetic-client-test-key"; // secret-scan:allow
    for include_proof in [false, true] {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await?;
            let mut socket = tokio_tungstenite::accept_async(stream).await?;
            let frame = socket.next().await.context("initialize request")??;
            let request: Value = serde_json::from_str(frame.to_text()?)?;
            assert_eq!(request["method"], METHOD_INITIALIZE);
            let mut nonce: [u8; 32] = serde_json::from_value(request["params"]["nonce"].clone())?;
            nonce[0] ^= 1;
            let mut result = json!({
                "protocol_version": PROTOCOL_VERSION,
                "daemon_version": "test",
                "capabilities": {
                    "live_notifications": true, "agent_config": true,
                    "skill_packages": true, "store_sync": true, "supported_harnesses": []
                }
            });
            if include_proof {
                result["daemon_proof"] =
                    serde_json::to_value(DaemonAuth::new(token).daemon_proof(&nonce))?;
            }
            socket
                .send(Message::Text(
                    json!({
                        "jsonrpc": "2.0", "id": request["id"], "result": result,
                    })
                    .to_string()
                    .into(),
                ))
                .await?;
            Ok::<_, anyhow::Error>(())
        });

        let result = WsDaemonClient::connect_with_token(addr, token).await;
        tokio::time::timeout(Duration::from_secs(5), server).await???;
        assert!(matches!(result, Err(DaemonClientError::InvalidDaemonProof)));
    }
    Ok(())
}

#[tokio::test]
async fn mock_daemon_client_supports_offline_and_notifications() -> anyhow::Result<()> {
    let mock = MockDaemonClient::new();
    let init = mock.initialize().await?;
    assert_eq!(init.protocol_version.as_u32(), PROTOCOL_VERSION);

    mock.set_offline(Some("daemon stopped".to_owned()));
    let Err(err) = mock.initialize().await else {
        anyhow::bail!("offline error expected");
    };
    assert!(err.to_string().contains("daemon stopped"));

    let mut rx = mock.subscribe_notifications();
    mock.emit_notification(DaemonNotification::ConfigChanged(
        zaino_protocol::ConfigChangedNotification {
            paths: vec!["rules/test.md".to_owned()],
            reason: "filesystem".to_owned(),
        },
    ));
    let notif = rx.recv().await?;
    assert!(matches!(notif, DaemonNotification::ConfigChanged(_)));
    Ok(())
}

#[tokio::test]
async fn mock_daemon_client_archives_only_managed_worktrees() -> anyhow::Result<()> {
    let mock = MockDaemonClient::new();
    let normal = mock
        .workspace_add(zaino_protocol::WorkspaceAddParams {
            path: "/work/normal".into(),
            confirmed_common_dir: None,
        })
        .await?
        .workspace;
    let managed = mock.add_managed_worktree("/work/root/wt", "wt", "feature/one");
    let refused = mock
        .workspace_archive(zaino_protocol::WorkspaceArchiveParams {
            workspace_id: normal.id.clone(),
            confirmation: None,
            force: false,
        })
        .await
        .expect_err("normal workspace archive should fail");
    assert!(
        refused
            .to_string()
            .contains("not a Daemon-managed worktree")
    );

    mock.require_workspace_archive_confirmation(
        &managed.id,
        "worktree has uncommitted changes; confirmation required",
    );
    let refused = mock
        .workspace_archive(zaino_protocol::WorkspaceArchiveParams {
            workspace_id: managed.id.clone(),
            confirmation: None,
            force: false,
        })
        .await
        .expect_err("dirty worktree needs confirmation");
    assert!(refused.to_string().contains("confirmation required"));
    assert_eq!(
        mock.workspace_list().await?.workspaces.len(),
        2,
        "refusal keeps the worktree registered"
    );

    let mut notifications = mock.subscribe_notifications();
    mock.workspace_archive(zaino_protocol::WorkspaceArchiveParams {
        workspace_id: managed.id.clone(),
        confirmation: None,
        force: true,
    })
    .await?;
    let changed = tokio::time::timeout(Duration::from_secs(5), notifications.recv()).await??;
    assert!(matches!(
        changed,
        DaemonNotification::WorkspaceChanged(ref event)
            if event.archived && event.workspace_id == managed.id
    ));
    let listed = mock.workspace_list().await?;
    assert_eq!(listed.workspaces.len(), 1);
    assert_eq!(listed.workspaces[0].id, normal.id);
    assert_eq!(mock.workspace_archive_calls().len(), 3);
    assert!(!mock.workspace_archive_calls()[0].force);
    assert!(!mock.workspace_archive_calls()[1].force);
    assert!(mock.workspace_archive_calls()[2].force);
    Ok(())
}

#[tokio::test]
async fn files_view_model_uses_mock_daemon_client_for_list_read_and_drift_actions()
-> anyhow::Result<()> {
    let mock = MockDaemonClient::new();
    mock.set_config_entries(ConfigListResult {
        entries: vec![
            StoreEntrySummary {
                path: "rules/style.md".to_owned(),
                category: ConfigCategoryKind::Rules,
                name: "style".to_owned(),
                approx_tokens: Some(42),
                drifted: true,
                native_path: Some("/home/user/.claude/rules/style.md".to_owned()),
                one_to_one: true,
                adopt_into_source: true,
            },
            StoreEntrySummary {
                path: "settings.toml".to_owned(),
                category: ConfigCategoryKind::Settings,
                name: "settings".to_owned(),
                approx_tokens: None,
                drifted: false,
                native_path: None,
                one_to_one: false,
                adopt_into_source: false,
            },
        ],
    });
    mock.set_file_content(
        "rules/style.md",
        "---\nname: style\ndescription: House style\n---\n# Style\n",
    );

    let list = mock.config_list(ConfigListParams::default()).await?;
    let mut model = FilesModel::new();
    let selected = model
        .set_entries_and_pick(list)
        .context("first Store entry selected")?;
    assert_eq!(selected, "rules/style.md");
    assert_eq!(model.drift_count(), 1);

    let read = mock
        .config_read(ConfigReadParams {
            path: selected.clone(),
        })
        .await?;
    model.apply_content(&read.content);
    let detail = model.detail().context("detail parsed")?;
    assert_eq!(detail.parsed.frontmatter.rows[0].key, "name");

    let regenerate = model.regenerate_params().context("regenerate params")?;
    mock.config_regenerate(regenerate).await?;
    let adopt = model.adopt_params().context("adopt params")?;
    mock.config_adopt(adopt).await?;
    let write_back = model
        .adopt_into_source_params()
        .context("write-back params")?;
    mock.config_adopt_into_source(write_back.clone()).await?;

    assert_eq!(mock.regenerate_calls().len(), 1);
    assert_eq!(mock.adopt_calls().len(), 1);
    assert_eq!(mock.adopt_into_source_calls(), [write_back]);
    Ok(())
}

#[tokio::test]
async fn launch_reports_spawn_error_when_daemon_binary_is_missing() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let data_dir = tmp.path().join("data");
    write_token(&data_dir)?;

    // A free port with nothing listening makes the first connect fail with ConnectionRefused.
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let bind_addr = listener.local_addr()?;
    drop(listener);

    let config = DaemonLaunchConfig {
        bind_addr,
        data_dir,
        daemon_bin: Some(tmp.path().join("missing-zaino-daemon")),
        startup_timeout: Duration::from_millis(50),
        env_overrides: Vec::new(),
    };

    let result = connect_or_launch(&config).await;
    assert!(matches!(result, Err(DaemonLaunchError::Spawn { .. })));
    Ok(())
}

#[tokio::test]
async fn launch_returns_non_refused_connect_errors_instead_of_spawning() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let data_dir = tmp.path().join("data");
    write_token(&data_dir)?;

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let bind_addr = listener.local_addr()?;
    let _accept = std::thread::spawn(move || {
        if let Ok((stream, _)) = listener.accept() {
            drop(stream);
        }
    });

    let config = DaemonLaunchConfig {
        bind_addr,
        data_dir,
        daemon_bin: Some(tmp.path().join("missing-zaino-daemon")),
        startup_timeout: Duration::from_millis(50),
        env_overrides: Vec::new(),
    };

    let result = connect_or_launch(&config).await;
    assert!(matches!(result, Err(DaemonLaunchError::Client(_))));
    Ok(())
}

fn write_token(data_dir: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(data_dir)?;
    let path = data_dir.join("auth-token");
    std::fs::write(&path, "client-it-token")?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }

    Ok(())
}

#[tokio::test]
async fn ws_daemon_client_auto_starts_live_daemon_and_receives_watch_notifications()
-> anyhow::Result<()> {
    let daemon_bin = resolve_or_build_daemon_bin()?;
    let tmp = TempDir::new()?;
    let home_dir = tmp.path().join("home");
    let store_dir = tmp.path().join("store");
    let config_dir = tmp.path().join("config");
    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&home_dir)?;
    std::fs::create_dir_all(&config_dir)?;
    std::fs::create_dir_all(&data_dir)?;

    let init_out = Command::new(&daemon_bin)
        .args(["init", "--machine", "client-it"])
        .env_remove("ZAINO_ROLE")
        .env("ZAINO_HOME", &home_dir)
        .env("ZAINO_STORE_DIR", &store_dir)
        .env("ZAINO_CONFIG_DIR", &config_dir)
        .env("ZAINO_DATA_DIR", &data_dir)
        .output()?;
    anyhow::ensure!(
        init_out.status.success(),
        "zaino-daemon init failed: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );

    let free_port = allocate_free_loopback_port()?;
    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), free_port);

    let launch_cfg = DaemonLaunchConfig {
        bind_addr,
        data_dir: data_dir.clone(),
        daemon_bin: Some(daemon_bin),
        startup_timeout: Duration::from_secs(10),
        env_overrides: vec![
            ("ZAINO_HOME".to_owned(), home_dir.display().to_string()),
            (
                "ZAINO_STORE_DIR".to_owned(),
                store_dir.display().to_string(),
            ),
            (
                "ZAINO_CONFIG_DIR".to_owned(),
                config_dir.display().to_string(),
            ),
            ("ZAINO_DATA_DIR".to_owned(), data_dir.display().to_string()),
            ("ZAINO_ROLE".to_owned(), "Default".to_owned()),
        ],
    };

    // Let the subprocess bind first, then fail when it tries to create its token directory.
    std::fs::remove_dir(&data_dir)?;
    std::fs::write(&data_dir, b"startup obstruction")?;
    let failed =
        tokio::time::timeout(Duration::from_secs(5), connect_or_launch(&launch_cfg)).await?;
    let Err(DaemonLaunchError::ExitedEarly { status, stderr }) = failed else {
        anyhow::bail!("expected an early Daemon exit: {failed:?}");
    };
    assert!(status.ends_with('1'), "{status}");
    assert!(stderr.contains("auth token"), "{stderr}");
    assert!(
        stderr.contains(data_dir.to_str().context("data directory text")?),
        "{stderr}"
    );
    assert_eq!(std::fs::read(&data_dir)?, b"startup obstruction");
    drop(TcpListener::bind(bind_addr).context("failed startup released the listener")?);
    std::fs::remove_file(&data_dir)?;
    std::fs::create_dir(&data_dir)?;

    let launched = connect_or_launch(&launch_cfg).await?;
    assert!(launched.process.is_some(), "expected child process launch");
    assert_eq!(launched.init.protocol_version.as_u32(), PROTOCOL_VERSION);
    assert_eq!(launched.init.machine.as_deref(), Some("client-it"));

    // Verify daemon.status RPC round-trip.
    let status = launched.client.daemon_status().await?;
    assert_eq!(status.machine.as_deref(), Some("client-it"));
    assert_eq!(status.protocol_version.as_u32(), PROTOCOL_VERSION);

    // Subscribe to live notifications before mutating the Store on disk.
    let mut rx = launched.client.subscribe_notifications();

    let rule_path = store_dir.join("rules").join("client-live-test.md");
    let rules_dir = rule_path.parent().context("rules parent")?;
    std::fs::create_dir_all(rules_dir)?;
    std::fs::write(&rule_path, "# Client live watch test\n")?;

    // Verify config.list RPC round-trip sees the new Store file.
    let list = launched
        .client
        .config_list(ConfigListParams::default())
        .await?;
    assert!(
        list.entries
            .iter()
            .any(|entry| entry.path == "rules/client-live-test.md"),
        "expected rules/client-live-test.md in {:?}",
        list.entries
    );

    // Verify live file-watch notification (`config.changed`).
    let notif = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match rx.recv().await {
                Ok(DaemonNotification::ConfigChanged(ev)) => return Ok(ev),
                Ok(_) => {}
                Err(err) => return Err(err),
            }
        }
    })
    .await??;
    assert_ne!(notif.paths.len(), 0);

    // This Client and this Daemon both know `lists.changed`.
    assert!(launched.init.capabilities.list_notifications);
    let repo = tmp.path().join("repo");
    anyhow::ensure!(
        Command::new("git")
            .args(["init", "-b", "main"])
            .arg(&repo)
            .output()?
            .status
            .success(),
        "git init failed"
    );
    launched
        .client
        .workspace_add(zaino_protocol::WorkspaceAddParams {
            path: repo.display().to_string(),
            confirmed_common_dir: None,
        })
        .await?;
    tokio::time::timeout(Duration::from_secs(5), async {
        while rx.recv().await? != DaemonNotification::ListsChanged {}
        Ok::<_, tokio::sync::broadcast::error::RecvError>(())
    })
    .await??;

    // Request shutdown and verify the closed transport reaches the offline state.
    assert!(launched.client.daemon_shutdown().await?.accepted);
    let closed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match rx.recv().await {
                Ok(notification @ DaemonNotification::ConnectionClosed { .. }) => {
                    return Ok(notification);
                }
                Ok(_) => {}
                Err(err) => return Err(err),
            }
        }
    })
    .await??;
    let mut connection = ConnectionState::default();
    connection.mark_connected(launched.init.clone());
    connection.apply_notification(&closed);
    assert!(connection.is_offline());
    let token_path = data_dir.join("auth-token");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match token_path.try_exists() {
                Ok(false) => break,
                Ok(true) => {}
                // Windows reports a file with a pending delete as access denied for a short time.
                Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {}
                Err(err) => return Err(err),
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok::<_, std::io::Error>(())
    })
    .await??;
    Ok(())
}

/// How a fake Daemon treats one accepted connection.
#[derive(Clone, Copy)]
enum FakePeer {
    /// Closes the connection, as a Daemon that is stopping does.
    Reset,
    /// Refuses the token.
    Unauthorized,
    /// Answers `initialize` with a valid proof for this token.
    Ready,
}

/// Serves one connection per entry of `peers`, then releases the port.
#[expect(
    clippy::disallowed_methods,
    reason = "Integration test WebSocket server accepts raw connections"
)]
async fn fake_daemon(
    peers: Vec<FakePeer>,
) -> anyhow::Result<(SocketAddr, tokio::task::JoinHandle<anyhow::Result<()>>)> {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(async move {
        for peer in peers {
            let (mut stream, _) = listener.accept().await?;
            match peer {
                // Zero linger makes the close an abortive reset.
                FakePeer::Reset => stream.set_zero_linger()?,
                FakePeer::Unauthorized => {
                    let mut request = [0; 4096];
                    anyhow::ensure!(stream.read(&mut request).await? > 0, "no upgrade request");
                    stream
                        .write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n")
                        .await?;
                }
                FakePeer::Ready => {
                    let mut socket = tokio_tungstenite::accept_async(stream).await?;
                    let frame = socket.next().await.context("initialize request")??;
                    let request: Value = serde_json::from_str(frame.to_text()?)?;
                    let nonce: [u8; 32] =
                        serde_json::from_value(request["params"]["nonce"].clone())?;
                    let result = json!({
                        "protocol_version": PROTOCOL_VERSION,
                        "daemon_version": "test",
                        "capabilities": {
                            "live_notifications": true, "agent_config": true,
                            "skill_packages": true, "store_sync": true,
                            "supported_harnesses": []
                        },
                        "daemon_proof": DaemonAuth::new("client-it-token").daemon_proof(&nonce),
                    });
                    socket
                        .send(Message::Text(
                            json!({"jsonrpc": "2.0", "id": request["id"], "result": result})
                                .to_string()
                                .into(),
                        ))
                        .await?;
                }
            }
        }
        Ok(())
    });
    Ok((addr, server))
}

fn restart_config(dir: &Path, bind_addr: SocketAddr) -> DaemonLaunchConfig {
    DaemonLaunchConfig {
        bind_addr,
        data_dir: dir.join("data"),
        // A start attempt fails with `Spawn`, which shows when the Client tries one.
        daemon_bin: Some(dir.join("missing-zaino-daemon")),
        startup_timeout: Duration::from_millis(50),
        env_overrides: Vec::new(),
    }
}

#[tokio::test]
async fn restart_tries_again_while_the_old_daemon_resets_connections() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    write_token(&tmp.path().join("data"))?;
    let (addr, server) =
        fake_daemon(vec![FakePeer::Reset, FakePeer::Reset, FakePeer::Ready]).await?;

    let launched = connect_after_restart(
        &restart_config(tmp.path(), addr),
        None,
        Duration::from_secs(20),
    )
    .await?;

    assert!(launched.process.is_none());
    tokio::time::timeout(Duration::from_secs(5), server).await???;
    Ok(())
}

#[tokio::test]
async fn restart_starts_a_daemon_only_after_the_old_one_released_the_port() -> anyhow::Result<()> {
    for with_token in [true, false] {
        let tmp = TempDir::new()?;
        if with_token {
            write_token(&tmp.path().join("data"))?;
        }
        let (addr, server) = fake_daemon(vec![FakePeer::Reset; 3]).await?;

        let result = connect_after_restart(
            &restart_config(tmp.path(), addr),
            None,
            Duration::from_secs(20),
        )
        .await;

        assert!(
            matches!(result, Err(DaemonLaunchError::Spawn { .. })),
            "{result:?}"
        );
        assert!(
            server.is_finished(),
            "started before the old Daemon stopped"
        );
        server.await??;
    }
    Ok(())
}

#[tokio::test]
async fn restart_reports_an_old_daemon_that_does_not_stop() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    // No token file, and a listener that never goes away.
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;

    let result = connect_after_restart(
        &restart_config(tmp.path(), listener.local_addr()?),
        None,
        Duration::from_millis(200),
    )
    .await;

    assert!(
        matches!(result, Err(DaemonLaunchError::RestartTimeout { .. })),
        "{result:?}"
    );
    Ok(())
}

#[tokio::test]
async fn restart_refuses_a_wrong_token_at_once() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    write_token(&tmp.path().join("data"))?;
    // A second attempt would find the port closed and end in `Spawn`.
    let (addr, server) = fake_daemon(vec![FakePeer::Unauthorized]).await?;

    let result = connect_after_restart(
        &restart_config(tmp.path(), addr),
        None,
        Duration::from_secs(20),
    )
    .await;

    assert!(
        matches!(
            result,
            Err(DaemonLaunchError::Client(DaemonClientError::Connect { .. }))
        ),
        "{result:?}"
    );
    server.await??;
    Ok(())
}

#[tokio::test]
async fn twenty_restarts_in_a_row_bring_the_client_back() -> anyhow::Result<()> {
    let daemon = resolve_or_build_daemon_bin()?;
    let tmp = TempDir::new()?;
    let data_dir = tmp.path().join("data");
    let env = vec![
        ("ZAINO_HOME".to_owned(), tmp.path().display().to_string()),
        ("ZAINO_DATA_DIR".to_owned(), data_dir.display().to_string()),
        (
            "ZAINO_STORE_DIR".to_owned(),
            tmp.path().join("store").display().to_string(),
        ),
        (
            "ZAINO_CONFIG_DIR".to_owned(),
            tmp.path().join("config").display().to_string(),
        ),
        ("ZAINO_ROLE".to_owned(), "Default".to_owned()),
    ];
    let init = Command::new(&daemon)
        .args(["init", "--machine", "restart-it"])
        .envs(env.clone())
        .output()?;
    anyhow::ensure!(init.status.success(), "init failed");
    let config = DaemonLaunchConfig {
        bind_addr: SocketAddr::from((Ipv4Addr::LOCALHOST, allocate_free_loopback_port()?)),
        data_dir,
        daemon_bin: Some(daemon),
        startup_timeout: Duration::from_secs(10),
        env_overrides: env,
    };
    let mut launched = connect_or_launch(&config).await?;

    for attempt in 0..20 {
        assert!(launched.client.daemon_restart().await?.accepted);
        launched = connect_after_restart(&config, launched.process, Duration::from_secs(30))
            .await
            .with_context(|| format!("restart {attempt}"))?;
        assert!(launched.process.is_some(), "restart {attempt} reused");
        assert_eq!(launched.init.machine.as_deref(), Some("restart-it"));
    }
    Ok(())
}

/// Writes a fake `ssh` that validates arguments and runs the local Bridge.
fn write_fake_ssh(dir: &Path) -> anyhow::Result<PathBuf> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let fake = dir.join("ssh");
        std::fs::write(
            &fake,
            r#"#!/bin/sh
[ "$#" = 8 ] || exit 1
[ "$1" = -T ] || exit 1
[ "$2" = -oBatchMode=yes ] || exit 1
[ "$3" = -oServerAliveInterval=15 ] || exit 1
[ "$4" = -oServerAliveCountMax=3 ] || exit 1
[ "$5" = -oConnectTimeout=5 ] || exit 1
[ "$6" = user@remote ] || exit 1
[ "$7" = zaino-daemon ] || exit 1
[ "$8" = bridge ] || exit 1
exec "$DAEMON" bridge
"#,
        )?;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700))?;
        Ok(fake)
    }
    #[cfg(windows)]
    {
        let fake = dir.join("ssh.cmd");
        std::fs::write(
            &fake,
            "@echo off\r\n\
if not \"%~1\"==\"-T\" exit /b 1\r\n\
if not \"%~2\"==\"-oBatchMode=yes\" exit /b 1\r\n\
if not \"%~3\"==\"-oServerAliveInterval=15\" exit /b 1\r\n\
if not \"%~4\"==\"-oServerAliveCountMax=3\" exit /b 1\r\n\
if not \"%~5\"==\"-oConnectTimeout=5\" exit /b 1\r\n\
if not \"%~6\"==\"user@remote\" exit /b 1\r\n\
if not \"%~7\"==\"zaino-daemon\" exit /b 1\r\n\
if not \"%~8\"==\"bridge\" exit /b 1\r\n\
if not \"%~9\"==\"\" exit /b 1\r\n\
\"%DAEMON%\" bridge\r\n",
        )?;
        Ok(fake)
    }
}

pub(super) fn process_exists(pid: u32) -> anyhow::Result<bool> {
    #[cfg(unix)]
    {
        let pid = i32::try_from(pid)?;
        Ok(nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok())
    }
    #[cfg(windows)]
    {
        let out = Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()?;
        anyhow::ensure!(out.status.success(), "tasklist failed");
        let pid = pid.to_string();
        Ok(String::from_utf8_lossy(&out.stdout)
            .split_whitespace()
            .any(|word| word == pid))
    }
}

#[tokio::test]
async fn ssh_bridge_reconnects_and_receives_store_events() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let daemon = resolve_or_build_daemon_bin()?;
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, allocate_free_loopback_port()?));
    let store = tmp.path().join("store");
    let data = tmp.path().join("data");
    let env = vec![
        ("ZAINO_HOME".to_owned(), tmp.path().display().to_string()),
        ("ZAINO_DATA_DIR".to_owned(), data.display().to_string()),
        ("ZAINO_STORE_DIR".to_owned(), store.display().to_string()),
        (
            "ZAINO_CONFIG_DIR".to_owned(),
            tmp.path().join("config").display().to_string(),
        ),
    ];
    let init = Command::new(&daemon)
        .args(["init", "--machine", "remote"])
        .envs(env.clone())
        .output()?;
    anyhow::ensure!(init.status.success(), "init failed");
    let live = connect_or_launch(&DaemonLaunchConfig {
        bind_addr: addr,
        data_dir: data,
        daemon_bin: Some(daemon.clone()),
        startup_timeout: Duration::from_secs(10),
        env_overrides: env.clone(),
    })
    .await?;
    let fake = write_fake_ssh(tmp.path())?;
    for attempt in 0..2 {
        let mut ssh = tokio::process::Command::new(&fake);
        ssh.envs(env.clone())
            .env("DAEMON", &daemon)
            .env("ZAINO_BIND", addr.to_string());
        let (client, init) = WsDaemonClient::connect_ssh(ssh, "user@remote").await?;
        let pid = client.ssh_child_pid().context("SSH child pid")?;
        assert_eq!(init.machine.as_deref(), Some("remote"));
        // Settings competes with the other startup requests on the same connection.
        let (sync, usage, workspaces, lineups, status) = tokio::join!(
            biased;
            client.sync_status(),
            client.usage_get(),
            client.workspace_list(),
            client.lineup_list(),
            client.daemon_status(),
        );
        assert_eq!(status?.machine, init.machine);
        sync?;
        usage?;
        workspaces?;
        lineups?;
        let mut events = client.subscribe_notifications();
        std::fs::create_dir_all(store.join("rules"))?;
        std::fs::write(store.join(format!("rules/remote-{attempt}.md")), "# Remote")?;
        tokio::time::timeout(Duration::from_secs(5), async {
            while !matches!(events.recv().await?, DaemonNotification::ConfigChanged(_)) {}
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        drop(client);
        tokio::time::timeout(Duration::from_secs(5), async {
            while process_exists(pid)? {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        assert_eq!(
            live.client.daemon_status().await?.machine.as_deref(),
            Some("remote")
        );
    }
    Ok(())
}

#[cfg(unix)]
fn write_failing_ssh(
    dir: &Path,
    name: &str,
    stdout_line: Option<&str>,
    stderr_line: Option<&str>,
    exit_code: u8,
) -> anyhow::Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;

    let fake = dir.join(name);
    let mut script = String::from("#!/bin/sh\n");
    if let Some(line) = stdout_line {
        script.push_str("printf '%s\\n' '");
        script.push_str(line);
        script.push_str("'\n");
    }
    if let Some(line) = stderr_line {
        script.push_str("printf '%s\\n' '");
        script.push_str(line);
        script.push_str("' >&2\n");
    }
    script.push_str("exit ");
    script.push_str(&exit_code.to_string());
    script.push('\n');
    std::fs::write(&fake, script)?;
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700))?;
    Ok(fake)
}

#[cfg(windows)]
fn write_failing_ssh(
    dir: &Path,
    name: &str,
    stdout_line: Option<&str>,
    stderr_line: Option<&str>,
    exit_code: u8,
) -> anyhow::Result<PathBuf> {
    let fake = dir.join(format!("{name}.cmd"));
    let mut script = String::from("@echo off\r\n");
    if let Some(line) = stdout_line {
        script.push_str("echo ");
        script.push_str(line);
        script.push_str("\r\n");
    }
    if let Some(line) = stderr_line {
        script.push_str("echo ");
        script.push_str(line);
        script.push_str(" 1>&2\r\n");
    }
    script.push_str("exit /b ");
    script.push_str(&exit_code.to_string());
    script.push_str("\r\n");
    std::fs::write(&fake, script)?;
    Ok(fake)
}

#[tokio::test]
async fn ssh_bridge_error_contains_last_stderr_lines() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let fake = write_failing_ssh(
        tmp.path(),
        "ssh-stderr",
        None,
        Some("Permission denied (publickey)."),
        255,
    )?;
    let err = WsDaemonClient::connect_ssh(tokio::process::Command::new(fake), "user@remote")
        .await
        .err()
        .context("unexpected SSH success")?;
    let message = err.to_string();
    assert!(
        message.contains("Permission denied (publickey)."),
        "{message}"
    );
    assert!(
        message.contains("SSH authentication and the host key"),
        "{message}"
    );
    assert!(
        message.contains("Interactive prompts are disabled"),
        "{message}"
    );
    Ok(())
}

#[tokio::test]
async fn ssh_bridge_error_names_stdout_text_before_the_first_frame() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let fake = write_failing_ssh(
        tmp.path(),
        "ssh-stdout",
        Some("Welcome to remote shell"),
        None,
        255,
    )?;
    let err = WsDaemonClient::connect_ssh(tokio::process::Command::new(fake), "user@remote")
        .await
        .err()
        .context("unexpected SSH success")?;
    let message = err.to_string();
    assert!(message.contains("stdout"), "{message}");
    assert!(message.contains("Welcome to remote shell"), "{message}");
    assert!(
        message.contains("Interactive prompts are disabled"),
        "{message}"
    );
    Ok(())
}

#[tokio::test]
async fn ssh_bridge_reports_login_checks_on_early_exit() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let ssh = tokio::process::Command::new(write_fake_ssh(tmp.path())?);
    // The fake rejects any destination other than user@remote before starting the Bridge.
    let err = WsDaemonClient::connect_ssh(ssh, "unknown")
        .await
        .err()
        .context("unexpected SSH success")?;
    assert!(
        err.to_string()
            .contains("SSH authentication and the host key")
    );
    Ok(())
}

#[tokio::test]
async fn ssh_bridge_rejects_options_before_spawning() {
    for destination in ["", "-oProxyCommand=bad", "a b", "a\nb", "host;bad"] {
        let err =
            WsDaemonClient::connect_ssh(tokio::process::Command::new("missing-ssh"), destination)
                .await
                .unwrap_err();
        assert!(err.to_string().contains("invalid SSH destination"));
    }
}

#[test]
fn ssh_bridge_version_error_identifies_both_peers() {
    let message = DaemonClientError::IncompatibleProtocolVersion {
        received: 12,
        expected: 11,
    }
    .to_string();
    assert!(
        message.contains("Client 11") && message.contains("Daemon 12"),
        "{message}"
    );
}

fn allocate_free_loopback_port() -> anyhow::Result<u16> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    Ok(listener.local_addr()?.port())
}

const DAEMON_BUILD_TIMEOUT: Duration = Duration::from_secs(300);

pub(super) fn resolve_or_build_daemon_bin() -> anyhow::Result<PathBuf> {
    if let Some(bin) = resolve_env_bin("ZAINO_DAEMON_BIN")? {
        return Ok(bin);
    }
    let (workspace_root, target_dir) = workspace_and_target_dir()?;
    build_daemon_binary(&workspace_root)?;
    resolve_built_bin(
        &target_dir,
        if cfg!(windows) {
            "zaino-daemon.exe"
        } else {
            "zaino-daemon"
        },
    )
}

#[cfg(windows)]
pub(super) fn resolve_or_build_fake_acp_bin() -> anyhow::Result<PathBuf> {
    if let Some(bin) = resolve_env_bin("ZAINO_FAKE_ACP_BIN")? {
        return Ok(bin);
    }
    let (workspace_root, target_dir) = workspace_and_target_dir()?;
    build_daemon_binary(&workspace_root)?;
    resolve_built_bin(
        &target_dir,
        if cfg!(windows) {
            "fake-acp-agent.exe"
        } else {
            "fake-acp-agent"
        },
    )
}

fn resolve_env_bin(var_name: &str) -> anyhow::Result<Option<PathBuf>> {
    let Some(value) = std::env::var_os(var_name) else {
        return Ok(None);
    };
    anyhow::ensure!(!value.is_empty(), "{var_name} is set but empty");
    let path = PathBuf::from(value);
    anyhow::ensure!(
        path.is_file(),
        "{var_name} points to missing file: {}",
        path.display()
    );
    Ok(Some(path))
}

fn workspace_and_target_dir() -> anyhow::Result<(PathBuf, PathBuf)> {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .context("workspace root")?
        .to_path_buf();
    let target_dir = match std::env::var_os("CARGO_TARGET_DIR") {
        Some(dir) => {
            let dir = PathBuf::from(dir);
            if dir.is_absolute() {
                dir
            } else {
                workspace_root.join(dir)
            }
        }
        None => workspace_root.join("target"),
    };
    Ok((workspace_root, target_dir))
}

fn resolve_built_bin(target_dir: &Path, exe_name: &str) -> anyhow::Result<PathBuf> {
    let candidate = target_dir.join("debug").join(exe_name);
    anyhow::ensure!(
        candidate.is_file(),
        "{exe_name} not found at {} after build",
        candidate.display()
    );
    Ok(candidate)
}

#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
fn build_daemon_binary(workspace_root: &Path) -> anyhow::Result<()> {
    let cargo_bin = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let stderr_file = tempfile::NamedTempFile::new()?;
    let mut child = Command::new(cargo_bin)
        .current_dir(workspace_root)
        .args([
            "build",
            "--locked",
            "-p",
            "zaino-daemon",
            "--bin",
            "zaino-daemon",
            "--bin",
            "fake-acp-agent",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(stderr_file.reopen()?))
        .spawn()
        .context("spawn cargo build for zaino-daemon")?;

    let deadline = Instant::now() + DAEMON_BUILD_TIMEOUT;
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .context("poll cargo build for zaino-daemon")?
        {
            break status;
        }
        if Instant::now() >= deadline {
            if let Err(err) = child.kill() {
                anyhow::bail!(
                    "zaino-daemon build timed out and could not be killed: {err}\n{}",
                    read_stderr(stderr_file.path())
                );
            }
            if let Err(err) = child.wait() {
                anyhow::bail!(
                    "zaino-daemon build timed out and could not be reaped: {err}\n{}",
                    read_stderr(stderr_file.path())
                );
            }
            anyhow::bail!(
                "zaino-daemon build timed out after {}s\n{}",
                DAEMON_BUILD_TIMEOUT.as_secs(),
                read_stderr(stderr_file.path())
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    };

    anyhow::ensure!(
        status.success(),
        "zaino-daemon build failed ({status})\n{}",
        read_stderr(stderr_file.path())
    );
    Ok(())
}

fn read_stderr(path: &Path) -> String {
    match std::fs::read_to_string(path) {
        Ok(stderr) => stderr,
        Err(err) => format!("<failed to read build stderr: {err}>"),
    }
}
