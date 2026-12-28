use base64::Engine as _;
use zaino_config::estimate_tokens;
use zaino_protocol::{
    EffectiveComputeResult, LoadTimingKind, METHOD_EFFECTIVE_COMPUTE, TokenEstimateDto,
};

use super::*;

fn tiny_png(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    bytes.extend_from_slice(&13u32.to_be_bytes());
    bytes.extend_from_slice(b"IHDR");
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
    bytes.extend_from_slice(&0u32.to_be_bytes());
    bytes
}

fn read_mcp_servers(home: &Path) -> anyhow::Result<Value> {
    let launch: Value =
        serde_json::from_slice(&std::fs::read(home.join("repo/launch-record.json"))?)?;
    let path = Path::new(
        launch["argv"]
            .as_array()
            .and_then(|args| args.last())
            .and_then(Value::as_str)
            .context("config dir")?,
    )
    .join("config/mcp_config.json");
    let config: Value = serde_json::from_slice(&std::fs::read(path)?)?;
    Ok(config["mcpServers"].clone())
}

async fn post_url(
    url: &str,
    auth: &str,
    method: &str,
    params: Value,
) -> anyhow::Result<reqwest::Response> {
    Ok(reqwest::Client::builder()
        .no_proxy()
        .timeout(WATCHDOG)
        .build()?
        .post(url)
        .header("Authorization", auth)
        .header("Content-Type", "application/json")
        .body(json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}).to_string())
        .send()
        .await?)
}

async fn initialize_with_images(
    ws: &mut WsClient,
    id: i64,
    agent_images: bool,
) -> anyhow::Result<Value> {
    let mut nonce = [0u8; 32];
    getrandom::fill(&mut nonce)?;
    let reply = send_rpc(
        ws,
        id,
        METHOD_INITIALIZE,
        Some(json!({
            "protocol_version": PROTOCOL_VERSION,
            "nonce": nonce,
            "client_name": "test-client",
            "client_version": "0.1.0",
            "capabilities": {
                "session_progress": true,
                "agent_images": agent_images,"rich_views":agent_images,
                "live_notifications": true,
                "list_notifications": true,
            }
        })),
    )
    .await?;
    assert!(reply["error"].is_null(), "{reply}");
    Ok(reply)
}

async fn assert_display_tokens(
    ws: &mut WsClient,
    home: &Path,
    tools: &[Value],
) -> anyhow::Result<()> {
    let mut tokens = 0;
    for tool in tools {
        let description = tool["description"]
            .as_str()
            .context("display tool description")?;
        tokens += estimate_tokens(description);
    }

    std::fs::write(
        home.join(".zaino/roles/reviewer.toml"),
        "name = 'Reviewer'\ninstructions = 'Review the change.'\n",
    )?;
    for (id, role) in [(4, None), (5, Some("reviewer"))] {
        let reply = send_rpc(
            ws,
            id,
            METHOD_EFFECTIVE_COMPUTE,
            Some(json!({"dir": home.join("repo"), "harness": "agy", "role": role})),
        )
        .await?;
        assert!(reply["error"].is_null(), "{}", reply["error"]);
        let config: EffectiveComputeResult = serde_json::from_value(reply["result"].clone())?;
        assert_eq!(config.role_id.as_deref(), role);
        let display = config
            .rows
            .iter()
            .find(|row| row.name == "display")
            .context("display row")?;
        assert_eq!(display.timing, LoadTimingKind::AtStart);
        assert_eq!(
            display.tokens,
            TokenEstimateDto::Exact { tokens },
            "role {role:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn default_session_gets_display_server_and_cannot_access_orchestration() -> anyhow::Result<()>
{
    let (daemon, mut ws, mut params) = agy_fixture(env!("CARGO_BIN_EXE_fake-acp-agent")).await?;
    let home = daemon.tmp.path();
    agy_test_login(home)?;
    params["role"] = json!("Default");
    let created = send_rpc(&mut ws, 3, METHOD_SESSION_CREATE, Some(params)).await?;
    assert!(created["error"].is_null(), "{created}");

    let servers = read_mcp_servers(home)?;
    assert!(servers["orchestration"].is_null(), "{servers}");
    let display = &servers["display"];
    assert!(display.is_object(), "{servers}");
    let display_url = display["url"].as_str().context("display url")?;
    assert!(display_url.ends_with("/display"), "{display_url}");
    let auth = display["headers"]["Authorization"]
        .as_str()
        .context("display auth")?;

    let listed: Value = serde_json::from_slice(
        &post_url(display_url, auth, "tools/list", json!({}))
            .await?
            .bytes()
            .await?,
    )?;
    let tools = listed["result"]["tools"].as_array().context("tools")?;
    let tool_names: Vec<&str> = tools
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert_eq!(tool_names, vec!["attach_image", "render_view"]);
    assert_display_tokens(&mut ws, home, tools).await?;

    let orch_url = display_url.replace("/display", "/mcp");
    let orch_list = post_url(&orch_url, auth, "tools/list", json!({})).await?;
    assert_eq!(orch_list.status(), 403);
    let orch_call = post_url(
        &orch_url,
        auth,
        "tools/call",
        json!({"name": "create_session", "arguments": {"role": "Default", "prompt": "hi"}}),
    )
    .await?;
    assert_eq!(orch_call.status(), 403);

    Ok(())
}

#[tokio::test]
async fn attach_image_persists_reads_in_chunks_and_survives_source_delete_and_restart()
-> anyhow::Result<()> {
    let (daemon, mut ws, mut params) = agy_fixture(env!("CARGO_BIN_EXE_fake-acp-agent")).await?;
    let home = daemon.tmp.path();
    agy_test_login(home)?;
    params["role"] = json!("Default");
    let created = send_rpc(&mut ws, 3, METHOD_SESSION_CREATE, Some(params)).await?;
    assert!(created["error"].is_null(), "{created}");
    let session_id = created["result"]["session"]["id"]
        .as_str()
        .context("session id")?
        .to_owned();

    let servers = read_mcp_servers(home)?;
    let display_url = servers["display"]["url"].as_str().context("display url")?;
    let auth = servers["display"]["headers"]["Authorization"]
        .as_str()
        .context("display auth")?;

    // Error cases give clear isError responses.
    let missing = home.join("missing.png");
    let fake = home.join("fake.png");
    std::fs::write(&fake, b"not a png")?;
    let huge = home.join("huge.png");
    let mut huge_bytes = tiny_png(8, 8);
    huge_bytes.resize(usize::try_from(zaino_protocol::MAX_IMAGE_BYTES)? + 1, 0);
    std::fs::write(&huge, huge_bytes)?;
    for path in [&missing, home, &fake, &huge] {
        let reply: Value = serde_json::from_slice(
            &post_url(
                display_url,
                auth,
                "tools/call",
                json!({"name": "attach_image", "arguments": {"path": path}}),
            )
            .await?
            .bytes()
            .await?,
        )?;
        assert_eq!(reply["result"]["isError"], json!(true), "{path:?}: {reply}");
    }

    // Valid PNG attachment.
    let src = home.join("shot.png");
    let bytes = tiny_png(640, 480);
    std::fs::write(&src, &bytes)?;
    let attached: Value = serde_json::from_slice(
        &post_url(
            display_url,
            auth,
            "tools/call",
            json!({
                "name": "attach_image",
                "arguments": {"path": src, "caption": "Main view"}
            }),
        )
        .await?
        .bytes()
        .await?,
    )?;
    assert_eq!(attached["result"]["isError"], json!(false), "{attached}");
    let info: Value = serde_json::from_str(
        attached["result"]["content"][0]["text"]
            .as_str()
            .context("tool text")?,
    )?;
    let image_id = info["image_id"].as_str().context("image_id")?.to_owned();
    assert_eq!(info["width"], json!(640));
    assert_eq!(info["height"], json!(480));

    // Delete original file and restart Daemon.
    std::fs::remove_file(&src)?;
    let daemon = daemon.restart().await?;

    // New Client gets structured event.
    let mut new_ws = daemon.connect().await?;
    initialize_with_images(&mut new_ws, 1, true).await?;
    let sub = send_rpc(
        &mut new_ws,
        2,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({"session_id": session_id})),
    )
    .await?;
    let image_event = sub["result"]["events"]
        .as_array()
        .context("events")?
        .iter()
        .find(|ev| ev["event"]["kind"] == "agent_image_attached")
        .context("agent_image_attached event")?;
    assert_eq!(image_event["event"]["image_id"], json!(image_id));
    assert_eq!(image_event["event"]["caption"], json!("Main view"));

    // Old Client gets plain-text fallback.
    let mut old_ws = daemon.connect().await?;
    initialize_with_images(&mut old_ws, 1, false).await?;
    let old_sub = send_rpc(
        &mut old_ws,
        2,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({"session_id": session_id})),
    )
    .await?;
    let fallback_event = old_sub["result"]["events"]
        .as_array()
        .context("old events")?
        .iter()
        .find(|ev| {
            ev["event"]["kind"] == "agent_message_chunk"
                && ev["event"]["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("[Image: Main view"))
        })
        .context("fallback text event")?;
    assert!(fallback_event["event"]["text"].is_string());

    // Chunked read reassembles exact original bytes.
    let mut offset = 0u64;
    let mut rebuilt = Vec::new();
    loop {
        let chunk = send_rpc(
            &mut new_ws,
            3 + i64::try_from(offset)?,
            zaino_protocol::METHOD_SESSION_IMAGE_READ,
            Some(json!({
                "session_id": session_id,
                "image_id": image_id,
                "offset": offset,
                "length": 10
            })),
        )
        .await?;
        assert!(chunk["error"].is_null(), "{chunk}");
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(chunk["result"]["data_base64"].as_str().context("b64")?)?;
        offset += decoded.len() as u64;
        rebuilt.extend(decoded);
        if chunk["result"]["has_more"] != json!(true) {
            break;
        }
    }
    assert_eq!(rebuilt, bytes);

    // Path traversal ID refused.
    let bad = send_rpc(
        &mut new_ws,
        999,
        zaino_protocol::METHOD_SESSION_IMAGE_READ,
        Some(json!({
            "session_id": session_id,
            "image_id": "../secret",
            "offset": 0,
            "length": 10
        })),
    )
    .await?;
    assert!(!bad["error"].is_null(), "{bad}");

    Ok(())
}

#[tokio::test]
async fn display_discovery_works_during_startup_and_mcp_stays_refused() -> anyhow::Result<()> {
    let (daemon, mut ws, mut params) = agy_fixture(env!("CARGO_BIN_EXE_fake-acp-agent")).await?;
    let home = daemon.tmp.path();
    agy_test_login(home)?;
    params["role"] = json!("Default");

    let hold = home.join("repo/.fake-acp-hold-new-session");
    let waiting = home.join("repo/.fake-acp-waiting-new-session");
    std::fs::write(&hold, b"hold")?;

    let mut create_ws = daemon.connect().await?;
    initialize_v3(&mut create_ws, 1).await?;
    let create_task = tokio::spawn(async move {
        send_rpc(&mut create_ws, 2, METHOD_SESSION_CREATE, Some(params)).await
    });

    let deadline = tokio::time::Instant::now() + WATCHDOG;
    while !waiting.exists() {
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "fake_acp_agent never paused in session/new"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    let servers = read_mcp_servers(home)?;
    let display = &servers["display"];
    let display_url = display["url"].as_str().context("display url")?;
    let auth = display["headers"]["Authorization"]
        .as_str()
        .context("display auth")?;

    let init_resp = post_url(
        display_url,
        auth,
        "initialize",
        json!({"protocolVersion":"2025-03-26"}),
    )
    .await?;
    assert_eq!(init_resp.status(), 200, "display initialize during startup");
    let init_body: Value = serde_json::from_slice(&init_resp.bytes().await?)?;
    assert_eq!(init_body["result"]["serverInfo"]["name"], "zaino-display");

    let list_resp = post_url(display_url, auth, "tools/list", json!({})).await?;
    assert_eq!(list_resp.status(), 200, "display tools/list during startup");
    let list_body: Value = serde_json::from_slice(&list_resp.bytes().await?)?;
    let tool_names: Vec<&str> = list_body["result"]["tools"]
        .as_array()
        .context("tools")?
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert_eq!(tool_names, vec!["attach_image", "render_view"]);

    let orch_url = display_url.replace("/display", "/mcp");
    let orch_init = post_url(
        &orch_url,
        auth,
        "initialize",
        json!({"protocolVersion":"2025-03-26"}),
    )
    .await?;
    assert_eq!(orch_init.status(), 403, "/mcp initialize during startup");
    let orch_list = post_url(&orch_url, auth, "tools/list", json!({})).await?;
    assert_eq!(orch_list.status(), 403, "/mcp tools/list during startup");

    std::fs::remove_file(&hold)?;
    let created = create_task.await??;
    assert!(created["error"].is_null(), "{created}");
    let session_id = created["result"]["session"]["id"]
        .as_str()
        .context("session id")?;

    let sub = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({"session_id": session_id})),
    )
    .await?;
    let has_warning = sub["result"]["events"]
        .as_array()
        .context("events")?
        .iter()
        .any(|ev| {
            ev["event"]["kind"] == "agent_update"
                && ev["event"]["update"]["sessionUpdate"] == "warning"
        });
    assert!(
        !has_warning,
        "unexpected discovery warning for Default Session: {sub}"
    );

    Ok(())
}

#[tokio::test]
async fn render_view_history_and_fallback() -> anyhow::Result<()> {
    let (daemon, mut ws, mut params) = agy_fixture(env!("CARGO_BIN_EXE_fake-acp-agent")).await?;
    let home = daemon.tmp.path();
    agy_test_login(home)?;
    params["role"] = json!("Default");
    let created = send_rpc(&mut ws, 3, METHOD_SESSION_CREATE, Some(params)).await?;
    assert!(created["error"].is_null(), "{created}");
    let session_id = created["result"]["session"]["id"]
        .as_str()
        .context("session id")?
        .to_owned();

    let servers = read_mcp_servers(home)?;
    let display_url = servers["display"]["url"].as_str().context("display url")?;
    let auth = servers["display"]["headers"]["Authorization"]
        .as_str()
        .context("display auth")?;

    let listed: Value = serde_json::from_slice(
        &post_url(display_url, auth, "tools/list", json!({}))
            .await?
            .bytes()
            .await?,
    )?;
    let render_view = listed["result"]["tools"]
        .as_array()
        .context("tools")?
        .iter()
        .find(|tool| tool["name"] == "render_view")
        .context("render_view tool")?;
    let description = render_view["description"].as_str().context("description")?;
    assert!(
        description.contains("chart") && description.contains("tabs"),
        "{description}"
    );
    let widget_types =
        render_view["inputSchema"]["properties"]["widgets"]["items"]["properties"]["type"]["enum"]
            .to_string();
    assert!(
        widget_types.contains("chart") && widget_types.contains("tabs"),
        "{widget_types}"
    );
    let nested_tabs = json!({
        "type": "tabs",
        "tabs": [{"label": "L1", "widgets": [{
            "type": "tabs",
            "tabs": [{"label": "L2", "widgets": [{
                "type": "tabs",
                "tabs": [{"label": "L3", "widgets": [{
                    "type": "tabs",
                    "tabs": [{"label": "L4", "widgets": [{"type": "metric", "label": "a", "value": "1"}]}]
                }]}]
            }]}]
        }]}]
    });
    let view = json!({"version":1,"title":"Report","widgets":[
        {"type":"metric","label":"Build","value":"3s"},
        {"type":"chart","unit":"s","bars":[{"label":"a","value":1},{"label":"b","value":-2}]},
        {"type":"tabs","tabs":[{"label":"One","widgets":[{"type":"callout","text":"ok"}]}]}
    ]});
    for args in [
        json!({"version":1,"title":"Report","widgets":[{"type":"file_link","path":"../private.txt"}]}),
        json!({"version":1,"title":"Report","widgets":[nested_tabs]}),
        view.clone(),
    ] {
        let reply: Value = serde_json::from_slice(
            &post_url(
                display_url,
                auth,
                "tools/call",
                json!({"name":"render_view","arguments":args}),
            )
            .await?
            .bytes()
            .await?,
        )?;
        if args == view {
            assert_eq!(reply["result"]["isError"], false, "{reply}");
        } else {
            assert_eq!(reply["result"]["isError"], true);
            assert!(
                reply.to_string().contains("path") || reply.to_string().contains("tabs"),
                "{reply}"
            );
        }
    }
    let daemon = daemon.restart().await?;
    for supported in [true, false] {
        let mut socket = daemon.connect().await?;
        initialize_with_images(&mut socket, 1, supported).await?;
        let sub = send_rpc(
            &mut socket,
            2,
            METHOD_SESSION_SUBSCRIBE,
            Some(json!({"session_id":session_id})),
        )
        .await?;
        let events = sub["result"]["events"].as_array().context("events")?;
        assert!(events.iter().any(|e| if supported {
            e["event"]["view"] == view
        } else {
            e["event"]["text"]
                .as_str()
                .is_some_and(|t| t.contains("Report\nBuild: 3s\na: 1s\nb: -2s\nOne\nok"))
        }));
    }
    Ok(())
}
