use super::*;

async fn cli(h: &SessionTestHarness, args: &[&str]) -> anyhow::Result<std::process::Output> {
    let root = h.tmp.path();
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_zaino-daemon"));
    command
        .kill_on_drop(true)
        .env("ZAINO_HOME", root)
        .env("ZAINO_STORE_DIR", root.join(".zaino"))
        .env("ZAINO_CONFIG_DIR", root.join("config"))
        .env("ZAINO_DATA_DIR", root.join("data"))
        .env("ZAINO_BIND", h.handle.local_addr.to_string())
        .env("TZ", "Asia/Tokyo")
        .args(args);
    let output = tokio::time::timeout(WATCHDOG, command.output()).await??;
    for bytes in [&output.stdout, &output.stderr] {
        anyhow::ensure!(
            !String::from_utf8_lossy(bytes).contains(&h.token),
            "token disclosed"
        );
    }
    Ok(output)
}

async fn success(h: &SessionTestHarness, args: &[&str]) -> anyhow::Result<Value> {
    let output = cli(h, args).await?;
    anyhow::ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[tokio::test]
async fn heartbeat_cli_replaces_config() -> anyhow::Result<()> {
    let (_clock, h, _ws, session) = heartbeats::fixture("echo").await?;
    let session = session.as_str().context("session")?;
    let item = success(
        &h,
        &[
            "heartbeat",
            "create",
            session,
            "--cron",
            "* * * * *",
            "--prompt",
            "old",
        ],
    )
    .await?;
    let id = item["id"].as_str().context("id")?;
    let updated = success(
        &h,
        &[
            "heartbeat",
            "update",
            id,
            session,
            "--cron",
            "0 9 * * *",
            "--prompt",
            "new",
        ],
    )
    .await?;
    assert_eq!(updated["id"], id);
    assert_eq!(updated["config"]["prompt"], "new");
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn schedule_cli_replaces_config() -> anyhow::Result<()> {
    let (_clock, h, _ws, params) = heartbeats::schedules::setup("model_mode").await?;
    let workspace = params["workspace_id"].as_str().context("workspace_id")?;
    let item = success(
        &h,
        &[
            "schedule",
            "create",
            workspace,
            "Default",
            "--cron",
            "* * * * *",
            "--prompt",
            "old audit",
        ],
    )
    .await?;
    let id = item["id"].as_str().context("id")?;
    let updated = success(
        &h,
        &[
            "schedule",
            "update",
            id,
            workspace,
            "Default",
            "--cron",
            "0 9 * * *",
            "--prompt",
            "new audit",
            "--keep-workspace",
            "--max-runs",
            "3",
        ],
    )
    .await?;
    assert_eq!(updated["id"], id);
    assert_eq!(updated["config"]["prompt"], "new audit");
    assert_eq!(updated["config"]["auto_archive"], false);
    assert_eq!(updated["config"]["max_runs"], 3);
    h.handle.shutdown().await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn pr_watch_cli_replaces_config() -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    const KEY: &str = "ZAINO_TEST_TRIGGER_CLI_GH";
    if std::env::var_os(KEY).is_none() {
        let bin = TempDir::new()?;
        let gh = bin.path().join("gh");
        std::fs::write(
            &gh,
            "#!/bin/sh\nprintf '%s' '{\"state\":\"OPEN\",\"title\":\"CLI PR\",\"reviews\":[],\"statusCheckRollup\":[]}'\n",
        )?;
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700))?;
        let path = std::env::var_os("PATH").context("PATH")?;
        let paths = std::iter::once(bin.path().to_owned()).chain(std::env::split_paths(&path));
        let mut cmd = tokio::process::Command::new(std::env::current_exe()?);
        cmd.args([
            "--exact",
            "sessions::trigger_cli::pr_watch_cli_replaces_config",
        ])
        .env(KEY, bin.path())
        .env("PATH", std::env::join_paths(paths)?)
        .kill_on_drop(true);
        let status = tokio::time::timeout(WATCHDOG * 3, cmd.status()).await??;
        anyhow::ensure!(status.success(), "child test failed");
        return Ok(());
    }
    let (_clock, h, _ws, session) = heartbeats::fixture("echo").await?;
    let session = session.as_str().context("session")?;
    let item = success(
        &h,
        &[
            "pr-watch",
            "create",
            session,
            "owner/repo",
            "12",
            "--max-runs",
            "5",
        ],
    )
    .await?;
    let id = item["id"].as_str().context("id")?;
    let updated = success(
        &h,
        &[
            "pr-watch",
            "update",
            id,
            session,
            "owner/other",
            "34",
            "--max-runs",
            "8",
        ],
    )
    .await?;
    assert_eq!(updated["id"], id);
    assert_eq!(updated["config"]["repo"], "owner/other");
    assert_eq!(updated["config"]["number"], 34);
    assert_eq!(updated["config"]["max_runs"], 8);
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn cli_uses_local_timezone_by_default_and_accepts_override() -> anyhow::Result<()> {
    let (_clock, h, _ws, session) = heartbeats::fixture("echo").await?;
    let session = session.as_str().context("session")?;
    let created = success(
        &h,
        &[
            "heartbeat",
            "create",
            session,
            "--cron",
            "0 9 * * *",
            "--prompt",
            "tz default",
        ],
    )
    .await?;
    assert_eq!(created["config"]["timezone"], "Asia/Tokyo");
    let id = created["id"].as_str().context("id")?;
    let overridden = success(
        &h,
        &[
            "heartbeat",
            "update",
            id,
            session,
            "--cron",
            "0 9 * * *",
            "--timezone",
            "Europe/Berlin",
            "--prompt",
            "tz override",
        ],
    )
    .await?;
    assert_eq!(overridden["config"]["timezone"], "Europe/Berlin");
    let bad = cli(
        &h,
        &[
            "heartbeat",
            "create",
            session,
            "--cron",
            "0 9 * * *",
            "--timezone",
            "Mars/Olympus",
            "--prompt",
            "bad tz",
        ],
    )
    .await?;
    assert!(!bad.status.success());
    h.handle.shutdown().await;
    Ok(())
}

fn build_schedule_request(
    id: &str,
    workspace_id: &str,
    prompt: &str,
    repo: &str,
) -> anyhow::Result<Value> {
    let config = json!({
        "timezone": "Asia/Tokyo",
        "workspace_id": workspace_id,
        "role": "Default",
        "prompt": prompt,
        "trigger": { "cron": "0 9 * * *" },
        "auto_archive": true,
    });
    let hash = zaino_config::canonical_json_hash(&json!({ "config": config, "repo": repo }))?;
    Ok(json!({
        "id": id,
        "config": config,
        "repo": repo,
        "requested_by": "session-1",
        "requested_at": 1_800_000_000,
        "content_hash": hash,
        "state": zaino_protocol::SCHEDULE_REQUEST_WAITING,
    }))
}

#[tokio::test]
async fn cli_manages_schedule_requests_and_requires_yes_without_tty() -> anyhow::Result<()> {
    let (clock, h, _ws, params) = heartbeats::schedules::setup("model_mode").await?;
    let workspace_id = params["workspace_id"]
        .as_str()
        .context("workspace_id")?
        .to_owned();
    let repo = h.tmp.path().join("source").to_string_lossy().into_owned();
    let tmp = h.tmp;
    h.handle.shutdown().await;

    let registry = json!({
        "last_id": 2,
        "entries": [],
        "schedule_requests": [
            build_schedule_request("1", &workspace_id, "nightly audit", &repo)?,
            build_schedule_request("2", &workspace_id, "weekly cleanup", &repo)?,
        ],
    });
    let file = tmp.path().join("data/heartbeats.json");
    std::fs::write(&file, serde_json::to_string_pretty(&registry)?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))?;
    }

    let h = SessionTestHarness::start_with_options(
        tmp,
        true,
        None,
        None,
        None,
        None,
        Some(clock.subscribe()),
    )
    .await?;
    register_fake_harness(
        &h.handle,
        "model_mode",
        None,
        vec!["--advertise-modes".into()],
    );

    let listed = success(&h, &["schedule", "request", "list"]).await?;
    assert_eq!(listed.as_array().context("requests")?.len(), 2);

    let shown = success(&h, &["schedule", "request", "show", "1"]).await?;
    assert_eq!(shown["id"], "1");
    assert_eq!(shown["config"]["prompt"], "nightly audit");
    assert_eq!(shown["repo"], repo);

    let refused = cli(&h, &["schedule", "request", "approve", "1"]).await?;
    assert!(!refused.status.success());
    let refused_err = String::from_utf8_lossy(&refused.stderr);
    assert!(refused_err.contains("--yes"), "{refused_err}");
    assert_eq!(
        success(&h, &["schedule", "request", "list"])
            .await?
            .as_array()
            .context("requests")?
            .len(),
        2
    );

    let approved_out = cli(&h, &["schedule", "request", "approve", "1", "--yes"]).await?;
    anyhow::ensure!(
        approved_out.status.success(),
        "{}",
        String::from_utf8_lossy(&approved_out.stderr)
    );
    let preview = String::from_utf8_lossy(&approved_out.stderr);
    assert!(preview.contains("nightly audit"), "{preview}");
    assert!(preview.contains(&repo), "{preview}");
    assert!(preview.contains("Asia/Tokyo"), "{preview}");
    let approved: Value = serde_json::from_slice(&approved_out.stdout)?;
    assert_eq!(approved["config"]["prompt"], "nightly audit");
    assert_eq!(
        success(&h, &["schedule", "list"])
            .await?
            .as_array()
            .context("schedules")?
            .len(),
        1
    );

    let denied = success(&h, &["schedule", "request", "deny", "2"]).await?;
    assert_eq!(denied["id"], "2");
    assert_eq!(
        success(&h, &["schedule", "request", "list"]).await?,
        json!([])
    );

    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn cli_reports_no_running_daemon() -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    drop(listener);
    let tmp = TempDir::new()?;
    let root = tmp.path();
    std::fs::create_dir_all(root.join("data"))?;
    let token_path = root.join("data/auth-token");
    std::fs::write(&token_path, "dummy-token-no-daemon")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&token_path, std::fs::Permissions::from_mode(0o600))?;
    }
    let output = tokio::time::timeout(
        WATCHDOG,
        tokio::process::Command::new(env!("CARGO_BIN_EXE_zaino-daemon"))
            .kill_on_drop(true)
            .env("ZAINO_HOME", root)
            .env("ZAINO_STORE_DIR", root.join(".zaino"))
            .env("ZAINO_CONFIG_DIR", root.join("config"))
            .env("ZAINO_DATA_DIR", root.join("data"))
            .env("ZAINO_BIND", addr.to_string())
            .args(["heartbeat", "list"])
            .output(),
    )
    .await??;
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("no running Daemon"), "{stderr}");
    assert!(!stderr.contains("dummy-token-no-daemon"), "{stderr}");
    Ok(())
}

#[tokio::test]
async fn cli_reports_refused_token_without_disclosing_token() -> anyhow::Result<()> {
    let (_clock, h, _ws, _session) = heartbeats::fixture("echo").await?;
    let wrong_token = "wrong-fixture-token-527"; // secret-scan:allow
    let token_path = h.tmp.path().join("data/auth-token");
    std::fs::write(&token_path, wrong_token)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&token_path, std::fs::Permissions::from_mode(0o600))?;
    }
    let output = cli(&h, &["heartbeat", "list"]).await?;
    assert!(!output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("refused") && stderr.contains("token"),
        "{stderr}"
    );
    assert!(!stdout.contains(wrong_token) && !stderr.contains(wrong_token));
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn cli_reports_protocol_version_mismatch() -> anyhow::Result<()> {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let tmp = TempDir::new()?;
    let root = tmp.path();
    std::fs::create_dir_all(root.join("data"))?;
    let token = "proto-mismatch-fixture-527"; // secret-scan:allow
    let token_path = root.join("data/auth-token");
    std::fs::write(&token_path, token)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&token_path, std::fs::Permissions::from_mode(0o600))?;
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(async move {
        #[expect(
            clippy::disallowed_methods,
            reason = "single-shot test server accepts once, never loops"
        )]
        let (stream, _) = listener.accept().await?;
        let mut ws = tokio_tungstenite::accept_async(stream).await?;
        if let Some(Ok(Message::Text(text))) = ws.next().await {
            let req: Value = serde_json::from_str(&text)?;
            let err = zaino_protocol::JsonRpcError::incompatible_version(
                zaino_protocol::PROTOCOL_VERSION,
                zaino_protocol::PROTOCOL_VERSION + 1,
            );
            let reply = json!({
                "jsonrpc": "2.0",
                "id": req["id"],
                "error": err,
            });
            ws.send(Message::Text(reply.to_string().into())).await?;
        }
        Ok::<_, anyhow::Error>(())
    });

    let output = tokio::time::timeout(
        WATCHDOG,
        tokio::process::Command::new(env!("CARGO_BIN_EXE_zaino-daemon"))
            .kill_on_drop(true)
            .env("ZAINO_HOME", root)
            .env("ZAINO_STORE_DIR", root.join(".zaino"))
            .env("ZAINO_CONFIG_DIR", root.join("config"))
            .env("ZAINO_DATA_DIR", root.join("data"))
            .env("ZAINO_BIND", addr.to_string())
            .args(["heartbeat", "list"])
            .output(),
    )
    .await??;
    server.await??;
    assert!(!output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("protocol version mismatch"), "{stderr}");
    assert!(!stdout.contains(token) && !stderr.contains(token));
    Ok(())
}

#[tokio::test]
async fn list_output_escapes_bidi_and_c1_text() -> anyhow::Result<()> {
    let (_clock, h, _ws, session) = heartbeats::fixture("echo").await?;
    let session = session.as_str().context("session")?;
    let prompt = "a\u{202e}b\u{9b}c\u{7f}😀";
    let create = [
        "heartbeat",
        "create",
        session,
        "--cron",
        "* * * * *",
        "--prompt",
        prompt,
    ];
    success(&h, &create).await?;
    let output = cli(&h, &["heartbeat", "list"]).await?;
    let text = String::from_utf8(output.stdout)?;
    assert!(
        text.trim_end().bytes().all(|b| (b' '..0x7f).contains(&b)),
        "{text:?}"
    );
    let list: Value = serde_json::from_str(&text)?;
    assert_eq!(list[0]["config"]["prompt"], prompt);
    h.handle.shutdown().await;
    Ok(())
}
