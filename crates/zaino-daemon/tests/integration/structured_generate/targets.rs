use std::collections::BTreeMap;
use std::fs;

use serde_json::{Value, json};
use tempfile::TempDir;
use zaino_config::{ManifestEntry, StateManifest, sha256_hex};
use zaino_daemon::ENV_MACHINE;

#[cfg(windows)]
use super::decode_ps_encoded_command;
use super::{daemon_cmd, stderr_text, stdout_text, write_file};

#[test]
fn generates_structured_targets_hook_translations_and_machine_overrides() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_structured_fixture(&store).expect("write structured fixture");

    let ws_out = crate::with_fixture_approval(daemon_cmd(&tmp).arg("generate"), daemon_cmd(&tmp))
        .expect("run generate workstation");
    assert!(ws_out.status.success(), "{}", stderr_text(&ws_out));
    let ws_err = stderr_text(&ws_out);
    assert!(ws_err.contains("03-legacy"), "stderr: {ws_err}");
    assert!(ws_err.contains("03-subagent"), "stderr: {ws_err}");
    assert!(ws_err.contains("06-legacy-sync"), "stderr: {ws_err}");

    let script = check_claude_targets(&tmp).expect("check claude targets");
    check_agy_targets(&tmp, &script).expect("check agy targets");

    // Machine override via ZAINO_MACHINE=vps switches policy and deep-merges settings.
    let vps_out = crate::with_fixture_approval(
        daemon_cmd(&tmp).env(ENV_MACHINE, "vps").arg("generate"),
        daemon_cmd(&tmp),
    )
    .expect("run generate vps");
    assert!(vps_out.status.success(), "{}", stderr_text(&vps_out));

    let vps_claude_json: Value = serde_json::from_str(
        &fs::read_to_string(tmp.path().join(".claude.json")).expect("read vps .claude.json"),
    )
    .expect("parse vps .claude.json");
    assert!(vps_claude_json["mcpServers"].get("04-vps-only").is_some());

    let vps_settings: Value = serde_json::from_str(
        &fs::read_to_string(tmp.path().join(".claude").join("settings.json"))
            .expect("read vps settings.json"),
    )
    .expect("parse vps settings.json");
    assert_eq!(
        vps_settings["permissions"],
        json!({ "defaultMode": "plan" })
    );
    assert_eq!(vps_settings["model"], json!("opus"));
    assert_eq!(
        vps_settings["env"],
        json!({ "BASE_FLAG": "1", "SHARED_FLAG": "from-vps" })
    );

    let vps_agy_cfg: Value = serde_json::from_str(
        &fs::read_to_string(
            tmp.path()
                .join(".gemini")
                .join("config")
                .join("config.json"),
        )
        .expect("read vps agy config.json"),
    )
    .expect("parse vps agy config.json");
    assert_eq!(
        vps_agy_cfg,
        json!({ "theme": "dark", "ui": { "density": "compact", "sound": true } })
    );
}

#[test]
fn partial_json_ownership_preserves_unrelated_keys_and_never_deletes_shared_files() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success());

    let native_user_json = tmp.path().join(".claude.json");
    let claude_settings_path = tmp.path().join(".claude").join("settings.json");
    let agy_config_path = tmp
        .path()
        .join(".gemini")
        .join("config")
        .join("config.json");

    fs::write(
        &native_user_json,
        "{\n  \"numStartups\": 99,\n  \"projects\": { \"/repo\": { \"trusted\": true } }\n}\n",
    )
    .expect("seed .claude.json");
    fs::create_dir_all(claude_settings_path.parent().expect("parent")).expect("mkdir .claude");
    fs::write(
        &claude_settings_path,
        "{\n  \"theme\": \"dark-daltonized\",\n  \"uiCustom\": [1, true, null]\n}\n",
    )
    .expect("seed claude settings.json");
    fs::create_dir_all(agy_config_path.parent().expect("parent")).expect("mkdir .gemini/config");
    let untouched_agy_bytes =
        "{\n  \"userPreference\": \"keep-exact-bytes\",\n  \"telemetry\": false\n}\n";
    fs::write(&agy_config_path, untouched_agy_bytes).expect("seed agy config.json");

    let store = tmp.path().join(".zaino");
    write_file(&store, "mcp/demo.toml", b"command = \"npx\"\n").expect("write mcp");
    write_file(
        &store,
        "settings.toml",
        b"default_policy = \"standard-dev\"\n\n[claude]\nmodel = \"sonnet\"\n",
    )
    .expect("write settings without [agy]");

    let first = crate::with_fixture_approval(daemon_cmd(&tmp).arg("generate"), daemon_cmd(&tmp))
        .expect("run first generate");
    assert!(first.status.success(), "{}", stderr_text(&first));

    check_preserved_preferences(
        &agy_config_path,
        untouched_agy_bytes,
        &native_user_json,
        &claude_settings_path,
    )
    .expect("check preserved preferences");

    // Add [agy] keys and regenerate -> merges [agy] while preserving `userPreference`.
    write_file(
        &store,
        "settings.toml",
        b"default_policy = \"standard-dev\"\n\n[claude]\nmodel = \"sonnet\"\n\n[agy]\ncompactMode = true\n",
    )
    .expect("update settings with [agy]");
    let second = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run second generate");
    assert!(second.status.success(), "{}", stderr_text(&second));

    let agy_cfg: Value =
        serde_json::from_str(&fs::read_to_string(&agy_config_path).expect("read agy config.json"))
            .expect("parse agy config.json");
    assert_eq!(agy_cfg["userPreference"], json!("keep-exact-bytes"));
    assert_eq!(agy_cfg["telemetry"], json!(false));
    assert_eq!(agy_cfg["compactMode"], json!(true));

    let manifest_path = tmp.path().join("data").join("state-manifest.json");
    let manifest =
        StateManifest::from_json_str(&fs::read_to_string(&manifest_path).expect("read manifest"))
            .expect("parse manifest");
    assert!(
        manifest
            .entries
            .get(&native_user_json)
            .and_then(|e| e.owned_sections.as_ref())
            .is_some_and(|s| s.contains_key("mcpServers"))
    );
    assert!(
        manifest
            .entries
            .get(&claude_settings_path)
            .and_then(|e| e.owned_sections.as_ref())
            .is_some_and(|s| s.contains_key("model") && s.contains_key("permissions"))
    );
    assert!(
        manifest
            .entries
            .get(&agy_config_path)
            .and_then(|e| e.owned_sections.as_ref())
            .is_some_and(|s| s.contains_key("compactMode"))
    );

    // Hand-edit `model` in ~/.claude/settings.json before deleting all structured Store entries.
    let mut edited_settings: Value = serde_json::from_str(
        &fs::read_to_string(&claude_settings_path).expect("read settings for drift"),
    )
    .expect("parse settings");
    edited_settings["model"] = json!("haiku");
    fs::write(
        &claude_settings_path,
        serde_json::to_string_pretty(&edited_settings).expect("serialize drifted settings"),
    )
    .expect("write drifted settings");

    fs::remove_file(store.join("mcp").join("demo.toml")).expect("delete mcp");
    fs::remove_file(store.join("settings.toml")).expect("delete settings.toml");

    let third = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run third generate");
    assert!(third.status.success(), "{}", stderr_text(&third));
    let third_out = stdout_text(&third);
    assert!(
        third_out.contains(&claude_settings_path.display().to_string()),
        "expected drifted settings path in stdout: {third_out}"
    );

    check_cleanup(
        &tmp,
        &native_user_json,
        &claude_settings_path,
        &agy_config_path,
    )
    .expect("check cleanup");

    check_forged_manifest_refusal(&tmp, &manifest_path, &claude_settings_path)
        .expect("check forged manifest refusal");
}

#[test]
fn generate_preserves_unowned_json_key_order_and_float_values() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let seeded_body = concat!(
        "{\n",
        "  \"zKey\": \"last-alpha\",\n",
        "  \"mFloat\": 0.12345678901234568,\n",
        "  \"aKey\": {\n",
        "    \"zNested\": 1,\n",
        "    \"aNested\": 2\n",
        "  }\n",
        "}\n"
    );

    let native_user_json = tmp.path().join(".claude.json");
    let claude_settings_path = tmp.path().join(".claude").join("settings.json");
    let agy_config_path = tmp
        .path()
        .join(".gemini")
        .join("config")
        .join("config.json");

    fs::write(&native_user_json, seeded_body).expect("seed .claude.json");
    fs::create_dir_all(claude_settings_path.parent().expect("parent")).expect("mkdir .claude");
    fs::write(&claude_settings_path, seeded_body).expect("seed claude settings.json");
    fs::create_dir_all(agy_config_path.parent().expect("parent")).expect("mkdir .gemini/config");
    fs::write(&agy_config_path, seeded_body).expect("seed agy config.json");

    let store = tmp.path().join(".zaino");
    write_file(&store, "mcp/demo.toml", b"command = \"npx\"\n").expect("write mcp");
    write_file(
        &store,
        "settings.toml",
        b"[claude]\nmodel = \"sonnet\"\n[agy]\ntheme = \"dark\"\n",
    )
    .expect("write settings.toml");

    let out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate");
    assert!(out.status.success(), "{}", stderr_text(&out));

    for path in [&native_user_json, &claude_settings_path, &agy_config_path] {
        let raw = fs::read_to_string(path).expect("read regenerated shared json");
        let first_key = raw.find("\"zKey\"").expect("zKey");
        let mid_float = raw.find("\"mFloat\"").expect("mFloat");
        let last_key = raw.find("\"aKey\"").expect("aKey");
        let inner_one = raw.find("\"zNested\"").expect("zNested");
        let inner_two = raw.find("\"aNested\"").expect("aNested");
        assert!(
            first_key < mid_float,
            "expected zKey before mFloat in {raw}"
        );
        assert!(mid_float < last_key, "expected mFloat before aKey in {raw}");
        assert!(
            inner_one < inner_two,
            "expected zNested before aNested in {raw}"
        );
        assert!(
            raw.contains("0.12345678901234568"),
            "expected float roundtrip in {raw}"
        );
    }
}
#[expect(
    clippy::too_many_lines,
    reason = "Flat fixture writer seeding the TOML store files for the structured-target test (151/150 lines)"
)]
fn write_structured_fixture(store: &std::path::Path) -> anyhow::Result<()> {
    use anyhow::Context as _;
    write_file(
        store,
        "mcp/01-local.toml",
        br#"
command = "npx"
args = ["-y", "local-mcp"]

[env]
LOCAL_KEY = "plain-value"
"#,
    )
    .context("write local mcp")?;
    write_file(
        store,
        "mcp/02-remote.toml",
        br#"
url = "https://mcp.example.com/mcp"

[headers]
X-Mode = "streamable"
"#,
    )
    .context("write remote http mcp")?;
    write_file(
        store,
        "mcp/03-legacy.toml",
        br#"
transport = "sse"
url = "https://legacy.example.com/sse"
"#,
    )
    .context("write legacy sse mcp")?;
    write_file(
        store,
        "mcp/04-vps-only.toml",
        br#"
machines = ["vps"]
command = "vps-mcp"
"#,
    )
    .context("write vps mcp")?;

    write_file(
        store,
        "policies/custom-dev.toml",
        br#"
name = "Custom Dev"
description = "Custom edit policy"
mode = "accept_edits"
allow = ["Bash(cargo test*)"]
ask = ["Bash(git push *)"]
deny = ["Read(~/.claude.json)"]
"#,
    )
    .context("write custom policy")?;

    write_file(
        store,
        "hooks/scripts/bash-guard.js",
        b"console.log('{}');\n",
    )
    .context("write hook script")?;
    write_file(store, "hooks/scripts/sync.sh", b"#!/bin/sh\n")
        .context("write legacy sync script")?;

    write_file(
        store,
        "hooks/01-shell.toml",
        br#"
event = "PreToolUse"
tool = "shell"
timeout = 45

[command]
runtime = "node"
script = "bash-guard.js"
args = ["--agent={harness}"]
"#,
    )
    .context("write shell hook")?;
    write_file(
        store,
        "hooks/02-edit.toml",
        br#"
event = "PostToolUse"
tool = "edit"
command = "echo edited-{harness}"
"#,
    )
    .context("write edit hook")?;
    write_file(
        store,
        "hooks/03-subagent.toml",
        br#"
harnesses = ["claude", "agy"]
event = "PreToolUse"
tool = "subagent"
command = "echo subagent"
"#,
    )
    .context("write subagent hook")?;
    write_file(
        store,
        "hooks/04-start.toml",
        br#"
event = "SessionStart"
command = "echo hello-{harness}"
"#,
    )
    .context("write start hook")?;
    write_file(
        store,
        "hooks/05-stop.toml",
        br#"
event = "SessionEnd"
command = "echo bye-{harness}"
"#,
    )
    .context("write stop hook")?;
    write_file(
        store,
        "hooks/06-legacy-sync.toml",
        br#"
event = "SessionEnd"

[command]
script = "sync.sh"
"#,
    )
    .context("write legacy sync hook")?;

    write_file(
        store,
        "settings.toml",
        br#"
default_policy = "custom-dev"

[claude]
model = "sonnet"
disableAllHooks = false

[claude.env]
BASE_FLAG = "1"
SHARED_FLAG = "from-base"

[agy]
theme = "dark"

[agy.ui]
density = "compact"
sound = false

[machines.vps]
default_policy = "readonly-audit"

[machines.vps.claude]
model = "opus"

[machines.vps.claude.env]
SHARED_FLAG = "from-vps"

[machines.vps.agy.ui]
sound = true
"#,
    )
    .context("write settings.toml")?;
    Ok(())
}

fn check_claude_targets(tmp: &TempDir) -> anyhow::Result<std::path::PathBuf> {
    use anyhow::Context as _;
    let claude_json: Value = serde_json::from_str(
        &fs::read_to_string(tmp.path().join(".claude.json")).context("read .claude.json")?,
    )
    .context("parse .claude.json")?;
    assert!(claude_json["mcpServers"].get("01-local").is_some());
    assert_eq!(
        claude_json["mcpServers"]["02-remote"]["type"],
        json!("http")
    );
    assert_eq!(claude_json["mcpServers"]["03-legacy"]["type"], json!("sse"));
    assert!(claude_json["mcpServers"].get("04-vps-only").is_none());

    let claude_settings: Value = serde_json::from_str(
        &fs::read_to_string(tmp.path().join(".claude").join("settings.json"))
            .context("read claude settings.json")?,
    )
    .context("parse claude settings.json")?;
    assert_eq!(
        claude_settings["permissions"],
        json!({
            "defaultMode": "acceptEdits",
            "allow": ["Bash(cargo test*)"],
            "ask": ["Bash(git push *)"],
            "deny": ["Read(~/.claude.json)"]
        })
    );
    assert_eq!(claude_settings["model"], json!("sonnet"));
    assert_eq!(claude_settings["disableAllHooks"], json!(false));
    assert_eq!(
        claude_settings["env"],
        json!({ "BASE_FLAG": "1", "SHARED_FLAG": "from-base" })
    );
    assert_eq!(
        claude_settings["hooks"]["PreToolUse"][0]["matcher"],
        json!("Bash|PowerShell")
    );
    let expected_claude_script = std::path::PathBuf::from(
        claude_settings["hooks"]["PreToolUse"][0]["hooks"][0]["args"][0]
            .as_str()
            .context("script path")?,
    );
    assert!(expected_claude_script.starts_with(tmp.path().join("data/approved-hook-scripts")));
    assert!(expected_claude_script.ends_with("bash-guard.js"));
    assert_eq!(
        fs::read(&expected_claude_script).context("approved script")?,
        b"console.log('{}');\n"
    );
    assert_eq!(
        claude_settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
        json!("node")
    );
    assert_eq!(
        claude_settings["hooks"]["PreToolUse"][0]["hooks"][0]["args"],
        json!([expected_claude_script.to_string_lossy(), "--agent=claude"])
    );
    assert_eq!(
        claude_settings["hooks"]["PreToolUse"][1]["matcher"],
        json!("Agent|Task")
    );
    assert_eq!(
        claude_settings["hooks"]["PostToolUse"][0]["matcher"],
        json!("Edit|Write")
    );
    assert!(
        claude_settings["hooks"]["SessionStart"][0]
            .get("matcher")
            .is_none()
    );
    assert!(
        claude_settings["hooks"]["SessionEnd"][0]
            .get("matcher")
            .is_none()
    );
    Ok(expected_claude_script)
}

fn check_agy_targets(
    tmp: &TempDir,
    #[cfg_attr(
        not(windows),
        expect(unused_variables, reason = "only the Windows hook command embeds it")
    )]
    expected_claude_script: &std::path::Path,
) -> anyhow::Result<()> {
    use anyhow::Context as _;
    let agy_mcp: Value = serde_json::from_str(
        &fs::read_to_string(
            tmp.path()
                .join(".gemini")
                .join("config")
                .join("mcp_config.json"),
        )
        .context("read agy mcp_config.json")?,
    )
    .context("parse agy mcp_config.json")?;
    assert!(agy_mcp["mcpServers"].get("01-local").is_some());
    assert_eq!(
        agy_mcp["mcpServers"]["02-remote"]["url"],
        json!("https://mcp.example.com/mcp")
    );
    assert!(agy_mcp["mcpServers"]["02-remote"].get("type").is_none());
    assert!(agy_mcp["mcpServers"].get("03-legacy").is_none());

    let agy_hooks: Value = serde_json::from_str(
        &fs::read_to_string(tmp.path().join(".gemini").join("config").join("hooks.json"))
            .context("read agy hooks.json")?,
    )
    .context("parse agy hooks.json")?;
    assert_eq!(
        agy_hooks["01-shell"]["PreToolUse"][0]["matcher"],
        json!("run_command")
    );
    assert_eq!(
        agy_hooks["02-edit"]["PostToolUse"][0]["matcher"],
        json!("write_to_file|replace_file_content|multi_replace_file_content")
    );
    assert!(agy_hooks["04-start"]["SessionStart"].is_array());
    assert!(
        agy_hooks["04-start"]["SessionStart"][0]
            .get("matcher")
            .is_none()
    );
    assert!(agy_hooks["05-stop"]["Stop"].is_array());
    assert!(agy_hooks.get("03-subagent").is_none());
    assert!(agy_hooks.get("06-legacy-sync").is_none());

    #[cfg(windows)]
    {
        let wrapped_shell = agy_hooks["01-shell"]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .context("shell command string")?;
        let decoded_shell = decode_ps_encoded_command(wrapped_shell)
            .map_err(anyhow::Error::msg)
            .context("decode PowerShell -EncodedCommand")?;
        assert_eq!(
            decoded_shell,
            format!(
                "& 'node' '{}' '--agent=agy'; if (-not $?) {{ if ($LASTEXITCODE) {{ exit $LASTEXITCODE }}; exit 1 }}; exit $LASTEXITCODE",
                expected_claude_script.to_string_lossy()
            )
        );
        let wrapped_start = agy_hooks["04-start"]["SessionStart"][0]["command"]
            .as_str()
            .context("start command string")?;
        assert_eq!(
            decode_ps_encoded_command(wrapped_start)
                .map_err(anyhow::Error::msg)
                .context("decode inline command")?,
            "echo hello-agy"
        );
    }

    let agy_config: Value = serde_json::from_str(
        &fs::read_to_string(
            tmp.path()
                .join(".gemini")
                .join("config")
                .join("config.json"),
        )
        .context("read agy config.json")?,
    )
    .context("parse agy config.json")?;
    assert_eq!(
        agy_config,
        json!({ "theme": "dark", "ui": { "density": "compact", "sound": false } })
    );
    assert!(agy_config.get("permissions").is_none());
    Ok(())
}

fn check_preserved_preferences(
    agy_config_path: &std::path::Path,
    untouched_agy_bytes: &str,
    native_user_json: &std::path::Path,
    claude_settings_path: &std::path::Path,
) -> anyhow::Result<()> {
    use anyhow::Context as _;
    // Without [agy], ~/.gemini/config/config.json stays untouched byte-for-byte.
    assert_eq!(
        fs::read_to_string(agy_config_path).context("read untouched agy config")?,
        untouched_agy_bytes
    );

    let c_json: Value =
        serde_json::from_str(&fs::read_to_string(native_user_json).context("read .claude.json")?)
            .context("parse .claude.json")?;
    assert_eq!(c_json["numStartups"], json!(99));
    assert_eq!(c_json["projects"], json!({ "/repo": { "trusted": true } }));
    assert!(c_json["mcpServers"].get("demo").is_some());

    let c_settings: Value = serde_json::from_str(
        &fs::read_to_string(claude_settings_path).context("read settings.json")?,
    )
    .context("parse settings.json")?;
    assert_eq!(c_settings["theme"], json!("dark-daltonized"));
    assert_eq!(c_settings["uiCustom"], json!([1, true, null]));
    assert_eq!(c_settings["model"], json!("sonnet"));
    assert_eq!(c_settings["permissions"], json!({ "defaultMode": "auto" }));
    Ok(())
}

fn check_cleanup(
    tmp: &TempDir,
    native_user_json: &std::path::Path,
    claude_settings_path: &std::path::Path,
    agy_config_path: &std::path::Path,
) -> anyhow::Result<()> {
    use anyhow::Context as _;
    // Shared JSON files were NEVER deleted; non-drifted owned keys removed; drifted `model` preserved.
    assert!(native_user_json.exists());
    assert!(claude_settings_path.exists());
    assert!(agy_config_path.exists());
    assert!(
        !tmp.path()
            .join(".gemini")
            .join("config")
            .join("mcp_config.json")
            .exists(),
        "standalone agy mcp_config.json must be removed when stale"
    );

    let after_clean_cjson: Value =
        serde_json::from_str(&fs::read_to_string(native_user_json).context("read .claude.json")?)
            .context("parse .claude.json")?;
    assert!(after_clean_cjson.get("mcpServers").is_none());
    assert_eq!(after_clean_cjson["numStartups"], json!(99));

    let after_clean_settings: Value = serde_json::from_str(
        &fs::read_to_string(claude_settings_path).context("read settings.json")?,
    )
    .context("parse settings.json")?;
    assert!(after_clean_settings.get("permissions").is_none());
    assert_eq!(after_clean_settings["model"], json!("haiku"));
    assert_eq!(after_clean_settings["theme"], json!("dark-daltonized"));

    let after_clean_agy: Value =
        serde_json::from_str(&fs::read_to_string(agy_config_path).context("read agy config.json")?)
            .context("parse agy config.json")?;
    assert!(after_clean_agy.get("compactMode").is_none());
    assert_eq!(after_clean_agy["userPreference"], json!("keep-exact-bytes"));
    Ok(())
}

fn check_forged_manifest_refusal(
    tmp: &TempDir,
    manifest_path: &std::path::Path,
    claude_settings_path: &std::path::Path,
) -> anyhow::Result<()> {
    use anyhow::Context as _;
    // Forged partial manifest entry outside allowed targets fails closed without deleting target.
    let outside_json = tmp.path().join("outside.json");
    fs::write(&outside_json, "{\"keep\":true}\n").context("write outside json")?;
    let mut forged = StateManifest::from_json_str(
        &fs::read_to_string(manifest_path).context("read current manifest")?,
    )
    .context("parse manifest")?;
    forged.entries.insert(
        outside_json.clone(),
        ManifestEntry {
            harness: "claude".to_owned(),
            sources: vec!["settings.toml".to_owned()],
            content_hash: sha256_hex(b"{}"),
            owned_sections: Some(BTreeMap::from([("keep".to_owned(), sha256_hex(b"true"))])),
            owned_sub_entries: None,
        },
    );
    fs::write(
        manifest_path,
        forged
            .to_json_string()
            .context("serialize forged manifest")?,
    )
    .context("write forged manifest")?;
    let forged_out = daemon_cmd(tmp)
        .arg("generate")
        .output()
        .context("run generate with forged partial manifest")?;
    assert!(!forged_out.status.success());
    assert!(stderr_text(&forged_out).contains("outside.json"));
    assert_eq!(
        fs::read_to_string(&outside_json).context("outside json preserved")?,
        "{\"keep\":true}\n"
    );

    // Forged non-partial entry pointing at a shared JSON file inside ~/.claude must also fail closed.
    let mut forged_whole = StateManifest::from_json_str(
        &fs::read_to_string(manifest_path).context("read manifest before forged whole")?,
    )
    .context("parse manifest")?;
    let settings_bytes = fs::read(claude_settings_path).context("read claude settings")?;
    forged_whole.entries.insert(
        claude_settings_path.to_owned(),
        ManifestEntry {
            harness: "claude".to_owned(),
            sources: vec!["settings.toml".to_owned()],
            content_hash: sha256_hex(&settings_bytes),
            owned_sections: None,
            owned_sub_entries: None,
        },
    );
    fs::write(
        manifest_path,
        forged_whole
            .to_json_string()
            .context("serialize forged whole manifest")?,
    )
    .context("write forged whole manifest")?;
    let forged_whole_out = daemon_cmd(tmp)
        .arg("generate")
        .output()
        .context("run generate with forged whole shared json entry")?;
    assert!(!forged_whole_out.status.success());
    assert!(stderr_text(&forged_whole_out).contains("settings.json"));
    assert!(claude_settings_path.exists());
    Ok(())
}
