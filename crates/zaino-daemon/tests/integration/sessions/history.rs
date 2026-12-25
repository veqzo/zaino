//! Event logs are read when they are needed, not at startup.

use std::fs;
use std::path::PathBuf;

use anyhow::Context as _;
use serde_json::{Value, json};
use tempfile::TempDir;
use zaino_protocol::{
    METHOD_SESSION_ARCHIVE, METHOD_SESSION_CREATE, METHOD_SESSION_LIST, METHOD_SESSION_PROMPT,
    METHOD_SESSION_SUBSCRIBE, METHOD_WORKSPACE_ADD,
};

use super::{
    SessionTestHarness, WsClient, init_git_repo, initialize_v3, register_fake_harness, send_rpc,
    wait_for_event,
};

fn dir(daemon: &SessionTestHarness, id: &str) -> PathBuf {
    daemon.tmp.path().join("data/sessions").join(id)
}

/// Runs one turn in each new Session and returns the Session IDs.
async fn finished_sessions(count: usize) -> anyhow::Result<(SessionTestHarness, Vec<String>)> {
    let daemon = SessionTestHarness::start().await?;
    register_fake_harness(&daemon.handle, "echo", None, Vec::new());
    let repo = daemon.tmp.path().join("history-repo");
    init_git_repo(&repo)?;
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let added = send_rpc(&mut ws, 2, METHOD_WORKSPACE_ADD, Some(json!({"path":repo}))).await?;
    let workspace = added["result"]["workspace"]["id"].clone();
    let mut ids = Vec::new();
    for _ in 0..count {
        let created = send_rpc(
            &mut ws,
            3,
            METHOD_SESSION_CREATE,
            Some(json!({"workspace_id":workspace,"harness":"fake"})),
        )
        .await?;
        let id = created["result"]["session"]["id"]
            .as_str()
            .context("Session ID")?
            .to_owned();
        send_rpc(
            &mut ws,
            4,
            METHOD_SESSION_PROMPT,
            Some(json!({"session_id":id,"text":"hello"})),
        )
        .await?;
        wait_for_event(&mut ws, |event| {
            event["session_id"] == id.as_str()
                && event["event"]["kind"] == "state_changed"
                && event["event"]["state"] == "idle"
                && event["seq"].as_u64() > Some(1)
        })
        .await?;
        ids.push(id);
    }
    Ok((daemon, ids))
}

async fn subscribe(ws: &mut WsClient, id: &str) -> anyhow::Result<Value> {
    let reply = send_rpc(
        ws,
        10,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({"session_id":id})),
    )
    .await?;
    anyhow::ensure!(reply["error"].is_null(), "subscribe failed: {reply}");
    Ok(reply["result"].clone())
}

async fn restarted(tmp: TempDir) -> anyhow::Result<(SessionTestHarness, WsClient)> {
    let daemon = SessionTestHarness::start_in(tmp, false).await?;
    register_fake_harness(&daemon.handle, "echo", None, Vec::new());
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    Ok((daemon, ws))
}

#[tokio::test]
async fn damaged_log_affects_only_its_session_and_stays_unchanged() -> anyhow::Result<()> {
    let (daemon, ids) = finished_sessions(2).await?;
    let (damaged, whole) = (ids[0].as_str(), ids[1].as_str());
    let path = dir(&daemon, damaged).join("events.jsonl");
    let tmp = daemon.tmp;
    daemon.handle.shutdown().await;
    let good = fs::read_to_string(&path)?;
    let broken = good.replacen('\n', "\nnot an event\n", 1);
    fs::write(&path, &broken)?;

    let (daemon, mut ws) = restarted(tmp).await?;
    let listed = send_rpc(&mut ws, 2, METHOD_SESSION_LIST, Some(json!({}))).await?;
    let sessions = listed["result"]["sessions"].as_array().context("list")?;
    assert_eq!(sessions.len(), 2);
    for session in sessions {
        let state = if session["id"] == damaged {
            "error"
        } else {
            "idle"
        };
        assert_eq!(session["state"], state, "{session}");
    }
    let opened = subscribe(&mut ws, damaged).await?;
    let error = opened["session"]["error"].as_str().context("error")?;
    assert!(error.contains("corrupt event log line 2"), "{error}");
    assert_eq!(opened["events"], json!([]));
    let refused = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id":damaged,"text":"again"})),
    )
    .await?;
    assert!(
        refused["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("damaged")),
        "{refused}"
    );
    let other = subscribe(&mut ws, whole).await?;
    assert_ne!(other["events"], json!([]));
    let archived = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_ARCHIVE,
        Some(json!({"session_id":damaged})),
    )
    .await?;
    assert_eq!(
        archived["result"]["session"]["archived"], true,
        "{archived}"
    );
    assert_eq!(fs::read_to_string(&path)?, broken);

    // A repaired file opens again without a restart.
    fs::write(&path, &good)?;
    let opened = subscribe(&mut ws, damaged).await?;
    assert!(opened["session"]["error"].is_null(), "{opened}");
    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn damaged_meta_affects_only_its_session_and_stays_unchanged() -> anyhow::Result<()> {
    let (daemon, ids) = finished_sessions(2).await?;
    let (damaged, whole) = (ids[1].as_str(), ids[0].as_str());
    let path = dir(&daemon, damaged).join("meta.json");
    let tmp = daemon.tmp;
    daemon.handle.shutdown().await;
    let broken = b"{\"dto\":".to_vec();
    fs::write(&path, &broken)?;

    let (daemon, mut ws) = restarted(tmp).await?;
    let listed = send_rpc(&mut ws, 2, METHOD_SESSION_LIST, Some(json!({}))).await?;
    let sessions = listed["result"]["sessions"].as_array().context("list")?;
    assert_eq!(sessions.len(), 2);
    for session in sessions {
        let state = if session["id"] == damaged {
            "error"
        } else {
            "idle"
        };
        assert_eq!(session["state"], state, "{session}");
    }
    let listed_damaged = sessions
        .iter()
        .find(|session| session["id"] == damaged)
        .context("damaged Session in list")?;
    let error = listed_damaged["error"].as_str().context("error")?;
    assert!(error.contains("meta.json"), "{error}");
    assert!(error.contains(&path.display().to_string()), "{error}");
    let opened = subscribe(&mut ws, damaged).await?;
    assert_eq!(opened["events"], json!([]));
    let opened_error = opened["session"]["error"].as_str().context("error")?;
    assert!(opened_error.contains("meta.json"), "{opened_error}");
    let refused = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id":damaged,"text":"again"})),
    )
    .await?;
    assert!(
        refused["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("damaged")),
        "{refused}"
    );
    let other = subscribe(&mut ws, whole).await?;
    assert_ne!(other["events"], json!([]));
    let repo = daemon.tmp.path().join("history-repo");
    let added = send_rpc(
        &mut ws,
        4,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": repo})),
    )
    .await?;
    let workspace = added["result"]["workspace"]["id"].clone();
    let created = send_rpc(
        &mut ws,
        5,
        METHOD_SESSION_CREATE,
        Some(json!({"workspace_id":workspace,"harness":"fake"})),
    )
    .await?;
    assert!(created["error"].is_null(), "{created}");
    let new_id = created["result"]["session"]["id"]
        .as_str()
        .context("new Session ID")?;
    assert_ne!(new_id, damaged);
    assert_eq!(new_id, "sess-3");
    assert_eq!(fs::read(&path)?, broken);
    daemon.handle.shutdown().await;
    assert_eq!(fs::read(&path)?, broken);
    Ok(())
}

#[tokio::test]
async fn damaged_meta_read_error_has_the_same_result() -> anyhow::Result<()> {
    let (daemon, ids) = finished_sessions(2).await?;
    let (damaged, whole) = (ids[1].as_str(), ids[0].as_str());
    let path = dir(&daemon, damaged).join("meta.json");
    let aside = path.with_extension("aside");
    let tmp = daemon.tmp;
    daemon.handle.shutdown().await;
    // A directory in place of the file: the read fails, but the bytes are not a parse error.
    fs::rename(&path, &aside)?;
    fs::create_dir(&path)?;

    let (daemon, mut ws) = restarted(tmp).await?;
    let listed = send_rpc(&mut ws, 2, METHOD_SESSION_LIST, Some(json!({}))).await?;
    let sessions = listed["result"]["sessions"].as_array().context("list")?;
    assert_eq!(sessions.len(), 2);
    let listed_damaged = sessions
        .iter()
        .find(|session| session["id"] == damaged)
        .context("damaged Session in list")?;
    assert_eq!(listed_damaged["state"], "error", "{listed_damaged}");
    let error = listed_damaged["error"].as_str().context("error")?;
    assert!(error.contains("meta.json"), "{error}");
    let other = subscribe(&mut ws, whole).await?;
    assert_ne!(other["events"], json!([]));
    daemon.handle.shutdown().await;
    assert!(path.is_dir());
    Ok(())
}

#[tokio::test]
async fn damaged_last_line_with_a_newline_is_not_torn() -> anyhow::Result<()> {
    let (daemon, ids) = finished_sessions(1).await?;
    let id = ids[0].as_str();
    let path = dir(&daemon, id).join("events.jsonl");
    let tmp = daemon.tmp;
    daemon.handle.shutdown().await;
    let mut broken = fs::read(&path)?;
    let line = broken.split_inclusive(|byte| *byte == b'\n').count() + 1;
    broken.extend_from_slice(b"not an event\n");
    fs::write(&path, &broken)?;

    let (daemon, mut ws) = restarted(tmp).await?;
    let opened = subscribe(&mut ws, id).await?;
    let error = opened["session"]["error"].as_str().context("error")?;
    assert!(
        error.contains(&format!("corrupt event log line {line}")),
        "{error}"
    );
    let refused = send_rpc(
        &mut ws,
        2,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id":id,"text":"again"})),
    )
    .await?;
    assert!(!refused["error"].is_null(), "{refused}");
    daemon.handle.shutdown().await;
    assert_eq!(fs::read(&path)?, broken);
    Ok(())
}

#[tokio::test]
async fn a_read_error_is_returned_and_is_not_damage() -> anyhow::Result<()> {
    let (daemon, ids) = finished_sessions(1).await?;
    let id = ids[0].as_str();
    let path = dir(&daemon, id).join("events.jsonl");
    let aside = path.with_extension("aside");
    let tmp = daemon.tmp;
    daemon.handle.shutdown().await;
    // A directory in place of the log: the read fails, but no line is corrupt.
    fs::rename(&path, &aside)?;
    fs::create_dir(&path)?;

    let (daemon, mut ws) = restarted(tmp).await?;
    for (method, params) in [
        (METHOD_SESSION_SUBSCRIBE, json!({"session_id":id})),
        (
            METHOD_SESSION_PROMPT,
            json!({"session_id":id,"text":"again"}),
        ),
        (METHOD_SESSION_ARCHIVE, json!({"session_id":id})),
    ] {
        let reply = send_rpc(&mut ws, 2, method, Some(params)).await?;
        assert!(
            reply["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("cannot read the history")),
            "{method}: {reply}"
        );
    }
    let listed = send_rpc(&mut ws, 3, METHOD_SESSION_LIST, Some(json!({}))).await?;
    let session = &listed["result"]["sessions"][0];
    assert_eq!(session["state"], "idle", "{session}");
    assert_eq!(session["archived"], false, "{session}");

    fs::remove_dir(&path)?;
    fs::rename(&aside, &path)?;
    let opened = subscribe(&mut ws, id).await?;
    assert_ne!(opened["events"], json!([]));
    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn restart_corrects_a_running_session_from_its_log() -> anyhow::Result<()> {
    let (daemon, ids) = finished_sessions(1).await?;
    let meta = dir(&daemon, &ids[0]).join("meta.json");
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let before = subscribe(&mut ws, &ids[0]).await?;
    drop(ws);
    let tmp = daemon.tmp;
    daemon.handle.shutdown().await;
    // A crash leaves the metadata behind the log.
    let mut stored: Value = serde_json::from_slice(&fs::read(&meta)?)?;
    stored["dto"]["state"] = json!("running");
    stored["dto"]["latest_seq"] = json!(1);
    fs::write(&meta, serde_json::to_vec(&stored)?)?;

    let daemon = SessionTestHarness::start_in(tmp, false).await?;
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let listed = send_rpc(&mut ws, 2, METHOD_SESSION_LIST, Some(json!({}))).await?;
    let session = &listed["result"]["sessions"][0];
    assert_eq!(session["state"], "idle");
    assert_eq!(session["latest_seq"], before["latest_seq"]);
    // The same history, in the same order.
    assert_eq!(
        subscribe(&mut ws, &ids[0]).await?["events"],
        before["events"]
    );
    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn prompt_after_a_torn_line_keeps_the_log_readable() -> anyhow::Result<()> {
    let (daemon, ids) = finished_sessions(1).await?;
    let id = ids[0].as_str();
    let path = dir(&daemon, id).join("events.jsonl");
    let tmp = daemon.tmp;
    daemon.handle.shutdown().await;
    let mut log = fs::read(&path)?;
    // The line ends inside a character.
    log.extend_from_slice(b"{\"session_id\":\"\xc3");
    fs::write(&path, &log)?;

    let (daemon, mut ws) = restarted(tmp).await?;
    let before = subscribe(&mut ws, id).await?["latest_seq"]
        .as_u64()
        .context("sequence")?;
    send_rpc(
        &mut ws,
        2,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id":id,"text":"again"})),
    )
    .await?;
    wait_for_event(&mut ws, |event| {
        event["event"]["kind"] == "turn_completed" && event["seq"].as_u64() > Some(before)
    })
    .await?;
    let opened = subscribe(&mut ws, id).await?;
    assert!(opened["session"]["error"].is_null(), "{opened}");
    let events = opened["events"].as_array().context("events")?;
    let sequences: Vec<_> = events.iter().filter_map(|e| e["seq"].as_u64()).collect();
    let latest = opened["latest_seq"].as_u64().context("sequence")?;
    assert_eq!(sequences, (1..=latest).collect::<Vec<_>>());
    daemon.handle.shutdown().await;
    Ok(())
}
