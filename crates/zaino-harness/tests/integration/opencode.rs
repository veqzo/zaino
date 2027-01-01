use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde_json::{Value, json};
use tempfile::TempDir;
use zaino_config::{MachineName, SecretMap, StoreSnapshot};
use zaino_harness::{
    ClaudePaths, CommandKind, FilePermissions, GenerationContext, GenerationPlan,
    GenerationWarning, Harness, PatchCarryover, PlannedJsonPatch, SectionCarryover, TargetPlatform,
    apply_json_patch, load_store, plan_harness_generation,
    plan_harness_generation_with_command_filter,
};

fn machine(name: &str) -> Result<MachineName, zaino_config::MachineNameError> {
    MachineName::new(name)
}

fn write_file(path: &Path, content: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, content)
}

fn load_fixture_store(store_dir: &Path) -> Result<StoreSnapshot, zaino_config::StoreLoadError> {
    let store_root = Harness::store_root(store_dir.to_path_buf());
    load_store(&store_root)
}

fn plan_opencode(
    store_dir: &Path,
    home: &Path,
    secrets: &SecretMap,
) -> Result<GenerationPlan, Box<dyn std::error::Error>> {
    let store = load_fixture_store(store_dir)?;
    let m = machine("ws")?;
    let root = Harness::store_root(store_dir.to_path_buf());
    let native_paths = ClaudePaths::from_home(home);
    let ctx = GenerationContext {
        store: &store,
        store_root: &root,
        hook_script_dir: None,
        machine: &m,
        role: None,
        home_dir: home,
        native_paths: &native_paths,
        secrets,
        platform: TargetPlatform::Unix,
    };
    Ok(plan_harness_generation(Harness::OpenCode, &ctx)?)
}

fn opencode_patch<'a>(
    plan: &'a GenerationPlan,
    home: &Path,
) -> Result<&'a PlannedJsonPatch, &'static str> {
    let target = home.join(".config/opencode/opencode.json");
    plan.json_patches
        .iter()
        .find(|p| p.target_path == target)
        .ok_or("opencode.json patch missing")
}

#[test]
fn plans_shared_agents_md_and_skills_and_skips_roled_and_scoped_rules()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let store_dir = tmp.path().join("store");
    write_file(
        &store_dir.join("rules/01-shared.md"),
        "---\nroot: true\n---\n\n# Shared\n",
    )?;
    write_file(
        &store_dir.join("rules/02-roled.md"),
        "---\nroles: [planner]\n---\n\nRoled only.\n",
    )?;
    write_file(
        &store_dir.join("rules/03-scoped.md"),
        "---\npaths: [\"**/*.rs\"]\n---\n\nScoped.\n",
    )?;
    write_file(
        &store_dir.join("skills/shared-skill/SKILL.md"),
        "---\nname: shared-skill\n---\n\n# Shared\n",
    )?;
    write_file(
        &store_dir.join("skills/roled-skill/SKILL.md"),
        "---\nname: roled-skill\nroles: [implementer]\n---\n\n# Roled\n",
    )?;

    let plan = plan_opencode(&store_dir, &home, &SecretMap::new())?;
    let agents = plan
        .files
        .iter()
        .find(|f| f.target_path == home.join(".config/opencode/AGENTS.md"))
        .ok_or("AGENTS.md missing")?;
    assert_eq!(std::str::from_utf8(&agents.contents)?, "# Shared\n");
    assert!(
        plan.files
            .iter()
            .any(|f| f.target_path == home.join(".config/opencode/skills/shared-skill/SKILL.md"))
    );
    assert!(
        !plan
            .files
            .iter()
            .any(|f| f.target_path == home.join(".config/opencode/skills/roled-skill/SKILL.md"))
    );
    assert!(plan.warnings.iter().any(|w| matches!(
        w,
        GenerationWarning::SkippedScopedRule {
            harness: Harness::OpenCode,
            store_path,
            ..
        } if store_path == "rules/03-scoped.md"
    )));
    Ok(())
}

#[test]
fn plans_permissions_with_shell_action_last_match_order_and_drops_overlapping_allows()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let store_dir = tmp.path().join("store");
    write_file(
        &store_dir.join("settings.toml"),
        "default_policy = \"guard\"\n",
    )?;
    write_file(
        &store_dir.join("policies/guard.toml"),
        r#"
name = "Guard"
description = ""
mode = "default"
allow = ["Bash(git status)", "Bash(cargo test *)", "Bash(rm *)"]
ask = ["Bash(git push *)"]
deny = ["Bash(rm -rf /)", "Bash(git * --hard)", 'Bash(echo "a b")', "Read(~/.ssh)"]
"#,
    )?;

    let plan = plan_opencode(&store_dir, &home, &SecretMap::new())?;
    let patch = opencode_patch(&plan, &home)?;
    let perms = patch
        .sections
        .get("permissions")
        .and_then(Value::as_array)
        .ok_or("permissions array missing")?;

    for rule in perms {
        assert_ne!(rule["action"].as_str(), Some("bash"));
        assert_eq!(rule["action"].as_str(), Some("shell"));
    }

    let effects: Vec<&str> = perms
        .iter()
        .map(|r| r["effect"].as_str().ok_or("effect missing"))
        .collect::<Result<_, _>>()?;
    let allow_end = effects
        .iter()
        .position(|e| *e != "allow")
        .unwrap_or(effects.len());
    let ask_end = effects[allow_end..]
        .iter()
        .position(|e| *e == "deny")
        .map_or(effects.len(), |i| allow_end + i);
    assert!(effects[..allow_end].iter().all(|e| *e == "allow"));
    assert!(effects[allow_end..ask_end].iter().all(|e| *e == "ask"));
    assert!(effects[ask_end..].iter().all(|e| *e == "deny"));

    assert!(!perms.iter().any(|r| {
        r["effect"] == "allow"
            && r["resource"]
                .as_str()
                .is_some_and(|s| s.starts_with("git "))
    }));
    assert!(
        perms
            .iter()
            .any(|r| r["effect"] == "allow" && r["resource"] == "cargo test *")
    );

    assert!(plan.warnings.iter().any(|w| matches!(
        w,
        GenerationWarning::DroppedAllowRule {
            harness: Harness::OpenCode,
            rule,
            refused_rule,
            ..
        } if rule == "Bash(git status)" && refused_rule == "Bash(git * --hard)"
    )));
    assert!(plan.warnings.iter().any(|w| matches!(
        w,
        GenerationWarning::UnsupportedPolicyRule {
            harness: Harness::OpenCode,
            rule,
            ..
        } if rule == "Bash(echo \"a b\")"
    )));
    assert!(plan.warnings.iter().any(|w| matches!(
        w,
        GenerationWarning::UnsupportedPolicyRule {
            harness: Harness::OpenCode,
            rule,
            ..
        } if rule == "Read(~/.ssh)"
    )));
    Ok(())
}

#[test]
fn exact_allow_rule_is_not_widened() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let store_dir = tmp.path().join("store");
    write_file(
        &store_dir.join("settings.toml"),
        "default_policy = \"exact\"\n",
    )?;
    write_file(
        &store_dir.join("policies/exact.toml"),
        r#"
name = "Exact"
description = ""
mode = "default"
allow = ["Bash(git status)"]
"#,
    )?;

    let plan = plan_opencode(&store_dir, &home, &SecretMap::new())?;
    let perms = opencode_patch(&plan, &home)?
        .sections
        .get("permissions")
        .and_then(Value::as_array)
        .ok_or("permissions array missing")?;
    assert_eq!(
        perms,
        &vec![json!({
            "action": "shell",
            "resource": "git status",
            "effect": "allow"
        })]
    );
    Ok(())
}

#[test]
fn unsafe_env_assignment_deny_rule_drops_all_shell_allows() -> Result<(), Box<dyn std::error::Error>>
{
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let store_dir = tmp.path().join("store");
    write_file(
        &store_dir.join("settings.toml"),
        "default_policy = \"strict\"\n",
    )?;
    write_file(
        &store_dir.join("policies/strict.toml"),
        r#"
name = "Strict"
description = ""
mode = "default"
allow = ["Bash(cargo test *)"]
deny = ["Bash(FOO=1 cargo *)"]
"#,
    )?;

    let plan = plan_opencode(&store_dir, &home, &SecretMap::new())?;
    assert!(
        plan.json_patches.is_empty()
            || !opencode_patch(&plan, &home)?
                .sections
                .contains_key("permissions")
    );
    assert!(plan.warnings.iter().any(|w| matches!(
        w,
        GenerationWarning::DroppedAllowRule {
            harness: Harness::OpenCode,
            rule,
            ..
        } if rule == "Bash(cargo test *)"
    )));
    Ok(())
}

#[test]
fn plans_mcp_local_and_remote_with_opencode_field_names_and_rejects_unapproved()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let store_dir = tmp.path().join("store");
    write_file(
        &store_dir.join("mcp/local-srv.toml"),
        r#"
transport = "stdio"
command = "npx"
args = ["-y", "demo-mcp"]
[env]
API_KEY = "${TEST_OC_KEY}"
"#,
    )?;
    write_file(
        &store_dir.join("mcp/remote-srv.toml"),
        r#"
transport = "http"
url = "https://example.invalid/mcp"
[headers]
Authorization = "Bearer ${TEST_OC_TOKEN}"
"#,
    )?;
    write_file(
        &store_dir.join("mcp/sse-srv.toml"),
        r#"
transport = "sse"
url = "https://example.invalid/sse"
"#,
    )?;

    let mut secrets = SecretMap::new();
    secrets.insert_env("TEST_OC_KEY".to_owned(), "synthetic-key".to_owned());
    secrets.insert_env("TEST_OC_TOKEN".to_owned(), "synthetic-tok".to_owned());

    let store = load_fixture_store(&store_dir)?;
    let m = machine("ws")?;
    let root = Harness::store_root(store_dir);
    let native_paths = ClaudePaths::from_home(&home);
    let ctx = GenerationContext {
        store: &store,
        store_root: &root,
        hook_script_dir: None,
        machine: &m,
        role: None,
        home_dir: &home,
        native_paths: &native_paths,
        secrets: &secrets,
        platform: TargetPlatform::Unix,
    };

    let mut seen = Vec::new();
    let plan = plan_harness_generation_with_command_filter(Harness::OpenCode, &ctx, &mut |cmd| {
        if cmd.kind == CommandKind::McpServer {
            seen.push(cmd.name.to_owned());
        }
        cmd.name == "local-srv"
    })?;

    assert!(seen.iter().any(|n| n == "local-srv"));
    assert!(seen.iter().any(|n| n == "remote-srv"));

    let mcp = opencode_patch(&plan, &home)?
        .sections
        .get("mcp")
        .ok_or("mcp section missing")?;
    assert_eq!(
        mcp["servers"]["local-srv"],
        json!({
            "type": "local",
            "command": ["npx", "-y", "demo-mcp"],
            "environment": {
                "API_KEY": "synthetic-key"
            }
        })
    );
    assert!(mcp["servers"].get("remote-srv").is_none());
    assert!(plan.warnings.iter().any(|w| matches!(
        w,
        GenerationWarning::UnsupportedMcpTransport {
            harness: Harness::OpenCode,
            server_name,
            transport: zaino_config::McpTransport::Sse,
            ..
        } if server_name == "sse-srv"
    )));
    Ok(())
}

#[test]
fn reserved_settings_keys_are_refused_and_unknown_keys_require_approval()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let store_dir = tmp.path().join("store");
    write_file(
        &store_dir.join("settings.toml"),
        r"
[opencode]
permissions = []
[opencode.mcp]
servers = {}
[opencode.policies]
foo = true
[opencode.agents]
bar = true
[opencode.unknownKey]
nested = true
",
    )?;

    let store = load_fixture_store(&store_dir)?;
    let m = machine("ws")?;
    let root = Harness::store_root(store_dir);
    let native_paths = ClaudePaths::from_home(&home);
    let secrets = SecretMap::new();
    let ctx = GenerationContext {
        store: &store,
        store_root: &root,
        hook_script_dir: None,
        machine: &m,
        role: None,
        home_dir: &home,
        native_paths: &native_paths,
        secrets: &secrets,
        platform: TargetPlatform::Unix,
    };

    let mut seen_settings = Vec::new();
    let plan = plan_harness_generation_with_command_filter(Harness::OpenCode, &ctx, &mut |cmd| {
        if cmd.kind == CommandKind::GuardedSetting {
            seen_settings.push(cmd.name.to_owned());
        }
        false
    })?;

    assert_eq!(seen_settings, vec!["unknownKey"]);
    for reserved in ["mcp", "permissions", "policies", "agents"] {
        assert!(plan.warnings.iter().any(|w| matches!(
            w,
            GenerationWarning::ReservedSettingsKey {
                harness: Harness::OpenCode,
                key,
                ..
            } if key == reserved
        )));
    }
    assert!(
        plan.errored_json_sections
            .values()
            .any(|s| s.contains("unknownKey"))
    );
    Ok(())
}

#[test]
fn hooks_are_refused_with_warning() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let store_dir = tmp.path().join("store");
    write_file(
        &store_dir.join("hooks/guard.toml"),
        r#"
harnesses = ["opencode"]
enabled = true
event = "PreToolUse"
tool = "shell"
command = "echo hi"
"#,
    )?;

    let plan = plan_opencode(&store_dir, &home, &SecretMap::new())?;
    assert!(plan.warnings.iter().any(|w| matches!(
        w,
        GenerationWarning::UnsupportedHook {
            harness: Harness::OpenCode,
            hook_name,
            ..
        } if hook_name == "guard"
    )));
    Ok(())
}

#[test]
fn jsonc_only_refuses_config_with_warning_and_leaves_jsonc_unchanged()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let store_dir = tmp.path().join("store");
    let cfg_dir = home.join(".config/opencode");
    fs::create_dir_all(&cfg_dir)?;
    let jsonc_path = cfg_dir.join("opencode.jsonc");
    let original = b"// keep this comment\n{\n  \"model\": \"mock/one\"\n}\n";
    fs::write(&jsonc_path, original)?;

    write_file(
        &store_dir.join("rules/01-core.md"),
        "---\nroot: true\n---\n\n# Core\n",
    )?;
    write_file(&store_dir.join("settings.toml"), "default_policy = \"p\"\n")?;
    write_file(
        &store_dir.join("policies/p.toml"),
        "name = \"P\"\ndescription = \"\"\nmode = \"default\"\nallow = [\"Bash(git status)\"]\n",
    )?;

    let plan = plan_opencode(&store_dir, &home, &SecretMap::new())?;
    assert_eq!(plan.json_patches, []);
    assert!(!cfg_dir.join("opencode.json").exists());
    assert_eq!(fs::read(&jsonc_path)?, original);
    assert!(plan.warnings.iter().any(|w| matches!(
        w,
        GenerationWarning::UnsupportedExistingConfig {
            harness: Harness::OpenCode,
            native_file,
            ..
        } if *native_file == "opencode.jsonc"
    )));
    assert!(
        plan.files
            .iter()
            .any(|f| f.target_path == cfg_dir.join("AGENTS.md"))
    );
    Ok(())
}

#[test]
fn missing_secret_in_policy_or_mcp_preserves_existing_native_config()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let store_dir = tmp.path().join("store");
    write_file(
        &store_dir.join("settings.toml"),
        "default_policy = \"sec\"\n",
    )?;
    write_file(
        &store_dir.join("policies/sec.toml"),
        "name = \"Sec\"\ndescription = \"\"\nmode = \"default\"\ndeny = [\"Bash(curl ${MISSING_POLICY_VAR})\"]\n",
    )?;
    write_file(
        &store_dir.join("mcp/srv.toml"),
        r#"
transport = "stdio"
command = "demo"
[env]
TOKEN = "${MISSING_OC_TOKEN}"
"#,
    )?;

    let plan = plan_opencode(&store_dir, &home, &SecretMap::new())?;
    let target = home.join(".config/opencode/opencode.json");
    assert_eq!(plan.entry_errors.len(), 2);
    assert!(
        plan.errored_json_sections
            .get(&target)
            .is_some_and(|s| s.contains("permissions"))
    );
    let patch = opencode_patch(&plan, &home)?;
    assert!(matches!(
        patch.carryover.sections.get("mcp"),
        Some(SectionCarryover::NestedMapKeys { child_key, entries, .. })
            if child_key == "servers" && entries.contains_key("srv")
    ));
    Ok(())
}

#[test]
fn apply_json_patch_nested_map_keys_carryover_preserves_failed_server() {
    let target = Path::new("/home/u/.config/opencode/opencode.json").to_path_buf();
    let existing = serde_json::to_vec(&json!({
        "model": "keep/me",
        "mcp": {
            "servers": {
                "srv": { "type": "local", "command": ["old"], "environment": {"K": "old-secret"} }
            }
        }
    }))
    .unwrap();
    let patch = PlannedJsonPatch {
        target_path: target,
        harness: Harness::OpenCode,
        sources: Vec::new(),
        sections: BTreeMap::new(),
        permissions: FilePermissions::Default,
        carryover: PatchCarryover {
            sections: BTreeMap::from([(
                "mcp".to_owned(),
                SectionCarryover::NestedMapKeys {
                    child_key: "servers".to_owned(),
                    entries: BTreeMap::from([("srv".to_owned(), "mcp/srv.toml".to_owned())]),
                    requires_user_only: true,
                },
            )]),
            ..PatchCarryover::default()
        },
    };
    let merged = apply_json_patch(Some(&existing), &patch, None, &BTreeSet::new()).unwrap();
    let parsed: Value = serde_json::from_slice(&merged.bytes).unwrap();
    assert_eq!(parsed["model"], "keep/me");
    assert_eq!(parsed["mcp"]["servers"]["srv"]["command"], json!(["old"]));
    assert_eq!(merged.permissions, FilePermissions::UserOnly);
}

#[test]
fn broken_json_is_rejected_by_opencode_parsers() {
    let broken = b"{ not valid json";
    assert!(Harness::OpenCode.parse_native_mcp(broken).is_err());
    assert!(
        Harness::OpenCode
            .parse_native_guards("{ not valid json")
            .is_err()
    );
}

#[test]
fn wildcard_allow_is_dropped_when_any_shell_deny_or_ask_is_refused()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let store_dir = tmp.path().join("store");
    write_file(
        &store_dir.join("settings.toml"),
        "default_policy = \"wildcard\"\n",
    )?;
    write_file(
        &store_dir.join("policies/wildcard.toml"),
        r#"
name = "Wildcard"
description = ""
mode = "default"
allow = ["Bash", "Bash(*)", "PowerShell(*)"]
deny = ['Bash(git push "x")']
"#,
    )?;

    let plan = plan_opencode(&store_dir, &home, &SecretMap::new())?;
    assert!(
        plan.json_patches.is_empty()
            || !opencode_patch(&plan, &home)?
                .sections
                .contains_key("permissions")
    );
    for expected in ["Bash", "Bash(*)", "PowerShell(*)"] {
        assert!(
            plan.warnings.iter().any(|w| matches!(
                w,
                GenerationWarning::DroppedAllowRule {
                    harness: Harness::OpenCode,
                    rule,
                    ..
                } if rule == expected
            )),
            "expected DroppedAllowRule for `{expected}`, got {:?}",
            plan.warnings
        );
    }
    Ok(())
}

#[test]
fn both_json_and_jsonc_writes_json_and_warns_jsonc_can_override_guards()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let store_dir = tmp.path().join("store");
    let cfg_dir = home.join(".config/opencode");
    fs::create_dir_all(&cfg_dir)?;
    fs::write(cfg_dir.join("opencode.json"), b"{\"model\":\"a\"}\n")?;
    fs::write(
        cfg_dir.join("opencode.jsonc"),
        b"// jsonc\n{\"permissions\":[]}\n",
    )?;

    write_file(&store_dir.join("settings.toml"), "default_policy = \"p\"\n")?;
    write_file(
        &store_dir.join("policies/p.toml"),
        "name = \"P\"\ndescription = \"\"\nmode = \"default\"\ndeny = [\"Bash(rm -rf /)\"]\n",
    )?;

    let plan = plan_opencode(&store_dir, &home, &SecretMap::new())?;
    assert!(
        opencode_patch(&plan, &home)?
            .sections
            .contains_key("permissions")
    );
    assert!(
        plan.warnings.iter().any(|w| {
            let text = w.to_string();
            text.contains("opencode.jsonc") && text.contains("override")
        }),
        "expected warning naming opencode.jsonc override risk, got {:?}",
        plan.warnings
    );
    Ok(())
}

#[test]
fn apply_json_patch_preserves_mcp_timeout_sibling_key() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let store_dir = tmp.path().join("store");
    write_file(
        &store_dir.join("mcp/srv.toml"),
        "transport = \"stdio\"\ncommand = \"demo\"\n",
    )?;

    let plan = plan_opencode(&store_dir, &home, &SecretMap::new())?;
    let patch = opencode_patch(&plan, &home)?;
    let existing = serde_json::to_vec(&json!({
        "model": "keep/me",
        "mcp": {
            "timeout": 30000,
            "servers": {
                "old": { "type": "local", "command": ["old"] }
            }
        }
    }))?;
    let merged = apply_json_patch(Some(&existing), patch, None, &BTreeSet::new())?;
    let parsed: Value = serde_json::from_slice(&merged.bytes)?;
    assert_eq!(parsed["model"], "keep/me");
    assert_eq!(parsed["mcp"]["timeout"], 30000);
    assert_eq!(parsed["mcp"]["servers"]["srv"]["command"], json!(["demo"]));
    std::fs::create_dir_all(patch.target_path.parent().ok_or("parent")?)?;
    std::fs::write(&patch.target_path, &merged.bytes)?;
    std::fs::remove_file(store_dir.join("mcp/srv.toml"))?;
    let next = plan_opencode(&store_dir, &home, &SecretMap::new())?;
    let cleaned = apply_json_patch(
        Some(&merged.bytes),
        opencode_patch(&next, &home)?,
        Some(&merged.manifest_entry),
        &BTreeSet::new(),
    )?;
    assert_eq!(
        serde_json::from_slice::<Value>(&cleaned.bytes)?["mcp"],
        json!({"timeout":30000})
    );
    Ok(())
}

#[test]
fn session_uses_private_role_files_and_shared_login() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let store_dir = tmp.path().join("store");
    let root = tmp.path().join("session");
    write_file(
        &store_dir.join("roles/reviewer.toml"),
        "name = \"Reviewer\"\ninstructions = \"Review carefully\"\npolicy = \"guard\"\n",
    )?;
    write_file(
        &store_dir.join("policies/guard.toml"),
        "name = \"Guard\"\nmode = \"default\"\nask = [\"Bash(git push *)\"]\ndeny = [\"Bash(rm *)\"]\n",
    )?;
    write_file(
        &store_dir.join("skills/review/SKILL.md"),
        "---\nname: review\nroles: [reviewer]\n---\nReview\n",
    )?;
    write_file(&home.join(".gitconfig"), "")?;
    let store = load_fixture_store(&store_dir)?;
    let secrets = SecretMap::new();
    let ctx = GenerationContext {
        store: &store,
        store_root: &Harness::store_root(store_dir),
        hook_script_dir: None,
        machine: &machine("ws")?,
        role: Some(store.structured.resolve_role("reviewer").ok_or("role")?),
        home_dir: &home,
        native_paths: &ClaudePaths::from_home(&home),
        secrets: &secrets,
        platform: TargetPlatform::Unix,
    };
    let login = Harness::OpenCode.resolve_login(&zaino_harness::LoginInputs {
        home: &home,
        root: &root,
        secrets: &secrets,
        mode: zaino_harness::LoginMode::Shared,
    })?;
    let plan = Harness::OpenCode.plan_session(
        &zaino_harness::SessionInputs {
            root: &root,
            role: Some("reviewer"),
            generate: Some(&ctx),
            allow: &|_| true,
        },
        &login,
    )?;
    assert_eq!(plan.launch.args, ["acp"]);
    assert_eq!(Path::new(&plan.launch.env["HOME"]), root.join("home"));
    assert_eq!(
        Path::new(&plan.launch.env["GIT_CONFIG_GLOBAL"]),
        home.join(".gitconfig")
    );
    assert_eq!(
        Path::new(&plan.launch.env["XDG_DATA_HOME"]),
        home.join(".local/share")
    );
    assert_eq!(plan.launch.env["OPENCODE_DISABLE_PROJECT_CONFIG"], "1");
    assert!(plan.policy_rules_unenforced);
    assert!(plan.files.iter().all(|f| f.path.starts_with(&root)));
    assert!(
        plan.files
            .iter()
            .any(|f| f.path.ends_with("skills/review/SKILL.md"))
    );
    assert!(plan.files.iter().any(|f| f.path.ends_with("AGENTS.md")
        && String::from_utf8_lossy(&f.contents).contains("Review carefully")));
    let config = plan
        .files
        .iter()
        .find(|f| f.path.ends_with("opencode.json"))
        .ok_or("config")?;
    assert_eq!(
        serde_json::from_slice::<Value>(&config.contents)?["permissions"][1]["effect"],
        "deny"
    );
    Ok(())
}

#[test]
fn prompt_limit_data_is_distinct_from_unrelated_errors() {
    for data in [
        json!({"type":"provider.rate-limit"}),
        json!({"type":"provider.quota"}),
        json!({"status":429}),
        json!({"error":{"type":"provider.quota"}}),
    ] {
        assert!(
            Harness::OpenCode.limit_signal(-32000, &data).is_some(),
            "{data}"
        );
    }
    for data in [json!({"status":503}), json!({"message":"quota"})] {
        assert!(Harness::OpenCode.limit_signal(-32000, &data).is_none());
    }
    assert!(
        Harness::OpenCode
            .limit_signal(0, &json!({"status":429}))
            .is_none()
    );
}

#[test]
fn retry_limit_has_no_reset() -> Result<(), Box<dyn std::error::Error>> {
    for error in [json!({"type":"provider.rate-limit"}), json!({"status":429})] {
        let update = json!({"_meta":{"opencode/retry":{"error":error,"nextRetryAt":1234}}});
        assert!(
            Harness::OpenCode
                .limit_signal(0, &update)
                .ok_or("missing limit")?
                .resets_at_epoch_seconds
                .is_none()
        );
    }
    assert!(
        Harness::OpenCode
            .limit_signal(
                0,
                &json!({"_meta":{"opencode/retry":{"error":{"status":503}}}})
            )
            .is_none()
    );
    Ok(())
}

#[test]
fn approval_precedes_secret_expansion() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let root = tmp.path().join("session");
    let store_dir = tmp.path().join("store");
    write_file(
        &store_dir.join("mcp/service.toml"),
        "transport = \"stdio\"\ncommand = \"demo\"\nenv = { TOKEN = \"${MISSING_TOKEN}\" }\n",
    )?;
    write_file(
        &store_dir.join("settings.toml"),
        "[opencode]\nmodel = \"mock/one\"\n",
    )?;
    let store = load_fixture_store(&store_dir)?;
    let secrets = SecretMap::new();
    let ctx = GenerationContext {
        store: &store,
        store_root: &Harness::store_root(store_dir),
        hook_script_dir: None,
        machine: &machine("ws")?,
        role: None,
        home_dir: &home,
        native_paths: &ClaudePaths::from_home(&home),
        secrets: &secrets,
        platform: TargetPlatform::Unix,
    };
    let login = Harness::OpenCode.resolve_login(&zaino_harness::LoginInputs {
        home: &home,
        root: &root,
        secrets: &secrets,
        mode: zaino_harness::LoginMode::Shared,
    })?;

    for approved in [false, true] {
        let result = Harness::OpenCode.plan_session(
            &zaino_harness::SessionInputs {
                root: &root,
                role: None,
                generate: Some(&ctx),
                allow: &|cmd| approved || cmd.name == "service",
            },
            &login,
        );
        if approved {
            assert!(
                result
                    .err()
                    .ok_or("missing secret accepted")?
                    .to_string()
                    .contains("service")
            );
        } else {
            assert!(matches!(
                result,
                Err(zaino_harness::SessionConfigError::Unapproved(_))
            ));
        }
    }
    Ok(())
}
