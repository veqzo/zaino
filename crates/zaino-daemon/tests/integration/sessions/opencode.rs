use super::codex::{configure_fake_program, read_rpc_records, write_file};
use super::{SessionTestHarness, init_git_repo, initialize_v3, send_rpc};
use crate::structured_generate::daemon_cmd;
use anyhow::Context as _;
use serde_json::json;
use zaino_protocol::{METHOD_SESSION_CREATE, METHOD_SESSION_PROMPT, METHOD_WORKSPACE_ADD};

#[tokio::test]
async fn opencode_retry_is_visible_and_turn_continues() -> anyhow::Result<()> {
    let test = SessionTestHarness::start().await?;
    let repo = test.tmp.path().join("repo");
    init_git_repo(&repo)?;
    let updates = test.tmp.path().join("updates.json");
    write_file(
        &updates,
        r#"[{"_meta":{"opencode/retry":{"error":{"status":429}}}}]"#,
    )?;
    configure_fake_program(
        test.tmp.path(),
        "opencode",
        &["--turn-updates".into(), updates.display().to_string()],
    )?;
    let test = test.restart().await?;
    let mut ws = test.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let added = send_rpc(&mut ws, 2, METHOD_WORKSPACE_ADD, Some(json!({"path":repo}))).await?;
    let created = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_CREATE,
        Some(json!({
            "workspace_id": added["result"]["workspace"]["id"], "harness":"opencode"
        })),
    )
    .await?;
    assert!(created["error"].is_null(), "{created}");
    let mut observer = test.connect().await?;
    initialize_v3(&mut observer, 1).await?;
    let prompted = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_PROMPT,
        Some(json!({
            "session_id":created["result"]["session"]["id"], "text":"provider_retry"
        })),
    )
    .await?;
    assert!(prompted["error"].is_null(), "{prompted}");
    let (_, events) =
        super::wait_for_event(&mut observer, |ev| ev["event"]["kind"] == "turn_completed").await?;
    let messages: Vec<_> = events
        .iter()
        .filter(|ev| ev["event"]["kind"] == "agent_message_chunk")
        .filter_map(|ev| ev["event"]["text"].as_str())
        .collect();
    assert_eq!(messages, ["Retrying…\n", "echo:provider_retry"]);
    let usage = send_rpc(&mut ws, 5, "usage.get", None).await?;
    assert_eq!(
        usage["result"]["harnesses"]["opencode"]["status"],
        "limited"
    );
    Ok(())
}

/// Reruns `test` in a child process that has synthetic `OpenCode` overrides, because
/// the in-process Daemon passes its own environment to the agent.
fn rerun_with_config_overrides(test: &str) -> anyhow::Result<bool> {
    const OVERRIDES: [&str; 2] = ["OPENCODE_CONFIG_CONTENT", "OPENCODE_PERMISSION"];
    const SYNTHETIC: &str = "synthetic-fixture";
    if OVERRIDES
        .iter()
        .all(|key| std::env::var_os(key).is_some_and(|value| value == SYNTHETIC))
    {
        return Ok(false);
    }
    let status = std::process::Command::new(std::env::current_exe()?)
        .args(["--exact", test])
        .envs(OVERRIDES.map(|key| (key, SYNTHETIC)))
        .status()?;
    anyhow::ensure!(status.success(), "OpenCode override test failed");
    Ok(true)
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "Linear OpenCode approval and launch scenario; splitting breaks the sequential flow"
)]
async fn opencode_unapproved_role_mcp_refuses_start_records_pending_and_runs_after_approval()
-> anyhow::Result<()> {
    if rerun_with_config_overrides(
        "sessions::opencode::opencode_unapproved_role_mcp_refuses_start_records_pending_and_runs_after_approval",
    )? {
        return Ok(());
    }
    let test = SessionTestHarness::start().await?;
    let home = test.tmp.path().to_path_buf();
    let store = home.join(".zaino");
    let launch_record = home.join("launch.json");
    let rpc_record = home.join("rpc.jsonl");
    let secret = "sk-synth-opencode-approval-414"; // secret-scan:allow

    write_file(
        &home.join("config/.env"),
        &format!("SYNTH_OPENCODE_MCP_KEY={secret}\n"),
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(
            home.join("config/.env"),
            std::fs::Permissions::from_mode(0o600),
        )?;
    }
    write_file(&home.join(".config/opencode/AGENTS.md"), "shared agents\n")?;
    write_file(
        &store.join("roles/reviewer.toml"),
        "name = \"Reviewer\"\ninstructions = \"OpenCode reviewer instructions.\"\n",
    )?;
    write_file(
        &store.join("mcp/role-api.toml"),
        "roles = [\"reviewer\"]\ntransport = \"http\"\nurl = \"http://127.0.0.1:19999/mcp\"\nheaders = { Authorization = \"Bearer ${SYNTH_OPENCODE_MCP_KEY}\" }\n",
    )?;
    write_file(
        &store.join("settings.toml"),
        "[opencode]\nmodel = \"mock/one\"\n",
    )?;
    configure_fake_program(
        &home,
        "opencode",
        &[
            "--record-launch".to_owned(),
            launch_record.display().to_string(),
            "--record-rpc".to_owned(),
            rpc_record.display().to_string(),
        ],
    )?;
    let test = test.restart().await?;
    let repo = home.join("repo");
    init_git_repo(&repo)?;
    let mut ws = test.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let added = send_rpc(
        &mut ws,
        2,
        METHOD_WORKSPACE_ADD,
        Some(json!({"path": repo})),
    )
    .await?;
    let workspace_id = added["result"]["workspace"]["id"]
        .as_str()
        .context("workspace id")?
        .to_owned();

    let refused = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_CREATE,
        Some(json!({
            "workspace_id": workspace_id,
            "harness": "opencode",
            "role": "reviewer",
        })),
    )
    .await?;
    assert!(
        refused["error"].is_object(),
        "unapproved Role MCP server must refuse Session start: {refused}"
    );
    let err_msg = refused["error"]["message"].as_str().unwrap_or_default();
    assert!(
        err_msg.contains("approval") || err_msg.contains("approve"),
        "expected approval error message, got: {err_msg}"
    );
    assert!(
        !launch_record.exists(),
        "agent process must not start when Role MCP server is unapproved"
    );
    let approvals_path = test.tmp.path().join("data/command-approvals.json");
    let approvals_raw = std::fs::read_to_string(&approvals_path)
        .with_context(|| format!("expected pending approvals at {}", approvals_path.display()))?;
    assert!(
        approvals_raw.contains("role-api.toml"),
        "expected pending approval for role-api.toml: {approvals_raw}"
    );

    assert!(approvals_raw.contains("settings.toml"));
    let approved = daemon_cmd(&test.tmp)
        .args(["approve", "--all", "--yes"])
        .output()?;
    assert!(
        approved.status.success(),
        "{}",
        String::from_utf8_lossy(&approved.stderr)
    );

    let created = send_rpc(
        &mut ws,
        4,
        METHOD_SESSION_CREATE,
        Some(json!({
            "workspace_id": workspace_id,
            "harness": "opencode",
            "role": "reviewer",
        })),
    )
    .await?;
    assert!(
        created["error"].is_null(),
        "Session create should succeed after approval: {created}"
    );
    let session_id = created["result"]["session"]["id"]
        .as_str()
        .context("session id")?
        .to_owned();
    let dir = home.join("data/sessions").join(&session_id);
    let cfg = dir.join("config/cfg");
    let file = cfg.join("opencode.json");
    assert!(std::fs::read_to_string(&file)?.contains(secret));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(file.metadata()?.permissions().mode() & 0o777, 0o600);
    }
    assert!(!std::fs::read_to_string(dir.join("meta.json"))?.contains(secret));
    assert!(std::fs::read_to_string(cfg.join("AGENTS.md"))?.contains("reviewer instructions"));
    write_file(
        &store.join("roles/reviewer.toml"),
        "name = \"Reviewer\"\ninstructions = \"Changed Role\"\n",
    )?;
    let original_launch = std::fs::read_to_string(&launch_record)?;
    std::fs::remove_file(&launch_record)?;
    write_file(
        &store.join("settings.toml"),
        "[opencode]\nmodel = \"mock/two\"\n",
    )?;
    drop(ws);

    let test = test.restart().await?;
    let mut ws = test.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let denied = send_rpc(
        &mut ws,
        2,
        METHOD_SESSION_PROMPT,
        Some(json!({"session_id":session_id,"text":"blocked"})),
    )
    .await?;
    assert!(
        denied["error"]["message"]
            .as_str()
            .is_some_and(|s| s.contains("approval")),
        "{denied}"
    );
    assert!(!launch_record.exists());
    assert!(std::fs::read_to_string(cfg.join("AGENTS.md"))?.contains("reviewer instructions"));
    let approved = daemon_cmd(&test.tmp)
        .args(["approve", "--all", "--yes"])
        .output()?;
    assert!(approved.status.success());
    let prompted = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_PROMPT,
        Some(json!({
            "session_id": session_id,
            "text": "after restart",
        })),
    )
    .await?;
    assert!(
        prompted["error"].is_null(),
        "resume prompt failed: {prompted}"
    );

    assert!(std::fs::read_to_string(cfg.join("AGENTS.md"))?.contains("Changed Role"));
    let launch = std::fs::read_to_string(launch_record)?;
    assert_eq!(launch, original_launch);
    assert!(std::fs::read_to_string(file)?.contains("mock/two"));
    assert!(!launch.contains("OPENCODE_CONFIG_CONTENT") && !launch.contains("OPENCODE_PERMISSION"));
    assert!(
        read_rpc_records(&rpc_record)?
            .iter()
            .any(|r| r["method"] == "session/load")
    );
    assert_eq!(
        std::fs::read_to_string(home.join(".config/opencode/AGENTS.md"))?,
        "shared agents\n"
    );
    Ok(())
}
