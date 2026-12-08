use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};
use tempfile::TempDir;
use zaino_config::{MachineName, ManifestEntry, StateManifest, init_store, sha256_hex};
use zaino_daemon::{
    DaemonPaths, ENV_CONFIG_DIR, ENV_DATA_DIR, ENV_HOME, ENV_MACHINE, ENV_STORE_DIR, GenerateError,
    GenerateWarning, PathOverrides, run_generate,
};

fn daemon_cmd(tmp: &TempDir) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_zaino-daemon"));
    cmd.env_remove(ENV_HOME)
        .env_remove(ENV_STORE_DIR)
        .env_remove(ENV_CONFIG_DIR)
        .env_remove(ENV_DATA_DIR)
        .env_remove(ENV_MACHINE)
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

fn write_file(root: &Path, rel: &str, bytes: &[u8]) -> std::io::Result<()> {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, bytes)
}

#[cfg(windows)]
fn decode_ps_encoded_command(wrapped: &str) -> Result<String, String> {
    use base64::Engine as _;

    let b64 = wrapped
        .strip_prefix("powershell.exe -NoProfile -NonInteractive -EncodedCommand ")
        .ok_or_else(|| format!("missing PowerShell -EncodedCommand prefix: {wrapped}"))?;
    let utf16_le = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|err| format!("invalid base64: {err}"))?;
    let (chunks, rem) = utf16_le.as_chunks::<2>();
    if !rem.is_empty() {
        return Err(format!("odd UTF-16LE byte count: {}", utf16_le.len()));
    }
    let units: Vec<u16> = chunks
        .iter()
        .map(|&pair| u16::from_le_bytes(pair))
        .collect();
    String::from_utf16(&units).map_err(|err| format!("invalid UTF-16LE: {err}"))
}

#[test]
fn generates_structured_targets_hook_translations_and_machine_overrides() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_file(
        &store,
        "mcp/01-local.toml",
        br#"
command = "npx"
args = ["-y", "local-mcp"]

[env]
LOCAL_KEY = "plain-value"
"#,
    )
    .expect("write local mcp");
    write_file(
        &store,
        "mcp/02-remote.toml",
        br#"
url = "https://mcp.example.com/mcp"

[headers]
X-Mode = "streamable"
"#,
    )
    .expect("write remote http mcp");
    write_file(
        &store,
        "mcp/03-legacy.toml",
        br#"
transport = "sse"
url = "https://legacy.example.com/sse"
"#,
    )
    .expect("write legacy sse mcp");
    write_file(
        &store,
        "mcp/04-vps-only.toml",
        br#"
machines = ["vps"]
command = "vps-mcp"
"#,
    )
    .expect("write vps mcp");

    write_file(
        &store,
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
    .expect("write custom policy");

    write_file(
        &store,
        "hooks/scripts/bash-guard.js",
        b"console.log('{}');\n",
    )
    .expect("write hook script");
    write_file(&store, "hooks/scripts/sync.sh", b"#!/bin/sh\n").expect("write legacy sync script");

    write_file(
        &store,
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
    .expect("write shell hook");
    write_file(
        &store,
        "hooks/02-edit.toml",
        br#"
event = "PostToolUse"
tool = "edit"
command = "echo edited-{harness}"
"#,
    )
    .expect("write edit hook");
    write_file(
        &store,
        "hooks/03-subagent.toml",
        br#"
harnesses = ["claude", "agy"]
event = "PreToolUse"
tool = "subagent"
command = "echo subagent"
"#,
    )
    .expect("write subagent hook");
    write_file(
        &store,
        "hooks/04-start.toml",
        br#"
event = "SessionStart"
command = "echo hello-{harness}"
"#,
    )
    .expect("write start hook");
    write_file(
        &store,
        "hooks/05-stop.toml",
        br#"
event = "SessionEnd"
command = "echo bye-{harness}"
"#,
    )
    .expect("write stop hook");
    write_file(
        &store,
        "hooks/06-legacy-sync.toml",
        br#"
event = "SessionEnd"

[command]
script = "sync.sh"
"#,
    )
    .expect("write legacy sync hook");

    write_file(
        &store,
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
    .expect("write settings.toml");

    let ws_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate workstation");
    assert!(ws_out.status.success(), "{}", stderr_text(&ws_out));
    let ws_err = stderr_text(&ws_out);
    assert!(ws_err.contains("03-legacy"), "stderr: {ws_err}");
    assert!(ws_err.contains("03-subagent"), "stderr: {ws_err}");
    assert!(ws_err.contains("06-legacy-sync"), "stderr: {ws_err}");

    let claude_json: Value = serde_json::from_str(
        &fs::read_to_string(tmp.path().join(".claude.json")).expect("read .claude.json"),
    )
    .expect("parse .claude.json");
    assert!(claude_json["mcpServers"].get("01-local").is_some());
    assert_eq!(
        claude_json["mcpServers"]["02-remote"]["type"],
        json!("http")
    );
    assert_eq!(claude_json["mcpServers"]["03-legacy"]["type"], json!("sse"));
    assert!(claude_json["mcpServers"].get("04-vps-only").is_none());

    let claude_settings: Value = serde_json::from_str(
        &fs::read_to_string(tmp.path().join(".claude").join("settings.json"))
            .expect("read claude settings.json"),
    )
    .expect("parse claude settings.json");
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
    let expected_claude_script = store.join("hooks").join("scripts").join("bash-guard.js");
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

    let agy_mcp: Value = serde_json::from_str(
        &fs::read_to_string(
            tmp.path()
                .join(".gemini")
                .join("config")
                .join("mcp_config.json"),
        )
        .expect("read agy mcp_config.json"),
    )
    .expect("parse agy mcp_config.json");
    assert!(agy_mcp["mcpServers"].get("01-local").is_some());
    assert_eq!(
        agy_mcp["mcpServers"]["02-remote"]["url"],
        json!("https://mcp.example.com/mcp")
    );
    assert!(agy_mcp["mcpServers"]["02-remote"].get("type").is_none());
    assert!(agy_mcp["mcpServers"].get("03-legacy").is_none());

    let agy_hooks: Value = serde_json::from_str(
        &fs::read_to_string(tmp.path().join(".gemini").join("config").join("hooks.json"))
            .expect("read agy hooks.json"),
    )
    .expect("parse agy hooks.json");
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
            .expect("shell command string");
        let decoded_shell =
            decode_ps_encoded_command(wrapped_shell).expect("decode PowerShell -EncodedCommand");
        let expected_script = store.join("hooks").join("scripts").join("bash-guard.js");
        assert_eq!(
            decoded_shell,
            format!(
                "& 'node' '{}' '--agent=agy'; if (-not $?) {{ if ($LASTEXITCODE) {{ exit $LASTEXITCODE }}; exit 1 }}; exit $LASTEXITCODE",
                expected_script.to_string_lossy()
            )
        );
        let wrapped_start = agy_hooks["04-start"]["SessionStart"][0]["command"]
            .as_str()
            .expect("start command string");
        assert_eq!(
            decode_ps_encoded_command(wrapped_start).expect("decode inline command"),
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
        .expect("read agy config.json"),
    )
    .expect("parse agy config.json");
    assert_eq!(
        agy_config,
        json!({ "theme": "dark", "ui": { "density": "compact", "sound": false } })
    );
    assert!(agy_config.get("permissions").is_none());

    // Machine override via ZAINO_MACHINE=vps switches policy and deep-merges settings.
    let vps_out = daemon_cmd(&tmp)
        .env(ENV_MACHINE, "vps")
        .arg("generate")
        .output()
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

    let claude_json_path = tmp.path().join(".claude.json");
    let claude_settings_path = tmp.path().join(".claude").join("settings.json");
    let agy_config_path = tmp
        .path()
        .join(".gemini")
        .join("config")
        .join("config.json");

    fs::write(
        &claude_json_path,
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

    let first = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run first generate");
    assert!(first.status.success(), "{}", stderr_text(&first));

    // Without [agy], ~/.gemini/config/config.json stays untouched byte-for-byte.
    assert_eq!(
        fs::read_to_string(&agy_config_path).expect("read untouched agy config"),
        untouched_agy_bytes
    );

    let c_json: Value =
        serde_json::from_str(&fs::read_to_string(&claude_json_path).expect("read .claude.json"))
            .expect("parse .claude.json");
    assert_eq!(c_json["numStartups"], json!(99));
    assert_eq!(c_json["projects"], json!({ "/repo": { "trusted": true } }));
    assert!(c_json["mcpServers"].get("demo").is_some());

    let c_settings: Value = serde_json::from_str(
        &fs::read_to_string(&claude_settings_path).expect("read settings.json"),
    )
    .expect("parse settings.json");
    assert_eq!(c_settings["theme"], json!("dark-daltonized"));
    assert_eq!(c_settings["uiCustom"], json!([1, true, null]));
    assert_eq!(c_settings["model"], json!("sonnet"));
    assert_eq!(c_settings["permissions"], json!({ "defaultMode": "auto" }));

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
            .get(&claude_json_path)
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

    // Shared JSON files were NEVER deleted; non-drifted owned keys removed; drifted `model` preserved.
    assert!(claude_json_path.exists());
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
        serde_json::from_str(&fs::read_to_string(&claude_json_path).expect("read .claude.json"))
            .expect("parse .claude.json");
    assert!(after_clean_cjson.get("mcpServers").is_none());
    assert_eq!(after_clean_cjson["numStartups"], json!(99));

    let after_clean_settings: Value = serde_json::from_str(
        &fs::read_to_string(&claude_settings_path).expect("read settings.json"),
    )
    .expect("parse settings.json");
    assert!(after_clean_settings.get("permissions").is_none());
    assert_eq!(after_clean_settings["model"], json!("haiku"));
    assert_eq!(after_clean_settings["theme"], json!("dark-daltonized"));

    let after_clean_agy: Value =
        serde_json::from_str(&fs::read_to_string(&agy_config_path).expect("read agy config.json"))
            .expect("parse agy config.json");
    assert!(after_clean_agy.get("compactMode").is_none());
    assert_eq!(after_clean_agy["userPreference"], json!("keep-exact-bytes"));

    // Forged partial manifest entry outside allowed targets fails closed without deleting target.
    let outside_json = tmp.path().join("outside.json");
    fs::write(&outside_json, "{\"keep\":true}\n").expect("write outside json");
    let mut forged = StateManifest::from_json_str(
        &fs::read_to_string(&manifest_path).expect("read current manifest"),
    )
    .expect("parse manifest");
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
        &manifest_path,
        forged.to_json_string().expect("serialize forged manifest"),
    )
    .expect("write forged manifest");
    let forged_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate with forged partial manifest");
    assert!(!forged_out.status.success());
    assert!(stderr_text(&forged_out).contains("outside.json"));
    assert_eq!(
        fs::read_to_string(&outside_json).expect("outside json preserved"),
        "{\"keep\":true}\n"
    );

    // Forged non-partial entry pointing at a shared JSON file inside ~/.claude must also fail closed.
    let mut forged_whole = StateManifest::from_json_str(
        &fs::read_to_string(&manifest_path).expect("read manifest before forged whole"),
    )
    .expect("parse manifest");
    let settings_bytes = fs::read(&claude_settings_path).expect("read claude settings");
    forged_whole.entries.insert(
        claude_settings_path.clone(),
        ManifestEntry {
            harness: "claude".to_owned(),
            sources: vec!["settings.toml".to_owned()],
            content_hash: sha256_hex(&settings_bytes),
            owned_sections: None,
            owned_sub_entries: None,
        },
    );
    fs::write(
        &manifest_path,
        forged_whole
            .to_json_string()
            .expect("serialize forged whole manifest"),
    )
    .expect("write forged whole manifest");
    let forged_whole_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate with forged whole shared json entry");
    assert!(!forged_whole_out.status.success());
    assert!(stderr_text(&forged_whole_out).contains("settings.json"));
    assert!(claude_settings_path.exists());
}

#[test]
fn env_var_matrix_covers_precedence_escaping_markdown_passthrough_and_per_entry_failures() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success());

    let store = tmp.path().join(".zaino");
    // Markdown bodies must never scan or expand ${VAR}.
    write_file(
        &store,
        "rules/docs.md",
        b"# Docs\n\nKeep ${MISSING_MD_VAR} and ${SHARED_VAR} and $${LITERAL_MD} verbatim.\n",
    )
    .expect("write rule");
    write_file(
        &store,
        "skills/demo/SKILL.md",
        b"---\nname: demo\n---\n\nSkill mentions ${MISSING_SKILL_VAR}.\n",
    )
    .expect("write skill");

    write_file(
        &store,
        "mcp/good.toml",
        br#"
command = "npx"
args = ["--token=${SHARED_VAR}"]

[env]
FROM_DOTENV = "${DOTENV_ONLY}"
ESCAPED = "$${LITERAL_VAR}"
"#,
    )
    .expect("write good mcp");
    write_file(
        &store,
        "mcp/broken.toml",
        br#"
command = "npx"

[env]
BROKEN = "${MISSING_MCP_VAR}"
"#,
    )
    .expect("write broken mcp");

    write_file(
        &store,
        "hooks/good-hook.toml",
        br#"
event = "SessionStart"
command = "echo ${SHARED_VAR}-$${NO_EXPAND}"
"#,
    )
    .expect("write good hook");
    write_file(
        &store,
        "hooks/broken-hook.toml",
        br#"
event = "SessionEnd"
command = "echo ${MISSING_HOOK_VAR}"
"#,
    )
    .expect("write broken hook");

    write_file(
        &store,
        "settings.toml",
        br#"
default_policy = "standard-dev"

[claude]
model = "sonnet"
brokenKey = "${MISSING_SETTING_VAR}"

[claude.env]
PROC_WINS = "${SHARED_VAR}"
FROM_FILE = "${DOTENV_ONLY}"
LITERAL_VAL = "$${UNSET_ESCAPED}"
BROKEN_ENV = "${MISSING_CLAUDE_ENV_VAR}"

[agy]
okKey = "${DOTENV_ONLY}"
badAgyKey = "${MISSING_AGY_VAR}"
"#,
    )
    .expect("write settings.toml");

    // Local .env outside ~/.zaino in OS config dir.
    let env_file = tmp.path().join("config").join(".env");
    write_file(
        &tmp.path().join("config"),
        ".env",
        b"# local secrets\nSHARED_VAR=dotenv-shadowed-value\nexport DOTENV_ONLY='dotenv-only-secret'\n",
    )
    .expect("write .env");
    assert!(!store.join(".env").exists());
    assert!(env_file.exists());

    // Process env overrides SHARED_VAR while DOTENV_ONLY comes from .env.
    let out = daemon_cmd(&tmp)
        .env("SHARED_VAR", "proc-override-secret")
        .arg("generate")
        .output()
        .expect("run generate with partial missing vars");

    assert!(
        !out.status.success(),
        "missing env var entries must cause non-zero exit"
    );
    let out_str = stdout_text(&out);
    let err_str = stderr_text(&out);

    // Error output names every missing variable without leaking any actual secret value.
    for missing_var in [
        "MISSING_MCP_VAR",
        "MISSING_HOOK_VAR",
        "MISSING_SETTING_VAR",
        "MISSING_CLAUDE_ENV_VAR",
        "MISSING_AGY_VAR",
    ] {
        assert!(
            err_str.contains(missing_var),
            "stderr missing `{missing_var}`: {err_str}"
        );
    }
    for secret_val in [
        "proc-override-secret",
        "dotenv-only-secret",
        "dotenv-shadowed-value",
    ] {
        assert!(
            !out_str.contains(secret_val) && !err_str.contains(secret_val),
            "secret value `{secret_val}` leaked to CLI output"
        );
    }

    // Markdown files stay untouched.
    let claude_rule = fs::read_to_string(tmp.path().join(".claude").join("rules").join("docs.md"))
        .expect("read claude docs.md");
    assert!(claude_rule.contains("${MISSING_MD_VAR} and ${SHARED_VAR} and $${LITERAL_MD}"));
    let claude_skill = fs::read_to_string(
        tmp.path()
            .join(".claude")
            .join("skills")
            .join("demo")
            .join("SKILL.md"),
    )
    .expect("read claude skill");
    assert!(claude_skill.contains("${MISSING_SKILL_VAR}"));

    // Claude ~/.claude.json passes ${SHARED_VAR} & ${DOTENV_ONLY} through unchanged while unescaping $${LITERAL_VAR}.
    let claude_json: Value = serde_json::from_str(
        &fs::read_to_string(tmp.path().join(".claude.json")).expect("read .claude.json"),
    )
    .expect("parse .claude.json");
    assert_eq!(
        claude_json["mcpServers"]["good"]["args"],
        json!(["--token=${SHARED_VAR}"])
    );
    assert_eq!(
        claude_json["mcpServers"]["good"]["env"]["FROM_DOTENV"],
        json!("${DOTENV_ONLY}")
    );
    assert_eq!(
        claude_json["mcpServers"]["good"]["env"]["ESCAPED"],
        json!("${LITERAL_VAR}")
    );
    assert!(claude_json["mcpServers"].get("broken").is_none());

    // Claude ~/.claude/settings.json substitutes valid entries and omits broken ones.
    let claude_settings: Value = serde_json::from_str(
        &fs::read_to_string(tmp.path().join(".claude").join("settings.json"))
            .expect("read claude settings.json"),
    )
    .expect("parse claude settings.json");
    assert_eq!(claude_settings["model"], json!("sonnet"));
    assert!(claude_settings.get("brokenKey").is_none());
    assert_eq!(
        claude_settings["env"],
        json!({
            "PROC_WINS": "proc-override-secret",
            "FROM_FILE": "dotenv-only-secret",
            "LITERAL_VAL": "${UNSET_ESCAPED}"
        })
    );
    assert_eq!(
        claude_settings["hooks"]["SessionStart"][0]["hooks"][0]["command"],
        json!("echo proc-override-secret-${NO_EXPAND}")
    );
    assert!(claude_settings["hooks"].get("SessionEnd").is_none());

    // agy mcp_config.json, hooks.json, and config.json substitute valid entries and skip broken ones.
    let agy_mcp: Value = serde_json::from_str(
        &fs::read_to_string(
            tmp.path()
                .join(".gemini")
                .join("config")
                .join("mcp_config.json"),
        )
        .expect("read agy mcp_config.json"),
    )
    .expect("parse agy mcp_config.json");
    assert_eq!(
        agy_mcp["mcpServers"]["good"]["args"],
        json!(["--token=proc-override-secret"])
    );
    assert_eq!(
        agy_mcp["mcpServers"]["good"]["env"]["FROM_DOTENV"],
        json!("dotenv-only-secret")
    );
    assert_eq!(
        agy_mcp["mcpServers"]["good"]["env"]["ESCAPED"],
        json!("${LITERAL_VAR}")
    );
    assert!(agy_mcp["mcpServers"].get("broken").is_none());

    let agy_hooks: Value = serde_json::from_str(
        &fs::read_to_string(tmp.path().join(".gemini").join("config").join("hooks.json"))
            .expect("read agy hooks.json"),
    )
    .expect("parse agy hooks.json");
    assert!(agy_hooks.get("good-hook").is_some());
    assert!(agy_hooks.get("broken-hook").is_none());

    let agy_cfg: Value = serde_json::from_str(
        &fs::read_to_string(
            tmp.path()
                .join(".gemini")
                .join("config")
                .join("config.json"),
        )
        .expect("read agy config.json"),
    )
    .expect("parse agy config.json");
    assert_eq!(agy_cfg["okKey"], json!("dotenv-only-secret"));
    assert!(agy_cfg.get("badAgyKey").is_none());

    // All entries failing on an existing standalone target preserves the previous valid file.
    fs::remove_file(store.join("mcp").join("good.toml")).expect("remove good mcp");
    let all_fail_out = daemon_cmd(&tmp)
        .env("SHARED_VAR", "proc-override-secret")
        .arg("generate")
        .output()
        .expect("run generate when all mcp entries fail");
    assert!(!all_fail_out.status.success());
    assert!(
        tmp.path()
            .join(".gemini")
            .join("config")
            .join("mcp_config.json")
            .exists(),
        "pre-existing agy mcp_config.json must not be deleted when all entries fail"
    );

    // Malformed .env fails cleanly without printing values.
    fs::write(
        &env_file,
        "BAD_LINE_WITHOUT_EQUALS_OR_SECRET\nKEY=\"unclosed-val\n",
    )
    .expect("write malformed .env");
    let bad_env_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate with bad .env");
    assert!(!bad_env_out.status.success());
    let bad_env_err = stderr_text(&bad_env_out);
    assert!(bad_env_err.contains("line 1"), "stderr: {bad_env_err}");
    assert!(!bad_env_err.contains("unclosed-val"));
}

#[cfg(unix)]
#[test]
fn unix_substituted_files_get_0600_while_passthrough_stays_default() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success());

    let store = tmp.path().join(".zaino");
    write_file(
        &store,
        "mcp/svc.toml",
        b"command = \"npx\"\n[env]\nTOK = \"${UNIX_SECRET}\"\n",
    )
    .expect("write mcp");
    write_file(
        &store,
        "hooks/hk.toml",
        b"event = \"SessionStart\"\ncommand = \"echo ${UNIX_SECRET}\"\n",
    )
    .expect("write hook");
    write_file(
        &store,
        "settings.toml",
        b"[claude.env]\nTOK = \"${UNIX_SECRET}\"\n[agy]\nkey = \"${UNIX_SECRET}\"\n",
    )
    .expect("write settings.toml");

    let out = daemon_cmd(&tmp)
        .env("UNIX_SECRET", "unix-secret-value")
        .arg("generate")
        .output()
        .expect("run generate on unix");
    assert!(out.status.success(), "{}", stderr_text(&out));

    for path in [
        tmp.path().join(".claude").join("settings.json"),
        tmp.path()
            .join(".gemini")
            .join("config")
            .join("mcp_config.json"),
        tmp.path().join(".gemini").join("config").join("hooks.json"),
        tmp.path()
            .join(".gemini")
            .join("config")
            .join("config.json"),
    ] {
        let mode = fs::metadata(&path).expect("stat file").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "expected 0600 on {}", path.display());
    }

    let claude_json_mode = fs::metadata(tmp.path().join(".claude.json"))
        .expect("stat .claude.json")
        .permissions()
        .mode()
        & 0o777;
    assert_ne!(claude_json_mode, 0o600);
}

#[cfg(unix)]
#[test]
fn unix_manifest_gets_0600_and_daemon_dirs_get_0700() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_file(&store, "rules/plain.md", b"# Plain rule\n").expect("write rule");

    let gen_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate");
    assert!(gen_out.status.success(), "{}", stderr_text(&gen_out));

    let config_dir = tmp.path().join("config");
    let data_dir = tmp.path().join("data");
    let manifest_path = data_dir.join("state-manifest.json");

    let config_mode = fs::metadata(&config_dir)
        .expect("stat config dir")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        config_mode,
        0o700,
        "expected 0700 on {}",
        config_dir.display()
    );

    let data_mode = fs::metadata(&data_dir)
        .expect("stat data dir")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(data_mode, 0o700, "expected 0700 on {}", data_dir.display());

    let manifest_mode = fs::metadata(&manifest_path)
        .expect("stat manifest")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        manifest_mode,
        0o600,
        "expected 0600 on {}",
        manifest_path.display()
    );
}

#[cfg(unix)]
#[test]
fn unix_atomic_write_preserves_existing_0600_and_tightens_user_only() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let claude_json_path = tmp.path().join(".claude.json");
    let claude_rule_path = tmp.path().join(".claude").join("rules").join("plain.md");
    let claude_settings_path = tmp.path().join(".claude").join("settings.json");

    fs::write(&claude_json_path, "{\"user\":1}\n").expect("seed .claude.json");
    fs::set_permissions(&claude_json_path, fs::Permissions::from_mode(0o600))
        .expect("chmod .claude.json 0600");

    fs::create_dir_all(claude_rule_path.parent().expect("rules parent")).expect("mkdir rules");
    fs::write(&claude_rule_path, "# Old\n").expect("seed rule");
    fs::set_permissions(&claude_rule_path, fs::Permissions::from_mode(0o640))
        .expect("chmod rule 0640");

    fs::write(&claude_settings_path, "{\"theme\":\"dark\"}\n").expect("seed settings");
    fs::set_permissions(&claude_settings_path, fs::Permissions::from_mode(0o644))
        .expect("chmod settings 0644");

    let store = tmp.path().join(".zaino");
    write_file(
        &store,
        "mcp/pass.toml",
        b"command = \"npx\"\n[env]\nTOK = \"${R2_PASS}\"\n",
    )
    .expect("write mcp");
    write_file(&store, "rules/plain.md", b"# New plain rule\n").expect("write rule");
    write_file(
        &store,
        "settings.toml",
        b"[claude.env]\nTOK = \"${R2_SUB}\"\n",
    )
    .expect("write settings");

    let gen_out = daemon_cmd(&tmp)
        .env("R2_PASS", "pass-fixture-val")
        .env("R2_SUB", "sub-fixture-val")
        .arg("generate")
        .output()
        .expect("run generate");
    assert!(gen_out.status.success(), "{}", stderr_text(&gen_out));

    let claude_json_mode = fs::metadata(&claude_json_path)
        .expect("stat .claude.json")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(claude_json_mode, 0o600);

    let plain_rule_mode = fs::metadata(&claude_rule_path)
        .expect("stat plain.md")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(plain_rule_mode, 0o640);

    let settings_mode = fs::metadata(&claude_settings_path)
        .expect("stat settings.json")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(settings_mode, 0o600);
}

fn try_create_native_file_symlink(original: &Path, link: &Path) -> std::io::Result<bool> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(original, link)?;
        Ok(true)
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_file(original, link) {
            Ok(()) => Ok(true),
            // Creating file symlinks on Windows requires Developer Mode or SeCreateSymbolicLinkPrivilege (1314).
            Err(err)
                if err.kind() == std::io::ErrorKind::PermissionDenied
                    || err.raw_os_error() == Some(1314) =>
            {
                Ok(false)
            }
            Err(err) => Err(err),
        }
    }
}

fn create_native_dir_link(original: &Path, link: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(original, link)
    }
    #[cfg(windows)]
    {
        let output = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(original)
            .output()?;
        if !output.status.success() {
            return Err(std::io::Error::other(format!(
                "mklink /J failed: {}",
                String::from_utf8_lossy(&output.stderr)
            )));
        }
        Ok(())
    }
}

#[test]
fn atomic_write_preserves_symlinked_native_files() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let dotfiles = tmp.path().join("dotfiles");
    fs::create_dir_all(&dotfiles).expect("create dotfiles dir");
    let dot_claude_md = dotfiles.join("CLAUDE.md");
    let dot_settings = dotfiles.join("settings.json");
    fs::write(&dot_claude_md, "# old dotfile\n").expect("seed dot CLAUDE.md");
    fs::write(&dot_settings, "{\"theme\":\"user-dark\"}\n").expect("seed dot settings.json");

    let claude_dir = tmp.path().join(".claude");
    fs::create_dir_all(&claude_dir).expect("create .claude");
    let link_claude_md = claude_dir.join("CLAUDE.md");
    let link_settings = claude_dir.join("settings.json");
    if !try_create_native_file_symlink(&dot_claude_md, &link_claude_md)
        .expect("create CLAUDE.md symlink")
    {
        // Windows requires elevated privileges for file symlinks.
        return;
    }
    if !try_create_native_file_symlink(&dot_settings, &link_settings)
        .expect("create settings.json symlink")
    {
        // Windows requires elevated privileges for file symlinks.
        return;
    }

    let store = tmp.path().join(".zaino");
    write_file(
        &store,
        "rules/00-core.md",
        b"---\nroot: true\n---\n# Core Rule\n",
    )
    .expect("write root rule");
    write_file(&store, "settings.toml", b"[claude]\nmodel = \"opus\"\n")
        .expect("write settings.toml");

    let gen_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate");
    assert!(gen_out.status.success(), "{}", stderr_text(&gen_out));

    assert!(
        fs::symlink_metadata(&link_claude_md)
            .expect("lstat CLAUDE.md")
            .file_type()
            .is_symlink(),
        "CLAUDE.md symlink must be preserved"
    );
    assert!(
        fs::symlink_metadata(&link_settings)
            .expect("lstat settings.json")
            .file_type()
            .is_symlink(),
        "settings.json symlink must be preserved"
    );

    assert!(
        fs::read_to_string(&dot_claude_md)
            .expect("read dot CLAUDE.md")
            .contains("# Core Rule")
    );
    let parsed_settings: Value =
        serde_json::from_str(&fs::read_to_string(&dot_settings).expect("read dot settings.json"))
            .expect("parse dot settings.json");
    assert_eq!(parsed_settings["theme"], json!("user-dark"));
    assert_eq!(parsed_settings["model"], json!("opus"));

    let mut stray = Vec::new();
    collect_temp_artifacts(&dotfiles, &mut stray);
    assert_eq!(stray, Vec::<std::path::PathBuf>::new());
}

#[test]
fn atomic_write_through_linked_native_directory_preserves_link() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let dot_rules = tmp.path().join("dotfiles").join("rules");
    fs::create_dir_all(&dot_rules).expect("create dotfiles rules dir");
    let claude_dir = tmp.path().join(".claude");
    fs::create_dir_all(&claude_dir).expect("create .claude");
    let linked_rules = claude_dir.join("rules");
    create_native_dir_link(&dot_rules, &linked_rules).expect("link rules dir");

    let store = tmp.path().join(".zaino");
    write_file(&store, "rules/note.md", b"# Through Link\n").expect("write rule");

    let gen_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate");
    assert!(gen_out.status.success(), "{}", stderr_text(&gen_out));

    assert!(
        fs::symlink_metadata(&linked_rules)
            .expect("lstat linked rules dir")
            .file_type()
            .is_symlink(),
        "linked native rules dir must remain a link"
    );
    assert_eq!(
        fs::read_to_string(dot_rules.join("note.md")).expect("read dotfile note.md"),
        "# Through Link\n"
    );

    let mut stray = Vec::new();
    collect_temp_artifacts(&dot_rules, &mut stray);
    assert_eq!(stray, Vec::<std::path::PathBuf>::new());
}

#[test]
fn missing_var_preserves_previous_native_entries_across_all_targets_and_manifest() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_file(
        &store,
        "mcp/a.toml",
        br#"
command = "npx"
args = ["-y", "a-v1"]

[env]
TOK = "${VAR_A}"
"#,
    )
    .expect("write mcp a");
    write_file(
        &store,
        "mcp/b.toml",
        br#"
command = "npx"
args = ["-y", "b-v1"]

[env]
TOK = "${VAR_B}"
"#,
    )
    .expect("write mcp b");

    write_file(
        &store,
        "hooks/01-a.toml",
        br#"
event = "PreToolUse"
tool = "shell"
command = "echo a-${VAR_A}"
"#,
    )
    .expect("write hook a");
    write_file(
        &store,
        "hooks/02-b.toml",
        br#"
event = "PreToolUse"
tool = "shell"
command = "echo b-${VAR_B}"
"#,
    )
    .expect("write hook b");
    write_file(
        &store,
        "hooks/03-end-b.toml",
        br#"
event = "SessionEnd"
command = "echo end-${VAR_B}"
"#,
    )
    .expect("write hook end-b");

    write_file(
        &store,
        "settings.toml",
        br#"
[claude]
topA = "${VAR_A}"
topB = "${VAR_B}"

[claude.env]
KEY_A = "${VAR_A}"
KEY_B = "${VAR_B}"

[agy]
agyA = "${VAR_A}"
agyB = "${VAR_B}"
"#,
    )
    .expect("write settings.toml");

    // Run 1: both VAR_A and VAR_B set -> all entries generated cleanly.
    let run1 = daemon_cmd(&tmp)
        .env("VAR_A", "a1")
        .env("VAR_B", "b1")
        .arg("generate")
        .output()
        .expect("run1 generate");
    assert!(run1.status.success(), "{}", stderr_text(&run1));

    // Update mcp/a.toml so ~/.claude.json pass-through visibly updates A on Run 2.
    write_file(
        &store,
        "mcp/a.toml",
        br#"
command = "npx"
args = ["-y", "a-v2"]

[env]
TOK = "${VAR_A}"
"#,
    )
    .expect("update mcp a");

    // Run 2: VAR_A updated, VAR_B unset -> A updates, B's previous native entries survive.
    let run2 = daemon_cmd(&tmp)
        .env("VAR_A", "a2")
        .env_remove("VAR_B")
        .arg("generate")
        .output()
        .expect("run2 generate");
    assert!(!run2.status.success(), "run2 must fail when VAR_B missing");
    let run2_err = stderr_text(&run2);
    assert!(
        run2_err.contains("VAR_B"),
        "run2 stderr must name VAR_B: {run2_err}"
    );
    assert!(!run2_err.contains("a2"));
    assert!(!run2_err.contains("b1"));

    let claude_json: Value = serde_json::from_str(
        &fs::read_to_string(tmp.path().join(".claude.json")).expect("read .claude.json"),
    )
    .expect("parse .claude.json");
    assert_eq!(
        claude_json["mcpServers"]["a"]["args"],
        json!(["-y", "a-v2"])
    );
    assert_eq!(
        claude_json["mcpServers"]["b"]["args"],
        json!(["-y", "b-v1"])
    );

    let claude_settings: Value = serde_json::from_str(
        &fs::read_to_string(tmp.path().join(".claude").join("settings.json"))
            .expect("read claude settings.json"),
    )
    .expect("parse claude settings.json");
    assert_eq!(claude_settings["topA"], json!("a2"));
    assert_eq!(claude_settings["topB"], json!("b1"));
    assert_eq!(claude_settings["env"]["KEY_A"], json!("a2"));
    assert_eq!(claude_settings["env"]["KEY_B"], json!("b1"));

    let pre_handlers = claude_settings["hooks"]["PreToolUse"][0]["hooks"]
        .as_array()
        .expect("PreToolUse handlers array");
    let pre_cmds: Vec<&str> = pre_handlers
        .iter()
        .filter_map(|h| h.get("command").and_then(Value::as_str))
        .collect();
    assert!(
        pre_cmds.contains(&"echo a-a2"),
        "expected updated hook a in {pre_cmds:?}"
    );
    assert!(
        pre_cmds.contains(&"echo b-b1"),
        "expected preserved hook b in {pre_cmds:?}"
    );
    assert_eq!(
        claude_settings["hooks"]["SessionEnd"][0]["hooks"][0]["command"],
        json!("echo end-b1")
    );

    let agy_mcp: Value = serde_json::from_str(
        &fs::read_to_string(
            tmp.path()
                .join(".gemini")
                .join("config")
                .join("mcp_config.json"),
        )
        .expect("read agy mcp_config.json"),
    )
    .expect("parse agy mcp_config.json");
    assert_eq!(agy_mcp["mcpServers"]["a"]["env"]["TOK"], json!("a2"));
    assert_eq!(agy_mcp["mcpServers"]["b"]["env"]["TOK"], json!("b1"));

    let agy_hooks: Value = serde_json::from_str(
        &fs::read_to_string(tmp.path().join(".gemini").join("config").join("hooks.json"))
            .expect("read agy hooks.json"),
    )
    .expect("parse agy hooks.json");
    assert!(agy_hooks.get("01-a").is_some());
    assert!(agy_hooks.get("02-b").is_some());
    assert!(agy_hooks.get("03-end-b").is_some());

    let agy_cfg: Value = serde_json::from_str(
        &fs::read_to_string(
            tmp.path()
                .join(".gemini")
                .join("config")
                .join("config.json"),
        )
        .expect("read agy config.json"),
    )
    .expect("parse agy config.json");
    assert_eq!(agy_cfg["agyA"], json!("a2"));
    assert_eq!(agy_cfg["agyB"], json!("b1"));

    let manifest_path = tmp.path().join("data").join("state-manifest.json");
    let manifest_after_run2 =
        StateManifest::from_json_str(&fs::read_to_string(&manifest_path).expect("read manifest"))
            .expect("parse manifest");
    let c_json_entry = manifest_after_run2
        .entries
        .get(&tmp.path().join(".claude.json"))
        .expect(".claude.json manifest entry");
    assert!(c_json_entry.sources.contains(&"mcp/b.toml".to_owned()));
    let c_settings_entry = manifest_after_run2
        .entries
        .get(&tmp.path().join(".claude").join("settings.json"))
        .expect("claude settings manifest entry");
    assert!(
        c_settings_entry
            .sources
            .contains(&"hooks/02-b.toml".to_owned())
    );
    assert!(
        c_settings_entry
            .sources
            .contains(&"hooks/03-end-b.toml".to_owned())
    );
    let agy_mcp_entry = manifest_after_run2
        .entries
        .get(
            &tmp.path()
                .join(".gemini")
                .join("config")
                .join("mcp_config.json"),
        )
        .expect("agy mcp_config manifest entry");
    assert!(agy_mcp_entry.sources.contains(&"mcp/b.toml".to_owned()));

    // Run 3: VAR_B STILL unset across repeated failing runs -> B still preserved!
    let run3 = daemon_cmd(&tmp)
        .env("VAR_A", "a3")
        .env_remove("VAR_B")
        .arg("generate")
        .output()
        .expect("run3 generate");
    assert!(!run3.status.success());
    let settings_run3: Value = serde_json::from_str(
        &fs::read_to_string(tmp.path().join(".claude").join("settings.json"))
            .expect("read settings run3"),
    )
    .expect("parse settings run3");
    assert_eq!(settings_run3["env"]["KEY_A"], json!("a3"));
    assert_eq!(settings_run3["env"]["KEY_B"], json!("b1"));
    let pre_cmds_run3: Vec<&str> = settings_run3["hooks"]["PreToolUse"][0]["hooks"]
        .as_array()
        .expect("PreToolUse handlers run3")
        .iter()
        .filter_map(|h| h.get("command").and_then(Value::as_str))
        .collect();
    assert!(pre_cmds_run3.contains(&"echo a-a3"));
    assert!(pre_cmds_run3.contains(&"echo b-b1"));

    // Run 4: restore VAR_B -> B updates cleanly with no duplicate hook handlers.
    let run4 = daemon_cmd(&tmp)
        .env("VAR_A", "a3")
        .env("VAR_B", "b2")
        .arg("generate")
        .output()
        .expect("run4 generate");
    assert!(run4.status.success(), "{}", stderr_text(&run4));
    let settings_run4: Value = serde_json::from_str(
        &fs::read_to_string(tmp.path().join(".claude").join("settings.json"))
            .expect("read settings run4"),
    )
    .expect("parse settings run4");
    assert_eq!(settings_run4["env"]["KEY_B"], json!("b2"));
    let pre_cmds_run4: Vec<&str> = settings_run4["hooks"]["PreToolUse"][0]["hooks"]
        .as_array()
        .expect("PreToolUse handlers run4")
        .iter()
        .filter_map(|h| h.get("command").and_then(Value::as_str))
        .collect();
    assert_eq!(pre_cmds_run4, vec!["echo a-a3", "echo b-b2"]);
}

#[test]
fn malformed_shared_json_aborts_before_any_native_write_or_manifest_update() {
    // Subcase A: fresh run with malformed ~/.claude.json writes zero native files and no manifest.
    let fresh_tmp = TempDir::new().expect("fresh temp dir");
    let init_fresh = daemon_cmd(&fresh_tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init fresh");
    assert!(init_fresh.status.success(), "{}", stderr_text(&init_fresh));

    let fresh_store = fresh_tmp.path().join(".zaino");
    write_file(&fresh_store, "rules/a.md", b"# Rule A\n").expect("write rule a");
    write_file(&fresh_store, "mcp/demo.toml", b"command = \"npx\"\n").expect("write mcp");
    fs::write(fresh_tmp.path().join(".claude.json"), "{bad json").expect("corrupt .claude.json");

    let fresh_out = daemon_cmd(&fresh_tmp)
        .arg("generate")
        .output()
        .expect("run fresh generate");
    assert!(!fresh_out.status.success(), "must fail on malformed json");
    assert!(
        stderr_text(&fresh_out).contains(".claude.json"),
        "stderr: {}",
        stderr_text(&fresh_out)
    );
    assert!(
        !fresh_tmp
            .path()
            .join(".claude")
            .join("rules")
            .join("a.md")
            .exists(),
        "no claude rule file may be written before JSON parse"
    );
    assert!(
        !fresh_tmp
            .path()
            .join(".gemini")
            .join("config")
            .join("rules")
            .join("a.md")
            .exists(),
        "no agy rule file may be written before JSON parse"
    );
    assert!(
        !fresh_tmp
            .path()
            .join("data")
            .join("state-manifest.json")
            .exists(),
        "state manifest must not be created when nothing was written"
    );

    // Subcase B: existing valid run followed by malformed ~/.claude.json preserves all prior files and manifest.
    let tmp = TempDir::new().expect("existing temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init existing");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_file(&store, "rules/a.md", b"# Rule A v1\n").expect("write rule a v1");
    write_file(&store, "mcp/demo.toml", b"command = \"npx\"\n").expect("write mcp");

    let run1 = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run1 generate");
    assert!(run1.status.success(), "{}", stderr_text(&run1));

    let rule_a_path = tmp.path().join(".claude").join("rules").join("a.md");
    let manifest_path = tmp.path().join("data").join("state-manifest.json");
    let rule_a_before = fs::read(&rule_a_path).expect("read rule a v1");
    let manifest_before = fs::read(&manifest_path).expect("read manifest v1");

    fs::write(tmp.path().join(".claude.json"), "{bad json").expect("corrupt .claude.json");
    write_file(&store, "rules/a.md", b"# Rule A v2\n").expect("update rule a v2");
    write_file(&store, "rules/b.md", b"# Rule B\n").expect("write rule b");

    let run2 = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run2 generate");
    assert!(
        !run2.status.success(),
        "must fail on malformed .claude.json"
    );
    assert_eq!(
        fs::read(&rule_a_path).expect("read rule a after failure"),
        rule_a_before
    );
    assert!(
        !tmp.path()
            .join(".claude")
            .join("rules")
            .join("b.md")
            .exists()
    );
    assert_eq!(
        fs::read(&manifest_path).expect("read manifest after failure"),
        manifest_before
    );
}

#[test]
fn mid_run_write_failure_saves_partial_manifest_for_written_files() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_file(&store, "rules/01-ok.md", b"# OK\n").expect("write 01-ok");
    write_file(&store, "rules/02-blocked.md", b"# Blocked\n").expect("write 02-blocked");

    let claude_ok = tmp.path().join(".claude").join("rules").join("01-ok.md");
    let claude_blocked = tmp
        .path()
        .join(".claude")
        .join("rules")
        .join("02-blocked.md");
    fs::create_dir_all(&claude_blocked).expect("mkdir blocker dir");
    fs::write(claude_blocked.join("blocker.txt"), b"keep").expect("write blocker file");

    let out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate with blocked path");
    assert!(!out.status.success(), "blocked path must fail generate");
    assert_eq!(
        fs::read_to_string(&claude_ok).expect("01-ok written"),
        "# OK\n"
    );

    let manifest_path = tmp.path().join("data").join("state-manifest.json");
    assert!(
        manifest_path.exists(),
        "manifest must be saved for partial writes"
    );
    let manifest =
        StateManifest::from_json_str(&fs::read_to_string(&manifest_path).expect("read manifest"))
            .expect("parse partial manifest");
    assert_eq!(
        manifest
            .entries
            .get(&claude_ok)
            .map(|entry| entry.content_hash.as_str()),
        Some(sha256_hex(b"# OK\n").as_str())
    );
    assert!(!manifest.entries.contains_key(&claude_blocked));
}

fn collect_temp_artifacts(dir: &Path, found: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && name.starts_with(".zaino-tmp-")
        {
            found.push(path.clone());
        }
        if path.is_dir() {
            collect_temp_artifacts(&path, found);
        }
    }
}

#[test]
fn atomic_writes_leave_no_temp_files_on_success_or_failed_persist() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_file(&store, "rules/01-ok.md", b"# OK\n").expect("write rule");
    write_file(&store, "mcp/demo.toml", b"command = \"npx\"\n").expect("write mcp");
    write_file(
        &store,
        "settings.toml",
        b"[claude]\nmodel = \"sonnet\"\n[agy]\ntheme = \"dark\"\n",
    )
    .expect("write settings");

    let ok_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run clean generate");
    assert!(ok_out.status.success(), "{}", stderr_text(&ok_out));

    let mut stray_after_ok = Vec::new();
    collect_temp_artifacts(tmp.path(), &mut stray_after_ok);
    assert_eq!(stray_after_ok, Vec::<std::path::PathBuf>::new());

    // Add a blocked target so atomic persist fails and verify no .zaino-tmp-* leaks.
    write_file(&store, "rules/02-blocked.md", b"# Blocked\n").expect("write blocked rule");
    let blocked_dir = tmp
        .path()
        .join(".claude")
        .join("rules")
        .join("02-blocked.md");
    fs::create_dir_all(&blocked_dir).expect("mkdir blocked dir");
    fs::write(blocked_dir.join("blocker.txt"), b"keep").expect("write blocker");

    let fail_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run failing generate");
    assert!(!fail_out.status.success());

    let mut stray_after_fail = Vec::new();
    collect_temp_artifacts(tmp.path(), &mut stray_after_fail);
    assert_eq!(stray_after_fail, Vec::<std::path::PathBuf>::new());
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

    let claude_json_path = tmp.path().join(".claude.json");
    let claude_settings_path = tmp.path().join(".claude").join("settings.json");
    let agy_config_path = tmp
        .path()
        .join(".gemini")
        .join("config")
        .join("config.json");

    fs::write(&claude_json_path, seeded_body).expect("seed .claude.json");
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

    for path in [&claude_json_path, &claude_settings_path, &agy_config_path] {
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

#[test]
fn insecure_dotenv_warning_formats_path_and_mode_without_secrets() {
    let warning = GenerateWarning::InsecureDotenvPermissions {
        path: Path::new("/home/alice/.config/zaino/.env").to_path_buf(),
        mode: 0o644,
    };
    let rendered = warning.to_string();
    assert!(rendered.contains(".env"), "missing path: {rendered}");
    assert!(rendered.contains("0644"), "missing mode: {rendered}");
    assert!(rendered.contains("0600"), "missing 0600 hint: {rendered}");
}

#[cfg(unix)]
#[test]
fn unix_warns_when_dotenv_has_group_or_other_permissions() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let env_path = tmp.path().join("config").join(".env");
    fs::write(&env_path, "DOTENV_SECRET=secret-from-perm-test\n").expect("write .env");

    for (mode, expected_octal) in [(0o644, "0644"), (0o640, "0640"), (0o604, "0604")] {
        fs::set_permissions(&env_path, fs::Permissions::from_mode(mode)).expect("chmod .env");
        let out = daemon_cmd(&tmp)
            .arg("generate")
            .output()
            .expect("run generate");
        assert!(out.status.success(), "{}", stderr_text(&out));
        let err = stderr_text(&out);
        assert!(
            err.contains("warning:") && err.contains(expected_octal) && err.contains("0600"),
            "expected permission warning for mode {expected_octal}, got: {err}"
        );
        assert!(
            !err.contains("secret-from-perm-test"),
            "warning must never print secret value: {err}"
        );
    }

    fs::set_permissions(&env_path, fs::Permissions::from_mode(0o600)).expect("chmod .env 0600");
    let clean_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate with 0600 .env");
    assert!(clean_out.status.success(), "{}", stderr_text(&clean_out));
    assert!(
        stderr_text(&clean_out).trim().is_empty(),
        "expected no warning for 0600 .env, got: {}",
        stderr_text(&clean_out)
    );
}

#[cfg(windows)]
#[test]
fn windows_resolves_process_env_case_insensitively_while_dotenv_stays_exact() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_file(
        &store,
        "settings.toml",
        br#"
[claude.env]
FROM_PROC = "${MIXEDCASEPROCVAR}"
EXACT_DOTENV = "${ExactDotenvVar}"

[agy]
badCaseDotenv = "${EXACTDOTENVVAR}"
"#,
    )
    .expect("write settings.toml");

    write_file(
        &tmp.path().join("config"),
        ".env",
        b"ExactDotenvVar=dotenv-exact-value\n",
    )
    .expect("write .env");

    let out = daemon_cmd(&tmp)
        .env("MixedCaseProcVar", "proc-case-value")
        .arg("generate")
        .output()
        .expect("run generate");
    assert!(!out.status.success(), "wrong dotenv case must fail");
    let err = stderr_text(&out);
    assert!(
        err.contains("EXACTDOTENVVAR"),
        "stderr must name wrong-case dotenv var: {err}"
    );
    assert!(
        !err.contains("MIXEDCASEPROCVAR"),
        "process env var must resolve case-insensitively on Windows: {err}"
    );

    let claude_settings: Value = serde_json::from_str(
        &fs::read_to_string(tmp.path().join(".claude").join("settings.json"))
            .expect("read settings.json"),
    )
    .expect("parse settings.json");
    assert_eq!(
        claude_settings["env"]["FROM_PROC"],
        json!("proc-case-value")
    );
    assert_eq!(
        claude_settings["env"]["EXACT_DOTENV"],
        json!("dotenv-exact-value")
    );
}

#[test]
fn warns_when_claude_mcp_passthrough_uses_dotenv_only_variable() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_file(
        &store,
        "mcp/github.toml",
        b"command = \"npx\"\n[env]\nGITHUB_TOKEN = \"${DOTENV_TOKEN}\"\n",
    )
    .expect("write mcp");
    write_file(
        &tmp.path().join("config"),
        ".env",
        b"DOTENV_TOKEN=hidden-dotenv-payload\n",
    )
    .expect("write .env");

    let out = daemon_cmd(&tmp)
        .env_remove("DOTENV_TOKEN")
        .arg("generate")
        .output()
        .expect("run generate");
    assert!(out.status.success(), "{}", stderr_text(&out));

    let err = stderr_text(&out);
    assert!(
        err.contains("warning:") && err.contains("DOTENV_TOKEN") && err.contains("github"),
        "expected dotenv-only MCP warning on stderr, got: {err}"
    );
    assert!(
        !err.contains("hidden-dotenv-payload"),
        "warning must never print value: {err}"
    );

    let claude_json: Value = serde_json::from_str(
        &fs::read_to_string(tmp.path().join(".claude.json")).expect("read .claude.json"),
    )
    .expect("parse .claude.json");
    assert_eq!(
        claude_json["mcpServers"]["github"]["env"]["GITHUB_TOKEN"],
        json!("${DOTENV_TOKEN}")
    );
}

#[test]
fn warns_when_inline_hook_substitutes_var_via_cli() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_file(
        &store,
        "hooks/warn-inline.toml",
        b"event = \"SessionStart\"\ncommand = \"echo token=${HOOK_VAR}\"\n",
    )
    .expect("write inline hook");

    let out = daemon_cmd(&tmp)
        .env("HOOK_VAR", "inline-hook-payload")
        .arg("generate")
        .output()
        .expect("run generate");
    assert!(out.status.success(), "{}", stderr_text(&out));

    let err = stderr_text(&out);
    assert!(
        err.contains("warning:")
            && err.contains("warn-inline")
            && err.contains("HOOK_VAR")
            && err.contains("$HOOK_VAR"),
        "expected inline hook secret warning on stderr, got: {err}"
    );
    assert!(
        !err.contains("inline-hook-payload"),
        "warning must never print secret value: {err}"
    );

    let claude_settings: Value = serde_json::from_str(
        &fs::read_to_string(tmp.path().join(".claude").join("settings.json"))
            .expect("read settings.json"),
    )
    .expect("parse settings.json");
    assert_eq!(
        claude_settings["hooks"]["SessionStart"][0]["hooks"][0]["command"],
        json!("echo token=inline-hook-payload")
    );
}

fn create_loop_dir_link_pair(first: &Path, second: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(second, first)?;
        std::os::unix::fs::symlink(first, second)?;
    }
    #[cfg(windows)]
    {
        for (link, target) in [(first, second), (second, first)] {
            let output = Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .output()?;
            if !output.status.success() {
                return Err(std::io::Error::other(format!(
                    "mklink /J failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                )));
            }
        }
    }
    Ok(())
}

fn remove_loop_dir_link_pair(first: &Path, second: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        fs::remove_file(first)?;
        fs::remove_file(second)?;
    }
    #[cfg(windows)]
    {
        fs::remove_dir(first)?;
        fs::remove_dir(second)?;
    }
    Ok(())
}

#[test]
fn circular_link_at_stale_target_propagates_canonicalize_error() {
    let tmp = TempDir::new().expect("temp dir");
    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(tmp.path().to_path_buf()),
        store_dir: Some(tmp.path().join(".zaino")),
        config_dir: Some(tmp.path().join("config")),
        data_dir: Some(tmp.path().join("data")),
    })
    .expect("resolve paths");
    let store = paths.store_root();
    init_store(store).expect("init store");

    let machine = MachineName::new("workstation").expect("valid machine name");
    write_file(store.as_path(), "rules/keep.md", b"# Keep rule\n").expect("write keep rule");
    write_file(store.as_path(), "rules/stale.md", b"# Stale rule\n").expect("write stale rule");

    let initial = run_generate(&paths, &machine).expect("initial generate succeeds");
    assert_eq!(initial.entry_errors, Vec::new());

    fs::remove_file(store.as_path().join("rules").join("stale.md")).expect("remove stale source");

    let stale_claude: PathBuf = tmp.path().join(".claude").join("rules").join("stale.md");
    let loop_peer = tmp.path().join("loop-peer");
    fs::remove_file(&stale_claude).expect("remove generated stale file");
    create_loop_dir_link_pair(&stale_claude, &loop_peer)
        .expect("create circular link at stale path");

    let result = run_generate(&paths, &machine);
    remove_loop_dir_link_pair(&stale_claude, &loop_peer).expect("remove circular links");

    let err = result.expect_err("circular link at stale target must return canonicalize error");
    assert!(
        matches!(err, GenerateError::CanonicalizePath { ref path, .. } if path == &stale_claude),
        "expected CanonicalizePath for {stale_claude:?}, got: {err:?}"
    );
}
