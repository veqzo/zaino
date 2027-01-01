use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::TcpListener;

use super::*;

const TOKEN: &str = "synthetic-usage-test-value";

fn usage_home(settings: &str) -> anyhow::Result<TempDir> {
    let tmp = TempDir::new()?;
    let config = tmp.path().join("config");
    std::fs::create_dir(&config)?;
    std::fs::write(config.join("daemon.toml"), settings)?;
    Ok(tmp)
}

async fn get_usage(ws: &mut WsClient, harness: &str) -> anyhow::Result<Value> {
    let reply = send_rpc(ws, 70, "usage.get", None).await?;
    let snapshot = &reply["result"]["harnesses"][harness];
    anyhow::ensure!(snapshot.is_object(), "usage.get did not return a snapshot");
    Ok(snapshot.clone())
}

async fn wait_for_usage(
    ws: &mut WsClient,
    harness: &str,
    mut matches: impl FnMut(&Value) -> bool,
) -> anyhow::Result<Value> {
    tokio::time::timeout(WATCHDOG, async {
        loop {
            let snapshot = get_usage(ws, harness).await?;
            if matches(&snapshot) {
                return Ok(snapshot);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await?
}

#[expect(
    clippy::disallowed_methods,
    reason = "Integration test HTTP fixture reads one raw request"
)]
async fn accept_usage_request(
    server: &TcpListener,
    status: &str,
    body: &str,
) -> anyhow::Result<()> {
    loop {
        let (stream, _) = tokio::time::timeout(WATCHDOG, server.accept()).await??;
        let mut stream = BufReader::new(stream);
        let mut request_line = String::new();
        stream.read_line(&mut request_line).await?;
        let mut authorized = false;
        let mut line = String::new();
        loop {
            line.clear();
            stream.read_line(&mut line).await?;
            if line.trim().is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("authorization")
                && value.trim().strip_prefix("Bearer ") == Some(TOKEN)
            {
                authorized = true;
            }
        }
        assert!(authorized, "expected the synthetic bearer credential");
        if request_line.starts_with("GET /api/oauth/profile HTTP/1.1") {
            let reply = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            stream.write_all(reply.as_bytes()).await?;
            continue;
        }
        assert!(
            request_line.starts_with("GET /api/oauth/usage HTTP/1.1"),
            "unexpected request: {request_line}"
        );
        let reply = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(reply.as_bytes()).await?;
        return Ok(());
    }
}

#[tokio::test]
#[expect(
    clippy::disallowed_methods,
    reason = "Integration test HTTP fixture accepts raw connections"
)]
async fn reads_only_while_a_client_is_connected() -> anyhow::Result<()> {
    if rerun_without_claude_login("sessions::usage::reads_only_while_a_client_is_connected")? {
        return Ok(());
    }
    let http = TcpListener::bind("127.0.0.1:0").await?;
    let tmp = usage_home(&format!(
        "[usage.claude]\nbase_url = \"http://{}\"\npoll_interval_seconds = 1\n",
        http.local_addr()?
    ))?;
    write_synthetic_token(tmp.path())?;
    let daemon = SessionTestHarness::start_in(tmp, true).await?;
    // Longer than the interval: an idle Daemon makes no request.
    let quiet = Duration::from_millis(1500);
    assert!(
        tokio::time::timeout(quiet, http.accept()).await.is_err(),
        "request without a Client"
    );

    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    accept_usage_request(&http, "200 OK", r#"{"five_hour":{"utilization":1}}"#).await?;
    wait_for_usage(&mut ws, "claude", |entry| entry["status"] == "available").await?;
    ws.close(None).await?;
    drop(ws);

    // Drain reads that started before the Daemon saw the disconnect.
    tokio::time::sleep(Duration::from_millis(200)).await;
    while tokio::time::timeout(Duration::from_millis(10), http.accept())
        .await
        .is_ok()
    {}
    assert!(
        tokio::time::timeout(quiet, http.accept()).await.is_err(),
        "request after the last Client left"
    );

    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    // The limits are older than the interval, so the read starts at once.
    tokio::time::timeout(Duration::from_millis(900), http.accept())
        .await
        .context("no read when a Client connected")??;
    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn timer_reads_both_windows_and_clears_failed_reads() -> anyhow::Result<()> {
    if rerun_without_claude_login(
        "sessions::usage::timer_reads_both_windows_and_clears_failed_reads",
    )? {
        return Ok(());
    }
    let http = TcpListener::bind("127.0.0.1:0").await?;
    let tmp = usage_home(&format!(
        "[usage.claude]\nbase_url = \"http://{}\"\npoll_interval_seconds = 1\n",
        http.local_addr()?
    ))?;
    write_synthetic_token(tmp.path())?;
    let daemon = SessionTestHarness::start_in(tmp, true).await?;
    let mut ws = daemon.connect().await?;
    let init = initialize_v3(&mut ws, 1).await?;
    assert_eq!(init["result"]["capabilities"]["usage"], true);
    assert_eq!(get_usage(&mut ws, "claude").await?["status"], "unknown");

    accept_usage_request(
        &http,
        "200 OK",
        r#"{"five_hour":{"utilization":83.5,"resets_at":"2030-01-02T03:04:05Z"},"seven_day":{"utilization":0}}"#,
    )
    .await?;
    let usage = wait_for_usage(&mut ws, "claude", |entry| entry["status"] == "available").await?;
    assert_eq!(usage["default_thresholds"]["five_hour"], 80);
    assert_eq!(usage["manual_refresh"], false);
    assert_eq!(usage["windows"][0]["id"], "five_hour");
    assert_eq!(usage["windows"][0]["used_percent"], 83.5);
    assert_eq!(
        usage["windows"][0]["resets_at_epoch_seconds"],
        1_893_553_445_u64
    );
    assert_eq!(usage["windows"][1]["id"], "seven_day");
    assert_eq!(usage["windows"][1]["used_percent"], 0.0);
    assert!(usage["observed_at_epoch_ms"].is_u64());

    accept_usage_request(&http, "503 Unavailable", TOKEN).await?;
    let usage = wait_for_usage(&mut ws, "claude", |entry| entry["stale"] == true).await?;
    assert_eq!(usage["status"], "available");
    assert_eq!(usage["windows"][0]["used_percent"], 83.5);
    assert!(usage["observed_at_epoch_ms"].is_u64());
    assert!(!usage.to_string().contains(TOKEN));
    let updated_settings = std::fs::read_to_string(daemon.tmp.path().join("config/daemon.toml"))?;
    assert!(
        updated_settings.contains("[usage.claude]"),
        "Machine setup discarded the Usage settings"
    );
    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
#[expect(
    clippy::disallowed_methods,
    reason = "Integration test HTTP fixture accepts raw connections"
)]
async fn rate_limited_read_clears_windows_and_pauses_both_endpoints() -> anyhow::Result<()> {
    if rerun_without_claude_login(
        "sessions::usage::rate_limited_read_clears_windows_and_pauses_both_endpoints",
    )? {
        return Ok(());
    }
    let http = TcpListener::bind("127.0.0.1:0").await?;
    let tmp = usage_home(&format!(
        "[usage.claude]\nbase_url = \"http://{}\"\npoll_interval_seconds = 1\n",
        http.local_addr()?
    ))?;
    write_synthetic_token(tmp.path())?;
    let daemon = SessionTestHarness::start_in(tmp, true).await?;
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;

    serve_usage_and_profile(
        &http,
        TOKEN,
        (
            "200 OK",
            r#"{"five_hour":{"utilization":83.5},"seven_day":{"utilization":0}}"#,
        ),
        Some(("200 OK", r#"{"account":{"email":"synthetic@example.com"}}"#)),
    )
    .await?;
    let usage = wait_for_usage(&mut ws, "claude", |entry| {
        entry["status"] == "available" && entry["account"] == "synthetic@example.com"
    })
    .await?;
    assert_eq!(usage["windows"][0]["used_percent"], 83.5);

    let private = format!("private reply body {TOKEN}");
    serve_usage_and_profile_with(
        &http,
        TOKEN,
        (
            "429 Too Many Requests",
            private.as_str(),
            &[("Retry-After", "2")],
        ),
        Some((
            "429 Too Many Requests",
            private.as_str(),
            &[("Retry-After", "2")],
        )),
    )
    .await?;
    let usage = wait_for_usage(&mut ws, "claude", |entry| entry["stale"] == true).await?;
    assert_eq!(usage["status"], "available");
    assert_eq!(usage["windows"][0]["used_percent"], 83.5);
    let text = usage.to_string();
    assert!(
        !text.contains(TOKEN),
        "usage snapshot contained the bearer token"
    );
    assert!(!text.contains("private reply body"));

    assert!(
        tokio::time::timeout(Duration::from_millis(1200), http.accept())
            .await
            .is_err(),
        "usage or account read before Retry-After ended"
    );

    serve_usage_and_profile(
        &http,
        TOKEN,
        ("200 OK", r#"{"five_hour":{"utilization":42.0}}"#),
        Some(("200 OK", r#"{"account":{"email":"synthetic@example.com"}}"#)),
    )
    .await
    .context("usage did not resume after Retry-After")?;
    let usage = wait_for_usage(&mut ws, "claude", |entry| {
        entry["status"] == "available" && entry["windows"][0]["used_percent"] == 42.0
    })
    .await?;
    assert_eq!(usage["account"], "synthetic@example.com");
    daemon.handle.shutdown().await;
    Ok(())
}

pub(super) fn write_synthetic_token(home: &Path) -> anyhow::Result<()> {
    let env = home.join("config/.env");
    std::fs::write(&env, format!("CLAUDE_CODE_OAUTH_TOKEN={TOKEN}\n"))?; // secret-scan:allow
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&env, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

#[tokio::test]
async fn agy_reads_only_on_request_and_converts_remaining_to_used() -> anyhow::Result<()> {
    let tmp = make_agy_usage_home()?;
    let daemon = SessionTestHarness::start_in(tmp, true).await?;
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;

    let record = daemon.tmp.path().join("launches.json");
    // Let the configured polling period elapse before checking for a CLI invocation.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert!(!record.exists(), "agy must not run on the timer");
    assert_eq!(get_usage(&mut ws, "agy").await?["status"], "unknown");

    let response_path = daemon.tmp.path().join("agy-usage.json");
    std::fs::write(
        &response_path,
        r#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"Gemini models","buckets":[{"id":"pro","name":"Pro","window":"5h","remaining_fraction":0.25,"reset_time":"2030-01-02T03:04:05Z"},{"id":"flash","name":"Flash","window":"weekly","disabled":true,"remaining_fraction":0}] }]}}}"#,
    )?;
    let reply = refresh_agy(&mut ws).await?;
    let usage = &reply["result"]["harnesses"]["agy"];
    assert_eq!(usage["status"], "available");
    assert_eq!(usage["manual_refresh"], true);
    assert_eq!(usage["windows"][0]["used_percent"], 75.0);
    assert_eq!(usage["windows"][0]["duration_seconds"], 18_000);
    assert_eq!(
        usage["windows"][0]["resets_at_epoch_seconds"],
        1_893_553_445_u64
    );
    assert_eq!(usage["windows"][1]["id"], "flash");
    assert!(usage["windows"][1]["used_percent"].is_null());
    assert_eq!(get_usage(&mut ws, "agy").await?, *usage);
    assert!(record.is_file());

    std::fs::write(
        &response_path,
        r#"{"status":"ERROR","error":"private test output"}"#,
    )?;
    let reply = refresh_agy(&mut ws).await?;
    assert_eq!(reply["result"]["harnesses"]["agy"]["status"], "unknown");
    assert_eq!(reply["result"]["harnesses"]["agy"]["windows"], json!([]));
    assert!(!reply.to_string().contains("private test output"));
    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn agy_enterprise_preserves_model_usage_without_a_window() -> anyhow::Result<()> {
    let daemon = SessionTestHarness::start_in(make_agy_usage_home()?, true).await?;
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let response = json!({
        "status": "SUCCESS",
        "command": {"name": "usage", "data": {"groups": [{
            "name": "All Models",
            "buckets": [
                {"id": "carbon", "name": "Carbon (High)", "remaining_fraction": 0.25,
                 "reset_time": "1970-01-01T00:00:00Z"},
                {"id": "invalid", "name": "Invalid", "remaining_fraction": 1.5},
                {"id": "neon", "name": "Neon (Low)", "remaining_fraction": 1}
            ]
        }]}}
    });
    std::fs::write(
        daemon.tmp.path().join("agy-usage.json"),
        response.to_string(),
    )?;
    let reply = refresh_agy(&mut ws).await?;
    let usage = &reply["result"]["harnesses"]["agy"];
    assert_eq!(usage["status"], "available");
    assert_eq!(
        usage["windows"],
        json!([
            {"id": "carbon", "label": "All Models · Carbon (High) used", "used_percent": 75.0,
             "duration_seconds": null, "resets_at_epoch_seconds": null},
            {"id": "neon", "label": "All Models · Neon (Low) used", "used_percent": 0.0,
             "duration_seconds": null, "resets_at_epoch_seconds": null}
        ])
    );
    assert_eq!(get_usage(&mut ws, "agy").await?, *usage);
    daemon.handle.shutdown().await;
    Ok(())
}

pub(super) fn make_agy_usage_home() -> anyhow::Result<TempDir> {
    let tmp = usage_home("")?;
    let program = toml::Value::String(env!("CARGO_BIN_EXE_fake-acp-agent").to_owned());
    let arg = |file| toml::Value::String(tmp.path().join(file).to_string_lossy().into());
    std::fs::write(
        tmp.path().join("config/daemon.toml"),
        format!(
            "[usage.agy]\npoll_interval_seconds = 1\n[programs.agy]\ncommand = {program}\nargs = [\"--usage-response\", {}, \"--record-launch\", {}]\n",
            arg("agy-usage.json"),
            arg("launches.json")
        ),
    )?;
    Ok(tmp)
}

async fn refresh_agy(ws: &mut WsClient) -> anyhow::Result<Value> {
    send_rpc(ws, 71, "usage.refresh", Some(json!({"harness":"agy"}))).await
}

async fn turn_with_error(harness: &str, program_key: &str, error: Value) -> anyhow::Result<Value> {
    run_turn(harness, program_key, "--turn-error", error, "error").await
}

async fn run_turn(
    harness: &str,
    program_key: &str,
    flag: &str,
    error: Value,
    expected: &str,
) -> anyhow::Result<Value> {
    let tmp = TempDir::new()?;
    let config = tmp.path().join("config");
    std::fs::create_dir(&config)?;
    let fake = toml::Value::String(env!("CARGO_BIN_EXE_fake-acp-agent").to_owned());
    let error_file = tmp.path().join("turn-error.json");
    std::fs::write(&error_file, error.to_string())?;
    let error_arg = toml::Value::String(error_file.to_string_lossy().into());
    // Keep every HTTP read inside the fixture. The poller waits for this unanswered response.
    let http = TcpListener::bind("127.0.0.1:0").await?;
    std::fs::write(
        config.join("daemon.toml"),
        format!(
            "[usage.claude]\nbase_url = \"http://{}\"\n[programs.{program_key}]\ncommand = {fake}\nargs = [\"{flag}\", {error_arg}]\n",
            http.local_addr()?
        ),
    )?;
    if harness == "claude" {
        write_synthetic_token(tmp.path())?;
    } else {
        agy_test_login(tmp.path())?;
    }

    let work = tmp.path().join("repo");
    init_git_repo(&work)?;
    let daemon = SessionTestHarness::start_in(tmp, true).await?;
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let added = send_rpc(&mut ws, 2, METHOD_WORKSPACE_ADD, Some(json!({"path":work}))).await?;
    let created = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_CREATE,
        Some(json!({"workspace_id": added["result"]["workspace"]["id"], "harness":harness})),
    )
    .await?;
    let id = created["result"]["session"]["id"]
        .as_str()
        .context("test Session was not created")?;
    send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id":id,"text":"fixture"})),
    )
    .await?;
    tokio::time::timeout(WATCHDOG, async {
        loop {
            let reply = send_rpc(
                &mut ws,
                5,
                METHOD_SESSION_GET,
                Some(json!({"session_id":id})),
            )
            .await?;
            let session = &reply["result"]["session"];
            if matches!(session["state"].as_str(), Some("error" | "idle")) {
                assert_eq!(session["state"], expected);
                assert_eq!(session["error"].is_string(), expected == "error");
                return Ok::<(), anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await??;
    let usage = get_usage(&mut ws, harness).await?;
    daemon.handle.shutdown().await;
    Ok(usage)
}

async fn agy_chunks(chunks: &[&str], expected: &str) -> anyhow::Result<Value> {
    let updates: Vec<_> = chunks
        .iter()
        .map(|text| {
            json!({
                "sessionUpdate":"agent_message_chunk", "content":{"type":"text","text":text}
            })
        })
        .collect();
    run_turn(
        "agy",
        "agy",
        "--turn-updates",
        Value::Array(updates),
        expected,
    )
    .await
}

#[tokio::test]
async fn agy_executor_error_overrides_end_turn_but_quoted_text_is_chat() -> anyhow::Result<()> {
    let failure = "\n⚠ agent executor error: expected pending tool step at index 67, got status CORTEX_STEP_STATUS_DONE\n";
    let usage = agy_chunks(&["Checking files.", failure], "error").await?;
    assert_eq!(usage["status"], "unknown");
    let quote = format!("I investigated:{failure}Root cause is fixed.");
    let usage = agy_chunks(&[&quote, "> ⚠ agent executor error: quoted"], "idle").await?;
    assert_eq!(usage["status"], "unknown");
    Ok(())
}

#[tokio::test]
async fn agy_quota_notices_and_nested_errors_report_the_observed_reset() -> anyhow::Result<()> {
    let nested = json!({
        "code":-32603, "message":"Internal error",
        "data":{"details":r#"Cloud Code Assist API error (429): {"error":{"code":429,"message":"Individual quota reached. Resets in 1h.","status":"RESOURCE_EXHAUSTED"}}"#}
    });
    let warning = "\n⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 2h30m0s.\n";
    for (usage, seconds) in [
        (turn_with_error("agy", "agy", nested).await?, 3600),
        (agy_chunks(&[warning], "error").await?, 9000),
    ] {
        assert_eq!(usage["status"], "limited");
        assert_eq!(usage["windows"], json!([]));
        // The snapshot records the limit event time, not when the test read it.
        let event = usage["observed_at_epoch_ms"]
            .as_u64()
            .context("missing observation")?
            / 1000;
        let reset = usage["resets_at_epoch_seconds"]
            .as_u64()
            .context("missing reset")?;
        assert!(reset.abs_diff(event + seconds) <= 1);
    }
    let unrelated = json!({
        "code":-32603,"message":"Internal error",
        "data":{"details":"Error 429 in quoted text, disc quota exceeded"}
    });
    assert_eq!(
        turn_with_error("agy", "agy", unrelated).await?["status"],
        "unknown"
    );
    Ok(())
}

#[tokio::test]
async fn claude_turn_rate_limit_updates_window_and_reset() -> anyhow::Result<()> {
    let usage = turn_with_error("claude", "claude-agent-acp", json!({
        "code": -32603, "message": "turn refused",
        "data": {"errorKind":"rate_limit","rateLimit":{"rateLimitType":"five_hour","resetsAt":1_893_553_445}}
    })).await?;
    assert_eq!(usage["status"], "limited");
    assert_eq!(usage["resets_at_epoch_seconds"], 1_893_553_445_u64);
    assert_eq!(usage["windows"][0]["id"], "five_hour");
    assert_eq!(usage["windows"][0]["used_percent"], 100.0);
    Ok(())
}

#[tokio::test]
async fn agy_turn_429_updates_limit_without_guessing_a_window() -> anyhow::Result<()> {
    let usage = turn_with_error(
        "agy",
        "agy",
        json!({"code":429,"message":"Rate limit exceeded"}),
    )
    .await?;
    assert_eq!(usage["status"], "limited");
    assert!(usage["resets_at_epoch_seconds"].is_null());
    assert_eq!(usage["windows"], json!([]));
    Ok(())
}

#[tokio::test]
async fn claude_rate_limit_without_a_window_still_reports_reset() -> anyhow::Result<()> {
    let usage = turn_with_error(
        "claude",
        "claude-agent-acp",
        json!({
            "code": -32603, "message": "turn refused",
            "data": {"errorKind":"rate_limit","rateLimit":{"resetsAt":1_893_553_445}}
        }),
    )
    .await?;
    assert_eq!(usage["status"], "limited");
    assert_eq!(usage["resets_at_epoch_seconds"], 1_893_553_445_u64);
    assert_eq!(usage["windows"], json!([]));
    Ok(())
}

#[tokio::test]
async fn unrelated_turn_failure_leaves_usage_unknown() -> anyhow::Result<()> {
    let usage = turn_with_error(
        "claude",
        "claude-agent-acp",
        json!({
            "code": -32603, "message": "rate_limit appears in the text",
            "data": {"errorKind":"unrelated"}
        }),
    )
    .await?;
    assert_eq!(usage["status"], "unknown");
    assert!(usage["observed_at_epoch_ms"].is_null());
    Ok(())
}

#[tokio::test]
async fn manual_usage_refresh_notifies_other_clients() -> anyhow::Result<()> {
    let daemon = SessionTestHarness::start_in(make_agy_usage_home()?, true).await?;
    let mut observer = daemon.connect().await?;
    initialize_v3(&mut observer, 1).await?;
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;

    refresh_agy(&mut ws).await?;
    let notification = tokio::time::timeout(WATCHDOG, async {
        while let Some(frame) = observer.next().await {
            let Message::Text(payload) = frame? else {
                continue;
            };
            let message: Value = serde_json::from_str(&payload)?;
            if message["method"] == "usage.changed" && message["params"]["harness"] == "agy" {
                return Ok::<(), anyhow::Error>(());
            }
        }
        anyhow::bail!("observer disconnected");
    })
    .await;
    notification.context("missing agy Usage change notification")??;
    assert!(get_usage(&mut observer, "agy").await?["observed_at_epoch_ms"].is_u64());
    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn lineup_list_exposes_usage_threshold_and_fallback() -> anyhow::Result<()> {
    let daemon = SessionTestHarness::start().await?;
    let definition = daemon.tmp.path().join(".zaino/lineups/day-to-day.toml");
    std::fs::write(
        definition.with_file_name("agy-only.toml"),
        "[roles.Default]\nharness = 'agy'\n",
    )?;
    std::fs::write(
        &definition,
        "fallback = 'agy-only'\n[thresholds.claude]\nfive_hour = 70\n",
    )?;
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let reply = send_rpc(&mut ws, 2, "lineup.list", None).await?;
    assert_eq!(reply["result"]["lineups"][1]["fallback"], "agy-only");
    assert_eq!(
        reply["result"]["lineups"][1]["thresholds"]["claude"]["five_hour"],
        70
    );
    std::fs::write(&definition, "[thresholds.claude]\nfive_hour = 101\n")?;
    let invalid = send_rpc(&mut ws, 3, "lineup.list", None).await?;
    assert!(
        invalid["error"]["message"]
            .as_str()
            .is_some_and(|msg| msg.contains("0 through 100"))
    );
    daemon.handle.shutdown().await;
    Ok(())
}

fn http_reply(status: &str, headers: &[(&str, &str)], body: &str) -> String {
    let mut reply = String::from("HTTP/1.1 ");
    reply.push_str(status);
    reply.push_str("\r\n");
    for (name, value) in headers {
        reply.push_str(name);
        reply.push_str(": ");
        reply.push_str(value);
        reply.push_str("\r\n");
    }
    reply.push_str("Content-Length: ");
    reply.push_str(&body.len().to_string());
    reply.push_str("\r\nConnection: close\r\n\r\n");
    reply.push_str(body);
    reply
}

type ReplySpec<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)]);

async fn serve_usage_and_profile(
    server: &TcpListener,
    expected_token: &str,
    usage_reply: (&str, &str),
    profile_reply: Option<(&str, &str)>,
) -> anyhow::Result<Option<tokio::net::TcpStream>> {
    serve_usage_and_profile_with(
        server,
        expected_token,
        (usage_reply.0, usage_reply.1, &[]),
        profile_reply.map(|(status, body)| (status, body, &[][..])),
    )
    .await
}

#[expect(
    clippy::disallowed_methods,
    reason = "Integration test HTTP fixture reads raw requests"
)]
async fn serve_usage_and_profile_with(
    server: &TcpListener,
    expected_token: &str,
    usage_reply: ReplySpec<'_>,
    profile_reply: Option<ReplySpec<'_>>,
) -> anyhow::Result<Option<tokio::net::TcpStream>> {
    let mut saw_usage = false;
    let mut saw_profile = false;
    let mut held_profile = None;
    while !(saw_usage && saw_profile) {
        let (stream, _) = tokio::time::timeout(WATCHDOG, server.accept()).await??;
        let mut stream = BufReader::new(stream);
        let mut request_line = String::new();
        stream.read_line(&mut request_line).await?;
        let mut authorized = false;
        let mut beta_ok = false;
        let mut line = String::new();
        loop {
            line.clear();
            stream.read_line(&mut line).await?;
            if line.trim().is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("authorization")
                    && value.trim().strip_prefix("Bearer ") == Some(expected_token)
                {
                    authorized = true;
                }
                if name.eq_ignore_ascii_case("anthropic-beta") && value.trim() == "oauth-2025-04-20"
                {
                    beta_ok = true;
                }
            }
        }
        assert!(authorized, "expected the synthetic bearer credential");
        assert!(beta_ok, "expected anthropic-beta: oauth-2025-04-20");

        if request_line.starts_with("GET /api/oauth/usage HTTP/1.1") {
            let (status, body, headers) = usage_reply;
            stream
                .write_all(http_reply(status, headers, body).as_bytes())
                .await?;
            saw_usage = true;
        } else if request_line.starts_with("GET /api/oauth/profile HTTP/1.1") {
            if let Some((status, body, headers)) = profile_reply {
                stream
                    .write_all(http_reply(status, headers, body).as_bytes())
                    .await?;
            } else {
                held_profile = Some(stream.into_inner());
            }
            saw_profile = true;
        } else {
            anyhow::bail!("unexpected request: {request_line}");
        }
    }
    Ok(held_profile)
}

#[tokio::test]
async fn claude_reads_account_with_oauth_token_and_clears_when_token_missing() -> anyhow::Result<()>
{
    if rerun_without_claude_login(
        "sessions::usage::claude_reads_account_with_oauth_token_and_clears_when_token_missing",
    )? {
        return Ok(());
    }
    let http = TcpListener::bind("127.0.0.1:0").await?;
    let tmp = usage_home(&format!(
        "[usage.claude]\nbase_url = \"http://{}\"\npoll_interval_seconds = 1\n",
        http.local_addr()?,
    ))?;
    write_synthetic_token(tmp.path())?;
    let daemon = SessionTestHarness::start_in(tmp, true).await?;
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;

    serve_usage_and_profile(
        &http,
        TOKEN,
        (
            "200 OK",
            r#"{"five_hour":{"utilization":12.0},"seven_day":{"utilization":5.0}}"#,
        ),
        ("200 OK", r#"{"account":{"email":"synthetic@example.com"}}"#).into(),
    )
    .await?;
    let usage = wait_for_usage(&mut ws, "claude", |entry| {
        entry["status"] == "available" && entry["account"] == "synthetic@example.com"
    })
    .await?;
    assert_eq!(usage["account"], "synthetic@example.com");
    assert!(get_usage(&mut ws, "agy").await?["account"].is_null());

    // Remove token: usage windows are unavailable and account must be cleared.
    std::fs::write(daemon.tmp.path().join("config/.env"), "")?;
    let usage = wait_for_usage(&mut ws, "claude", |entry| {
        entry["status"] == "unknown" && entry["account"].is_null()
    })
    .await?;
    assert_eq!(usage["windows"], json!([]));
    assert!(usage["account"].is_null());

    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn hanging_account_read_does_not_delay_usage_windows() -> anyhow::Result<()> {
    if rerun_without_claude_login(
        "sessions::usage::hanging_account_read_does_not_delay_usage_windows",
    )? {
        return Ok(());
    }
    let http = TcpListener::bind("127.0.0.1:0").await?;
    let tmp = usage_home(&format!(
        "[usage.claude]\nbase_url = \"http://{}\"\npoll_interval_seconds = 1\n",
        http.local_addr()?,
    ))?;
    write_synthetic_token(tmp.path())?;
    let daemon = SessionTestHarness::start_in(tmp, true).await?;
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;

    let _held = serve_usage_and_profile(
        &http,
        TOKEN,
        (
            "200 OK",
            r#"{"five_hour":{"utilization":22.0},"seven_day":{"utilization":8.0}}"#,
        ),
        None,
    )
    .await?;
    let usage = tokio::time::timeout(
        WATCHDOG,
        wait_for_usage(&mut ws, "claude", |entry| {
            entry["status"] == "available" && entry["windows"][0]["used_percent"] == 22.0
        }),
    )
    .await
    .context("hanging account read delayed publishing usage windows")??;
    assert_eq!(usage["windows"][0]["used_percent"], 22.0);
    assert!(usage["account"].is_null());

    daemon.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn failed_account_read_keeps_previous_account_for_same_token() -> anyhow::Result<()> {
    if rerun_without_claude_login(
        "sessions::usage::failed_account_read_keeps_previous_account_for_same_token",
    )? {
        return Ok(());
    }
    let http = TcpListener::bind("127.0.0.1:0").await?;
    let tmp = usage_home(&format!(
        "[usage.claude]\nbase_url = \"http://{}\"\npoll_interval_seconds = 1\n",
        http.local_addr()?,
    ))?;
    write_synthetic_token(tmp.path())?;
    let daemon = SessionTestHarness::start_in(tmp, true).await?;
    let mut ws = daemon.connect().await?;
    initialize_v3(&mut ws, 1).await?;

    serve_usage_and_profile(
        &http,
        TOKEN,
        (
            "200 OK",
            r#"{"five_hour":{"utilization":12.0},"seven_day":{"utilization":5.0}}"#,
        ),
        Some(("200 OK", r#"{"account":{"email":"synthetic@example.com"}}"#)),
    )
    .await?;
    wait_for_usage(&mut ws, "claude", |entry| {
        entry["status"] == "available" && entry["account"] == "synthetic@example.com"
    })
    .await?;

    // Same token, failed account read: keep previously read account.
    serve_usage_and_profile(
        &http,
        TOKEN,
        (
            "200 OK",
            r#"{"five_hour":{"utilization":42.0},"seven_day":{"utilization":9.0}}"#,
        ),
        Some(("503 Unavailable", "")),
    )
    .await?;
    let usage = wait_for_usage(&mut ws, "claude", |entry| {
        entry["windows"][0]["used_percent"] == 42.0
    })
    .await?;
    assert_eq!(usage["account"], "synthetic@example.com");

    // Different token, failed account read: must not keep previous token's account.
    let token_2 = "synthetic-usage-test-value-2"; // secret-scan:allow
    std::fs::write(
        daemon.tmp.path().join("config/.env"),
        format!("CLAUDE_CODE_OAUTH_TOKEN={token_2}\n"), // secret-scan:allow
    )?;
    serve_usage_and_profile(
        &http,
        token_2,
        (
            "200 OK",
            r#"{"five_hour":{"utilization":55.0},"seven_day":{"utilization":11.0}}"#,
        ),
        Some(("503 Unavailable", "")),
    )
    .await?;
    let usage = wait_for_usage(&mut ws, "claude", |entry| {
        entry["windows"][0]["used_percent"] == 55.0
    })
    .await?;
    assert!(usage["account"].is_null());

    daemon.handle.shutdown().await;
    Ok(())
}
