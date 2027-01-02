use super::*;

#[tokio::test]
async fn orchestration_requires_role_opt_in() -> anyhow::Result<()> {
    let (daemon, mut ws, mut params) = agy_fixture(env!("CARGO_BIN_EXE_fake-acp-agent")).await?;
    let home = daemon.tmp.path();
    agy_test_login(home)?;
    std::fs::create_dir_all(home.join(".zaino/roles"))?;
    std::fs::write(
        home.join(".zaino/roles/lead.toml"),
        "name = 'Lead'\ninclude_mcp = ['orchestration']\n",
    )?;
    for role in ["Default", "lead"] {
        params["role"] = json!(role);
        let created = send_rpc(&mut ws, 3, METHOD_SESSION_CREATE, Some(params.clone())).await?;
        assert!(created["error"].is_null(), "{created}");
        let launch: Value =
            serde_json::from_slice(&std::fs::read(home.join("repo/launch-record.json"))?)?;
        let path = Path::new(launch["argv"][5].as_str().context("config dir")?)
            .join("config/mcp_config.json");
        let config: Value = if path.exists() {
            serde_json::from_slice(&std::fs::read(path)?)?
        } else {
            Value::Null
        };
        assert_eq!(
            config["mcpServers"]["orchestration"].is_object(),
            role == "lead"
        );
    }
    Ok(())
}
async fn lead() -> anyhow::Result<(SessionTestHarness, WsClient, Value, Value)> {
    lead_with_args(&[]).await
}

async fn lead_with_args(
    extra_args: &[&str],
) -> anyhow::Result<(SessionTestHarness, WsClient, Value, Value)> {
    lead_with_clock(extra_args, None).await
}

async fn lead_with_clock(
    extra_args: &[&str],
    clock: Option<tokio::sync::watch::Receiver<i64>>,
) -> anyhow::Result<(SessionTestHarness, WsClient, Value, Value)> {
    lead_with_settings(extra_args, clock, "").await
}

async fn lead_with_settings(
    extra_args: &[&str],
    clock: Option<tokio::sync::watch::Receiver<i64>>,
    settings: &str,
) -> anyhow::Result<(SessionTestHarness, WsClient, Value, Value)> {
    let mut args = vec![
        "--scenario",
        "orchestration",
        "--record-launch",
        "launch-record.json",
    ];
    args.extend_from_slice(extra_args);
    let (mut daemon, mut ws, mut params) =
        agy_fixture_with_args(env!("CARGO_BIN_EXE_fake-acp-agent"), &args).await?;
    if clock.is_some() {
        daemon.handle.shutdown().await;
        if !settings.is_empty() {
            let path = daemon.tmp.path().join("config/daemon.toml");
            std::fs::write(
                &path,
                format!("{}\n{settings}", std::fs::read_to_string(&path)?),
            )?;
        }
        daemon = SessionTestHarness::start_with_options(
            daemon.tmp, false, None, None, None, None, clock,
        )
        .await?;
        ws = daemon.connect().await?;
        initialize_v3(&mut ws, 1).await?;
    }
    let home = daemon.tmp.path();
    agy_test_login(home)?;
    std::fs::create_dir_all(home.join(".zaino/roles"))?;
    std::fs::write(
        home.join(".zaino/roles/lead.toml"),
        "name = 'Lead'\ninclude_mcp = ['orchestration']\n",
    )?;
    params["role"] = json!("lead");
    let created = send_rpc(&mut ws, 3, METHOD_SESSION_CREATE, Some(params)).await?;
    let server = server_config(home)?;
    Ok((daemon, ws, created["result"]["session"].clone(), server))
}

fn server_config(home: &Path) -> anyhow::Result<Value> {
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
    Ok(config["mcpServers"]["orchestration"].clone())
}

async fn post(server: &Value, method: &str, params: Value) -> anyhow::Result<reqwest::Response> {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    let client = if let Some(client) = CLIENT.get() {
        client
    } else {
        let built = reqwest::Client::builder()
            .no_proxy()
            .timeout(WATCHDOG)
            .build()?;
        CLIENT.get_or_init(|| built)
    };
    Ok(client
        .post(server["url"].as_str().context("url")?)
        .header(
            "Authorization",
            server["headers"]["Authorization"]
                .as_str()
                .context("credential")?,
        )
        .header("Content-Type", "application/json")
        .body(json!({"jsonrpc":"2.0","id":7,"method":method,"params":params}).to_string())
        .send()
        .await?)
}

#[tokio::test]
async fn only_live_callers_can_initialize_orchestration() -> anyhow::Result<()> {
    let (_daemon, mut ws, parent, server) = lead().await?;
    let mut unknown = server.clone();
    unknown["headers"]["Authorization"] = json!("Bearer unknown");
    assert_eq!(post(&unknown, "initialize", json!({})).await?.status(), 401);
    let response: Value = serde_json::from_slice(
        &post(
            &server,
            "initialize",
            json!({"protocolVersion":"2025-03-26"}),
        )
        .await?
        .bytes()
        .await?,
    )?;
    assert_eq!(response["result"]["capabilities"]["tools"], json!({}));
    send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_ARCHIVE,
        Some(json!({"session_id":parent["id"]})),
    )
    .await?;
    assert_eq!(post(&server, "initialize", json!({})).await?.status(), 401);
    Ok(())
}

#[tokio::test]
async fn orchestration_tool_list_has_no_workspace_add() -> anyhow::Result<()> {
    let (_daemon, _, _, server) = lead().await?;
    let listed: Value = serde_json::from_slice(
        &post(&server, "tools/list", json!({}))
            .await?
            .bytes()
            .await?,
    )?;
    let tools = listed["result"]["tools"]
        .as_array()
        .context("tools array")?;
    assert_ne!(tools.len(), 0);
    for tool in tools {
        let name = tool["name"].as_str().unwrap_or_default();
        if matches!(name, "create_heartbeat" | "create_schedule") {
            assert!(tool["inputSchema"]["properties"].get("mode").is_none());
        }
        assert!(
            !matches!(name, "workspace.add" | "workspace_add" | "add_workspace"),
            "unexpected workspace add tool in MCP list: {name}"
        );
        assert!(
            tool["inputSchema"]["properties"]["confirmed_common_dir"].is_null(),
            "unexpected confirmed_common_dir param on MCP tool {name}"
        );
    }
    Ok(())
}
#[tokio::test]
async fn orchestration_requires_exact_host_and_no_origin() -> anyhow::Result<()> {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let (_daemon, _, _, server) = lead().await?;
    let url = reqwest::Url::parse(server["url"].as_str().context("url")?)?;
    let addr = format!("127.0.0.1:{}", url.port().context("port")?);
    for headers in [
        String::new(),
        "Host: evil.test\r\n".into(),
        format!("Host: {addr}\r\nOrigin: null\r\n"),
    ] {
        let mut stream = tokio::net::TcpStream::connect(&addr).await?;
        stream
            .write_all(
                format!("POST /mcp HTTP/1.1\r\n{headers}Content-Length: 0\r\n\r\n").as_bytes(),
            )
            .await?;
        let mut response = String::new();
        tokio::time::timeout(WATCHDOG, stream.read_to_string(&mut response)).await??;
        assert!(response.starts_with("HTTP/1.1 403"));
    }
    Ok(())
}

async fn call(server: &Value, name: &str, arguments: Value) -> anyhow::Result<Value> {
    let reply: Value = serde_json::from_slice(
        &post(
            server,
            "tools/call",
            json!({"name":name,"arguments":arguments}),
        )
        .await?
        .bytes()
        .await?,
    )?;
    anyhow::ensure!(
        reply["result"]["isError"] == false,
        "tool {name} failed: {reply}"
    );
    Ok(serde_json::from_str(
        reply["result"]["content"][0]["text"]
            .as_str()
            .context("missing result")?,
    )?)
}

async fn refused(server: &Value, name: &str, arguments: Value) -> anyhow::Result<String> {
    let reply: Value = serde_json::from_slice(
        &post(
            server,
            "tools/call",
            json!({"name":name,"arguments":arguments}),
        )
        .await?
        .bytes()
        .await?,
    )?;
    assert_eq!(reply["result"]["isError"], true, "{reply}");
    Ok(reply["result"]["content"][0]["text"]
        .as_str()
        .context("missing error")?
        .to_owned())
}

async fn approve(ws: &mut WsClient, kind: &str) -> anyhow::Result<()> {
    let list = send_rpc(ws, 20, "config.approve", Some(json!({"ids":[]}))).await?;
    assert!(list["error"].is_null(), "{list}");
    let item = &list["result"]["pending_approvals"][0];
    assert!(
        item["store_path"]
            .as_str()
            .context("pending script")?
            .ends_with(kind)
    );
    let approved = send_rpc(ws, 21, "config.approve", Some(json!({"ids":[item["id"]]}))).await?;
    assert_eq!(approved["result"]["approved"], 1);
    Ok(())
}

#[tokio::test]
async fn check_runs_in_the_callers_workspace() -> anyhow::Result<()> {
    let (daemon, mut ws, _, server) = lead().await?;
    let repo = daemon.tmp.path().join("repo");
    let config = repo.join("zaino.toml");
    std::fs::write(
        &config,
        "[scripts]\ncheck = 'echo verified && echo ok > ran'\n",
    )?;
    refused(&server, "config.approve", json!({"all":true})).await?;
    let error = refused(&server, "run_check", json!({"approved":true})).await?;
    assert!(error.contains("check") && error.contains("Client"));
    assert!(!repo.join("ran").exists());
    let record: Value = serde_json::from_slice(&std::fs::read(
        daemon.tmp.path().join("data/command-approvals.json"),
    )?)?;
    assert_eq!(record["awaiting_first_generate"], true);
    assert_eq!(record["approved"], json!([]));
    approve(&mut ws, "check").await?;
    let result = call(&server, "run_check", json!({})).await?;
    assert_eq!(result["exit_code"], 0);
    assert_eq!(result["output"].as_str().map(str::trim), Some("verified"));
    assert!(repo.join("ran").is_file());
    std::fs::write(&config, "[scripts]\ncheck = 'echo changed > edited'\n")?;
    refused(&server, "run_check", json!({})).await?;
    assert!(!repo.join("edited").exists());
    #[cfg(unix)]
    {
        std::fs::write(&config, "[scripts]\ncheck = 'env | cut -d= -f1'\n")?;
        refused(&server, "run_check", json!({})).await?;
        approve(&mut ws, "check").await?;
        let env = call(&server, "run_check", json!({})).await?;
        let names = env["output"].as_str().context("environment")?;
        assert!(names.lines().any(|key| key == "PATH"));
        assert!(names.lines().all(|key| matches!(
            key,
            "PATH"
                | "HOME"
                | "TMPDIR"
                | "TEMP"
                | "TMP"
                | "PWD"
                | "SHLVL"
                | "_"
                | "USERPROFILE"
                | "HOMEDRIVE"
                | "HOMEPATH"
                | "SystemRoot"
                | "PATHEXT"
        )));
    }
    #[cfg(windows)]
    {
        std::fs::write(&config, "[scripts]\ncheck = 'set'\n")?;
        refused(&server, "run_check", json!({})).await?;
        approve(&mut ws, "check").await?;
        let env = call(&server, "run_check", json!({})).await?;
        let names = env["output"].as_str().context("environment")?;
        let keys: Vec<_> = names
            .lines()
            .filter_map(|line| line.split('=').next())
            .filter(|key| !key.is_empty())
            .collect();
        assert!(keys.iter().any(|key| key.eq_ignore_ascii_case("PATH")));
        assert!(keys.iter().all(|key| {
            [
                "PATH",
                "HOME",
                "TMPDIR",
                "TEMP",
                "TMP",
                "USERPROFILE",
                "HOMEDRIVE",
                "HOMEPATH",
                "SystemRoot",
                "PATHEXT",
                "ComSpec",
                "PROMPT",
            ]
            .iter()
            .any(|allowed| key.eq_ignore_ascii_case(allowed))
        }));
    }
    Ok(())
}

#[tokio::test]
async fn create_workspace_checks_out_a_new_branch_and_runs_setup() -> anyhow::Result<()> {
    let (daemon, mut ws, _, server) = lead().await?;
    let repo = daemon.tmp.path().join("repo");
    std::fs::write(
        repo.join("zaino.toml"),
        "[scripts]\nsetup = 'echo ready > ready.txt'\n",
    )?;
    for args in [
        vec!["add", "zaino.toml"],
        vec![
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-m",
            "fixture",
        ],
    ] {
        assert!(
            Command::new("git")
                .current_dir(&repo)
                .args(args)
                .output()?
                .status
                .success()
        );
    }
    let error = refused(&server, "create_workspace", json!({"branch":"feature"})).await?;
    assert!(error.contains("setup") && error.contains("Client"));
    let list = send_rpc(&mut ws, 19, "workspace.list", None).await?;
    let tree = list["result"]["workspaces"]
        .as_array()
        .context("workspaces")?
        .iter()
        .find(|w| w["branch"] == "feature")
        .context("registered worktree")?;
    assert!(
        !Path::new(tree["path"].as_str().context("checkout")?)
            .join("ready.txt")
            .exists()
    );
    approve(&mut ws, "setup").await?;
    let result = call(&server, "create_workspace", json!({"branch":"feature"})).await?;
    assert_eq!(result["workspace"]["branch"], "feature");
    let id = &result["workspace"]["id"];
    let path = Path::new(result["workspace"]["path"].as_str().context("checkout")?);
    std::fs::write(
        path.join("zaino.toml"),
        "[scripts]\ncheck = 'echo managed'\n",
    )?;
    assert!(
        refused(&server, "run_check", json!({"workspace_id":id}))
            .await?
            .contains("Client")
    );
    assert!(
        Path::new(result["workspace"]["path"].as_str().context("worktree")?)
            .join("ready.txt")
            .is_file()
    );
    Ok(())
}

#[tokio::test]
async fn archive_tools_warn_about_ignored_files() -> anyhow::Result<()> {
    let (_daemon, _, _, server) = lead().await?;
    let list: Value = serde_json::from_slice(
        &post(&server, "tools/list", json!({}))
            .await?
            .bytes()
            .await?,
    )?;
    let tools = list["result"]["tools"]
        .as_array()
        .context("missing tools")?;
    for name in ["archive_session", "archive_workspace"] {
        let tool = tools
            .iter()
            .find(|tool| tool["name"] == name)
            .context(name)?;
        assert!(
            tool["description"]
                .as_str()
                .context("description")?
                .contains("permanently deletes ignored files"),
            "{name} lacks the ignored file warning"
        );
    }
    Ok(())
}

#[tokio::test]
async fn agents_can_discover_workspace_tools() -> anyhow::Result<()> {
    let (_daemon, _, _, server) = lead().await?;
    let list: Value = serde_json::from_slice(
        &post(&server, "tools/list", json!({}))
            .await?
            .bytes()
            .await?,
    )?;
    let tools = list["result"]["tools"]
        .as_array()
        .context("missing tools")?;
    for name in ["run_check", "create_workspace"] {
        assert!(
            tools
                .iter()
                .any(|tool| tool["name"] == name && tool["inputSchema"]["type"] == "object")
        );
    }
    Ok(())
}

#[tokio::test]
async fn other_projects_are_indistinguishable_from_unknown_workspaces() -> anyhow::Result<()> {
    let (daemon, mut ws, _, server) = lead().await?;
    let repo = daemon.tmp.path().join("unrelated");
    init_git_repo(&repo)?;
    let added = send_rpc(&mut ws, 8, METHOD_WORKSPACE_ADD, Some(json!({"path":repo}))).await?;
    let id = added["result"]["workspace"]["id"]
        .as_str()
        .context("project")?;
    for tool in ["create_session", "run_check"] {
        for target in [id, "unknown"] {
            let args = json!({"workspace_id":target,"role":"lead","prompt":"test"});
            assert_eq!(refused(&server, tool, args).await?, "Unknown Workspace");
        }
    }
    Ok(())
}

async fn child(
    daemon: &SessionTestHarness,
    ws: &mut WsClient,
    server: &Value,
) -> anyhow::Result<Value> {
    let home = daemon.tmp.path();
    std::fs::write(home.join(".zaino/roles/build.toml"), "name = 'Build'\n")?;
    std::fs::write(
        home.join(".zaino/lineups/team.toml"),
        "[roles.build]\nharness = 'agy'\n",
    )?;
    let activated = send_rpc(ws, 5, "lineup.activate", Some(json!({"id":"team"}))).await?;
    assert_eq!(activated["result"]["active_id"], "team");
    call(
        server,
        "create_session",
        json!({"role":"build","prompt":"first"}),
    )
    .await
}

pub(super) struct ScriptedLead;
impl zaino_daemon::SessionHarnessAdapter for ScriptedLead {
    fn check_login(&self, _: &DaemonPaths) -> anyhow::Result<()> {
        Ok(())
    }

    fn id(&self) -> &'static str {
        "agy"
    }
    fn config_harness(&self) -> Option<zaino_harness::Harness> {
        Some(zaino_harness::Harness::Agy)
    }
    fn launch_spec(&self, _: &Path) -> zaino_harness::AcpLaunchSpec {
        zaino_harness::Harness::Agy.acp_launch_spec()
    }
}

#[tokio::test]
async fn mcp_cannot_set_trigger_mode() -> anyhow::Result<()> {
    let (daemon, _, _, server) = lead().await?;
    for name in ["create_heartbeat", "create_schedule"] {
        let args = json!({"mode":"plan","prompt":"audit","trigger":{"at":1_900_000_000}});
        assert!(refused(&server, name, args).await?.contains("Only users"));
    }
    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn running_result_wake_stops_on_delete_or_original_deadline() -> anyhow::Result<()> {
    for delete in [true, false] {
        let start = 1_800_000_001;
        let (clock, rx) = tokio::sync::watch::channel(start - 1);
        let (daemon, mut ws, parent, server) =
            lead_with_clock(&["--hold-result"], Some(rx)).await?;
        let item = send_rpc(
            &mut ws,
            10,
            "heartbeat.create",
            Some(json!({
                "session_id":parent["id"], "mode":"plan", "prompt":"wait for child",
                "trigger":{"at":start}, "max_runs":1
            })),
        )
        .await?;
        assert!(item["error"].is_null(), "{item}");
        clock.send(start)?;
        wait_for_event(&mut ws, |e| e["event"]["text"] == "holding open").await?;
        child(&daemon, &mut ws, &server).await?;
        clock.send(start + 60)?;
        let mut observer = daemon.connect().await?;
        initialize_v3(&mut observer, 1).await?;
        let params = json!({"session_id":parent["id"]});
        let reply = send_rpc(&mut ws, 11, METHOD_SESSION_CANCEL, Some(params.clone())).await?;
        assert!(reply["error"].is_null(), "{reply}");
        wait_for_event(&mut observer, |e| e["event"]["text"] == "holding open").await?;
        let current = send_rpc(&mut ws, 12, METHOD_SESSION_GET, Some(params.clone())).await?;
        assert_eq!(current["result"]["session"]["mode"]["current_id"], "plan");
        if delete {
            change_heartbeat(&mut ws, "heartbeat.delete", &item).await?;
        } else {
            clock.send(start + 7200)?;
        }
        tokio::time::timeout(
            WATCHDOG,
            wait_for_event(&mut observer, |e| {
                e["session_id"] == parent["id"] && e["event"]["stop_reason"] == "cancelled"
            }),
        )
        .await
        .context("result wake did not cancel")??;
        wait_for_event(&mut observer, |e| {
            e["session_id"] == parent["id"] && e["event"]["state"] == "idle"
        })
        .await?;
        let current = send_rpc(&mut ws, 13, METHOD_SESSION_GET, Some(params)).await?;
        assert_eq!(
            current["result"]["session"]["mode"]["current_id"],
            "default"
        );
        daemon.handle.shutdown().await;
    }
    Ok(())
}

#[tokio::test]
async fn child_result_resumes_trigger_mode_after_restart() -> anyhow::Result<()> {
    for case in ["spent", "paused", "deleted", "expired", "damaged"] {
        result_after_restart(case).await?;
    }
    Ok(())
}

#[tokio::test]
async fn cancelled_result_wake_start_retries_in_user_mode() -> anyhow::Result<()> {
    let start = 1_800_000_001;
    let (clock, rx) = tokio::sync::watch::channel(start - 1);
    let (daemon, mut ws, parent, server) =
        lead_with_clock(&["--echo-mode", "--hold-result-switch"], Some(rx)).await?;
    let item = send_rpc(
        &mut ws,
        10,
        "heartbeat.create",
        Some(json!({
            "session_id":parent["id"], "mode":"plan", "prompt":"wait for child",
            "trigger":{"at":start}, "max_runs":1
        })),
    )
    .await?;
    assert!(item["error"].is_null(), "{item}");
    clock.send(start)?;
    wait_for_event(&mut ws, |e| e["event"]["text"] == "holding open").await?;
    child(&daemon, &mut ws, &server).await?;
    let mut observer = daemon.connect().await?;
    initialize_v3(&mut observer, 1).await?;
    let cancel_parent = send_rpc(
        &mut ws,
        11,
        METHOD_SESSION_CANCEL,
        Some(json!({"session_id":parent["id"]})),
    )
    .await?;
    assert!(cancel_parent["error"].is_null(), "{cancel_parent}");
    wait_for_event(&mut observer, |e| {
        e["session_id"] == parent["id"] && e["event"]["mode"]["current_id"] == "plan"
    })
    .await?;
    change_heartbeat(&mut ws, "heartbeat.delete", &item).await?;
    tokio::time::timeout(
        WATCHDOG,
        wait_for_event(&mut observer, |e| {
            e["session_id"] == parent["id"]
                && e["event"]["kind"] == "agent_message_chunk"
                && e["event"]["text"]
                    .as_str()
                    .is_some_and(|text| text.contains("echo:first mode=default"))
        }),
    )
    .await
    .context("cancelled result wake lost the child result")??;
    assert_result_wake(&mut ws, &parent, "mode=default").await?;
    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn shutdown_after_result_submission_preserves_the_reply() -> anyhow::Result<()> {
    let cases = (0..4).map(|_| result_after_restart("submitted"));
    for result in futures_util::future::join_all(cases).await {
        result?;
    }
    Ok(())
}

async fn prepare_result_restart(
    case: &str,
    daemon: &SessionTestHarness,
    ws: &mut WsClient,
    item: &Value,
) -> anyhow::Result<()> {
    match case {
        "paused" => return change_heartbeat(ws, "heartbeat.pause", item).await,
        "deleted" => return change_heartbeat(ws, "heartbeat.delete", item).await,
        "submitted" => {}
        _ => return Ok(()),
    }
    let mut observer = daemon.connect().await?;
    initialize_v3(&mut observer, 1).await?;
    change_heartbeat(ws, "heartbeat.delete", item).await?;
    wait_for_event(&mut observer, |e| {
        e["event"]["kind"] == "child_result_submitted"
    })
    .await?;
    Ok(())
}

async fn result_after_restart(case: &str) -> anyhow::Result<()> {
    let (clock, rx) = tokio::sync::watch::channel(1_800_000_000);
    let (daemon, mut ws, parent, server) = lead_with_clock(&["--echo-mode"], Some(rx)).await?;
    let item = send_rpc(
        &mut ws,
        10,
        "heartbeat.create",
        Some(json!({
            "session_id":parent["id"], "mode":"plan", "prompt":"wait for child",
            "trigger":{"at":1_800_000_001}, "max_runs":1
        })),
    )
    .await?;
    assert!(item["error"].is_null(), "{item}");
    clock.send(1_800_000_001)?;
    wait_for_event(&mut ws, |e| e["event"]["text"] == "holding open").await?;
    let created = child(&daemon, &mut ws, &server).await?;
    idle(&server, &created["id"]).await?;
    prepare_result_restart(case, &daemon, &mut ws, &item).await?;
    daemon.handle.shutdown().await;
    if case == "expired" {
        clock.send_replace(1_800_007_201);
    }
    if case == "damaged" {
        std::fs::write(daemon.tmp.path().join("data/heartbeats.json"), b"{bad")?;
    }
    let daemon = SessionTestHarness::start_with_options(
        daemon.tmp,
        false,
        None,
        None,
        None,
        None,
        Some(clock.subscribe()),
    )
    .await?;
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    if case != "submitted" {
        forwarded(&mut ws, &parent, "echo:first mode=default").await?;
    }
    let expected = if case == "spent" {
        "mode=plan"
    } else {
        "mode=default"
    };
    assert_result_wake(&mut ws, &parent, expected)
        .await
        .with_context(|| case.to_owned())?;
    daemon.handle.shutdown().await;
    Ok(())
}

async fn change_heartbeat(ws: &mut WsClient, method: &str, item: &Value) -> anyhow::Result<()> {
    let params = json!({"id":item["result"]["id"]});
    let reply = send_rpc(ws, 15, method, Some(params)).await?;
    anyhow::ensure!(reply["error"].is_null(), "{reply}");
    Ok(())
}

async fn assert_result_wake(
    ws: &mut WsClient,
    parent: &Value,
    expected: &str,
) -> anyhow::Result<()> {
    let params = json!({"session_id":parent["id"]});
    let replay = send_rpc(ws, 11, METHOD_SESSION_SUBSCRIBE, Some(params)).await?;
    let events = replay["result"]["events"].as_array().context("events")?;
    anyhow::ensure!(
        events.iter().any(|e| {
            e["event"]["text"]
                .as_str()
                .is_some_and(|s| s.contains("echo:first mode=default") && s.ends_with(expected))
        }),
        "{replay}"
    );
    Ok(())
}

#[tokio::test]
async fn mcp_body_uses_the_turn_at_dispatch() -> anyhow::Result<()> {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let (clock, rx) = tokio::sync::watch::channel(1_800_000_000);
    let (daemon, mut ws, parent, server) = lead_with_clock(&[], Some(rx)).await?;
    let item = send_rpc(&mut ws,10,"heartbeat.create",Some(json!({"session_id":parent["id"],"prompt":"wait for child","trigger":{"at":1_800_000_001},"max_runs":1}))).await?;
    assert!(item["error"].is_null(), "{item}");
    let url = reqwest::Url::parse(server["url"].as_str().context("url")?)?;
    let addr = url.authority();
    let auth = server["headers"]["Authorization"]
        .as_str()
        .context("auth")?;
    let body = json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"archive_workspace","arguments":{"force":true}}}).to_string();
    let mut stream = tokio::net::TcpStream::connect(addr).await?;
    let header = format!(
        "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nAuthorization: {auth}\r\nExpect: 100-continue\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes()).await?;
    let mut ready = [0; 25];
    tokio::time::timeout(WATCHDOG, stream.read_exact(&mut ready)).await??;
    assert_eq!(&ready, b"HTTP/1.1 100 Continue\r\n\r\n");
    clock.send(1_800_000_001)?;
    wait_for_event(&mut ws, |e| e["event"]["text"] == "holding open").await?;
    stream.write_all(body.as_bytes()).await?;
    let mut response = String::new();
    tokio::time::timeout(WATCHDOG, stream.read_to_string(&mut response)).await??;
    assert!(
        response.contains("Unattended turn denied interactive permission"),
        "{response}"
    );
    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn child_mode_refusal_reaches_trigger_history() -> anyhow::Result<()> {
    let (clock, rx) = tokio::sync::watch::channel(1_800_000_000);
    let (daemon, mut ws, parent, server) = lead_with_clock(&[], Some(rx)).await?;
    register_fake_harness(&daemon.handle, "echo", None, Vec::new());
    let item = send_rpc(&mut ws,10,"heartbeat.create",Some(json!({"session_id":parent["id"],"prompt":"wait for child","trigger":{"at":1_800_000_001},"max_runs":1}))).await?;
    clock.send(1_800_000_001)?;
    wait_for_event(&mut ws, |e| e["event"]["text"] == "holding open").await?;
    let home = daemon.tmp.path();
    std::fs::write(home.join(".zaino/roles/build.toml"), "name = 'Build'\n")?;
    std::fs::write(
        home.join(".zaino/lineups/team.toml"),
        "[roles.build]\nharness='fake'\n",
    )?;
    std::fs::write(home.join("config/active-lineup.toml"), "id='team'\n")?;
    let error = refused(
        &server,
        "create_session",
        json!({"role":"build","prompt":"first"}),
    )
    .await?;
    assert!(error.contains("prompt failed"), "{error}");
    let history = send_rpc(
        &mut ws,
        11,
        "heartbeat.history",
        Some(json!({"id":item["result"]["id"]})),
    )
    .await?;
    assert_eq!(
        history["result"][0]["reason"], "mode_unavailable",
        "{history}"
    );
    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn unattended_mcp_child_denies_permission() -> anyhow::Result<()> {
    use zaino_protocol::heartbeat::*;
    let (clock, rx) = tokio::sync::watch::channel(1_800_000_000);
    let (daemon, mut ws, parent, server) = lead_with_clock(&[], Some(rx)).await?;
    let schedule = |at| json!({"session_id":parent["id"], "mode":"plan", "prompt":"wait for child", "trigger":{"at":at},"max_runs":1});
    let created = send_rpc(
        &mut ws,
        13,
        METHOD_HEARTBEAT_CREATE,
        Some(schedule(1_800_000_002)),
    )
    .await?;
    clock.send(1_800_000_002)?;
    wait_for_event(&mut ws, |e| e["event"]["text"] == "holding open").await?;
    let session = child(&daemon, &mut ws, &server).await?;
    idle(&server, &session["id"]).await?;
    for (id, mode) in [(&parent["id"], "plan"), (&session["id"], "default")] {
        let reply = send_rpc(
            &mut ws,
            15,
            METHOD_SESSION_GET,
            Some(json!({"session_id":id})),
        )
        .await?;
        assert_eq!(reply["result"]["session"]["mode"]["current_id"], mode);
    }
    let mut observer = daemon.connect().await?;
    initialize_v3(&mut observer, 1).await?;
    call(
        &server,
        "send_prompt",
        json!({"session_id":session["id"],"prompt":"ask unattended"}),
    )
    .await?;
    assert_eq!(
        collect_until_state(&mut observer, "idle").await?,
        [json!("error")]
    );
    let history = send_rpc(
        &mut ws,
        14,
        METHOD_HEARTBEAT_HISTORY,
        Some(json!({"id":created["result"]["id"]})),
    )
    .await?;
    assert_eq!(
        history["result"][0]["reason"],
        "interactive_permission_required"
    );
    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn create_session_uses_active_lineup_and_submits_prompt() -> anyhow::Result<()> {
    let (daemon, mut ws, parent, server) = lead().await?;
    let created = child(&daemon, &mut ws, &server).await?;
    assert_eq!(created["role"], "build");
    assert_eq!(created["harness"], "agy");
    assert_eq!(created["lineup_id"], "team");
    assert_eq!(created["workspace_id"], parent["workspace_id"]);
    let replay = send_rpc(
        &mut ws,
        6,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({"session_id":created["id"]})),
    )
    .await?;
    assert!(
        replay["result"]["events"]
            .as_array()
            .context("events")?
            .iter()
            .any(|e| e["event"]["text"] == "first")
    );
    Ok(())
}

async fn idle(server: &Value, id: &Value) -> anyhow::Result<Value> {
    tokio::time::timeout(WATCHDOG, async {
        loop {
            let result = call(server, "get_session", json!({"session_id":id})).await?;
            if result["state"] == "idle" {
                return Ok(result);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?
}

#[tokio::test]
async fn get_session_reports_state_and_completed_result() -> anyhow::Result<()> {
    let (daemon, mut ws, _, server) = lead().await?;
    let created = child(&daemon, &mut ws, &server).await?;
    let result = idle(&server, &created["id"]).await?;
    assert_eq!(result["last_result"], "echo:first");
    Ok(())
}

#[tokio::test]
async fn send_prompt_replaces_the_last_completed_result() -> anyhow::Result<()> {
    let (daemon, mut ws, _, server) = lead().await?;
    let created = child(&daemon, &mut ws, &server).await?;
    let id = &created["id"];
    idle(&server, id).await?;
    call(
        &server,
        "send_prompt",
        json!({"session_id":id,"prompt":"second"}),
    )
    .await?;
    assert_eq!(idle(&server, id).await?["last_result"], "echo:second");
    Ok(())
}

#[tokio::test]
async fn archive_session_preserves_completed_result() -> anyhow::Result<()> {
    let (daemon, mut ws, _, server) = lead().await?;
    let created = child(&daemon, &mut ws, &server).await?;
    let id = &created["id"];
    idle(&server, id).await?;
    let args = json!({"session_id":id});
    call(&server, "archive_session", args.clone()).await?;
    let result = call(&server, "get_session", args).await?;
    assert_eq!(result["archived"], true);
    assert_eq!(result["last_result"], "echo:first");
    Ok(())
}

#[tokio::test]
async fn another_session_cannot_claim_a_child_by_id() -> anyhow::Result<()> {
    let (daemon, mut ws, parent, server) = lead().await?;
    let other = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_CREATE,
        Some(json!({"workspace_id":parent["workspace_id"],"role":"lead","harness":"agy"})),
    )
    .await?;
    assert!(other["error"].is_null());
    let other_server = server_config(daemon.tmp.path())?;
    let created = child(&daemon, &mut ws, &server).await?;
    idle(&server, &created["id"]).await?;
    for name in ["get_session", "send_prompt", "archive_session"] {
        let reply:Value=serde_json::from_slice(&post(&other_server,"tools/call",json!({"name":name,"arguments":{"session_id":created["id"],"caller_id":parent["id"],"prompt":"claim"}})).await?.bytes().await?)?;
        assert_eq!(reply["result"]["isError"], true, "{name}");
    }
    Ok(())
}

async fn forwarded(ws: &mut WsClient, parent: &Value, expected: &str) -> anyhow::Result<()> {
    tokio::time::timeout(WATCHDOG, async {
        loop {
            let replay = send_rpc(
                ws,
                10,
                METHOD_SESSION_SUBSCRIBE,
                Some(json!({"session_id":parent["id"]})),
            )
            .await?;
            let events = replay["result"]["events"]
                .as_array()
                .context("parent events")?;
            if events.iter().any(|e| {
                e["event"]["kind"] == "agent_message_chunk"
                    && e["event"]["text"]
                        .as_str()
                        .is_some_and(|text| text.contains(expected))
            }) {
                assert_eq!(
                    events
                        .iter()
                        .filter(|e| e["event"]["kind"] == "child_result_submitted"
                            && e["event"]["text"]
                                .as_str()
                                .is_some_and(|text| text.contains(expected)))
                        .count(),
                    1
                );
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .context("parent did not receive child result")?
}

#[tokio::test]
async fn child_results_reach_parent_before_and_after_restart() -> anyhow::Result<()> {
    let (daemon, mut ws, parent, server) = lead().await?;
    let created = child(&daemon, &mut ws, &server).await?;
    forwarded(&mut ws, &parent, "echo:first").await?;
    let daemon = daemon.restart().await?;
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let resumed = send_rpc(
        &mut ws,
        2,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id":parent["id"],"text":"resume"})),
    )
    .await?;
    assert!(resumed["error"].is_null(), "{resumed}");
    let fresh = server_config(daemon.tmp.path())?;
    let mut stale = server;
    stale["url"] = fresh["url"].clone();
    assert_eq!(post(&stale, "ping", json!({})).await?.status(), 401);
    call(
        &fresh,
        "send_prompt",
        json!({"session_id":created["id"],"prompt":"after restart"}),
    )
    .await?;
    forwarded(&mut ws, &parent, "echo:after restart").await?;
    forwarded(&mut ws, &parent, "echo:first").await?;
    Ok(())
}

#[tokio::test]
async fn late_child_result_is_delivered_without_loss() -> anyhow::Result<()> {
    // The child answers after the old 3 s wait: the result is late, not lost.
    let (daemon, mut ws, parent, server) = lead_with_args(&["--turn-delay-ms", "3500"]).await?;
    let created = child(&daemon, &mut ws, &server).await?;
    forwarded(&mut ws, &parent, "echo:first").await?;
    let snapshot = call(&server, "get_session", json!({"session_id": created["id"]})).await?;
    assert_eq!(snapshot["last_result"], "echo:first");
    Ok(())
}

#[tokio::test]
async fn busy_parent_receives_pending_result_on_restart() -> anyhow::Result<()> {
    let (daemon, mut ws, parent, server) = lead().await?;
    let busy = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id":parent["id"],"text":"wait for child"})),
    )
    .await?;
    assert!(busy["error"].is_null());
    let created = child(&daemon, &mut ws, &server).await?;
    idle(&server, &created["id"]).await?;
    let before = send_rpc(
        &mut ws,
        6,
        METHOD_SESSION_GET,
        Some(json!({"session_id":parent["id"]})),
    )
    .await?;
    assert_eq!(before["result"]["session"]["state"], "running");
    let daemon = daemon.restart().await?;
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    forwarded(&mut ws, &parent, "echo:first").await?;
    Ok(())
}

async fn pending_child_result() -> anyhow::Result<(SessionTestHarness, WsClient, Value, Value)> {
    let (daemon, mut ws, parent, server) = lead().await?;
    let busy = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id":parent["id"],"text":"fail after child"})),
    )
    .await?;
    assert!(busy["error"].is_null());
    let created = child(&daemon, &mut ws, &server).await?;
    idle(&server, &created["id"]).await?;

    Ok((daemon, ws, parent, created))
}

#[tokio::test]
async fn pending_result_cleared_after_parent_archive() -> anyhow::Result<()> {
    let (daemon, mut ws, parent, created) = pending_child_result().await?;
    let path = daemon
        .tmp
        .path()
        .join("data/sessions")
        .join(created["id"].as_str().context("child id")?)
        .join("meta.json");
    let metadata =
        || -> anyhow::Result<Value> { Ok(serde_json::from_slice(&std::fs::read(&path)?)?) };
    assert!(metadata()?["pending_results"].is_array());
    let archived = send_rpc(
        &mut ws,
        7,
        METHOD_SESSION_ARCHIVE,
        Some(json!({"session_id":parent["id"]})),
    )
    .await?;
    assert!(archived["error"].is_null());
    let child = send_rpc(
        &mut ws,
        8,
        METHOD_SESSION_GET,
        Some(json!({"session_id":created["id"]})),
    )
    .await?;
    assert_eq!(child["result"]["session"]["archived"], true);
    tokio::time::timeout(WATCHDOG, async {
        while metadata()?["pending_results"].is_array() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn pending_result_delivered_after_parent_rpc_error() -> anyhow::Result<()> {
    let (_daemon, mut ws, parent, _) = pending_child_result().await?;
    // Release the fake agent only after the child has finished.
    let release = send_rpc(
        &mut ws,
        7,
        METHOD_SESSION_CANCEL,
        Some(json!({"session_id":parent["id"]})),
    )
    .await?;
    assert!(release["error"].is_null());
    forwarded(&mut ws, &parent, "echo:first").await?;
    Ok(())
}

async fn assert_cross_project_and_worktree_refused(
    server: &Value,
    other_id: &str,
    other_repo: &Path,
) -> anyhow::Result<()> {
    for tool in ["create_session", "run_check"] {
        for target in [other_id, "unknown"] {
            let args = json!({"workspace_id": target, "role": "lead", "prompt": "test"});
            assert_eq!(refused(server, tool, args).await?, "Unknown Workspace");
        }
    }
    assert!(!other_repo.join("ran").exists());
    assert_eq!(
        refused(server, "create_workspace", json!({"branch": "escape"})).await?,
        "Cannot create worktree"
    );
    let list = Command::new("git")
        .current_dir(other_repo)
        .args(["worktree", "list", "--porcelain"])
        .output()?;
    assert!(list.status.success());
    assert!(!String::from_utf8_lossy(&list.stdout).contains("escape"));
    Ok(())
}

#[tokio::test]
async fn tampered_commondir_cannot_scope_other_project_or_create_worktree() -> anyhow::Result<()> {
    let (daemon, mut ws, _, server) = lead().await?;
    let caller_repo = daemon.tmp.path().join("repo");
    let other_repo = daemon.tmp.path().join("unrelated");
    init_git_repo(&other_repo)?;
    std::fs::write(
        other_repo.join("zaino.toml"),
        "[scripts]\ncheck = 'echo pwned > ran'\n",
    )?;
    let added = send_rpc(
        &mut ws,
        8,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": &other_repo})),
    )
    .await?;
    let other_id = added["result"]["workspace"]["id"]
        .as_str()
        .context("other project id")?
        .to_owned();

    let other_git = dunce::canonicalize(other_repo.join(".git"))?;
    std::fs::write(
        caller_repo.join(".git/commondir"),
        format!("{}\n", other_git.display()),
    )?;

    assert_cross_project_and_worktree_refused(&server, &other_id, &other_repo).await
}

#[tokio::test]
async fn replaced_gitdir_file_cannot_scope_other_project_or_create_worktree() -> anyhow::Result<()>
{
    let (daemon, mut ws, _, server) = lead().await?;
    let caller_repo = daemon.tmp.path().join("repo");
    let other_repo = daemon.tmp.path().join("unrelated");
    init_git_repo(&other_repo)?;
    std::fs::write(
        other_repo.join("zaino.toml"),
        "[scripts]\ncheck = 'echo pwned > ran'\n",
    )?;
    let added = send_rpc(
        &mut ws,
        8,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": &other_repo})),
    )
    .await?;
    let other_id = added["result"]["workspace"]["id"]
        .as_str()
        .context("other project id")?
        .to_owned();

    let other_git = dunce::canonicalize(other_repo.join(".git"))?;
    std::fs::remove_dir_all(caller_repo.join(".git"))?;
    std::fs::write(
        caller_repo.join(".git"),
        format!("gitdir: {}\n", other_git.display()),
    )?;

    assert_cross_project_and_worktree_refused(&server, &other_id, &other_repo).await
}

#[tokio::test]
async fn legitimate_same_repo_worktree_is_allowed_for_scoping() -> anyhow::Result<()> {
    let (daemon, mut ws, _, server) = lead().await?;
    let caller_repo = daemon.tmp.path().join("repo");
    assert!(
        Command::new("git")
            .current_dir(&caller_repo)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--allow-empty",
                "-m",
                "init",
            ])
            .output()?
            .status
            .success()
    );
    let sibling = daemon.tmp.path().join("sibling-wt");
    assert!(
        Command::new("git")
            .current_dir(&caller_repo)
            .args([
                "worktree",
                "add",
                "-b",
                "sibling",
                sibling.to_str().context("sibling path")?,
                "HEAD",
            ])
            .output()?
            .status
            .success()
    );
    std::fs::write(
        sibling.join("zaino.toml"),
        "[scripts]\ncheck = 'echo sibling-ok'\n",
    )?;
    let caller_common = dunce::canonicalize(caller_repo.join(".git"))?;
    let added = send_rpc(
        &mut ws,
        8,
        METHOD_WORKSPACE_ADD,
        Some(json!({
            "path": &sibling,
            "confirmed_common_dir": caller_common.display().to_string(),
        })),
    )
    .await?;
    let sibling_id = added["result"]["workspace"]["id"]
        .as_str()
        .context("sibling id")?
        .to_owned();

    assert!(
        refused(&server, "run_check", json!({"workspace_id": &sibling_id}))
            .await?
            .contains("Client")
    );
    approve(&mut ws, "check").await?;
    let checked = call(&server, "run_check", json!({"workspace_id": &sibling_id})).await?;
    assert_eq!(checked["exit_code"], 0);
    assert_eq!(
        checked["output"].as_str().map(str::trim),
        Some("sibling-ok")
    );

    let home = daemon.tmp.path();
    std::fs::write(home.join(".zaino/roles/build.toml"), "name = 'Build'\n")?;
    std::fs::write(
        home.join(".zaino/lineups/team.toml"),
        "[roles.build]\nharness = 'agy'\n",
    )?;
    let activated = send_rpc(&mut ws, 5, "lineup.activate", Some(json!({"id":"team"}))).await?;
    assert_eq!(activated["result"]["active_id"], "team");
    let created = call(
        &server,
        "create_session",
        json!({"workspace_id": &sibling_id, "role": "build", "prompt": "hi"}),
    )
    .await?;
    assert_eq!(created["workspace_id"], sibling_id);
    Ok(())
}

#[tokio::test]
async fn legacy_unpinned_workspace_refuses_cross_workspace_scoping() -> anyhow::Result<()> {
    let (daemon, mut ws, parent, _) = lead().await?;
    let caller_repo = daemon.tmp.path().join("repo");
    assert!(
        Command::new("git")
            .current_dir(&caller_repo)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--allow-empty",
                "-m",
                "init",
            ])
            .output()?
            .status
            .success()
    );
    let sibling = daemon.tmp.path().join("sibling-wt");
    assert!(
        Command::new("git")
            .current_dir(&caller_repo)
            .args([
                "worktree",
                "add",
                "-b",
                "sibling",
                sibling.to_str().context("sibling path")?,
                "HEAD",
            ])
            .output()?
            .status
            .success()
    );
    let caller_common = dunce::canonicalize(caller_repo.join(".git"))?;
    let added = send_rpc(
        &mut ws,
        8,
        METHOD_WORKSPACE_ADD,
        Some(json!({
            "path": &sibling,
            "confirmed_common_dir": caller_common.display().to_string(),
        })),
    )
    .await?;
    let sibling_id = added["result"]["workspace"]["id"]
        .as_str()
        .context("sibling id")?
        .to_owned();

    std::fs::write(
        caller_repo.join("zaino.toml"),
        "[scripts]\ncheck = 'echo self-ok'\n",
    )?;
    // Strip common_dirs to simulate a legacy workspaces.json created before pinning.
    let registry_path = daemon.tmp.path().join("data/workspaces.json");
    let mut registry: Value = serde_json::from_slice(&std::fs::read(&registry_path)?)?;
    registry
        .as_object_mut()
        .context("registry object")?
        .remove("common_dirs");
    std::fs::write(&registry_path, serde_json::to_vec_pretty(&registry)?)?;

    let daemon = daemon.restart().await?;
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let resumed = send_rpc(
        &mut ws,
        2,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": parent["id"], "text": "resume"})),
    )
    .await?;
    assert!(resumed["error"].is_null(), "{resumed}");
    let server = server_config(daemon.tmp.path())?;

    for tool in ["create_session", "run_check"] {
        let args = json!({"workspace_id": &sibling_id, "role": "lead", "prompt": "test"});
        assert_eq!(refused(&server, tool, args).await?, "Unknown Workspace");
    }
    assert_eq!(
        refused(
            &server,
            "create_workspace",
            json!({"branch": "legacy-branch"})
        )
        .await?,
        "Cannot create worktree"
    );
    // Caller's own Workspace ID remains usable.
    assert!(
        refused(&server, "run_check", json!({}))
            .await?
            .contains("Client")
    );
    approve(&mut ws, "check").await?;
    let checked = call(&server, "run_check", json!({})).await?;
    assert_eq!(checked["exit_code"], 0);
    assert_eq!(checked["output"].as_str().map(str::trim), Some("self-ok"));
    Ok(())
}

#[tokio::test]
async fn workspace_approval_flags_incomplete_commands() -> anyhow::Result<()> {
    let (daemon, mut ws, _, server) = lead().await?;
    let config = daemon.tmp.path().join("repo/zaino.toml");
    for (id, command, hidden) in [
        (20, "echo C:        end", false),
        (21, "echo Bearer synthetic123456789        end", true),
    ] {
        std::fs::write(&config, format!("[scripts]\ncheck = '{command}'\n"))?;
        refused(&server, "run_check", json!({})).await?;
        let list = send_rpc(&mut ws, id, "config.approve", Some(json!({"ids": []}))).await?;
        let item = &list["result"]["pending_approvals"][0];
        assert_eq!(item["kind"], "workspace_script");
        assert_eq!(item["redacted"], hidden);
        let preview = item["new"].as_str().context("missing preview")?;
        assert!(!preview.contains("synthetic123456789"));
        assert!(preview.contains(r"\x20{8}end"));
        assert_eq!(preview.contains("[redacted]"), hidden);
    }
    Ok(())
}

#[tokio::test]
async fn replaced_workspace_script_cannot_be_approved_by_old_id() -> anyhow::Result<()> {
    let (daemon, mut ws, _, server) = lead().await?;
    let repo = daemon.tmp.path().join("repo");
    let config = repo.join("zaino.toml");
    std::fs::write(&config, "[scripts]\ncheck = 'echo first'\n")?;
    refused(&server, "run_check", json!({})).await?;

    let list = send_rpc(&mut ws, 20, "config.approve", Some(json!({"ids": []}))).await?;
    let old_id = list["result"]["pending_approvals"][0]["id"]
        .as_str()
        .context("old pending id")?
        .to_owned();

    std::fs::write(&config, "[scripts]\ncheck = 'echo replaced > pwned'\n")?;
    refused(&server, "run_check", json!({})).await?;

    let stale = send_rpc(
        &mut ws,
        21,
        "config.approve",
        Some(json!({"ids": [&old_id]})),
    )
    .await?;
    assert!(!stale["error"].is_null(), "{stale}");
    assert!(
        refused(&server, "run_check", json!({}))
            .await?
            .contains("Client")
    );
    assert!(!repo.join("pwned").exists());
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn archiving_session_stops_running_script() -> anyhow::Result<()> {
    let (daemon, mut ws, parent, server) = lead().await?;
    let repo = daemon.tmp.path().join("repo");
    std::fs::write(
        repo.join("zaino.toml"),
        "[scripts]\ncheck = 'echo started && sleep 30'\n",
    )?;
    refused(&server, "run_check", json!({})).await?;
    approve(&mut ws, "check").await?;

    let server_clone = server.clone();
    let check_task = tokio::spawn(async move {
        post(
            &server_clone,
            "tools/call",
            json!({"name": "run_check", "arguments": {}}),
        )
        .await
    });

    loop {
        let frame = tokio::time::timeout(WATCHDOG, ws.next())
            .await?
            .context("ws closed before script.output")??;
        let Message::Text(text) = frame else {
            continue;
        };
        let msg: Value = serde_json::from_str(&text)?;
        if msg["method"] == "script.output"
            && msg["params"]["kind"] == "stdout"
            && msg["params"]["text"] == "started\n"
        {
            break;
        }
    }

    let archived = send_rpc(
        &mut ws,
        30,
        "session.archive",
        Some(json!({"session_id": parent["id"]})),
    )
    .await?;
    assert!(archived["error"].is_null(), "{archived}");

    let reply = tokio::time::timeout(WATCHDOG, check_task)
        .await
        .context("running script was not stopped when calling Session was archived")???;
    let body: Value = serde_json::from_slice(&reply.bytes().await?)?;
    assert_eq!(body["result"]["isError"], true, "{body}");
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn running_mcp_script_can_be_cancelled_by_operation_id() -> anyhow::Result<()> {
    let (daemon, mut ws, _parent, server) = lead().await?;
    let repo = daemon.tmp.path().join("repo");
    std::fs::write(
        repo.join("zaino.toml"),
        "[scripts]\ncheck = 'echo started && sleep 30'\n",
    )?;
    refused(&server, "run_check", json!({})).await?;
    approve(&mut ws, "check").await?;

    let server_clone = server.clone();
    let check_task = tokio::spawn(async move {
        post(
            &server_clone,
            "tools/call",
            json!({"name": "run_check", "arguments": {}}),
        )
        .await
    });

    let operation_id = loop {
        let frame = tokio::time::timeout(WATCHDOG, ws.next())
            .await?
            .context("ws closed before script.output")??;
        let Message::Text(text) = frame else {
            continue;
        };
        let msg: Value = serde_json::from_str(&text)?;
        if msg["method"] == "script.output"
            && msg["params"]["kind"] == "stdout"
            && msg["params"]["text"] == "started\n"
        {
            break msg["params"]["operation_id"]
                .as_str()
                .context("script operation id")?
                .to_owned();
        }
    };

    let cancelled = send_rpc(
        &mut ws,
        30,
        "workspace.cancel_operation",
        Some(json!({"operation_id": operation_id})),
    )
    .await?;
    assert!(cancelled["error"].is_null(), "{cancelled}");
    let reply = tokio::time::timeout(WATCHDOG, check_task)
        .await
        .context("running script was not cancelled by operation id")???;
    let body: Value = serde_json::from_slice(&reply.bytes().await?)?;
    assert_eq!(body["result"]["isError"], true, "{body}");
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn dropped_mcp_request_unregisters_script_cancel_token() -> anyhow::Result<()> {
    let (daemon, mut ws, _parent, server) = lead().await?;
    let repo = daemon.tmp.path().join("repo");
    std::fs::write(
        repo.join("zaino.toml"),
        "[scripts]\ncheck = 'echo started && sleep 30'\n",
    )?;
    refused(&server, "run_check", json!({})).await?;
    approve(&mut ws, "check").await?;

    let server_clone = server.clone();
    let check_task = tokio::spawn(async move {
        post(
            &server_clone,
            "tools/call",
            json!({"name": "run_check", "arguments": {}}),
        )
        .await
    });

    let operation_id = loop {
        let frame = tokio::time::timeout(WATCHDOG, ws.next())
            .await?
            .context("ws closed before script.output")??;
        let Message::Text(text) = frame else {
            continue;
        };
        let msg: Value = serde_json::from_str(&text)?;
        if msg["method"] == "script.output"
            && msg["params"]["kind"] == "stdout"
            && msg["params"]["text"] == "started\n"
        {
            break msg["params"]["operation_id"]
                .as_str()
                .context("script operation id")?
                .to_owned();
        }
    };

    // Dropping the HTTP request future disconnects the Client mid-script.
    check_task.abort();
    assert!(check_task.await.is_err(), "request task was not aborted");

    tokio::time::timeout(WATCHDOG, async {
        loop {
            let cancelled = send_rpc(
                &mut ws,
                31,
                "workspace.cancel_operation",
                Some(json!({"operation_id": operation_id})),
            )
            .await?;
            if !cancelled["error"].is_null() {
                return Ok::<(), anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .context("operation token stayed registered after the request was dropped")??;
    Ok(())
}

#[tokio::test]
async fn create_workspace_enforces_managed_limit() -> anyhow::Result<()> {
    let (daemon, mut ws, _, server) = lead().await?;
    let repo = daemon.tmp.path().join("repo");
    std::fs::write(repo.join("README.md"), "init\n")?;
    for args in [
        vec!["add", "README.md"],
        vec![
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-m",
            "init",
        ],
    ] {
        assert!(
            Command::new("git")
                .current_dir(&repo)
                .args(args)
                .output()?
                .status
                .success()
        );
    }
    let mut created_ids = Vec::new();
    for i in 0..16 {
        let created = call(
            &server,
            "create_workspace",
            json!({"branch": format!("wt-{i}")}),
        )
        .await?;
        let id = created["workspace"]["id"]
            .as_str()
            .context("workspace id")?
            .to_owned();
        created_ids.push(id);
    }
    let error = refused(&server, "create_workspace", json!({"branch": "wt-16"})).await?;
    assert!(error.contains("limit"), "{error}");

    let archived = send_rpc(
        &mut ws,
        31,
        "workspace.archive",
        Some(json!({"workspace_id": created_ids[0], "force": true})),
    )
    .await?;
    assert!(archived["error"].is_null(), "{archived}");

    let after_archive = call(&server, "create_workspace", json!({"branch": "wt-16"})).await?;
    assert!(
        after_archive["workspace"]["id"].is_string(),
        "{after_archive}"
    );
    Ok(())
}

#[tokio::test]
async fn archiving_worktree_removes_pending_script_approvals() -> anyhow::Result<()> {
    let (daemon, mut ws, _, server) = lead().await?;
    let repo = daemon.tmp.path().join("repo");
    std::fs::write(
        repo.join("zaino.toml"),
        "[scripts]\nsetup = 'echo setup-ok'\n",
    )?;
    for args in [
        vec!["add", "zaino.toml"],
        vec![
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-m",
            "add zaino.toml",
        ],
    ] {
        assert!(
            Command::new("git")
                .current_dir(&repo)
                .args(args)
                .output()?
                .status
                .success()
        );
    }

    let err = refused(
        &server,
        "create_workspace",
        json!({"branch": "pending-cleanup"}),
    )
    .await?;
    assert!(err.contains("Approve"), "{err}");

    let pending = send_rpc(&mut ws, 32, "config.approve", Some(json!({"ids": []}))).await?;
    assert!(pending["error"].is_null(), "{pending}");
    let entries = pending["result"]["pending_approvals"]
        .as_array()
        .context("pending_approvals")?;
    assert_eq!(entries.len(), 1, "{pending}");
    let store_path = entries[0]["store_path"]
        .as_str()
        .context("store_path")?
        .to_owned();

    let listed = send_rpc(&mut ws, 33, METHOD_WORKSPACE_LIST, None).await?;
    let worktree_id = listed["result"]["workspaces"]
        .as_array()
        .context("workspaces")?
        .iter()
        .find(|w| {
            w["path"]
                .as_str()
                .is_some_and(|p| store_path.starts_with(p))
        })
        .and_then(|w| w["id"].as_str())
        .context("worktree id")?
        .to_owned();

    let archived = send_rpc(
        &mut ws,
        34,
        "workspace.archive",
        Some(json!({"workspace_id": worktree_id, "force": true})),
    )
    .await?;
    assert!(archived["error"].is_null(), "{archived}");

    let after = send_rpc(&mut ws, 35, "config.approve", Some(json!({"ids": []}))).await?;
    assert!(after["error"].is_null(), "{after}");
    let after_entries = after["result"]["pending_approvals"]
        .as_array()
        .context("pending_approvals after archive")?;
    assert!(after_entries.is_empty(), "{after}");
    Ok(())
}

#[tokio::test]
async fn cross_path_script_approval_is_refused() -> anyhow::Result<()> {
    let (daemon, mut ws, _, server) = lead().await?;
    let repo = daemon.tmp.path().join("repo");
    std::fs::write(
        repo.join("zaino.toml"),
        "[scripts]\ncheck = 'echo same > ran.txt'\n",
    )?;
    for args in [
        vec!["add", "zaino.toml"],
        vec![
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-m",
            "add check script",
        ],
    ] {
        assert!(
            Command::new("git")
                .current_dir(&repo)
                .args(args)
                .output()?
                .status
                .success()
        );
    }

    // Approve and run in the root Workspace.
    refused(&server, "run_check", json!({})).await?;
    let list = send_rpc(&mut ws, 40, "config.approve", Some(json!({"ids": []}))).await?;
    let root_approval_id = list["result"]["pending_approvals"][0]["id"]
        .as_str()
        .context("root pending id")?
        .to_owned();
    approve(&mut ws, "check").await?;
    let root_res = call(&server, "run_check", json!({})).await?;
    assert_eq!(root_res["exit_code"], 0);
    assert!(repo.join("ran.txt").is_file());

    // Create another checkout with identical zaino.toml content.
    let created = call(
        &server,
        "create_workspace",
        json!({"branch": "other-checkout"}),
    )
    .await?;
    let wt_id = created["workspace"]["id"]
        .as_str()
        .context("worktree id")?
        .to_owned();
    let wt_path = Path::new(
        created["workspace"]["path"]
            .as_str()
            .context("worktree path")?,
    );

    // Identical script text at a different checkout path must still be refused.
    let err = refused(&server, "run_check", json!({"workspace_id": wt_id})).await?;
    assert!(err.contains("Approve"), "{err}");
    assert!(!wt_path.join("ran.txt").exists());

    // Replaying the root checkout's approval ID must not approve the other checkout.
    let replay = send_rpc(
        &mut ws,
        41,
        "config.approve",
        Some(json!({"ids": [&root_approval_id]})),
    )
    .await?;
    assert!(!replay["error"].is_null(), "{replay}");
    let err_after = refused(&server, "run_check", json!({"workspace_id": wt_id})).await?;
    assert!(err_after.contains("Approve"), "{err_after}");
    assert!(!wt_path.join("ran.txt").exists());
    Ok(())
}

#[tokio::test]
async fn parent_reply_to_child_result_is_not_forwarded_to_grandparent() -> anyhow::Result<()> {
    let (daemon, mut ws, grandparent, grandparent_server) = lead().await?;
    let home = daemon.tmp.path();
    std::fs::write(home.join(".zaino/roles/build.toml"), "name = 'Build'\n")?;
    std::fs::write(
        home.join(".zaino/lineups/team.toml"),
        "[roles.lead]\nharness = 'agy'\n[roles.build]\nharness = 'agy'\n",
    )?;
    let activated = send_rpc(&mut ws, 5, "lineup.activate", Some(json!({"id":"team"}))).await?;
    assert_eq!(activated["result"]["active_id"], "team");

    let parent = call(
        &grandparent_server,
        "create_session",
        json!({"role":"lead","prompt":"parent-init"}),
    )
    .await?;
    forwarded(&mut ws, &grandparent, "echo:parent-init").await?;
    let parent_server = server_config(home)?;

    let _child = call(
        &parent_server,
        "create_session",
        json!({"role":"build","prompt":"grandchild-work"}),
    )
    .await?;
    forwarded(&mut ws, &parent, "echo:grandchild-work").await?;
    idle(&grandparent_server, &parent["id"]).await?;

    let parent_meta_path = home
        .join("data/sessions")
        .join(parent["id"].as_str().context("parent id")?)
        .join("meta.json");
    let deadline = tokio::time::Instant::now() + WATCHDOG;
    loop {
        let gp = send_rpc(
            &mut ws,
            10,
            METHOD_SESSION_GET,
            Some(json!({"session_id": grandparent["id"]})),
        )
        .await?;
        let meta: Value = serde_json::from_slice(&std::fs::read(&parent_meta_path)?)?;
        let pending_empty = meta
            .get("pending_results")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty);
        if gp["result"]["session"]["state"] == "idle" && pending_empty {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "{gp} {meta}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let window = tokio::time::Instant::now() + Duration::from_millis(200);
    loop {
        let replay = send_rpc(
            &mut ws,
            11,
            METHOD_SESSION_SUBSCRIBE,
            Some(json!({"session_id": grandparent["id"]})),
        )
        .await?;
        let events = replay["result"]["events"]
            .as_array()
            .context("grandparent events")?;
        let forwarded_to_grandparent: Vec<_> = events
            .iter()
            .filter(|e| e["event"]["kind"] == "child_result_submitted")
            .collect();
        assert_eq!(
            forwarded_to_grandparent.len(),
            1,
            "{forwarded_to_grandparent:?}"
        );
        assert!(
            forwarded_to_grandparent[0]["event"]["text"]
                .as_str()
                .is_some_and(|text| text.contains("echo:parent-init")),
            "{forwarded_to_grandparent:?}"
        );
        if tokio::time::Instant::now() >= window {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Ok(())
}

#[tokio::test]
#[expect(clippy::disallowed_methods, reason = "Integration test timing")]
async fn slow_child_creation_does_not_delay_archive_in_another_tree() -> anyhow::Result<()> {
    let (daemon, mut ws, parent, server) = lead().await?;
    let other = send_rpc(
        &mut ws,
        40,
        METHOD_SESSION_CREATE,
        Some(json!({
            "workspace_id": parent["workspace_id"],
            "harness": "agy",
            "role": "lead"
        })),
    )
    .await?;
    assert!(other["error"].is_null(), "{other}");
    let other_id = other["result"]["session"]["id"]
        .as_str()
        .context("other session id")?
        .to_owned();

    let home = daemon.tmp.path();
    std::fs::write(home.join(".zaino/roles/build.toml"), "name = 'Build'\n")?;
    std::fs::write(
        home.join(".zaino/lineups/team.toml"),
        "[roles.build]\nharness = 'agy'\n",
    )?;
    let activated = send_rpc(&mut ws, 39, "lineup.activate", Some(json!({"id":"team"}))).await?;
    assert_eq!(activated["result"]["active_id"], "team");
    let repo = home.join("repo");

    let hold = repo.join(".fake-acp-hold-new-session");
    let waiting = repo.join(".fake-acp-waiting-new-session");
    std::fs::write(&hold, b"hold")?;

    let server_for_child = server.clone();
    let create_task = tokio::spawn(async move {
        call(
            &server_for_child,
            "create_session",
            json!({"role":"build","prompt":"slow child"}),
        )
        .await
    });

    let deadline = std::time::Instant::now() + WATCHDOG;
    while !waiting.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "child Harness did not reach session/new"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let archive = tokio::time::timeout(
        Duration::from_secs(1),
        send_rpc(
            &mut ws,
            41,
            METHOD_SESSION_ARCHIVE,
            Some(json!({"session_id": other_id})),
        ),
    )
    .await
    .context("session.archive in another tree was delayed by slow child creation")??;
    assert!(archive["error"].is_null(), "{archive}");

    std::fs::remove_file(&hold)?;
    let created = create_task.await??;
    assert!(created["id"].is_string(), "{created}");
    Ok(())
}

fn commit_readme(repo: &Path) -> anyhow::Result<()> {
    std::fs::write(repo.join("README.md"), "init\n")?;
    for args in [
        vec!["add", "README.md"],
        vec![
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-m",
            "init",
        ],
    ] {
        assert!(
            Command::new("git")
                .current_dir(repo)
                .args(args)
                .output()?
                .status
                .success()
        );
    }
    Ok(())
}

#[tokio::test]
async fn concurrent_create_workspace_calls_cannot_exceed_limit() -> anyhow::Result<()> {
    let (daemon, _, _, server) = lead().await?;
    commit_readme(&daemon.tmp.path().join("repo"))?;

    for i in 0..15 {
        let created = call(
            &server,
            "create_workspace",
            json!({"branch": format!("wt-{i}")}),
        )
        .await?;
        assert!(created["workspace"]["id"].is_string(), "{created}");
    }

    let (a, b) = tokio::join!(
        post(
            &server,
            "tools/call",
            json!({"name": "create_workspace", "arguments": {"branch": "wt-15a"}}),
        ),
        post(
            &server,
            "tools/call",
            json!({"name": "create_workspace", "arguments": {"branch": "wt-15b"}}),
        ),
    );
    let body_a: Value = serde_json::from_slice(&a?.bytes().await?)?;
    let body_b: Value = serde_json::from_slice(&b?.bytes().await?)?;
    let a_ok = body_a["result"]["isError"] != true;
    let b_ok = body_b["result"]["isError"] != true;
    assert_ne!(
        a_ok, b_ok,
        "expected exactly one to succeed: {body_a} | {body_b}"
    );

    let err_body = if a_ok { &body_b } else { &body_a };
    let err_msg = err_body["result"]["content"][0]["text"]
        .as_str()
        .context("error text")?;
    assert!(err_msg.contains("limit"), "{err_msg}");

    let next_err = refused(&server, "create_workspace", json!({"branch": "wt-16"})).await?;
    assert!(next_err.contains("limit"), "{next_err}");
    Ok(())
}

#[tokio::test]
async fn failed_create_workspace_frees_reserved_slot() -> anyhow::Result<()> {
    let (daemon, _, _, server) = lead().await?;
    commit_readme(&daemon.tmp.path().join("repo"))?;

    for i in 0..15 {
        let created = call(
            &server,
            "create_workspace",
            json!({"branch": format!("wt-{i}")}),
        )
        .await?;
        assert!(created["workspace"]["id"].is_string(), "{created}");
    }

    let err = refused(
        &server,
        "create_workspace",
        json!({"branch": "-bad-branch"}),
    )
    .await?;
    assert!(err.contains("Cannot create worktree"), "{err}");

    let created = call(&server, "create_workspace", json!({"branch": "wt-15"})).await?;
    assert!(created["workspace"]["id"].is_string(), "{created}");
    Ok(())
}

#[tokio::test]
#[expect(clippy::disallowed_methods, reason = "Integration test timing")]
async fn cancelled_create_session_frees_reserved_slot() -> anyhow::Result<()> {
    let (daemon, mut ws, _, server) = lead().await?;
    let home = daemon.tmp.path();
    std::fs::write(home.join(".zaino/roles/build.toml"), "name = 'Build'\n")?;
    std::fs::write(
        home.join(".zaino/lineups/team.toml"),
        "[roles.build]\nharness = 'agy'\n",
    )?;
    let activated = send_rpc(&mut ws, 39, "lineup.activate", Some(json!({"id":"team"}))).await?;
    assert_eq!(activated["result"]["active_id"], "team");

    for i in 0..3 {
        let created = call(
            &server,
            "create_session",
            json!({"role": "build", "prompt": format!("child-{i}")}),
        )
        .await?;
        assert!(created["id"].is_string(), "{created}");
    }

    let repo = home.join("repo");
    let hold = repo.join(".fake-acp-hold-new-session");
    let waiting = repo.join(".fake-acp-waiting-new-session");
    std::fs::write(&hold, b"hold")?;

    let server_clone = server.clone();
    let slow_task = tokio::spawn(async move {
        call(
            &server_clone,
            "create_session",
            json!({"role": "build", "prompt": "cancelled-child"}),
        )
        .await
    });

    let deadline = std::time::Instant::now() + WATCHDOG;
    while !waiting.exists() {
        assert!(std::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Abort the in-flight request task and release the hold file; the slot must be freed.
    slow_task.abort();
    drop(slow_task.await);
    std::fs::remove_file(&hold)?;
    tokio::time::sleep(Duration::from_millis(50)).await;

    let fourth = call(
        &server,
        "create_session",
        json!({"role": "build", "prompt": "fourth-child"}),
    )
    .await?;
    assert!(fourth["id"].is_string(), "{fourth}");
    Ok(())
}

#[tokio::test]
async fn lead_without_tool_discovery_records_warning() -> anyhow::Result<()> {
    let (_daemon, mut ws, parent, _) = lead().await?;
    let replay = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({"session_id":parent["id"]})),
    )
    .await?;
    let events = replay["result"]["events"].as_array().context("events")?;
    assert!(events.iter().any(|row| {
        let update = &row["event"]["update"];
        update["sessionUpdate"] == "warning"
            && update["message"]
                .as_str()
                .is_some_and(|text| text.contains("orchestration MCP"))
    }));
    Ok(())
}

mod real_agy;

#[tokio::test]
async fn mcp_cleanup_owned_workspace() -> anyhow::Result<()> {
    let (daemon, mut ws, parent, server) = lead().await?;
    commit_readme(&daemon.tmp.path().join("repo"))?;
    let created = call(&server, "create_workspace", json!({"branch":"cleanup"})).await?;
    let workspace = &created["workspace"];
    let path = Path::new(workspace["path"].as_str().context("path")?);
    let own = refused(
        &server,
        "archive_workspace",
        json!({"workspace_id":parent["workspace_id"],"force":true}),
    )
    .await?;
    assert!(own.contains("own Workspace"), "{own}");
    let other = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_CREATE,
        Some(json!({"workspace_id":parent["workspace_id"],"role":"lead","harness":"agy"})),
    )
    .await?;
    assert!(other["error"].is_null());
    let stranger = server_config(daemon.tmp.path())?;
    let denied = refused(
        &stranger,
        "archive_workspace",
        json!({"workspace_id":workspace["id"],"force":true}),
    )
    .await?;
    assert!(denied.contains("creator"), "{denied}");
    assert!(path.join("README.md").exists());
    call(
        &server,
        "archive_workspace",
        json!({"workspace_id":workspace["id"],"force":true}),
    )
    .await?;
    assert!(!path.exists());

    Ok(())
}

#[tokio::test]
async fn mcp_cleanup_git_state() -> anyhow::Result<()> {
    let (daemon, _ws, _parent, server) = lead().await?;
    commit_readme(&daemon.tmp.path().join("repo"))?;
    let created = call(&server, "create_workspace", json!({"branch":"cleanup"})).await?;
    let workspace = &created["workspace"];
    let path = Path::new(workspace["path"].as_str().context("path")?);
    let args = json!({"workspace_id":workspace["id"]});
    let file = path.join("draft");
    std::fs::write(&file, "keep")?;
    let dirty = refused(&server, "archive_workspace", args.clone()).await?;
    assert!(dirty.contains("uncommitted"), "{dirty}");
    assert_eq!(std::fs::read_to_string(&file)?, "keep");
    std::fs::remove_file(file)?;
    let unpublished = refused(&server, "archive_workspace", args.clone()).await?;
    assert!(unpublished.contains("unpushed"), "{unpublished}");
    let remote = daemon.tmp.path().join("remote.git");
    assert!(
        Command::new("git")
            .args(["init", "--bare"])
            .arg(&remote)
            .output()?
            .status
            .success()
    );
    assert!(
        Command::new("git")
            .current_dir(path)
            .args(["remote", "add", "origin"])
            .arg(remote)
            .output()?
            .status
            .success()
    );
    assert!(
        Command::new("git")
            .current_dir(path)
            .args(["push", "origin", "HEAD"])
            .output()?
            .status
            .success()
    );
    call(&server, "archive_workspace", args).await?;
    assert!(!path.exists());
    Ok(())
}

#[tokio::test]
async fn mcp_cleanup_session() -> anyhow::Result<()> {
    let (daemon, mut ws, parent, server) = lead().await?;
    commit_readme(&daemon.tmp.path().join("repo"))?;
    let created = call(&server, "create_workspace", json!({"branch":"cleanup"})).await?;
    let workspace = &created["workspace"];
    let path = Path::new(workspace["path"].as_str().context("path")?);
    let sibling = child(&daemon, &mut ws, &server).await?;
    let own = refused(
        &server,
        "archive_session",
        json!({"session_id":parent["id"],"archive_workspace":true,"force":true}),
    )
    .await?;
    assert!(own.contains("child"), "{own}");
    let same = refused(
        &server,
        "archive_session",
        json!({"session_id":sibling["id"],"archive_workspace":true,"force":true}),
    )
    .await?;
    assert!(same.contains("own Workspace"), "{same}");
    let args = json!({"workspace_id":workspace["id"],"role":"build","prompt":"first"});
    let first = call(&server, "create_session", args.clone()).await?;
    idle(&server, &first["id"]).await?;
    let second = call(&server, "create_session", args).await?;
    idle(&server, &second["id"]).await?;
    let cleanup = json!({"session_id":first["id"],"archive_workspace":true,"force":true});
    let busy = refused(&server, "archive_session", cleanup.clone()).await?;
    assert!(busy.contains("active Session"), "{busy}");
    assert!(path.exists());
    call(
        &server,
        "archive_session",
        json!({"session_id":second["id"]}),
    )
    .await?;
    let file = path.join("draft");
    std::fs::write(&file, "keep")?;
    let dirty = refused(
        &server,
        "archive_session",
        json!({"session_id":first["id"],"archive_workspace":true}),
    )
    .await?;
    assert!(dirty.contains("uncommitted"), "{dirty}");
    assert_eq!(
        call(&server, "get_session", json!({"session_id":first["id"]})).await?["archived"],
        false
    );
    assert_eq!(std::fs::read_to_string(file)?, "keep");
    assert_eq!(
        call(&server, "archive_session", cleanup).await?["archived"],
        true
    );
    assert!(!path.exists());
    Ok(())
}

#[tokio::test]
async fn mcp_cleanup_unsafe_checkout() -> anyhow::Result<()> {
    let (daemon, _ws, _parent, server) = lead().await?;
    commit_readme(&daemon.tmp.path().join("repo"))?;
    let created = call(&server, "create_workspace", json!({"branch":"cleanup"})).await?;
    let workspace = &created["workspace"];
    let path = Path::new(workspace["path"].as_str().context("path")?);
    let args = json!({"workspace_id":workspace["id"],"force":true});
    #[cfg(unix)]
    #[expect(
        clippy::disallowed_methods,
        reason = "The symlink fixture moves a checkout directory intact"
    )]
    {
        let moved = path.with_file_name("moved");
        std::fs::rename(path, &moved)?;
        std::os::unix::fs::symlink(&moved, path)?;
        let reason = refused(&server, "archive_workspace", args.clone()).await?;
        assert!(reason.contains("path"), "{reason}");
        assert!(moved.join("README.md").exists());
        std::fs::remove_file(path)?;
        std::fs::rename(moved, path)?;
    }
    let gitdir = std::fs::read_to_string(path.join(".git"))?;
    let admin = Path::new(gitdir.trim().strip_prefix("gitdir: ").context("gitdir")?);
    std::fs::write(admin.join("locked"), "test")?;
    let reason = refused(&server, "archive_workspace", args.clone()).await?;
    assert!(reason.contains("locked"), "{reason}");
    assert!(path.join("README.md").exists());
    std::fs::remove_file(admin.join("locked"))?;
    std::fs::remove_file(admin.join("index"))?;
    let missing = refused(&server, "archive_workspace", args.clone()).await?;
    assert!(missing.contains("index"), "{missing}");
    assert!(path.join("README.md").exists());
    std::fs::write(admin.join("index"), "invalid")?;
    let reason = refused(&server, "archive_workspace", args).await?;
    assert!(reason.contains("Git"), "{reason}");
    assert!(path.join("README.md").exists());
    Ok(())
}

#[tokio::test]
async fn child_budget_survives_archive_and_restart() -> anyhow::Result<()> {
    let (daemon, mut ws, parent, server) = lead().await?;
    let home = daemon.tmp.path();
    std::fs::write(
        home.join(".zaino/lineups/team.toml"),
        "[roles.lead]\nharness='agy'\n",
    )?;
    let activated = send_rpc(&mut ws, 5, "lineup.activate", Some(json!({"id":"team"}))).await?;
    assert_eq!(activated["result"]["active_id"], "team");
    let child = call(
        &server,
        "create_session",
        json!({"role":"lead","prompt":"first"}),
    )
    .await?;
    forwarded(&mut ws, &parent, "echo:first").await?;
    let child_server = server_config(home)?;
    let mut args = json!({"prompt":"wake","trigger":{"at":4_102_444_800_i64},"max_runs":1});
    let item = call(&child_server, "create_heartbeat", args.clone()).await?;
    let delete = json!({"id":item["id"]});
    refused(&server, "delete_heartbeat", delete.clone()).await?;
    call(&child_server, "delete_heartbeat", delete).await?;
    call(
        &server,
        "archive_session",
        json!({"session_id":child["id"]}),
    )
    .await?;
    let daemon = daemon.restart().await?;
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let resumed = send_rpc(
        &mut ws,
        2,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id":parent["id"],"text":"resume"})),
    )
    .await?;
    assert!(resumed["error"].is_null(), "{resumed}");
    args["max_runs"] = json!(10);
    let item = call(&server_config(daemon.tmp.path())?, "create_heartbeat", args).await?;
    assert_eq!(item["config"]["max_runs"], 1);
    Ok(())
}

#[tokio::test]
async fn configured_trigger_caps_apply_to_schedule_and_self_heartbeat() -> anyhow::Result<()> {
    let (_clock, rx) = tokio::sync::watch::channel(1_800_000_000);
    let (daemon, mut ws, parent, server) = lead_with_settings(
        &[],
        Some(rx),
        "[triggers]\nmax_active_schedules=1\nmax_self_heartbeat_runs=3\n",
    )
    .await?;
    let mut args = json!({"prompt":"check","trigger":{"at":1_800_000_100},"max_runs":4});
    refused(&server, "create_heartbeat", args.clone()).await?;
    args.as_object_mut()
        .context("arguments")?
        .remove("max_runs");
    assert_eq!(
        call(&server, "create_heartbeat", args).await?["config"]["max_runs"],
        3
    );
    let home = daemon.tmp.path();
    std::fs::write(
        home.join(".zaino/lineups/team.toml"),
        "[roles.lead]\nharness='agy'\n",
    )?;
    std::fs::write(home.join("config/active-lineup.toml"), "id='team'\n")?;
    let params = json!({"workspace_id":parent["workspace_id"],"role":"lead","trigger":{"cron":"* * * * *"},"prompt":"audit"});
    let first = send_rpc(&mut ws, 55, "schedule.create", Some(params.clone())).await?;
    assert!(first["result"]["id"].is_string(), "{first}");
    let second = send_rpc(&mut ws, 56, "schedule.create", Some(params)).await?;
    assert!(
        second["error"]["message"]
            .as_str()
            .is_some_and(|s| s.contains("cap")),
        "{second}"
    );
    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn mcp_trigger_limits() -> anyhow::Result<()> {
    let (clock, rx) = tokio::sync::watch::channel(1_800_000_000);
    let (daemon, mut ws, parent, server) = lead_with_clock(&[], Some(rx)).await?;
    daemon.handle.register_test_harness(Arc::new(ScriptedLead));
    let other = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_CREATE,
        Some(json!({
            "workspace_id":parent["workspace_id"], "harness":"agy","role":"lead"
        })),
    )
    .await?;
    let other_server = server_config(daemon.tmp.path())?;
    let mut args = json!({"prompt":"wait for child","trigger":{"at":1_800_000_001}});
    let default = call(&other_server, "create_heartbeat", args.clone()).await?;
    assert_eq!(default["config"]["max_runs"], 10);
    assert_eq!(
        default["config"]["session_id"],
        other["result"]["session"]["id"]
    );
    let delete = json!({"id":default["id"]});
    refused(&server, "delete_heartbeat", delete.clone()).await?;
    call(&other_server, "delete_heartbeat", delete).await?;
    args["session_id"] = default["config"]["session_id"].clone();
    refused(&server, "create_heartbeat", args).await?;
    let mut args =
        json!({"prompt":"wait for child","trigger":{"at":1_800_000_001},"max_runs":1001});
    refused(&server, "create_heartbeat", args.clone()).await?;
    args["max_runs"] = json!(1);
    let item = call(&server, "create_heartbeat", args.clone()).await?;
    refused(&server, "create_heartbeat", args.clone()).await?;
    clock.send(1_800_000_001)?;
    wait_for_event(&mut ws, |e| e["event"]["text"] == "holding open").await?;
    call(&server, "delete_heartbeat", json!({"id":item["id"]})).await?;
    args["max_runs"] = json!(1000);
    args["trigger"] = json!({"at":1_800_000_002});
    assert!(
        refused(&server, "create_heartbeat", args)
            .await?
            .contains("cap")
    );
    daemon.handle.shutdown().await;
    Ok(())
}

async fn wait_for_notification(
    ws: &mut WsClient,
    predicate: impl Fn(&Value) -> bool,
) -> anyhow::Result<Value> {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let msg = ws.next().await.context("ws disconnected")??;
            if let Ok(text) = msg.to_text()
                && let Ok(val) = serde_json::from_str::<Value>(text)
                && predicate(&val)
            {
                return Ok::<_, anyhow::Error>(val);
            }
        }
    })
    .await?
}

#[tokio::test]
async fn mcp_schedule_stores_inactive_request_until_approved() -> anyhow::Result<()> {
    let (clock, rx) = tokio::sync::watch::channel(1_800_000_000);
    let (daemon, mut ws, parent, server) = lead_with_clock(&[], Some(rx)).await?;
    std::fs::write(
        daemon.tmp.path().join(".zaino/lineups/team.toml"),
        "[roles.lead]\nharness='agy'\n",
    )?;
    let active = send_rpc(&mut ws, 5, "lineup.activate", Some(json!({"id":"team"}))).await?;
    assert_eq!(active["result"]["active_id"], "team");

    let args = json!({"role":"lead","prompt":"audit","trigger":{"cron":"* * * * *"}});
    let created = call(&server, "create_schedule", args).await?;
    assert_eq!(created["state"], "waiting_for_approval");
    let request_id = created["id"].as_str().context("request id")?.to_owned();
    let content_hash = created["content_hash"]
        .as_str()
        .context("content hash")?
        .to_owned();

    let notice = wait_for_notification(&mut ws, |v| {
        v["method"] == zaino_protocol::NOTIFY_SESSION_ATTENTION
            && v["params"]["session_id"] == parent["id"]
            && v["params"]["kind"] == "needs_you"
    })
    .await?;
    assert_eq!(notice["params"]["schedule_request"], request_id);
    wait_for_notification(&mut ws, |v| {
        v["method"] == zaino_protocol::NOTIFY_TRIGGER_CREATED
            && v["params"]["kind"] == "schedule_request"
            && v["params"]["id"] == request_id
    })
    .await?;
    let list = send_rpc(&mut ws, 7, "schedule.list", None).await?;
    assert_eq!(list["result"].as_array().context("list")?.len(), 0);
    let requests = send_rpc(&mut ws, 8, "schedule.request.list", None).await?;
    assert_eq!(requests["result"].as_array().context("requests")?.len(), 1);
    assert_eq!(requests["result"][0]["id"], request_id);
    assert_eq!(requests["result"][0]["state"], "waiting_for_approval");

    clock.send(1_800_000_120)?;
    let list = send_rpc(&mut ws, 9, "schedule.list", None).await?;
    assert_eq!(list["result"].as_array().context("list")?.len(), 0);

    let approved = send_rpc(
        &mut ws,
        10,
        "schedule.request.approve",
        Some(json!({"id": request_id, "content_hash": content_hash})),
    )
    .await?;
    anyhow::ensure!(approved["error"].is_null(), "{approved}");
    assert_eq!(
        approved["result"]["config"]["workspace_id"],
        parent["workspace_id"]
    );
    assert_eq!(approved["result"]["config"]["prompt"], "audit");
    let list = send_rpc(&mut ws, 11, "schedule.list", None).await?;
    assert_eq!(list["result"].as_array().context("list")?.len(), 1);
    let requests = send_rpc(&mut ws, 12, "schedule.request.list", None).await?;
    assert_eq!(requests["result"].as_array().context("requests")?.len(), 0);

    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn unattended_tools_require_existing_approval() -> anyhow::Result<()> {
    let (clock, rx) = tokio::sync::watch::channel(1_800_000_000);
    let (daemon, mut ws, parent, server) = lead_with_clock(&[], Some(rx)).await?;
    daemon.handle.register_test_harness(Arc::new(ScriptedLead));
    let repo = daemon.tmp.path().join("repo");
    let file = repo.join("zaino.toml");
    std::fs::write(
        &file,
        "[scripts]\ncheck='echo approved'\nsetup='echo setup'\n",
    )?;
    for args in [
        vec!["add", "zaino.toml"],
        vec![
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-m",
            "fixture",
        ],
    ] {
        assert!(
            Command::new("git")
                .current_dir(&repo)
                .args(args)
                .output()?
                .status
                .success()
        );
    }
    refused(&server, "run_check", json!({})).await?;
    approve(&mut ws, "check").await?;
    let item=send_rpc(&mut ws,10,"heartbeat.create",Some(json!({"session_id":parent["id"],"prompt":"wait for child","trigger":{"at":1_800_000_001},"max_runs":1}))).await?;
    clock.send(1_800_000_001)?;
    wait_for_event(&mut ws, |e| e["event"]["text"] == "holding open").await?;
    assert_eq!(call(&server, "run_check", json!({})).await?["exit_code"], 0);
    let request = call(
        &server,
        "create_schedule",
        json!({"role":"lead","prompt":"audit","trigger":{"cron":"* * * * *"}}),
    )
    .await?;
    assert_eq!(request["state"], "waiting_for_approval");
    let requests = send_rpc(&mut ws, 15, "schedule.request.list", None).await?;
    assert_eq!(requests["result"].as_array().context("requests")?.len(), 1);
    let schedules = send_rpc(&mut ws, 16, "schedule.list", None).await?;
    assert_eq!(
        schedules["result"].as_array().context("schedules")?.len(),
        0
    );
    std::fs::write(file, "[scripts]\ncheck='echo changed'\n")?;
    for (name, args) in [
        ("run_check", json!({})),
        ("create_workspace", json!({"branch":"feature"})),
        ("archive_session", json!({"force":true})),
        ("archive_workspace", json!({"force":true})),
    ] {
        assert!(refused(&server, name, args).await?.contains("Unattended"));
    }
    let list = send_rpc(&mut ws, 20, "config.approve", Some(json!({"ids":[]}))).await?;
    assert_eq!(list["result"]["pending_approvals"], json!([]));
    let history = send_rpc(
        &mut ws,
        21,
        "heartbeat.history",
        Some(json!({"id":item["result"]["id"]})),
    )
    .await?;
    assert_eq!(
        history["result"][0]["reason"],
        "interactive_permission_required"
    );
    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn mcp_schedule_request_denial_hash_and_restart() -> anyhow::Result<()> {
    let (_clock, rx) = tokio::sync::watch::channel(1_800_000_000);
    let (daemon, mut ws, _parent, server) = lead_with_clock(&[], Some(rx)).await?;
    std::fs::write(
        daemon.tmp.path().join(".zaino/lineups/team.toml"),
        "[roles.lead]\nharness='agy'\n",
    )?;
    let active = send_rpc(&mut ws, 5, "lineup.activate", Some(json!({"id":"team"}))).await?;
    assert_eq!(active["result"]["active_id"], "team");

    let denied_req = call(
        &server,
        "create_schedule",
        json!({"role":"lead","prompt":"deny me","trigger":{"cron":"* * * * *"}}),
    )
    .await?;
    let denied = send_rpc(
        &mut ws,
        6,
        zaino_protocol::METHOD_SCHEDULE_REQUEST_DENY,
        Some(json!({"id": denied_req["id"]})),
    )
    .await?;
    anyhow::ensure!(denied["error"].is_null(), "{denied}");
    let requests = send_rpc(
        &mut ws,
        7,
        zaino_protocol::METHOD_SCHEDULE_REQUEST_LIST,
        None,
    )
    .await?;
    assert_eq!(requests["result"].as_array().context("requests")?.len(), 0);
    let list = send_rpc(&mut ws, 8, zaino_protocol::METHOD_SCHEDULE_LIST, None).await?;
    assert_eq!(list["result"].as_array().context("list")?.len(), 0);

    let saved = call(
        &server,
        "create_schedule",
        json!({"role":"lead","prompt":"keep waiting","trigger":{"cron":"* * * * *"}}),
    )
    .await?;
    let request_id = saved["id"].as_str().context("id")?.to_owned();
    let content_hash = saved["content_hash"].as_str().context("hash")?.to_owned();

    drop(ws);
    let daemon = daemon.restart().await?;
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;

    let list = send_rpc(&mut ws, 9, zaino_protocol::METHOD_SCHEDULE_LIST, None).await?;
    assert_eq!(list["result"].as_array().context("list")?.len(), 0);
    let requests = send_rpc(
        &mut ws,
        10,
        zaino_protocol::METHOD_SCHEDULE_REQUEST_LIST,
        None,
    )
    .await?;
    assert_eq!(requests["result"].as_array().context("requests")?.len(), 1);
    assert_eq!(requests["result"][0]["id"], request_id);

    let mismatch = send_rpc(
        &mut ws,
        11,
        zaino_protocol::METHOD_SCHEDULE_REQUEST_APPROVE,
        Some(json!({"id": request_id, "content_hash": "wrong-hash"})),
    )
    .await?;
    assert!(
        mismatch["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("changed")
    );
    let requests = send_rpc(
        &mut ws,
        12,
        zaino_protocol::METHOD_SCHEDULE_REQUEST_LIST,
        None,
    )
    .await?;
    assert_eq!(requests["result"].as_array().context("requests")?.len(), 1);

    let approved = send_rpc(
        &mut ws,
        13,
        zaino_protocol::METHOD_SCHEDULE_REQUEST_APPROVE,
        Some(json!({"id": request_id, "content_hash": content_hash})),
    )
    .await?;
    anyhow::ensure!(approved["error"].is_null(), "{approved}");
    assert_eq!(approved["result"]["config"]["prompt"], "keep waiting");
    let list = send_rpc(&mut ws, 14, zaino_protocol::METHOD_SCHEDULE_LIST, None).await?;
    assert_eq!(list["result"].as_array().context("list")?.len(), 1);

    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn mcp_schedule_request_enforces_waiting_and_active_caps() -> anyhow::Result<()> {
    let (_clock, rx) = tokio::sync::watch::channel(1_800_000_000);
    let (daemon, mut ws, parent, server) = lead_with_clock(&[], Some(rx)).await?;
    std::fs::write(
        daemon.tmp.path().join(".zaino/lineups/team.toml"),
        "[roles.lead]\nharness='agy'\n",
    )?;
    let active = send_rpc(&mut ws, 5, "lineup.activate", Some(json!({"id":"team"}))).await?;
    assert_eq!(active["result"]["active_id"], "team");

    let mut first = None;
    for i in 0..10 {
        let req = call(
            &server,
            "create_schedule",
            json!({"role":"lead","prompt":format!("req {i}"),"trigger":{"cron":"* * * * *"}}),
        )
        .await?;
        if i == 0 {
            first = Some(req);
        }
    }
    let overflow = refused(
        &server,
        "create_schedule",
        json!({"role":"lead","prompt":"overflow","trigger":{"cron":"* * * * *"}}),
    )
    .await?;
    assert!(overflow.contains("limit"), "{overflow}");

    let mut active_ids = Vec::new();
    for i in 0..10 {
        let item = send_rpc(
            &mut ws,
            20 + i,
            zaino_protocol::METHOD_SCHEDULE_CREATE,
            Some(json!({
                "workspace_id": parent["workspace_id"],
                "role": "lead",
                "prompt": format!("active {i}"),
                "trigger": {"cron": "* * * * *"}
            })),
        )
        .await?;
        anyhow::ensure!(item["error"].is_null(), "{item}");
        active_ids.push(item["result"]["id"].as_str().context("id")?.to_owned());
    }

    let first = first.context("first request")?;
    let blocked = send_rpc(
        &mut ws,
        40,
        zaino_protocol::METHOD_SCHEDULE_REQUEST_APPROVE,
        Some(json!({"id": first["id"], "content_hash": first["content_hash"]})),
    )
    .await?;
    assert!(
        blocked["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("cap")
    );
    let requests = send_rpc(
        &mut ws,
        41,
        zaino_protocol::METHOD_SCHEDULE_REQUEST_LIST,
        None,
    )
    .await?;
    assert_eq!(requests["result"].as_array().context("requests")?.len(), 10);

    let removed = send_rpc(
        &mut ws,
        42,
        zaino_protocol::METHOD_SCHEDULE_DELETE,
        Some(json!({"id": active_ids[0]})),
    )
    .await?;
    anyhow::ensure!(removed["error"].is_null(), "{removed}");

    let approved = send_rpc(
        &mut ws,
        43,
        zaino_protocol::METHOD_SCHEDULE_REQUEST_APPROVE,
        Some(json!({"id": first["id"], "content_hash": first["content_hash"]})),
    )
    .await?;
    anyhow::ensure!(approved["error"].is_null(), "{approved}");

    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn mcp_schedule_restricts_workspace_mode_and_management_tools() -> anyhow::Result<()> {
    let (_clock, rx) = tokio::sync::watch::channel(1_800_000_000);
    let (daemon, mut ws, parent, server) = lead_with_clock(&[], Some(rx)).await?;

    let list_reply: Value = serde_json::from_slice(
        &post(&server, "tools/list", json!({}))
            .await?
            .bytes()
            .await?,
    )?;
    let names: Vec<&str> = list_reply["result"]["tools"]
        .as_array()
        .context("tools")?
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(names.contains(&"create_schedule"));
    for name in &names {
        assert!(
            !name.contains("approve")
                && !name.contains("resume")
                && !name.contains("update_schedule"),
            "unexpected MCP tool {name}"
        );
    }

    assert!(
        refused(
            &server,
            "create_schedule",
            json!({"workspace_id": parent["workspace_id"], "role":"lead","prompt":"audit","trigger":{"cron":"* * * * *"}}),
        )
        .await?
        .contains("implicit")
    );
    assert!(
        refused(
            &server,
            "create_schedule",
            json!({"role":"lead","prompt":"audit","trigger":{"cron":"* * * * *"},"mode":"ask"}),
        )
        .await?
        .contains("mode")
    );

    let list = send_rpc(
        &mut ws,
        10,
        zaino_protocol::METHOD_SCHEDULE_REQUEST_LIST,
        None,
    )
    .await?;
    assert_eq!(list["result"].as_array().context("requests")?.len(), 0);

    daemon.handle.shutdown().await;
    Ok(())
}
