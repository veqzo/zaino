//! Daemon integration tests for Codex Sessions (#411) and Claude/agy wire compatibility.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use serde_json::{Value, json};
use zaino_protocol::{METHOD_SESSION_CREATE, METHOD_SESSION_PROMPT, METHOD_WORKSPACE_ADD};

use super::{
    SessionTestHarness, agy_fixture, agy_test_login, init_git_repo, initialize_v3,
    rerun_without_claude_login, send_rpc,
};
use crate::structured_generate::daemon_cmd;

pub(super) fn write_file(path: &Path, content: &str) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, content)?;
    Ok(())
}

pub(super) fn configure_fake_program(
    home: &Path,
    program_key: &str,
    extra_args: &[String],
) -> anyhow::Result<()> {
    let settings_path = home.join("config/daemon.toml");
    let existing = std::fs::read_to_string(&settings_path)?;
    let mut entry = toml::map::Map::new();
    entry.insert(
        "command".to_owned(),
        toml::Value::String(env!("CARGO_BIN_EXE_fake-acp-agent").to_owned()),
    );
    entry.insert(
        "args".to_owned(),
        toml::Value::Array(
            extra_args
                .iter()
                .cloned()
                .map(toml::Value::String)
                .collect(),
        ),
    );
    let mut programs = toml::map::Map::new();
    programs.insert(program_key.to_owned(), toml::Value::Table(entry));
    let mut table = toml::map::Map::new();
    table.insert("programs".to_owned(), toml::Value::Table(programs));
    let rendered = toml::to_string(&toml::Value::Table(table))?;
    std::fs::write(&settings_path, format!("{existing}\n{rendered}"))?;
    Ok(())
}

pub(super) fn read_rpc_records(path: &Path) -> anyhow::Result<Vec<Value>> {
    let raw = std::fs::read_to_string(path)?;
    let mut out = Vec::new();
    for line in raw.lines().filter(|line| !line.trim().is_empty()) {
        out.push(serde_json::from_str(line)?);
    }
    Ok(out)
}

fn snapshot_dir(root: &Path) -> anyhow::Result<BTreeMap<PathBuf, Vec<u8>>> {
    let mut map = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let rel = path.strip_prefix(root)?.to_path_buf();
                map.insert(rel, std::fs::read(&path)?);
            }
        }
    }
    Ok(map)
}

fn assert_dir_contains_no_text(root: &Path, needle: &str) -> anyhow::Result<()> {
    if !root.exists() {
        return Ok(());
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(text) = std::fs::read_to_string(&path) {
                assert!(
                    !text.contains(needle),
                    "secret value leaked into {}",
                    path.display()
                );
            }
        }
    }
    Ok(())
}

const LOGIN_OVERRIDES: [&str; 10] = [
    "OPENAI_API_KEY",
    "CODEX_API_KEY",
    "CODEX_ACCESS_TOKEN",
    "OPENAI_BASE_URL",
    "CODEX_REFRESH_TOKEN_URL_OVERRIDE",
    "CODEX_REVOKE_TOKEN_URL_OVERRIDE",
    "CODEX_AUTHAPI_BASE_URL",
    "OPENAI_IDENTITY_TOKEN_FILE",
    "OPENAI_FEDERATION_RULE_ID",
    "OPENAI_IDENTITY_TOKEN_SOURCE",
];

/// Reruns `test` in a child process that has synthetic Codex login overrides, because
/// the in-process Daemon passes its own environment to the agent.
fn rerun_with_codex_login_overrides(test: &str) -> anyhow::Result<bool> {
    const SYNTHETIC: &str = "synthetic-fixture";
    if LOGIN_OVERRIDES
        .iter()
        .all(|key| std::env::var_os(key).is_some_and(|value| value == SYNTHETIC))
    {
        return Ok(false);
    }
    let status = std::process::Command::new(std::env::current_exe()?)
        .args(["--exact", test])
        .envs(LOGIN_OVERRIDES.map(|key| (key, SYNTHETIC)))
        .status()?;
    anyhow::ensure!(status.success(), "Codex login override test failed");
    Ok(true)
}

#[tokio::test]
async fn codex_resume_reports_new_role_policy() -> anyhow::Result<()> {
    let test = SessionTestHarness::start().await?;
    let home = test.tmp.path().to_path_buf();
    let store = home.join(".zaino");
    let role = store.join("roles/reviewer.toml");
    write_file(&role, "name = 'Reviewer'\n")?;
    configure_fake_program(&home, "codex-acp", &[])?;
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

    let created = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_CREATE,
        Some(json!({
            "workspace_id": added["result"]["workspace"]["id"], "harness":"codex","role":"reviewer"
        })),
    )
    .await?;
    let session = &created["result"]["session"];
    let session_id = session["id"].as_str().context("session id")?;
    assert!(session.get("policy_rules_unenforced").is_none());
    write_file(
        &store.join("policies/review.toml"),
        "mode = 'accept_edits'\ndeny = ['shell:rm -rf']\n",
    )?;
    write_file(&role, "name = 'Reviewer'\npolicy = 'review'\n")?;
    drop(ws);

    let test = test.restart().await?;
    let mut ws = test.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let prompted = send_rpc(
        &mut ws,
        2,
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

    let got = send_rpc(
        &mut ws,
        3,
        zaino_protocol::METHOD_SESSION_GET,
        Some(json!({"session_id":session_id})),
    )
    .await?;
    assert_eq!(
        got["result"]["session"]["policy_rules_unenforced"], true,
        "{got}"
    );
    Ok(())
}

#[tokio::test]
async fn codex_unapproved_role_mcp_refuses_start_records_pending_and_runs_after_approval()
-> anyhow::Result<()> {
    let test = SessionTestHarness::start().await?;
    let home = test.tmp.path().to_path_buf();
    let store = home.join(".zaino");
    let launch_record = home.join("launch.json");
    let rpc_record = home.join("rpc.jsonl");
    let secret = "sk-synth-codex-approval-411"; // secret-scan:allow

    write_file(
        &home.join("config/.env"),
        &format!("SYNTH_CODEX_MCP_KEY={secret}\n"),
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(
            home.join("config/.env"),
            std::fs::Permissions::from_mode(0o600),
        )?;
    }
    write_file(&home.join(".codex/AGENTS.md"), "shared agents\n")?;
    write_file(
        &store.join("roles/reviewer.toml"),
        "name = \"Reviewer\"\ninstructions = \"Codex reviewer instructions.\"\n",
    )?;
    write_file(
        &store.join("mcp/role-api.toml"),
        "roles = [\"reviewer\"]\ntransport = \"http\"\nurl = \"http://127.0.0.1:19999/mcp\"\nheaders = { Authorization = \"Bearer ${SYNTH_CODEX_MCP_KEY}\" }\n",
    )?;
    configure_fake_program(
        &home,
        "codex-acp",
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
            "harness": "codex",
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
            "harness": "codex",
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
    drop(ws);

    let test = test.restart().await?;
    let mut ws = test.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let prompted = send_rpc(
        &mut ws,
        2,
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

    let records = read_rpc_records(&rpc_record)?;
    let new_req = records
        .iter()
        .find(|r| r["method"] == "session/new")
        .context("missing session/new record")?;
    let load_req = records
        .iter()
        .find(|r| r["method"] == "session/load")
        .context("missing session/load record")?;
    for req in [new_req, load_req] {
        let servers = req["params"]["mcpServers"]
            .as_array()
            .context("mcpServers array")?;
        assert!(
            servers.iter().any(|s| s["name"] == "role-api"),
            "expected approved role-api server in {req}"
        );
    }
    Ok(())
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "Linear Codex daemon launch and secret-redaction scenario (151/150 lines)"
)]
async fn codex_daemon_passes_system_prompt_and_mcp_strips_api_keys_keeps_home_unchanged_and_hides_secret()
-> anyhow::Result<()> {
    if rerun_with_codex_login_overrides(
        "sessions::codex::codex_daemon_passes_system_prompt_and_mcp_strips_api_keys_keeps_home_unchanged_and_hides_secret",
    )? {
        return Ok(());
    }
    let test = SessionTestHarness::start().await?;
    let home = test.tmp.path().to_path_buf();
    let store = home.join(".zaino");
    let codex_home = home.join(".codex");
    let launch_record = home.join("launch.json");
    let rpc_record = home.join("rpc.jsonl");
    let secret = "sk-synth-codex-daemon-secret-411"; // secret-scan:allow

    write_file(
        &home.join("config/.env"),
        &format!("SYNTH_CODEX_DAEMON_SECRET={secret}\n"),
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(
            home.join("config/.env"),
            std::fs::Permissions::from_mode(0o600),
        )?;
    }
    write_file(&codex_home.join("AGENTS.md"), "shared codex agents\n")?;
    write_file(
        &codex_home.join("config.toml"),
        "chatgpt_base_url = 'https://session.invalid'\n[mcp_servers.foreign]\ncommand = \"echo\"\nargs = [\"off\"]\n",
    )?;
    let before = snapshot_dir(&codex_home)?;

    write_file(
        &store.join("roles/reviewer.toml"),
        "name = \"Reviewer\"\ninstructions = \"Role text for Codex 411.\"\n",
    )?;
    write_file(
        &store.join("mcp/role-api.toml"),
        "roles = [\"reviewer\"]\ntransport = \"http\"\nurl = \"http://127.0.0.1:19998/mcp\"\nheaders = { Authorization = \"Bearer ${SYNTH_CODEX_DAEMON_SECRET}\" }\n",
    )?;
    configure_fake_program(
        &home,
        "codex-acp",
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

    // First attempt records the pending approval for the Role-only MCP server.
    let refused = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_CREATE,
        Some(json!({
            "workspace_id": workspace_id,
            "harness": "codex",
            "role": "reviewer",
        })),
    )
    .await?;
    assert!(refused["error"].is_object(), "{refused}");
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
            "harness": "codex",
            "role": "reviewer",
        })),
    )
    .await?;
    assert!(created["error"].is_null(), "{created}");
    let session_id = created["result"]["session"]["id"]
        .as_str()
        .context("session id")?
        .to_owned();
    assert_eq!(snapshot_dir(&codex_home)?, before);

    drop(ws);
    let test = test.restart().await?;
    let mut ws = test.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let prompted = send_rpc(
        &mut ws,
        2,
        METHOD_SESSION_PROMPT,
        Some(json!({
            "session_id": session_id,
            "text": "hello",
        })),
    )
    .await?;
    assert!(prompted["error"].is_null(), "{prompted}");
    assert_eq!(snapshot_dir(&codex_home)?, before);

    let launch: Value = serde_json::from_slice(&std::fs::read(&launch_record)?)?;
    let env_names: Vec<&str> = launch["env_names"]
        .as_array()
        .context("env_names")?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        !env_names.contains(&"OPENAI_API_KEY"),
        "OPENAI_API_KEY leaked to child env: {env_names:?}"
    );
    assert!(
        !env_names.contains(&"CODEX_API_KEY"),
        "CODEX_API_KEY leaked to child env: {env_names:?}"
    );
    for name in LOGIN_OVERRIDES {
        assert!(!env_names.contains(&name), "{name} leaked to child env");
    }

    let records = read_rpc_records(&rpc_record)?;
    for method in ["session/new", "session/load"] {
        let req = records
            .iter()
            .find(|r| r["method"] == method)
            .with_context(|| format!("missing {method}"))?;
        assert_eq!(req["params"]["systemPrompt"]["mode"], "append");
        assert_eq!(
            req["params"]["systemPrompt"]["content"][0]["text"],
            "Role text for Codex 411."
        );
        let servers = req["params"]["mcpServers"]
            .as_array()
            .context("mcpServers")?;
        assert!(servers.iter().any(|s| s["name"] == "role-api"));
    }

    assert_dir_contains_no_text(&test.tmp.path().join("data/sessions"), secret)?;
    assert_dir_contains_no_text(&test.tmp.path().join("state"), secret)?;
    Ok(())
}

#[tokio::test]
async fn codex_auth_error_maps_to_login_message() -> anyhow::Result<()> {
    let test = SessionTestHarness::start().await?;
    let home = test.tmp.path().to_path_buf();
    configure_fake_program(
        &home,
        "codex-acp",
        &["--scenario".to_owned(), "auth_required".to_owned()],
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

    let created = send_rpc(
        &mut ws,
        3,
        METHOD_SESSION_CREATE,
        Some(json!({
            "workspace_id": workspace_id,
            "harness": "codex",
        })),
    )
    .await?;
    let message = created["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("Codex login required"),
        "expected login message, got: {created}"
    );
    Ok(())
}

#[tokio::test]
async fn claude_and_agy_keep_empty_mcp_servers_and_no_system_prompt() -> anyhow::Result<()> {
    if rerun_without_claude_login(
        "sessions::codex::claude_and_agy_keep_empty_mcp_servers_and_no_system_prompt",
    )? {
        return Ok(());
    }
    let program = env!("CARGO_BIN_EXE_fake-acp-agent");
    let (test, ws, agy_params) = agy_fixture(program).await?;
    drop(ws);
    let home = test.tmp.path().to_path_buf();
    let rpc_record = home.join("compat-rpc.jsonl");
    agy_test_login(&home)?;
    write_file(
        &home.join("config/.env"),
        "CLAUDE_CODE_OAUTH_TOKEN=synthetic-fixture\n", // secret-scan:allow
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(
            home.join("config/.env"),
            std::fs::Permissions::from_mode(0o600),
        )?;
    }
    let settings_path = home.join("config/daemon.toml");
    let existing = std::fs::read_to_string(&settings_path)?;
    let mut doc: toml::Table = toml::from_str(&existing)?;
    let programs = doc
        .entry("programs")
        .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
        .as_table_mut()
        .context("programs table")?;
    let args = ["--record-rpc".to_owned(), rpc_record.display().to_string()];
    for key in ["claude-agent-acp", "agy"] {
        let mut entry = toml::map::Map::new();
        entry.insert(
            "command".to_owned(),
            toml::Value::String(program.to_owned()),
        );
        entry.insert(
            "args".to_owned(),
            toml::Value::Array(args.iter().cloned().map(toml::Value::String).collect()),
        );
        programs.insert(key.to_owned(), toml::Value::Table(entry));
    }
    std::fs::write(&settings_path, toml::to_string(&doc)?)?;

    let test = test.restart().await?;
    let mut ws = test.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    let workspace_id = agy_params["workspace_id"]
        .as_str()
        .context("workspace id")?
        .to_owned();

    let mut session_ids = Vec::new();
    for (idx, harness) in ["claude", "agy"].into_iter().enumerate() {
        let created = send_rpc(
            &mut ws,
            2 + i64::try_from(idx)?,
            METHOD_SESSION_CREATE,
            Some(json!({
                "workspace_id": workspace_id,
                "harness": harness,
            })),
        )
        .await?;
        assert!(created["error"].is_null(), "{harness}: {created}");
        session_ids.push(
            created["result"]["session"]["id"]
                .as_str()
                .context("session id")?
                .to_owned(),
        );
    }
    drop(ws);

    let test = test.restart().await?;
    let mut ws = test.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    for (idx, session_id) in session_ids.iter().enumerate() {
        let prompted = send_rpc(
            &mut ws,
            2 + i64::try_from(idx)?,
            METHOD_SESSION_PROMPT,
            Some(json!({
                "session_id": session_id,
                "text": "compat",
            })),
        )
        .await?;
        assert!(prompted["error"].is_null(), "{prompted}");
    }

    let records = read_rpc_records(&rpc_record)?;
    assert_eq!(
        records
            .iter()
            .filter(|r| r["method"] == "session/new")
            .count(),
        2
    );
    assert_eq!(
        records
            .iter()
            .filter(|r| r["method"] == "session/load")
            .count(),
        2
    );
    for rec in &records {
        assert!(
            rec["params"].get("systemPrompt").is_none(),
            "Claude/agy must not receive systemPrompt: {rec}"
        );
        assert_eq!(
            rec["params"]["mcpServers"],
            json!([]),
            "Claude/agy must keep empty mcpServers: {rec}"
        );
    }
    Ok(())
}
