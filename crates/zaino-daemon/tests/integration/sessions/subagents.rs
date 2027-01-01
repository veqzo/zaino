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

#[tokio::test]
async fn claude_subagent_history_is_marked_on_replay_without_rewriting_storage()
-> anyhow::Result<()> {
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
        .with_context(|| format!("test Session was not created: {created}"))?
        .to_owned();

    let mut watch = daemon.connect().await?;
    initialize_v3(&mut watch, 4).await?;
    let subscribe = json!({"session_id": id});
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
        Some(json!({"session_id": id, "text": "fixture"})),
    )
    .await?;
    assert!(reply["error"].is_null(), "{reply}");
    for tool in ["Agent", "Task", "Bash"] {
        let (event, _) = wait_for_event(&mut watch, |event| {
            event["event"]["update"]["_meta"]["claudeCode"]["toolName"] == tool
        })
        .await?;
        if tool != "Bash" {
            assert_eq!(event["event"]["update"]["_meta"]["subagent"], true);
        }
    }
    wait_for_event(&mut watch, |event| {
        event["event"]["kind"] == "state_changed" && event["event"]["state"] == "idle"
    })
    .await?;

    drop(ws);
    drop(watch);
    let tmp = daemon.tmp;
    daemon.handle.shutdown().await;
    let log_path = tmp
        .path()
        .join("data")
        .join("sessions")
        .join(&id)
        .join("events.jsonl");
    let mut lines = Vec::new();
    let mut stripped = 0;
    for line in std::fs::read_to_string(&log_path)?.lines() {
        let mut event: Value = serde_json::from_str(line)?;
        let update = &mut event["event"]["update"];
        if update.is_object()
            && matches!(
                update["_meta"]["claudeCode"]["toolName"].as_str(),
                Some("Agent" | "Task")
            )
        {
            let meta = update["_meta"].as_object_mut().context("update _meta")?;
            assert_eq!(meta.remove("subagent"), Some(json!(true)));
            stripped += 1;
        }
        lines.push(serde_json::to_string(&event)?);
    }
    assert_eq!(stripped, 2);
    let old_log = format!("{}\n", lines.join("\n"));
    std::fs::write(&log_path, &old_log)?;

    let restarted = SessionTestHarness::start_in(tmp, false).await?;
    let mut ws = restarted.connect().await?;
    initialize_v3(&mut ws, 10).await?;
    let reply = send_rpc(
        &mut ws,
        11,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({"session_id": id})),
    )
    .await?;
    assert!(reply["error"].is_null(), "{reply}");
    let events = reply["result"]["events"]
        .as_array()
        .context("missing replay")?;
    for tool in ["Agent", "Task"] {
        let event = events
            .iter()
            .find(|event| event["event"]["update"]["_meta"]["claudeCode"]["toolName"] == tool)
            .with_context(|| format!("missing replay for {tool}"))?;
        assert_eq!(
            event["event"]["update"]["_meta"]["subagent"], true,
            "{tool} replay must mark a Sub-agent"
        );
    }
    let bash = events
        .iter()
        .find(|event| event["event"]["update"]["_meta"]["claudeCode"]["toolName"] == "Bash")
        .context("missing Bash replay")?;
    assert!(
        bash["event"]["update"]["_meta"].get("subagent").is_none(),
        "Bash must stay a normal tool"
    );
    assert_eq!(
        std::fs::read_to_string(&log_path)?,
        old_log,
        "replay must not rewrite stored events"
    );

    restarted.handle.shutdown().await;
    Ok(())
}
