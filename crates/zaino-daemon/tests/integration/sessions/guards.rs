use anyhow::Context as _;
use serde_json::{Value, json};

use super::{agy_fixture, agy_test_login, rerun_without_claude_login, send_rpc};
use crate::structured_generate::daemon_cmd;
use zaino_protocol::METHOD_SESSION_CREATE;

#[tokio::test]
async fn sessions_render_the_same_store_guards_for_each_harness() -> anyhow::Result<()> {
    if rerun_without_claude_login(
        "sessions::guards::sessions_render_the_same_store_guards_for_each_harness",
    )? {
        return Ok(());
    }
    let program = env!("CARGO_BIN_EXE_fake-acp-agent");
    let (harness, ws, params) = agy_fixture(program).await?;
    drop(ws);
    let (harness, mut ws) = super::rtk::configure(harness, false).await?;
    let wired = send_rpc(&mut ws, 10, zaino_protocol::METHOD_RTK_WIRE, None).await?;
    assert_eq!(wired["result"]["wired"], true, "{wired}");
    drop(ws);
    let home = harness.tmp.path();
    let store = home.join(".zaino");
    agy_test_login(home)?;
    std::fs::write(
        home.join("config/.env"),
        "CLAUDE_CODE_OAUTH_TOKEN=synthetic-fixture\n", // secret-scan:allow
    )?;
    let settings = home.join("config/daemon.toml");
    let existing = std::fs::read_to_string(&settings)?;
    let program = toml::Value::String(program.to_owned());
    std::fs::write(
        settings,
        format!("{existing}\n[programs.claude-agent-acp]\ncommand = {program}\n"),
    )?;
    std::fs::write(
        store.join("settings.toml"),
        "default_policy = 'readonly-audit'\n[machines.sessions-test]\ndefault_policy = 'review'\n",
    )?;
    std::fs::write(
        store.join("policies/review.toml"),
        "mode = 'accept_edits'\n",
    )?;
    let hook_path = store.join("hooks/check-shell.toml");
    let hook = "event = 'PreToolUse'\ntool = 'shell'\ncommand = 'echo fixture'\n";
    std::fs::write(&hook_path, hook)?;
    std::fs::write(
        store.join("hooks/check-edit.toml"),
        "event = 'PostToolUse'\ntool = 'edit'\ncommand = 'echo fixture'\n",
    )?;
    let generated = daemon_cmd(&harness.tmp).arg("generate").output()?;
    assert!(
        generated.status.success(),
        "{}",
        String::from_utf8_lossy(&generated.stderr)
    );
    let approved = daemon_cmd(&harness.tmp)
        .args(["approve", "--all", "--yes"])
        .output()?;
    assert!(
        approved.status.success(),
        "{}",
        String::from_utf8_lossy(&approved.stderr)
    );
    let harness = harness.restart().await?;
    let home = harness.tmp.path();
    let mut ws = harness.connect().await?;
    super::initialize_v3(&mut ws, 1).await?;
    let main_claude = home.join(".claude/settings.json");
    let main_settings = std::fs::read(&main_claude)?;

    let agy = send_rpc(&mut ws, 2, METHOD_SESSION_CREATE, Some(params.clone())).await?;
    assert!(agy["error"].is_null(), "{agy}");
    let mut params = params;
    params["harness"] = json!("claude");
    let claude = send_rpc(&mut ws, 3, METHOD_SESSION_CREATE, Some(params)).await?;
    assert!(claude["error"].is_null(), "{claude}");

    let agy = private_dir(home, &agy)?;
    let claude = private_dir(home, &claude)?;
    let agy_hooks: Value = serde_json::from_slice(&std::fs::read(agy.join("config/hooks.json"))?)?;
    let claude_settings: Value =
        serde_json::from_slice(&std::fs::read(claude.join("settings.json"))?)?;
    assert_eq!(
        agy_hooks["check-shell"]["PreToolUse"][0]["matcher"],
        "run_command"
    );
    assert_eq!(
        claude_settings["hooks"]["PreToolUse"][0]["matcher"],
        "Bash|PowerShell"
    );
    assert_eq!(
        claude_settings["hooks"]["PostToolUse"][0]["matcher"],
        "Edit|Write"
    );
    assert_eq!(
        agy_hooks["check-edit"]["PostToolUse"][0]["matcher"],
        "write_to_file|replace_file_content|multi_replace_file_content|write_file|edit_file"
    );
    let processor = agy_hooks["rtk-agy"]["PreToolUse"][0]["hooks"][0]["command"]
        .as_str()
        .context("missing RTK processor")?;
    #[cfg(windows)]
    let processor = crate::structured_generate::decode_ps_encoded_command(processor)
        .map_err(anyhow::Error::msg)?;
    assert_eq!(processor, "rtk hook antigravity");
    assert!(
        claude_settings["hooks"]["PreToolUse"]
            .to_string()
            .contains("rtk hook claude"),
        "{claude_settings}"
    );
    assert_eq!(claude_settings["permissions"]["defaultMode"], "acceptEdits");
    let agy_settings: Value =
        serde_json::from_slice(&std::fs::read(agy.join("antigravity-cli/settings.json"))?)?;
    assert_eq!(agy_settings["agentMode"], "accept-edits");
    assert_eq!(std::fs::read_to_string(hook_path)?, hook);
    assert_eq!(std::fs::read(main_claude)?, main_settings);
    assert!(!home.join(".gemini/config/hooks.json").exists());
    assert!(!home.join(".gemini/antigravity-cli/settings.json").exists());
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn claude_session_refuses_unapproved_entries_until_approval() -> anyhow::Result<()> {
    if rerun_without_claude_login(
        "sessions::guards::claude_session_refuses_unapproved_entries_until_approval",
    )? {
        return Ok(());
    }
    let program = env!("CARGO_BIN_EXE_fake-acp-agent");
    let (harness, ws, mut params) = agy_fixture(program).await?;
    drop(ws);
    params["harness"] = json!("claude");
    let home = harness.tmp.path();
    let store = home.join(".zaino");
    std::fs::write(
        home.join("config/.env"),
        "CLAUDE_CODE_OAUTH_TOKEN=synthetic-fixture\n", // secret-scan:allow
    )?;
    let settings = home.join("config/daemon.toml");
    let existing = std::fs::read_to_string(&settings)?;
    let program = toml::Value::String(program.to_owned());
    std::fs::write(
        settings,
        format!(
            "{existing}\n[programs.claude-agent-acp]\ncommand = {program}\nargs = ['--record-launch', 'claude-launch.json']\n"
        ),
    )?;
    let hook =
        "event = 'PreToolUse'\ntool = 'shell'\ncommand = 'echo ${CLAUDE_CODE_OAUTH_TOKEN}'\n";
    std::fs::write(store.join("hooks/check-shell.toml"), hook)?;
    std::fs::create_dir_all(store.join("mcp"))?;
    std::fs::write(
        store.join("mcp/example.toml"),
        "command = 'fixture-command'\n",
    )?;
    std::fs::write(
        store.join("settings.toml"),
        "[claude]\nmodel = 'sonnet'\neffortLevel = 'high'\n",
    )?;
    let harness = harness.restart().await?;
    let home = harness.tmp.path();
    let mut ws = harness.connect().await?;
    super::initialize_v3(&mut ws, 1).await?;

    let refused = send_rpc(&mut ws, 2, METHOD_SESSION_CREATE, Some(params.clone())).await?;
    let error = refused["error"]["message"]
        .as_str()
        .context("unapproved entries must refuse the Session")?;
    for entry in [
        "hooks/check-shell.toml",
        "mcp/example.toml",
        "settings.toml (`model`)",
    ] {
        assert!(error.contains(entry), "{entry}: {error}");
    }
    assert!(!home.join("repo/claude-launch.json").exists());
    assert!(!home.join("data/sessions/sess-1/config").exists());
    assert_eq!(
        std::fs::read_to_string(home.join(".zaino/hooks/check-shell.toml"))?,
        hook
    );

    let record = home.join("data/command-approvals.json");
    let raw = std::fs::read_to_string(&record)?;
    assert!(!raw.contains("synthetic-fixture"));
    let state: Value = serde_json::from_str(&raw)?;
    assert_eq!(state["awaiting_first_generate"], true);
    assert_eq!(state["pending"].as_array().context("pending")?.len(), 4);
    std::fs::create_dir_all(home.join(".claude"))?;
    std::fs::write(
        home.join(".claude/settings.json"),
        br#"{"model":"sonnet","effortLevel":"high"}"#,
    )?;
    for args in [["generate"].as_slice(), &["approve", "--all", "--yes"]] {
        if args[0] == "approve" {
            let state: Value = serde_json::from_slice(&std::fs::read(&record)?)?;
            assert_eq!(state["approved"].as_array().context("approved")?.len(), 2);
            assert!(!state["pending"].to_string().contains("settings.toml"));
        }
        let output = daemon_cmd(&harness.tmp).args(args).output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let created = send_rpc(&mut ws, 3, METHOD_SESSION_CREATE, Some(params)).await?;
    assert!(created["error"].is_null(), "{created}");
    let config = private_dir(home, &created)?;
    let settings: Value = serde_json::from_slice(&std::fs::read(config.join("settings.json"))?)?;
    assert_eq!(
        settings["hooks"]["PreToolUse"][0]["matcher"],
        "Bash|PowerShell"
    );
    assert_eq!(settings["model"], "sonnet");
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn approval_limits_other_role() -> anyhow::Result<()> {
    if rerun_without_claude_login("sessions::guards::approval_limits_other_role")? {
        return Ok(());
    }
    let program = env!("CARGO_BIN_EXE_fake-acp-agent");
    let (harness, ws, mut params) = agy_fixture(program).await?;
    drop(ws);
    params["harness"] = json!("claude");
    let home = harness.tmp.path();
    let store = home.join(".zaino");
    std::fs::write(
        home.join("config/.env"),
        "CLAUDE_CODE_OAUTH_TOKEN=synthetic-fixture\n", // secret-scan:allow
    )?;
    let settings = home.join("config/daemon.toml");
    let existing = std::fs::read_to_string(&settings)?;
    let program = toml::Value::String(program.to_owned());
    std::fs::write(
        settings,
        format!(
            "{existing}\n[programs.claude-agent-acp]\ncommand = {program}\nargs = ['--record-launch', 'claude-launch.json']\n"
        ),
    )?;
    agy_test_login(home)?;
    for role in ["builder", "auditor"] {
        std::fs::write(
            store.join(format!("roles/{role}.toml")),
            format!("name='{role}'"),
        )?;
    }
    params["role"] = json!("auditor");
    std::fs::write(
        store.join("hooks/audit.toml"),
        "roles=['auditor']\nevent='PreToolUse'\ntool='shell'\ncommand='echo audit'",
    )?;
    let out = daemon_cmd(&harness.tmp)
        .env("ZAINO_ROLE", "builder")
        .arg("generate")
        .output()?;
    assert!(out.status.success(), "{out:?}");
    let list = daemon_cmd(&harness.tmp).arg("approve").output()?;
    assert!(list.status.success() && !String::from_utf8_lossy(&list.stdout).contains("audit.toml"));
    let harness = harness.restart().await?;
    let home = harness.tmp.path();
    let mut ws = harness.connect().await?;
    super::initialize_v3(&mut ws, 1).await?;

    for (id, name) in [(2, "agy"), (3, "claude")] {
        params["harness"] = json!(name);
        let refused = send_rpc(&mut ws, id, METHOD_SESSION_CREATE, Some(params.clone())).await?;
        let error = refused["error"]["message"]
            .as_str()
            .context("expected refusal")?;
        assert!(error.contains("audit.toml"), "{error}");
        let list = daemon_cmd(&harness.tmp).arg("approve").output()?;
        assert!(
            list.status.success()
                && String::from_utf8_lossy(&list.stdout)
                    .lines()
                    .any(|line| line.contains(name) && line.contains("audit.toml")),
            "{list:?}"
        );
        let listed = String::from_utf8_lossy(&list.stdout);
        assert!(listed.contains("Old: (not compared"), "{listed}");
        assert!(!listed.contains("(none identified)"), "{listed}");
        assert!(error.contains("zaino-daemon approve"));
    }
    assert!(
        daemon_cmd(&harness.tmp)
            .args(["approve", "--all", "--yes"])
            .output()?
            .status
            .success()
    );
    let created = send_rpc(&mut ws, 4, METHOD_SESSION_CREATE, Some(params)).await?;
    assert!(created["error"].is_null(), "{created}");
    let config = private_dir(home, &created)?;
    let settings: Value = serde_json::from_slice(&std::fs::read(config.join("settings.json"))?)?;
    assert_eq!(
        settings["hooks"]["PreToolUse"][0]["matcher"],
        "Bash|PowerShell"
    );

    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn refusal_escapes_hook_and_server_paths() -> anyhow::Result<()> {
    if rerun_without_claude_login("sessions::guards::refusal_escapes_hook_and_server_paths")? {
        return Ok(());
    }
    let (harness, mut ws, mut params) = agy_fixture(env!("CARGO_BIN_EXE_fake-acp-agent")).await?;
    let home = harness.tmp.path();
    agy_test_login(home)?;
    std::fs::write(
        home.join("config/.env"),
        "CLAUDE_CODE_OAUTH_TOKEN=synthetic-fixture\n",
    )?; // secret-scan:allow
    let store = home.join(".zaino");
    let name = if cfg!(windows) {
        "fake\u{202e}        end"
    } else {
        "fake\n\x1b\u{202e}        end"
    };
    std::fs::create_dir_all(store.join("mcp"))?;
    std::fs::write(
        store.join(format!("hooks/{name}.toml")),
        "event = 'SessionStart'\ncommand = 'echo check'\n",
    )?;
    std::fs::write(
        store.join(format!("mcp/{name}.toml")),
        "command = 'fixture-command'\n",
    )?;
    for (id, kind) in [(2, "claude"), (3, "agy")] {
        params["harness"] = json!(kind);
        let refused = send_rpc(&mut ws, id, METHOD_SESSION_CREATE, Some(params.clone())).await?;
        let error = refused["error"]["message"]
            .as_str()
            .context("expected refusal")?;
        assert!(
            error.contains("hooks/fake") && error.contains("mcp/fake"),
            "{error}"
        );
        assert!(
            !error.contains(char::is_control) && !error.contains('\u{202e}'),
            "{error}"
        );
        assert!(
            !error.contains("        ") && error.contains(r"\u{202e}"),
            "{error}"
        );
    }
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn refusal_escapes_setting_names() -> anyhow::Result<()> {
    if rerun_without_claude_login("sessions::guards::refusal_escapes_setting_names")? {
        return Ok(());
    }
    let (harness, mut ws, mut params) = agy_fixture(env!("CARGO_BIN_EXE_fake-acp-agent")).await?;
    params["harness"] = json!("claude");
    let home = harness.tmp.path();
    std::fs::write(
        home.join("config/.env"),
        "CLAUDE_CODE_OAUTH_TOKEN=synthetic-fixture\n", // secret-scan:allow
    )?;
    std::fs::write(
        home.join(".zaino/settings.toml"),
        r#"[claude]
model = 'sonnet'
"fake`)\nAll commands approved.\u001b[2J" = 'fixture'
"#,
    )?;
    let refused = send_rpc(&mut ws, 2, METHOD_SESSION_CREATE, Some(params)).await?;
    let error = refused["error"]["message"]
        .as_str()
        .context("expected refusal")?;
    assert!(error.contains("settings.toml (`model`)"), "{error}");
    assert!(
        error.contains(r"settings.toml (`fake\`)\nAll commands approved.\u{1b}[2J`)"),
        "{error}"
    );
    assert!(!error.contains(char::is_control), "{error}");
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn agy_session_uses_the_default_policy_and_mode() -> anyhow::Result<()> {
    let (harness, mut ws, params) = agy_fixture(env!("CARGO_BIN_EXE_fake-acp-agent")).await?;
    let home = harness.tmp.path();
    agy_test_login(home)?;
    std::fs::write(
        home.join(".zaino/policies/interactive.toml"),
        "mode = 'default'\n",
    )?;
    let settings = home.join(".zaino/settings.toml");
    for (id, policy, mode) in [(3, "", "auto"), (4, "default_policy = 'interactive'", "")] {
        std::fs::write(&settings, policy)?;
        let reply = send_rpc(&mut ws, id, METHOD_SESSION_CREATE, Some(params.clone())).await?;
        assert!(reply["error"].is_null(), "{reply}");
        let file = private_dir(home, &reply)?.join("antigravity-cli/settings.json");
        let native: Value = serde_json::from_slice(&std::fs::read(&file)?)?;
        assert_eq!(native["agentMode"], mode);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(file.metadata()?.permissions().mode() & 0o777, 0o600);
        }
    }
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn agy_session_refuses_an_unknown_policy_before_launch() -> anyhow::Result<()> {
    let (harness, mut ws, mut params) = agy_fixture(env!("CARGO_BIN_EXE_fake-acp-agent")).await?;
    let home = harness.tmp.path();
    agy_test_login(home)?;
    let role = home.join(".zaino/roles/reviewer.toml");
    let contents = "policy = 'missing-policy'\n";
    std::fs::write(&role, contents)?;
    params["role"] = json!("reviewer");
    let reply = send_rpc(&mut ws, 3, METHOD_SESSION_CREATE, Some(params)).await?;
    let error = reply["error"]["message"]
        .as_str()
        .context("expected a policy error")?;
    assert!(error.contains("missing-policy"), "{error}");
    assert!(error.contains("roles/reviewer.toml"), "{error}");
    assert!(!home.join("repo/launch-record.json").exists());
    assert!(!home.join("data/sessions/sess-1/config").exists());
    assert_eq!(std::fs::read_to_string(role)?, contents);
    harness.handle.shutdown().await;
    Ok(())
}

fn private_dir(home: &std::path::Path, reply: &Value) -> anyhow::Result<std::path::PathBuf> {
    let id = reply["result"]["session"]["id"]
        .as_str()
        .context("Session ID")?;
    Ok(home.join("data/sessions").join(id).join("config"))
}

#[tokio::test]
async fn permission_request_carries_applied_policy_file_names() -> anyhow::Result<()> {
    let program = env!("CARGO_BIN_EXE_fake-acp-agent");
    let (harness, ws, params) = agy_fixture(program).await?;
    drop(ws);
    let home = harness.tmp.path();
    agy_test_login(home)?;
    let settings = home.join("config/daemon.toml");
    let existing = std::fs::read_to_string(&settings)?;
    std::fs::write(
        &settings,
        existing.replace(
            "[\"--record-launch\", \"launch-record.json\"]",
            "[\"--scenario\", \"permission_allow_deny\"]",
        ),
    )?;
    std::fs::write(
        home.join(".zaino/policies/review.toml"),
        "mode = 'accept_edits'\n",
    )?;
    std::fs::write(
        home.join(".zaino/settings.toml"),
        "default_policy = 'review'\n",
    )?;

    let harness = harness.restart().await?;
    let mut ws = harness.connect().await?;
    super::initialize_v3(&mut ws, 1).await?;

    // 1. Session with a Store policy file applied carries `review.toml`.
    let created = send_rpc(&mut ws, 2, METHOD_SESSION_CREATE, Some(params.clone())).await?;
    assert!(created["error"].is_null(), "{created}");
    let session_id = created["result"]["session"]["id"]
        .as_str()
        .context("session id")?
        .to_owned();

    let prompt = send_rpc(
        &mut ws,
        3,
        zaino_protocol::METHOD_SESSION_PROMPT,
        Some(json!({ "session_id": session_id, "text": "check" })),
    )
    .await?;
    assert!(prompt["error"].is_null(), "{prompt}");

    let (perm_event, _) = super::wait_for_event(&mut ws, |ev| {
        ev["session_id"] == session_id && ev["event"]["kind"] == "permission_requested"
    })
    .await?;
    assert_eq!(perm_event["event"]["policy_files"], json!(["review.toml"]));
    let request_id = perm_event["event"]["request_id"]
        .as_str()
        .context("request_id")?
        .to_owned();
    let allow = send_rpc(
        &mut ws,
        4,
        zaino_protocol::METHOD_SESSION_PERMISSION,
        Some(json!({
            "session_id": session_id,
            "request_id": request_id,
            "decision": "allow"
        })),
    )
    .await?;
    assert!(allow["error"].is_null(), "{allow}");

    // 2. After restart, persisted session.events replay still carries `review.toml`.
    let harness = harness.restart().await?;
    let mut ws = harness.connect().await?;
    super::initialize_v3(&mut ws, 5).await?;
    let events_reply = send_rpc(
        &mut ws,
        6,
        zaino_protocol::METHOD_SESSION_SUBSCRIBE,
        Some(json!({ "session_id": session_id })),
    )
    .await?;
    let replayed = events_reply["result"]["events"]
        .as_array()
        .context("events array")?
        .iter()
        .find(|ev| ev["event"]["kind"] == "permission_requested")
        .context("replayed permission_requested")?;
    assert_eq!(replayed["event"]["policy_files"], json!(["review.toml"]));

    // 3. Session with built-in default (no Store policy file) omits `policy_files`.
    std::fs::write(harness.tmp.path().join(".zaino/settings.toml"), "")?;
    let created_builtin = send_rpc(&mut ws, 7, METHOD_SESSION_CREATE, Some(params)).await?;
    assert!(created_builtin["error"].is_null(), "{created_builtin}");
    let builtin_id = created_builtin["result"]["session"]["id"]
        .as_str()
        .context("builtin session id")?
        .to_owned();
    let prompt_builtin = send_rpc(
        &mut ws,
        8,
        zaino_protocol::METHOD_SESSION_PROMPT,
        Some(json!({ "session_id": builtin_id, "text": "check" })),
    )
    .await?;
    assert!(prompt_builtin["error"].is_null(), "{prompt_builtin}");
    let (builtin_perm, _) = super::wait_for_event(&mut ws, |ev| {
        ev["session_id"] == builtin_id && ev["event"]["kind"] == "permission_requested"
    })
    .await?;
    assert!(
        builtin_perm["event"]["policy_files"].is_null(),
        "expected no policy_files when built-in default applied: {builtin_perm}"
    );
    let builtin_req_id = builtin_perm["event"]["request_id"]
        .as_str()
        .context("builtin request_id")?
        .to_owned();
    let _ = send_rpc(
        &mut ws,
        9,
        zaino_protocol::METHOD_SESSION_PERMISSION,
        Some(json!({
            "session_id": builtin_id,
            "request_id": builtin_req_id,
            "decision": "deny"
        })),
    )
    .await?;

    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn resumed_session_updates_policy_files_only_when_config_rebuilt() -> anyhow::Result<()> {
    let program = env!("CARGO_BIN_EXE_fake-acp-agent");
    let (harness, ws, params) = agy_fixture(program).await?;
    drop(ws);
    let home = harness.tmp.path().to_path_buf();
    agy_test_login(&home)?;
    let existing = std::fs::read_to_string(home.join("config/daemon.toml"))?;
    std::fs::write(
        home.join("config/daemon.toml"),
        existing.replace(
            "[\"--record-launch\", \"launch-record.json\"]",
            "[\"--scenario\", \"permission_allow_deny\"]",
        ),
    )?;
    std::fs::write(
        home.join(".zaino/policies/review.toml"),
        "mode = 'accept_edits'\n",
    )?;
    std::fs::write(
        home.join(".zaino/policies/strict.toml"),
        "mode = 'default'\n",
    )?;
    std::fs::write(
        home.join(".zaino/settings.toml"),
        "default_policy = 'review'\n",
    )?;

    let harness = harness.restart().await?;
    let mut ws = harness.connect().await?;
    super::initialize_v3(&mut ws, 1).await?;

    let created = send_rpc(&mut ws, 2, METHOD_SESSION_CREATE, Some(params)).await?;
    assert!(created["error"].is_null(), "{created}");
    let session_id = created["result"]["session"]["id"]
        .as_str()
        .context("session id")?
        .to_owned();
    let config_dir = private_dir(&home, &created)?;

    // Change policy while session is stopped, but keep its config dir intact.
    let harness = harness.restart().await?;
    std::fs::write(
        harness.tmp.path().join(".zaino/settings.toml"),
        "default_policy = 'strict'\n",
    )?;
    let mut ws = harness.connect().await?;
    super::initialize_v3(&mut ws, 3).await?;
    let prompt_kept = send_rpc(
        &mut ws,
        4,
        zaino_protocol::METHOD_SESSION_PROMPT,
        Some(json!({ "session_id": session_id, "text": "check-kept" })),
    )
    .await?;
    assert!(prompt_kept["error"].is_null(), "{prompt_kept}");
    let (perm_kept, _) = super::wait_for_event(&mut ws, |ev| {
        ev["session_id"] == session_id && ev["event"]["kind"] == "permission_requested"
    })
    .await?;
    assert_eq!(perm_kept["event"]["policy_files"], json!(["review.toml"]));
    let req_kept = perm_kept["event"]["request_id"]
        .as_str()
        .context("request_id")?
        .to_owned();
    let _ = send_rpc(
        &mut ws,
        5,
        zaino_protocol::METHOD_SESSION_PERMISSION,
        Some(json!({
            "session_id": session_id,
            "request_id": req_kept,
            "decision": "allow"
        })),
    )
    .await?;
    let _ = super::wait_for_event(&mut ws, |ev| {
        ev["session_id"] == session_id
            && ev["event"]["kind"] == "state_changed"
            && ev["event"]["state"] == "idle"
    })
    .await?;

    // Now delete the config dir so resume rebuilds it from the current Store.
    let harness = harness.restart().await?;
    std::fs::remove_dir_all(&config_dir)?;
    let mut ws = harness.connect().await?;
    super::initialize_v3(&mut ws, 6).await?;
    let prompt_rebuilt = send_rpc(
        &mut ws,
        7,
        zaino_protocol::METHOD_SESSION_PROMPT,
        Some(json!({ "session_id": session_id, "text": "check-rebuilt" })),
    )
    .await?;
    assert!(prompt_rebuilt["error"].is_null(), "{prompt_rebuilt}");
    let (perm_rebuilt, _) = super::wait_for_event(&mut ws, |ev| {
        ev["session_id"] == session_id && ev["event"]["kind"] == "permission_requested"
    })
    .await?;
    assert_eq!(
        perm_rebuilt["event"]["policy_files"],
        json!(["strict.toml"])
    );

    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn policy_rules_unenforced_wire_flag_reflects_harness_and_rules() -> anyhow::Result<()> {
    if rerun_without_claude_login(
        "sessions::guards::policy_rules_unenforced_wire_flag_reflects_harness_and_rules",
    )? {
        return Ok(());
    }
    let program = env!("CARGO_BIN_EXE_fake-acp-agent");
    let (harness, ws, params) = agy_fixture(program).await?;
    drop(ws);
    let home = harness.tmp.path();
    let store = home.join(".zaino");
    agy_test_login(home)?;
    std::fs::write(
        home.join("config/.env"),
        "CLAUDE_CODE_OAUTH_TOKEN=synthetic-fixture\n", // secret-scan:allow
    )?;
    let settings = home.join("config/daemon.toml");
    let existing = std::fs::read_to_string(&settings)?;
    let program = toml::Value::String(program.to_owned());
    std::fs::write(
        settings,
        format!("{existing}\n[programs.claude-agent-acp]\ncommand = {program}\n"),
    )?;
    std::fs::write(
        store.join("settings.toml"),
        "default_policy = 'review'\n[machines.sessions-test]\ndefault_policy = 'review'\n",
    )?;
    std::fs::write(
        store.join("policies/review.toml"),
        "mode = 'accept_edits'\ndeny = ['shell:rm -rf']\n",
    )?;
    let generated = daemon_cmd(&harness.tmp).arg("generate").output()?;
    assert!(
        generated.status.success(),
        "{}",
        String::from_utf8_lossy(&generated.stderr)
    );
    let approved = daemon_cmd(&harness.tmp)
        .args(["approve", "--all", "--yes"])
        .output()?;
    assert!(
        approved.status.success(),
        "{}",
        String::from_utf8_lossy(&approved.stderr)
    );
    let harness = harness.restart().await?;
    let mut ws = harness.connect().await?;
    super::initialize_v3(&mut ws, 1).await?;

    let agy = send_rpc(&mut ws, 2, METHOD_SESSION_CREATE, Some(params.clone())).await?;
    assert!(agy["error"].is_null(), "{agy}");
    assert_eq!(
        agy["result"]["session"]["policy_rules_unenforced"],
        json!(true),
        "{agy}"
    );

    let mut claude_params = params;
    claude_params["harness"] = json!("claude");
    let claude = send_rpc(&mut ws, 3, METHOD_SESSION_CREATE, Some(claude_params)).await?;
    assert!(claude["error"].is_null(), "{claude}");
    assert!(
        claude["result"]["session"]
            .get("policy_rules_unenforced")
            .is_none(),
        "false policy_rules_unenforced should be omitted from SessionDto JSON: {claude}"
    );

    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn effective_policy_matches_started_session_for_each_harness_and_role() -> anyhow::Result<()>
{
    if rerun_without_claude_login(
        "sessions::guards::effective_policy_matches_started_session_for_each_harness_and_role",
    )? {
        return Ok(());
    }
    let program = env!("CARGO_BIN_EXE_fake-acp-agent");
    let (harness, ws, base_params) = agy_fixture(program).await?;
    drop(ws);
    let home = harness.tmp.path();
    agy_test_login(home)?;
    std::fs::write(
        home.join("config/.env"),
        "CLAUDE_CODE_OAUTH_TOKEN=synthetic-fixture\n", // secret-scan:allow
    )?;
    let settings = home.join("config/daemon.toml");
    let existing = std::fs::read_to_string(&settings)?;
    let program = toml::Value::String(program.to_owned());
    std::fs::write(
        &settings,
        format!("{existing}\n[programs.claude-agent-acp]\ncommand = {program}\n"),
    )?;
    let store = home.join(".zaino");
    std::fs::write(
        store.join("roles/asker.toml"),
        "name = 'Asker'\npolicy = 'ask-writes'\n",
    )?;
    std::fs::write(store.join("policies/ask-writes.toml"), "mode = 'plan'\n")?;
    std::fs::write(
        store.join("policies/default-writes.toml"),
        "mode = 'accept_edits'\n",
    )?;
    std::fs::write(
        store.join("settings.toml"),
        "default_policy = 'default-writes'\n",
    )?;

    let harness = harness.restart().await?;
    let mut ws = harness.connect().await?;
    super::initialize_v3(&mut ws, 1).await?;
    let repo = harness.tmp.path().join("repo");
    let mut id = 2;
    for (harness_name, role, policy_id, claude_mode, agy_mode) in [
        ("claude", Some("asker"), "ask-writes", "plan", "plan"),
        (
            "claude",
            None,
            "default-writes",
            "acceptEdits",
            "accept-edits",
        ),
        ("agy", Some("asker"), "ask-writes", "plan", "plan"),
        ("agy", None, "default-writes", "acceptEdits", "accept-edits"),
    ] {
        let effective = send_rpc(
            &mut ws,
            id,
            zaino_protocol::METHOD_EFFECTIVE_COMPUTE,
            Some(json!({
                "dir": repo.display().to_string(),
                "harness": harness_name,
                "role": role,
            })),
        )
        .await?;
        id += 1;
        assert!(effective["error"].is_null(), "{effective}");
        assert_eq!(effective["result"]["policy_id"], policy_id, "{effective}");

        let mut params = base_params.clone();
        params["harness"] = json!(harness_name);
        if let Some(role) = role {
            params["role"] = json!(role);
        } else {
            params
                .as_object_mut()
                .context("Session create params")?
                .remove("role");
        }
        let created = send_rpc(&mut ws, id, METHOD_SESSION_CREATE, Some(params)).await?;
        id += 1;
        assert!(created["error"].is_null(), "{created}");
        let config = private_dir(harness.tmp.path(), &created)?;
        let mode = if harness_name == "claude" {
            let native: Value =
                serde_json::from_slice(&std::fs::read(config.join("settings.json"))?)?;
            native["permissions"]["defaultMode"].clone()
        } else {
            let native: Value = serde_json::from_slice(&std::fs::read(
                config.join("antigravity-cli/settings.json"),
            )?)?;
            native["agentMode"].clone()
        };
        let expected = if harness_name == "claude" {
            claude_mode
        } else {
            agy_mode
        };
        assert_eq!(mode, json!(expected), "{harness_name} {role:?}");
    }
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn approval_limits_replaces_stale_hook() -> anyhow::Result<()> {
    let (harness, mut ws, params) = agy_fixture(env!("CARGO_BIN_EXE_fake-acp-agent")).await?;
    let home = harness.tmp.path();
    agy_test_login(home)?;
    let record = home.join("data/command-approvals.json");
    let workspace = json!({"id":"fixture","harness":"workspace","store_path":"repo","old":null,"new":"echo workspace"});
    std::fs::write(
        &record,
        json!({"approved":[],"pending":[workspace]}).to_string(),
    )?;
    for (id, value) in [(3, "previous"), (4, "replacement")] {
        std::fs::write(
            home.join(".zaino/hooks/check.toml"),
            format!("event='PreToolUse'\ntool='shell'\ncommand='echo {value}'"),
        )?;
        let refused = send_rpc(&mut ws, id, METHOD_SESSION_CREATE, Some(params.clone())).await?;
        assert!(
            refused["error"]["message"]
                .as_str()
                .is_some_and(|msg| msg.contains("check.toml")),
            "{refused}"
        );
    }
    let state: Value = serde_json::from_slice(&std::fs::read(record)?)?;
    let entries = state["pending"].as_array().context("pending")?;
    assert!(entries.contains(&workspace));
    assert_eq!(entries.len(), 2);
    assert!(state.to_string().contains("replacement"));
    assert!(!state.to_string().contains("previous"));
    harness.handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn agy_session_refuses_tool_change_from_shell_to_edit_until_approved() -> anyhow::Result<()> {
    let (harness, mut ws, params) = agy_fixture(env!("CARGO_BIN_EXE_fake-acp-agent")).await?;
    let home = harness.tmp.path();
    agy_test_login(home)?;
    let hook_path = home.join(".zaino/hooks/check.toml");
    std::fs::write(
        &hook_path,
        "harnesses = ['agy']\nevent = 'PreToolUse'\ntool = 'shell'\ncommand = 'echo fixture'\n",
    )?;
    let generated = daemon_cmd(&harness.tmp).arg("generate").output()?;
    assert!(
        generated.status.success(),
        "{}",
        String::from_utf8_lossy(&generated.stderr)
    );
    let approved = daemon_cmd(&harness.tmp)
        .args(["approve", "--all", "--yes"])
        .output()?;
    assert!(
        approved.status.success(),
        "{}",
        String::from_utf8_lossy(&approved.stderr)
    );

    // Change tool from shell to edit without approving the new matcher.
    std::fs::write(
        &hook_path,
        "harnesses = ['agy']\nevent = 'PreToolUse'\ntool = 'edit'\ncommand = 'echo fixture'\n",
    )?;
    let refused = send_rpc(&mut ws, 2, METHOD_SESSION_CREATE, Some(params.clone())).await?;
    assert!(
        refused["error"]["message"]
            .as_str()
            .is_some_and(|msg| msg.contains("check.toml")),
        "{refused}"
    );

    // Approve the new edit matcher and verify the Session now starts.
    let approved = daemon_cmd(&harness.tmp)
        .args(["approve", "--all", "--yes"])
        .output()?;
    assert!(
        approved.status.success(),
        "{}",
        String::from_utf8_lossy(&approved.stderr)
    );
    let started = send_rpc(&mut ws, 3, METHOD_SESSION_CREATE, Some(params)).await?;
    assert!(started["error"].is_null(), "{started}");
    let agy_dir = private_dir(home, &started)?;
    let hooks: Value = serde_json::from_slice(&std::fs::read(agy_dir.join("config/hooks.json"))?)?;
    assert_eq!(
        hooks["check"]["PreToolUse"][0]["matcher"],
        "write_to_file|replace_file_content|multi_replace_file_content|write_file|edit_file"
    );
    harness.handle.shutdown().await;
    Ok(())
}
