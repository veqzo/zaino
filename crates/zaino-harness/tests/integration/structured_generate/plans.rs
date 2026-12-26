use std::fs;

use serde_json::{Value, json};
use tempfile::TempDir;
use zaino_config::{MachineName, SecretError, SecretMap, StoreRoot, init_store};
use zaino_harness::load_store;
use zaino_harness::{
    FilePermissions, GenerationContext, GenerationWarning, Harness, HarnessGenerationError,
    TargetPlatform, plan_generation, plan_harness_generation,
};

use super::{decode_powershell_encoded_command, find_file, find_patch};

#[test]
fn plans_structured_store_for_claude_and_agy_across_platforms() {
    let tmp = TempDir::new().expect("temp dir");
    let home = tmp.path();
    let store_root = StoreRoot::new(home.join(".zaino"));
    write_platform_fixture(&store_root).expect("structured fixture");
    let store = load_store(&store_root).expect("load store");
    let ws = MachineName::new("workstation").expect("valid machine");
    let mut secrets = SecretMap::new();
    secrets.insert_env("API_TOKEN".to_owned(), "tok-123".to_owned());
    secrets.insert_env("HTTP_TOKEN".to_owned(), "http-456".to_owned());

    // Windows platform plan: check PowerShell -EncodedCommand wrapping for agy hooks.
    let native_paths = zaino_harness::ClaudePaths::from_home(home);
    let win_plan = plan_generation(&GenerationContext {
        store: &store,
        store_root: &store_root,
        hook_script_dir: None,
        machine: &ws,
        role: None,
        home_dir: home,
        native_paths: &native_paths,
        secrets: &secrets,
        platform: TargetPlatform::Windows,
    })
    .expect("plan generation on windows");
    assert_eq!(win_plan.entry_errors, Vec::new());

    assert!(win_plan.warnings.iter().any(|w| matches!(
        w,
        GenerationWarning::UnsupportedMcpTransport { harness: Harness::Agy, server_name, .. } if server_name == "03-sse"
    )));
    assert!(win_plan.warnings.iter().any(|w| matches!(
        w,
        GenerationWarning::UnsupportedHookTool { harness: Harness::Agy, hook_name, .. } if hook_name == "03-subagent"
    )));
    assert!(win_plan.warnings.iter().any(|w| matches!(
        w,
        GenerationWarning::SkippedLegacySyncHook { store_path } if store_path == "hooks/06-legacy-sync.toml"
    )));

    assert_claude_plan(&win_plan, home, &store_root).expect("structured fixture");
    assert_agy_plan(&win_plan, home, &store_root).expect("structured fixture");
    // Unix platform emits direct POSIX commands for agy hooks.
    let unix_plan = plan_harness_generation(
        Harness::Agy,
        &GenerationContext {
            store: &store,
            store_root: &store_root,
            hook_script_dir: None,
            machine: &ws,
            role: None,
            home_dir: home,
            native_paths: &native_paths,
            secrets: &secrets,
            platform: TargetPlatform::Unix,
        },
    )
    .expect("plan agy on unix");
    let unix_hooks: Value = serde_json::from_slice(
        &find_file(
            &unix_plan,
            &home.join(".gemini").join("config").join("hooks.json"),
        )
        .expect("unix hooks.json")
        .contents,
    )
    .expect("parse unix hooks");
    let unix_cmd = unix_hooks["01-shell"]["PreToolUse"][0]["hooks"][0]["command"]
        .as_str()
        .expect("unix command str");
    assert!(!unix_cmd.contains("powershell.exe"));
    assert!(unix_cmd.contains("--agent=agy"));
    assert!(unix_cmd.contains("--key=tok-123"));

    // Machine override selects `readonly-audit` (`plan`) and `opus` on `vps`.
    let vps = MachineName::new("vps").expect("vps machine");
    let vps_plan = plan_harness_generation(
        Harness::Claude,
        &GenerationContext {
            store: &store,
            store_root: &store_root,
            hook_script_dir: None,
            machine: &vps,
            role: None,
            home_dir: home,
            native_paths: &native_paths,
            secrets: &secrets,
            platform: TargetPlatform::Unix,
        },
    )
    .expect("plan claude on vps");
    let vps_settings = find_patch(&vps_plan, &home.join(".claude").join("settings.json"))
        .expect("vps settings patch");
    assert_eq!(
        vps_settings.sections["permissions"],
        json!({ "defaultMode": "plan" })
    );
    assert_eq!(vps_settings.sections["model"], json!("opus"));
}

#[test]
fn isolates_per_entry_missing_var_failures_and_errors_on_broken_refs() {
    let tmp = TempDir::new().expect("temp dir");
    let home = tmp.path();
    let store_root = StoreRoot::new(home.join(".zaino"));
    init_store(&store_root).expect("init store");

    fs::write(
        store_root.as_path().join("mcp").join("good.toml"),
        "command = \"npx\"\n[env]\nOK = \"${OK_VAR}\"\n",
    )
    .expect("write good mcp");
    fs::write(
        store_root.as_path().join("mcp").join("broken.toml"),
        "command = \"npx\"\n[env]\nBAD = \"${MISSING_MCP_VAR}\"\n",
    )
    .expect("write broken mcp");

    fs::write(
        store_root.as_path().join("settings.toml"),
        "[claude]\nmodel = \"sonnet\"\nbadSetting = \"${MISSING_SETTING_VAR}\"\n[claude.env]\nGOOD_ENV = \"${OK_VAR}\"\nBAD_ENV = \"${MISSING_ENV_VAR}\"\n",
    )
    .expect("write settings.toml");

    let store = load_store(&store_root).expect("load store");
    let ws = MachineName::new("workstation").expect("machine");
    let mut secrets = SecretMap::new();
    secrets.insert_env("OK_VAR".to_owned(), "ok-secret".to_owned());

    let native_paths = zaino_harness::ClaudePaths::from_home(home);
    let plan = plan_generation(&GenerationContext {
        store: &store,
        store_root: &store_root,
        hook_script_dir: None,
        machine: &ws,
        role: None,
        home_dir: home,
        native_paths: &native_paths,
        secrets: &secrets,
        platform: TargetPlatform::Unix,
    })
    .expect("partial entry failures must return plan with entry_errors");

    let claude_json =
        find_patch(&plan, &home.join(".claude.json")).expect("good mcp still planned");
    assert!(claude_json.sections["mcpServers"].get("good").is_some());
    assert!(claude_json.sections["mcpServers"].get("broken").is_none());

    let claude_settings =
        find_patch(&plan, &home.join(".claude").join("settings.json")).expect("good settings");
    assert_eq!(claude_settings.sections["model"], json!("sonnet"));
    assert_eq!(
        claude_settings.sections["env"],
        json!({ "GOOD_ENV": "ok-secret" })
    );
    assert!(!claude_settings.sections.contains_key("badSetting"));

    assert!(
        plan.errored_json_sections[&home.join(".claude").join("settings.json")]
            .contains("badSetting")
    );

    let missing_msgs: Vec<String> = plan.entry_errors.iter().map(ToString::to_string).collect();
    assert!(
        missing_msgs
            .iter()
            .any(|msg| msg.contains("MISSING_MCP_VAR") && msg.contains("broken")),
        "missing mcp var error: {missing_msgs:?}"
    );
    assert!(
        missing_msgs
            .iter()
            .any(|msg| msg.contains("MISSING_SETTING_VAR")),
        "missing setting var error: {missing_msgs:?}"
    );
    assert!(
        missing_msgs
            .iter()
            .any(|msg| msg.contains("MISSING_ENV_VAR")),
        "missing env var error: {missing_msgs:?}"
    );
    for msg in &missing_msgs {
        assert!(!msg.contains("ok-secret"));
    }

    // Structural Store errors (missing hook script or unknown default_policy) still fail planning.
    fs::write(
        store_root.as_path().join("settings.toml"),
        "default_policy = \"does-not-exist\"\n",
    )
    .expect("write unknown policy");
    let bad_policy_store = load_store(&store_root).expect("load store");
    let policy_err = plan_generation(&GenerationContext {
        store: &bad_policy_store,
        store_root: &store_root,
        hook_script_dir: None,
        machine: &ws,
        role: None,
        home_dir: home,
        native_paths: &native_paths,
        secrets: &secrets,
        platform: TargetPlatform::Unix,
    })
    .expect_err("unknown default_policy must fail");
    assert!(matches!(
        policy_err,
        HarnessGenerationError::UnknownDefaultPolicy { ref policy, ref store_path }
            if policy == "does-not-exist" && store_path == "settings.toml"
    ));

    fs::write(
        store_root.as_path().join("settings.toml"),
        "default_policy = \"standard-dev\"\n",
    )
    .expect("restore valid settings");
    fs::write(
        store_root
            .as_path()
            .join("hooks")
            .join("missing-script.toml"),
        "event = \"SessionStart\"\n[command]\nscript = \"nope.js\"\n",
    )
    .expect("write missing script hook");
    let bad_hook_store = load_store(&store_root).expect("load store");
    let hook_err = plan_generation(&GenerationContext {
        store: &bad_hook_store,
        store_root: &store_root,
        hook_script_dir: None,
        machine: &ws,
        role: None,
        home_dir: home,
        native_paths: &native_paths,
        secrets: &secrets,
        platform: TargetPlatform::Unix,
    })
    .expect_err("missing hook script must fail");
    assert!(matches!(
        hook_err,
        HarnessGenerationError::MissingHookScript { ref script, .. } if script == "nope.js"
    ));

    // Confirm SecretError matches expected missing var list when checked directly.
    let agy_mcp_err = plan
        .entry_errors
        .iter()
        .find(|e| e.harness == Harness::Agy && e.entry == "mcpServers.broken")
        .expect("agy broken mcp error");
    assert_eq!(
        agy_mcp_err.source,
        SecretError::MissingVars {
            names: vec!["MISSING_MCP_VAR".to_owned()],
        }
    );
}

#[test]
fn role_policy_sources_and_errors_name_the_role_file() {
    let tmp = TempDir::new().expect("temp dir");
    let home = tmp.path();
    let store_root = StoreRoot::new(home.join(".zaino"));
    init_store(&store_root).expect("init store");
    fs::write(
        store_root.as_path().join("roles").join("planner.toml"),
        "name = \"Planner\"\npolicy = \"role-policy\"\n",
    )
    .expect("write role");
    fs::write(
        store_root
            .as_path()
            .join("policies")
            .join("role-policy.toml"),
        "mode = \"plan\"\n",
    )
    .expect("write policy");
    fs::write(
        store_root.as_path().join("settings.toml"),
        "default_policy = \"standard-dev\"\n",
    )
    .expect("write settings");

    let store = load_store(&store_root).expect("load store");
    let role = store
        .structured
        .resolve_role("planner")
        .expect("resolve planner");
    let machine = MachineName::new("workstation").expect("valid machine");
    let secrets = SecretMap::new();
    let native_paths = zaino_harness::ClaudePaths::from_home(home);
    let plan = plan_generation(&GenerationContext {
        store: &store,
        store_root: &store_root,
        hook_script_dir: None,
        machine: &machine,
        role: Some(role),
        home_dir: home,
        native_paths: &native_paths,
        secrets: &secrets,
        platform: TargetPlatform::Unix,
    })
    .expect("plan generation");
    let settings_patch =
        find_patch(&plan, &native_paths.settings_path()).expect("settings.json patch");
    assert!(
        settings_patch
            .sources
            .iter()
            .any(|source| source == "roles/planner.toml"),
        "{:?}",
        settings_patch.sources
    );
    assert!(
        !settings_patch
            .sources
            .iter()
            .any(|source| source == "settings.toml"),
        "{:?}",
        settings_patch.sources
    );

    fs::write(
        store_root.as_path().join("roles").join("planner.toml"),
        "name = \"Planner\"\npolicy = \"missing-policy\"\n",
    )
    .expect("write role with unknown policy");
    let broken_store = load_store(&store_root).expect("load broken store");
    let broken_role = broken_store
        .structured
        .resolve_role("planner")
        .expect("resolve planner");
    let err = plan_generation(&GenerationContext {
        store: &broken_store,
        store_root: &store_root,
        hook_script_dir: None,
        machine: &machine,
        role: Some(broken_role),
        home_dir: home,
        native_paths: &native_paths,
        secrets: &secrets,
        platform: TargetPlatform::Unix,
    })
    .expect_err("unknown Role policy must fail");
    let message = err.to_string();
    assert!(message.contains("roles/planner.toml"), "{message}");
    assert!(!message.contains("settings.toml"), "{message}");
}

#[test]
fn agy_session_config_flags_unenforced_policy_rules_without_failing() {
    let tmp = TempDir::new().expect("temp dir");
    let home = tmp.path();
    let store_root = StoreRoot::new(home.join(".zaino"));
    init_store(&store_root).expect("init store");
    fs::write(
        store_root.as_path().join("policies").join("guarded.toml"),
        "mode = \"default\"\ndeny = [\"Bash(rm -rf:*)\", \"Bash(git status *)\", \"mcp__other__*\"]\nask = [\"mcp__fixture__pong\"]\nallow = [\"mcp__fixture__ping\"]\n",
    )
    .expect("write guarded policy");
    fs::write(
        store_root.as_path().join("policies").join("mode-only.toml"),
        "mode = \"plan\"\n",
    )
    .expect("write mode-only policy");
    fs::write(
        store_root.as_path().join("settings.toml"),
        "default_policy = \"guarded\"\n",
    )
    .expect("write settings");

    let plan = || {
        let store = load_store(&store_root).expect("load store");
        let machine = MachineName::new("workstation").expect("valid machine");
        let secrets = SecretMap::new();
        let agy_dir = home.join("agy-session");

        let guarded = Harness::Agy
            .plan_session_config(
                &GenerationContext {
                    store: &store,
                    store_root: &store_root,
                    hook_script_dir: None,
                    machine: &machine,
                    role: None,
                    home_dir: home,
                    native_paths: &zaino_harness::ClaudePaths::from_home(home),
                    secrets: &secrets,
                    platform: TargetPlatform::Unix,
                },
                &agy_dir,
                &mut |_| true,
            )
            .expect("plan session config")
            .expect("agy has session config");
        let settings = guarded
            .files
            .iter()
            .find(|f| f.path.ends_with("antigravity-cli/settings.json"))
            .expect("session settings");
        let actual: Value = serde_json::from_slice(&settings.contents).expect("json");
        (guarded.policy_rules_unenforced, actual)
    };
    let (warning, actual) = plan();
    assert_eq!(
        actual,
        json!({"agentMode":"","permissions":{"deny":["command(git status)", "mcp(other/*)"],"ask":["mcp(fixture/pong)"]}})
    );
    assert!(
        warning,
        "agy session with deny rule must flag policy_rules_unenforced"
    );

    fs::write(
        store_root.as_path().join("policies/guarded.toml"),
        r#"mode = "default"
allow = ["mcp__fixture__ping", "mcp__other__*", "mcp__bad___tool", "Bash(git *)"]
ask = ["Bash(*)"]
deny = ["mcp__fixture__pong"]
"#,
    )
    .expect("write supported restrictions");
    let (warning, actual) = plan();
    assert!(warning);
    assert_eq!(
        actual["permissions"],
        json!({"allow":["mcp(fixture/ping)"],"ask":["command(*)"],"deny":["mcp(fixture/pong)"]})
    );
    fs::write(
        store_root.as_path().join("settings.toml"),
        r#"default_policy = "guarded"
[agy.permissions]
deny = ["mcp(fixture/ping)"]
"#,
    )
    .expect("write native deny");
    let (warning, actual) = plan();
    assert!(warning);
    assert_eq!(actual, json!({"agentMode":""}));
    fs::write(
        store_root.as_path().join("settings.toml"),
        "default_policy = \"mode-only\"\n",
    )
    .expect("write mode-only settings");
    let (warning, actual) = plan();
    assert_eq!(actual, json!({"agentMode":"plan"}));
    assert!(
        !warning,
        "agy session without allow/ask/deny rules must not flag policy_rules_unenforced"
    );
}

fn write_platform_fixture(store_root: &StoreRoot) -> Result<(), Box<dyn std::error::Error>> {
    init_store(store_root)?;

    fs::write(
        store_root.as_path().join("mcp").join("01-stdio.toml"),
        "command = \"npx\"\nargs = [\"-y\", \"mcp-server\"]\n[env]\nAPI_TOKEN = \"${API_TOKEN}\"\nESCAPED = \"$${LITERAL}\"\n",
    )?;
    fs::write(
        store_root.as_path().join("mcp").join("02-http.toml"),
        "url = \"https://mcp.example.com/mcp\"\n[headers]\nAuthorization = \"Bearer ${HTTP_TOKEN}\"\n",
    )?;
    fs::write(
        store_root.as_path().join("mcp").join("03-sse.toml"),
        "transport = \"sse\"\nurl = \"https://legacy.example.com/sse\"\n",
    )?;
    fs::write(
        store_root.as_path().join("mcp").join("04-disabled.toml"),
        "enabled = false\ncommand = \"disabled\"\n",
    )?;

    fs::create_dir_all(store_root.as_path().join("hooks").join("scripts"))?;
    fs::write(
        store_root
            .as_path()
            .join("hooks")
            .join("scripts")
            .join("guard.js"),
        "console.log('{}');\n",
    )?;
    fs::write(
        store_root
            .as_path()
            .join("hooks")
            .join("scripts")
            .join("sync.sh"),
        "#!/bin/sh\n",
    )?;

    fs::write(
        store_root.as_path().join("hooks").join("01-shell.toml"),
        "event = \"PreToolUse\"\ntool = \"shell\"\ntimeout = 60\n[command]\nruntime = \"node\"\nscript = \"guard.js\"\nargs = [\"--agent={harness}\", \"--key=${API_TOKEN}\"]\n",
    )?;
    fs::write(
        store_root.as_path().join("hooks").join("02-edit.toml"),
        "event = \"PostToolUse\"\ntool = \"edit\"\ncommand = \"echo {harness} edited\"\n",
    )?;
    fs::write(
        store_root.as_path().join("hooks").join("03-subagent.toml"),
        "harnesses = [\"claude\", \"agy\"]\nevent = \"PreToolUse\"\ntool = \"subagent\"\ncommand = \"echo subagent\"\n",
    )?;
    fs::write(
        store_root.as_path().join("hooks").join("04-start.toml"),
        "event = \"SessionStart\"\ncommand = \"echo start-{harness}\"\n",
    )?;
    fs::write(
        store_root.as_path().join("hooks").join("05-end.toml"),
        "event = \"SessionEnd\"\ncommand = \"echo stop-{harness}\"\n",
    )?;
    fs::write(
        store_root
            .as_path()
            .join("hooks")
            .join("06-legacy-sync.toml"),
        "event = \"SessionEnd\"\n[command]\nscript = \"sync.sh\"\n",
    )?;

    fs::write(
        store_root.as_path().join("settings.toml"),
        "default_policy = \"standard-dev\"\n\n[claude]\nmodel = \"sonnet\"\n\n[claude.env]\nTOKEN = \"${API_TOKEN}\"\n\n[agy]\nquiet = true\n\n[machines.vps]\ndefault_policy = \"readonly-audit\"\n\n[machines.vps.claude]\nmodel = \"opus\"\n",
    )?;

    fs::write(
        store_root.as_path().join("rules").join("note.md"),
        "Markdown ignores ${API_TOKEN} and ${DOES_NOT_EXIST}.\n",
    )?;
    Ok(())
}

fn assert_claude_plan(
    win_plan: &zaino_harness::GenerationPlan,
    home: &std::path::Path,
    store_root: &StoreRoot,
) -> Result<(), Box<dyn std::error::Error>> {
    // Markdown body untouched by ${VAR}.
    let claude_rule = std::str::from_utf8(
        &find_file(
            win_plan,
            &home.join(".claude").join("rules").join("note.md"),
        )
        .ok_or("claude note.md")?
        .contents,
    )?;
    assert!(claude_rule.contains("${API_TOKEN} and ${DOES_NOT_EXIST}"));

    // Claude ~/.claude.json keeps ${API_TOKEN} pass-through while unescaping $${LITERAL} -> ${LITERAL}.
    let claude_json_patch =
        find_patch(win_plan, &home.join(".claude.json")).ok_or("claude.json patch")?;
    assert_eq!(claude_json_patch.permissions, FilePermissions::Default);
    let claude_mcp = &claude_json_patch.sections["mcpServers"];
    assert_eq!(
        claude_mcp["01-stdio"]["env"]["API_TOKEN"],
        json!("${API_TOKEN}")
    );
    assert_eq!(
        claude_mcp["01-stdio"]["env"]["ESCAPED"],
        json!("${LITERAL}")
    );
    assert_eq!(claude_mcp["02-http"]["type"], json!("http"));
    assert_eq!(claude_mcp["03-sse"]["type"], json!("sse"));
    assert!(claude_mcp.get("04-disabled").is_none());

    // Claude ~/.claude/settings.json substitutes ${API_TOKEN} and marks UserOnly.
    let claude_settings_patch = find_patch(win_plan, &home.join(".claude").join("settings.json"))
        .ok_or("claude settings.json patch")?;
    assert_eq!(claude_settings_patch.permissions, FilePermissions::UserOnly);
    assert_eq!(
        claude_settings_patch.sections["permissions"],
        json!({ "defaultMode": "auto" })
    );
    assert_eq!(claude_settings_patch.sections["model"], json!("sonnet"));
    assert_eq!(
        claude_settings_patch.sections["env"],
        json!({ "TOKEN": "tok-123" })
    );
    let claude_hooks = &claude_settings_patch.sections["hooks"];
    assert_eq!(
        claude_hooks["PreToolUse"][0]["matcher"],
        json!("Bash|PowerShell")
    );
    let expected_claude_script = store_root
        .as_path()
        .join("hooks")
        .join("scripts")
        .join("guard.js");
    assert_eq!(
        claude_hooks["PreToolUse"][0]["hooks"][0]["command"],
        json!("node")
    );
    assert_eq!(
        claude_hooks["PreToolUse"][0]["hooks"][0]["args"],
        json!([
            expected_claude_script.to_string_lossy(),
            "--agent=claude",
            "--key=tok-123"
        ])
    );
    assert_eq!(
        claude_hooks["PreToolUse"][1]["matcher"],
        json!("Agent|Task")
    );
    assert_eq!(
        claude_hooks["PostToolUse"][0]["matcher"],
        json!("Edit|Write")
    );
    assert_eq!(
        claude_hooks["PostToolUse"][0]["hooks"][0]["command"],
        json!("echo claude edited")
    );
    assert!(
        claude_hooks["PostToolUse"][0]["hooks"][0]
            .get("args")
            .is_none()
    );
    Ok(())
}

fn assert_agy_plan(
    win_plan: &zaino_harness::GenerationPlan,
    home: &std::path::Path,
    store_root: &StoreRoot,
) -> Result<(), Box<dyn std::error::Error>> {
    // agy mcp_config.json substitutes secrets, skips sse, marks UserOnly.
    let agy_mcp_file = find_file(
        win_plan,
        &home.join(".gemini").join("config").join("mcp_config.json"),
    )
    .ok_or("agy mcp_config.json")?;
    assert_eq!(agy_mcp_file.permissions, FilePermissions::UserOnly);
    let agy_mcp: Value = serde_json::from_slice(&agy_mcp_file.contents)?;
    assert_eq!(
        agy_mcp["mcpServers"]["01-stdio"]["env"]["API_TOKEN"],
        json!("tok-123")
    );
    assert_eq!(
        agy_mcp["mcpServers"]["01-stdio"]["env"]["ESCAPED"],
        json!("${LITERAL}")
    );
    assert_eq!(
        agy_mcp["mcpServers"]["02-http"]["headers"]["Authorization"],
        json!("Bearer http-456")
    );
    assert!(agy_mcp["mcpServers"]["02-http"].get("type").is_none());
    assert!(agy_mcp["mcpServers"].get("03-sse").is_none());

    // agy hooks.json on Windows uses PowerShell -EncodedCommand and flat vs grouped layouts.
    let agy_hooks_file = find_file(
        win_plan,
        &home.join(".gemini").join("config").join("hooks.json"),
    )
    .ok_or("agy hooks.json")?;
    assert_eq!(agy_hooks_file.permissions, FilePermissions::UserOnly);
    let agy_hooks: Value = serde_json::from_slice(&agy_hooks_file.contents)?;
    assert_eq!(
        agy_hooks["01-shell"]["PreToolUse"][0]["matcher"],
        json!("run_command")
    );
    let decoded_shell = decode_powershell_encoded_command(
        agy_hooks["01-shell"]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .ok_or("command str")?,
    )?;
    let expected_script = store_root
        .as_path()
        .join("hooks")
        .join("scripts")
        .join("guard.js");
    assert_eq!(
        decoded_shell,
        format!(
            "& 'node' '{}' '--agent=agy' '--key=tok-123'; if (-not $?) {{ if ($LASTEXITCODE) {{ exit $LASTEXITCODE }}; exit 1 }}; exit $LASTEXITCODE",
            expected_script.to_string_lossy()
        )
    );
    assert_eq!(
        agy_hooks["02-edit"]["PostToolUse"][0]["matcher"],
        json!("write_to_file|replace_file_content|multi_replace_file_content")
    );
    let decoded_edit = decode_powershell_encoded_command(
        agy_hooks["02-edit"]["PostToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .ok_or("edit cmd str")?,
    )?;
    assert_eq!(decoded_edit, "echo agy edited");
    assert!(agy_hooks["04-start"]["SessionStart"].is_array());
    assert!(agy_hooks["05-end"]["Stop"].is_array());
    assert!(agy_hooks.get("03-subagent").is_none());
    assert!(agy_hooks.get("06-legacy-sync").is_none());

    // agy config.json patch only sets [agy] keys (`quiet: true`), with Default permissions since no ${VAR} was substituted.
    let agy_cfg_patch = find_patch(
        win_plan,
        &home.join(".gemini").join("config").join("config.json"),
    )
    .ok_or("agy config.json patch")?;
    assert_eq!(agy_cfg_patch.permissions, FilePermissions::Default);
    assert_eq!(agy_cfg_patch.sections["quiet"], json!(true));
    Ok(())
}
