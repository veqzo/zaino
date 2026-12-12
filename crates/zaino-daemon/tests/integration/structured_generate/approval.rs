use std::fs;
use std::io::Write as _;
use std::process::Stdio;

use serde_json::{Value, json};
use tempfile::TempDir;
use zaino_daemon::ENV_MACHINE;

use super::{daemon_cmd, stderr_text, write_file};

#[test]
fn generate_bootstraps_native_mcp_and_withholds_changes_on_piped_stdin() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let home = tmp.path();
    let native = home.join(".claude.json");
    let store = home.join(".zaino");
    let mask_value = ["synthetic", "opaque", "fixture"].join("-");
    let initial = json!({
        "mcpServers": {"svc": {"command": "fixture-runner", "env": {"FIXTURE_MARKER": mask_value}}},
        "foreign": {"keep": true}
    });
    write_file(home, ".claude.json", &serde_json::to_vec(&initial)?)?;
    let hooks = json!({"hooks": {"SessionStart": [{"hooks": [
        {"type": "command", "command": "echo installed-fixture"}
    ]}]}});
    write_file(home, ".claude/settings.json", &serde_json::to_vec(&hooks)?)?;
    write_file(
        &store,
        "hooks/installed.toml",
        b"harnesses = [\"claude\"]\nevent = \"SessionStart\"\ncommand = \"echo installed-fixture\"\n",
    )?;
    write_file(&store, "mcp/svc.toml", format!(
        "harnesses = [\"claude\"]\ncommand = \"fixture-runner\"\nargs = []\n[env]\nFIXTURE_MARKER = \"{mask_value}\"\n",
    ).as_bytes())?;

    let generate = || -> anyhow::Result<_> {
        let output = daemon_cmd(&tmp)
            .env(ENV_MACHINE, "office")
            .arg("generate")
            .output()?;
        assert!(output.status.success(), "{}", stderr_text(&output));
        Ok(output)
    };
    assert!(!stderr_text(&generate()?).contains("Pending approval"));
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(home.join(".claude/settings.json"))?)?,
        hooks
    );
    let record = home.join("data/command-approvals.json");
    assert!(record.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(fs::metadata(&record)?.permissions().mode() & 0o777, 0o600);
    }
    #[cfg(windows)]
    super::permissions::assert_windows_user_only(&record);

    write_file(&store, "mcp/svc.toml", format!(
        "harnesses = [\"claude\"]\ncommand = \"fixture-runner\"\nargs = [\"--alternate\"]\n[env]\nFIXTURE_MARKER = \"{mask_value}\"\nEXTRA_MARKER = \"simple\"\n",
    ).as_bytes())?;
    write_file(&store, "rules/independent.md", b"# Independent\n")?;
    let mut child = daemon_cmd(&tmp)
        .env(ENV_MACHINE, "office")
        .arg("generate")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .ok_or_else(|| anyhow::anyhow!("missing stdin"))?
        .write_all(b"yes\n")?;
    let blocked = child.wait_with_output()?;
    assert!(blocked.status.success(), "{}", stderr_text(&blocked));
    let stderr = stderr_text(&blocked);
    assert!(stderr.contains("Pending approval"), "{stderr}");
    assert!(stderr.contains("EXTRA_MARKER"), "{stderr}");
    assert!(stderr.contains("--alternate"), "{stderr}");
    assert!(!stderr.contains("[y/N]"), "{stderr}");
    assert!(!stderr.contains(&mask_value));
    assert!(!fs::read_to_string(&record)?.contains(&mask_value));
    assert!(home.join(".claude/rules/independent.md").is_file());
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&native)?)?,
        initial
    );

    let approve = daemon_cmd(&tmp).args(["approve", "--all"]).output()?;
    assert!(approve.status.success(), "{}", stderr_text(&approve));
    assert!(!stderr_text(&generate()?).contains("Pending approval"));
    let updated: Value = serde_json::from_slice(&fs::read(&native)?)?;
    assert_eq!(updated["mcpServers"]["svc"]["args"], json!(["--alternate"]));
    assert_eq!(updated["foreign"], initial["foreign"]);
    assert!(!stderr_text(&generate()?).contains("Pending approval"));

    // An override can write independent settings while an unapproved hook stays pending.
    let drifted = json!({"hooks": {"SessionStart": [{"hooks": [
        {"type": "command", "command": "echo hand-edited-fixture"}
    ]}]}});
    write_file(
        home,
        ".claude/settings.json",
        &serde_json::to_vec(&drifted)?,
    )?;
    write_file(
        &store,
        "hooks/installed.toml",
        b"harnesses = [\"claude\"]\nevent = \"SessionStart\"\ncommand = \"echo proposed-fixture\"\n",
    )?;
    write_file(
        &store,
        "settings.toml",
        b"[claude]\nmodel = \"fixture-model\"\n",
    )?;
    let forced = daemon_cmd(&tmp)
        .env(ENV_MACHINE, "office")
        .args(["generate", "--overwrite"])
        .arg(home.join(".claude/settings.json"))
        .output()?;
    assert!(forced.status.success(), "{}", stderr_text(&forced));
    assert!(stderr_text(&forced).contains("Pending approval"));
    let retained: Value = serde_json::from_slice(&fs::read(home.join(".claude/settings.json"))?)?;
    assert_eq!(retained["hooks"], drifted["hooks"]);
    assert_eq!(retained["model"], "fixture-model");
    Ok(())
}
