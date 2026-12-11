use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;
use zaino_daemon::{
    ENV_CLAUDE_CONFIG_DIR, ENV_CONFIG_DIR, ENV_DATA_DIR, ENV_HOME, ENV_MACHINE, ENV_STORE_DIR,
};

fn daemon_cmd(tmp: &TempDir) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_zaino-daemon"));
    cmd.env_remove(ENV_HOME)
        .env_remove(ENV_STORE_DIR)
        .env_remove(ENV_CONFIG_DIR)
        .env_remove(ENV_DATA_DIR)
        .env_remove(ENV_MACHINE)
        .env_remove(ENV_CLAUDE_CONFIG_DIR)
        .env_remove("ZAINO_ROLE")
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
    let claude_root =
        fs::read_to_string(tmp.path().join(".claude").join("CLAUDE.md")).expect("read CLAUDE.md");
    assert!(claude_root.contains("Before."), "{claude_root}");
    assert!(!claude_root.contains("Delegation."), "{claude_root}");
    assert!(claude_root.contains("After."), "{claude_root}");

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
    let claude_root =
        fs::read_to_string(tmp.path().join(".claude").join("CLAUDE.md")).expect("read CLAUDE.md");
    assert!(claude_root.contains("Delegation."), "{claude_root}");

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
    let claude_root =
        fs::read_to_string(tmp.path().join(".claude").join("CLAUDE.md")).expect("read CLAUDE.md");
    assert!(claude_root.contains("Planner section."), "{claude_root}");
    assert!(
        !claude_root.contains("Orchestrator section."),
        "{claude_root}"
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
    let claude_root =
        fs::read_to_string(tmp.path().join(".claude").join("CLAUDE.md")).expect("read CLAUDE.md");
    assert!(
        claude_root.contains("Orchestrator section."),
        "{claude_root}"
    );
    assert!(!claude_root.contains("Planner section."), "{claude_root}");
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
}
