//! Event logs are read when they are needed, not at startup.

use std::fs;
use std::path::PathBuf;

use anyhow::Context as _;
use serde_json::{Value, json};
use tempfile::TempDir;
use zaino_protocol::{
    METHOD_SESSION_ARCHIVE, METHOD_SESSION_CREATE, METHOD_SESSION_GET, METHOD_SESSION_LIST,
    METHOD_SESSION_PROMPT, METHOD_SESSION_SUBSCRIBE, METHOD_WORKSPACE_ADD,
};

use super::{
    SessionTestHarness, WsClient, init_git_repo, initialize_v3, register_fake_harness, send_rpc,
    wait_for_event,
};

fn dir(daemon: &SessionTestHarness, id: &str) -> PathBuf {
    daemon.tmp.path().join("data").join("sessions").join(id)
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
async fn archived_search_metadata_skips_history_until_open() -> anyhow::Result<()> {
    let (daemon, ids) = finished_sessions(1).await?;
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let archived = send_rpc(
        &mut ws,
        2,
        METHOD_SESSION_ARCHIVE,
        Some(json!({"session_id": ids[0]})),
    )
    .await?;
    assert_eq!(archived["result"]["session"]["archived"], true);
    drop(ws);
    let path = dir(&daemon, &ids[0]).join("events.jsonl");
    daemon.handle.shutdown().await;
    fs::write(&path, "broken event\n")?;
    let (daemon, mut ws) = restarted(daemon.tmp).await?;
    let listed = send_rpc(
        &mut ws,
        2,
        METHOD_SESSION_LIST,
        Some(json!(zaino_protocol::SessionListParams::all())),
    )
    .await?;
    let row = &listed["result"]["sessions"][0];
    assert_eq!(row["archived"], true);
    assert_ne!(row["state"], "error");
    assert_eq!(row["project"], "history-repo");
    assert_eq!(
        subscribe(&mut ws, &ids[0]).await?["session"]["state"],
        "error"
    );
    assert_eq!(fs::read_to_string(path)?, "broken event\n");
    daemon.handle.shutdown().await;
    Ok(())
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
#[expect(
    clippy::disallowed_methods,
    reason = "Integration test moves a meta file to model a read error"
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "Integration test moves a log file to model a read error"
)]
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

async fn read_all_pages(ws: &mut WsClient, id: &str) -> anyhow::Result<(Vec<Value>, usize)> {
    let mut all = Vec::new();
    let mut after_seq: Option<u64> = None;
    let mut pages = 0;
    loop {
        let mut params = json!({"session_id": id});
        if let Some(seq) = after_seq {
            params["after_seq"] = json!(seq);
        }
        let reply = send_rpc(
            ws,
            10 + i64::try_from(pages)?,
            METHOD_SESSION_SUBSCRIBE,
            Some(params),
        )
        .await?;
        anyhow::ensure!(reply["error"].is_null(), "subscribe failed: {reply}");
        let raw_len = serde_json::to_vec(&reply)?.len();
        assert!(
            raw_len <= zaino_protocol::MAX_FRAME_SIZE_BYTES,
            "page {pages} exceeded frame limit: {raw_len}"
        );
        pages += 1;
        let result = &reply["result"];
        let events = result["events"].as_array().context("events")?;
        all.extend(events.iter().cloned());
        if result["has_more"].as_bool() != Some(true) {
            break;
        }
        let last = events
            .last()
            .and_then(|e| e["seq"].as_u64())
            .context("has_more without events")?;
        after_seq = Some(last);
        anyhow::ensure!(pages < 64, "too many pages");
    }
    Ok((all, pages))
}

#[tokio::test]
async fn session_history_above_the_frame_limit_opens_through_client_and_bridge()
-> anyhow::Result<()> {
    use futures_util::{SinkExt, StreamExt};
    use std::process::Stdio;
    use tokio_tungstenite::tungstenite::protocol::{Role, WebSocketConfig};

    let (daemon, ids) = finished_sessions(1).await?;
    let id = ids[0].clone();
    let path = dir(&daemon, &id).join("events.jsonl");
    let tmp = daemon.tmp;
    daemon.handle.shutdown().await;

    let mut log = fs::read_to_string(&path)?;
    let mut seq = log.lines().count() as u64;
    let payload = "x".repeat(20 * 1024);
    for i in 0..60 {
        seq += 1;
        let envelope = json!({
            "session_id": id,
            "seq": seq,
            "timestamp_ms": 1_700_000_000_000_u64 + seq,
            "event": {
                "kind": "agent_update",
                "update": {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": format!("tool-{i}"),
                    "status": "completed",
                    "rawOutput": payload,
                }
            }
        });
        log.push_str(&serde_json::to_string(&envelope)?);
        log.push('\n');
    }
    fs::write(&path, &log)?;

    let (daemon, mut ws) = restarted(tmp).await?;
    let (direct_events, direct_pages) = read_all_pages(&mut ws, &id).await?;
    assert!(
        direct_pages >= 2,
        "expected paged reply, got {direct_pages}"
    );
    let expected_seqs: Vec<u64> = (1..=seq).collect();
    let got_seqs: Vec<u64> = direct_events
        .iter()
        .filter_map(|e| e["seq"].as_u64())
        .collect();
    assert_eq!(got_seqs, expected_seqs);

    // Verify the same history opens cleanly through `zaino-daemon bridge`.
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_zaino-daemon"))
        .arg("bridge")
        .env("ZAINO_DATA_DIR", daemon.tmp.path().join("data"))
        .env("ZAINO_BIND", daemon.handle.local_addr.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let pipes = tokio::io::join(
        child.stdout.take().context("stdout")?,
        child.stdin.take().context("stdin")?,
    );
    let config = WebSocketConfig::default()
        .max_message_size(Some(zaino_protocol::MAX_FRAME_SIZE_BYTES))
        .max_frame_size(Some(zaino_protocol::MAX_FRAME_SIZE_BYTES));
    let mut bridge =
        tokio_tungstenite::WebSocketStream::from_raw_socket(pipes, Role::Client, Some(config))
            .await;
    let init = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocol_version": zaino_protocol::PROTOCOL_VERSION,
            "nonce": ([7_u8; 32]),
            "client_name": "test",
            "client_version": "1",
            "capabilities": {"live_notifications": true}
        }
    });
    bridge
        .send(tokio_tungstenite::tungstenite::Message::text(
            init.to_string(),
        ))
        .await?;
    let init_reply = tokio::time::timeout(std::time::Duration::from_secs(5), bridge.next())
        .await?
        .context("bridge init")??;
    assert_eq!(
        serde_json::from_str::<Value>(init_reply.to_text()?)?["result"]["protocol_version"],
        zaino_protocol::PROTOCOL_VERSION
    );

    let mut bridge_events = Vec::new();
    let mut after_seq: Option<u64> = None;
    let mut bridge_pages = 0;
    loop {
        let mut params = json!({"session_id": id});
        if let Some(seq_cursor) = after_seq {
            params["after_seq"] = json!(seq_cursor);
        }
        let request_id = 100 + bridge_pages;
        let req = json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "method": METHOD_SESSION_SUBSCRIBE,
            "params": params,
        });
        bridge
            .send(tokio_tungstenite::tungstenite::Message::text(
                req.to_string(),
            ))
            .await?;
        // Live notifications can arrive before the reply.
        let reply = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(10), bridge.next())
                .await?
                .context("bridge subscribe")??;
            let text = frame.to_text()?;
            assert!(text.len() <= zaino_protocol::MAX_FRAME_SIZE_BYTES);
            let message: Value = serde_json::from_str(text)?;
            if message["id"] == json!(request_id) {
                break message;
            }
        };
        anyhow::ensure!(reply["error"].is_null(), "bridge subscribe error: {reply}");
        bridge_pages += 1;
        let events = reply["result"]["events"].as_array().context("events")?;
        bridge_events.extend(events.iter().cloned());
        if reply["result"]["has_more"].as_bool() != Some(true) {
            break;
        }
        after_seq = events.last().and_then(|e| e["seq"].as_u64());
        anyhow::ensure!(bridge_pages < 64, "too many bridge pages");
    }
    assert!(bridge_pages >= 2);
    let bridge_seqs: Vec<u64> = bridge_events
        .iter()
        .filter_map(|e| e["seq"].as_u64())
        .collect();
    assert_eq!(bridge_seqs, expected_seqs);

    bridge.close(None).await?;
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(5), child.wait())
            .await??
            .success()
    );
    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn one_event_above_the_frame_limit_keeps_the_connection() -> anyhow::Result<()> {
    let (daemon, ids) = finished_sessions(1).await?;
    let id = ids[0].clone();
    let path = dir(&daemon, &id).join("events.jsonl");
    let tmp = daemon.tmp;
    daemon.handle.shutdown().await;

    let mut log = fs::read_to_string(&path)?;
    let big_seq = log.lines().count() as u64 + 1;
    let after_seq = big_seq + 1;
    let huge = "Z".repeat(1_800_000);
    let big_event = json!({
        "session_id": id,
        "seq": big_seq,
        "timestamp_ms": 1_700_000_001_000_u64,
        "event": {
            "kind": "agent_update",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "huge-tool",
                "status": "completed",
                "rawOutput": huge,
            }
        }
    });
    let trailing = json!({
        "session_id": id,
        "seq": after_seq,
        "timestamp_ms": 1_700_000_002_000_u64,
        "event": {
            "kind": "agent_message_chunk",
            "text": "after-huge"
        }
    });
    log.push_str(&serde_json::to_string(&big_event)?);
    log.push('\n');
    log.push_str(&serde_json::to_string(&trailing)?);
    log.push('\n');
    fs::write(&path, &log)?;

    let (daemon, mut ws) = restarted(tmp).await?;
    let (events, pages) = read_all_pages(&mut ws, &id).await?;
    assert!(pages >= 2, "expected multiple pages around oversized event");
    let got_seqs: Vec<u64> = events.iter().filter_map(|e| e["seq"].as_u64()).collect();
    assert_eq!(got_seqs, (1..=after_seq).collect::<Vec<_>>());
    let big_wire = events
        .iter()
        .find(|e| e["seq"].as_u64() == Some(big_seq))
        .context("missing big event")?;
    let big_text = serde_json::to_string(big_wire)?;
    assert!(
        big_text.contains("[truncated]"),
        "expected visible truncation mark in wire event"
    );
    assert!(big_text.len() < zaino_protocol::MAX_FRAME_SIZE_BYTES);

    // `events.jsonl` must preserve the full event untouched.
    let disk_log = fs::read_to_string(&path)?;
    assert_eq!(disk_log, log);

    // The connection must stay open and answer another RPC.
    let listed = send_rpc(&mut ws, 99, METHOD_SESSION_LIST, Some(json!({}))).await?;
    assert!(listed["error"].is_null(), "connection failed: {listed}");
    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn large_session_record_and_large_event_subscribe_within_frame_limit() -> anyhow::Result<()> {
    let (daemon, ids) = finished_sessions(1).await?;
    let id = ids[0].clone();
    let session_dir = dir(&daemon, &id);
    let meta_path = session_dir.join("meta.json");
    let log_path = session_dir.join("events.jsonl");
    let tmp = daemon.tmp;
    daemon.handle.shutdown().await;

    let mut meta: Value = serde_json::from_str(&fs::read_to_string(&meta_path)?)?;
    let expected_ws = meta["dto"]["workspace_id"].clone();
    let expected_harness = meta["dto"]["harness"].clone();
    let expected_role = meta["dto"]["role"].clone();
    let expected_lineup = meta["dto"]["lineup_id"].clone();
    meta["dto"]["title"] = json!("T".repeat(1_046_000));
    meta["effective_config"] = json!({
        "rows": (0..200).map(|i| json!({
            "name": format!("rule-{i}"),
            "path": format!("/tmp/store/rules/{}.md", "r".repeat(200)),
            "category": "rules",
            "timing": "at_start",
            "source": {"kind": "zaino", "store_path": format!("rules/rule-{i}.md"), "drifted": false, "overridden_by_project": false},
            "tokens": {"kind": "exact", "tokens": 10}
        })).collect::<Vec<_>>(),
        "total_at_start_tokens": 2000
    });
    let meta_bytes = serde_json::to_vec_pretty(&meta)?;
    fs::write(&meta_path, &meta_bytes)?;

    let mut log = fs::read_to_string(&log_path)?;
    let big_seq = log.lines().count() as u64 + 1;
    let after_seq = big_seq + 1;
    let big_event = json!({
        "session_id": id,
        "seq": big_seq,
        "timestamp_ms": 1_700_000_001_000_u64,
        "event": {
            "kind": "agent_message_chunk",
            "text": "M".repeat(1_200_000),
        }
    });
    let trailing = json!({
        "session_id": id,
        "seq": after_seq,
        "timestamp_ms": 1_700_000_002_000_u64,
        "event": {
            "kind": "agent_message_chunk",
            "text": "after-large-record",
        }
    });
    log.push_str(&serde_json::to_string(&big_event)?);
    log.push('\n');
    log.push_str(&serde_json::to_string(&trailing)?);
    log.push('\n');
    fs::write(&log_path, &log)?;

    let (daemon, mut ws) = restarted(tmp).await?;
    let first_page = send_rpc(
        &mut ws,
        1,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({"session_id": id})),
    )
    .await?;
    assert!(
        first_page["error"].is_null(),
        "subscribe failed: {first_page}"
    );
    assert_eq!(first_page["result"]["session"]["id"], id);
    assert_eq!(first_page["result"]["session"]["harness"], expected_harness);
    assert_eq!(first_page["result"]["session"]["workspace_id"], expected_ws);
    assert_eq!(first_page["result"]["session"]["role"], expected_role);
    assert_eq!(
        first_page["result"]["session"]["lineup_id"],
        expected_lineup
    );

    let (events, pages) = read_all_pages(&mut ws, &id).await?;
    assert!(pages >= 2, "expected paged reply, got {pages}");
    let got_seqs: Vec<u64> = events.iter().filter_map(|e| e["seq"].as_u64()).collect();
    assert_eq!(got_seqs, (1..=after_seq).collect::<Vec<_>>());
    let big_wire = events
        .iter()
        .find(|e| e["seq"].as_u64() == Some(big_seq))
        .context("missing big event")?;
    assert_eq!(big_wire["session_id"], id);
    assert!(
        serde_json::to_string(big_wire)?.contains("[truncated]"),
        "expected visible truncation mark in big wire event"
    );

    // On-disk history and metadata stay unchanged.
    assert_eq!(fs::read_to_string(&log_path)?, log);
    assert_eq!(fs::read(&meta_path)?, meta_bytes);

    let ping = send_rpc(&mut ws, 99, METHOD_SESSION_LIST, Some(json!({}))).await?;
    // session.list may return an oversized-frame error if SessionDto exceeds the limit,
    // which still keeps the connection open.
    assert!(
        !ping["result"].is_null() || ping["error"]["message"].as_str().is_some(),
        "connection did not return a JSON-RPC response: {ping}"
    );
    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn oversized_non_text_event_variants_subscribe_within_frame_limit() -> anyhow::Result<()> {
    let (daemon, ids) = finished_sessions(1).await?;
    let id = ids[0].clone();
    let log_path = dir(&daemon, &id).join("events.jsonl");
    let tmp = daemon.tmp;
    daemon.handle.shutdown().await;

    let mut log = fs::read_to_string(&log_path)?;
    let mut seq = log.lines().count() as u64;
    let first_big = seq + 1;

    let many_keys: serde_json::Map<String, Value> =
        (0..100_000).map(|i| (format!("k{i}"), json!(i))).collect();
    let variants = vec![
        json!({
            "kind": "progress_changed",
            "progress": {
                "pinned": false,
                "step": {
                    "position": 1,
                    "count": 1,
                    "text": "P".repeat(1_200_000),
                    "entries": [{"text": "step", "status": "current"}],
                }
            }
        }),
        json!({
            "kind": "model_mode_changed",
            "model": {
                "current_id": "model-9999",
                "available": (0..10_000).map(|i| json!({
                    "id": format!("model-{i}"),
                    "name": "N".repeat(120),
                })).collect::<Vec<_>>(),
            }
        }),
        json!({
            "kind": "agent_update",
            "update": many_keys,
        }),
    ];

    let mut big_seqs = Vec::new();
    for event in variants {
        seq += 1;
        big_seqs.push(seq);
        let envelope = json!({
            "session_id": id,
            "seq": seq,
            "timestamp_ms": 1_700_000_001_000_u64 + seq,
            "event": event,
        });
        log.push_str(&serde_json::to_string(&envelope)?);
        log.push('\n');
    }
    seq += 1;
    let trailing = json!({
        "session_id": id,
        "seq": seq,
        "timestamp_ms": 1_700_000_010_000_u64,
        "event": {
            "kind": "agent_message_chunk",
            "text": "after-variants",
        }
    });
    log.push_str(&serde_json::to_string(&trailing)?);
    log.push('\n');
    fs::write(&log_path, &log)?;

    let (daemon, mut ws) = restarted(tmp).await?;
    let (events, pages) = read_all_pages(&mut ws, &id).await?;
    assert!(
        pages >= big_seqs.len(),
        "expected at least one page per oversized event, got {pages}"
    );
    let got_seqs: Vec<u64> = events.iter().filter_map(|e| e["seq"].as_u64()).collect();
    assert_eq!(got_seqs, (1..=seq).collect::<Vec<_>>());
    for big_seq in first_big..seq {
        let wire = events
            .iter()
            .find(|e| e["seq"].as_u64() == Some(big_seq))
            .context("missing oversized variant event")?;
        assert_eq!(wire["session_id"], id);
        if wire["event"]["kind"] == "model_mode_changed" {
            let model = &wire["event"]["model"];
            assert_eq!(model["current_id"], "model-9999");
            let available = model["available"].as_array().context("available")?;
            assert!(
                available
                    .iter()
                    .all(|opt| opt["id"].as_str().is_some_and(|s| !s.is_empty())),
                "must not emit synthetic option with empty id"
            );
            assert!(
                available.iter().any(|opt| opt["id"] == "model-9999"),
                "current_id option should be kept when it fits"
            );
        } else {
            assert!(
                serde_json::to_string(wire)?.contains("[truncated]"),
                "expected [truncated] mark for event seq {big_seq}"
            );
        }
    }
    assert_eq!(fs::read_to_string(&log_path)?, log);
    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn oversized_stored_identifier_returns_error_without_mutating_id() -> anyhow::Result<()> {
    let (daemon, ids) = finished_sessions(1).await?;
    let id = ids[0].clone();
    let log_path = dir(&daemon, &id).join("events.jsonl");
    let tmp = daemon.tmp;
    daemon.handle.shutdown().await;

    let mut log = fs::read_to_string(&log_path)?;
    let seq = log.lines().count() as u64 + 1;
    let huge_req_id = "R".repeat(1_200_000);
    let envelope = json!({
        "session_id": id,
        "seq": seq,
        "timestamp_ms": 1_700_000_001_000_u64,
        "event": {
            "kind": "permission_resolved",
            "request_id": huge_req_id,
            "decision": "allow",
        }
    });
    log.push_str(&serde_json::to_string(&envelope)?);
    log.push('\n');
    fs::write(&log_path, &log)?;

    let (daemon, mut ws) = restarted(tmp).await?;
    let mut after_seq: Option<u64> = None;
    let mut pages = 0;
    let message = loop {
        let mut params = json!({"session_id": id});
        if let Some(cursor) = after_seq {
            params["after_seq"] = json!(cursor);
        }
        let reply = send_rpc(&mut ws, 10 + pages, METHOD_SESSION_SUBSCRIBE, Some(params)).await?;
        if let Some(msg) = reply["error"]["message"].as_str() {
            break msg.to_owned();
        }
        let result = &reply["result"];
        let events = result["events"].as_array().context("events")?;
        assert_eq!(result["has_more"].as_bool(), Some(true));
        after_seq = events.last().and_then(|e| e["seq"].as_u64());
        pages += 1;
        anyhow::ensure!(pages < 16, "never reached oversized event");
    };
    assert!(
        message.contains("exceeds maximum frame size"),
        "unexpected error: {message}"
    );
    assert_eq!(fs::read_to_string(&log_path)?, log);
    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn oversized_session_dto_get_and_list_fit_frame_limit() -> anyhow::Result<()> {
    let (daemon, ids) = finished_sessions(2).await?;
    let (big_id, normal_id) = (ids[0].clone(), ids[1].clone());
    let big_meta_path = dir(&daemon, &big_id).join("meta.json");
    let big_log_path = dir(&daemon, &big_id).join("events.jsonl");
    let normal_meta_path = dir(&daemon, &normal_id).join("meta.json");
    let tmp = daemon.tmp;
    daemon.handle.shutdown().await;

    let mut big_meta: Value = serde_json::from_str(&fs::read_to_string(&big_meta_path)?)?;
    let expected_ws = big_meta["dto"]["workspace_id"].clone();
    let expected_harness = big_meta["dto"]["harness"].clone();
    let expected_role = big_meta["dto"]["role"].clone();
    let expected_lineup = big_meta["dto"]["lineup_id"].clone();
    big_meta["dto"]["title"] = json!("T".repeat(1_100_000));
    big_meta["dto"]["error"] = json!("E".repeat(10_000));
    big_meta["dto"]["read_only_reason"] = json!("R".repeat(10_000));
    big_meta["dto"]["model"] = json!({
        "current_id": "model-keep",
        "available": (0..100).map(|i| json!({
            "id": if i == 99 { "model-keep".to_owned() } else { format!("model-{i}") },
            "name": "N".repeat(200),
            "description": "D".repeat(200),
        })).collect::<Vec<_>>(),
    });
    big_meta["dto"]["mode"] = json!({
        "current_id": "mode-keep",
        "available": (0..50).map(|i| json!({
            "id": if i == 49 { "mode-keep".to_owned() } else { format!("mode-{i}") },
            "name": "M".repeat(200),
        })).collect::<Vec<_>>(),
    });
    let big_meta_bytes = serde_json::to_vec(&big_meta)?;
    fs::write(&big_meta_path, &big_meta_bytes)?;
    let big_log_bytes = fs::read(&big_log_path)?;

    let mut normal_meta: Value = serde_json::from_str(&fs::read_to_string(&normal_meta_path)?)?;
    normal_meta["dto"]["title"] = json!("normal session title");
    fs::write(&normal_meta_path, serde_json::to_vec(&normal_meta)?)?;

    let (daemon, mut ws) = restarted(tmp).await?;
    let got = send_rpc(
        &mut ws,
        10,
        METHOD_SESSION_GET,
        Some(json!({"session_id": big_id})),
    )
    .await?;
    assert!(got["error"].is_null(), "session.get failed: {got}");
    let got_session = &got["result"]["session"];
    assert_eq!(got_session["id"], big_id);
    assert_eq!(got_session["workspace_id"], expected_ws);
    assert_eq!(got_session["harness"], expected_harness);
    assert_eq!(got_session["role"], expected_role);
    assert_eq!(got_session["lineup_id"], expected_lineup);
    assert_eq!(got_session["model"]["current_id"], "model-keep");
    assert_eq!(got_session["mode"]["current_id"], "mode-keep");
    assert!(
        got_session["title"]
            .as_str()
            .is_some_and(|t| t.contains("[truncated]")),
        "expected truncated title in session.get: {got_session}"
    );
    assert!(serde_json::to_vec(&got)?.len() <= zaino_protocol::MAX_FRAME_SIZE_BYTES);

    let listed = send_rpc(&mut ws, 11, METHOD_SESSION_LIST, Some(json!({}))).await?;
    assert!(listed["error"].is_null(), "session.list failed: {listed}");
    assert!(serde_json::to_vec(&listed)?.len() <= zaino_protocol::MAX_FRAME_SIZE_BYTES);
    let sessions = listed["result"]["sessions"]
        .as_array()
        .context("sessions")?;
    assert_eq!(sessions.len(), 2);
    let big_wire = sessions
        .iter()
        .find(|s| s["id"] == big_id.as_str())
        .context("missing big session")?;
    let normal_wire = sessions
        .iter()
        .find(|s| s["id"] == normal_id.as_str())
        .context("missing normal session")?;
    assert_eq!(big_wire["workspace_id"], expected_ws);
    assert_eq!(big_wire["harness"], expected_harness);
    assert_eq!(big_wire["role"], expected_role);
    assert_eq!(big_wire["lineup_id"], expected_lineup);
    assert_eq!(big_wire["model"]["current_id"], "model-keep");
    assert_eq!(big_wire["mode"]["current_id"], "mode-keep");
    assert!(
        big_wire["title"]
            .as_str()
            .is_some_and(|t| t.contains("[truncated]"))
    );
    assert_eq!(normal_wire["title"], "normal session title");

    // On-disk metadata and history remain unchanged.
    assert_eq!(fs::read(&big_meta_path)?, big_meta_bytes);
    assert_eq!(fs::read(&big_log_path)?, big_log_bytes);
    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn session_list_many_records_with_large_titles_fits_frame_limit() -> anyhow::Result<()> {
    let (daemon, ids) = finished_sessions(1).await?;
    let base_id = ids[0].clone();
    let sessions_root = daemon.tmp.path().join("data").join("sessions");
    let template_meta_bytes = fs::read_to_string(sessions_root.join(&base_id).join("meta.json"))?;
    let tmp = daemon.tmp;
    daemon.handle.shutdown().await;

    let count = 1_200_usize;
    let template: Value = serde_json::from_str(&template_meta_bytes)?;
    let big_title = "T".repeat(1_100);
    let mut updated_base = template.clone();
    updated_base["dto"]["title"] = json!(big_title);
    fs::write(
        sessions_root.join(&base_id).join("meta.json"),
        serde_json::to_vec(&updated_base)?,
    )?;
    for i in 2..=count {
        let id = format!("sess-{i}");
        let sdir = sessions_root.join(&id);
        fs::create_dir_all(&sdir)?;
        let mut meta = template.clone();
        meta["dto"]["id"] = json!(id);
        meta["dto"]["title"] = json!(big_title);
        fs::write(sdir.join("meta.json"), serde_json::to_vec(&meta)?)?;
    }

    let (daemon, mut ws) = restarted(tmp).await?;
    let listed = send_rpc(&mut ws, 20, METHOD_SESSION_LIST, Some(json!({}))).await?;
    assert!(listed["error"].is_null(), "session.list failed: {listed}");
    assert!(serde_json::to_vec(&listed)?.len() <= zaino_protocol::MAX_FRAME_SIZE_BYTES);
    let sessions = listed["result"]["sessions"]
        .as_array()
        .context("sessions")?;
    assert_eq!(sessions.len(), count);
    assert!(
        sessions
            .iter()
            .all(|s| { s["id"].as_str().is_some_and(|id| id.starts_with("sess-")) })
    );
    daemon.handle.shutdown().await;
    Ok(())
}
