//! A streamed turn reaches the disk in few appends, and a kill loses nothing.

#[cfg(target_os = "macos")]
use std::collections::HashSet;
use std::fs;
use std::net::{Ipv4Addr, TcpListener};
#[cfg(target_os = "macos")]
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use anyhow::Context as _;
use notify::event::{EventKind, ModifyKind, RenameMode};
use notify::{RecursiveMode, Watcher as _};
use serde_json::{Value, json};
use zaino_daemon::{ENV_CONFIG_DIR, ENV_DATA_DIR, ENV_HOME};
use zaino_protocol::{
    METHOD_SESSION_CREATE, METHOD_SESSION_GET, METHOD_SESSION_PERMISSION, METHOD_SESSION_PROMPT,
    METHOD_SESSION_SUBSCRIBE, METHOD_WORKSPACE_ADD,
};

use super::{
    SessionTestHarness, WsClient, agy_test_login, init_git_repo, initialize_v3,
    register_fake_harness, send_rpc, wait_for_event,
};

async fn create(
    daemon: &SessionTestHarness,
    ws: &mut WsClient,
    harness: &str,
) -> anyhow::Result<String> {
    let repo = daemon.tmp.path().join("appends-repo");
    init_git_repo(&repo)?;
    let added = send_rpc(ws, 2, METHOD_WORKSPACE_ADD, Some(json!({"path":repo}))).await?;
    let workspace = added["result"]["workspace"]["id"].clone();
    let created = send_rpc(
        ws,
        3,
        METHOD_SESSION_CREATE,
        Some(json!({"workspace_id":workspace,"harness":harness})),
    )
    .await?;
    Ok(created["result"]["session"]["id"]
        .as_str()
        .with_context(|| format!("Session ID: {created}"))?
        .to_owned())
}

async fn history(ws: &mut WsClient, id: &str) -> anyhow::Result<Vec<Value>> {
    let reply = send_rpc(
        ws,
        10,
        METHOD_SESSION_SUBSCRIBE,
        Some(json!({"session_id":id})),
    )
    .await?;
    Ok(reply["result"]["events"]
        .as_array()
        .with_context(|| format!("events: {reply}"))?
        .clone())
}

fn chunks(events: &[Value]) -> Vec<&str> {
    events
        .iter()
        .filter(|event| event["event"]["kind"] == "agent_message_chunk")
        .filter_map(|event| event["event"]["text"].as_str())
        .collect()
}

#[cfg(target_os = "macos")]
type FileIdentity = (u64, u64, i64, i64, u64);

#[cfg(target_os = "macos")]
fn file_identity(path: &Path) -> std::io::Result<FileIdentity> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = fs::metadata(path)?;
    Ok((
        meta.dev(),
        meta.ino(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.len(),
    ))
}

fn is_meta_replacement(event: &notify::Event) -> bool {
    matches!(
        event.kind,
        EventKind::Modify(ModifyKind::Name(RenameMode::To | RenameMode::Any))
    ) && event.paths.iter().any(|path| path.ends_with("meta.json"))
}

/// Counts `meta.json` replacements. Linux counts the rename events directly.
/// macOS `FSEvents` reports one atomic rename more than once, so it deduplicates
/// by the file identity read when the callback runs. Two fast replacements can
/// share that identity if both finish before the read, so the macOS count can
/// be too low.
#[derive(Default)]
struct ReplacementCount {
    #[cfg(target_os = "macos")]
    identities: HashSet<FileIdentity>,
    #[cfg(not(target_os = "macos"))]
    events: usize,
}

impl ReplacementCount {
    #[cfg(target_os = "macos")]
    fn record_identity(&mut self, identity: FileIdentity) {
        self.identities.insert(identity);
    }

    #[cfg(not(target_os = "macos"))]
    fn record_event(&mut self) {
        self.events += 1;
    }

    #[cfg(target_os = "macos")]
    fn count(&self) -> usize {
        self.identities.len()
    }

    #[cfg(not(target_os = "macos"))]
    fn count(&self) -> usize {
        self.events
    }
}

struct WatchedEvent {
    event: notify::Event,
    #[cfg(target_os = "macos")]
    identity: Option<FileIdentity>,
}

#[cfg(target_os = "macos")]
fn record_event(event: notify::Event, meta_path: &Path) -> notify::Result<WatchedEvent> {
    let identity = if is_meta_replacement(&event) {
        Some(file_identity(meta_path)?)
    } else {
        None
    };
    Ok(WatchedEvent { event, identity })
}

#[cfg(not(target_os = "macos"))]
fn record_event(event: notify::Event) -> WatchedEvent {
    WatchedEvent { event }
}

#[tokio::test]
async fn long_turn_replaces_the_metadata_only_for_state_changes() -> anyhow::Result<()> {
    let daemon = SessionTestHarness::start().await?;
    register_fake_harness(&daemon.handle, "flood", None, Vec::new());
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let id = create(&daemon, &mut ws, "fake").await?;
    let data = daemon.tmp.path().join("data");
    #[cfg(target_os = "macos")]
    let watched_meta = data.join("sessions").join(&id).join("meta.json");
    #[cfg(target_os = "macos")]
    let callback_meta = watched_meta.clone();
    let (tx, rx) = mpsc::channel();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let recorded = match event {
            Err(error) => Err(error),
            #[cfg(target_os = "macos")]
            Ok(event) => record_event(event, &callback_meta),
            #[cfg(not(target_os = "macos"))]
            Ok(event) => Ok(record_event(event)),
        };
        drop(tx.send(recorded));
    })?;
    watcher.watch(&data, RecursiveMode::Recursive)?;
    // A create-time replacement can be delivered after the watch starts. The start
    // marker orders earlier work before it, so wait for its event before counting.
    fs::write(data.join("watch-start"), b"")?;
    loop {
        let received = rx.recv_timeout(Duration::from_secs(10))??;
        if received
            .event
            .paths
            .iter()
            .any(|path| path.ends_with("watch-start"))
        {
            break;
        }
    }
    // FSEvents reads the identity when it handles the event, so a stale event can
    // still report the identity meta.json had before the prompt.
    #[cfg(target_os = "macos")]
    let before_prompt_identity = file_identity(&watched_meta)?;

    send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id":id,"text":"go"})),
    )
    .await?;
    let (_, seen) = wait_for_event(&mut ws, |event| {
        event["event"]["kind"] == "state_changed" && event["event"]["state"] == "idle"
    })
    .await?;
    let expected: Vec<_> = (1..=1000).map(|n| format!("chunk-{n}")).collect();
    assert_eq!(chunks(&seen), expected);

    // Everything the Daemon did before this file is reported before it.
    fs::write(data.join("watch-end"), b"")?;
    let mut replacements = ReplacementCount::default();
    loop {
        let received = rx.recv_timeout(Duration::from_secs(10))??;
        if received
            .event
            .paths
            .iter()
            .any(|path| path.ends_with("watch-end"))
        {
            break;
        }
        #[cfg(target_os = "macos")]
        if let Some(identity) = received.identity
            && identity != before_prompt_identity
        {
            replacements.record_identity(identity);
        }
        #[cfg(not(target_os = "macos"))]
        if is_meta_replacement(&received.event) {
            replacements.record_event();
        }
    }
    let replaced = replacements.count();
    // Waiting for a reply, running and idle.
    assert!(replaced <= 3, "meta.json was replaced {replaced} times");
    #[cfg(target_os = "linux")]
    assert_eq!(replaced, 3);

    let events = history(&mut ws, &id).await?;
    assert_eq!(chunks(&events), expected);
    let meta: Value = serde_json::from_slice(&fs::read(
        data.join("sessions").join(&id).join("meta.json"),
    )?)?;
    assert_eq!(meta["dto"]["latest_seq"], events.len());
    daemon.handle.shutdown().await;
    Ok(())
}

struct Killed(std::process::Child);

impl Drop for Killed {
    fn drop(&mut self) {
        drop(self.0.kill());
        drop(self.0.wait());
    }
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "Linear restart-recovery scenario; keeping setup, kill, restart, and assertions together reads sequentially"
)]
async fn restart_closes_an_interrupted_turn_once() -> anyhow::Result<()> {
    let daemon = SessionTestHarness::start().await?;
    let home = daemon.tmp.path().to_path_buf();
    agy_test_login(&home)?;
    let settings = home.join("config/daemon.toml");
    let existing = fs::read_to_string(&settings)?;
    let program = toml::Value::String(env!("CARGO_BIN_EXE_fake-acp-agent").to_owned());
    fs::write(
        &settings,
        format!(
            "{existing}\n[programs.agy]\ncommand = {program}\nargs = [\"--scenario\", \"permission_allow_deny\"]\n"
        ),
    )?;
    let SessionTestHarness { tmp, handle, .. } = daemon;
    handle.shutdown().await;

    let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
        .local_addr()?
        .port();
    let token = home.join("data/auth-token");
    drop(fs::remove_file(&token));
    let child = Command::new(env!("CARGO_BIN_EXE_zaino-daemon"))
        .args(["serve", "--bind", &format!("127.0.0.1:{port}")])
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env(ENV_HOME, &home)
        .env(ENV_CONFIG_DIR, home.join("config"))
        .env(ENV_DATA_DIR, home.join("data"))
        .env_remove("ZAINO_ROLE")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let server = Killed(child);
    let mut running = None;
    for _ in 0..1500 {
        if let Ok(token) = fs::read_to_string(&token) {
            running = Some(token);
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let spare = SessionTestHarness::start().await?;
    let remote = SessionTestHarness {
        tmp,
        token: running.context("the Daemon did not start")?,
        handle: spare.handle,
        head_intervals: None,
    };
    let mut ws = remote
        .connect_to((Ipv4Addr::LOCALHOST, port).into())
        .await?;
    initialize_v3(&mut ws, 1).await?;
    let id = create(&remote, &mut ws, "agy").await?;
    send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id":id,"text":"run"})),
    )
    .await?;
    let (old_request, _) = wait_for_event(&mut ws, |event| {
        event["session_id"] == id && event["event"]["kind"] == "permission_requested"
    })
    .await?;
    let old_request_id = old_request["event"]["request_id"]
        .as_str()
        .context("old request_id")?
        .to_owned();
    wait_for_event(&mut ws, |event| {
        event["session_id"] == id
            && event["event"]["kind"] == "state_changed"
            && event["event"]["state"] == "needs_you"
    })
    .await?;
    drop(server);

    let log_path = home.join("data/sessions").join(&id).join("events.jsonl");
    let before = fs::read(&log_path)?;
    let SessionTestHarness { tmp, handle, .. } = remote;
    handle.shutdown().await;
    let daemon = SessionTestHarness::start_in(tmp, false).await?;
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let current = send_rpc(
        &mut ws,
        2,
        METHOD_SESSION_GET,
        Some(json!({"session_id": id})),
    )
    .await?;
    assert_eq!(current["result"]["session"]["state"], "idle", "{current}");
    let after = fs::read(&log_path)?;
    assert!(
        after.starts_with(&before),
        "recovery rewrote existing log lines"
    );
    let added = history(&mut ws, &id).await?;
    assert_eq!(
        added.last().map(|e| &e["event"]["kind"]),
        Some(&json!("state_changed"))
    );
    assert_eq!(
        added.last().map(|e| &e["event"]["state"]),
        Some(&json!("idle"))
    );
    assert!(added.iter().any(|e| {
        e["event"]["kind"] == "turn_completed" && e["event"]["stop_reason"] == "cancelled"
    }));
    let seqs: Vec<u64> = added.iter().filter_map(|e| e["seq"].as_u64()).collect();
    assert_eq!(seqs, (1..=seqs.len() as u64).collect::<Vec<_>>());
    let after_first = fs::read(&log_path)?;
    let SessionTestHarness { tmp, handle, .. } = daemon;
    handle.shutdown().await;

    let daemon = SessionTestHarness::start_in(tmp, false).await?;
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let listed = send_rpc(
        &mut ws,
        2,
        zaino_protocol::METHOD_SESSION_LIST,
        Some(json!({})),
    )
    .await?;
    assert_eq!(listed["result"]["sessions"][0]["state"], "idle", "{listed}");
    assert_eq!(
        fs::read(&log_path)?,
        after_first,
        "a second restart added events"
    );

    // After restart, a new prompt gets a distinct request ID, and the old ID
    // is refused without answering the new pending request.
    let prompt = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id": id, "text": "run again"})),
    )
    .await?;
    assert!(prompt["error"].is_null(), "{prompt}");
    let (new_request, _) = wait_for_event(&mut ws, |event| {
        event["session_id"] == id && event["event"]["kind"] == "permission_requested"
    })
    .await?;
    let new_request_id = new_request["event"]["request_id"]
        .as_str()
        .context("new request_id")?
        .to_owned();
    assert_ne!(
        new_request_id, old_request_id,
        "permission request ID repeated after restart"
    );
    let stale = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PERMISSION,
        Some(json!({
            "session_id": id,
            "request_id": old_request_id,
            "decision": "allow"
        })),
    )
    .await?;
    assert!(
        stale["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("not pending")),
        "{stale}"
    );
    let answer = send_rpc(
        &mut ws,
        5,
        METHOD_SESSION_PERMISSION,
        Some(json!({
            "session_id": id,
            "request_id": new_request_id,
            "decision": "allow"
        })),
    )
    .await?;
    assert!(answer["error"].is_null(), "{answer}");
    wait_for_event(&mut ws, |event| {
        event["session_id"] == id && event["event"]["text"] == "permission:allow_once"
    })
    .await?;
    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn a_killed_daemon_keeps_each_event_that_a_client_received() -> anyhow::Result<()> {
    // The store and the settings come from a normal start.
    let daemon = SessionTestHarness::start().await?;
    let home = daemon.tmp.path().to_path_buf();
    agy_test_login(&home)?;
    let settings = home.join("config/daemon.toml");
    let existing = fs::read_to_string(&settings)?;
    let program = toml::Value::String(env!("CARGO_BIN_EXE_fake-acp-agent").to_owned());
    fs::write(
        &settings,
        format!(
            "{existing}\n[programs.agy]\ncommand = {program}\nargs = [\"--scenario\", \"flood\"]\n"
        ),
    )?;
    let SessionTestHarness { tmp, handle, .. } = daemon;
    handle.shutdown().await;

    // A real process, so that it can be killed.
    let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
        .local_addr()?
        .port();
    let token = home.join("data/auth-token");
    drop(fs::remove_file(&token));
    let child = Command::new(env!("CARGO_BIN_EXE_zaino-daemon"))
        .args(["serve", "--bind", &format!("127.0.0.1:{port}")])
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env(ENV_HOME, &home)
        .env(ENV_CONFIG_DIR, home.join("config"))
        .env(ENV_DATA_DIR, home.join("data"))
        .env_remove("ZAINO_ROLE")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let server = Killed(child);
    let mut running = None;
    for _ in 0..1500 {
        if let Ok(token) = fs::read_to_string(&token) {
            running = Some(token);
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Only the address and the token of this handle are used.
    let spare = SessionTestHarness::start().await?;
    let remote = SessionTestHarness {
        tmp,
        token: running.context("the Daemon did not start")?,
        handle: spare.handle,
        head_intervals: None,
    };
    let mut ws = remote
        .connect_to((Ipv4Addr::LOCALHOST, port).into())
        .await?;
    initialize_v3(&mut ws, 1).await?;
    let id = create(&remote, &mut ws, "agy").await?;
    send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id":id,"text":"go and hold"})),
    )
    .await?;
    let (_, received) =
        wait_for_event(&mut ws, |event| event["event"]["text"] == "chunk-200").await?;
    drop(server);

    let SessionTestHarness { tmp, handle, .. } = remote;
    handle.shutdown().await;
    let daemon = SessionTestHarness::start_in(tmp, false).await?;
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let events = history(&mut ws, &id).await?;
    for event in &received {
        let seq = event["seq"].as_u64().context("sequence")?;
        let stored = events
            .iter()
            .find(|stored| stored["seq"].as_u64() == Some(seq));
        assert_eq!(stored, Some(event));
    }
    daemon.handle.shutdown().await;
    Ok(())
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::{ReplacementCount, file_identity};
    use std::fs;

    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "Test replaces meta.json to observe its identity"
    )]
    fn duplicate_notifications_of_one_meta_file_count_once() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let meta = dir.path().join("meta.json");
        fs::write(&meta, b"one")?;
        let mut replacements = ReplacementCount::default();
        replacements.record_identity(file_identity(&meta)?);
        replacements.record_identity(file_identity(&meta)?);
        assert_eq!(replacements.count(), 1);

        let staged = dir.path().join("staged.json");
        fs::write(&staged, b"two")?;
        fs::rename(&staged, &meta)?;
        replacements.record_identity(file_identity(&meta)?);
        assert_eq!(replacements.count(), 2);
        Ok(())
    }
}
