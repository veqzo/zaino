use std::fs;
use std::path::Path;

use serde_json::{Value, json};
use tempfile::TempDir;
use zaino_config::StateManifest;
use zaino_daemon::GenerateWarning;

use super::{daemon_cmd, stderr_text, stdout_text, write_file};

#[test]
fn env_var_matrix_covers_precedence_escaping_markdown_passthrough_and_per_entry_failures() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success());

    let store = tmp.path().join(".zaino");
    write_expansion_fixture(&store).expect("write expansion fixture");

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
    let out = crate::with_fixture_approval(
        daemon_cmd(&tmp)
            .env("SHARED_VAR", "proc-override-secret")
            .arg("generate"),
        daemon_cmd(&tmp),
    )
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

    check_claude_expansion(&tmp).expect("check claude expansion");

    check_agy_expansion(&tmp).expect("check agy expansion");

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

#[test]
fn missing_var_preserves_previous_native_entries_across_all_targets_and_manifest() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_partial_failure_fixture(&store).expect("write partial failure fixture");

    // Run 1: both VAR_A and VAR_B set -> all entries generated cleanly.
    let run1 = crate::with_fixture_approval(
        daemon_cmd(&tmp)
            .env("VAR_A", "a1")
            .env("VAR_B", "b1")
            .arg("generate"),
        daemon_cmd(&tmp),
    )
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
    let run2 = crate::with_fixture_approval(
        daemon_cmd(&tmp)
            .env("VAR_A", "a2")
            .env_remove("VAR_B")
            .arg("generate"),
        daemon_cmd(&tmp),
    )
    .expect("run2 generate");
    assert!(!run2.status.success(), "run2 must fail when VAR_B missing");
    let run2_err = stderr_text(&run2);
    assert!(
        run2_err.contains("VAR_B"),
        "run2 stderr must name VAR_B: {run2_err}"
    );
    assert!(!run2_err.contains("a2"));
    assert!(!run2_err.contains("b1"));

    check_claude_after_failure(&tmp).expect("check claude after failure");

    check_agy_after_failure(&tmp).expect("check agy after failure");

    check_manifest_after_failure(&tmp).expect("check manifest after failure");

    // Run 3: VAR_B STILL unset across repeated failing runs -> B still preserved!
    let run3 = crate::with_fixture_approval(
        daemon_cmd(&tmp)
            .env("VAR_A", "a3")
            .env_remove("VAR_B")
            .arg("generate"),
        daemon_cmd(&tmp),
    )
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
    let run4 = crate::with_fixture_approval(
        daemon_cmd(&tmp)
            .env("VAR_A", "a3")
            .env("VAR_B", "b2")
            .arg("generate"),
        daemon_cmd(&tmp),
    )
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

    let out = crate::with_fixture_approval(
        daemon_cmd(&tmp).env_remove("DOTENV_TOKEN").arg("generate"),
        daemon_cmd(&tmp),
    )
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

    let out = crate::with_fixture_approval(
        daemon_cmd(&tmp)
            .env("HOOK_VAR", "inline-hook-payload")
            .arg("generate"),
        daemon_cmd(&tmp),
    )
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

    let out = crate::with_fixture_approval(
        daemon_cmd(&tmp)
            .env("MixedCaseProcVar", "proc-case-value")
            .arg("generate"),
        daemon_cmd(&tmp),
    )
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

fn write_expansion_fixture(store: &std::path::Path) -> anyhow::Result<()> {
    use anyhow::Context as _;
    // Markdown bodies must never scan or expand ${VAR}.
    write_file(
        store,
        "rules/docs.md",
        b"# Docs\n\nKeep ${MISSING_MD_VAR} and ${SHARED_VAR} and $${LITERAL_MD} verbatim.\n",
    )
    .context("write rule")?;
    write_file(
        store,
        "skills/demo/SKILL.md",
        b"---\nname: demo\n---\n\nSkill mentions ${MISSING_SKILL_VAR}.\n",
    )
    .context("write skill")?;

    write_file(
        store,
        "mcp/good.toml",
        br#"
command = "npx"
args = ["--token=${SHARED_VAR}"]

[env]
FROM_DOTENV = "${DOTENV_ONLY}"
ESCAPED = "$${LITERAL_VAR}"
"#,
    )
    .context("write good mcp")?;
    write_file(
        store,
        "mcp/broken.toml",
        br#"
command = "npx"

[env]
BROKEN = "${MISSING_MCP_VAR}"
"#,
    )
    .context("write broken mcp")?;

    write_file(
        store,
        "hooks/good-hook.toml",
        br#"
event = "SessionStart"
command = "echo ${SHARED_VAR}-$${NO_EXPAND}"
"#,
    )
    .context("write good hook")?;
    write_file(
        store,
        "hooks/broken-hook.toml",
        br#"
event = "SessionEnd"
command = "echo ${MISSING_HOOK_VAR}"
"#,
    )
    .context("write broken hook")?;

    write_file(
        store,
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
    .context("write settings.toml")?;
    Ok(())
}

fn check_claude_expansion(tmp: &TempDir) -> anyhow::Result<()> {
    use anyhow::Context as _;
    // Markdown files stay untouched.
    let claude_rule = fs::read_to_string(tmp.path().join(".claude").join("rules").join("docs.md"))
        .context("read claude docs.md")?;
    assert!(claude_rule.contains("${MISSING_MD_VAR} and ${SHARED_VAR} and $${LITERAL_MD}"));
    let claude_skill = fs::read_to_string(
        tmp.path()
            .join(".claude")
            .join("skills")
            .join("demo")
            .join("SKILL.md"),
    )
    .context("read claude skill")?;
    assert!(claude_skill.contains("${MISSING_SKILL_VAR}"));

    // Claude ~/.claude.json passes ${SHARED_VAR} & ${DOTENV_ONLY} through unchanged while unescaping $${LITERAL_VAR}.
    let claude_json: Value = serde_json::from_str(
        &fs::read_to_string(tmp.path().join(".claude.json")).context("read .claude.json")?,
    )
    .context("parse .claude.json")?;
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
            .context("read claude settings.json")?,
    )
    .context("parse claude settings.json")?;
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
    Ok(())
}

fn check_agy_expansion(tmp: &TempDir) -> anyhow::Result<()> {
    use anyhow::Context as _;
    // agy mcp_config.json, hooks.json, and config.json substitute valid entries and skip broken ones.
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
            .context("read agy hooks.json")?,
    )
    .context("parse agy hooks.json")?;
    assert!(agy_hooks.get("good-hook").is_some());
    assert!(agy_hooks.get("broken-hook").is_none());

    let agy_cfg: Value = serde_json::from_str(
        &fs::read_to_string(
            tmp.path()
                .join(".gemini")
                .join("config")
                .join("config.json"),
        )
        .context("read agy config.json")?,
    )
    .context("parse agy config.json")?;
    assert_eq!(agy_cfg["okKey"], json!("dotenv-only-secret"));
    assert!(agy_cfg.get("badAgyKey").is_none());
    Ok(())
}

fn write_partial_failure_fixture(store: &std::path::Path) -> anyhow::Result<()> {
    use anyhow::Context as _;
    write_file(
        store,
        "mcp/a.toml",
        br#"
command = "npx"
args = ["-y", "a-v1"]

[env]
TOK = "${VAR_A}"
"#,
    )
    .context("write mcp a")?;
    write_file(
        store,
        "mcp/b.toml",
        br#"
command = "npx"
args = ["-y", "b-v1"]

[env]
TOK = "${VAR_B}"
"#,
    )
    .context("write mcp b")?;

    write_file(
        store,
        "hooks/01-a.toml",
        br#"
event = "PreToolUse"
tool = "shell"
command = "echo a-${VAR_A}"
"#,
    )
    .context("write hook a")?;
    write_file(
        store,
        "hooks/02-b.toml",
        br#"
event = "PreToolUse"
tool = "shell"
command = "echo b-${VAR_B}"
"#,
    )
    .context("write hook b")?;
    write_file(
        store,
        "hooks/03-end-b.toml",
        br#"
event = "SessionEnd"
command = "echo end-${VAR_B}"
"#,
    )
    .context("write hook end-b")?;

    write_file(
        store,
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
    .context("write settings.toml")?;
    Ok(())
}

fn check_claude_after_failure(tmp: &TempDir) -> anyhow::Result<()> {
    use anyhow::Context as _;
    let claude_json: Value = serde_json::from_str(
        &fs::read_to_string(tmp.path().join(".claude.json")).context("read .claude.json")?,
    )
    .context("parse .claude.json")?;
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
            .context("read claude settings.json")?,
    )
    .context("parse claude settings.json")?;
    assert_eq!(claude_settings["topA"], json!("a2"));
    assert_eq!(claude_settings["topB"], json!("b1"));
    assert_eq!(claude_settings["env"]["KEY_A"], json!("a2"));
    assert_eq!(claude_settings["env"]["KEY_B"], json!("b1"));

    let pre_handlers = claude_settings["hooks"]["PreToolUse"][0]["hooks"]
        .as_array()
        .context("PreToolUse handlers array")?;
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
    Ok(())
}

fn check_agy_after_failure(tmp: &TempDir) -> anyhow::Result<()> {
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
    assert_eq!(agy_mcp["mcpServers"]["a"]["env"]["TOK"], json!("a2"));
    assert_eq!(agy_mcp["mcpServers"]["b"]["env"]["TOK"], json!("b1"));

    let agy_hooks: Value = serde_json::from_str(
        &fs::read_to_string(tmp.path().join(".gemini").join("config").join("hooks.json"))
            .context("read agy hooks.json")?,
    )
    .context("parse agy hooks.json")?;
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
        .context("read agy config.json")?,
    )
    .context("parse agy config.json")?;
    assert_eq!(agy_cfg["agyA"], json!("a2"));
    assert_eq!(agy_cfg["agyB"], json!("b1"));
    Ok(())
}

fn check_manifest_after_failure(tmp: &TempDir) -> anyhow::Result<()> {
    use anyhow::Context as _;
    let manifest_path = tmp.path().join("data").join("state-manifest.json");
    let manifest_after_run2 =
        StateManifest::from_json_str(&fs::read_to_string(&manifest_path).context("read manifest")?)
            .context("parse manifest")?;
    let c_json_entry = manifest_after_run2
        .entries
        .get(&tmp.path().join(".claude.json"))
        .context(".claude.json manifest entry")?;
    assert!(c_json_entry.sources.contains(&"mcp/b.toml".to_owned()));
    let c_settings_entry = manifest_after_run2
        .entries
        .get(&tmp.path().join(".claude").join("settings.json"))
        .context("claude settings manifest entry")?;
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
        .context("agy mcp_config manifest entry")?;
    assert!(agy_mcp_entry.sources.contains(&"mcp/b.toml".to_owned()));
    Ok(())
}
