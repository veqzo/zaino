use super::process::reap_on_sigchld;
use super::*;
use anyhow::Context as _;
use std::io::{BufRead as _, BufReader};
use std::os::unix::process::CommandExt as _;
use std::time::Duration;

#[test]
fn error_text_data_follows_the_general_message() {
    let launch = zaino_config::SecretMap::new();
    assert_eq!(
        public_error_message(
            "Internal error",
            &json!("Mode plan is not allowed"),
            None,
            &launch,
        ),
        "Internal error: Mode plan is not allowed"
    );
}

#[test]
fn error_detail_with_secret_pattern_is_dropped() {
    let launch = zaino_config::SecretMap::new();
    let bearer = "Authorization: Bearer synthetic-bearer-value-1234567890";
    let long = format!("{} {bearer}", "a".repeat(MAX_ERROR_DETAIL_CHARS));
    for detail in [bearer.to_owned(), long] {
        for data in [json!(detail), json!({"details": detail})] {
            assert_eq!(
                public_error_message("Internal error", &data, None, &launch),
                "Internal error",
                "{data}"
            );
        }
    }
}

#[test]
fn error_details_text_follows_the_general_message() {
    let launch = zaino_config::SecretMap::new();
    assert_eq!(
        public_error_message(
            "Internal error",
            &json!({"details": "Mode plan is not allowed", "hidden": "not shown"}),
            None,
            &launch,
        ),
        "Internal error: Mode plan is not allowed"
    );
}

#[test]
fn error_data_without_text_is_not_shown() {
    let launch = zaino_config::SecretMap::new();
    for data in [
        json!({"details": {"text": "nested"}}),
        json!({"details": 42}),
        json!({"message": "wrong field"}),
        json!({"details": "   "}),
        json!("\u{1b}"),
        json!(["details"]),
        Value::Null,
    ] {
        assert_eq!(
            public_error_message("Internal error", &data, None, &launch),
            "Internal error",
            "{data}"
        );
    }
}

#[test]
fn error_details_secret_replaces_the_full_message() {
    let mut secrets = zaino_config::SecretMap::new();
    secrets.insert_env(
        "SYNTHETIC_TOKEN".to_owned(),
        "synthetic-secret-value".to_owned(),
    );
    let launch = zaino_config::SecretMap::new();
    for (message, data) in [
        (
            "Internal error",
            json!({"details": "denied for synthetic-secret-value"}),
        ),
        ("failed with synthetic-secret-value", Value::Null),
    ] {
        assert_eq!(
            public_error_message(message, &data, Some(&secrets), &launch),
            "ACP error contained a local configuration value"
        );
    }
}

#[test]
fn error_detail_secret_near_the_limit_replaces_the_full_message() {
    let mut secrets = zaino_config::SecretMap::new();
    secrets.insert_env(
        "SYNTHETIC_TOKEN".to_owned(),
        "synthetic-secret-value".to_owned(),
    );
    let launch = zaino_config::SecretMap::new();
    let detail = format!("{}synthetic-secret-value", "a".repeat(190));
    let text = public_error_message(
        "Internal error",
        &json!({"details": detail}),
        Some(&secrets),
        &launch,
    );
    assert_eq!(text, "ACP error contained a local configuration value");
}

#[test]
fn error_details_are_bounded_and_remove_control_characters() {
    let launch = zaino_config::SecretMap::new();
    let long = format!("start\u{1b}[2J\n{}", "é".repeat(300));
    let expected_detail: String = format!("start[2J{}", "é".repeat(300))
        .chars()
        .take(MAX_ERROR_DETAIL_CHARS)
        .collect();
    let text = public_error_message("Internal error", &json!(long), None, &launch);
    assert_eq!(text, format!("Internal error: {expected_detail}"));
    assert!(!text.contains(char::is_control), "{text}");
    assert_eq!(
        text.strip_prefix("Internal error: ")
            .map(|detail| detail.chars().count()),
        Some(MAX_ERROR_DETAIL_CHARS)
    );
}

fn spawn_group_leader(script: &str) -> std::io::Result<Child> {
    std::process::Command::new("sh")
        .args(["-c", script])
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
}

fn alive(pid: i32) -> bool {
    !matches!(
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None),
        Err(nix::errno::Errno::ESRCH)
    )
}

fn kill_process(pid: i32) {
    let _kill_result = nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(pid),
        nix::sys::signal::Signal::SIGKILL,
    );
}

#[test]
fn oversized_response_unknown_rejects_pending_and_closes() {
    let (reply, mut response) = oneshot::channel();
    let pending: SharedPendingResponses =
        Arc::new(StdMutex::new(PendingResponses::Open(HashMap::from([(
            7,
            PendingResponse {
                method: "session/prompt",
                reply,
                selection: None,
            },
        )]))));
    let (outbound, _outbound_rx) = mpsc::unbounded_channel();
    let prefix =
        br#"{"jsonrpc":"2.0","id":"unknown-7","result":{"stopReason":"end_turn","padding":""#;
    assert!(settle_oversized_line(
        lines::classify_json_rpc_prefix(prefix),
        lines::MAX_LINE_BYTES + 1,
        &pending,
        &outbound,
    ));
    assert!(
        matches!(
            &*pending.lock().unwrap(),
            PendingResponses::Open(requests) if requests.is_empty()
        ),
        "pending request remained after an unknown oversized response"
    );
    assert!(
        matches!(
            response.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed)
        ),
        "waiting request was not rejected"
    );
}

#[tokio::test]
async fn checks_encoded_line_before_sending() -> anyhow::Result<()> {
    let spec = AcpLaunchSpec {
        program: "sh".into(),
        args: vec!["-c".into(), "cat >/dev/null".into()],
        env: std::collections::BTreeMap::new(),
        remove_env: Vec::new(),
    };
    let (client, _incoming) = AcpClient::spawn(
        &spec,
        Path::new("."),
        None,
        None,
        zaino_harness::Harness::ALL
            .into_iter()
            .find(|h| h.acp_input_limit().is_some()),
    )?;
    let err = client
        .request(
            "session/prompt",
            serde_json::json!({"text":"\n".repeat(16*1024*1024)}),
            Some(Duration::from_secs(2)),
        )
        .await
        .err()
        .context("expected refusal")?;
    assert!(err.to_string().contains("31 MiB"), "{err}");
    Ok(())
}

/// A request after the reader ends must return `Closed` without waiting for a reply.
#[tokio::test]
async fn request_after_reader_end_returns_closed() -> anyhow::Result<()> {
    let spec = AcpLaunchSpec {
        program: "sh".into(),
        args: vec!["-c".to_owned(), "exit 0".to_owned()],
        env: std::collections::BTreeMap::new(),
        remove_env: Vec::new(),
    };
    let (client, mut incoming) = AcpClient::spawn(&spec, Path::new("."), None, None, None)?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let msg = tokio::time::timeout_at(deadline, incoming.recv())
            .await
            .context("reader did not end")?
            .context("ACP incoming channel closed")?;
        if matches!(msg, AcpIncoming::Exited) {
            break;
        }
    }
    let result = tokio::time::timeout(
        Duration::from_millis(500),
        client.request("session/prompt", json!({}), None),
    )
    .await
    .context("request waited after the reader ended")?;
    assert!(matches!(
        result,
        Err(AcpError::Closed {
            method: "session/prompt"
        })
    ));
    Ok(())
}

/// A reaped leader's PID may already belong to another process group.
#[tokio::test]
async fn reaped_leader_is_not_signalled_with_its_process_group() -> anyhow::Result<()> {
    let mut leader = spawn_group_leader("trap '' HUP; sleep 60 >/dev/null 2>&1 & echo $!")?;
    let Some(stdout) = leader.stdout.take() else {
        anyhow::bail!("missing leader stdout");
    };
    let mut line = String::new();
    BufReader::new(stdout).read_line(&mut line)?;
    let background_pid: i32 = line.trim().parse()?;

    let process = AcpProcess::new(leader);
    assert!(process.wait_leader().await.is_some());
    process.kill_process_group();
    // Give a wrong killpg time to terminate the background sleep.
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        alive(background_pid),
        "signalled the process group of a reaped leader"
    );
    kill_process(background_pid);
    Ok(())
}

/// The wait must not keep the state lock, or the group could not be stopped.
#[tokio::test]
async fn waited_leader_group_is_signalled() -> anyhow::Result<()> {
    let process = Arc::new(AcpProcess::new(spawn_group_leader("sleep 60")?));
    let waiting = Arc::clone(&process);
    let waiter = tokio::spawn(async move { waiting.wait_leader().await });
    tokio::time::sleep(Duration::from_millis(100)).await;

    process.kill_process_group();
    let status = tokio::time::timeout(Duration::from_secs(5), waiter).await??;
    assert!(status.is_some_and(|status| !status.success()));
    assert!(
        process
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reaped
    );
    Ok(())
}

/// The path for macOS, which also runs here.
#[tokio::test]
async fn sigchld_wait_reaps_a_killed_leader() -> anyhow::Result<()> {
    let process = AcpProcess::new(spawn_group_leader("sleep 60")?);
    let child = process
        .take_child()
        .ok_or_else(|| anyhow::anyhow!("missing leader child"))?;
    let waiter = tokio::spawn(reap_on_sigchld(child, Arc::clone(&process.state)));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!waiter.is_finished());

    process.kill_process_group();
    let status = tokio::time::timeout(Duration::from_secs(5), waiter).await???;
    assert!(!status.success());
    assert!(
        process
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reaped
    );
    Ok(())
}

/// A taken child that is still being waited on keeps its group signallable.
#[tokio::test]
async fn taken_unreaped_leader_group_is_signalled() -> anyhow::Result<()> {
    let leader = spawn_group_leader("sleep 60")?;
    let process = AcpProcess::new(leader);
    let mut child = process
        .take_child()
        .ok_or_else(|| anyhow::anyhow!("missing leader child"))?;

    process.kill_process_group();
    let waiter = tokio::task::spawn_blocking(move || child.wait());
    let status = tokio::time::timeout(Duration::from_secs(5), waiter).await???;
    assert!(!status.success(), "leader survived its process-group kill");
    Ok(())
}

#[tokio::test]
async fn cancellation_joins_an_existing_exit_wait() -> anyhow::Result<()> {
    let spec = AcpLaunchSpec {
        program: "sh".into(),
        args: vec!["-c".to_owned(), "exec sleep 60".to_owned()],
        env: std::collections::BTreeMap::new(),
        remove_env: Vec::new(),
    };
    let (client, _incoming) = AcpClient::spawn(&spec, Path::new("."), None, None, None)?;
    let mut wait = Box::pin(client.wait_exit());
    assert!(futures_util::poll!(&mut wait).is_pending());
    drop(wait);
    let status = tokio::time::timeout(Duration::from_secs(5), client.kill_and_reap()).await?;
    assert!(status.is_some_and(|exit| !exit.success()));
    assert!(!alive(i32::try_from(client.process.pid)?));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn cancellation_leaves_a_stalled_reaper_for_a_later_join() -> anyhow::Result<()> {
    let spec = AcpLaunchSpec {
        program: "sh".into(),
        args: vec!["-c".to_owned(), "exec sleep 60".to_owned()],
        env: std::collections::BTreeMap::new(),
        remove_env: Vec::new(),
    };
    let (client, _incoming) = AcpClient::spawn(&spec, Path::new("."), None, None, None)?;
    let mut wait = Box::pin(client.process.wait_leader());
    assert!(futures_util::poll!(&mut wait).is_pending());
    drop(wait);
    let (release, stalled) = tokio::sync::oneshot::channel();
    {
        let mut slot = client.process.reaper.lock().await;
        let reaper = slot.take().context("missing exit watcher")?;
        *slot = Some(tokio::spawn(async move {
            drop(stalled.await);
            reaper.await?
        }));
    }
    let status = tokio::time::timeout(Duration::from_secs(5), client.kill_and_reap()).await?;
    assert!(status.is_none());
    release.send(()).expect("reaper still waiting");
    let exit = client.process.wait_leader().await.context("lost reaper")?;
    assert!(!exit.success());
    Ok(())
}

#[tokio::test]
async fn stdout_close_stops_live_process() -> anyhow::Result<()> {
    let spec = AcpLaunchSpec {
        program: std::path::PathBuf::from("sh"),
        args: vec!["-c".to_owned(), "exec 1>&-; exec sleep 60".to_owned()],
        env: std::collections::BTreeMap::new(),
        remove_env: Vec::new(),
    };
    let (client, mut incoming) = AcpClient::spawn(&spec, Path::new("."), None, None, None)?;
    let exited = tokio::time::timeout(Duration::from_secs(5), incoming.recv())
        .await?
        .ok_or_else(|| anyhow::anyhow!("missing incoming message"))?;
    assert!(matches!(exited, AcpIncoming::Exited));
    let pid = i32::try_from(client.process.pid)?;
    let (status, _) = tokio::time::timeout(Duration::from_secs(5), client.wait_exit()).await?;
    assert!(status.is_some_and(|status| !status.success()), "{status:?}");
    assert!(!alive(pid), "process survived stdout close");
    Ok(())
}

#[tokio::test]
async fn relay_token_absent_in_harness() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let spec = AcpLaunchSpec {
        program: "sh".into(),
        args: vec![
            "-c".into(),
            "if test -n \"$ZAINO_RELAY_TOKEN\"; then touch leaked; fi; touch ran".into(),
        ],
        env: [("ZAINO_RELAY_TOKEN".into(), "synthetic".into())].into(),
        remove_env: Vec::new(),
    };
    let (_client, mut incoming) = AcpClient::spawn(&spec, dir.path(), None, None, None)?;
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(msg) = incoming.recv().await {
            if matches!(msg, AcpIncoming::Exited) {
                break;
            }
        }
    })
    .await?;
    assert!(dir.path().join("ran").exists());
    assert!(!dir.path().join("leaked").exists());
    Ok(())
}

#[tokio::test]
async fn session_mcp_token_is_redacted_from_stderr() -> anyhow::Result<()> {
    let token = "syntheticvalue7f3a9c2e5b1d0a8f";
    let spec = AcpLaunchSpec {
        program: "sh".into(),
        args: vec!["-c".into(), format!("printf '%s\\n' '{token}' >&2; exit 1")],
        env: std::collections::BTreeMap::new(),
        remove_env: Vec::new(),
    };
    let authorization = format!("Bearer {token}");
    let (client, _incoming) =
        AcpClient::spawn(&spec, Path::new("."), None, Some(&authorization), None)?;
    let (status, tail) = client.wait_exit().await;
    assert!(status.is_some_and(|status| !status.success()));
    assert_eq!(tail, "\n[redacted]");
    Ok(())
}
