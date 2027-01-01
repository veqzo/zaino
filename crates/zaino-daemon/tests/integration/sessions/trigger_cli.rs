use super::*;

async fn cli(h: &SessionTestHarness, args: &[&str]) -> anyhow::Result<std::process::Output> {
    let root = h.tmp.path();
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_zaino-daemon"));
    command.kill_on_drop(true).env("ZAINO_HOME", root)
        .env("ZAINO_STORE_DIR", root.join(".zaino"))
        .env("ZAINO_CONFIG_DIR", root.join("config"))
        .env("ZAINO_DATA_DIR", root.join("data"))
        .env("ZAINO_BIND", h.handle.local_addr.to_string())
        .env("TZ","Asia/Tokyo")
        .args(args);
    let output = tokio::time::timeout(WATCHDOG, command.output()).await??;
    for bytes in [&output.stdout,&output.stderr] {
        anyhow::ensure!(!String::from_utf8_lossy(bytes).contains(&h.token),"token disclosed");
    }
    Ok(output)
}

async fn success(h:&SessionTestHarness, args:&[&str])->anyhow::Result<Value>{
    let output=cli(h,args).await?;
    anyhow::ensure!(output.status.success(),"{}",String::from_utf8_lossy(&output.stderr));
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[tokio::test]
async fn heartbeat_cli_replaces_config() -> anyhow::Result<()> {
    let (_clock,h,_ws,session)=heartbeats::fixture("echo").await?;
    let session=session.as_str().context("session")?;
    let item=success(&h,&["heartbeat","create",session,"--cron","* * * * *","--prompt","old"]).await?;
    let id=item["id"].as_str().context("id")?;
    let updated=success(&h,&["heartbeat","update",id,session,"--cron","0 9 * * *","--prompt","new"]).await?;
    assert_eq!(updated["id"],id);
    assert_eq!(updated["config"]["prompt"],"new");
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
        &["pr-watch", "create", session, "owner/repo", "12", "--max-runs", "5"],
    )
    .await?;
    let id = item["id"].as_str().context("id")?;
    let updated = success(
        &h,
        &["pr-watch", "update", id, session, "owner/other", "34", "--max-runs", "8"],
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
