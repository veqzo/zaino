use super::*;

#[tokio::test]
async fn ticket_binding_from_start_signals_survives_restart() -> anyhow::Result<()> {
    for (branch, github, prompt, expected) in [
        (
            "fix/213-x",
            true,
            "work on #42",
            Some(("acme/project", 213, "branch")),
        ),
        (
            "main",
            true,
            "work on #42 then #73",
            Some(("acme/project", 42, "first_prompt")),
        ),
        (
            "main",
            false,
            "see other/repo#17",
            Some(("other/repo", 17, "first_prompt")),
        ),
        (
            "main",
            false,
            "see https://github.com/x/y/issues/3",
            Some(("x/y", 3, "first_prompt")),
        ),
        ("main", false, "work on #42", None),
        ("main", true, "no reference", None),
    ] {
        let daemon = SessionTestHarness::start().await?;
        register_fake_harness(&daemon.handle, "echo", None, vec![]);
        let repo = daemon.tmp.path().join("repo");
        init_git_repo(&repo)?;
        if github {
            assert!(
                Command::new("git")
                    .current_dir(&repo)
                    .args([
                        "remote",
                        "add",
                        "origin",
                        "https://github.com/acme/project.git"
                    ])
                    .status()?
                    .success()
            );
        }
        assert!(
            Command::new("git")
                .current_dir(&repo)
                .args(["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")])
                .status()?
                .success()
        );
        let mut ws = daemon.connect().await?;
        initialize_v3(&mut ws, 1).await?;
        let added = send_rpc(&mut ws, 2, METHOD_WORKSPACE_ADD, Some(json!({"path":repo}))).await?;
        let created = send_rpc(
            &mut ws,
            3,
            METHOD_SESSION_CREATE,
            Some(json!({"workspace_id":added["result"]["workspace"]["id"],"harness":"fake"})),
        )
        .await?;
        let session = &created["result"]["session"];
        let id = session["id"].as_str().context("missing Session")?;
        let binding = expected
            .map(|(repo, number, source)| json!({ "repo":repo,"number":number,"source":source }));
        assert_eq!(
            session["progress"].get("binding"),
            binding.as_ref().filter(|_| branch != "main")
        );
        let mut watch = daemon.connect().await?;
        initialize_v3(&mut watch, 1).await?;
        for text in [prompt, "switch to other/repo#99"] {
            let result = send_rpc(
                &mut ws,
                4,
                METHOD_SESSION_PROMPT,
                Some(json!({"session_id":id,"text":text})),
            )
            .await?;
            assert!(result["error"].is_null(), "{result}");
            let (_, events) = wait_for_event(&mut watch, |e| e["event"]["state"] == "idle").await?;
            if text == prompt && branch == "main" && binding.is_some() {
                let updates = changes(&events);
                assert_eq!(updates.len(), 1);
                assert_eq!(
                    updates[0]["event"]["progress"].get("binding"),
                    binding.as_ref()
                );
            } else {
                assert_eq!(changes(&events), [] as [&Value; 0]);
            }
        }
        drop(watch);
        drop(ws);
        let restarted = daemon.restart().await?;
        let mut ws = restarted.connect().await?;
        initialize_v3(&mut ws, 1).await?;
        let result = send_rpc(
            &mut ws,
            2,
            METHOD_SESSION_GET,
            Some(json!({"session_id":id})),
        )
        .await?;
        assert_eq!(
            result["result"]["session"]["progress"].get("binding"),
            binding.as_ref()
        );
        restarted.handle.shutdown().await;
    }
    Ok(())
}

fn binding(repo: &str, number: u64, source: &str) -> Value {
    json!({"repo": repo, "number": number, "source": source})
}

fn tool_start(id: &str, command: &str) -> Value {
    json!({
        "sessionUpdate": "tool_call",
        "toolCallId": id,
        "title": command,
        "kind": "execute",
        "status": "in_progress",
        "rawInput": {"command": command}
    })
}

fn tool_done(id: &str) -> Value {
    json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": id,
        "status": "completed"
    })
}

fn tool_failed(id: &str) -> Value {
    json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": id,
        "status": "failed"
    })
}

async fn scripted_progress_session(
    updates: &[Value],
) -> anyhow::Result<(
    SessionTestHarness,
    WsClient,
    WsClient,
    String,
    std::path::PathBuf,
)> {
    scripted_progress_session_with(updates, "echo").await
}

async fn scripted_progress_session_with(
    updates: &[Value],
    scenario: &str,
) -> anyhow::Result<(
    SessionTestHarness,
    WsClient,
    WsClient,
    String,
    std::path::PathBuf,
)> {
    let daemon = SessionTestHarness::start().await?;
    let updates_path = daemon.tmp.path().join("updates.json");
    std::fs::write(&updates_path, serde_json::to_vec(updates)?)?;
    register_fake_harness(
        &daemon.handle,
        scenario,
        None,
        vec!["--turn-updates".into(), updates_path.display().to_string()],
    );
    let repo = daemon.tmp.path().join("repo");
    init_git_repo(&repo)?;
    assert!(
        Command::new("git")
            .current_dir(&repo)
            .args([
                "remote",
                "add",
                "origin",
                "https://github.com/acme/project.git"
            ])
            .status()?
            .success()
    );
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let added = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": repo})),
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
    let id = created["result"]["session"]["id"]
        .as_str()
        .context("missing Session")?
        .to_owned();
    let mut watch = daemon.connect().await?;
    initialize_v3(&mut watch, 1).await?;
    Ok((daemon, ws, watch, id, updates_path))
}

async fn prompt_events(
    ws: &mut WsClient,
    watch: &mut WsClient,
    id: &str,
    text: &str,
) -> anyhow::Result<Vec<Value>> {
    let reply = send_rpc(
        ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": id, "text": text})),
    )
    .await?;
    assert!(reply["error"].is_null(), "{reply}");
    let (_, events) = wait_for_event(watch, |event| {
        event["session_id"] == id && event["event"]["state"] == "idle"
    })
    .await?;
    Ok(events)
}

fn progress_bindings(events: &[Value]) -> Vec<Value> {
    changes(events)
        .into_iter()
        .filter_map(|event| event["event"]["progress"].get("binding").cloned())
        .collect()
}

#[tokio::test]
async fn gh_counted_cli_writes_move_binding() -> anyhow::Result<()> {
    let mut updates = Vec::new();
    for (id, command) in [
        ("c1", "gh issue comment 42 --body hi"),
        ("c2", "gh issue close 43 --comment done"),
        ("c3", "gh issue edit 44 --add-assignee @me"),
        ("c4", "gh issue comment 45 --repo other/repo --body hi"),
    ] {
        updates.push(tool_start(id, command));
        updates.push(tool_done(id));
    }
    let (daemon, mut ws, mut watch, id, _) = scripted_progress_session(&updates).await?;
    let events = prompt_events(&mut ws, &mut watch, &id, "fixture").await?;
    assert_eq!(
        progress_bindings(&events),
        vec![
            binding("acme/project", 42, "gh_comment"),
            binding("acme/project", 43, "gh_close"),
            binding("acme/project", 44, "gh_claim"),
            binding("other/repo", 45, "gh_comment"),
        ]
    );
    drop(watch);
    drop(ws);
    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn gh_ignored_and_failed_tool_calls_do_not_move_binding() -> anyhow::Result<()> {
    let mut updates = Vec::new();
    for (id, command) in [
        ("c1", "gh issue view 42 --json title"),
        ("c2", "gh issue create --title x --body y"),
        ("c3", "gh issue edit 43 --add-label bug"),
        ("c4", "gh issue edit 44 --remove-assignee octocat"),
        (
            "c5",
            "gh api -X PATCH repos/other/repo/issues/45 -f title=new",
        ),
        (
            "c6",
            "gh api -X POST repos/other/repo/issues/46/sub_issues -F sub_issue_id=1",
        ),
        ("c7", "gh api -X GET repos/other/repo/issues/47"),
    ] {
        updates.push(tool_start(id, command));
        updates.push(tool_done(id));
    }
    updates.push(tool_start("failed", "gh issue close 48"));
    updates.push(tool_failed("failed"));
    updates.push(json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "read-kind",
        "title": "gh issue close 49",
        "kind": "read",
        "status": "in_progress",
        "rawInput": {"command": "gh issue close 49"}
    }));
    updates.push(tool_done("read-kind"));
    let (daemon, mut ws, mut watch, id, _) = scripted_progress_session(&updates).await?;
    let events = prompt_events(&mut ws, &mut watch, &id, "fixture").await?;
    assert_eq!(progress_bindings(&events), Vec::<Value>::new());
    let get = send_rpc(
        &mut ws,
        5,
        METHOD_SESSION_GET,
        Some(json!({"session_id": id})),
    )
    .await?;
    assert!(
        get["result"]["session"]["progress"]
            .get("binding")
            .is_none(),
        "{get}"
    );
    drop(watch);
    drop(ws);
    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn gh_api_writes_bind_to_path_repo_and_triggers_do_not_move() -> anyhow::Result<()> {
    let mut updates = Vec::new();
    for (id, command) in [
        (
            "c1",
            "gh api -X POST repos/other/repo/issues/7/comments -f body=hi",
        ),
        (
            "c2",
            "gh api --method PATCH repos/other/repo/issues/8 -f state=closed",
        ),
        (
            "c3",
            "gh api -X PATCH repos/other/repo/issues/9 -f 'assignees[]=octo'",
        ),
        (
            "c4",
            "gh api -X PATCH repos/other/repo/issues/10 -f title=new",
        ),
        (
            "c5",
            "gh api -X POST repos/other/repo/issues/11/sub_issues -F sub_issue_id=1",
        ),
        (
            "c6",
            "gh api -X POST repos/{owner}/{repo}/issues/12/assignees -f 'assignees[]=me'",
        ),
        ("c7", "gh api -X GET repos/other/repo/issues/13"),
    ] {
        updates.push(tool_start(id, command));
        updates.push(tool_done(id));
    }
    let (daemon, mut ws, mut watch, id, _) = scripted_progress_session(&updates).await?;
    let events = prompt_events(&mut ws, &mut watch, &id, "fixture").await?;
    assert_eq!(
        progress_bindings(&events),
        vec![
            binding("other/repo", 7, "gh_comment"),
            binding("other/repo", 8, "gh_close"),
            binding("other/repo", 9, "gh_claim"),
            binding("acme/project", 12, "gh_claim"),
        ]
    );
    drop(watch);
    drop(ws);
    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn newest_counted_write_across_turns_wins() -> anyhow::Result<()> {
    let (daemon, mut ws, mut watch, id, updates_path) = scripted_progress_session(&[
        tool_start("c1", "gh issue comment 42 --body hi"),
        tool_done("c1"),
    ])
    .await?;
    let first = prompt_events(&mut ws, &mut watch, &id, "first").await?;
    assert_eq!(
        progress_bindings(&first),
        vec![binding("acme/project", 42, "gh_comment")]
    );
    std::fs::write(
        &updates_path,
        serde_json::to_vec(&[
            tool_start("c2", "gh issue edit 43 --add-assignee @me"),
            tool_done("c2"),
        ])?,
    )?;
    let second = prompt_events(&mut ws, &mut watch, &id, "second").await?;
    assert_eq!(
        progress_bindings(&second),
        vec![binding("acme/project", 43, "gh_claim")]
    );
    std::fs::write(
        &updates_path,
        serde_json::to_vec(&[tool_start("c3", "gh issue view 44"), tool_done("c3")])?,
    )?;
    let third = prompt_events(&mut ws, &mut watch, &id, "third").await?;
    assert_eq!(progress_bindings(&third), Vec::<Value>::new());
    let get = send_rpc(
        &mut ws,
        5,
        METHOD_SESSION_GET,
        Some(json!({"session_id": id})),
    )
    .await?;
    assert_eq!(
        get["result"]["session"]["progress"]["binding"],
        binding("acme/project", 43, "gh_claim")
    );
    drop(watch);
    drop(ws);
    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn subagent_gh_write_moves_binding_and_survives_restart() -> anyhow::Result<()> {
    let mut start = tool_start("sub-1", "gh issue comment 42 --body delegated");
    start["_meta"] = json!({"parentToolUseId": "agent-1"});
    let mut done = tool_done("sub-1");
    done["_meta"] = json!({"parentToolUseId": "agent-1"});
    let (daemon, mut ws, mut watch, id, _) = scripted_progress_session(&[start, done]).await?;
    let events = prompt_events(&mut ws, &mut watch, &id, "fixture").await?;
    assert_eq!(
        progress_bindings(&events),
        vec![binding("acme/project", 42, "gh_comment")]
    );
    drop(watch);
    drop(ws);
    let restarted = daemon.restart().await?;
    let mut ws = restarted.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let get = send_rpc(
        &mut ws,
        2,
        METHOD_SESSION_GET,
        Some(json!({"session_id": id})),
    )
    .await?;
    assert_eq!(
        get["result"]["session"]["progress"]["binding"],
        binding("acme/project", 42, "gh_comment")
    );
    restarted.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn initialize_advertises_plan() -> anyhow::Result<()> {
    let (daemon, _, session) = start_switch_session("require_plan").await?;
    assert!(session.get("progress").is_none());
    daemon.handle.shutdown().await;
    Ok(())
}

fn plan(id: &str, entries: &[(&str, &str)]) -> Value {
    let entries: Vec<_> = entries
        .iter()
        .map(|(content, status)| json!({"content":content,"status":status,"priority":"medium"}))
        .collect();
    json!({"sessionUpdate":"plan_update","plan":{"type":"items","planId":id,"entries":entries}})
}

fn changes(events: &[Value]) -> Vec<&Value> {
    events
        .iter()
        .filter(|e| e["event"]["kind"] == "progress_changed")
        .collect()
}

#[tokio::test]
async fn main_plan_changes_live_and_replays_once_in_order() -> anyhow::Result<()> {
    let daemon = SessionTestHarness::start().await?;
    let path = daemon.tmp.path().join("updates.json");
    let active = plan(
        "plan",
        &[
            ("Read", "completed"),
            ("Build", "in_progress"),
            ("Test", "pending"),
        ],
    );
    let child = plan("plan:tool-2", &[("Child", "in_progress")]);
    let done = plan("plan", &[("Read", "completed")]);
    std::fs::write(
        &path,
        serde_json::to_vec(&[&active, &child, &active, &done, &active])?,
    )?;
    register_fake_harness(
        &daemon.handle,
        "echo",
        None,
        vec!["--turn-updates".into(), path.display().to_string()],
    );
    let repo = daemon.tmp.path().join("repo");
    init_git_repo(&repo)?;
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let added = send_rpc(&mut ws, 2, METHOD_WORKSPACE_ADD, Some(json!({"path":repo}))).await?;
    let created = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_CREATE,
        Some(json!({
            "workspace_id":added["result"]["workspace"]["id"],"harness":"fake"
        })),
    )
    .await?;
    let id = created["result"]["session"]["id"]
        .as_str()
        .context("missing Session")?;
    let mut watch = daemon.connect().await?;
    initialize_v3(&mut watch, 1).await?;
    let mut legacy = daemon.connect().await?;
    let init = send_rpc(
        &mut legacy,
        1,
        METHOD_INITIALIZE,
        Some(json!({
            "protocol_version":PROTOCOL_VERSION,"nonce":([7_u8;32]),"client_name":"legacy",
            "client_version":"0.1.0","capabilities":{"live_notifications":true}
        })),
    )
    .await?;
    assert!(init["error"].is_null());
    let prompted = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id":id,"text":"fixture"})),
    )
    .await?;
    assert!(prompted["error"].is_null(), "{prompted}");
    let (_, live) = wait_for_event(&mut watch, |e| e["event"]["kind"] == "turn_completed").await?;
    let events = changes(&live);
    assert_eq!(events.len(), 3);
    let progress = json!({"pinned":false,"step":{"position":2,"count":3,"text":"Build","entries":[
        {"text":"Read","status":"done"},{"text":"Build","status":"current"},{"text":"Test","status":"rest"}
    ]}});
    assert_eq!(events[0]["event"]["progress"], progress);
    assert!(events[1]["event"]["progress"]["step"].is_null());
    assert_eq!(events[2]["event"]["progress"], progress);
    let (_, old_live) =
        wait_for_event(&mut legacy, |e| e["event"]["kind"] == "turn_completed").await?;
    let old_replay = send_rpc(
        &mut legacy,
        2,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({"session_id":id})),
    )
    .await?;
    let replayed = old_replay["result"]["events"]
        .as_array()
        .context("legacy replay")?;
    for (old, new) in old_live.iter().zip(&live) {
        assert_eq!(old["seq"], new["seq"]);
        assert!(replayed.contains(old));
        assert_ne!(
            old["event"]["kind"], "progress_changed",
            "legacy Client cannot decode this event"
        );
    }
    assert_eq!(old_live.len(), live.len());
    assert!(
        old_live
            .iter()
            .any(|e| e["event"]["update"]["sessionUpdate"] == "plan"
                && e["event"]["update"]["entries"][1]["content"] == "Build")
    );
    drop(legacy);
    drop(watch);
    drop(ws);
    let restarted = daemon.restart().await?;
    let mut ws = restarted.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let client_list = send_rpc(
        &mut ws,
        5,
        METHOD_SESSION_LIST,
        Some(json!(zaino_protocol::SessionListParams::all())),
    )
    .await?;
    assert_eq!(client_list["result"]["sessions"][0]["progress"], progress);
    let params = json!({"session_id":id});
    let get = send_rpc(&mut ws, 2, METHOD_SESSION_GET, Some(params.clone())).await?;
    assert_eq!(get["result"]["session"]["progress"], progress);
    let list = send_rpc(&mut ws, 3, METHOD_SESSION_LIST, None).await?;
    assert_eq!(list["result"]["sessions"][0]["progress"], progress);
    let replay = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({"session_id":id,"after_seq":events[0]["seq"]})),
    )
    .await?;
    assert_eq!(
        changes(replay["result"]["events"].as_array().context("replay")?),
        events[1..]
    );
    restarted.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn old_raw_plan_rebuilds_step_without_rewriting_history() -> anyhow::Result<()> {
    let (daemon, ws, session) = start_switch_session("echo").await?;
    let id = session["id"].as_str().context("missing Session")?;
    drop(ws);
    daemon.handle.shutdown().await;
    let dir = daemon.tmp.path().join("data/sessions").join(id);
    let path = dir.join("events.jsonl");
    let mut log = std::fs::read_to_string(&path)?;
    let legacy = json!({
        "session_id":id, "seq":session["latest_seq"].as_u64().context("missing sequence")? + 1,
        "timestamp_ms":1, "event":{"kind":"agent_update","update":{
            "sessionUpdate":"plan","entries":[{"content":"Resume","priority":"medium","status":"in_progress"}]
        }}
    });
    log.push_str(&legacy.to_string());
    log.push('\n');
    std::fs::write(&path, &log)?;
    let daemon = SessionTestHarness::start_in(daemon.tmp, false).await?;
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let replay = send_rpc(
        &mut ws,
        2,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({"session_id":id,"after_seq":session["latest_seq"]})),
    )
    .await?;
    assert_eq!(
        replay["result"]["session"]["progress"]["step"]["text"],
        "Resume"
    );
    assert_eq!(replay["result"]["events"], json!([legacy]));
    assert_eq!(std::fs::read_to_string(path)?, log);
    daemon.handle.shutdown().await;
    Ok(())
}

fn agy_update_steps_fixture() -> anyhow::Result<Vec<Value>> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../zaino-harness/tests/fixtures/agy-update-steps.json");
    Ok(serde_json::from_str(&std::fs::read_to_string(path)?)?)
}

fn claude_plan_update() -> Value {
    json!({
        "sessionUpdate": "plan_update",
        "plan": {
            "type": "items",
            "planId": "plan",
            "entries": [
                {"content": "One", "priority": "medium", "status": "completed"},
                {"content": "Two", "priority": "medium", "status": "in_progress"},
                {"content": "Three", "priority": "medium", "status": "pending"}
            ]
        }
    })
}

fn agy_progress() -> Value {
    json!({"pinned":false,"step":{"position":2,"count":3,"text":"Two","entries":[
        {"text":"One","status":"done"},{"text":"Two","status":"current"},{"text":"Three","status":"rest"}
    ]}})
}

#[tokio::test]
async fn agy_update_steps_produces_claude_progress_and_unknown_shape_has_no_step()
-> anyhow::Result<()> {
    let (daemon, mut ws, params) = agy_fixture_with_args(
        env!("CARGO_BIN_EXE_fake-acp-agent"),
        &["--turn-updates", "updates.json"],
    )
    .await?;
    let home = daemon.tmp.path();
    agy_test_login(home)?;
    let updates_path = home.join("repo/updates.json");
    std::fs::write(
        &updates_path,
        serde_json::to_vec(&agy_update_steps_fixture()?)?,
    )?;

    let created = send_rpc(&mut ws, 3, METHOD_SESSION_CREATE, Some(params.clone())).await?;
    assert!(created["error"].is_null(), "{created}");
    let id = created["result"]["session"]["id"]
        .as_str()
        .context("missing Session")?
        .to_owned();
    let mut watch = daemon.connect().await?;
    initialize_v3(&mut watch, 1).await?;
    let prompted = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": id, "text": "fixture"})),
    )
    .await?;
    assert!(prompted["error"].is_null(), "{prompted}");
    let (_, live) = wait_for_event(&mut watch, |e| {
        e["session_id"] == id && e["event"]["kind"] == "turn_completed"
    })
    .await?;
    let events = changes(&live);
    assert_eq!(events.len(), 1, "{live:?}");
    assert_eq!(events[0]["event"]["progress"], agy_progress());
    assert!(live.iter().any(|e| {
        e["session_id"] == id
            && e["event"]["kind"] == "agent_update"
            && e["event"]["update"] == claude_plan_update()
    }));
    let get = send_rpc(
        &mut ws,
        5,
        METHOD_SESSION_GET,
        Some(json!({"session_id": id})),
    )
    .await?;
    assert_eq!(get["result"]["session"]["progress"], agy_progress());

    let unknown = json!([{
        "sessionUpdate": "tool_call",
        "toolCallId": "call-bad",
        "name": "update_steps",
        "title": "Run update_steps",
        "kind": "other",
        "status": "in_progress",
        "rawInput": {"steps": [{"title": "One", "status": "blocked"}]}
    }]);
    std::fs::write(&updates_path, serde_json::to_vec(&unknown)?)?;
    let created_unknown = send_rpc(&mut ws, 6, METHOD_SESSION_CREATE, Some(params)).await?;
    assert!(created_unknown["error"].is_null(), "{created_unknown}");
    let unknown_id = created_unknown["result"]["session"]["id"]
        .as_str()
        .context("missing unknown Session")?
        .to_owned();
    let prompted_unknown = send_rpc(
        &mut ws,
        7,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": unknown_id, "text": "fixture"})),
    )
    .await?;
    assert!(prompted_unknown["error"].is_null(), "{prompted_unknown}");
    let (_, unknown_live) = wait_for_event(&mut watch, |e| {
        e["session_id"] == unknown_id && e["event"]["kind"] == "turn_completed"
    })
    .await?;
    assert!(changes(&unknown_live).is_empty(), "{unknown_live:?}");
    assert!(
        !unknown_live.iter().any(|e| {
            e["session_id"] == unknown_id
                && e["event"]["kind"] == "state_changed"
                && e["event"]["state"] == "error"
        }),
        "{unknown_live:?}"
    );
    let get_unknown = send_rpc(
        &mut ws,
        8,
        METHOD_SESSION_GET,
        Some(json!({"session_id": unknown_id})),
    )
    .await?;
    assert_eq!(get_unknown["result"]["session"]["state"], "idle");
    assert!(
        get_unknown["result"]["session"].get("progress").is_none(),
        "{get_unknown}"
    );
    drop(watch);
    drop(ws);
    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn agy_raw_update_steps_replay_normalizes_without_rewriting_log() -> anyhow::Result<()> {
    let (daemon, mut ws, params) = agy_fixture(env!("CARGO_BIN_EXE_fake-acp-agent")).await?;
    agy_test_login(daemon.tmp.path())?;
    let created = send_rpc(&mut ws, 3, METHOD_SESSION_CREATE, Some(params)).await?;
    assert!(created["error"].is_null(), "{created}");
    let session = created["result"]["session"].clone();
    let id = session["id"]
        .as_str()
        .context("missing Session")?
        .to_owned();
    drop(ws);
    daemon.handle.shutdown().await;

    let path = daemon
        .tmp
        .path()
        .join("data/sessions")
        .join(&id)
        .join("events.jsonl");
    let mut log = std::fs::read_to_string(&path)?;
    let mut fixture = agy_update_steps_fixture()?;
    let raw = fixture.remove(0);
    let legacy = json!({
        "session_id": id,
        "seq": session["latest_seq"].as_u64().context("missing sequence")? + 1,
        "timestamp_ms": 1,
        "event": {"kind": "agent_update", "update": raw}
    });
    log.push_str(&legacy.to_string());
    log.push('\n');
    std::fs::write(&path, &log)?;

    let daemon = SessionTestHarness::start_in(daemon.tmp, false).await?;
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let get = send_rpc(
        &mut ws,
        2,
        METHOD_SESSION_GET,
        Some(json!({"session_id": id})),
    )
    .await?;
    assert_eq!(get["result"]["session"]["progress"], agy_progress());
    let replay = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({"session_id": id, "after_seq": session["latest_seq"]})),
    )
    .await?;
    assert_eq!(replay["result"]["session"]["progress"], agy_progress());
    let events = replay["result"]["events"].as_array().context("replay")?;
    assert_eq!(events.len(), 1, "{replay}");
    assert_eq!(events[0]["seq"], legacy["seq"]);
    assert_eq!(events[0]["event"]["kind"], "agent_update");
    assert_eq!(events[0]["event"]["update"], claude_plan_update());
    assert_eq!(std::fs::read_to_string(&path)?, log);
    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn cancelled_turn_clears_step_and_stays_idle_after_restart() -> anyhow::Result<()> {
    let active = plan(
        "plan",
        &[
            ("Read", "completed"),
            ("Build", "in_progress"),
            ("Test", "pending"),
        ],
    );
    let (daemon, mut ws, mut watch, id, _) =
        scripted_progress_session_with(&[active], "hold_open").await?;
    let prompted = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": id, "text": "hold"})),
    )
    .await?;
    assert!(prompted["error"].is_null(), "{prompted}");
    wait_for_event(&mut watch, |event| {
        event["session_id"] == id
            && event["event"]["kind"] == "progress_changed"
            && event["event"]["progress"]["step"]["text"] == "Build"
    })
    .await?;
    let get = send_rpc(
        &mut ws,
        5,
        METHOD_SESSION_GET,
        Some(json!({"session_id": id})),
    )
    .await?;
    assert_eq!(
        get["result"]["session"]["progress"]["step"]["text"],
        "Build"
    );

    let cancelled = send_rpc(
        &mut ws,
        6,
        METHOD_SESSION_CANCEL,
        Some(json!({"session_id": id})),
    )
    .await?;
    assert!(cancelled["error"].is_null(), "cancel failed: {cancelled}");
    let (_, events) = wait_for_event(&mut watch, |event| {
        event["session_id"] == id
            && event["event"]["kind"] == "state_changed"
            && event["event"]["state"] == "idle"
    })
    .await?;
    assert!(
        events.iter().any(|event| {
            event["event"]["kind"] == "turn_completed"
                && event["event"]["stop_reason"] == "cancelled"
        }),
        "{events:?}"
    );
    let progress_changes = changes(&events);
    assert_eq!(progress_changes.len(), 1, "{events:?}");
    assert!(
        progress_changes[0]["event"]["progress"]
            .get("step")
            .is_none(),
        "{events:?}"
    );
    let get = send_rpc(
        &mut ws,
        7,
        METHOD_SESSION_GET,
        Some(json!({"session_id": id})),
    )
    .await?;
    assert!(
        get["result"]["session"]["progress"].get("step").is_none(),
        "{get}"
    );
    assert_eq!(get["result"]["session"]["state"], "idle");

    drop(watch);
    drop(ws);
    let restarted = daemon.restart().await?;
    let mut ws = restarted.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let get = send_rpc(
        &mut ws,
        2,
        METHOD_SESSION_GET,
        Some(json!({"session_id": id})),
    )
    .await?;
    assert_eq!(get["result"]["session"]["state"], "idle");
    assert!(
        get["result"]["session"]["progress"].get("step").is_none(),
        "{get}"
    );
    restarted.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn pin_none_suppresses_prompt_and_write_until_unpin() -> anyhow::Result<()> {
    let updates = [
        tool_start("c1", "gh issue comment 45 --body hi"),
        tool_done("c1"),
    ];
    let (daemon, mut ws, mut watch, id, _) = scripted_progress_session(&updates).await?;
    let none = send_rpc(
        &mut ws,
        5,
        "session.progress.pin",
        Some(json!({"session_id":id,"ticket":null})),
    )
    .await?;
    assert_eq!(none["result"]["progress"]["pinned"], true);
    let events = prompt_events(&mut ws, &mut watch, &id, "work on #33").await?;
    assert_eq!(progress_bindings(&events), Vec::<Value>::new());
    let back = send_rpc(
        &mut ws,
        6,
        "session.progress.unpin",
        Some(json!({"session_id":id})),
    )
    .await?;
    assert_eq!(
        back["result"]["progress"]["binding"],
        binding("acme/project", 45, "gh_comment")
    );
    drop(watch);
    drop(ws);
    daemon.handle.shutdown().await;
    Ok(())
}
