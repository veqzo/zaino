//! Every Harness adapter survives the same table of bad fake-agent behavior.

#[path = "../../../src/bin/fake_acp_agent/bad_behavior.rs"]
mod cases;

use std::path::Path;
use std::time::Duration;

use anyhow::Context as _;
use cases::BadBehavior;
use serde_json::{Value, json};
use zaino_harness::Harness;
use zaino_protocol::{
    DOMAIN_ERROR, METHOD_SESSION_ARCHIVE, METHOD_SESSION_CANCEL, METHOD_SESSION_CREATE,
    METHOD_SESSION_GET, METHOD_SESSION_PROMPT, METHOD_SESSION_SET_MODE, METHOD_SESSION_SET_MODEL,
    METHOD_SESSION_SUBSCRIBE, METHOD_WORKSPACE_ADD,
};

use super::{
    SessionTestHarness, WsClient, advance_past_cancel_grace, init_git_repo, initialize_v3,
    next_session_event, process_alive, send_rpc, wait_agent_pid,
};

const COVERED_BAD_BEHAVIORS: [BadBehavior; 14] = [
    BadBehavior::IgnoresCancel,
    BadBehavior::WaitsForPermissionAfterCancel,
    BadBehavior::SendsUnknownRequest,
    BadBehavior::SendsInvalidUtf8Line,
    BadBehavior::SendsLineAboveLimit,
    BadBehavior::ClosesStdoutAndLives,
    BadBehavior::ExitsDuringTurn,
    BadBehavior::ExitsDuringLoad,
    BadBehavior::SendsUpdateAfterTurnEnd,
    BadBehavior::IgnoresStdinEof,
    BadBehavior::ModelSwitchInvalidatesOption,
    BadBehavior::RestoresSelectionsBeforePrompt,
    BadBehavior::CommandChangesMode,
    BadBehavior::ReportsDifferentSelection,
];

#[test]
fn all_bad_behaviors_are_covered() {
    assert_eq!(COVERED_BAD_BEHAVIORS, BadBehavior::ALL);
    for behavior in BadBehavior::ALL {
        assert_eq!(BadBehavior::from_id(behavior.id()), Some(behavior));
    }
}

async fn every_harness_survives(behavior: BadBehavior) -> anyhow::Result<()> {
    for harness in Harness::ALL {
        if !harness.has_session_config() {
            continue;
        }
        run_case(harness, behavior)
            .await
            .with_context(|| format!("{harness} {behavior:?}"))?;
    }
    Ok(())
}

macro_rules! bad_behavior_test {
    ($name:ident, $behavior:expr) => {
        #[tokio::test]
        async fn $name() -> anyhow::Result<()> {
            every_harness_survives($behavior).await
        }
    };
}

bad_behavior_test!(
    every_harness_survives_ignores_cancel,
    BadBehavior::IgnoresCancel
);
bad_behavior_test!(
    every_harness_survives_waits_for_permission_after_cancel,
    BadBehavior::WaitsForPermissionAfterCancel
);
bad_behavior_test!(
    every_harness_survives_sends_unknown_request,
    BadBehavior::SendsUnknownRequest
);
bad_behavior_test!(
    every_harness_survives_sends_invalid_utf8_line,
    BadBehavior::SendsInvalidUtf8Line
);
bad_behavior_test!(
    every_harness_survives_sends_line_above_limit,
    BadBehavior::SendsLineAboveLimit
);
bad_behavior_test!(
    every_harness_survives_closes_stdout_and_lives,
    BadBehavior::ClosesStdoutAndLives
);
bad_behavior_test!(
    every_harness_survives_exits_during_turn,
    BadBehavior::ExitsDuringTurn
);
bad_behavior_test!(
    every_harness_survives_exits_during_load,
    BadBehavior::ExitsDuringLoad
);
bad_behavior_test!(
    every_harness_survives_sends_update_after_turn_end,
    BadBehavior::SendsUpdateAfterTurnEnd
);
bad_behavior_test!(
    every_harness_survives_ignores_stdin_eof,
    BadBehavior::IgnoresStdinEof
);
bad_behavior_test!(
    every_harness_survives_model_switch_invalidates_option,
    BadBehavior::ModelSwitchInvalidatesOption
);
bad_behavior_test!(
    every_harness_survives_restores_selections_before_prompt,
    BadBehavior::RestoresSelectionsBeforePrompt
);
bad_behavior_test!(
    every_harness_survives_command_changes_mode,
    BadBehavior::CommandChangesMode
);
bad_behavior_test!(
    every_harness_survives_reports_different_selection,
    BadBehavior::ReportsDifferentSelection
);

async fn run_case(harness: Harness, behavior: BadBehavior) -> anyhow::Result<()> {
    let test = SessionTestHarness::start_with_setup(|home| {
        let pid_path = home.join("agent.pid");
        let once_marker = home.join("once.marker");
        configure_login(harness, home)?;
        configure_program(home, harness, behavior, &pid_path, &once_marker)?;
        Ok(())
    })
    .await?;
    let home = test.tmp.path().to_path_buf();
    let pid_path = home.join("agent.pid");

    let repo = home.join("repo");
    let (test, ws, mut next_id, session_id, mut recorded_pids) =
        start_case(test, &repo, harness, &pid_path).await?;

    let (test, mut ws) = run_behavior(
        behavior,
        test,
        ws,
        &mut next_id,
        &session_id,
        &pid_path,
        &mut recorded_pids,
    )
    .await?;

    finish_case(
        test,
        &mut ws,
        &session_id,
        &pid_path,
        &mut recorded_pids,
        &mut next_id,
    )
    .await
}

async fn start_case(
    test: SessionTestHarness,
    repo: &Path,
    harness: Harness,
    pid_path: &Path,
) -> anyhow::Result<(SessionTestHarness, WsClient, i64, String, Vec<u32>)> {
    init_git_repo(repo)?;
    let mut ws = test.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let mut next_id = 2_i64;
    let added = rpc(
        &mut ws,
        &mut next_id,
        METHOD_WORKSPACE_ADD,
        json!({"path": repo}),
    )
    .await?;
    assert!(added["error"].is_null(), "workspace add failed: {added}");
    let workspace_id = added["result"]["workspace"]["id"]
        .as_str()
        .context("workspace id")?
        .to_owned();
    let created = rpc(
        &mut ws,
        &mut next_id,
        METHOD_SESSION_CREATE,
        json!({"workspace_id": workspace_id, "harness": harness.as_str()}),
    )
    .await?;
    assert!(
        created["error"].is_null(),
        "Session create failed: {created}"
    );
    let session_id = created["result"]["session"]["id"]
        .as_str()
        .context("session id")?
        .to_owned();
    let recorded_pids = vec![wait_agent_pid(pid_path).await?];
    Ok((test, ws, next_id, session_id, recorded_pids))
}

async fn run_behavior(
    behavior: BadBehavior,
    mut test: SessionTestHarness,
    mut ws: WsClient,
    next_id: &mut i64,
    session_id: &str,
    pid_path: &Path,
    recorded_pids: &mut Vec<u32>,
) -> anyhow::Result<(SessionTestHarness, WsClient)> {
    match behavior {
        BadBehavior::IgnoresCancel => {
            check_ignores_cancel(&mut ws, next_id, session_id, recorded_pids).await?;
        }
        BadBehavior::WaitsForPermissionAfterCancel => {
            check_waits_for_permission_after_cancel(&mut ws, next_id, session_id).await?;
        }
        BadBehavior::SendsUnknownRequest => {
            check_sends_unknown_request(&mut ws, next_id, session_id).await?;
        }
        BadBehavior::SendsInvalidUtf8Line => {
            check_sends_invalid_utf8_line(&mut ws, next_id, session_id).await?;
        }
        BadBehavior::SendsLineAboveLimit => {
            check_sends_line_above_limit(&mut ws, next_id, session_id).await?;
        }
        BadBehavior::ClosesStdoutAndLives => {
            check_closes_stdout_and_lives(&mut ws, next_id, session_id, recorded_pids).await?;
        }
        BadBehavior::ExitsDuringTurn => {
            check_exits_during_turn(&mut ws, next_id, session_id, recorded_pids).await?;
        }
        BadBehavior::ExitsDuringLoad => {
            let (new_test, new_ws, new_next_id) =
                check_failed_load(test, ws, session_id, pid_path, recorded_pids).await?;
            test = new_test;
            ws = new_ws;
            *next_id = new_next_id;
        }
        BadBehavior::SendsUpdateAfterTurnEnd => {
            check_sends_update_after_turn_end(&mut ws, next_id, session_id).await?;
        }
        BadBehavior::IgnoresStdinEof => {
            check_ignores_stdin_eof(&mut ws, next_id, session_id, recorded_pids).await?;
        }
        BadBehavior::ModelSwitchInvalidatesOption => {
            check_model_switch_invalidates_option(&mut ws, next_id, session_id).await?;
        }
        BadBehavior::RestoresSelectionsBeforePrompt => {
            let (new_test, new_ws, new_next_id) =
                check_restored_selections(test, ws, *next_id, session_id).await?;
            test = new_test;
            ws = new_ws;
            *next_id = new_next_id;
        }
        BadBehavior::CommandChangesMode => {
            check_command_changes_mode(&test, &mut ws, next_id, session_id).await?;
        }
        BadBehavior::ReportsDifferentSelection => {
            check_reports_different_selection(&mut ws, next_id, session_id).await?;
        }
    }
    Ok((test, ws))
}

async fn finish_case(
    test: SessionTestHarness,
    ws: &mut WsClient,
    session_id: &str,
    pid_path: &Path,
    recorded_pids: &mut Vec<u32>,
    next_id: &mut i64,
) -> anyhow::Result<()> {
    let current = session_get(ws, next_id, session_id).await?;
    assert!(current["error"].is_null(), "session.get failed: {current}");
    let state = session_state(&current)?;
    assert!(
        !matches!(state, "running" | "waiting_for_reply" | "needs_you"),
        "Session is still busy: {current}"
    );
    let was_archived = current["result"]["session"]["archived"]
        .as_bool()
        .unwrap_or(false);

    check_next_prompt(ws, next_id, session_id).await?;

    let cancel = rpc(
        ws,
        next_id,
        METHOD_SESSION_CANCEL,
        json!({"session_id": session_id}),
    )
    .await?;
    assert!(
        !cancel["error"].is_null(),
        "cancel left a waiting call: {cancel}"
    );
    assert_eq!(cancel["error"]["code"], DOMAIN_ERROR, "{cancel}");
    let cancel_message = cancel["error"]["message"].as_str().unwrap_or("");
    assert!(
        cancel_message.contains("no active turn") || cancel_message.contains("archived"),
        "{cancel}"
    );

    if !was_archived {
        let archived = rpc(
            ws,
            next_id,
            METHOD_SESSION_ARCHIVE,
            json!({"session_id": session_id}),
        )
        .await?;
        assert!(archived["error"].is_null(), "{archived}");
        assert_eq!(archived["result"]["session"]["archived"], true);
    }

    let last_pid = wait_agent_pid(pid_path).await?;
    recorded_pids.push(last_pid);
    for &pid in recorded_pids.iter() {
        wait_for_process_gone(pid).await?;
    }
    test.handle.shutdown().await;
    Ok(())
}

async fn prompt_once(
    ws: &mut WsClient,
    next_id: &mut i64,
    session_id: &str,
) -> anyhow::Result<Value> {
    let prompted = rpc(
        ws,
        next_id,
        METHOD_SESSION_PROMPT,
        json!({"session_id": session_id, "text": "check"}),
    )
    .await?;
    assert!(prompted["error"].is_null(), "{prompted}");
    Ok(prompted)
}

async fn session_get(
    ws: &mut WsClient,
    next_id: &mut i64,
    session_id: &str,
) -> anyhow::Result<Value> {
    rpc(
        ws,
        next_id,
        METHOD_SESSION_GET,
        json!({"session_id": session_id}),
    )
    .await
}

async fn rpc(
    ws: &mut WsClient,
    next_id: &mut i64,
    method: &str,
    params: Value,
) -> anyhow::Result<Value> {
    let id = *next_id;
    *next_id += 1;
    send_rpc(ws, id, method, Some(params)).await
}

async fn wait_event<F>(ws: &mut WsClient, mut done: F) -> anyhow::Result<Vec<Value>>
where
    F: FnMut(&[Value]) -> bool,
{
    let mut seen = Vec::new();
    loop {
        let event = next_session_event(ws).await?;
        seen.push(event);
        if done(&seen) {
            return Ok(seen);
        }
    }
}

fn state_event(seen: &[Value], state: &str, reason: &str) -> bool {
    seen.iter().any(|event| {
        event["event"]["kind"] == "state_changed"
            && event["event"]["state"] == state
            && (reason.is_empty() || event["event"]["reason"] == reason)
    })
}

fn chunk_event(seen: &[Value], text: &str) -> bool {
    seen.iter().any(|event| {
        event["event"]["kind"] == "agent_message_chunk" && event["event"]["text"] == text
    })
}

fn turn_completed(seen: &[Value], stop_reason: &str) -> bool {
    seen.iter().any(|event| {
        event["event"]["kind"] == "turn_completed" && event["event"]["stop_reason"] == stop_reason
    })
}

fn session_state(reply: &Value) -> anyhow::Result<&str> {
    reply["result"]["session"]["state"]
        .as_str()
        .context("Session state")
}

fn available_ids(selection: &Value) -> anyhow::Result<Vec<&str>> {
    selection["available"]
        .as_array()
        .context("selection available")?
        .iter()
        .map(|option| option["id"].as_str().context("selection option id"))
        .collect()
}

fn error_message(seen: &[Value], reason: &str) -> String {
    seen.iter()
        .find(|event| {
            event["event"]["kind"] == "state_changed"
                && event["event"]["state"] == "error"
                && event["event"]["reason"] == reason
        })
        .and_then(|event| event["event"]["error"].as_str())
        .unwrap_or("")
        .to_owned()
}

async fn wait_for_process_gone(pid: u32) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while process_alive(pid)? {
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "process {pid} was left running"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Ok(())
}

fn configure_program(
    home: &Path,
    harness: Harness,
    behavior: BadBehavior,
    pid_path: &Path,
    once_marker: &Path,
) -> anyhow::Result<()> {
    let program = harness
        .acp_launch_spec()
        .program
        .to_str()
        .context("Harness ACP program is not UTF-8")?
        .to_owned();
    let mut args = vec![
        "--scenario".to_owned(),
        behavior.id().to_owned(),
        "--pid-file".to_owned(),
        pid_path.display().to_string(),
    ];
    if behavior == BadBehavior::ExitsDuringLoad {
        args.push("--once-marker".to_owned());
        args.push(once_marker.display().to_string());
    }
    let mut program_entry = toml::map::Map::new();
    program_entry.insert(
        "command".to_owned(),
        toml::Value::String(env!("CARGO_BIN_EXE_fake-acp-agent").to_owned()),
    );
    program_entry.insert(
        "args".to_owned(),
        toml::Value::Array(args.into_iter().map(toml::Value::String).collect()),
    );
    let mut programs = toml::map::Map::new();
    programs.insert(program, toml::Value::Table(program_entry));
    let mut extra = toml::map::Map::new();
    extra.insert("programs".to_owned(), toml::Value::Table(programs));
    let extra = toml::to_string(&toml::Value::Table(extra))?;
    let settings_path = home.join("config/daemon.toml");
    let existing = std::fs::read_to_string(&settings_path)?;
    std::fs::write(&settings_path, format!("{existing}\n{extra}"))?;
    Ok(())
}

fn configure_login(harness: Harness, home: &Path) -> anyhow::Result<()> {
    let secrets = zaino_config::SecretMap::new();
    if let Err(zaino_harness::LoginError::Missing(var)) =
        harness.resolve_login(&zaino_harness::LoginInputs {
            home,
            root: home,
            secrets: &secrets,
            mode: harness.default_login_mode(),
        })
    {
        let path = home.join("config/.env");
        let existing = match std::fs::read_to_string(&path) {
            Ok(existing) => existing,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error.into()),
        };
        let prefix = format!("{var}=");
        if !existing.lines().any(|line| line.starts_with(&prefix)) {
            let line = format!("{var}=synthetic-fixture\n"); // secret-scan:allow
            std::fs::write(&path, format!("{existing}{line}"))?;
            restrict_permissions(&path)?;
        }
    }
    for link in harness.session_credential_links(home, home) {
        let file = link.source;
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&file, br#"{"token":"synthetic-fixture"}"#)?;
        restrict_permissions(&file)?;
    }
    Ok(())
}

#[cfg(unix)]
fn restrict_permissions(path: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(not(unix))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "Matches the Unix helper's Result signature; Windows has no Unix mode bits"
)]
fn restrict_permissions(_path: &Path) -> anyhow::Result<()> {
    Ok(())
}

async fn check_ignores_cancel(
    ws: &mut WsClient,
    next_id: &mut i64,
    session_id: &str,
    recorded_pids: &[u32],
) -> anyhow::Result<()> {
    let prompted = rpc(
        ws,
        next_id,
        METHOD_SESSION_PROMPT,
        json!({"session_id": session_id, "text": "first"}),
    )
    .await?;
    assert!(prompted["error"].is_null(), "{prompted}");
    let events = wait_event(ws, |seen| chunk_event(seen, "holding open")).await?;
    assert!(chunk_event(&events, "holding open"), "{events:?}");
    let cancel = rpc(
        ws,
        next_id,
        METHOD_SESSION_CANCEL,
        json!({"session_id": session_id}),
    )
    .await?;
    assert!(cancel["error"].is_null(), "{cancel}");
    advance_past_cancel_grace().await;
    let events = wait_event(ws, |seen| state_event(seen, "idle", "turn_cancelled")).await?;
    assert!(turn_completed(&events, "cancelled"), "{events:?}");
    assert!(
        !events.iter().any(|event| {
            event["event"]["kind"] == "state_changed" && event["event"]["state"] == "error"
        }),
        "{events:?}"
    );
    assert!(
        !process_alive(recorded_pids[0])?,
        "ignored-cancel process {} survived",
        recorded_pids[0]
    );
    Ok(())
}

async fn check_waits_for_permission_after_cancel(
    ws: &mut WsClient,
    next_id: &mut i64,
    session_id: &str,
) -> anyhow::Result<()> {
    let prompted = rpc(
        ws,
        next_id,
        METHOD_SESSION_PROMPT,
        json!({"session_id": session_id, "text": "run"}),
    )
    .await?;
    assert!(prompted["error"].is_null(), "{prompted}");
    let events = wait_event(ws, |seen| {
        seen.iter()
            .any(|event| event["event"]["kind"] == "permission_requested")
            && state_event(seen, "needs_you", "permission_requested")
    })
    .await?;
    assert!(
        events
            .iter()
            .any(|event| event["event"]["kind"] == "permission_requested"),
        "{events:?}"
    );
    let cancel = rpc(
        ws,
        next_id,
        METHOD_SESSION_CANCEL,
        json!({"session_id": session_id}),
    )
    .await?;
    assert!(cancel["error"].is_null(), "{cancel}");
    let events = wait_event(ws, |seen| {
        chunk_event(seen, "permission:cancelled") && state_event(seen, "idle", "turn_completed")
    })
    .await?;
    assert!(turn_completed(&events, "cancelled"), "{events:?}");
    let current = session_get(ws, next_id, session_id).await?;
    assert_eq!(session_state(&current)?, "idle", "{current}");
    Ok(())
}

async fn check_sends_unknown_request(
    ws: &mut WsClient,
    next_id: &mut i64,
    session_id: &str,
) -> anyhow::Result<()> {
    prompt_once(ws, next_id, session_id).await?;
    let events = wait_event(ws, |seen| {
        chunk_event(seen, "acp-check:ok") && state_event(seen, "idle", "turn_completed")
    })
    .await?;
    assert!(turn_completed(&events, "end_turn"), "{events:?}");
    Ok(())
}

async fn check_sends_invalid_utf8_line(
    ws: &mut WsClient,
    next_id: &mut i64,
    session_id: &str,
) -> anyhow::Result<()> {
    prompt_once(ws, next_id, session_id).await?;
    let events = wait_event(ws, |seen| {
        chunk_event(seen, "echo:check") && state_event(seen, "idle", "turn_completed")
    })
    .await?;
    assert!(turn_completed(&events, "end_turn"), "{events:?}");
    Ok(())
}

async fn check_sends_line_above_limit(
    ws: &mut WsClient,
    next_id: &mut i64,
    session_id: &str,
) -> anyhow::Result<()> {
    prompt_once(ws, next_id, session_id).await?;
    let events = wait_event(ws, |seen| {
        chunk_event(seen, "oversized-reply:-32600") && state_event(seen, "idle", "turn_completed")
    })
    .await?;
    assert!(turn_completed(&events, "end_turn"), "{events:?}");
    Ok(())
}

async fn check_closes_stdout_and_lives(
    ws: &mut WsClient,
    next_id: &mut i64,
    session_id: &str,
    recorded_pids: &[u32],
) -> anyhow::Result<()> {
    prompt_once(ws, next_id, session_id).await?;
    let events = wait_event(ws, |seen| state_event(seen, "error", "agent_exited")).await?;
    let message = error_message(&events, "agent_exited");
    assert!(message.contains("agent exited"), "{message}");
    assert!(
        !process_alive(recorded_pids[0])?,
        "closed-stdout process {} survived",
        recorded_pids[0]
    );
    Ok(())
}

async fn check_exits_during_turn(
    ws: &mut WsClient,
    next_id: &mut i64,
    session_id: &str,
    recorded_pids: &[u32],
) -> anyhow::Result<()> {
    prompt_once(ws, next_id, session_id).await?;
    let events = wait_event(ws, |seen| state_event(seen, "error", "agent_exited")).await?;
    let message = error_message(&events, "agent_exited");
    assert!(message.contains("agent exited"), "{message}");
    assert!(message.contains("17"), "{message}");
    assert!(
        !process_alive(recorded_pids[0])?,
        "exited-turn process {} survived",
        recorded_pids[0]
    );
    Ok(())
}

async fn check_sends_update_after_turn_end(
    ws: &mut WsClient,
    next_id: &mut i64,
    session_id: &str,
) -> anyhow::Result<()> {
    prompt_once(ws, next_id, session_id).await?;
    let events = wait_event(ws, |seen| {
        chunk_event(seen, "after end") && state_event(seen, "idle", "turn_completed")
    })
    .await?;
    assert!(turn_completed(&events, "end_turn"), "{events:?}");
    assert!(chunk_event(&events, "before end"), "{events:?}");
    Ok(())
}

async fn check_ignores_stdin_eof(
    ws: &mut WsClient,
    next_id: &mut i64,
    session_id: &str,
    recorded_pids: &[u32],
) -> anyhow::Result<()> {
    let old_pid = recorded_pids[0];
    prompt_once(ws, next_id, session_id).await?;
    let events = wait_event(ws, |seen| {
        chunk_event(seen, "echo:check") && state_event(seen, "idle", "turn_completed")
    })
    .await?;
    assert!(turn_completed(&events, "end_turn"), "{events:?}");
    assert!(process_alive(old_pid)?);
    let archived = rpc(
        ws,
        next_id,
        METHOD_SESSION_ARCHIVE,
        json!({"session_id": session_id}),
    )
    .await?;
    assert!(archived["error"].is_null(), "{archived}");
    assert_eq!(archived["result"]["session"]["archived"], true);
    assert!(
        !process_alive(old_pid)?,
        "stdin-eof-ignoring process {old_pid} survived archive"
    );
    Ok(())
}

async fn check_model_switch_invalidates_option(
    ws: &mut WsClient,
    next_id: &mut i64,
    session_id: &str,
) -> anyhow::Result<()> {
    let initial = session_get(ws, next_id, session_id).await?;
    assert_eq!(
        initial["result"]["session"]["model"]["current_id"], "fast",
        "{initial}"
    );
    let switched = rpc(
        ws,
        next_id,
        METHOD_SESSION_SET_MODEL,
        json!({"session_id": session_id, "model_id": "deep"}),
    )
    .await?;
    assert!(switched["error"].is_null(), "{switched}");
    let updated = &switched["result"]["session"];
    assert_eq!(updated["model"]["current_id"], "deep", "{switched}");
    assert_eq!(updated["mode"]["current_id"], "plan", "{switched}");
    let modes = available_ids(&updated["mode"])?;
    assert_eq!(modes, ["plan", "default"], "{switched}");
    let replay = rpc(
        ws,
        next_id,
        METHOD_SESSION_SUBSCRIBE,
        json!({"session_id": session_id, "after_seq": 0}),
    )
    .await?;
    let events = replay["result"]["events"].as_array().context("events")?;
    assert!(
        events.iter().any(|event| {
            event["event"]["kind"] == "model_mode_changed"
                && event["event"]["model"]["current_id"] == "deep"
                && event["event"]["mode"]["current_id"] == "plan"
                && event["event"]["mode"]["available"]
                    .as_array()
                    .is_some_and(|available| {
                        !available.iter().any(|option| option["id"] == "review")
                    })
        }),
        "missing full option state update: {replay}"
    );
    let mode = rpc(
        ws,
        next_id,
        METHOD_SESSION_SET_MODE,
        json!({"session_id": session_id, "mode_id": "default"}),
    )
    .await?;
    assert!(mode["error"].is_null(), "{mode}");
    assert_eq!(
        mode["result"]["session"]["mode"]["current_id"], "default",
        "{mode}"
    );
    Ok(())
}

async fn check_command_changes_mode(
    test: &SessionTestHarness,
    ws: &mut WsClient,
    next_id: &mut i64,
    session_id: &str,
) -> anyhow::Result<()> {
    let initial = session_get(ws, next_id, session_id).await?;
    let after_seq = initial["result"]["session"]["latest_seq"].clone();
    let mut listener = test.connect().await?;
    initialize_v3(&mut listener, 1).await?;
    let mut listener_id = 2_i64;
    let subscribed = rpc(
        &mut listener,
        &mut listener_id,
        METHOD_SESSION_SUBSCRIBE,
        json!({"session_id": session_id, "after_seq": after_seq}),
    )
    .await?;
    assert!(subscribed["error"].is_null(), "{subscribed}");
    let prompted = rpc(
        ws,
        next_id,
        METHOD_SESSION_PROMPT,
        json!({"session_id": session_id, "text": "command"}),
    )
    .await?;
    assert!(prompted["error"].is_null(), "{prompted}");
    let events = wait_event(&mut listener, |seen| {
        state_event(seen, "idle", "turn_completed")
    })
    .await?;
    assert!(
        events.iter().any(|event| {
            event["event"]["kind"] == "model_mode_changed"
                && event["event"]["mode"]["current_id"] == "plan"
        }),
        "mode change was not published: {events:?}"
    );
    let current = session_get(ws, next_id, session_id).await?;
    let session = &current["result"]["session"];
    assert_eq!(session["mode"]["current_id"], "plan", "{current}");
    assert_eq!(session["mode"]["current_name"], "Plan", "{current}");
    Ok(())
}

async fn check_reports_different_selection(
    ws: &mut WsClient,
    next_id: &mut i64,
    session_id: &str,
) -> anyhow::Result<()> {
    for (method, params, requested, reported) in [
        (
            METHOD_SESSION_SET_MODEL,
            json!({"session_id": session_id, "model_id": "deep"}),
            "deep",
            "fast",
        ),
        (
            METHOD_SESSION_SET_MODE,
            json!({"session_id": session_id, "mode_id": "plan"}),
            "plan",
            "default",
        ),
    ] {
        let reply = rpc(ws, next_id, method, params).await?;
        assert_eq!(reply["error"]["code"], DOMAIN_ERROR, "{reply}");
        let message = reply["error"]["message"].as_str().unwrap_or("");
        assert!(
            message.contains(requested) && message.contains(reported),
            "error must name requested `{requested}` and reported `{reported}`: {reply}"
        );
        let current = session_get(ws, next_id, session_id).await?;
        let field = if method == METHOD_SESSION_SET_MODEL {
            "model"
        } else {
            "mode"
        };
        assert_eq!(
            current["result"]["session"][field]["current_id"], reported,
            "{current}"
        );
    }
    Ok(())
}

async fn check_next_prompt(
    ws: &mut WsClient,
    next_id: &mut i64,
    session_id: &str,
) -> anyhow::Result<()> {
    let next = rpc(
        ws,
        next_id,
        METHOD_SESSION_PROMPT,
        json!({"session_id": session_id, "text": "next"}),
    )
    .await?;
    if next["error"].is_null() {
        let events = wait_event(ws, |seen| state_event(seen, "idle", "turn_completed")).await?;
        assert!(
            turn_completed(&events, "end_turn"),
            "next prompt did not end cleanly: {events:?}"
        );
        assert!(chunk_event(&events, "echo:next"), "{events:?}");
    } else {
        assert_eq!(
            next["error"]["code"], DOMAIN_ERROR,
            "next prompt failed unexpectedly: {next}"
        );
        let message = next["error"]["message"].as_str().unwrap_or("");
        assert!(!message.is_empty(), "{next}");
        assert!(
            !message.to_ascii_lowercase().contains("busy"),
            "next prompt refused as busy: {next}"
        );
    }

    let after_prompt = session_get(ws, next_id, session_id).await?;
    assert!(
        after_prompt["error"].is_null(),
        "session.get failed: {after_prompt}"
    );
    let state = session_state(&after_prompt)?;
    assert!(
        !matches!(state, "running" | "waiting_for_reply" | "needs_you"),
        "Session stayed busy after the next prompt: {after_prompt}"
    );
    Ok(())
}

async fn check_failed_load(
    mut test: SessionTestHarness,
    mut ws: WsClient,
    session_id: &str,
    pid_path: &Path,
    recorded_pids: &mut Vec<u32>,
) -> anyhow::Result<(SessionTestHarness, WsClient, i64)> {
    drop(ws);
    test = test.restart().await?;
    ws = test.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let mut next_id = 2;
    let failed = rpc(
        &mut ws,
        &mut next_id,
        METHOD_SESSION_PROMPT,
        json!({"session_id": session_id, "text": "first"}),
    )
    .await?;
    assert_eq!(failed["error"]["code"], DOMAIN_ERROR, "{failed}");
    let message = failed["error"]["message"].as_str().unwrap_or("");
    assert!(
        message.contains("session/load") || message.contains("closed"),
        "{failed}"
    );
    let load_pid = wait_agent_pid(pid_path).await?;
    recorded_pids.push(load_pid);
    assert!(
        !process_alive(load_pid)?,
        "failed-load process {load_pid} survived"
    );
    Ok((test, ws, next_id))
}

async fn check_restored_selections(
    mut test: SessionTestHarness,
    mut ws: WsClient,
    mut next_id: i64,
    session_id: &str,
) -> anyhow::Result<(SessionTestHarness, WsClient, i64)> {
    let model = rpc(
        &mut ws,
        &mut next_id,
        METHOD_SESSION_SET_MODEL,
        json!({"session_id": session_id, "model_id": "deep"}),
    )
    .await?;
    assert!(model["error"].is_null(), "{model}");
    let mode = rpc(
        &mut ws,
        &mut next_id,
        METHOD_SESSION_SET_MODE,
        json!({"session_id": session_id, "mode_id": "plan"}),
    )
    .await?;
    assert!(mode["error"].is_null(), "{mode}");
    drop(ws);
    test = test.restart().await?;
    ws = test.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    next_id = 2;
    let prompted = rpc(
        &mut ws,
        &mut next_id,
        METHOD_SESSION_PROMPT,
        json!({"session_id": session_id, "text": "resumed"}),
    )
    .await?;
    assert!(prompted["error"].is_null(), "{prompted}");
    let session = &prompted["result"]["session"];
    assert_eq!(session["model"]["current_id"], "deep", "{prompted}");
    assert_eq!(session["mode"]["current_id"], "plan", "{prompted}");
    assert!(!available_ids(&session["model"])?.is_empty(), "{prompted}");
    assert!(!available_ids(&session["mode"])?.is_empty(), "{prompted}");
    let events = wait_event(&mut ws, |seen| {
        chunk_event(seen, "echo:resumed") && chunk_event(seen, "state:model=deep mode=plan")
    })
    .await?;
    assert!(
        chunk_event(&events, "state:model=deep mode=plan"),
        "restored selections did not arrive before the prompt: {events:?}"
    );
    let replay = rpc(
        &mut ws,
        &mut next_id,
        METHOD_SESSION_SUBSCRIBE,
        json!({"session_id": session_id, "after_seq": 0}),
    )
    .await?;
    let replayed = replay["result"]["events"].as_array().context("events")?;
    assert!(
        replayed.iter().any(|event| {
            event["event"]["kind"] == "model_mode_changed"
                && event["event"]["model"]["current_id"] == "deep"
                && event["event"]["mode"]["current_id"] == "plan"
                && event["event"]["model"]["available"]
                    .as_array()
                    .is_some_and(|available| !available.is_empty())
                && event["event"]["mode"]["available"]
                    .as_array()
                    .is_some_and(|available| !available.is_empty())
        }),
        "missing restored options: {replay}"
    );
    Ok((test, ws, next_id))
}
