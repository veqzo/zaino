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
    let (daemon, mut ws, mut params) = agy_fixture(env!("CARGO_BIN_EXE_fake-acp-agent")).await?;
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
    let path =
        Path::new(launch["argv"][5].as_str().context("config dir")?).join("config/mcp_config.json");
    let config: Value = serde_json::from_slice(&std::fs::read(path)?)?;
    Ok(config["mcpServers"]["orchestration"].clone())
}

async fn post(server: &Value, method: &str, params: Value) -> anyhow::Result<reqwest::Response> {
    Ok(reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(8))
        .build()?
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

#[tokio::test]
async fn check_runs_in_the_callers_workspace() -> anyhow::Result<()> {
    let (daemon, _, _, server) = lead().await?;
    std::fs::write(
        daemon.tmp.path().join("repo/zaino.toml"),
        "[scripts]\ncheck = 'echo verified'\n",
    )?;
    let result = call(&server, "run_check", json!({})).await?;
    assert_eq!(result["exit_code"], 0);
    assert_eq!(result["output"].as_str().map(str::trim), Some("verified"));
    Ok(())
}

#[tokio::test]
async fn create_workspace_checks_out_a_new_branch_and_runs_setup() -> anyhow::Result<()> {
    let (daemon, _, _, server) = lead().await?;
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
    let result = call(&server, "create_workspace", json!({"branch":"feature"})).await?;
    assert_eq!(result["workspace"]["branch"], "feature");
    assert!(
        Path::new(result["workspace"]["path"].as_str().context("worktree")?)
            .join("ready.txt")
            .is_file()
    );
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
