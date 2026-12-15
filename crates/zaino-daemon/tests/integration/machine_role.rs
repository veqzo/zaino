use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;
use zaino_daemon::{
    ENV_CONFIG_DIR, ENV_DATA_DIR, ENV_HOME, ENV_MACHINE, ENV_NATIVE_CONFIG_DIR, ENV_ROLE,
    ENV_STORE_DIR,
};

fn daemon_cmd(tmp: &TempDir) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_zaino-daemon"));
    cmd.env_remove(ENV_HOME)
        .env_remove(ENV_STORE_DIR)
        .env_remove(ENV_CONFIG_DIR)
        .env_remove(ENV_DATA_DIR)
        .env_remove(ENV_MACHINE)
        .env_remove(ENV_NATIVE_CONFIG_DIR)
        .env_remove(ENV_ROLE)
        .env(ENV_HOME, tmp.path())
        .env(ENV_CONFIG_DIR, tmp.path().join("config"))
        .env(ENV_DATA_DIR, tmp.path().join("data"));
    cmd
}

fn stdout_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn write_store_file(store_root: &Path, rel: &str, contents: &str) -> std::io::Result<()> {
    let path = store_root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, contents)
}

fn write_role(store_root: &Path, name: &str) -> std::io::Result<()> {
    write_store_file(
        store_root,
        &format!("roles/{name}.toml"),
        &format!("name = \"{name}\"\n"),
    )
}

#[test]
fn init_role_keeps_role_conditional_content_and_default_strips_it() {
    let tmp = TempDir::new().expect("create temp dir");
    let store = tmp.path().join(".zaino");

    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    write_role(&store, "orchestrator").expect("write role");
    write_store_file(
        &store,
        "rules/01-core.md",
        "---\nroot: true\n---\n# Core\n\nBefore.\n<!-- role: orchestrator -->\nDelegation.\n<!-- /role -->\nAfter.\n",
    )
    .expect("write rule");

    let default_gen = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate without role");
    assert!(
        default_gen.status.success(),
        "{}",
        stderr_text(&default_gen)
    );
    let native_config_root =
        fs::read_to_string(tmp.path().join(".claude").join("CLAUDE.md")).expect("read CLAUDE.md");
    assert!(
        native_config_root.contains("Before."),
        "{native_config_root}"
    );
    assert!(
        !native_config_root.contains("Delegation."),
        "{native_config_root}"
    );
    assert!(
        native_config_root.contains("After."),
        "{native_config_root}"
    );

    let init_role = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation", "--role", "orchestrator"])
        .output()
        .expect("run init with role");
    assert!(init_role.status.success(), "{}", stderr_text(&init_role));
    let settings = fs::read_to_string(tmp.path().join("config").join("daemon.toml"))
        .expect("read daemon.toml");
    assert!(settings.contains("role = \"orchestrator\""), "{settings}");

    let role_gen = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate with role");
    assert!(role_gen.status.success(), "{}", stderr_text(&role_gen));
    let native_config_root =
        fs::read_to_string(tmp.path().join(".claude").join("CLAUDE.md")).expect("read CLAUDE.md");
    assert!(
        native_config_root.contains("Delegation."),
        "{native_config_root}"
    );

    let status_out = daemon_cmd(&tmp)
        .args([
            "status",
            tmp.path().to_str().expect("utf8 temp path"),
            "--harness",
            "claude",
        ])
        .output()
        .expect("run status without role");
    assert!(status_out.status.success(), "{}", stderr_text(&status_out));
    assert!(
        stdout_text(&status_out).contains("role: orchestrator"),
        "{}",
        stdout_text(&status_out)
    );
}

#[test]
fn zaino_role_env_overrides_stored_role() {
    let tmp = TempDir::new().expect("create temp dir");
    let store = tmp.path().join(".zaino");

    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation", "--role", "planner"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    write_role(&store, "planner").expect("write planner role");
    write_role(&store, "orchestrator").expect("write orchestrator role");
    write_store_file(
        &store,
        "rules/01-core.md",
        "---\nroot: true\n---\n<!-- role: planner -->\nPlanner section.\n<!-- /role -->\n<!-- role: orchestrator -->\nOrchestrator section.\n<!-- /role -->\n",
    )
    .expect("write rule");

    let stored_gen = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate with stored role");
    assert!(stored_gen.status.success(), "{}", stderr_text(&stored_gen));
    let native_config_root =
        fs::read_to_string(tmp.path().join(".claude").join("CLAUDE.md")).expect("read CLAUDE.md");
    assert!(
        native_config_root.contains("Planner section."),
        "{native_config_root}"
    );
    assert!(
        !native_config_root.contains("Orchestrator section."),
        "{native_config_root}"
    );

    let override_gen = daemon_cmd(&tmp)
        .env("ZAINO_ROLE", "orchestrator")
        .arg("generate")
        .output()
        .expect("run generate with env role");
    assert!(
        override_gen.status.success(),
        "{}",
        stderr_text(&override_gen)
    );
    let native_config_root =
        fs::read_to_string(tmp.path().join(".claude").join("CLAUDE.md")).expect("read CLAUDE.md");
    assert!(
        native_config_root.contains("Orchestrator section."),
        "{native_config_root}"
    );
    assert!(
        !native_config_root.contains("Planner section."),
        "{native_config_root}"
    );
}

#[test]
fn unknown_machine_role_fails_and_names_it() {
    let tmp = TempDir::new().expect("create temp dir");

    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation", "--role", "missing-role"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let gen_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate");
    assert!(!gen_out.status.success(), "unexpected generate success");
    assert!(
        stderr_text(&gen_out).contains("missing-role"),
        "{}",
        stderr_text(&gen_out)
    );
    assert!(
        stderr_text(&gen_out).contains("daemon.toml"),
        "the error must name the source: {}",
        stderr_text(&gen_out)
    );

    let status_out = daemon_cmd(&tmp)
        .args([
            "status",
            tmp.path().to_str().expect("utf8 temp path"),
            "--harness",
            "claude",
        ])
        .output()
        .expect("run status");
    assert!(!status_out.status.success(), "unexpected status success");
    assert!(
        stderr_text(&status_out).contains("missing-role"),
        "{}",
        stderr_text(&status_out)
    );
    assert!(
        stderr_text(&status_out).contains("daemon.toml"),
        "the error must name the source: {}",
        stderr_text(&status_out)
    );
}

#[test]
fn unknown_env_role_names_zaino_role() {
    let tmp = TempDir::new().expect("create temp dir");

    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let gen_out = daemon_cmd(&tmp)
        .env(ENV_ROLE, "missing-role")
        .arg("generate")
        .output()
        .expect("run generate");
    assert!(!gen_out.status.success(), "unexpected generate success");
    assert!(
        stderr_text(&gen_out).contains("ZAINO_ROLE"),
        "the error must name the source: {}",
        stderr_text(&gen_out)
    );
}

#[expect(clippy::expect_used, reason = "test helper")]
fn daemon_toml(tmp: &TempDir) -> String {
    fs::read_to_string(tmp.path().join("config").join("daemon.toml")).expect("read daemon.toml")
}

#[expect(clippy::expect_used, reason = "test helper")]
fn run_status(tmp: &TempDir, extra: &[&str]) -> Output {
    let mut cmd = daemon_cmd(tmp);
    cmd.args(["status", tmp.path().to_str().expect("utf8 temp path")])
        .args(["--harness", "claude"])
        .args(extra);
    cmd.output().expect("run status")
}

#[test]
fn init_without_role_keeps_it_and_empty_or_default_clears_it() {
    let tmp = TempDir::new().expect("create temp dir");

    let init_role = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation", "--role", "planner"])
        .output()
        .expect("run init with role");
    assert!(init_role.status.success(), "{}", stderr_text(&init_role));
    assert!(
        daemon_toml(&tmp).contains("role = \"planner\""),
        "{}",
        daemon_toml(&tmp)
    );

    let init_without_role = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init without role");
    assert!(
        init_without_role.status.success(),
        "{}",
        stderr_text(&init_without_role)
    );
    assert!(
        daemon_toml(&tmp).contains("role = \"planner\""),
        "{}",
        daemon_toml(&tmp)
    );

    let init_empty = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation", "--role", ""])
        .output()
        .expect("run init with empty role");
    assert!(init_empty.status.success(), "{}", stderr_text(&init_empty));
    assert!(
        !daemon_toml(&tmp).contains("role ="),
        "{}",
        daemon_toml(&tmp)
    );

    let init_role_again = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation", "--role", "planner"])
        .output()
        .expect("run init with role");
    assert!(
        init_role_again.status.success(),
        "{}",
        stderr_text(&init_role_again)
    );
    let init_default = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation", "--role", "Default"])
        .output()
        .expect("run init with Default role");
    assert!(
        init_default.status.success(),
        "{}",
        stderr_text(&init_default)
    );
    assert!(
        !daemon_toml(&tmp).contains("role ="),
        "{}",
        daemon_toml(&tmp)
    );
}

#[test]
fn zaino_role_empty_suppresses_stored_role() {
    let tmp = TempDir::new().expect("create temp dir");
    let store = tmp.path().join(".zaino");

    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation", "--role", "planner"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    write_role(&store, "planner").expect("write planner role");
    write_store_file(
        &store,
        "rules/01-core.md",
        "---\nroot: true\n---\nBase.\n<!-- role: planner -->\nPlanner section.\n<!-- /role -->\n",
    )
    .expect("write rule");

    let suppress_gen = daemon_cmd(&tmp)
        .env(ENV_ROLE, "")
        .arg("generate")
        .output()
        .expect("run generate with empty env role");
    assert!(
        suppress_gen.status.success(),
        "{}",
        stderr_text(&suppress_gen)
    );
    let native_config_root =
        fs::read_to_string(tmp.path().join(".claude").join("CLAUDE.md")).expect("read CLAUDE.md");
    assert!(native_config_root.contains("Base."), "{native_config_root}");
    assert!(
        !native_config_root.contains("Planner section."),
        "{native_config_root}"
    );

    let status_out = daemon_cmd(&tmp)
        .env(ENV_ROLE, "")
        .args(["status", tmp.path().to_str().expect("utf8 temp path")])
        .args(["--harness", "claude"])
        .output()
        .expect("run status with empty env role");
    assert!(status_out.status.success(), "{}", stderr_text(&status_out));
    assert!(
        stdout_text(&status_out).contains("role: Default"),
        "{}",
        stdout_text(&status_out)
    );
}

#[test]
fn default_machine_role_generates_and_reports_as_default() {
    let tmp = TempDir::new().expect("create temp dir");
    let store = tmp.path().join(".zaino");

    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation", "--role", "Default"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));
    assert!(
        !daemon_toml(&tmp).contains("role ="),
        "{}",
        daemon_toml(&tmp)
    );

    write_role(&store, "planner").expect("write planner role");
    write_store_file(
        &store,
        "rules/01-core.md",
        "---\nroot: true\n---\nDefault section.\n<!-- role: planner -->\nPlanner section.\n<!-- /role -->\n",
    )
    .expect("write rule");

    let gen_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate");
    assert!(gen_out.status.success(), "{}", stderr_text(&gen_out));
    let native_config_root =
        fs::read_to_string(tmp.path().join(".claude").join("CLAUDE.md")).expect("read CLAUDE.md");
    assert!(
        native_config_root.contains("Default section."),
        "{native_config_root}"
    );
    assert!(
        !native_config_root.contains("Planner section."),
        "{native_config_root}"
    );

    let status_out = run_status(&tmp, &[]);
    assert!(status_out.status.success(), "{}", stderr_text(&status_out));
    assert!(
        stdout_text(&status_out).contains("role: Default"),
        "{}",
        stdout_text(&status_out)
    );

    let init_role = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation", "--role", "planner"])
        .output()
        .expect("run init with planner");
    assert!(init_role.status.success(), "{}", stderr_text(&init_role));
    let env_default_gen = daemon_cmd(&tmp)
        .env(ENV_ROLE, "Default")
        .arg("generate")
        .output()
        .expect("run generate with env Default");
    assert!(
        env_default_gen.status.success(),
        "{}",
        stderr_text(&env_default_gen)
    );
    let native_config_root =
        fs::read_to_string(tmp.path().join(".claude").join("CLAUDE.md")).expect("read CLAUDE.md");
    assert!(
        native_config_root.contains("Default section."),
        "{native_config_root}"
    );
    assert!(
        !native_config_root.contains("Planner section."),
        "{native_config_root}"
    );
}

#[test]
fn machine_role_status_matches_generate_and_preview_notice_names_machine_role() {
    let tmp = TempDir::new().expect("create temp dir");
    let store = tmp.path().join(".zaino");

    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation", "--role", "planner"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    write_store_file(
        &store,
        "roles/planner.toml",
        "name = \"Planner\"\npolicy = \"readonly-audit\"\ninstructions = \"Plan carefully.\"\n",
    )
    .expect("write planner role");
    write_store_file(
        &store,
        "roles/reviewer.toml",
        "name = \"Reviewer\"\ninstructions = \"Review carefully.\"\n",
    )
    .expect("write reviewer role");
    write_store_file(
        &store,
        "rules/01-core.md",
        "---\nroot: true\n---\nAlways verify.\n",
    )
    .expect("write rule");

    let gen_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate");
    assert!(gen_out.status.success(), "{}", stderr_text(&gen_out));

    let claude_md = tmp.path().join(".claude").join("CLAUDE.md");
    let mut drifted = fs::read_to_string(&claude_md).expect("read CLAUDE.md");
    drifted.push_str("Local edit.\n");
    fs::write(&claude_md, drifted).expect("write drifted CLAUDE.md");

    let status_out = run_status(&tmp, &[]);
    assert!(status_out.status.success(), "{}", stderr_text(&status_out));
    let status_stdout = stdout_text(&status_out);
    assert!(status_stdout.contains("role: planner"), "{status_stdout}");
    assert!(
        !status_stdout.contains("role:planner instructions"),
        "{status_stdout}"
    );
    assert!(status_stdout.contains("(drifted)"), "{status_stdout}");
    assert!(!status_stdout.contains("Preview."), "{status_stdout}");

    let preview_out = run_status(&tmp, &["--role", "reviewer"]);
    assert!(
        preview_out.status.success(),
        "{}",
        stderr_text(&preview_out)
    );
    let preview_stdout = stdout_text(&preview_out);
    assert!(
        preview_stdout.contains("role:reviewer instructions"),
        "{preview_stdout}"
    );
    assert!(preview_stdout.contains("Preview."), "{preview_stdout}");
    assert!(
        preview_stdout.contains("Machine Role `planner`"),
        "{preview_stdout}"
    );
    assert!(
        !preview_stdout.contains("Today the Default loads"),
        "{preview_stdout}"
    );
}

#[test]
fn explicit_role_equal_to_machine_role_is_not_a_preview() {
    let tmp = TempDir::new().expect("create temp dir");
    let store = tmp.path().join(".zaino");

    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation", "--role", "planner"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    write_store_file(
        &store,
        "roles/planner.toml",
        "name = \"Planner\"\ninstructions = \"Plan carefully.\"\n",
    )
    .expect("write planner role");
    write_store_file(
        &store,
        "rules/01-core.md",
        "---\nroot: true\n---\nAlways verify.\n",
    )
    .expect("write rule");

    let gen_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate");
    assert!(gen_out.status.success(), "{}", stderr_text(&gen_out));

    let claude_md = tmp.path().join(".claude").join("CLAUDE.md");
    let mut drifted = fs::read_to_string(&claude_md).expect("read CLAUDE.md");
    drifted.push_str("Local edit.\n");
    fs::write(&claude_md, drifted).expect("write drifted CLAUDE.md");

    let status_out = run_status(&tmp, &["--role", "planner"]);
    assert!(status_out.status.success(), "{}", stderr_text(&status_out));
    let stdout = stdout_text(&status_out);
    assert!(stdout.contains("role: planner"), "{stdout}");
    assert!(
        !stdout.contains("role:planner instructions"),
        "explicit Machine Role leaked the preview instructions row: {stdout}"
    );
    assert!(
        stdout.contains("(drifted)"),
        "explicit Machine Role hid Drift: {stdout}"
    );
    assert!(
        !stdout.contains("Preview."),
        "explicit Machine Role showed a preview notice: {stdout}"
    );
}

#[test]
fn explicit_default_previews_shared_config_under_machine_role() {
    let tmp = TempDir::new().expect("create temp dir");
    let store = tmp.path().join(".zaino");

    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation", "--role", "planner"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    write_store_file(
        &store,
        "roles/planner.toml",
        "name = \"Planner\"\ninstructions = \"Plan carefully.\"\n",
    )
    .expect("write planner role");
    write_store_file(
        &store,
        "rules/planner-only.md",
        "---\nroles: [planner]\n---\nPlanner rule.\n",
    )
    .expect("write planner rule");
    write_store_file(
        &store,
        "rules/01-core.md",
        "---\nroot: true\n---\nShared rule.\n",
    )
    .expect("write root rule");

    let machine_status = run_status(&tmp, &[]);
    assert!(
        machine_status.status.success(),
        "{}",
        stderr_text(&machine_status)
    );
    assert!(
        stdout_text(&machine_status).contains("planner-only.md"),
        "{}",
        stdout_text(&machine_status)
    );

    let default_status = run_status(&tmp, &["--role", "Default"]);
    assert!(
        default_status.status.success(),
        "`status --role Default` failed: {}",
        stderr_text(&default_status)
    );
    let stdout = stdout_text(&default_status);
    assert!(stdout.contains("role: Default"), "{stdout}");
    assert!(
        !stdout.contains("role:planner instructions"),
        "Default preview leaked Machine Role instructions: {stdout}"
    );
}

#[test]
fn role_change_removes_rule_no_longer_selected() {
    let tmp = TempDir::new().expect("create temp dir");
    let store = tmp.path().join(".zaino");

    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation", "--role", "planner"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    write_role(&store, "planner").expect("write planner role");
    write_role(&store, "orchestrator").expect("write orchestrator role");
    write_store_file(
        &store,
        "rules/planner-only.md",
        "---\nroles: [planner]\n---\nPlanner rule.\n",
    )
    .expect("write rule");

    let planner_gen = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate with planner");
    assert!(
        planner_gen.status.success(),
        "{}",
        stderr_text(&planner_gen)
    );
    let native_rule = tmp
        .path()
        .join(".claude")
        .join("rules")
        .join("planner-only.md");
    assert!(native_rule.exists(), "planner rule was not generated");

    let switch_role = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation", "--role", "orchestrator"])
        .output()
        .expect("switch role");
    assert!(
        switch_role.status.success(),
        "{}",
        stderr_text(&switch_role)
    );

    let orchestrator_gen = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate with orchestrator");
    assert!(
        orchestrator_gen.status.success(),
        "{}",
        stderr_text(&orchestrator_gen)
    );
    assert!(
        !native_rule.exists(),
        "planner rule survived the Role change"
    );
}

#[test]
fn commands_and_agents_respect_roles_under_machine_role() {
    let tmp = TempDir::new().expect("create temp dir");
    let store = tmp.path().join(".zaino");

    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation", "--role", "orchestrator"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    write_role(&store, "planner").expect("write planner role");
    write_role(&store, "orchestrator").expect("write orchestrator role");
    write_store_file(
        &store,
        "commands/planner-command.md",
        "---\nroles: [planner]\n---\nPlanner command.\n",
    )
    .expect("write planner command");
    write_store_file(&store, "commands/shared-command.md", "Shared command.\n")
        .expect("write shared command");
    write_store_file(
        &store,
        "agents/planner-agent.md",
        "---\nroles: [planner]\n---\nPlanner agent.\n",
    )
    .expect("write planner agent");

    let orchestrator_gen = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate with orchestrator");
    assert!(
        orchestrator_gen.status.success(),
        "{}",
        stderr_text(&orchestrator_gen)
    );
    let native_config_root = tmp.path().join(".claude");
    assert!(
        !native_config_root
            .join("commands")
            .join("planner-command.md")
            .exists(),
        "planner command was generated for orchestrator"
    );
    assert!(
        native_config_root
            .join("commands")
            .join("shared-command.md")
            .exists(),
        "shared command was not generated"
    );
    assert!(
        !native_config_root
            .join("agents")
            .join("planner-agent.md")
            .exists(),
        "planner agent was generated for orchestrator"
    );

    let switch_role = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation", "--role", "planner"])
        .output()
        .expect("switch role");
    assert!(
        switch_role.status.success(),
        "{}",
        stderr_text(&switch_role)
    );

    let planner_gen = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate with planner");
    assert!(
        planner_gen.status.success(),
        "{}",
        stderr_text(&planner_gen)
    );
    assert!(
        native_config_root
            .join("commands")
            .join("planner-command.md")
            .exists(),
        "planner command was not generated for planner"
    );
    assert!(
        native_config_root
            .join("agents")
            .join("planner-agent.md")
            .exists(),
        "planner agent was not generated for planner"
    );
}

#[test]
fn role_policy_overrides_default_policy() {
    let tmp = TempDir::new().expect("create temp dir");
    let store = tmp.path().join(".zaino");

    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation", "--role", "planner"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    write_store_file(
        &store,
        "roles/planner.toml",
        "name = \"Planner\"\npolicy = \"role-policy\"\n",
    )
    .expect("write role");
    write_store_file(
        &store,
        "policies/role-policy.toml",
        "name = \"Role Policy\"\nmode = \"plan\"\nallow = [\"Bash(role-only *)\"]\n",
    )
    .expect("write policy");
    write_store_file(
        &store,
        "settings.toml",
        "default_policy = \"standard-dev\"\n",
    )
    .expect("write settings");

    let gen_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate");
    assert!(gen_out.status.success(), "{}", stderr_text(&gen_out));

    let settings = fs::read_to_string(tmp.path().join(".claude").join("settings.json"))
        .expect("read settings.json");
    assert!(settings.contains("\"defaultMode\": \"plan\""), "{settings}");
    assert!(settings.contains("Bash(role-only *)"), "{settings}");
}

#[test]
fn unknown_role_policy_names_role_file() {
    let tmp = TempDir::new().expect("create temp dir");
    let store = tmp.path().join(".zaino");

    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation", "--role", "planner"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    write_store_file(
        &store,
        "roles/planner.toml",
        "name = \"Planner\"\npolicy = \"missing-policy\"\n",
    )
    .expect("write role");

    let gen_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate");
    assert!(!gen_out.status.success(), "unexpected generate success");
    let stderr = stderr_text(&gen_out);
    assert!(stderr.contains("roles/planner.toml"), "{stderr}");
    assert!(!stderr.contains("in `settings.toml`"), "{stderr}");
}
