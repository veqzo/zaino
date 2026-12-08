use std::fs;
use std::path::Path;

use base64::Engine as _;
use serde_json::{Value, json};
use tempfile::TempDir;
use zaino_config::{MachineName, SecretError, SecretMap, StoreRoot, init_store, load_store};
use zaino_harness::{
    FilePermissions, GenerationContext, GenerationPlan, GenerationWarning, Harness,
    HarnessGenerationError, PlannedFile, PlannedJsonPatch, TargetPlatform, plan_generation,
    plan_harness_generation,
};

fn find_file<'a>(plan: &'a GenerationPlan, target: &Path) -> Option<&'a PlannedFile> {
    plan.files.iter().find(|file| file.target_path == target)
}

fn find_patch<'a>(plan: &'a GenerationPlan, target: &Path) -> Option<&'a PlannedJsonPatch> {
    plan.json_patches
        .iter()
        .find(|patch| patch.target_path == target)
}

fn decode_powershell_encoded_command(wrapped: &str) -> Result<String, String> {
    let b64 = wrapped
        .strip_prefix("powershell.exe -NoProfile -NonInteractive -EncodedCommand ")
        .ok_or_else(|| format!("missing PowerShell EncodedCommand prefix: {wrapped}"))?;
    let utf16_le = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|err| format!("invalid base64: {err}"))?;
    let (chunks, rem) = utf16_le.as_chunks::<2>();
    if !rem.is_empty() {
        return Err(format!(
            "UTF-16LE byte count must be even, got {}",
            utf16_le.len()
        ));
    }
    let units: Vec<u16> = chunks.iter().map(|&c| u16::from_le_bytes(c)).collect();
    String::from_utf16(&units).map_err(|err| format!("invalid UTF-16LE: {err}"))
}

#[test]
fn plans_structured_store_for_claude_and_agy_across_platforms() {
    let tmp = TempDir::new().expect("temp dir");
    let home = tmp.path();
    let store_root = StoreRoot::new(home.join(".zaino"));
    init_store(&store_root).expect("init store");

    fs::write(
        store_root.as_path().join("mcp").join("01-stdio.toml"),
        "command = \"npx\"\nargs = [\"-y\", \"mcp-server\"]\n[env]\nAPI_TOKEN = \"${API_TOKEN}\"\nESCAPED = \"$${LITERAL}\"\n",
    )
    .expect("write stdio mcp");
    fs::write(
        store_root.as_path().join("mcp").join("02-http.toml"),
        "url = \"https://mcp.example.com/mcp\"\n[headers]\nAuthorization = \"Bearer ${HTTP_TOKEN}\"\n",
    )
    .expect("write http mcp");
    fs::write(
        store_root.as_path().join("mcp").join("03-sse.toml"),
        "transport = \"sse\"\nurl = \"https://legacy.example.com/sse\"\n",
    )
    .expect("write sse mcp");
    fs::write(
        store_root.as_path().join("mcp").join("04-disabled.toml"),
        "enabled = false\ncommand = \"disabled\"\n",
    )
    .expect("write disabled mcp");

    fs::create_dir_all(store_root.as_path().join("hooks").join("scripts"))
        .expect("create scripts dir");
    fs::write(
        store_root
            .as_path()
            .join("hooks")
            .join("scripts")
            .join("guard.js"),
        "console.log('{}');\n",
    )
    .expect("write guard script");
    fs::write(
        store_root
            .as_path()
            .join("hooks")
            .join("scripts")
            .join("sync.sh"),
        "#!/bin/sh\n",
    )
    .expect("write legacy sync script");

    fs::write(
        store_root.as_path().join("hooks").join("01-shell.toml"),
        "event = \"PreToolUse\"\ntool = \"shell\"\ntimeout = 60\n[command]\nruntime = \"node\"\nscript = \"guard.js\"\nargs = [\"--agent={harness}\", \"--key=${API_TOKEN}\"]\n",
    )
    .expect("write shell hook");
    fs::write(
        store_root.as_path().join("hooks").join("02-edit.toml"),
        "event = \"PostToolUse\"\ntool = \"edit\"\ncommand = \"echo {harness} edited\"\n",
    )
    .expect("write edit hook");
    fs::write(
        store_root.as_path().join("hooks").join("03-subagent.toml"),
        "harnesses = [\"claude\", \"agy\"]\nevent = \"PreToolUse\"\ntool = \"subagent\"\ncommand = \"echo subagent\"\n",
    )
    .expect("write subagent hook");
    fs::write(
        store_root.as_path().join("hooks").join("04-start.toml"),
        "event = \"SessionStart\"\ncommand = \"echo start-{harness}\"\n",
    )
    .expect("write session start hook");
    fs::write(
        store_root.as_path().join("hooks").join("05-end.toml"),
        "event = \"SessionEnd\"\ncommand = \"echo stop-{harness}\"\n",
    )
    .expect("write session end hook");
    fs::write(
        store_root
            .as_path()
            .join("hooks")
            .join("06-legacy-sync.toml"),
        "event = \"SessionEnd\"\n[command]\nscript = \"sync.sh\"\n",
    )
    .expect("write legacy sync hook");

    fs::write(
        store_root.as_path().join("settings.toml"),
        "default_policy = \"standard-dev\"\n\n[claude]\nmodel = \"sonnet\"\n\n[claude.env]\nTOKEN = \"${API_TOKEN}\"\n\n[agy]\nquiet = true\n\n[machines.vps]\ndefault_policy = \"readonly-audit\"\n\n[machines.vps.claude]\nmodel = \"opus\"\n",
    )
    .expect("write settings.toml");

    fs::write(
        store_root.as_path().join("rules").join("note.md"),
        "Markdown ignores ${API_TOKEN} and ${DOES_NOT_EXIST}.\n",
    )
    .expect("write markdown rule");

    let store = load_store(&store_root).expect("load store");
    let ws = MachineName::new("workstation").expect("valid machine");
    let mut secrets = SecretMap::new();
    secrets.insert_env("API_TOKEN".to_owned(), "tok-123".to_owned());
    secrets.insert_env("HTTP_TOKEN".to_owned(), "http-456".to_owned());

    // Windows platform plan: check PowerShell -EncodedCommand wrapping for agy hooks.
    let win_plan = plan_generation(&GenerationContext {
        store: &store,
        store_root: &store_root,
        machine: &ws,
        home_dir: home,
        secrets: &secrets,
        platform: TargetPlatform::Windows,
    })
    .expect("plan generation on windows");
    assert_eq!(win_plan.entry_errors, Vec::new());

    assert!(win_plan.warnings.iter().any(|w| matches!(
        w,
        GenerationWarning::AgyUnsupportedMcpTransport { server_name, .. } if server_name == "03-sse"
    )));
    assert!(win_plan.warnings.iter().any(|w| matches!(
        w,
        GenerationWarning::AgyUnsupportedHookTool { hook_name, .. } if hook_name == "03-subagent"
    )));
    assert!(win_plan.warnings.iter().any(|w| matches!(
        w,
        GenerationWarning::SkippedLegacySyncHook { store_path } if store_path == "hooks/06-legacy-sync.toml"
    )));

    // Markdown body untouched by ${VAR}.
    let claude_rule = std::str::from_utf8(
        &find_file(
            &win_plan,
            &home.join(".claude").join("rules").join("note.md"),
        )
        .expect("claude note.md")
        .contents,
    )
    .expect("utf-8");
    assert!(claude_rule.contains("${API_TOKEN} and ${DOES_NOT_EXIST}"));

    // Claude ~/.claude.json keeps ${API_TOKEN} pass-through while unescaping $${LITERAL} -> ${LITERAL}.
    let claude_json_patch =
        find_patch(&win_plan, &home.join(".claude.json")).expect("claude.json patch");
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
    let claude_settings_patch = find_patch(&win_plan, &home.join(".claude").join("settings.json"))
        .expect("claude settings.json patch");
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

    // agy mcp_config.json substitutes secrets, skips sse, marks UserOnly.
    let agy_mcp_file = find_file(
        &win_plan,
        &home.join(".gemini").join("config").join("mcp_config.json"),
    )
    .expect("agy mcp_config.json");
    assert_eq!(agy_mcp_file.permissions, FilePermissions::UserOnly);
    let agy_mcp: Value = serde_json::from_slice(&agy_mcp_file.contents).expect("parse agy mcp");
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
        &win_plan,
        &home.join(".gemini").join("config").join("hooks.json"),
    )
    .expect("agy hooks.json");
    assert_eq!(agy_hooks_file.permissions, FilePermissions::UserOnly);
    let agy_hooks: Value =
        serde_json::from_slice(&agy_hooks_file.contents).expect("parse agy hooks");
    assert_eq!(
        agy_hooks["01-shell"]["PreToolUse"][0]["matcher"],
        json!("run_command")
    );
    let decoded_shell = decode_powershell_encoded_command(
        agy_hooks["01-shell"]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .expect("command str"),
    )
    .expect("decode shell command");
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
            .expect("edit cmd str"),
    )
    .expect("decode edit command");
    assert_eq!(decoded_edit, "echo agy edited");
    assert!(agy_hooks["04-start"]["SessionStart"].is_array());
    assert!(agy_hooks["05-end"]["Stop"].is_array());
    assert!(agy_hooks.get("03-subagent").is_none());
    assert!(agy_hooks.get("06-legacy-sync").is_none());

    // agy config.json patch only sets [agy] keys (`quiet: true`), with Default permissions since no ${VAR} was substituted.
    let agy_cfg_patch = find_patch(
        &win_plan,
        &home.join(".gemini").join("config").join("config.json"),
    )
    .expect("agy config.json patch");
    assert_eq!(agy_cfg_patch.permissions, FilePermissions::Default);
    assert_eq!(agy_cfg_patch.sections["quiet"], json!(true));

    // Unix platform emits direct POSIX commands for agy hooks.
    let unix_plan = plan_harness_generation(
        Harness::Agy,
        &GenerationContext {
            store: &store,
            store_root: &store_root,
            machine: &ws,
            home_dir: home,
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
            machine: &vps,
            home_dir: home,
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

    let plan = plan_generation(&GenerationContext {
        store: &store,
        store_root: &store_root,
        machine: &ws,
        home_dir: home,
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
        machine: &ws,
        home_dir: home,
        secrets: &secrets,
        platform: TargetPlatform::Unix,
    })
    .expect_err("unknown default_policy must fail");
    assert!(matches!(
        policy_err,
        HarnessGenerationError::UnknownDefaultPolicy { ref policy } if policy == "does-not-exist"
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
        machine: &ws,
        home_dir: home,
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
fn claude_script_hooks_use_exec_form_without_shell_quoting_across_platforms() {
    let tmp = TempDir::new().expect("temp dir");
    let home = tmp.path();
    let store_root = StoreRoot::new(home.join("my $store").join(".zaino"));
    init_store(&store_root).expect("init store");

    let script_with_runtime = store_root
        .as_path()
        .join("hooks")
        .join("scripts")
        .join("sub dir")
        .join("check $1.js");
    fs::create_dir_all(script_with_runtime.parent().expect("parent")).expect("mkdir script dir");
    fs::write(&script_with_runtime, "console.log('ok');\n").expect("write runtime script");

    let direct_script = store_root
        .as_path()
        .join("hooks")
        .join("scripts")
        .join("direct $2.sh");
    fs::write(&direct_script, "#!/bin/sh\n").expect("write direct script");

    fs::write(
        store_root.as_path().join("hooks").join("01-runtime.toml"),
        "event = \"PreToolUse\"\ntool = \"shell\"\n[command]\nruntime = \"node\"\nscript = \"sub dir/check $1.js\"\nargs = [\"--agent={harness}\", \"--val=${DANGEROUS}\"]\n",
    )
    .expect("write runtime hook");
    fs::write(
        store_root.as_path().join("hooks").join("02-direct.toml"),
        "event = \"SessionStart\"\n[command]\nscript = \"direct $2.sh\"\n",
    )
    .expect("write direct hook");
    fs::write(
        store_root.as_path().join("hooks").join("03-inline.toml"),
        "event = \"SessionEnd\"\ncommand = \"echo inline-{harness} ${DANGEROUS}\"\n",
    )
    .expect("write inline hook");

    let store = load_store(&store_root).expect("load store");
    let ws = MachineName::new("workstation").expect("valid machine");
    let mut secrets = SecretMap::new();
    let dangerous = "$(whoami) 'single' \"double\"";
    secrets.insert_env("DANGEROUS".to_owned(), dangerous.to_owned());

    for platform in [TargetPlatform::Windows, TargetPlatform::Unix] {
        let plan = plan_harness_generation(
            Harness::Claude,
            &GenerationContext {
                store: &store,
                store_root: &store_root,
                machine: &ws,
                home_dir: home,
                secrets: &secrets,
                platform,
            },
        )
        .expect("plan claude hooks");

        let settings_patch = find_patch(&plan, &home.join(".claude").join("settings.json"))
            .expect("claude settings patch");
        let hooks = &settings_patch.sections["hooks"];

        let runtime_handler = &hooks["PreToolUse"][0]["hooks"][0];
        assert_eq!(runtime_handler["command"], json!("node"));
        assert_eq!(
            runtime_handler["args"],
            json!([
                script_with_runtime.to_string_lossy(),
                "--agent=claude",
                format!("--val={dangerous}")
            ])
        );

        let direct_handler = &hooks["SessionStart"][0]["hooks"][0];
        assert_eq!(direct_handler["command"], json!("bash"));
        assert_eq!(
            direct_handler["args"],
            json!([direct_script.to_string_lossy()])
        );

        let inline_handler = &hooks["SessionEnd"][0]["hooks"][0];
        assert_eq!(
            inline_handler["command"],
            json!(format!("echo inline-claude {dangerous}"))
        );
        assert!(inline_handler.get("args").is_none());
    }
}

#[test]
fn warns_when_claude_mcp_passthrough_var_is_only_in_dotenv() {
    let tmp = TempDir::new().expect("temp dir");
    let home = tmp.path();
    let store_root = StoreRoot::new(home.join(".zaino"));
    init_store(&store_root).expect("init store");

    fs::write(
        store_root.as_path().join("mcp").join("01-stdio.toml"),
        "command = \"npx\"\nargs = [\"--a=${DOTENV_ONLY}\", \"--b=${BOTH_VAR}\", \"--c=${PROC_ONLY}\"]\n[env]\nDUP = \"${DOTENV_ONLY}\"\nESC = \"$${DOTENV_ONLY_LIT}\"\n",
    )
    .expect("write stdio mcp");
    fs::write(
        store_root.as_path().join("mcp").join("02-http.toml"),
        "url = \"https://example.com/mcp\"\n[headers]\nAuthorization = \"Bearer ${DOTENV_HTTP}\"\n",
    )
    .expect("write http mcp");

    let store = load_store(&store_root).expect("load store");
    let ws = MachineName::new("workstation").expect("valid machine");
    let mut secrets = SecretMap::new();
    secrets.insert_dotenv("DOTENV_ONLY".to_owned(), "dotenv-val-1".to_owned());
    secrets.insert_dotenv("DOTENV_HTTP".to_owned(), "dotenv-val-2".to_owned());
    secrets.insert_dotenv("BOTH_VAR".to_owned(), "dotenv-shadowed".to_owned());
    secrets.insert_env("BOTH_VAR".to_owned(), "env-wins".to_owned());
    secrets.insert_env("PROC_ONLY".to_owned(), "env-only-val".to_owned());

    let plan = plan_generation(&GenerationContext {
        store: &store,
        store_root: &store_root,
        machine: &ws,
        home_dir: home,
        secrets: &secrets,
        platform: TargetPlatform::Unix,
    })
    .expect("plan generation");

    let dotenv_warnings: Vec<_> = plan
        .warnings
        .iter()
        .filter_map(|w| match w {
            GenerationWarning::ClaudeMcpDotenvOnlyVar {
                server_name,
                var_name,
                ..
            } => Some((server_name.as_str(), var_name.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(
        dotenv_warnings,
        vec![("01-stdio", "DOTENV_ONLY"), ("02-http", "DOTENV_HTTP")]
    );

    for warning in &plan.warnings {
        let rendered = warning.to_string();
        assert!(!rendered.contains("dotenv-val-1"));
        assert!(!rendered.contains("dotenv-val-2"));
    }
}

#[test]
fn warns_when_inline_hook_substitutes_env_var_without_changing_output() {
    let tmp = TempDir::new().expect("temp dir");
    let home = tmp.path();
    let store_root = StoreRoot::new(home.join(".zaino"));
    init_store(&store_root).expect("init store");

    let script_path = store_root
        .as_path()
        .join("hooks")
        .join("scripts")
        .join("safe.sh");
    fs::create_dir_all(script_path.parent().expect("parent")).expect("mkdir scripts");
    fs::write(&script_path, "#!/bin/sh\n").expect("write script");

    fs::write(
        store_root
            .as_path()
            .join("hooks")
            .join("01-inline-var.toml"),
        "event = \"SessionStart\"\ncommand = \"echo inline-{harness} ${INLINE_VAR} ${INLINE_VAR} $${ESCAPED_VAR}\"\n",
    )
    .expect("write inline var hook");
    fs::write(
        store_root
            .as_path()
            .join("hooks")
            .join("02-inline-escaped.toml"),
        "event = \"SessionEnd\"\ncommand = \"echo $${ONLY_ESCAPED}\"\n",
    )
    .expect("write escaped inline hook");
    fs::write(
        store_root.as_path().join("hooks").join("03-script-var.toml"),
        "event = \"PreToolUse\"\ntool = \"shell\"\n[command]\nscript = \"safe.sh\"\nargs = [\"${SCRIPT_VAR}\"]\n",
    )
    .expect("write script var hook");

    let store = load_store(&store_root).expect("load store");
    let ws = MachineName::new("workstation").expect("valid machine");
    let mut secrets = SecretMap::new();
    secrets.insert_env("INLINE_VAR".to_owned(), "inline-runtime-val".to_owned());
    secrets.insert_env("SCRIPT_VAR".to_owned(), "script-runtime-val".to_owned());

    let plan = plan_generation(&GenerationContext {
        store: &store,
        store_root: &store_root,
        machine: &ws,
        home_dir: home,
        secrets: &secrets,
        platform: TargetPlatform::Unix,
    })
    .expect("plan generation");

    let inline_warnings: Vec<_> = plan
        .warnings
        .iter()
        .filter_map(|w| match w {
            GenerationWarning::InlineHookVarSubstitution {
                harness,
                hook_name,
                var_name,
                ..
            } => Some((*harness, hook_name.as_str(), var_name.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(
        inline_warnings,
        vec![
            (Harness::Claude, "01-inline-var", "INLINE_VAR"),
            (Harness::Agy, "01-inline-var", "INLINE_VAR"),
        ]
    );

    for warning in &plan.warnings {
        if matches!(warning, GenerationWarning::InlineHookVarSubstitution { .. }) {
            let rendered = warning.to_string();
            assert!(
                rendered.contains("$INLINE_VAR"),
                "expected $INLINE_VAR recommendation in: {rendered}"
            );
            assert!(!rendered.contains("inline-runtime-val"));
        }
    }

    // Substitution behavior remains unchanged.
    let claude_settings =
        find_patch(&plan, &home.join(".claude").join("settings.json")).expect("claude settings");
    assert_eq!(
        claude_settings.sections["hooks"]["SessionStart"][0]["hooks"][0]["command"],
        json!("echo inline-claude inline-runtime-val inline-runtime-val ${ESCAPED_VAR}")
    );
    let agy_hooks: Value = serde_json::from_slice(
        &find_file(
            &plan,
            &home.join(".gemini").join("config").join("hooks.json"),
        )
        .expect("agy hooks.json")
        .contents,
    )
    .expect("parse agy hooks");
    assert_eq!(
        agy_hooks["01-inline-var"]["SessionStart"][0]["command"],
        json!("echo inline-agy inline-runtime-val inline-runtime-val ${ESCAPED_VAR}")
    );
}

#[test]
fn agy_windows_script_hooks_forward_exit_code_while_inline_stays_verbatim() {
    let tmp = TempDir::new().expect("temp dir");
    let home = tmp.path();
    let store_root = StoreRoot::new(home.join(".zaino"));
    init_store(&store_root).expect("init store");

    let runtime_script = store_root
        .as_path()
        .join("hooks")
        .join("scripts")
        .join("sub'dir")
        .join("check $1.js");
    fs::create_dir_all(runtime_script.parent().expect("parent")).expect("mkdir script dir");
    fs::write(&runtime_script, "console.log('ok');\n").expect("write runtime script");

    let direct_script = store_root
        .as_path()
        .join("hooks")
        .join("scripts")
        .join("direct.sh");
    fs::write(&direct_script, "#!/bin/sh\n").expect("write direct script");

    fs::write(
        store_root.as_path().join("hooks").join("01-runtime.toml"),
        "event = \"PreToolUse\"\ntool = \"shell\"\n[command]\nruntime = \"node\"\nscript = \"sub'dir/check $1.js\"\nargs = [\"--agent={harness}\", \"it's ok\"]\n",
    )
    .expect("write runtime hook");
    fs::write(
        store_root.as_path().join("hooks").join("02-direct.toml"),
        "event = \"SessionStart\"\n[command]\nscript = \"direct.sh\"\n",
    )
    .expect("write direct hook");
    fs::write(
        store_root.as_path().join("hooks").join("03-inline.toml"),
        "event = \"SessionEnd\"\ncommand = \"echo inline-{harness}\"\n",
    )
    .expect("write inline hook");

    let store = load_store(&store_root).expect("load store");
    let ws = MachineName::new("workstation").expect("valid machine");
    let secrets = SecretMap::new();
    let plan = plan_harness_generation(
        Harness::Agy,
        &GenerationContext {
            store: &store,
            store_root: &store_root,
            machine: &ws,
            home_dir: home,
            secrets: &secrets,
            platform: TargetPlatform::Windows,
        },
    )
    .expect("plan agy windows hooks");

    let agy_hooks: Value = serde_json::from_slice(
        &find_file(
            &plan,
            &home.join(".gemini").join("config").join("hooks.json"),
        )
        .expect("agy hooks.json")
        .contents,
    )
    .expect("parse agy hooks");

    let decoded_runtime = decode_powershell_encoded_command(
        agy_hooks["01-runtime"]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .expect("runtime cmd"),
    )
    .expect("decode runtime cmd");
    assert_eq!(
        decoded_runtime,
        format!(
            "& 'node' '{}' '--agent=agy' 'it''s ok'; if (-not $?) {{ if ($LASTEXITCODE) {{ exit $LASTEXITCODE }}; exit 1 }}; exit $LASTEXITCODE",
            runtime_script.to_string_lossy().replace('\'', "''")
        )
    );

    let decoded_direct = decode_powershell_encoded_command(
        agy_hooks["02-direct"]["SessionStart"][0]["command"]
            .as_str()
            .expect("direct cmd"),
    )
    .expect("decode direct cmd");
    assert_eq!(
        decoded_direct,
        format!(
            "& 'bash' '{}'; if (-not $?) {{ if ($LASTEXITCODE) {{ exit $LASTEXITCODE }}; exit 1 }}; exit $LASTEXITCODE",
            direct_script.to_string_lossy().replace('\'', "''")
        )
    );

    let decoded_inline = decode_powershell_encoded_command(
        agy_hooks["03-inline"]["Stop"][0]["command"]
            .as_str()
            .expect("inline cmd"),
    )
    .expect("decode inline cmd");
    assert_eq!(decoded_inline, "echo inline-agy");
}

#[test]
fn resolves_script_hook_interpreters_by_extension_and_rejects_unknown_without_runtime() {
    let tmp = TempDir::new().expect("temp dir");
    let home = tmp.path();
    let store_root = StoreRoot::new(home.join(".zaino"));
    init_store(&store_root).expect("init store");

    let scripts_dir = store_root.as_path().join("hooks").join("scripts");
    fs::create_dir_all(&scripts_dir).expect("mkdir scripts");
    for name in [
        "a.sh",
        "b.js",
        "c.mjs",
        "d.cjs",
        "e.py",
        "f.ps1",
        "g.rb",
        "unknown.rb",
        "unknown.cmd",
        "noext",
    ] {
        fs::write(scripts_dir.join(name), "# stub\n").expect("write script");
    }

    fs::write(
        store_root.as_path().join("hooks").join("01-sh.toml"),
        "event = \"SessionStart\"\n[command]\nscript = \"a.sh\"\nargs = [\"{harness}\"]\n",
    )
    .expect("write sh hook");
    fs::write(
        store_root.as_path().join("hooks").join("02-js.toml"),
        "event = \"SessionStart\"\n[command]\nscript = \"b.js\"\n",
    )
    .expect("write js hook");
    fs::write(
        store_root.as_path().join("hooks").join("03-mjs.toml"),
        "event = \"SessionStart\"\n[command]\nscript = \"c.mjs\"\n",
    )
    .expect("write mjs hook");
    fs::write(
        store_root.as_path().join("hooks").join("04-cjs.toml"),
        "event = \"SessionStart\"\n[command]\nscript = \"d.cjs\"\n",
    )
    .expect("write cjs hook");
    fs::write(
        store_root.as_path().join("hooks").join("05-py.toml"),
        "event = \"SessionStart\"\n[command]\nscript = \"e.py\"\n",
    )
    .expect("write py hook");
    fs::write(
        store_root.as_path().join("hooks").join("06-ps1.toml"),
        "event = \"SessionStart\"\n[command]\nscript = \"f.ps1\"\nargs = [\"{harness}\"]\n",
    )
    .expect("write ps1 hook");
    fs::write(
        store_root.as_path().join("hooks").join("07-ruby.toml"),
        "event = \"SessionStart\"\n[command]\nruntime = \"ruby\"\nscript = \"g.rb\"\n",
    )
    .expect("write ruby hook");

    let store = load_store(&store_root).expect("load store");
    let ws = MachineName::new("workstation").expect("machine");
    let secrets = SecretMap::new();

    for platform in [TargetPlatform::Windows, TargetPlatform::Unix] {
        let plan = plan_generation(&GenerationContext {
            store: &store,
            store_root: &store_root,
            machine: &ws,
            home_dir: home,
            secrets: &secrets,
            platform,
        })
        .expect("plan known extensions and explicit runtime");

        let claude_settings = find_patch(&plan, &home.join(".claude").join("settings.json"))
            .expect("claude settings");
        let claude_handlers = claude_settings.sections["hooks"]["SessionStart"][0]["hooks"]
            .as_array()
            .expect("claude SessionStart handlers");
        assert_eq!(claude_handlers[0]["command"], json!("bash"));
        assert_eq!(
            claude_handlers[0]["args"],
            json!([scripts_dir.join("a.sh").to_string_lossy(), "claude"])
        );
        assert_eq!(claude_handlers[1]["command"], json!("node"));
        assert_eq!(
            claude_handlers[1]["args"],
            json!([scripts_dir.join("b.js").to_string_lossy()])
        );
        assert_eq!(claude_handlers[2]["command"], json!("node"));
        assert_eq!(
            claude_handlers[2]["args"],
            json!([scripts_dir.join("c.mjs").to_string_lossy()])
        );
        assert_eq!(claude_handlers[3]["command"], json!("node"));
        assert_eq!(
            claude_handlers[3]["args"],
            json!([scripts_dir.join("d.cjs").to_string_lossy()])
        );
        assert_eq!(claude_handlers[4]["command"], json!("python"));
        assert_eq!(
            claude_handlers[4]["args"],
            json!([scripts_dir.join("e.py").to_string_lossy()])
        );
        assert_eq!(claude_handlers[5]["command"], json!("powershell"));
        assert_eq!(
            claude_handlers[5]["args"],
            json!([
                "-NoProfile",
                "-File",
                scripts_dir.join("f.ps1").to_string_lossy(),
                "claude"
            ])
        );
        assert_eq!(claude_handlers[6]["command"], json!("ruby"));
        assert_eq!(
            claude_handlers[6]["args"],
            json!([scripts_dir.join("g.rb").to_string_lossy()])
        );

        let agy_hooks: Value = serde_json::from_slice(
            &find_file(
                &plan,
                &home.join(".gemini").join("config").join("hooks.json"),
            )
            .expect("agy hooks.json")
            .contents,
        )
        .expect("parse agy hooks");
        let ps1_raw = agy_hooks["06-ps1"]["SessionStart"][0]["command"]
            .as_str()
            .expect("ps1 cmd");
        let ps1_cmd = if platform == TargetPlatform::Windows {
            decode_powershell_encoded_command(ps1_raw).expect("decode ps1 cmd")
        } else {
            ps1_raw.to_owned()
        };
        assert!(ps1_cmd.contains("powershell"));
        assert!(ps1_cmd.contains("-NoProfile"));
        assert!(ps1_cmd.contains("-File"));
        assert!(ps1_cmd.contains("f.ps1"));
    }

    for (bad_script, hook_file) in [
        ("unknown.rb", "bad-rb.toml"),
        ("unknown.cmd", "bad-cmd.toml"),
        ("noext", "bad-noext.toml"),
    ] {
        let hook_path = store_root.as_path().join("hooks").join(hook_file);
        fs::write(
            &hook_path,
            format!("event = \"SessionStart\"\n[command]\nscript = \"{bad_script}\"\n"),
        )
        .expect("write bad hook");
        let bad_store = load_store(&store_root).expect("load store with bad hook");
        for platform in [TargetPlatform::Windows, TargetPlatform::Unix] {
            for harness in [Harness::Claude, Harness::Agy] {
                let err = plan_harness_generation(
                    harness,
                    &GenerationContext {
                        store: &bad_store,
                        store_root: &store_root,
                        machine: &ws,
                        home_dir: home,
                        secrets: &secrets,
                        platform,
                    },
                )
                .expect_err("unknown extension without runtime must fail");
                assert!(matches!(
                    err,
                    HarnessGenerationError::UnsupportedHookScriptExtension { ref script, .. }
                        if script == bad_script
                ));
                assert!(err.to_string().contains(bad_script));
            }
        }
        fs::remove_file(hook_path).expect("cleanup bad hook");
    }
}
