use super::*;

fn commit(path: &Path) -> anyhow::Result<()> {
    let output = Command::new("git")
        .arg("-C")
        .arg(path)
        .args([
            "-c",
            "user.name=Schedule",
            "-c",
            "user.email=schedule@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "fixture",
        ])
        .output()?;
    anyhow::ensure!(output.status.success(), "{output:?}");
    Ok(())
}

pub(in crate::sessions) async fn setup(
    scenario: &str,
) -> anyhow::Result<(watch::Sender<i64>, SessionTestHarness, WsClient, Value)> {
    let (clock, _) = watch::channel(START);
    let h = server(TempDir::new()?, true, &clock).await?;
    register_fake_harness(&h.handle, scenario, None, vec!["--advertise-modes".into()]);
    let home = h.tmp.path();
    std::fs::write(
        home.join(".zaino/lineups/team.toml"),
        "[roles.Default]\nharness='fake'\n",
    )?;
    std::fs::write(home.join("config/active-lineup.toml"), "id='team'\n")?;
    let repo = home.join("source");
    init_git_repo(&repo)?;
    commit(&repo)?;
    let mut ws = h.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let source = rpc(&mut ws, METHOD_WORKSPACE_ADD, json!({"path":repo})).await?;
    let params = json!({"workspace_id":source["workspace"]["id"],"role":"Default","trigger":{"cron":"* * * * *"},"prompt":"audit"});
    Ok((clock, h, ws, params))
}

async fn history(ws: &mut WsClient, id: &Value, count: usize) -> anyhow::Result<Value> {
    tokio::time::timeout(WATCHDOG, async {
        loop {
            let runs = rpc(ws, METHOD_SCHEDULE_HISTORY, json!({"id":id})).await?;
            if runs
                .as_array()
                .is_some_and(|r| r.len() >= count && r.iter().all(|v| v["outcome"] != "pending"))
            {
                return Ok(runs);
            }
        }
    })
    .await?
}

#[tokio::test]
async fn schedule_cap_resume_restart_and_clean_archive() -> anyhow::Result<()> {
    let (clock, h, mut ws, params) = setup("model_mode").await?;
    let mut schedules = Vec::new();
    for _ in 0..10 {
        let item = rpc(&mut ws, METHOD_SCHEDULE_CREATE, params.clone()).await?;
        schedules.push(json!({"id":item["id"]}));
    }
    let full = send_rpc(&mut ws, 81, METHOD_SCHEDULE_CREATE, Some(params.clone())).await?;
    assert!(full["error"].is_object());
    let id = schedules.pop().context("Schedule")?;
    rpc(&mut ws, METHOD_SCHEDULE_PAUSE, id.clone()).await?;
    let extra = rpc(&mut ws, METHOD_SCHEDULE_CREATE, params).await?;
    let blocked = send_rpc(&mut ws, 82, METHOD_SCHEDULE_RESUME, Some(id.clone())).await?;
    assert!(blocked["error"].is_object());
    schedules.push(json!({"id":extra["id"]}));
    for other in schedules {
        rpc(&mut ws, METHOD_SCHEDULE_DELETE, other).await?;
    }
    rpc(&mut ws, METHOD_SCHEDULE_RESUME, id.clone()).await?;
    assert_eq!(
        rpc(&mut ws, METHOD_HEARTBEAT_LIST, json!({})).await?,
        json!([])
    );
    drop(ws);
    h.handle.shutdown().await;
    clock.send_replace(START + 130);
    let h = server(h.tmp, false, &clock).await?;
    register_fake_harness(&h.handle, "model_mode", None, Vec::new());
    let mut ws = h.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let listed = rpc(&mut ws, METHOD_SCHEDULE_LIST, json!({})).await?;
    assert_eq!(listed[0]["next_run"], START + 180);
    clock.send(START + 180)?;
    let runs = history(&mut ws, &id["id"], 1).await?;
    assert_eq!(runs[0]["scheduled_at"], START + 180);
    assert_eq!(runs[0]["schedule"]["archive"], "archived", "{runs}");
    let session = rpc(
        &mut ws,
        METHOD_SESSION_GET,
        json!({"session_id":runs[0]["schedule"]["session_id"]}),
    )
    .await?;
    assert_eq!(session["session"]["archived"], true);
    assert_eq!(session["session"]["lineup_id"], "team");
    assert_eq!(
        rpc(&mut ws, METHOD_WORKSPACE_LIST, json!({})).await?["workspaces"]
            .as_array()
            .context("list")?
            .len(),
        1
    );
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn schedule_overlap_and_preserve_work() -> anyhow::Result<()> {
    for reason in ["uncommitted changes", "unmerged commits", "disabled"] {
        preserve_checkout(reason).await?;
    }
    Ok(())
}

async fn preserve_checkout(reason: &str) -> anyhow::Result<()> {
    let (clock, h, mut ws, mut params) = setup("hold_open").await?;
    if reason == "disabled" {
        params["auto_archive"] = json!(false);
    }
    let item = rpc(&mut ws, METHOD_SCHEDULE_CREATE, params).await?;
    clock.send(START + 60)?;
    let (event, _) = wait_for_event(&mut ws, |e| e["event"]["text"] == "holding open").await?;
    let listed = rpc(&mut ws, METHOD_WORKSPACE_LIST, json!({})).await?;
    let checkout = listed["workspaces"]
        .as_array()
        .context("list")?
        .iter()
        .find(|w| w["managed_worktree"] == true)
        .context("worktree")?;
    let path = Path::new(checkout["path"].as_str().context("path")?);
    match reason {
        "uncommitted changes" => std::fs::write(path.join("draft"), "preserve")?,
        "unmerged commits" => commit(path)?,
        _ => {}
    }
    clock.send(START + 120)?;
    tokio::time::timeout(WATCHDOG, async {
        loop {
            let runs = rpc(&mut ws, METHOD_SCHEDULE_HISTORY, json!({"id":item["id"]})).await?;
            if !runs[1].is_null() {
                assert_eq!(runs[1]["outcome"], "skipped_busy");
                return Ok::<_, anyhow::Error>(());
            }
        }
    })
    .await??;
    rpc(
        &mut ws,
        METHOD_SESSION_CANCEL,
        json!({"session_id":event["session_id"]}),
    )
    .await?;
    let runs = history(&mut ws, &item["id"], 2).await?;
    assert_eq!(runs[0]["schedule"]["archive"], reason, "{runs}");
    let stopped = send_rpc(
        &mut ws,
        43,
        METHOD_SESSION_SET_MODE,
        Some(json!({"session_id":event["session_id"],"mode_id":"default"})),
    )
    .await?;
    assert!(
        stopped["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("no running Harness")),
        "{stopped}"
    );
    assert!(path.join(".git").is_file());
    if reason == "uncommitted changes" {
        assert_eq!(std::fs::read(path.join("draft"))?, b"preserve");
    }
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn schedule_checks_current_lineup_before_creating_worktree() -> anyhow::Result<()> {
    let (clock, h, mut ws, params) = setup("model_mode").await?;
    let item = rpc(&mut ws, METHOD_SCHEDULE_CREATE, params).await?;
    std::fs::write(
        h.tmp.path().join(".zaino/lineups/team.toml"),
        "[roles.Other]\nharness='fake'\n",
    )?;
    clock.send(START + 60)?;
    let runs = history(&mut ws, &item["id"], 1).await?;
    assert_eq!(runs[0]["outcome"], "failed", "{runs}");
    assert_eq!(
        runs[0]["failure_reason"], "Role not in the active Lineup",
        "{runs}"
    );
    assert!(runs[0]["schedule"].is_null(), "{runs}");
    assert_eq!(
        rpc(&mut ws, METHOD_WORKSPACE_LIST, json!({})).await?["workspaces"]
            .as_array()
            .context("list")?
            .len(),
        1
    );
    // Restore the Role; the next tick must still run.
    std::fs::write(
        h.tmp.path().join(".zaino/lineups/team.toml"),
        "[roles.Default]\nharness='fake'\n",
    )?;
    clock.send(START + 120)?;
    let runs = history(&mut ws, &item["id"], 2).await?;
    assert_eq!(runs[1]["outcome"], "submitted", "{runs}");
    assert_eq!(runs[1]["schedule"]["archive"], "archived", "{runs}");
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn schedule_records_workspace_creation_failure_reason() -> anyhow::Result<()> {
    let (clock, h, mut ws, params) = setup("model_mode").await?;
    let item = rpc(&mut ws, METHOD_SCHEDULE_CREATE, params).await?;
    // Remove the source repository so git worktree creation fails.
    std::fs::remove_dir_all(h.tmp.path().join("source"))?;
    clock.send(START + 60)?;
    let runs = history(&mut ws, &item["id"], 1).await?;
    assert_eq!(runs[0]["outcome"], "failed", "{runs}");
    assert_eq!(
        runs[0]["failure_reason"], "Workspace creation failed",
        "{runs}"
    );
    assert!(runs[0]["schedule"].is_null(), "{runs}");
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn schedule_records_session_start_failure_and_disk_state() -> anyhow::Result<()> {
    let (clock, h, mut ws, params) = setup("exit_on_initialize").await?;
    let item = rpc(&mut ws, METHOD_SCHEDULE_CREATE, params).await?;
    clock.send(START + 60)?;
    let runs = history(&mut ws, &item["id"], 1).await?;
    assert_eq!(runs[0]["outcome"], "failed", "{runs}");
    assert_eq!(runs[0]["failure_reason"], "Session start failed", "{runs}");
    assert!(runs[0]["schedule"]["workspace_id"].is_string(), "{runs}");
    assert!(runs[0]["schedule"]["session_id"].is_null(), "{runs}");
    assert_eq!(runs[0]["schedule"]["archive"], "archived", "{runs}");
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn schedule_records_setup_approval_missing_reason() -> anyhow::Result<()> {
    let (clock, h, mut ws, session) = usage_fixture(false).await?;
    let root = h.tmp.path();
    commit(&root.join("repo"))?;
    std::fs::write(
        root.join(".zaino/lineups/team.toml"),
        "[roles.Default]\nharness='agy'\n",
    )?;
    rpc(&mut ws, "lineup.activate", json!({"id":"team"})).await?;
    let source = rpc(&mut ws, METHOD_SESSION_GET, json!({"session_id":session})).await?;
    let item = rpc(
        &mut ws,
        METHOD_SCHEDULE_CREATE,
        json!({
            "workspace_id": source["session"]["workspace_id"],
            "role": "Default",
            "trigger": {"cron": "* * * * *"},
            "prompt": "audit"
        }),
    )
    .await?;
    // Add an unapproved stdio MCP server so Session setup refuses with Unapproved.
    std::fs::create_dir_all(root.join(".zaino/mcp"))?;
    std::fs::write(
        root.join(".zaino/mcp/unapproved.toml"),
        "command = \"echo\"\nargs = [\"hi\"]\n",
    )?;
    clock.send(START + 60)?;
    let runs = history(&mut ws, &item["id"], 1).await?;
    assert_eq!(runs[0]["outcome"], "failed", "{runs}");
    assert_eq!(
        runs[0]["failure_reason"], "setup approval missing",
        "{runs}"
    );
    assert!(runs[0]["schedule"]["workspace_id"].is_string(), "{runs}");
    assert!(runs[0]["schedule"]["session_id"].is_null(), "{runs}");
    assert_eq!(runs[0]["schedule"]["archive"], "archived", "{runs}");
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn schedule_cli_waits_for_usage_reset() -> anyhow::Result<()> {
    let (clock, h, mut ws, session) = usage_fixture(false).await?;
    let root = h.tmp.path();
    commit(&root.join("repo"))?;
    std::fs::write(
        root.join(".zaino/lineups/team.toml"),
        "[roles.Default]\nharness='agy'\n",
    )?;
    rpc(&mut ws, "lineup.activate", json!({"id":"team"})).await?;
    let source = rpc(&mut ws, METHOD_SESSION_GET, json!({"session_id":session})).await?;
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_zaino-daemon"));
    command
        .kill_on_drop(true)
        .env("ZAINO_HOME", root)
        .env("ZAINO_STORE_DIR", root.join(".zaino"))
        .env("ZAINO_CONFIG_DIR", root.join("config"))
        .env("ZAINO_DATA_DIR", root.join("data"))
        .env("ZAINO_BIND", h.handle.local_addr.to_string())
        .args([
            "schedule",
            "create",
            source["session"]["workspace_id"]
                .as_str()
                .context("Workspace")?,
            "Default",
            "--on-usage-limit-reset",
            "--prompt",
            "audit",
            "--mode",
            "default",
            "--keep-workspace",
        ]);
    let result = tokio::time::timeout(WATCHDOG, command.output()).await??;
    anyhow::ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let created: Value = serde_json::from_slice(&result.stdout)?;
    assert_eq!(created["config"]["mode"], "default");
    reading(&h, &mut ws, Some(0.0), START + 60).await?;
    assert_eq!(
        rpc(
            &mut ws,
            METHOD_SCHEDULE_HISTORY,
            json!({"id":created["id"]})
        )
        .await?,
        json!([])
    );
    clock.send(START + 61)?;
    reading(&h, &mut ws, Some(1.0), START + 120).await?;
    let runs = history(&mut ws, &created["id"], 1).await?;
    assert_eq!(runs[0]["outcome"], "submitted", "{runs}");
    assert_eq!(runs[0]["schedule"]["archive"], "disabled");
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn schedule_refuses_unavailable_mode() -> anyhow::Result<()> {
    let (clock, h, mut ws, mut params) = setup("model_mode").await?;
    params["mode"] = json!("missing");
    let item = rpc(&mut ws, METHOD_SCHEDULE_CREATE, params).await?;
    clock.send(START + 60)?;
    let runs = history(&mut ws, &item["id"], 1).await?;
    assert_eq!(runs[0]["outcome"], "refused", "{runs}");
    assert_eq!(runs[0]["reason"], "mode_unavailable", "{runs}");
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn schedule_denies_interactive_permission_and_cleans_up() -> anyhow::Result<()> {
    let (clock, h, mut ws, mut params) = setup("permission_allow_deny").await?;
    params["mode"] = json!("plan");
    params["auto_archive"] = json!(false);
    params["trigger"] = json!({"at":START+1});
    let item = rpc(&mut ws, METHOD_SCHEDULE_CREATE, params).await?;
    clock.send(START + 1)?;
    let runs = history(&mut ws, &item["id"], 1).await?;
    assert_eq!(
        runs[0]["reason"], "interactive_permission_required",
        "{runs}"
    );
    assert_eq!(runs[0]["schedule"]["archive"], "archived", "{runs}");
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn five_retained_checkouts_pause_schedule() -> anyhow::Result<()> {
    let (clock, h, mut ws, mut params) = setup("echo").await?;
    params["auto_archive"] = json!(false);
    let item = rpc(&mut ws, METHOD_SCHEDULE_CREATE, params).await?;
    for tick in 1..=5 {
        clock.send(START + 60 * tick)?;
        history(&mut ws, &item["id"], usize::try_from(tick)?).await?;
    }
    let list = rpc(&mut ws, METHOD_SCHEDULE_LIST, json!({})).await?;
    assert!(
        list[0]["pause_reason"]
            .as_str()
            .is_some_and(|s| s.contains("5 retained worktrees"))
    );
    let resume = send_rpc(
        &mut ws,
        43,
        METHOD_SCHEDULE_RESUME,
        Some(json!({"id":item["id"]})),
    )
    .await?;
    assert_eq!(resume["error"]["code"], INVALID_PARAMS);
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn schedule_records_creator_and_emits_notification() -> anyhow::Result<()> {
    let (_clock, h, mut ws, params) = setup("model_mode").await?;
    let mut observer = h.connect().await?;
    initialize_v3(&mut observer, 2).await?;
    let item = rpc(&mut ws, METHOD_SCHEDULE_CREATE, params).await?;
    assert_eq!(item["created_by"], "zaino-sessions-test", "{item}");
    let listed = rpc(&mut ws, METHOD_SCHEDULE_LIST, json!({})).await?;
    assert_eq!(listed[0]["created_by"], "zaino-sessions-test");
    let notice = tokio::time::timeout(WATCHDOG, async {
        loop {
            let msg = observer.next().await.context("observer disconnected")??;
            if let Ok(text) = msg.to_text()
                && let Ok(val) = serde_json::from_str::<Value>(text)
                && val["method"] == zaino_protocol::NOTIFY_TRIGGER_CREATED
            {
                return Ok::<_, anyhow::Error>(val);
            }
        }
    })
    .await??;
    assert_eq!(notice["params"]["kind"], "schedule");
    assert_eq!(notice["params"]["id"], item["id"]);
    assert_eq!(notice["params"]["created_by"], "zaino-sessions-test");
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn schedule_delete_cancels_active_run_and_preserves_uncommitted_work() -> anyhow::Result<()> {
    let (clock, h, mut ws, params) = setup("hold_open").await?;
    let item = rpc(&mut ws, METHOD_SCHEDULE_CREATE, params).await?;
    clock.send(START + 60)?;
    let (event, _) = wait_for_event(&mut ws, |e| e["event"]["text"] == "holding open").await?;
    let listed = rpc(&mut ws, METHOD_WORKSPACE_LIST, json!({})).await?;
    let checkout = listed["workspaces"]
        .as_array()
        .context("list")?
        .iter()
        .find(|w| w["managed_worktree"] == true)
        .context("worktree")?;
    let path = Path::new(checkout["path"].as_str().context("path")?);
    std::fs::write(path.join("draft"), "preserve")?;
    rpc(&mut ws, METHOD_SCHEDULE_DELETE, json!({"id":item["id"]})).await?;
    tokio::time::timeout(WATCHDOG, async {
        loop {
            let stopped = send_rpc(
                &mut ws,
                44,
                METHOD_SESSION_SET_MODE,
                Some(json!({"session_id":event["session_id"],"mode_id":"default"})),
            )
            .await?;
            if stopped["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("no running Harness"))
            {
                return Ok::<_, anyhow::Error>(());
            }
        }
    })
    .await??;
    assert!(path.join(".git").is_file());
    assert_eq!(std::fs::read(path.join("draft"))?, b"preserve");
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn schedule_timeout_cancels_active_run_and_records_it() -> anyhow::Result<()> {
    let (clock, h, mut ws, mut params) = setup("hold_open").await?;
    params["auto_archive"] = json!(false);
    let item = rpc(&mut ws, METHOD_SCHEDULE_CREATE, params).await?;
    clock.send(START + 60)?;
    let (event, _) = wait_for_event(&mut ws, |e| e["event"]["text"] == "holding open").await?;
    clock.send(START + 60 + 2 * 60 * 60)?;
    let runs = history(&mut ws, &item["id"], 1).await?;
    assert_eq!(runs[0]["outcome"], "failed", "{runs}");
    assert_eq!(runs[0]["cancelled_reason"], "timeout", "{runs}");
    assert_eq!(runs[0]["schedule"]["archive"], "cancelled", "{runs}");
    let stopped = send_rpc(
        &mut ws,
        45,
        METHOD_SESSION_SET_MODE,
        Some(json!({"session_id":event["session_id"],"mode_id":"default"})),
    )
    .await?;
    assert!(
        stopped["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("no running Harness")),
        "{stopped}"
    );
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn schedule_restart_during_run_recovers_pending_and_runs_archive_step() -> anyhow::Result<()>
{
    for dirty in [false, true] {
        restart_during_schedule_run(dirty).await?;
    }
    Ok(())
}

fn write_pending_schedule_history(root: &Path, scheduled_at: i64) -> anyhow::Result<()> {
    let hb_path = root.join("data/heartbeats.json");
    let mut stored: Value = serde_json::from_slice(&std::fs::read(&hb_path)?)?;
    stored["entries"][0]["history"][0] = json!({
        "scheduled_at": scheduled_at,
        "outcome": "pending"
    });
    stored["entries"][0]["item"]["runs"] = json!(1);
    std::fs::write(&hb_path, serde_json::to_vec(&stored)?)?;
    Ok(())
}

async fn assert_recovered_schedule_run(
    ws: &mut WsClient,
    schedule_id: &Value,
    checkout_id: &str,
    session_id: &Value,
    checkout_path: &Path,
    dirty: bool,
) -> anyhow::Result<()> {
    let runs = history(ws, schedule_id, 1).await?;
    assert_eq!(runs.as_array().context("runs")?.len(), 1, "{runs}");
    assert_eq!(runs[0]["scheduled_at"], START + 60, "{runs}");
    assert_eq!(runs[0]["outcome"], "failed", "{runs}");
    assert_eq!(
        runs[0]["failure_reason"], "Daemon restarted during run",
        "{runs}"
    );
    assert_eq!(runs[0]["schedule"]["workspace_id"], checkout_id, "{runs}");
    assert_eq!(runs[0]["schedule"]["session_id"], *session_id, "{runs}");
    let expected_archive = if dirty {
        "uncommitted changes"
    } else {
        "archived"
    };
    assert_eq!(runs[0]["schedule"]["archive"], expected_archive, "{runs}");
    if dirty {
        assert_eq!(
            std::fs::read(checkout_path.join("draft"))?,
            b"preserve across restart"
        );
    } else {
        assert!(!checkout_path.exists());
    }
    Ok(())
}

async fn restart_during_schedule_run(dirty: bool) -> anyhow::Result<()> {
    let (clock, h, mut ws, params) = setup("hold_open").await?;
    let item = rpc(&mut ws, METHOD_SCHEDULE_CREATE, params).await?;
    clock.send(START + 60)?;
    let (event, _) = wait_for_event(&mut ws, |e| e["event"]["text"] == "holding open").await?;
    let listed = rpc(&mut ws, METHOD_WORKSPACE_LIST, json!({})).await?;
    let checkout = listed["workspaces"]
        .as_array()
        .context("list")?
        .iter()
        .find(|w| w["managed_worktree"] == true)
        .context("worktree")?;
    let checkout_id = checkout["id"].as_str().context("checkout id")?.to_owned();
    let checkout_path = std::path::PathBuf::from(checkout["path"].as_str().context("path")?);
    if dirty {
        std::fs::write(checkout_path.join("draft"), "preserve across restart")?;
    }
    let before = rpc(&mut ws, METHOD_SCHEDULE_HISTORY, json!({"id":item["id"]})).await?;
    assert_eq!(before[0]["outcome"], "pending", "{before}");

    // Simulate a hard crash by persisting the mid-run pending state across shutdown.
    drop(ws);
    h.handle.shutdown().await;
    write_pending_schedule_history(h.tmp.path(), START + 60)?;

    // Restart at the same timestamp; the tick must not run twice.
    let h = server(h.tmp, false, &clock).await?;
    register_fake_harness(&h.handle, "model_mode", None, Vec::new());
    let mut ws = h.connect().await?;
    initialize_v3(&mut ws, 1).await?;

    assert_recovered_schedule_run(
        &mut ws,
        &item["id"],
        &checkout_id,
        &event["session_id"],
        &checkout_path,
        dirty,
    )
    .await?;
    let listed = rpc(&mut ws, METHOD_SCHEDULE_LIST, json!({})).await?;
    assert_eq!(listed[0]["runs"], 1, "{listed}");
    assert_eq!(listed[0]["next_run"], START + 120, "{listed}");
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn schedule_optional_run_cap_completes_at_cap() -> anyhow::Result<()> {
    let (clock, h, mut ws, mut params) = setup("echo").await?;
    for bad in [0, 1001] {
        let mut invalid = params.clone();
        invalid["max_runs"] = json!(bad);
        let err = send_rpc(
            &mut ws,
            90 + i64::from(bad),
            METHOD_SCHEDULE_CREATE,
            Some(invalid),
        )
        .await?;
        assert_eq!(err["error"]["code"], INVALID_PARAMS, "{err}");
    }
    params["max_runs"] = json!(2);
    let item = rpc(&mut ws, METHOD_SCHEDULE_CREATE, params).await?;
    assert_eq!(item["config"]["max_runs"], 2, "{item}");

    clock.send(START + 60)?;
    let runs = history(&mut ws, &item["id"], 1).await?;
    assert_eq!(runs[0]["outcome"], "submitted", "{runs}");
    let listed = rpc(&mut ws, METHOD_SCHEDULE_LIST, json!({})).await?;
    assert_eq!(listed[0]["runs"], 1, "{listed}");
    assert!(listed[0]["pause_reason"].is_null(), "{listed}");

    clock.send(START + 120)?;
    let runs = history(&mut ws, &item["id"], 2).await?;
    assert_eq!(runs[1]["outcome"], "submitted", "{runs}");
    let listed = rpc(&mut ws, METHOD_SCHEDULE_LIST, json!({})).await?;
    assert_eq!(listed[0]["runs"], 2, "{listed}");
    assert_eq!(listed[0]["pause_reason"], "run cap reached", "{listed}");

    clock.send(START + 180)?;
    let resume = send_rpc(
        &mut ws,
        93,
        METHOD_SCHEDULE_RESUME,
        Some(json!({"id": item["id"]})),
    )
    .await?;
    assert_eq!(resume["error"]["code"], INVALID_PARAMS, "{resume}");
    // Updating max_runs below the run count is rejected by #520's update validation.
    let mut lowered = item["config"].clone();
    lowered["max_runs"] = json!(1);
    let err = send_rpc(
        &mut ws,
        94,
        METHOD_SCHEDULE_UPDATE,
        Some(json!({"id": item["id"], "config": lowered})),
    )
    .await?;
    assert_eq!(err["error"]["code"], INVALID_PARAMS, "{err}");
    // Raising max_runs lets the Schedule be updated and resumed.
    let mut raised = item["config"].clone();
    raised["max_runs"] = json!(3);
    let updated = rpc(
        &mut ws,
        METHOD_SCHEDULE_UPDATE,
        json!({"id": item["id"], "config": raised}),
    )
    .await?;
    assert_eq!(updated["config"]["max_runs"], 3, "{updated}");
    let runs = rpc(&mut ws, METHOD_SCHEDULE_HISTORY, json!({"id": item["id"]})).await?;
    assert_eq!(runs.as_array().context("runs")?.len(), 2, "{runs}");
    h.handle.shutdown().await;
    Ok(())
}
