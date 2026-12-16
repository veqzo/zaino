use super::*;

#[tokio::test]
async fn claude_subagents_are_marked_in_live_and_replayed_updates() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let updates = tmp.path().join("tool-updates.json");
    std::fs::write(
        &updates,
        serde_json::to_vec(
            &[("Agent", "think"), ("Task", "think"), ("Bash", "execute")].map(|(tool, kind)| {
                json!({
                    "sessionUpdate": "tool_call",
                    "toolCallId": tool,
                    "title": "Synthetic tool",
                    "kind": kind,
                    "status": "in_progress",
                    "_meta": {"claudeCode": {"toolName": tool}}
                })
            }),
        )?,
    )?;
    std::fs::create_dir(tmp.path().join("config"))?;
    std::fs::write(
        tmp.path().join("config/daemon.toml"),
        format!(
            "[programs.claude-agent-acp]\ncommand = {}\nargs = ['--turn-updates', {}]\n[usage.claude]\nbase_url = 'http://127.0.0.1:0'\n",
            json!(env!("CARGO_BIN_EXE_fake-acp-agent")),
            json!(updates)
        ),
    )?;
    usage::write_synthetic_token(tmp.path())?;
    let daemon = SessionTestHarness::start_in(tmp, true).await?;
    let work = daemon.tmp.path().join("repo");
    init_git_repo(&work)?;
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let added = send_rpc(&mut ws, 2, METHOD_WORKSPACE_ADD, Some(json!({"path":work}))).await?;
    let created = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_CREATE,
        Some(json!({"workspace_id": added["result"]["workspace"]["id"], "harness":"claude"})),
    )
    .await?;
    let id = created["result"]["session"]["id"]
        .as_str()
        .with_context(|| format!("test Session was not created: {created}"))?;

    let mut watch = daemon.connect().await?;
    initialize_v3(&mut watch, 4).await?;
    let subscribe = json!({"session_id":id});
    let reply = send_rpc(
        &mut watch,
        5,
        METHOD_SESSION_SUBSCRIBE,
        Some(subscribe.clone()),
    )
    .await?;
    assert!(reply["error"].is_null(), "{reply}");
    let reply = send_rpc(
        &mut ws,
        6,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id":id,"text":"fixture"})),
    )
    .await?;
    assert!(reply["error"].is_null(), "{reply}");

    let mut live = Vec::new();
    for tool in ["Agent", "Task", "Bash"] {
        let (event, _) = wait_for_event(&mut watch, |event| {
            event["event"]["update"]["_meta"]["claudeCode"]["toolName"] == tool
        })
        .await?;
        let marked = &event["event"]["update"]["_meta"]["subagent"];
        if tool == "Bash" {
            assert!(marked.is_null());
        } else {
            assert_eq!(marked, true, "{tool} must render in the Sub-agent deck");
        }
        live.push(event);
    }
    let reply = send_rpc(&mut ws, 7, METHOD_SESSION_SUBSCRIBE, Some(subscribe)).await?;
    let replayed = reply["result"]["events"]
        .as_array()
        .context("missing replay")?;
    for event in live {
        assert!(
            replayed.contains(&event),
            "replay lost the live tool update"
        );
    }
    daemon.handle.shutdown().await;
    Ok(())
}
