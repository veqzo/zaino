use std::fs;
use std::io::Write as _;
use std::process::Stdio;

use serde_json::{Value, json};
use tempfile::TempDir;
use zaino_daemon::ENV_MACHINE;

use super::{daemon_cmd, stderr_text, write_file};

#[test]
fn mcp_environment_preview_allows_only_references() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    for (value, hidden) in [
        ("${FIXTURE_TOKEN}", false),
        ("${FIXTURE_TOKEN}${FIXTURE_TOKEN}", false),
        ("production", true),
        ("prefix${FIXTURE_TOKEN}", true),
        ("[redacted]", true),
    ] {
        write_file(
            &tmp.path().join(".zaino"),
            "mcp/fixture.toml",
            format!("harnesses = ['claude']\ncommand = 'fixture'\n[env]\nNODE_ENV = '{value}'\n")
                .as_bytes(),
        )?;
        let output = daemon_cmd(&tmp)
            .env(ENV_MACHINE, "office")
            .env("FIXTURE_TOKEN", "synthetic-resolved-456")
            .arg("generate")
            .output()?;
        let preview = stderr_text(&output);
        assert!(output.status.success(), "{preview}");
        let record = fs::read_to_string(tmp.path().join("data/command-approvals.json"))?;
        for text in [&record, &preview] {
            assert!(!text.contains("production"));
            assert!(!text.contains("synthetic-resolved-456"));
            assert!(!text.contains("prefix"));
        }
        let mut record: Value = serde_json::from_str(&record)?;
        let entry: zaino_protocol::PendingApproval =
            serde_json::from_value(record["pending"][0].take())?;
        let shown: Value = serde_json::from_str(&entry.new)?;
        assert_eq!(
            shown["env"]["NODE_ENV"],
            if hidden { "[redacted]" } else { value }
        );
        assert_eq!(entry.redacted, Some(hidden));
        assert_eq!(entry.has_complete_preview(), !hidden);
    }
    Ok(())
}

#[test]
fn omitted_mcp_headers_make_the_preview_incomplete() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    write_file(
        &tmp.path().join(".zaino"),
        "mcp/fixture.toml",
        b"harnesses = ['agy']\ntransport = 'http'\nurl = 'https://example.invalid/path'\n[headers]\nAuthorization = 'synthetic-header'\n",
    )?;
    let output = daemon_cmd(&tmp)
        .env(ENV_MACHINE, "office")
        .arg("generate")
        .output()?;
    assert!(output.status.success(), "{}", stderr_text(&output));
    let record = fs::read_to_string(tmp.path().join("data/command-approvals.json"))?;
    assert!(!record.contains("synthetic-header"));
    let entry = &serde_json::from_str::<Value>(&record)?["pending"][0];
    assert_eq!(entry["kind"], "mcp_server");
    assert_eq!(entry["redacted"], true);
    Ok(())
}

#[test]
fn approval_distinguishes_literal_markers_from_hidden_setting_values() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    write_file(
        &tmp.path().join(".zaino"),
        "settings.toml",
        br"
[claude]
statusLine = { type = 'command', command = 'echo [redacted]' }
apiToken = 'synthetic-fixture'
",
    )?;
    let output = daemon_cmd(&tmp)
        .env(ENV_MACHINE, "office")
        .arg("generate")
        .output()?;
    assert!(output.status.success(), "{}", stderr_text(&output));
    let record: Value =
        serde_json::from_slice(&fs::read(tmp.path().join("data/command-approvals.json"))?)?;
    let entries = record["pending"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("no entries"))?;
    assert_eq!(entries.len(), 2);
    for entry in entries {
        assert_eq!(entry["kind"], "guarded_setting");
        let text = entry["new"].as_str().unwrap_or_default();
        assert_eq!(entry["redacted"], text.contains("apiToken"));
        assert!(text.contains("[redacted]"));
        assert!(!text.contains("synthetic-fixture"));
    }
    Ok(())
}

#[test]
fn approval_shows_safe_command_parts_and_marks_hidden_values() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    write_file(
        &tmp.path().join(".zaino"),
        "hooks/check.toml",
        br#"
harnesses = ["claude"]
event = "SessionStart"
command = "echo C: synthetic-value        end\u202e\n\u001b"
"#,
    )?;
    let output = daemon_cmd(&tmp)
        .env(ENV_MACHINE, "office")
        .env("SystemDrive", "C:")
        .env("TEST_TOKEN", "synthetic-value")
        .arg("generate")
        .output()?;
    let preview = stderr_text(&output);
    assert!(output.status.success(), "{preview}");
    assert!(preview.contains("echo C: [redacted]"), "{preview}");
    assert!(preview.contains("Incomplete preview"), "{preview}");
    assert!(preview.contains("end") && !preview.contains("        "));
    let record = fs::read_to_string(tmp.path().join("data/command-approvals.json"))?;
    assert!(!record.contains("synthetic-value"));
    let pending = &serde_json::from_str::<Value>(&record)?["pending"][0];
    assert_eq!(pending["kind"], "hook");
    assert_eq!(pending["redacted"], true);
    let command = pending["new"].as_str().unwrap_or_default();
    assert!(!command.contains(['\n', '\u{202e}', '\x1b']));
    assert!(command.contains(r"\u{202e}") && command.contains(r"\x20"));
    Ok(())
}

#[test]
fn hook_preview_shows_event_and_matcher() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    write_file(
        &tmp.path().join(".zaino"),
        "hooks/check.toml",
        b"harnesses = ['claude']\nevent = 'PreToolUse'\nmatcher = 'Bash'\ncommand = 'echo ok'\n",
    )?;
    let output = daemon_cmd(&tmp)
        .env(ENV_MACHINE, "office")
        .arg("generate")
        .output()?;
    let preview = stderr_text(&output);
    assert!(output.status.success(), "{preview}");
    assert!(!preview.contains("Incomplete preview"), "{preview}");
    let record = fs::read_to_string(tmp.path().join("data/command-approvals.json"))?;
    let mut record: Value = serde_json::from_str(&record)?;
    let entry: zaino_protocol::PendingApproval =
        serde_json::from_value(record["pending"][0].take())?;
    let shown: Value = serde_json::from_str(&entry.new)?;
    assert_eq!(shown["event"], "PreToolUse");
    assert_eq!(shown["matcher"], "Bash");
    assert!(entry.has_complete_preview());
    Ok(())
}

#[test]
fn agy_hook_preview_shows_event_and_tool_and_scopes_id() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    write_file(
        &tmp.path().join(".zaino"),
        "hooks/check.toml",
        b"harnesses = ['agy']\nevent = 'PreToolUse'\ntool = 'shell'\ncommand = 'echo ok'\n",
    )?;
    let output = daemon_cmd(&tmp)
        .env(ENV_MACHINE, "office")
        .arg("generate")
        .output()?;
    let preview = stderr_text(&output);
    assert!(output.status.success(), "{preview}");
    assert!(!preview.contains("Incomplete preview"), "{preview}");
    let record = fs::read_to_string(tmp.path().join("data/command-approvals.json"))?;
    let mut record: Value = serde_json::from_str(&record)?;
    let entry: zaino_protocol::PendingApproval =
        serde_json::from_value(record["pending"][0].take())?;
    let shown: Value = serde_json::from_str(&entry.new)?;
    assert_eq!(shown["event"], "PreToolUse");
    assert_eq!(shown["matcher"], "run_command");
    assert!(entry.has_complete_preview());
    #[cfg(unix)]
    assert_eq!(
        entry.id,
        zaino_config::sha256_hex(
            br#"["native-command-v1","agy","check",["PreToolUse","run_command"],"echo ok",[],null,null,[]]"#
        )
    );
    Ok(())
}

#[test]
fn agy_hook_event_change_requires_new_approval_and_carries_over_old_entry() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let store = tmp.path().join(".zaino");
    let hooks_path = tmp.path().join(".gemini/config/hooks.json");
    write_file(
        &store,
        "hooks/check.toml",
        b"harnesses = ['agy']\nevent = 'PreToolUse'\ntool = 'shell'\ncommand = 'echo ok'\n",
    )?;
    let out = daemon_cmd(&tmp)
        .env(ENV_MACHINE, "office")
        .arg("generate")
        .output()?;
    assert!(out.status.success(), "{}", stderr_text(&out));
    let out = daemon_cmd(&tmp)
        .env(ENV_MACHINE, "office")
        .args(["approve", "--all", "--yes"])
        .output()?;
    assert!(out.status.success(), "{}", stderr_text(&out));
    let out = daemon_cmd(&tmp)
        .env(ENV_MACHINE, "office")
        .arg("generate")
        .output()?;
    assert!(out.status.success(), "{}", stderr_text(&out));
    let installed: Value = serde_json::from_str(&fs::read_to_string(&hooks_path)?)?;
    assert!(
        installed["check"].get("PreToolUse").is_some(),
        "{installed}"
    );
    assert!(
        installed["check"].get("PostToolUse").is_none(),
        "{installed}"
    );

    write_file(
        &store,
        "hooks/check.toml",
        b"harnesses = ['agy']\nevent = 'PostToolUse'\ntool = 'shell'\ncommand = 'echo ok'\n",
    )?;
    let out = daemon_cmd(&tmp)
        .env(ENV_MACHINE, "office")
        .arg("generate")
        .output()?;
    assert!(out.status.success(), "{}", stderr_text(&out));
    let record: Value = serde_json::from_str(&fs::read_to_string(
        tmp.path().join("data/command-approvals.json"),
    )?)?;
    assert_eq!(
        record["pending"].as_array().map(Vec::len),
        Some(1),
        "{record}"
    );
    let installed: Value = serde_json::from_str(&fs::read_to_string(&hooks_path)?)?;
    assert!(
        installed["check"].get("PreToolUse").is_some(),
        "{installed}"
    );
    assert!(
        installed["check"].get("PostToolUse").is_none(),
        "{installed}"
    );

    let out = daemon_cmd(&tmp)
        .env(ENV_MACHINE, "office")
        .args(["approve", "--all", "--yes"])
        .output()?;
    assert!(out.status.success(), "{}", stderr_text(&out));
    let out = daemon_cmd(&tmp)
        .env(ENV_MACHINE, "office")
        .arg("generate")
        .output()?;
    assert!(out.status.success(), "{}", stderr_text(&out));
    let installed: Value = serde_json::from_str(&fs::read_to_string(&hooks_path)?)?;
    assert!(
        installed["check"].get("PostToolUse").is_some(),
        "{installed}"
    );
    assert!(
        installed["check"].get("PreToolUse").is_none(),
        "{installed}"
    );

    let out = daemon_cmd(&tmp)
        .env(ENV_MACHINE, "office")
        .arg("generate")
        .output()?;
    assert!(out.status.success(), "{}", stderr_text(&out));
    let record: Value = serde_json::from_str(&fs::read_to_string(
        tmp.path().join("data/command-approvals.json"),
    )?)?;
    assert_eq!(
        record["pending"].as_array().map(Vec::len),
        Some(0),
        "{record}"
    );
    Ok(())
}

#[test]
fn agy_hook_matcher_change_requires_new_approval_and_carries_over_old_entry() -> anyhow::Result<()>
{
    let tmp = TempDir::new()?;
    let store = tmp.path().join(".zaino");
    let hooks_path = tmp.path().join(".gemini/config/hooks.json");
    write_file(
        &store,
        "hooks/check.toml",
        b"harnesses = ['agy']\nevent = 'PreToolUse'\ntool = 'shell'\ncommand = 'echo ok'\n",
    )?;
    for args in [
        &["generate"][..],
        &["approve", "--all", "--yes"][..],
        &["generate"][..],
    ] {
        let out = daemon_cmd(&tmp)
            .env(ENV_MACHINE, "office")
            .args(args)
            .output()?;
        assert!(out.status.success(), "{}", stderr_text(&out));
    }

    write_file(
        &store,
        "hooks/check.toml",
        b"harnesses = ['agy']\nevent = 'PreToolUse'\ntool = 'edit'\ncommand = 'echo ok'\n",
    )?;
    let out = daemon_cmd(&tmp)
        .env(ENV_MACHINE, "office")
        .arg("generate")
        .output()?;
    assert!(out.status.success(), "{}", stderr_text(&out));
    let record: Value = serde_json::from_str(&fs::read_to_string(
        tmp.path().join("data/command-approvals.json"),
    )?)?;
    assert_eq!(
        record["pending"].as_array().map(Vec::len),
        Some(1),
        "{record}"
    );
    let installed: Value = serde_json::from_str(&fs::read_to_string(&hooks_path)?)?;
    assert_eq!(
        installed["check"]["PreToolUse"][0]["matcher"],
        "run_command"
    );

    for args in [&["approve", "--all", "--yes"][..], &["generate"][..]] {
        let out = daemon_cmd(&tmp)
            .env(ENV_MACHINE, "office")
            .args(args)
            .output()?;
        assert!(out.status.success(), "{}", stderr_text(&out));
    }
    let installed: Value = serde_json::from_str(&fs::read_to_string(&hooks_path)?)?;
    assert_eq!(
        installed["check"]["PreToolUse"][0]["matcher"],
        "write_to_file|replace_file_content|multi_replace_file_content"
    );

    write_file(
        &store,
        "hooks/check.toml",
        b"harnesses = ['agy']\nevent = 'PreToolUse'\ncommand = 'echo ok'\n",
    )?;
    let out = daemon_cmd(&tmp)
        .env(ENV_MACHINE, "office")
        .arg("generate")
        .output()?;
    assert!(out.status.success(), "{}", stderr_text(&out));
    let record: Value = serde_json::from_str(&fs::read_to_string(
        tmp.path().join("data/command-approvals.json"),
    )?)?;
    assert_eq!(
        record["pending"].as_array().map(Vec::len),
        Some(1),
        "{record}"
    );
    let installed: Value = serde_json::from_str(&fs::read_to_string(&hooks_path)?)?;
    assert_eq!(
        installed["check"]["PreToolUse"][0]["matcher"],
        "write_to_file|replace_file_content|multi_replace_file_content"
    );

    for args in [&["approve", "--all", "--yes"][..], &["generate"][..]] {
        let out = daemon_cmd(&tmp)
            .env(ENV_MACHINE, "office")
            .args(args)
            .output()?;
        assert!(out.status.success(), "{}", stderr_text(&out));
    }
    let installed: Value = serde_json::from_str(&fs::read_to_string(&hooks_path)?)?;
    assert_eq!(installed["check"]["PreToolUse"][0]["matcher"], "*");

    let out = daemon_cmd(&tmp)
        .env(ENV_MACHINE, "office")
        .arg("generate")
        .output()?;
    assert!(out.status.success(), "{}", stderr_text(&out));
    let record: Value = serde_json::from_str(&fs::read_to_string(
        tmp.path().join("data/command-approvals.json"),
    )?)?;
    assert_eq!(
        record["pending"].as_array().map(Vec::len),
        Some(0),
        "{record}"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn agy_hook_bootstrap_approves_matching_native_hooks_and_fails_closed_on_damaged_event()
-> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let store = tmp.path().join(".zaino");
    let native_hooks = serde_json::json!({
        "check": {
            "PreToolUse": [{
                "matcher": "run_command",
                "hooks": [{ "type": "command", "command": "echo check" }]
            }]
        },
        "any": {
            "PreToolUse": [{
                "matcher": "*",
                "hooks": [{ "type": "command", "command": "echo any" }]
            }]
        },
        "start": {
            "SessionStart": [{ "type": "command", "command": "echo start" }]
        },
        "bad": {
            "": [{ "type": "command", "command": "echo bad" }]
        }
    });
    write_file(
        tmp.path(),
        ".gemini/config/hooks.json",
        serde_json::to_string_pretty(&native_hooks)?.as_bytes(),
    )?;
    write_file(
        &store,
        "hooks/check.toml",
        b"harnesses = ['agy']\nevent = 'PreToolUse'\ntool = 'shell'\ncommand = 'echo check'\n",
    )?;
    write_file(
        &store,
        "hooks/any.toml",
        b"harnesses = ['agy']\nevent = 'PreToolUse'\ncommand = 'echo any'\n",
    )?;
    write_file(
        &store,
        "hooks/start.toml",
        b"harnesses = ['agy']\nevent = 'SessionStart'\ncommand = 'echo start'\n",
    )?;
    write_file(
        &store,
        "hooks/bad.toml",
        b"harnesses = ['agy']\nevent = 'PreToolUse'\ncommand = 'echo bad'\n",
    )?;

    let out = daemon_cmd(&tmp)
        .env(ENV_MACHINE, "office")
        .args([
            "generate",
            "--overwrite",
            tmp.path()
                .join(".gemini/config/hooks.json")
                .to_str()
                .expect("utf8 path"),
        ])
        .output()?;
    assert!(out.status.success(), "{}", stderr_text(&out));
    let record: Value = serde_json::from_str(&fs::read_to_string(
        tmp.path().join("data/command-approvals.json"),
    )?)?;
    let pending = record["pending"].as_array().expect("pending array");
    assert_eq!(pending.len(), 1, "{record}");
    assert_eq!(pending[0]["store_path"], "hooks/bad.toml");
    Ok(())
}

#[cfg(unix)]
#[test]
fn legacy_agy_hook_approval_becomes_pending_while_other_ids_stay_pinned() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let store = tmp.path().join(".zaino");
    let legacy_agy_id = zaino_config::sha256_hex(
        br#"["native-command-v1","agy","check",["",null],"echo ok",[],null,null,[]]"#,
    );
    let claude_hook_id = zaino_config::sha256_hex(
        br#"["native-command-v1","claude","",["PreToolUse","Bash|PowerShell"],"echo ok",[],null,null,[]]"#,
    );
    let mcp_id = zaino_config::sha256_hex(
        br#"["native-command-v1","claude","fixture",null,"echo",["ok"],null,null,[]]"#,
    );
    let setting_id =
        zaino_config::sha256_hex(br#"["claude-setting-v1","autoUpdatesChannel","latest"]"#);
    let record = serde_json::json!({
        "approved": [legacy_agy_id, claude_hook_id, mcp_id, setting_id],
        "pending": []
    });
    write_file(
        tmp.path(),
        "data/command-approvals.json",
        serde_json::to_string_pretty(&record)?.as_bytes(),
    )?;
    write_file(
        &store,
        "hooks/check.toml",
        b"harnesses = ['agy']\nevent = 'PreToolUse'\ntool = 'shell'\ncommand = 'echo ok'\n",
    )?;
    write_file(
        &store,
        "hooks/claude_check.toml",
        b"harnesses = ['claude']\nevent = 'PreToolUse'\ntool = 'shell'\ncommand = 'echo ok'\n",
    )?;
    write_file(
        &store,
        "mcp/fixture.toml",
        b"harnesses = ['claude']\ncommand = 'echo'\nargs = ['ok']\n",
    )?;
    write_file(
        &store,
        "settings.toml",
        b"[claude]\nautoUpdatesChannel = 'latest'\n",
    )?;

    let out = daemon_cmd(&tmp)
        .env(ENV_MACHINE, "office")
        .arg("generate")
        .output()?;
    assert!(out.status.success(), "{}", stderr_text(&out));
    let record: Value = serde_json::from_str(&fs::read_to_string(
        tmp.path().join("data/command-approvals.json"),
    )?)?;
    let pending = record["pending"].as_array().expect("pending array");
    assert_eq!(pending.len(), 1, "{record}");
    assert_eq!(pending[0]["harness"], "agy");
    assert_eq!(pending[0]["store_path"], "hooks/check.toml");
    Ok(())
}

#[test]
fn agy_hook_preview_escapes_hidden_characters_in_matcher() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    write_file(
        &tmp.path().join(".zaino"),
        "hooks/check.toml",
        br#"
harnesses = ["agy"]
event = "PreToolUse"
matcher = "run\u202e\n\u001bcommand"
command = "echo ok"
"#,
    )?;
    let output = daemon_cmd(&tmp)
        .env(ENV_MACHINE, "office")
        .arg("generate")
        .output()?;
    let preview = stderr_text(&output);
    assert!(output.status.success(), "{preview}");
    let record = fs::read_to_string(tmp.path().join("data/command-approvals.json"))?;
    let pending = &serde_json::from_str::<Value>(&record)?["pending"][0];
    let text = pending["new"].as_str().unwrap_or_default();
    assert!(!text.contains(['\n', '\u{202e}', '\x1b']), "{text}");
    assert!(text.contains(r"\u{202e}"), "{text}");
    assert!(text.contains(r"\u001b"), "{text}");
    assert!(text.contains(r"\n"), "{text}");
    Ok(())
}

#[test]
fn approval_uses_command_templates_across_local_secret_changes() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let store = tmp.path().join(".zaino");
    write_file(
        &store,
        "mcp/fixture.toml",
        br#"
harnesses = ["agy"]
command = "sh"
args = ["-c", "echo visible-action # ${ZAINO_APPROVAL_FIXTURE}"]
[env]
FIXTURE_WORD = "visible-action"
"#,
    )?;
    write_file(
        &store,
        "hooks/fixture.toml",
        br#"
harnesses = ["agy"]
event = "SessionStart"
command = "echo hook-action # ${ZAINO_APPROVAL_FIXTURE}"
"#,
    )?;
    let generate = |secret: &str| {
        daemon_cmd(&tmp)
            .env(ENV_MACHINE, "office")
            .env("ZAINO_APPROVAL_FIXTURE", secret)
            .arg("generate")
            .output()
    };
    let record_path = tmp.path().join("data/command-approvals.json");
    let native_dir = tmp.path().join(".gemini/config");
    let first = generate("first-fixture-value")?;
    assert!(first.status.success(), "{}", stderr_text(&first));
    let preview = stderr_text(&first);
    for action in ["visible-action", "hook-action"] {
        assert!(
            preview.contains(&format!("echo {action} # ${{ZAINO_APPROVAL_FIXTURE}}")),
            "{preview}"
        );
    }
    assert!(!preview.contains("first-fixture-value"));
    let before = fs::read(&record_path)?;
    assert!(!native_dir.join("mcp_config.json").exists());
    assert!(!native_dir.join("hooks.json").exists());

    let second = generate("second-fixture-value")?;
    assert!(second.status.success(), "{}", stderr_text(&second));
    assert_eq!(fs::read(&record_path)?, before);
    let approved = daemon_cmd(&tmp)
        .args(["approve", "--all", "--yes"])
        .output()?;
    assert!(approved.status.success(), "{}", stderr_text(&approved));
    let applied = generate("final-fixture-value")?;
    assert!(applied.status.success(), "{}", stderr_text(&applied));
    assert!(!stderr_text(&applied).contains("Pending approval"));
    let native_mcp = fs::read_to_string(native_dir.join("mcp_config.json"))?;
    assert!(native_mcp.contains("final-fixture-value"));
    assert!(native_dir.join("hooks.json").is_file());
    assert!(!fs::read_to_string(record_path)?.contains("final-fixture-value"));
    write_file(
        &store,
        "mcp/fixture.toml",
        b"harnesses = ['agy']\ncommand = 'replacement'\n",
    )?;
    write_file(
        &store,
        "hooks/fixture.toml",
        b"harnesses = ['agy']\nevent = 'SessionStart'\ncommand = 'echo changed'\n",
    )?;
    let rotated = generate("rotated-fixture-value")?;
    assert!(rotated.status.success(), "{}", stderr_text(&rotated));
    assert!(stderr_text(&rotated).contains("replacement"));
    assert!(!stderr_text(&rotated).contains("final-fixture-value"));
    assert!(
        !fs::read_to_string(tmp.path().join("data/command-approvals.json"))?
            .contains("final-fixture-value")
    );
    Ok(())
}

#[test]
fn script_hook_runs_only_the_approved_bytes() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let store = tmp.path().join(".zaino");
    let settings = tmp.path().join(".claude/settings.json");
    let (script, original, changed) = if cfg!(windows) {
        (
            "guard.ps1",
            "Write-Output 'original'",
            "Write-Output 'changed'",
        )
    } else {
        ("guard.sh", "printf original", "printf changed")
    };
    let script_path = format!("hooks/scripts/{script}");
    write_file(&store, &script_path, original.as_bytes())?;
    write_file(
        &store,
        "hooks/guard.toml",
        format!(
            "harnesses = [\"claude\"]\nevent = \"SessionStart\"\n[command]\nscript = \"{script}\"\n"
        )
        .as_bytes(),
    )?;
    let generate = || {
        daemon_cmd(&tmp)
            .env(ENV_MACHINE, "office")
            .arg("generate")
            .output()
    };
    let approve = || -> anyhow::Result<()> {
        let output = daemon_cmd(&tmp)
            .args(["approve", "--all", "--yes"])
            .output()?;
        assert!(output.status.success(), "{}", stderr_text(&output));
        Ok(())
    };
    let pending = generate()?;
    assert!(pending.status.success(), "{}", stderr_text(&pending));
    let first_preview = stderr_text(&pending);
    assert!(first_preview.contains("Pending approval"));
    assert!(first_preview.contains(&zaino_config::sha256_hex(original.as_bytes())));
    assert!(!settings.exists());
    let snapshots = tmp.path().join("data/approved-hook-scripts");
    assert!(!snapshots.exists());
    approve()?;
    check_snapshot_conflict(&snapshots, &settings, generate)?;
    let output = generate()?;
    assert!(output.status.success(), "{}", stderr_text(&output));
    let before = fs::read(&settings)?;
    let run_hook = || run_installed_hook(&tmp, &settings);
    assert_eq!(run_hook()?, "original");

    write_file(&store, &script_path, changed.as_bytes())?;
    assert_eq!(run_hook()?, "original");
    let pending = generate()?;
    assert!(pending.status.success(), "{}", stderr_text(&pending));
    let changed_preview = stderr_text(&pending);
    assert!(changed_preview.contains("Pending approval"));
    assert!(changed_preview.contains(&zaino_config::sha256_hex(changed.as_bytes())));
    assert_eq!(fs::read(&settings)?, before);
    assert_eq!(run_hook()?, "original");

    fs::remove_file(store.join(&script_path))?;
    let missing = generate()?;
    assert!(!missing.status.success(), "{}", stderr_text(&missing));
    assert!(stderr_text(&missing).contains("references missing script"));
    assert_eq!(fs::read(&settings)?, before);
    write_file(&store, &script_path, changed.as_bytes())?;
    approve()?;
    let output = generate()?;
    assert!(output.status.success(), "{}", stderr_text(&output));
    assert_eq!(run_hook()?, "changed");
    Ok(())
}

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

    let approve = daemon_cmd(&tmp)
        .args(["approve", "--all", "--yes"])
        .output()?;
    assert!(approve.status.success(), "{}", stderr_text(&approve));
    assert!(!stderr_text(&generate()?).contains("Pending approval"));
    let updated: Value = serde_json::from_slice(&fs::read(&native)?)?;
    assert_eq!(updated["mcpServers"]["svc"]["args"], json!(["--alternate"]));
    assert_eq!(updated["foreign"], initial["foreign"]);
    assert!(!stderr_text(&generate()?).contains("Pending approval"));

    check_override_with_pending_hook(&tmp, &store)?;
    Ok(())
}

#[test]
fn legacy_previews_hide_unverified_old_values_and_escape_names() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let record = json!({"approved": [], "pending": [{
        "id":"legacy", "harness":"claude", "store_path":"hooks/a\n\u{202e}        b.toml",
        "old":"echo rotated-fixture", "new":"echo        end"
    }]});
    write_file(
        tmp.path(),
        "data/command-approvals.json",
        &serde_json::to_vec(&record)?,
    )?;
    let list = daemon_cmd(&tmp).arg("approve").output()?;
    assert!(list.status.success(), "{}", stderr_text(&list));
    let preview = String::from_utf8(list.stdout)?;
    assert!(!preview.contains("rotated-fixture"));
    assert!(!preview.contains("        ") && !preview.contains('\u{202e}'));
    assert!(preview.contains("end"));
    Ok(())
}

#[test]
fn approve_all_without_terminal_needs_yes() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    write_file(
        &tmp.path().join(".zaino"),
        "hooks/fixture.toml",
        b"harnesses = ['agy']\nevent = 'SessionStart'\ncommand = 'echo native-action'\n",
    )?;
    let generated = daemon_cmd(&tmp)
        .env(ENV_MACHINE, "office")
        .arg("generate")
        .output()?;
    assert!(generated.status.success(), "{}", stderr_text(&generated));
    let record = tmp.path().join("data/command-approvals.json");
    let before = fs::read(&record)?;

    // A piped answer is not a confirmation by the user.
    let mut child = daemon_cmd(&tmp)
        .args(["approve", "--all"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| anyhow::anyhow!("missing stdin"))?;
    // The child can exit before it reads the pipe.
    if let Err(error) = stdin.write_all(b"y\n") {
        assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe, "{error}");
    }
    drop(stdin);
    let refused = child.wait_with_output()?;
    assert!(!refused.status.success());
    assert!(stderr_text(&refused).contains("--all --yes"), "{refused:?}");
    assert_eq!(fs::read(&record)?, before);

    let approved = daemon_cmd(&tmp)
        .args(["approve", "--all", "--yes"])
        .output()?;
    assert!(approved.status.success(), "{}", stderr_text(&approved));
    assert!(stderr_text(&approved).contains("echo native-action"));
    assert!(String::from_utf8(approved.stdout)?.contains("Approved 1 command(s)."));
    Ok(())
}

#[test]
fn approve_all_skips_workspace_entries_and_explicit_id_prints_escaped_text() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let store = tmp.path().join(".zaino");
    write_file(
        &store,
        "hooks/fixture.toml",
        br#"
harnesses = ["agy"]
event = "SessionStart"
command = "echo native-action"
"#,
    )?;
    let first = daemon_cmd(&tmp)
        .env(ENV_MACHINE, "office")
        .arg("generate")
        .output()?;
    assert!(first.status.success(), "{}", stderr_text(&first));

    let record_path = tmp.path().join("data/command-approvals.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&record_path)?)?;
    let native_id = record["pending"][0]["id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("missing native pending id"))?
        .to_owned();
    let ws_id = "ws-script-id-fixture".to_owned();
    record["pending"]
        .as_array_mut()
        .ok_or_else(|| anyhow::anyhow!("pending array"))?
        .push(json!({
            "id": ws_id,
            "harness": "workspace",
            "store_path": "/tmp/repo/zaino.toml [scripts].check",
            "old": null,
            "new": "\"echo ws-action\u{1b}[2J\""
        }));
    fs::write(&record_path, serde_json::to_vec_pretty(&record)?)?;

    let all = daemon_cmd(&tmp)
        .args(["approve", "--all", "--yes"])
        .output()?;
    assert!(all.status.success(), "{}", stderr_text(&all));
    let all_out = String::from_utf8(all.stdout)?;
    assert!(all_out.contains("Approved 1 command(s)."), "{all_out}");
    assert!(all_out.contains(&native_id), "{all_out}");
    assert!(all_out.contains("echo native-action"), "{all_out}");
    assert!(
        all_out.contains("Left 1 workspace script(s) pending"),
        "{all_out}"
    );
    assert!(all_out.contains(&ws_id), "{all_out}");
    assert!(!all_out.contains('\u{1b}'), "{all_out}");

    let after_all: Value = serde_json::from_slice(&fs::read(&record_path)?)?;
    assert_eq!(after_all["approved"], json!([native_id]));
    assert_eq!(after_all["pending"].as_array().map(Vec::len), Some(1));
    assert_eq!(after_all["pending"][0]["id"], ws_id);

    let explicit = daemon_cmd(&tmp).args(["approve", &ws_id]).output()?;
    assert!(explicit.status.success(), "{}", stderr_text(&explicit));
    let explicit_out = String::from_utf8(explicit.stdout)?;
    assert!(
        explicit_out.contains("Approved 1 command(s)."),
        "{explicit_out}"
    );
    assert!(explicit_out.contains(&ws_id), "{explicit_out}");
    assert!(
        explicit_out.contains("echo ws-action\\u{1b}[2J"),
        "{explicit_out}"
    );
    assert!(!explicit_out.contains('\u{1b}'), "{explicit_out}");
    assert!(
        explicit_out.contains("No pending command approvals."),
        "{explicit_out}"
    );

    let after_explicit: Value = serde_json::from_slice(&fs::read(&record_path)?)?;
    assert_eq!(after_explicit["pending"], json!([]));
    assert!(
        after_explicit["approved"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item == &ws_id))
    );
    Ok(())
}

/// Runs `approve` without the Machine or secret variables that `generate` had.
fn approve_cli(tmp: &TempDir, args: &[&str]) -> anyhow::Result<std::process::Output> {
    Ok(daemon_cmd(tmp).arg("approve").args(args).output()?)
}

fn listed(tmp: &TempDir) -> anyhow::Result<String> {
    let output = approve_cli(tmp, &[])?;
    assert!(output.status.success(), "{}", stderr_text(&output));
    Ok(String::from_utf8(output.stdout)?)
}

/// IDs of the recorded entries whose Store path ends with `store_path`.
fn recorded_ids(tmp: &TempDir, store_path: &str) -> anyhow::Result<Vec<String>> {
    let record: Value =
        serde_json::from_slice(&fs::read(tmp.path().join("data/command-approvals.json"))?)?;
    let ids: Vec<_> = record["pending"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| {
            entry["store_path"]
                .as_str()
                .is_some_and(|path| path.ends_with(store_path))
        })
        .filter_map(|entry| entry["id"].as_str().map(str::to_owned))
        .collect();
    assert!(!ids.is_empty(), "no entry for {store_path}: {record}");
    Ok(ids)
}

fn assert_listed(list: &str, ids: &[String], expected: bool) {
    for id in ids {
        assert_eq!(list.contains(id), expected, "{id}: {list}");
    }
}

fn assert_refused(tmp: &TempDir, id: &str, message: &str) -> anyhow::Result<()> {
    let record = tmp.path().join("data/command-approvals.json");
    let before = fs::read(&record)?;
    let output = approve_cli(tmp, &[id])?;
    assert!(!output.status.success(), "{id}");
    assert!(
        stderr_text(&output).contains(message),
        "{}",
        stderr_text(&output)
    );
    assert_eq!(fs::read(record)?, before);
    Ok(())
}

fn generate_for_list(tmp: &TempDir) -> anyhow::Result<()> {
    let output = daemon_cmd(tmp)
        .env(ENV_MACHINE, "office")
        .env("LIST_FIXTURE", "synthetic-list-value")
        .arg("generate")
        .output()?;
    assert!(output.status.success(), "{}", stderr_text(&output));
    Ok(())
}

fn script_hook_toml(script: &str) -> String {
    format!("harnesses = ['claude']\nevent = 'SessionStart'\n[command]\nscript = '{script}'\n")
}

#[test]
fn approval_list_drops_entries_that_left_the_store() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let store = tmp.path().join(".zaino");
    let hook = |command: &str| {
        format!("harnesses = ['claude', 'agy']\nevent = 'SessionStart'\ncommand = '{command}'\n")
    };
    write_file(&store, "hooks/inline.toml", hook("echo first").as_bytes())?;
    write_file(
        &store,
        "hooks/edited.toml",
        script_hook_toml("edited.sh").as_bytes(),
    )?;
    write_file(&store, "hooks/scripts/edited.sh", b"printf first")?;
    write_file(
        &store,
        "mcp/gone.toml",
        b"harnesses = ['claude', 'agy']\ncommand = 'fixture'\n",
    )?;
    write_file(
        &store,
        "settings.toml",
        b"default_policy = 'team'\n[claude]\nstatusLine = { type = 'command', command = 'echo status' }\n",
    )?;
    write_file(
        &store,
        "policies/team.toml",
        b"name = 'Team'\nmode = 'accept_edits'\nallow = ['Bash(ls)']\n",
    )?;
    // Entries that exist stay, even when this process would not render them.
    write_file(
        &store,
        "mcp/kept.toml",
        b"harnesses = ['claude']\nmachines = ['office']\ncommand = 'kept'\nargs = ['${LIST_FIXTURE}']\n",
    )?;
    generate_for_list(&tmp)?;
    let inline = recorded_ids(&tmp, "hooks/inline.toml")?;
    let edited = recorded_ids(&tmp, "hooks/edited.toml")?;
    let gone = recorded_ids(&tmp, "mcp/gone.toml")?;
    let status = recorded_ids(&tmp, "settings.toml")?;
    let kept = recorded_ids(&tmp, "mcp/kept.toml")?;
    let list = listed(&tmp)?;
    for ids in [&inline, &edited, &gone, &status, &kept] {
        assert_listed(&list, ids, true);
    }

    fs::remove_file(store.join("mcp/gone.toml"))?;
    fs::remove_file(store.join("settings.toml"))?;
    write_file(&store, "hooks/inline.toml", hook("echo second").as_bytes())?;
    write_file(&store, "hooks/scripts/edited.sh", b"printf second")?;
    let record = fs::read(tmp.path().join("data/command-approvals.json"))?;
    let settings = fs::read(tmp.path().join(".claude/settings.json"))?;
    let list = listed(&tmp)?;
    for ids in [&inline, &edited, &gone, &status] {
        assert_listed(&list, ids, false);
        assert_refused(&tmp, &ids[0], "changed or is gone")?;
    }
    assert_listed(&list, &kept, true);
    assert_eq!(
        fs::read(tmp.path().join("data/command-approvals.json"))?,
        record
    );
    assert!(!tmp.path().join(".claude.json").exists());
    assert_eq!(
        fs::read(tmp.path().join(".claude/settings.json"))?,
        settings
    );
    assert!(!tmp.path().join("data/approved-hook-scripts").exists());

    // The new text appears as today and needs its own approval.
    generate_for_list(&tmp)?;
    let changed = recorded_ids(&tmp, "hooks/inline.toml")?;
    assert_ne!(changed, inline);
    assert_listed(&listed(&tmp)?, &changed, true);
    fs::remove_file(store.join("hooks/scripts/edited.sh"))?;
    let edited = recorded_ids_or_empty(&tmp, "hooks/edited.toml")?;
    assert_listed(&listed(&tmp)?, &edited, false);

    fs::remove_file(store.join("hooks/inline.toml"))?;
    let all = approve_cli(&tmp, &["--all", "--yes"])?;
    assert!(all.status.success(), "{}", stderr_text(&all));
    let approved: Value =
        serde_json::from_slice(&fs::read(tmp.path().join("data/command-approvals.json"))?)?;
    assert_eq!(approved["approved"], json!(kept));
    Ok(())
}

fn recorded_ids_or_empty(tmp: &TempDir, store_path: &str) -> anyhow::Result<Vec<String>> {
    let record: Value =
        serde_json::from_slice(&fs::read(tmp.path().join("data/command-approvals.json"))?)?;
    Ok(record["pending"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| entry["store_path"] == store_path)
        .filter_map(|entry| entry["id"].as_str().map(str::to_owned))
        .collect())
}

#[test]
fn approval_list_keeps_unreadable_entries_and_refuses_them() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let store = tmp.path().join(".zaino");
    for name in ["broken", "good"] {
        write_file(
            &store,
            &format!("mcp/{name}.toml"),
            format!("harnesses = ['claude']\ncommand = '{name}'\n").as_bytes(),
        )?;
    }
    generate_for_list(&tmp)?;
    let broken = recorded_ids(&tmp, "mcp/broken.toml")?;
    let good = recorded_ids(&tmp, "mcp/good.toml")?;
    write_file(
        &store,
        "mcp/broken.toml",
        b"command = synthetic-literal-789",
    )?;

    let list = listed(&tmp)?;
    assert_listed(&list, &broken, true);
    assert_listed(&list, &good, true);
    assert!(list.contains("Cannot read Store file"), "{list}");
    assert!(!list.contains("synthetic-literal-789"), "{list}");
    assert_refused(&tmp, &broken[0], "cannot be approved")?;

    let all = approve_cli(&tmp, &["--all", "--yes"])?;
    assert!(all.status.success(), "{}", stderr_text(&all));
    let record: Value =
        serde_json::from_slice(&fs::read(tmp.path().join("data/command-approvals.json"))?)?;
    assert_eq!(record["approved"], json!(good));
    assert_eq!(record["pending"][0]["id"], json!(broken[0]));
    Ok(())
}

#[test]
fn approval_list_follows_workspace_scripts() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let repo = tmp.path().join("repo");
    let cwd = repo.to_str().ok_or_else(|| anyhow::anyhow!("repo path"))?;
    // The identity that the Daemon records for a proposed Workspace script.
    let id = zaino_config::sha256_hex(
        json!(["workspace-script-v1", cwd, "check", "echo check"])
            .to_string()
            .as_bytes(),
    );
    let record = json!({"approved": [], "pending": [{
        "id": id, "harness": "workspace", "kind": "workspace_script", "redacted": false,
        "store_path": format!("{cwd}/zaino.toml [scripts].check"),
        "old": null, "new": "\"echo check\""
    }]});
    write_file(
        tmp.path(),
        "data/command-approvals.json",
        &serde_json::to_vec(&record)?,
    )?;
    let ids = [id.clone()];
    write_file(&repo, "zaino.toml", b"[scripts]\ncheck = 'echo check'\n")?;
    assert_listed(&listed(&tmp)?, &ids, true);

    write_file(&repo, "zaino.toml", b"[scripts\n")?;
    let list = listed(&tmp)?;
    assert_listed(&list, &ids, true);
    assert!(list.contains("Cannot read"), "{list}");
    assert_refused(&tmp, &id, "cannot be approved")?;

    write_file(&repo, "zaino.toml", b"[scripts]\ncheck = 'echo other'\n")?;
    assert_listed(&listed(&tmp)?, &ids, false);
    assert_refused(&tmp, &id, "changed or is gone")?;

    fs::remove_file(repo.join("zaino.toml"))?;
    assert_listed(&listed(&tmp)?, &ids, false);
    Ok(())
}

#[test]
fn blank_native_files_and_null_servers_allow_generate() -> anyhow::Result<()> {
    for harness in zaino_harness::Harness::ALL {
        let tmp = TempDir::new()?;
        let home = tmp.path();
        let paths = zaino_harness::NativeOverridePaths::from_home(home);
        let layout = harness.import_layout(home, &paths);
        let guards = layout.hooks.unwrap_or(layout.settings.0);
        write_file(home, ".zaino/rules/test.md", b"# test")?;
        for file in [&layout.mcp_config, &guards] {
            fs::create_dir_all(
                file.parent()
                    .ok_or_else(|| anyhow::anyhow!("missing native directory"))?,
            )?;
        }
        let samples: &[&str] = if zaino_harness::is_toml_path(&layout.mcp_config) {
            &["", " \t\r\n", "# comment only\n"]
        } else {
            &["", " \t\r\n", r#"{"mcpServers":null}"#]
        };
        for &content in samples {
            fs::write(&layout.mcp_config, content)?;
            let blank = if content.is_empty() { "" } else { " \t\r\n" };
            if guards != layout.mcp_config {
                fs::write(&guards, blank)?;
            }
            let output = daemon_cmd(&tmp)
                .env(ENV_MACHINE, "office")
                .arg("generate")
                .output()?;
            assert!(
                output.status.success(),
                "{harness} {content:?}: {}",
                stderr_text(&output)
            );
            assert_eq!(fs::read_to_string(&layout.mcp_config)?, content);
            if guards != layout.mcp_config {
                assert_eq!(fs::read_to_string(&guards)?, blank);
            }
        }
    }
    Ok(())
}

#[test]
fn unreadable_native_config_blocks_approval_bootstrap() -> anyhow::Result<()> {
    for harness in zaino_harness::Harness::ALL {
        let tmp = TempDir::new()?;
        let home = tmp.path();
        let paths = zaino_harness::NativeOverridePaths::from_home(home);
        let native = harness.import_layout(home, &paths).mcp_config;
        fs::create_dir_all(
            native
                .parent()
                .ok_or_else(|| anyhow::anyhow!("missing native directory"))?,
        )?;
        write_file(home, ".zaino/rules/test.md", b"# test")?;
        let invalid_inputs: &[&str] = match harness {
            zaino_harness::Harness::OpenCode => &[
                "{bad",
                r#"{"mcp":[]}"#,
                r#"{"mcp":{"servers":[]}}"#,
                r#"{"mcp":{"servers":false}}"#,
                r#"{"mcp":{"servers":1}}"#,
                r#"{"mcp":{"servers":"none"}}"#,
            ],
            _ => &[
                "{bad",
                r#"{"mcpServers":[]}"#,
                r#"{"mcpServers":false}"#,
                r#"{"mcpServers":1}"#,
                r#"{"mcpServers":"none"}"#,
            ],
        };
        for invalid in invalid_inputs {
            fs::write(&native, invalid)?;
            let output = daemon_cmd(&tmp)
                .env(ENV_MACHINE, "office")
                .arg("generate")
                .output()?;
            assert!(!output.status.success(), "{harness}");
            assert!(
                stderr_text(&output).contains(&native.display().to_string()),
                "{}",
                stderr_text(&output)
            );
            assert_eq!(fs::read_to_string(&native)?, *invalid);
            assert!(!home.join("data/command-approvals.json").exists());
        }
    }
    Ok(())
}

#[test]
fn codex_missing_policy_secret_preserves_existing_zaino_rules() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let home = tmp.path();
    let rules_path = home.join(".codex/rules/zaino.rules");
    write_file(home, ".zaino/settings.toml", b"default_policy = \"p\"\n")?;
    write_file(
        home,
        ".zaino/policies/p.toml",
        b"name = \"P\"\nmode = \"default\"\ndeny = [\"Bash(git ${SYNTH_POLICY_ARG})\"]\n",
    )?;

    let first = daemon_cmd(&tmp)
        .env(ENV_MACHINE, "office")
        .env("SYNTH_POLICY_ARG", "push")
        .arg("generate")
        .output()?;
    assert!(first.status.success(), "{}", stderr_text(&first));
    let original = fs::read_to_string(&rules_path)?;
    assert!(original.contains("\"push\""), "{original}");

    // Re-generate without SYNTH_POLICY_ARG: zaino.rules must stay on disk.
    let second = daemon_cmd(&tmp)
        .env(ENV_MACHINE, "office")
        .env_remove("SYNTH_POLICY_ARG")
        .arg("generate")
        .output()?;
    assert!(
        !second.status.success() || stderr_text(&second).contains("SYNTH_POLICY_ARG"),
        "{}",
        stderr_text(&second)
    );
    assert_eq!(fs::read_to_string(&rules_path)?, original);
    Ok(())
}

fn run_installed_hook(tmp: &TempDir, settings: &std::path::Path) -> anyhow::Result<String> {
    let native: Value = serde_json::from_slice(&fs::read(settings)?)?;
    let handler = &native["hooks"]["SessionStart"][0]["hooks"][0];
    let command = serde_json::from_value::<String>(handler["command"].clone())?;
    let args = serde_json::from_value::<Vec<String>>(handler["args"].clone())?;
    let installed = args
        .last()
        .ok_or_else(|| anyhow::anyhow!("hook script argument"))?;
    assert!(
        std::path::Path::new(installed).starts_with(tmp.path().join("data/approved-hook-scripts"))
    );
    let output = std::process::Command::new(command).args(args).output()?;
    assert!(output.status.success(), "{}", stderr_text(&output));
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn check_override_with_pending_hook(tmp: &TempDir, store: &std::path::Path) -> anyhow::Result<()> {
    let home = tmp.path(); // An override can write independent settings while an unapproved hook stays pending.
    let drifted = json!({"hooks": {"SessionStart": [{"hooks": [
        {"type": "command", "command": "echo hand-edited-fixture"}
    ]}]}});
    write_file(
        home,
        ".claude/settings.json",
        &serde_json::to_vec(&drifted)?,
    )?;
    write_file(
        store,
        "hooks/installed.toml",
        b"harnesses = [\"claude\"]\nevent = \"SessionStart\"\ncommand = \"echo proposed-fixture\"\n",
    )?;
    write_file(
        store,
        "settings.toml",
        b"[claude]\nspinnerTipsEnabled = false\n",
    )?;
    let forced = daemon_cmd(tmp)
        .env(ENV_MACHINE, "office")
        .args(["generate", "--overwrite"])
        .arg(home.join(".claude/settings.json"))
        .output()?;
    assert!(forced.status.success(), "{}", stderr_text(&forced));
    assert!(stderr_text(&forced).contains("Pending approval"));
    let retained: Value = serde_json::from_slice(&fs::read(home.join(".claude/settings.json"))?)?;
    assert_eq!(retained["hooks"], drifted["hooks"]);
    assert_eq!(retained["spinnerTipsEnabled"], false);
    Ok(())
}

fn check_snapshot_conflict(
    snapshots: &std::path::Path,
    settings: &std::path::Path,
    generate: impl FnOnce() -> std::io::Result<std::process::Output>,
) -> anyhow::Result<()> {
    // A conflicting file blocks the snapshot write before native settings can reference it.
    fs::write(snapshots, b"foreign fixture")?;
    let failed = generate()?;
    assert!(!failed.status.success(), "{}", stderr_text(&failed));
    assert!(stderr_text(&failed).contains("approved-hook-scripts"));
    assert_eq!(fs::read(snapshots)?, b"foreign fixture");
    assert!(!settings.exists());
    fs::remove_file(snapshots)?;
    Ok(())
}
