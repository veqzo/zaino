use super::*;
use tokio::sync::watch;
use zaino_protocol::heartbeat::*;

const START: i64 = 1_800_000_000;

async fn trigger_notice(observer: &mut WsClient) -> anyhow::Result<Value> {
    loop {
        let msg = observer.next().await.context("observer closed")??;
        if let Message::Text(text) = msg {
            let value: Value = serde_json::from_str(&text)?;
            if value["method"]
                .as_str()
                .is_some_and(|s| s.starts_with("trigger."))
            {
                return Ok(value);
            }
        }
    }
}

#[tokio::test]
async fn observer_receives_trigger_lifecycle_in_order() -> anyhow::Result<()> {
    let (clock, h, mut ws, session) = fixture("echo").await?;
    let mut observer = h.connect().await?;
    initialize_v3(&mut observer, 2).await?;
    let id = create(&mut ws, &session, json!({"cron":"* * * * *"}), 3).await?;
    let config = json!({"session_id":session,"trigger":{"cron":"* * * * *"},"prompt":"updated","max_runs":4});
    rpc(
        &mut ws,
        "heartbeat.update",
        json!({"id":id["id"],"config":config}),
    )
    .await?;
    rpc(&mut ws, METHOD_HEARTBEAT_PAUSE, id.clone()).await?;
    rpc(&mut ws, METHOD_HEARTBEAT_RESUME, id.clone()).await?;
    clock.send(START + 60)?;
    completed_history(&mut ws, id.clone()).await?;
    rpc(&mut ws, METHOD_HEARTBEAT_DELETE, id.clone()).await?;
    for expected in [
        "trigger.created",
        "trigger.updated",
        "trigger.paused",
        "trigger.resumed",
        "trigger.run_started",
        "trigger.run_ended",
        "trigger.deleted",
    ] {
        let notice = tokio::time::timeout(WATCHDOG, trigger_notice(&mut observer))
            .await
            .with_context(|| format!("waiting for {expected}"))??;
        assert_eq!(notice["method"], expected);
        assert_eq!(notice["params"]["kind"], "heartbeat");
        assert_eq!(notice["params"]["id"], id["id"]);
    }
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn archive_ends_session_triggers_before_next_tick() -> anyhow::Result<()> {
    let (clock, h, mut ws, session) = fixture("echo").await?;
    create(&mut ws, &session, json!({"cron":"* * * * *"}), 3).await?;
    drop(ws);
    h.handle.shutdown().await;
    let path = h.tmp.path().join("data/heartbeats.json");
    let mut file: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
    file["last_id"] = json!(2);
    file["entries"].as_array_mut().context("entries")?.push(json!({"watch":{"seen":null,"pending":""},"item":{"id":"2","config":{"session_id":session,"repo":"test/example","number":1,"max_runs":2},"next_run":START+30,"runs":0,"pause_reason":null},"history":[]}));
    std::fs::write(path, serde_json::to_vec(&file)?)?;
    let h = server(h.tmp, false, &clock).await?;
    let mut ws = h.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    rpc(
        &mut ws,
        METHOD_SESSION_ARCHIVE,
        json!({"session_id":session}),
    )
    .await?;
    for kind in ["heartbeat", "pr_watch"] {
        let list = rpc(&mut ws, &format!("{kind}.list"), json!({})).await?;
        assert_eq!(list[0]["pause_reason"], "Session archived");
        assert!(list[0]["next_run"].is_null());
        let reply = send_rpc(
            &mut ws,
            45,
            &format!("{kind}.resume"),
            Some(json!({"id":list[0]["id"]})),
        )
        .await?;
        assert!(reply["error"].is_object());
    }
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn trigger_updates_preserve_identity_and_history() -> anyhow::Result<()> {
    let (clock, h, mut ws, mut schedule) = schedules::setup("echo").await?;
    let session = rpc(
        &mut ws,
        METHOD_SESSION_CREATE,
        json!({"workspace_id":schedule["workspace_id"],"harness":"fake"}),
    )
    .await?["session"]["id"]
        .clone();
    let mut heartbeat =
        json!({"session_id":session,"trigger":{"cron":"* * * * *"},"prompt":"check","max_runs":4});
    let item = rpc(&mut ws, "heartbeat.create", heartbeat.clone()).await?;
    let id = json!({"id":item["id"]});
    clock.send(START + 60)?;
    let history = completed_history(&mut ws, id.clone()).await?;
    heartbeat["trigger"] = json!({"at":START+200});
    let changed = rpc(
        &mut ws,
        "heartbeat.update",
        json!({"id":item["id"],"config":heartbeat}),
    )
    .await?;
    assert_eq!(changed["id"], item["id"]);
    assert_eq!(changed["next_run"], START + 200);
    assert_eq!(changed["runs"], 1);
    assert_eq!(rpc(&mut ws, "heartbeat.history", id).await?, history);
    heartbeat["timezone"] = json!("bad");
    assert!(
        send_rpc(
            &mut ws,
            44,
            "heartbeat.update",
            Some(json!({"id":item["id"],"config":heartbeat}))
        )
        .await?["error"]
            .is_object()
    );
    // Only a list reply carries the latest run.
    let mut listed = rpc(&mut ws, "heartbeat.list", json!({})).await?;
    assert_eq!(listed[0]["last_run"], history[0]);
    if let Some(item) = listed[0].as_object_mut() {
        item.remove("last_run");
    }
    assert_eq!(listed, json!([changed]));
    let item = rpc(&mut ws, "schedule.create", schedule.clone()).await?;
    schedule["trigger"] = json!({"at":START+300});
    let changed = rpc(
        &mut ws,
        "schedule.update",
        json!({"id":item["id"],"config":schedule}),
    )
    .await?;
    assert_eq!(changed["next_run"], START + 300);
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn legacy_registry_keeps_unknown_fields_on_pause() -> anyhow::Result<()> {
    let (clock, h, ws, _) = fixture("echo").await?;
    drop(ws);
    h.handle.shutdown().await;
    let path = h.tmp.path().join("data/heartbeats.json");
    let legacy = json!({"extra":true,"last_id":1,"entries":[{"extra":42,"item":{"id":"1","extra":[1,2],"config":{"session_id":"s","prompt":"check","trigger":{"at":START+60},"max_runs":2,"extra":{"a":1}},"next_run":START+60,"runs":1,"pause_reason":null},"history":[{"scheduled_at":START,"outcome":"submitted","extra":"kept"}]}]});
    std::fs::write(&path, serde_json::to_vec(&legacy)?)?;
    let h = server(h.tmp, false, &clock).await?;
    let mut ws = h.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let saved = rpc(&mut ws, METHOD_HEARTBEAT_PAUSE, json!({"id":"1"})).await?;
    assert_eq!(saved["next_run"], START + 60);
    assert_eq!(saved["runs"], 1);
    let disk: Value = serde_json::from_slice(&std::fs::read(path)?)?;
    for pointer in [
        "/extra",
        "/entries/0/extra",
        "/entries/0/item/extra",
        "/entries/0/item/config/extra",
        "/entries/0/history/0/extra",
    ] {
        assert_eq!(disk.pointer(pointer), legacy.pointer(pointer), "{pointer}");
    }
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn cron_uses_saved_zone_across_dst_changes() -> anyhow::Result<()> {
    let (clock, h, mut ws, mut params) = schedules::setup("echo").await?;
    let timestamp = |date: &str| chrono::DateTime::parse_from_rfc3339(date).map(|d| d.timestamp());
    params["trigger"] = json!({"cron":"30 2 * * *"});
    let heartbeat =
        json!({"session_id":"s","max_runs":2,"prompt":"check","trigger":params["trigger"]});
    for (kind, mut config) in [("heartbeat", heartbeat), ("schedule", params)] {
        let method = format!("{kind}.create");
        config["timezone"] = json!("Invalid/Zone");
        assert!(send_rpc(&mut ws, 8, &method, Some(config.clone())).await?["error"].is_object());
        assert_eq!(
            rpc(&mut ws, &format!("{kind}.list"), json!({})).await?,
            json!([])
        );
        config["timezone"] = json!("Europe/Stockholm");
        for (start, expected) in [
            ("2027-03-28T00:59:59Z", "2027-03-28T01:00:00Z"),
            ("2027-10-31T00:00:00Z", "2027-10-31T00:30:00Z"),
        ] {
            clock.send(timestamp(start)?)?;
            let saved = rpc(&mut ws, &method, config.clone()).await?;
            assert_eq!(saved["next_run"], timestamp(expected)?);
            assert_eq!(saved["config"]["timezone"], "Europe/Stockholm");
            rpc(
                &mut ws,
                &format!("{kind}.delete"),
                json!({"id":saved["id"]}),
            )
            .await?;
        }
    }
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn missed_one_shot_is_recorded_once() -> anyhow::Result<()> {
    let (clock, h, mut ws, session) = fixture("echo").await?;
    let id = create(&mut ws, &session, json!({"at":START+5}), 1).await?;
    drop(ws);
    h.handle.shutdown().await;
    clock.send_replace(START + 10);
    let h = server(h.tmp, false, &clock).await?;
    let mut ws = h.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    assert_eq!(
        rpc(&mut ws, METHOD_HEARTBEAT_HISTORY, id).await?,
        json!([{"scheduled_at":START+5,"outcome":"missed"}])
    );
    h.handle.shutdown().await;
    Ok(())
}

async fn usage_server(
    tmp: TempDir,
    init: bool,
    clock: &watch::Sender<i64>,
) -> anyhow::Result<(SessionTestHarness, WsClient)> {
    let h = server(tmp, init, clock).await?;
    h.handle
        .register_test_harness(Arc::new(orchestration::ScriptedLead));
    let mut ws = h.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    Ok((h, ws))
}

async fn usage_fixture(
    limited: bool,
) -> anyhow::Result<(watch::Sender<i64>, SessionTestHarness, WsClient, Value)> {
    let tmp = usage::make_agy_usage_home()?;
    agy_test_login(tmp.path())?;
    let config = tmp.path().join("config/daemon.toml");
    let source = std::fs::read_to_string(&config)?;
    std::fs::write(
        config,
        source.replace("args = [", "args = ['--advertise-modes', "),
    )?;
    if limited {
        let path = tmp.path().join("turn-error.json");
        std::fs::write(
            &path,
            json!({"code":429,"message":"Rate limit exceeded"}).to_string(),
        )?;
        let config = tmp.path().join("config/daemon.toml");
        let text = std::fs::read_to_string(&config)?;
        std::fs::write(
            config,
            text.replace(
                "args = [",
                &format!(
                    "args = [\"--turn-error\", {}, ",
                    toml::Value::String(path.to_string_lossy().into())
                ),
            ),
        )?;
    }
    let repo = tmp.path().join("repo");
    init_git_repo(&repo)?;
    let (clock, _) = watch::channel(START);
    let (h, mut ws) = usage_server(tmp, true, &clock).await?;
    let added = rpc(&mut ws, METHOD_WORKSPACE_ADD, json!({"path":repo})).await?;
    let created = rpc(
        &mut ws,
        METHOD_SESSION_CREATE,
        json!({"workspace_id":added["workspace"]["id"],"harness":"agy"}),
    )
    .await?;
    Ok((clock, h, ws, created["session"]["id"].clone()))
}

async fn reading(
    h: &SessionTestHarness,
    ws: &mut WsClient,
    remaining: Option<f64>,
    reset: i64,
) -> anyhow::Result<()> {
    let time = chrono::DateTime::from_timestamp(reset, 0)
        .context("reset")?
        .to_rfc3339();
    let bucket = json!({"id":"pro","name":"Pro","window":"5h",
        "remaining_fraction":remaining,"reset_time":time});
    let groups = json!([{"name":"Models","buckets":[bucket]}]);
    let data = json!({"status":"SUCCESS","command":{"name":"usage","data":{"groups":groups}}});
    std::fs::write(h.tmp.path().join("agy-usage.json"), data.to_string())?;
    rpc(ws, "usage.refresh", json!({"harness":"agy"})).await?;
    Ok(())
}

#[tokio::test]
async fn usage_reset_survives_restart_and_ignores_unknown_and_expired_windows() -> anyhow::Result<()>
{
    let (clock, h, mut ws, session) = usage_fixture(false).await?;
    let id = create(&mut ws, &session, json!("on_usage_limit_reset"), 3).await?;
    let manual = create(&mut ws, &session, json!("on_usage_limit_reset"), 2).await?;
    rpc(&mut ws, METHOD_HEARTBEAT_PAUSE, manual.clone()).await?;
    reading(&h, &mut ws, Some(0.0), START + 60).await?;
    reading(&h, &mut ws, Some(0.5), START + 120).await?;
    assert_eq!(
        rpc(&mut ws, METHOD_HEARTBEAT_HISTORY, id.clone()).await?,
        json!([])
    );
    drop(ws);
    h.handle.shutdown().await;
    clock.send_replace(START + 61);
    let (h, mut ws) = usage_server(h.tmp, false, &clock).await?;
    std::fs::remove_file(h.tmp.path().join("agy-usage.json"))?;
    let failed = send_rpc(&mut ws, 44, "usage.refresh", Some(json!({"harness":"agy"}))).await?;
    assert!(failed["error"].is_object());
    let usage = rpc(&mut ws, "usage.get", json!({})).await?;
    assert_eq!(usage["harnesses"]["agy"]["stale"], true);
    reading(&h, &mut ws, None, START + 120).await?;
    reading(&h, &mut ws, Some(1.0), START + 60).await?;
    assert_eq!(
        rpc(&mut ws, METHOD_HEARTBEAT_HISTORY, id.clone()).await?,
        json!([])
    );
    reading(&h, &mut ws, Some(1.0), START + 120).await?;
    let history = completed_history(&mut ws, id.clone()).await?;
    assert_eq!(
        history,
        json!([{"scheduled_at":START+61,"outcome":"submitted"}])
    );
    drop(ws);
    h.handle.shutdown().await;
    let (h, mut ws) = usage_server(h.tmp, false, &clock).await?;
    reading(&h, &mut ws, Some(1.0), START + 120).await?;
    assert_eq!(rpc(&mut ws, METHOD_HEARTBEAT_HISTORY, id).await?, history);
    assert_eq!(
        rpc(&mut ws, METHOD_HEARTBEAT_HISTORY, manual).await?,
        json!([])
    );
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn usage_limit_pauses_cron_and_notifies_until_reset_or_resume() -> anyhow::Result<()> {
    let (clock, h, mut ws, session) = usage_fixture(true).await?;
    let id = create(&mut ws, &session, json!({"cron":"* * * * *"}), 4).await?;
    clock.send(START + 60)?;
    assert_eq!(
        collect_until_state(&mut ws, "error").await?,
        [json!("error")]
    );
    let list = rpc(&mut ws, METHOD_HEARTBEAT_LIST, json!({})).await?;
    assert_eq!(list[0]["pause_reason"], "Usage limit");
    assert_eq!(
        list[0]["usage_wait"],
        json!({"harness":"agy","state":"reset","resets_at_epoch_seconds":null})
    );
    reading(&h, &mut ws, Some(0.0), START + 120).await?;
    let list = rpc(&mut ws, METHOD_HEARTBEAT_LIST, json!({})).await?;
    assert_eq!(
        list[0]["usage_wait"],
        json!({"harness":"agy","state":"reset","resets_at_epoch_seconds":START+120})
    );
    clock.send(START + 125)?;
    reading(&h, &mut ws, Some(1.0), START + 300).await?;
    let list = rpc(&mut ws, METHOD_HEARTBEAT_LIST, json!({})).await?;
    assert!(list[0]["pause_reason"].is_null());
    assert_eq!(list[0]["next_run"], START + 180);
    assert_eq!(list[0]["runs"], 1);
    clock.send(START + 180)?;
    collect_until_state(&mut ws, "error").await?;
    let resumed = rpc(&mut ws, METHOD_HEARTBEAT_RESUME, id).await?;
    assert!(resumed["pause_reason"].is_null());
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn reset_wait_tracks_only_the_session_harness() -> anyhow::Result<()> {
    let (clock, h, mut ws, session) = usage_fixture(false).await?;
    register_fake_harness(&h.handle, "echo", None, vec![]);
    let source = rpc(&mut ws, METHOD_SESSION_GET, json!({"session_id":session})).await?;
    let other = rpc(
        &mut ws,
        METHOD_SESSION_CREATE,
        json!({
            "workspace_id":source["session"]["workspace_id"], "harness":"fake"
        }),
    )
    .await?;
    let id = create(&mut ws, &session, json!({"cron":"* * * * *"}), 3).await?;
    create(
        &mut ws,
        &other["session"]["id"],
        json!("on_usage_limit_reset"),
        3,
    )
    .await?;
    reading(&h, &mut ws, Some(0.0), START + 60).await?;
    let mut observer = h.connect().await?;
    initialize_v3(&mut observer, 2).await?;
    let config = json!({"session_id":session,"trigger":"on_usage_limit_reset","prompt":"check CI","max_runs":3});
    rpc(
        &mut ws,
        "heartbeat.update",
        json!({"id":id["id"],"config":config}),
    )
    .await?;
    let notice = tokio::time::timeout(WATCHDOG, trigger_notice(&mut observer)).await??;
    assert_eq!(notice["method"], "trigger.updated");
    let list = rpc(&mut observer, METHOD_HEARTBEAT_LIST, json!({})).await?;
    assert_eq!(
        list[0]["usage_wait"],
        json!({"state":"reset","harness":"agy","resets_at_epoch_seconds":START+60})
    );
    let waiting = json!({"state":"limit","harness":"fake"});
    assert_eq!(list[1]["usage_wait"], waiting);
    clock.send(START + 61)?;
    reading(&h, &mut ws, Some(1.0), START + 120).await?;
    let list = rpc(&mut ws, METHOD_HEARTBEAT_LIST, json!({})).await?;
    assert_eq!(list[1]["usage_wait"], waiting);
    assert_eq!(list[1]["runs"], 0);
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn legacy_reset_wait_survives_restart_and_rewrite() -> anyhow::Result<()> {
    let (clock, h, ws, session) = usage_fixture(false).await?;
    drop(ws);
    h.handle.shutdown().await;
    let path = h.tmp.path().join("data/heartbeats.json");
    let legacy = json!({
        "last_id":1, "future":42,
        "exhausted":{"agy":{"windows":{"pro":START+120},"anonymous":null,"source":"future"}},
        "entries":[{"paused_for":"agy","history":[],"future":true,"item":{
            "id":"1","next_run":START+60,"runs":1,"pause_reason":"Usage limit","future":[1],
            "config":{"session_id":session,"trigger":{"cron":"* * * * *"},"prompt":"check CI","max_runs":4}
        }}]
    });
    std::fs::write(&path, serde_json::to_vec(&legacy)?)?;
    let (h, mut ws) = usage_server(h.tmp, false, &clock).await?;
    let list = rpc(&mut ws, METHOD_HEARTBEAT_LIST, json!({})).await?;
    assert_eq!(
        list[0]["usage_wait"],
        json!({"state":"reset","harness":"agy","resets_at_epoch_seconds":START+120})
    );
    rpc(&mut ws, METHOD_HEARTBEAT_RESUME, json!({"id":"1"})).await?;
    h.handle.shutdown().await;
    let saved: Value = serde_json::from_slice(&std::fs::read(path)?)?;
    for pointer in [
        "/future",
        "/entries/0/future",
        "/entries/0/item/future",
        "/exhausted/agy/source",
    ] {
        assert_eq!(saved.pointer(pointer), legacy.pointer(pointer), "{pointer}");
    }
    Ok(())
}

async fn disconnect(h: &SessionTestHarness, ws: WsClient) -> anyhow::Result<()> {
    drop(ws);
    tokio::time::timeout(WATCHDOG, async {
        while !h.handle.connection_ids().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn usage_pause_and_reset_need_no_connected_client() -> anyhow::Result<()> {
    use zaino_harness::Harness;
    let (clock, h, mut ws, session) = usage_fixture(true).await?;
    create(&mut ws, &session, json!({"cron":"* * * * *"}), 4).await?;
    disconnect(&h, ws).await?;
    clock.send(START + 60)?;
    tokio::time::timeout(WATCHDOG, async {
        while !h.handle.test_usage_limited(Harness::Agy).await {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    h.handle.shutdown().await;
    let (h, mut ws) = usage_server(h.tmp, false, &clock).await?;
    let list = rpc(&mut ws, METHOD_HEARTBEAT_LIST, json!({})).await?;
    assert_eq!(list[0]["pause_reason"], "Usage limit");
    assert_eq!(
        list[0]["usage_wait"],
        json!({"state":"reset","harness":"agy","resets_at_epoch_seconds":null})
    );
    disconnect(&h, ws).await?;
    clock.send(START + 125)?;
    h.handle.test_usage_read(
        Harness::Agy,
        vec![zaino_protocol::UsageWindowDto {
            id: "pro".into(),
            label: "Pro".into(),
            duration_seconds: None,
            used_percent: Some(0.0),
            resets_at_epoch_seconds: None,
        }],
    )?;
    h.handle.shutdown().await;
    let (h, mut ws) = usage_server(h.tmp, false, &clock).await?;
    let list = rpc(&mut ws, METHOD_HEARTBEAT_LIST, json!({})).await?;
    assert!(list[0]["pause_reason"].is_null());
    assert!(list[0]["usage_wait"].is_null());
    assert_eq!(list[0]["next_run"], START + 180);
    h.handle.shutdown().await;
    Ok(())
}

async fn server(
    tmp: TempDir,
    init: bool,
    clock: &watch::Sender<i64>,
) -> anyhow::Result<SessionTestHarness> {
    SessionTestHarness::start_with_options(
        tmp,
        init,
        None,
        None,
        None,
        None,
        Some(clock.subscribe()),
    )
    .await
}

pub(super) async fn fixture(
    scenario: &str,
) -> anyhow::Result<(watch::Sender<i64>, SessionTestHarness, WsClient, Value)> {
    let (clock, _) = watch::channel(START);
    let harness = server(TempDir::new()?, true, &clock).await?;
    let (harness, ws, session) =
        create_fake(harness, scenario, vec!["--advertise-modes".into()]).await?;
    Ok((clock, harness, ws, session["id"].clone()))
}

async fn rpc(ws: &mut WsClient, method: &str, params: Value) -> anyhow::Result<Value> {
    let reply = send_rpc(ws, 42, method, Some(params)).await?;
    anyhow::ensure!(reply["error"].is_null(), "{reply}");
    Ok(reply["result"].clone())
}

async fn completed_history(ws: &mut WsClient, id: Value) -> anyhow::Result<Value> {
    tokio::time::timeout(WATCHDOG, async {
        loop {
            let history = rpc(ws, METHOD_HEARTBEAT_HISTORY, id.clone()).await?;
            if history.as_array().is_some_and(|runs| {
                !runs.is_empty() && runs.iter().all(|r| r["outcome"] != "pending")
            }) {
                return Ok(history);
            }
        }
    })
    .await?
}

async fn create(
    ws: &mut WsClient,
    session: &Value,
    trigger: Value,
    max_runs: u32,
) -> anyhow::Result<Value> {
    let item = rpc(
        ws,
        METHOD_HEARTBEAT_CREATE,
        json!({"session_id":session,"prompt":"check CI","trigger":trigger,"max_runs":max_runs}),
    )
    .await?;
    Ok(json!({"id":item["id"]}))
}

#[tokio::test]
async fn cli_creates_one_shot_over_authenticated_websocket() -> anyhow::Result<()> {
    let (clock, h, mut ws, session) = fixture("echo").await?;
    let root = h.tmp.path();
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_zaino-daemon"));
    command
        .kill_on_drop(true)
        .env("ZAINO_HOME", root)
        .env("ZAINO_STORE_DIR", root.join(".zaino"))
        .env("ZAINO_CONFIG_DIR", root.join("config"))
        .env("ZAINO_DATA_DIR", root.join("data"))
        .env("ZAINO_BIND", h.handle.local_addr.to_string())
        .args([
            "heartbeat",
            "create",
            session.as_str().context("Session ID")?,
            "--at",
        ])
        .arg((START + 5).to_string())
        .args(["--prompt", "from CLI", "--mode", "default"]);
    let result = tokio::time::timeout(WATCHDOG, command.output()).await??;
    anyhow::ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let created: Value = serde_json::from_slice(&result.stdout)?;
    assert_eq!(created["next_run"], START + 5);
    assert_eq!(created["config"]["mode"], "default");
    clock.send(START + 5)?;
    wait_for_event(&mut ws, |e| e["event"]["text"] == "echo:from CLI").await?;
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn refuses_subminute_cron_past_time_and_zero_cap() -> anyhow::Result<()> {
    let (_clock, h, mut ws, session) = fixture("echo").await?;
    for (trigger, cap) in [
        (json!({"cron": "* * * * * *"}), 1),
        (json!({"at": START}), 1),
        (json!({"cron": "* * * * *"}), 0),
    ] {
        let params =
            json!({"session_id":session,"prompt":"check CI","trigger":trigger,"max_runs":cap});
        let response = send_rpc(&mut ws, 42, METHOD_HEARTBEAT_CREATE, Some(params)).await?;
        assert_eq!(response["error"]["code"], INVALID_PARAMS);
    }
    assert_eq!(
        rpc(&mut ws, METHOD_HEARTBEAT_LIST, json!({})).await?,
        json!([])
    );
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn cron_survives_downtime_without_catch_up_and_stops_at_cap() -> anyhow::Result<()> {
    let (clock, h, mut ws, session) = fixture("echo").await?;
    let id = create(&mut ws, &session, json!({"cron":"* * * * *"}), 2).await?;
    let file = h.tmp.path().join("data/heartbeats.json");
    assert!(file.is_file());
    assert!(!std::fs::read_to_string(&file)?.contains("\"mode\""));
    assert!(!h.tmp.path().join(".zaino/heartbeats.json").exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(file)?.permissions().mode() & 0o777, 0o600);
    }
    clock.send(START + 60)?;
    wait_for_event(&mut ws, |e| e["event"]["text"] == "echo:check CI").await?;
    wait_for_event(&mut ws, |e| e["event"]["state"] == "idle").await?;
    let history = completed_history(&mut ws, id.clone()).await?;
    assert_eq!(
        history,
        json!([{"scheduled_at":START+60,"outcome":"submitted"}])
    );
    drop(ws);
    h.handle.shutdown().await;
    clock.send_replace(START + 301);
    let h = server(h.tmp, false, &clock).await?;
    register_fake_harness(&h.handle, "echo", None, vec!["--advertise-modes".into()]);
    let mut ws = h.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let list = rpc(&mut ws, METHOD_HEARTBEAT_LIST, json!({})).await?;
    assert_eq!(list[0]["next_run"], START + 360);
    assert_eq!(
        rpc(&mut ws, METHOD_HEARTBEAT_HISTORY, id.clone()).await?,
        history
    );
    clock.send(START + 360)?;
    wait_for_event(&mut ws, |e| e["event"]["text"] == "echo:check CI").await?;
    completed_history(&mut ws, id.clone()).await?;
    clock.send(START + 420)?;
    let list = rpc(&mut ws, METHOD_HEARTBEAT_LIST, json!({})).await?;
    assert_eq!(list[0]["runs"], 2);
    assert_eq!(list[0]["pause_reason"], "run cap reached");
    assert_eq!(list[0]["next_run"], START + 420);
    assert_eq!(
        rpc(&mut ws, METHOD_HEARTBEAT_HISTORY, id)
            .await?
            .as_array()
            .context("history")?
            .len(),
        2
    );
    h.handle.shutdown().await;
    Ok(())
}

async fn trigger_mode(ws: &mut WsClient, session: &Value, mode: &str) -> anyhow::Result<Value> {
    let item = rpc(ws, METHOD_HEARTBEAT_CREATE, json!({
        "session_id": session, "prompt":"check CI", "trigger":{"at":START+1}, "max_runs":1, "mode":mode
    })).await?;
    assert_eq!(item["config"]["mode"], mode);
    Ok(json!({"id":item["id"]}))
}

#[tokio::test]
async fn trigger_mode_is_validated_and_must_be_offered() -> anyhow::Result<()> {
    let (clock, h, mut ws, session) = fixture("model_mode").await?;
    for mode in [" ", "bad\nmode", &"x".repeat(257)] {
        let reply = send_rpc(&mut ws, 42, METHOD_HEARTBEAT_CREATE, Some(json!({
            "session_id":session,"prompt":"check CI","trigger":{"at":START+1},"max_runs":1,"mode":mode
        }))).await?;
        assert_eq!(reply["error"]["code"], -32602);
    }
    let id = trigger_mode(&mut ws, &session, "missing").await?;
    clock.send(START + 1)?;
    let history = completed_history(&mut ws, id).await?;
    assert_eq!(history[0]["reason"], "mode_unavailable");
    assert_eq!(history[0]["outcome"], "refused");
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn trigger_mode_restores_user_choice_after_restart_or_blocks_prompt() -> anyhow::Result<()> {
    for scenario in ["model_mode", "echo"] {
        let (clock, h, mut ws, session) = fixture("model_mode").await?;
        rpc(
            &mut ws,
            METHOD_SESSION_SET_MODE,
            json!({"session_id":session,"mode_id":"plan"}),
        )
        .await?;
        trigger_mode(&mut ws, &session, "default").await?;
        clock.send(START + 1)?;
        wait_for_event(&mut ws, |e| {
            e["event"]["text"] == "echo:check CI model=fast mode=default"
        })
        .await?;
        wait_for_event(&mut ws, |e| e["event"]["state"] == "idle").await?;
        h.handle.shutdown().await;
        let h = server(h.tmp, false, &clock).await?;
        register_fake_harness(&h.handle, scenario, None, Vec::new());
        let mut ws = h.connect().await?;
        initialize_v3(&mut ws, 1).await?;
        let mut observer = h.connect().await?;
        initialize_v3(&mut observer, 1).await?;
        let reply = send_rpc(
            &mut ws,
            2,
            METHOD_SESSION_PROMPT,
            Some(json!({"session_id":session,"text":"manual"})),
        )
        .await?;
        if scenario == "echo" {
            assert!(
                reply["error"]["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("mode")),
                "{reply}"
            );
        } else {
            assert!(reply["error"].is_null(), "{reply}");
            wait_for_event(&mut observer, |e| {
                e["event"]["text"] == "echo:manual model=fast mode=plan"
            })
            .await?;
        }
        h.handle.shutdown().await;
    }
    Ok(())
}

#[tokio::test]
async fn cold_unattended_resume_preserves_unavailable_user_mode() -> anyhow::Result<()> {
    for scenario in ["echo", "reject_plan"] {
        let (clock, h, mut ws, session) = fixture("model_mode").await?;
        rpc(
            &mut ws,
            METHOD_SESSION_SET_MODE,
            json!({"session_id":session,"mode_id":"plan"}),
        )
        .await?;
        let id = create(&mut ws, &session, json!({"at":START+1}), 1).await?;
        h.handle.shutdown().await;
        let h = server(h.tmp, false, &clock).await?;
        let mut args = vec!["--scenario".into(), scenario.into()];
        if scenario == "reject_plan" {
            args.push("--advertise-modes".into());
        }
        h.handle.register_test_harness(Arc::new(
            FakeHarnessAdapter::new(env!("CARGO_BIN_EXE_fake-acp-agent"))
                .with_args(args)
                .without_asking_mode(),
        ));
        let mut ws = h.connect().await?;
        initialize_v3(&mut ws, 1).await?;
        clock.send(START + 1)?;
        let runs = completed_history(&mut ws, id).await?;
        assert_eq!(runs[0]["reason"], "mode_unavailable", "{runs}");
        h.handle.shutdown().await;
        let h = server(h.tmp, false, &clock).await?;
        register_fake_harness(&h.handle, "model_mode", None, Vec::new());
        let mut ws = h.connect().await?;
        initialize_v3(&mut ws, 1).await?;
        let result = rpc(
            &mut ws,
            METHOD_SESSION_PROMPT,
            json!({"session_id":session,"text":"manual"}),
        )
        .await?;
        assert_eq!(result["session"]["mode"]["current_id"], "plan");
        h.handle.shutdown().await;
    }
    Ok(())
}

async fn assert_restore_warning(ws: &mut WsClient, session: &Value) -> anyhow::Result<()> {
    let replay = rpc(ws, METHOD_SESSION_SUBSCRIBE, json!({"session_id":session})).await?;
    assert!(
        replay["events"]
            .as_array()
            .context("events")?
            .iter()
            .any(|e| {
                let update = &e["event"]["update"];
                update["sessionUpdate"] == "warning"
                    && update["message"]
                        .as_str()
                        .is_some_and(|s| s.contains("restore the Session mode"))
            })
    );
    Ok(())
}

#[tokio::test]
async fn failed_end_restore_keeps_the_user_mode_for_retry() -> anyhow::Result<()> {
    let (clock, h, mut ws, session) = fixture("reject_restore").await?;
    trigger_mode(&mut ws, &session, "plan").await?;
    clock.send(START + 1)?;
    wait_for_event(&mut ws, |e| e["event"]["text"] == "echo:check CI").await?;
    wait_for_event(&mut ws, |e| e["event"]["state"] == "idle").await?;
    assert_restore_warning(&mut ws, &session).await?;
    let manual = json!({"session_id":session,"text":"manual"});
    let refused = send_rpc(&mut ws, 7, METHOD_SESSION_PROMPT, Some(manual.clone())).await?;
    assert!(refused["error"].is_object(), "{refused}");
    h.handle.shutdown().await;
    let h = server(h.tmp, false, &clock).await?;
    register_fake_harness(&h.handle, "model_mode", None, Vec::new());
    let mut ws = h.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let admitted = rpc(&mut ws, METHOD_SESSION_PROMPT, manual).await?;
    assert_eq!(admitted["session"]["mode"]["current_id"], "default");
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn harness_without_modes_runs_in_its_default() -> anyhow::Result<()> {
    let (clock, _) = watch::channel(START);
    let h = server(TempDir::new()?, true, &clock).await?;
    let (h, mut ws, session) = create_fake(h, "echo", Vec::new()).await?;
    assert!(session["mode"].is_null());
    h.handle.register_test_harness(Arc::new(
        FakeHarnessAdapter::new(env!("CARGO_BIN_EXE_fake-acp-agent")).without_asking_mode(),
    ));
    create(&mut ws, &session["id"], json!({"at":START+1}), 1).await?;
    clock.send(START + 1)?;
    wait_for_event(&mut ws, |e| e["event"]["text"] == "echo:check CI").await?;
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn user_can_replace_saved_mode_after_trigger() -> anyhow::Result<()> {
    let (clock, h, mut ws, session) = fixture("model_mode").await?;
    trigger_mode(&mut ws, &session, "plan").await?;
    clock.send(START + 1)?;
    wait_for_event(&mut ws, |e| {
        e["event"]["text"] == "echo:check CI model=fast mode=plan"
    })
    .await?;
    wait_for_event(&mut ws, |e| e["event"]["state"] == "idle").await?;
    let idle = rpc(&mut ws, METHOD_SESSION_GET, json!({"session_id":session})).await?;
    assert_eq!(idle["session"]["mode"]["current_id"], "default");
    rpc(
        &mut ws,
        METHOD_SESSION_SET_MODE,
        json!({"session_id":session,"mode_id":"plan"}),
    )
    .await?;
    let result = rpc(
        &mut ws,
        METHOD_SESSION_PROMPT,
        json!({"session_id":session,"text":"manual"}),
    )
    .await?;
    assert_eq!(result["session"]["mode"]["current_id"], "plan");
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn steer_cannot_enter_unattended_turn() -> anyhow::Result<()> {
    let (clock, h, mut ws, session) = fixture("steering").await?;
    trigger_mode(&mut ws, &session, "plan").await?;
    clock.send(START + 1)?;
    wait_for_event(&mut ws, |e| e["event"]["text"] == "holding open").await?;
    let reply = send_rpc(
        &mut ws,
        7,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id":session,"text":"adjust","mode":"steer","prompt_id":"adjust"})),
    )
    .await?;
    assert!(
        reply["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("Steer")),
        "{reply}"
    );
    rpc(
        &mut ws,
        METHOD_SESSION_CANCEL,
        json!({"session_id":session}),
    )
    .await?;
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn no_asking_mode_uses_user_choice_after_an_explicit_trigger() -> anyhow::Result<()> {
    let (clock, h, mut ws, session) = fixture("model_mode").await?;
    h.handle.register_test_harness(Arc::new(
        FakeHarnessAdapter::new(env!("CARGO_BIN_EXE_fake-acp-agent")).without_asking_mode(),
    ));
    trigger_mode(&mut ws, &session, "plan").await?;
    create(&mut ws, &session, json!({"at":START+2}), 1).await?;
    clock.send(START + 1)?;
    wait_for_event(&mut ws, |e| {
        e["event"]["text"] == "echo:check CI model=fast mode=plan"
    })
    .await?;
    wait_for_event(&mut ws, |e| e["event"]["state"] == "idle").await?;
    clock.send(START + 2)?;
    wait_for_event(&mut ws, |e| {
        e["event"]["text"] == "echo:check CI model=fast mode=default"
    })
    .await?;
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn unattended_turn_forces_asking_mode_and_restores_user_choice() -> anyhow::Result<()> {
    let (clock, h, mut ws, session) = fixture("model_mode").await?;
    rpc(
        &mut ws,
        METHOD_SESSION_SET_MODE,
        json!({"session_id":session,"mode_id":"plan"}),
    )
    .await?;
    create(&mut ws, &session, json!({"at":START+1}), 1).await?;
    clock.send(START + 1)?;
    wait_for_event(&mut ws, |e| {
        e["event"]["text"] == "echo:check CI model=fast mode=default"
    })
    .await?;
    wait_for_event(&mut ws, |e| e["event"]["state"] == "idle").await?;
    let idle = rpc(&mut ws, METHOD_SESSION_GET, json!({"session_id":session})).await?;
    assert_eq!(idle["session"]["mode"]["current_id"], "plan");
    let mut observer = h.connect().await?;
    initialize_v3(&mut observer, 1).await?;
    rpc(
        &mut ws,
        METHOD_SESSION_PROMPT,
        json!({"session_id":session,"text":"manual"}),
    )
    .await?;
    wait_for_event(&mut observer, |e| {
        e["event"]["text"] == "echo:manual model=fast mode=plan"
    })
    .await?;
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn one_shot_and_busy_skip() -> anyhow::Result<()> {
    let (clock, h, mut ws, session) = fixture("permission_allow_deny").await?;
    let once = create(&mut ws, &session, json!({"at":START+1}), 3).await?;
    let id = create(&mut ws, &session, json!({"cron":"* * * * *"}), 1).await?;
    clock.send(START + 1)?;
    assert_eq!(
        collect_until_state(&mut ws, "idle").await?,
        [json!("error")]
    );
    assert_eq!(
        rpc(&mut ws, METHOD_HEARTBEAT_HISTORY, once).await?,
        json!([{"scheduled_at":START+1,"outcome":"refused","reason":"interactive_permission_required"}])
    );
    let replay = rpc(
        &mut ws,
        METHOD_SESSION_SUBSCRIBE,
        json!({"session_id":session}),
    )
    .await?;
    let events = replay["events"].as_array().context("events")?;
    assert!(!events.iter().any(
        |e| e["event"]["kind"] == "permission_requested" || e["event"]["state"] == "needs_you"
    ));
    assert!(
        events
            .iter()
            .any(|e| e["event"]["text"] == "permission:reject_once")
    );
    let mut observer = h.connect().await?;
    initialize_v3(&mut observer, 1).await?;
    rpc(
        &mut ws,
        METHOD_SESSION_PROMPT,
        json!({"session_id":session, "text":"interactive"}),
    )
    .await?;
    wait_for_event(&mut observer, |e| {
        e["event"]["kind"] == "permission_requested"
    })
    .await?;
    clock.send(START + 60)?;
    assert_eq!(
        completed_history(&mut ws, id).await?,
        json!([{"scheduled_at":START+60,"outcome":"skipped_busy"}])
    );
    let list = rpc(&mut ws, METHOD_HEARTBEAT_LIST, json!({})).await?;
    assert!(list[0]["next_run"].is_null());
    assert_eq!(list[0]["runs"], 1);
    assert_eq!(list[1]["runs"], 0);
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn paused_ticks_and_unavailable_sessions() -> anyhow::Result<()> {
    let (clock, h, mut ws, session) = fixture("echo").await?;
    let cron = json!({"cron":"* * * * *"});
    let id = create(&mut ws, &session, cron.clone(), 1).await?;
    rpc(&mut ws, METHOD_HEARTBEAT_PAUSE, id.clone()).await?;
    clock.send(START + 60)?;
    let resumed = rpc(&mut ws, METHOD_HEARTBEAT_RESUME, id.clone()).await?;
    assert_eq!(resumed["next_run"], START + 120);
    assert_eq!(
        rpc(&mut ws, METHOD_HEARTBEAT_HISTORY, id.clone()).await?,
        json!([])
    );
    rpc(
        &mut ws,
        METHOD_SESSION_ARCHIVE,
        json!({"session_id":session}),
    )
    .await?;
    let missing = create(&mut ws, &json!("missing"), cron, 1).await?;
    clock.send(START + 120)?;
    completed_history(&mut ws, id.clone()).await?;
    completed_history(&mut ws, missing).await?;
    let list = rpc(&mut ws, METHOD_HEARTBEAT_LIST, json!({})).await?;
    assert_eq!(list[0]["pause_reason"], "Session archived");
    assert_eq!(list[1]["pause_reason"], "Session missing");
    rpc(&mut ws, METHOD_HEARTBEAT_DELETE, id).await?;
    assert_eq!(
        rpc(&mut ws, METHOD_HEARTBEAT_LIST, json!({}))
            .await?
            .as_array()
            .context("list")?
            .len(),
        1
    );
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn paused_schedules_stay_unchanged_until_resume_skips_elapsed_ticks() -> anyhow::Result<()> {
    let (clock, h, mut ws, session) = fixture("echo").await?;
    let once = create(&mut ws, &session, json!({"at":START+1}), 1).await?;
    let cron = create(&mut ws, &session, json!({"cron":"* * * * *"}), 2).await?;
    for id in [&once, &cron] {
        rpc(&mut ws, METHOD_HEARTBEAT_PAUSE, id.clone()).await?;
    }
    let path = h.tmp.path().join("data/heartbeats.json");
    let before = std::fs::read(&path)?;
    clock.send(START + 130)?;
    let list = rpc(&mut ws, METHOD_HEARTBEAT_LIST, json!({})).await?;
    assert_eq!(list[1]["next_run"], START + 60);
    assert_eq!(std::fs::read(path)?, before);
    let elapsed = rpc(&mut ws, METHOD_HEARTBEAT_RESUME, once.clone()).await?;
    assert!(elapsed["next_run"].is_null());
    assert_eq!(elapsed["pause_reason"], "one-shot elapsed");
    let resumed = rpc(&mut ws, METHOD_HEARTBEAT_RESUME, cron.clone()).await?;
    assert_eq!(resumed["next_run"], START + 180);
    for id in [once, cron] {
        assert_eq!(rpc(&mut ws, METHOD_HEARTBEAT_HISTORY, id).await?, json!([]));
    }
    h.handle.shutdown().await;
    Ok(())
}

pub(super) mod schedules;

#[tokio::test]
async fn damaged_registry_disables_only_triggers() -> anyhow::Result<()> {
    use std::io::{Read as _, Seek as _};
    let (clock, h, _, _) = fixture("echo").await?;
    h.handle.shutdown().await;
    let path = h.tmp.path().join("data/heartbeats.json");
    std::fs::write(&path, b"{bad")?;
    let mut capture = tempfile::tempfile()?;
    let subscriber = tracing_subscriber::fmt()
        .with_writer(std::sync::Mutex::new(capture.try_clone()?))
        .finish();
    let _capture_guard = tracing::subscriber::set_default(subscriber);
    let h = server(h.tmp, false, &clock).await?;
    let (h, mut ws, _) = create_fake(h, "echo", Vec::new()).await?;
    for method in [METHOD_HEARTBEAT_LIST, "schedule.list"] {
        let reply = send_rpc(&mut ws, 42, method, Some(json!({}))).await?;
        assert!(
            reply["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("heartbeats.json"))
        );
    }
    h.handle.shutdown().await;
    assert_eq!(std::fs::read(path)?, b"{bad");
    let mut log = String::new();
    capture.rewind()?;
    capture.read_to_string(&mut log)?;
    assert!(log.contains("line 1 column 2"));
    Ok(())
}

#[tokio::test]
async fn wrong_mode_refuses_prompt_or_cancels_active_turn() -> anyhow::Result<()> {
    for scenario in [
        "wrong_mode",
        "leave_asking",
        "withdraw_before",
        "withdraw_during",
    ] {
        let submitted = matches!(scenario, "leave_asking" | "withdraw_during");
        let (clock, h, mut ws, session) = fixture(scenario).await?;
        let id = create(&mut ws, &session, json!({"at":START+1}), 1).await?;
        clock.send(START + 1)?;
        wait_for_event(&mut ws, |e| {
            e["event"]["update"]["message"]
                == "Harness did not offer, accept or keep the required mode"
        })
        .await?;
        if submitted {
            wait_for_event(&mut ws, |e| e["event"]["state"] == "idle").await?;
        }
        let history = completed_history(&mut ws, id).await?;
        assert_eq!(history[0]["reason"], "mode_unavailable");
        let replay = rpc(
            &mut ws,
            METHOD_SESSION_SUBSCRIBE,
            json!({"session_id":session}),
        )
        .await?;
        assert_eq!(
            replay["events"]
                .as_array()
                .context("events")?
                .iter()
                .any(|e| e["event"]["kind"] == "prompt_submitted"),
            submitted
        );
        h.handle.shutdown().await;
    }
    Ok(())
}

#[tokio::test]
async fn cancelled_start_restores_mode_before_run_finishes() -> anyhow::Result<()> {
    let (clock, h, mut ws, session) = fixture("pending_switch").await?;
    let id = trigger_mode(&mut ws, &session, "plan").await?;
    clock.send(START + 1)?;
    wait_for_event(&mut ws, |e| e["event"]["mode"]["current_id"] == "plan").await?;
    clock.send(START + 7201)?;
    let history = completed_history(&mut ws, id).await?;
    assert_eq!(history[0]["cancelled_reason"], "timeout");
    let current = rpc(&mut ws, METHOD_SESSION_GET, json!({"session_id":session})).await?;
    assert_eq!(current["session"]["mode"]["current_id"], "default");
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn hung_restore_denies_without_a_reject_option_and_preserves_manual_pause()
-> anyhow::Result<()> {
    let (clock, h, mut ws, session) = fixture("pending_restore").await?;
    let item = rpc(&mut ws, METHOD_HEARTBEAT_CREATE, json!({
        "session_id":session, "prompt":"check CI", "trigger":{"cron":"* * * * *"}, "mode":"plan","max_runs":2
    })).await?;
    let id = json!({"id":item["id"]});
    clock.send(START + 60)?;
    wait_for_event(&mut ws, |e| e["event"]["mode"]["current_id"] == "default").await?;
    wait_for_event(&mut ws, |e| e["event"]["text"] == "permission:cancelled").await?;
    rpc(&mut ws, METHOD_HEARTBEAT_PAUSE, id.clone()).await?;
    tokio::time::pause();
    tokio::time::advance(zaino_protocol::ACP_HANDSHAKE_TIMEOUT + Duration::from_secs(1)).await;
    tokio::time::resume();
    wait_for_event(&mut ws, |e| e["event"]["state"] == "idle").await?;
    assert_restore_warning(&mut ws, &session).await?;
    let history = completed_history(&mut ws, id).await?;
    assert_eq!(
        history[0]["reason"], "interactive_permission_required",
        "{history}"
    );
    assert_eq!(history[0]["outcome"], "refused");
    let list = rpc(&mut ws, METHOD_HEARTBEAT_LIST, json!({})).await?;
    assert_eq!(list[0]["pause_reason"], "manual");
    h.handle.shutdown().await;
    Ok(())
}

#[cfg(unix)]
mod pr_watch;

#[tokio::test]
async fn cancelled_and_failed_trigger_turns_restore_before_manual_prompt() -> anyhow::Result<()> {
    for prompt in ["wait for child", "fail after child"] {
        let (clock, h, mut ws, session) = fixture("orchestration").await?;
        let mut observer = h.connect().await?;
        initialize_v3(&mut observer, 1).await?;
        rpc(&mut ws, METHOD_HEARTBEAT_CREATE, json!({
            "session_id":session, "prompt":prompt, "trigger":{"at":START+1}, "mode":"plan","max_runs":1
        })).await?;
        clock.send(START + 1)?;
        wait_for_event(&mut observer, |e| e["event"]["text"] == "holding open").await?;
        let active = rpc(&mut ws, METHOD_SESSION_GET, json!({"session_id":session})).await?;
        assert_eq!(active["session"]["mode"]["current_id"], "plan");
        rpc(
            &mut ws,
            METHOD_SESSION_CANCEL,
            json!({"session_id":session}),
        )
        .await?;
        wait_for_event(&mut observer, |e| {
            e["event"]["state"] == "idle" || e["event"]["state"] == "error"
        })
        .await?;
        let manual = rpc(
            &mut ws,
            METHOD_SESSION_PROMPT,
            json!({"session_id":session,"text":"manual"}),
        )
        .await?;
        wait_for_event(&mut observer, |e| e["event"]["text"] == "echo:manual").await?;
        assert_eq!(
            manual["session"]["mode"]["current_id"], "default",
            "{manual}"
        );
        h.handle.shutdown().await;
    }
    Ok(())
}

#[tokio::test]
async fn heartbeat_delete_cancels_owned_turn_not_user_turn() -> anyhow::Result<()> {
    let (clock, h, mut ws, session) = fixture("hold_open").await?;
    let mut observer = h.connect().await?;
    initialize_v3(&mut observer, 1).await?;
    let id = create(&mut ws, &session, json!({"cron":"* * * * *"}), 2).await?;
    clock.send(START + 60)?;
    wait_for_event(&mut observer, |e| e["event"]["text"] == "holding open").await?;
    rpc(&mut ws, METHOD_HEARTBEAT_DELETE, id).await?;
    wait_for_event(&mut observer, |e| e["event"]["state"] == "idle").await?;
    rpc(
        &mut ws,
        METHOD_SESSION_PROMPT,
        json!({"session_id":session,"text":"user follow-up"}),
    )
    .await?;
    let (user_turn, _) =
        wait_for_event(&mut observer, |e| e["event"]["text"] == "holding open").await?;
    assert_eq!(user_turn["session_id"], session);
    let current = rpc(&mut ws, METHOD_SESSION_GET, json!({"session_id":session})).await?;
    assert_eq!(current["session"]["state"], "running");
    h.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn heartbeat_timeout_cancels_running_turn_without_killing_session() -> anyhow::Result<()> {
    let (clock, h, mut ws, session) = fixture("hold_open").await?;
    let mut observer = h.connect().await?;
    initialize_v3(&mut observer, 1).await?;
    let id = create(&mut ws, &session, json!({"at":START+60}), 1).await?;
    clock.send(START + 60)?;
    wait_for_event(&mut observer, |e| e["event"]["text"] == "holding open").await?;
    let pending = rpc(&mut ws, METHOD_HEARTBEAT_HISTORY, id.clone()).await?;
    assert_eq!(pending[0]["outcome"], "pending", "{pending}");
    clock.send(START + 60 + 2 * 60 * 60)?;
    let history = completed_history(&mut ws, id).await?;
    assert_eq!(history[0]["outcome"], "failed", "{history}");
    assert_eq!(history[0]["cancelled_reason"], "timeout", "{history}");
    wait_for_event(&mut observer, |e| e["event"]["state"] == "idle").await?;
    let list = rpc(&mut ws, METHOD_HEARTBEAT_LIST, json!({})).await?;
    assert_eq!(list[0]["runs"], 1);
    rpc(
        &mut ws,
        METHOD_SESSION_PROMPT,
        json!({"session_id":session,"text":"still alive"}),
    )
    .await?;
    wait_for_event(&mut observer, |e| e["event"]["text"] == "holding open").await?;
    h.handle.shutdown().await;
    Ok(())
}
