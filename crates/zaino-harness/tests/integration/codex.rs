use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde_json::{Value, json};
use zaino_config::{MachineName, SecretMap, StoreSnapshot};
use zaino_harness::{
    FilePermissions, GenerationContext, GenerationWarning, Harness, LoginError, LoginInputs,
    LoginMode, NativeOverridePaths, NativeTargetKind, TargetPlatform, UnsupportedReason,
    UsageSource, apply_json_patch, clean_stale_json_sections, load_store,
    parse_toml_as_json_object, plan_harness_generation,
    plan_harness_generation_with_command_filter,
};

fn build_fixture_store(root: &Path) -> Result<StoreSnapshot, Box<dyn std::error::Error>> {
    let store_root = Harness::store_root(root.to_path_buf());
    Ok(load_store(&store_root)?)
}

fn write_file(path: &Path, content: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, content)
}

fn make_ctx<'a>(
    store: &'a StoreSnapshot,
    store_root: &'a zaino_config::StoreRoot,
    machine: &'a MachineName,
    home: &'a Path,
    native_paths: &'a NativeOverridePaths,
    secrets: &'a SecretMap,
) -> GenerationContext<'a> {
    GenerationContext {
        store,
        store_root,
        hook_script_dir: None,
        machine,
        role: None,
        home_dir: home,
        native_paths,
        secrets,
        platform: TargetPlatform::Unix,
    }
}

#[test]
fn codex_session_and_usage_slots_report_unsupported() {
    assert!(!Harness::Codex.has_session_config());
    let secrets = SecretMap::new();
    let inputs = LoginInputs {
        home: Path::new("/tmp/home"),
        root: Path::new("/tmp/session"),
        secrets: &secrets,
        mode: LoginMode::Shared,
    };
    assert!(matches!(
        Harness::Codex.resolve_login(&inputs),
        Err(LoginError::Unsupported)
    ));
    let login = zaino_harness::ResolvedLogin {
        binding: zaino_harness::LoginBinding::NativeHome,
        secrets: &secrets,
    };
    assert!(matches!(
        Harness::Codex.usage_source(&login),
        UsageSource::Unsupported(UnsupportedReason::NoSource)
    ));
}

#[test]
fn codex_never_writes_role_entries_to_shared_files_and_warns_on_agents_override()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let store_dir = tmp.path().join("store");
    let codex_home = home.join(".codex");
    write_file(&codex_home.join("AGENTS.override.md"), "user override\n")?;

    write_file(
        &store_dir.join("rules/shared.md"),
        "---\nroot: true\n---\nShared rule.\n",
    )?;
    write_file(
        &store_dir.join("rules/role-only.md"),
        "---\nroot: true\nroles:\n  - reviewer\n---\nSecret role rule.\n",
    )?;
    write_file(
        &store_dir.join("skills/shared-skill/SKILL.md"),
        "---\nname: shared-skill\n---\nShared skill body.\n",
    )?;
    write_file(
        &store_dir.join("skills/role-skill/SKILL.md"),
        "---\nname: role-skill\nroles:\n  - reviewer\n---\nRole skill body.\n",
    )?;
    write_file(
        &store_dir.join("mcp/shared-mcp.toml"),
        "transport = \"stdio\"\ncommand = \"npx\"\nargs = [\"shared-server\"]\n",
    )?;
    write_file(
        &store_dir.join("mcp/role-mcp.toml"),
        "roles = [\"reviewer\"]\ntransport = \"stdio\"\ncommand = \"npx\"\nargs = [\"role-server\"]\n",
    )?;
    write_file(
        &store_dir.join("hooks/role-hook.toml"),
        "roles = [\"reviewer\"]\nevent = \"PreToolUse\"\ncommand = \"echo role\"\n",
    )?;
    write_file(
        &store_dir.join("roles/reviewer.toml"),
        "name = \"Reviewer\"\npolicy = \"role-policy\"\ninstructions = \"Role instructions.\"\n",
    )?;
    write_file(
        &store_dir.join("policies/role-policy.toml"),
        "name = \"Role Policy\"\nmode = \"default\"\ndeny = [\"Bash(rm -rf)\"]\n",
    )?;

    let store_root = Harness::store_root(store_dir);
    let store = load_store(&store_root).expect("load store");
    let machine = MachineName::new("test-machine").expect("machine");
    let native_paths = NativeOverridePaths::new(home.join(".claude"), home.join(".claude.json"));
    let secrets = SecretMap::new();
    let mut ctx = make_ctx(
        &store,
        &store_root,
        &machine,
        &home,
        &native_paths,
        &secrets,
    );
    ctx.role = store.structured.resolve_role("reviewer");

    let plan = plan_harness_generation(Harness::Codex, &ctx).expect("plan codex");

    // AGENTS.override.md warning emitted and file untouched.
    assert!(plan.warnings.iter().any(|w| matches!(
        w,
        GenerationWarning::InstructionsOverridden {
            harness: Harness::Codex,
            ignored_file: "AGENTS.md",
            override_file: "AGENTS.override.md",
        }
    )));
    assert_eq!(
        fs::read_to_string(codex_home.join("AGENTS.override.md")).expect("read override"),
        "user override\n"
    );

    let agents = plan
        .files
        .iter()
        .find(|f| f.target_path == codex_home.join("AGENTS.md"))
        .expect("AGENTS.md planned");
    let agents_text = String::from_utf8(agents.contents.clone()).expect("utf8");
    assert!(agents_text.contains("Shared rule."));
    assert!(!agents_text.contains("Secret role rule."));
    assert!(!agents_text.contains("Role instructions."));

    // Skills stay under ~/.codex/skills/, never ~/.agents/skills/.
    assert!(
        plan.files
            .iter()
            .any(|f| f.target_path == codex_home.join("skills/shared-skill/SKILL.md"))
    );
    assert!(
        !plan
            .files
            .iter()
            .any(|f| f.target_path.to_string_lossy().contains("role-skill"))
    );
    assert!(
        !plan
            .files
            .iter()
            .any(|f| f.target_path.to_string_lossy().contains(".agents/skills"))
    );

    // Role policy never reaches shared rules/zaino.rules.
    assert!(
        !plan
            .files
            .iter()
            .any(|f| f.target_path == codex_home.join("rules/zaino.rules"))
    );

    // Role MCP server and Role hook never reach config.toml.
    let patch = plan
        .json_patches
        .iter()
        .find(|p| p.target_path == codex_home.join("config.toml"))
        .expect("config.toml patch");
    let servers = patch.sections["mcp_servers"].as_object().expect("servers");
    assert!(servers.contains_key("shared-mcp"));
    assert!(!servers.contains_key("role-mcp"));
    assert!(!patch.sections.contains_key("hooks"));
    Ok(())
}

#[test]
fn codex_rules_escape_starlark_refuse_unexpressible_guards_and_protect_secrets()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let store_dir = tmp.path().join("store");
    let codex_home = home.join(".codex");

    write_file(
        &store_dir.join("settings.toml"),
        "default_policy = \"strict\"\n",
    )?;
    write_file(
        &store_dir.join("policies/strict.toml"),
        r#"name = "Strict"
mode = "default"
deny = [
    "Bash(git push --force)",
    "Bash(echo \"\"\"${SYNTH_TOKEN}\"\"\")",
    "Bash(git * --hard)",
    "Edit(/etc/*)",
    "Bash(cat file | sh)",
]
ask = ["Bash(npm publish)"]
allow = ["Bash(git status:*)"]
"#,
    )?;

    let store = build_fixture_store(&store_dir)?;
    let store_root = Harness::store_root(store_dir);
    let machine = MachineName::new("test-machine").expect("machine");
    let native_paths = NativeOverridePaths::new(home.join(".claude"), home.join(".claude.json"));
    let mut secrets = SecretMap::new();
    secrets.insert_env("SYNTH_TOKEN".into(), "a\\b\"c\"\"\"e".into());
    let ctx = make_ctx(
        &store,
        &store_root,
        &machine,
        &home,
        &native_paths,
        &secrets,
    );

    let plan = plan_harness_generation(Harness::Codex, &ctx).expect("plan codex");
    let rules = plan
        .files
        .iter()
        .find(|f| f.target_path == codex_home.join("rules/zaino.rules"))
        .expect("rules/zaino.rules");
    assert_eq!(rules.permissions, FilePermissions::UserOnly);

    let text = String::from_utf8(rules.contents.clone()).expect("utf8");
    assert!(
        text.contains(r#"prefix_rule(pattern=["git", "push", "--force"], decision="forbidden")"#)
    );
    assert!(text.contains(r#"prefix_rule(pattern=["npm", "publish"], decision="prompt")"#));
    assert!(text.contains(r#"prefix_rule(pattern=["git", "status"], decision="allow")"#));
    // Verify quotes, backslashes, and triple quotes are escaped safely.
    assert!(text.contains(r#"a\\b\"c\"\"\"e"#), "got: {text}");
    assert!(!text.contains("\"\"\""), "raw triple quote leaked: {text}");

    // Verify all 3 unexpressible rules were refused with warnings.
    let refused: Vec<_> = plan
        .warnings
        .iter()
        .filter_map(|w| match w {
            GenerationWarning::UnsupportedPolicyRule { rule, .. } => Some(rule.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(refused.len(), 3, "unexpected refused rules: {refused:?}");
    Ok(())
}

#[test]
fn codex_gates_unapproved_commands_and_unknown_settings_and_handles_toml_scan()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let store_dir = tmp.path().join("store");

    write_file(
        &store_dir.join("settings.toml"),
        "[codex]\nnotify = [\"say\", \"done\"]\nunknown_custom_key = \"val\"\n",
    )?;
    write_file(
        &store_dir.join("mcp/srv.toml"),
        "transport = \"stdio\"\ncommand = \"npx\"\nargs = [\"srv\"]\n",
    )?;
    write_file(
        &store_dir.join("hooks/pre.toml"),
        "event = \"PreToolUse\"\ntool = \"shell\"\ncommand = \"echo hi\"\n",
    )?;

    let store = build_fixture_store(&store_dir)?;
    let store_root = Harness::store_root(store_dir);
    let machine = MachineName::new("test-machine").expect("machine");
    let native_paths = NativeOverridePaths::new(home.join(".claude"), home.join(".claude.json"));
    let secrets = SecretMap::new();
    let ctx = make_ctx(
        &store,
        &store_root,
        &machine,
        &home,
        &native_paths,
        &secrets,
    );

    let mut seen = Vec::new();
    let plan = plan_harness_generation_with_command_filter(Harness::Codex, &ctx, &mut |cmd| {
        seen.push(cmd.name.to_owned());
        false
    })
    .expect("plan codex");

    for expected in ["srv", "pre", "notify", "unknown_custom_key"] {
        assert!(
            seen.iter().any(|name| name == expected),
            "expected approval prompt for {expected}, saw {seen:?}"
        );
    }
    if let Some(patch) = plan
        .json_patches
        .iter()
        .find(|p| p.target_path == home.join(".codex/config.toml"))
    {
        assert!(
            patch.sections.is_empty(),
            "unapproved sections must not be written: {:?}",
            patch.sections.keys().collect::<Vec<_>>()
        );
    }

    // Broken config.toml blocks the approval scan.
    let err = Harness::Codex.visit_native_commands(
        &NativeTargetKind::SettingsWithGuards,
        b"[broken",
        &mut |_| {},
    );
    assert!(err.is_err(), "broken config.toml must error");

    // Blank config.toml produces no commands.
    let mut visited = 0usize;
    Harness::Codex
        .visit_native_commands(
            &NativeTargetKind::SettingsWithGuards,
            b"   \n\t\n",
            &mut |_| visited += 1,
        )
        .expect("blank config.toml");
    assert_eq!(visited, 0);
    Ok(())
}

#[test]
fn codex_config_toml_partial_ownership_preserves_foreign_bytes_escapes_and_handles_drift() {
    let target = Path::new("/tmp/codex/config.toml");
    let existing = b"# unix comment\nforeign_a = 1\n# windows comment\r\nforeign_b = 'keep'\r\n";

    let mut sections = BTreeMap::new();
    sections.insert(
        "developer_instructions".to_owned(),
        Value::String("line1\nquote=\" backslash=\\ triple=\"\"\"".to_owned()),
    );
    sections.insert(
        "mcp_servers".to_owned(),
        json!({ "one": { "command": "npx", "args": ["one"] } }),
    );
    let patch = zaino_harness::PlannedJsonPatch {
        target_path: target.to_path_buf(),
        harness: Harness::Codex,
        sources: vec!["settings.toml".to_owned()],
        sections,
        permissions: FilePermissions::UserOnly,
        carryover: zaino_harness::PatchCarryover::default(),
    };

    let merged = apply_json_patch(Some(existing), &patch, None, &BTreeSet::new()).expect("merge");
    assert_eq!(merged.permissions, FilePermissions::UserOnly);
    let text = String::from_utf8(merged.bytes.clone()).expect("utf8");
    assert!(
        text.starts_with(
            "# unix comment\nforeign_a = 1\n# windows comment\r\nforeign_b = 'keep'\r\n"
        )
    );

    // Parse back and verify escaping round-trips identically.
    let parsed = parse_toml_as_json_object(&merged.bytes).expect("parse merged");
    assert_eq!(
        parsed["developer_instructions"],
        Value::String("line1\nquote=\" backslash=\\ triple=\"\"\"".to_owned())
    );

    // Drift: modify owned key on disk, verify stale clean retains it and reports drift.
    let drifted = text.replace("npx", "other");
    let clean = clean_stale_json_sections(
        target,
        drifted.as_bytes(),
        &merged.manifest_entry,
        &BTreeSet::new(),
    )
    .expect("clean drifted");
    assert!(clean.drifted_keys.contains(&"mcp_servers".to_owned()));
    assert!(
        clean.updated_bytes.is_some(),
        "clean non-drifted key removed"
    );
    let after_clean = String::from_utf8(clean.updated_bytes.expect("bytes")).expect("utf8");
    assert!(!after_clean.contains("developer_instructions"));
    assert!(after_clean.contains("other"));
    assert!(after_clean.contains("foreign_a = 1"));
    assert!(after_clean.contains("foreign_b = 'keep'"));
}
