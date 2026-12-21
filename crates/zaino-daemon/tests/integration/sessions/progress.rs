use super::*;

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
    let progress = json!({"step":{"position":2,"count":3,"text":"Build","entries":[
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
