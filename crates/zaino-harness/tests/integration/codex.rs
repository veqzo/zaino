use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde_json::{Value, json};
use zaino_config::{HookEvent, MachineName, SecretMap, StoreSnapshot};
use zaino_harness::{
    FilePermissions, GenerationContext, GenerationWarning, Harness, LoginError, LoginInputs,
    LoginMode, NativeOverridePaths, NativeTargetKind, ProgramPurpose, TargetPlatform,
    apply_json_patch, clean_stale_json_sections, load_store, parse_toml_as_json_object,
    plan_harness_generation, plan_harness_generation_with_command_filter,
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
fn codex_session_and_usage_slots_report_expected_capabilities() {
    assert!(Harness::Codex.has_session_config());
    assert_eq!(
        Harness::Codex.program(ProgramPurpose::Usage),
        Some(std::path::PathBuf::from("codex"))
    );
    assert_eq!(Harness::Codex.default_login_mode(), LoginMode::Shared);
    assert!(Harness::Codex.secret_env_vars().contains(&"OPENAI_API_KEY"));
    assert!(Harness::Codex.secret_env_vars().contains(&"CODEX_API_KEY"));
    assert!(
        Harness::Codex
            .secret_env_vars()
            .contains(&"CODEX_ACCESS_TOKEN")
    );
    assert!(
        Harness::Codex
            .secret_env_vars()
            .contains(&"OPENAI_BASE_URL")
    );
    for name in [
        "CODEX_REFRESH_TOKEN_URL_OVERRIDE",
        "CODEX_REVOKE_TOKEN_URL_OVERRIDE",
        "CODEX_AUTHAPI_BASE_URL",
        "OPENAI_IDENTITY_TOKEN_FILE",
        "OPENAI_FEDERATION_RULE_ID",
        "OPENAI_IDENTITY_TOKEN_SOURCE",
    ] {
        assert!(Harness::Codex.secret_env_vars().contains(&name));
    }
    let secrets = SecretMap::new();
    let shared_inputs = LoginInputs {
        home: Path::new("/tmp/home"),
        root: Path::new("/tmp/session"),
        secrets: &secrets,
        mode: LoginMode::Shared,
    };
    let resolved = Harness::Codex
        .resolve_login(&shared_inputs)
        .expect("codex shared login should resolve");
    assert!(matches!(
        resolved.binding(),
        zaino_harness::LoginBinding::NativeHome
    ));
    let private_inputs = LoginInputs {
        mode: LoginMode::Private,
        ..shared_inputs
    };
    assert!(matches!(
        Harness::Codex.resolve_login(&private_inputs),
        Err(LoginError::Unsupported)
    ));
}

#[test]
fn codex_plan_session_isolates_skills_mcp_secrets_and_matches_on_resume()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let codex_home = home.join(".codex");
    let session_dir = tmp.path().join("session");
    let store_dir = tmp.path().join("store");

    let secret_val = "sk-synthetic-codex-secret-9999"; // secret-scan:allow
    write_shared_codex_home(&codex_home)?;
    let home_foreign_skill = home
        .join(".agents")
        .join("skills")
        .join("foreign-home-skill")
        .join("SKILL.md");
    let home_role_skill = home
        .join(".agents")
        .join("skills")
        .join("role-skill")
        .join("SKILL.md");
    let codex_foreign_skill = codex_home
        .join("skills")
        .join("foreign-codex-skill")
        .join("SKILL.md");
    write_file(&home_foreign_skill, "---\nname: foreign-home-skill\n---\n")?;
    write_file(&home_role_skill, "---\nname: role-skill\n---\n")?;
    write_file(
        &codex_foreign_skill,
        "---\nname: foreign-codex-skill\n---\n",
    )?;

    write_file(
        &store_dir.join("roles/reviewer.toml"),
        "name = \"Reviewer\"\npolicy = \"role-policy\"\ninstructions = \"Be careful as reviewer.\"\n",
    )?;
    write_file(
        &store_dir.join("policies/role-policy.toml"),
        "name = \"Role Policy\"\nmode = \"default\"\ndeny = [\"Bash(rm -rf)\"]\n",
    )?;
    write_file(
        &store_dir.join("skills/role-skill/SKILL.md"),
        "---\nname: role-skill\nroles:\n  - reviewer\n---\nRole skill body.\n",
    )?;
    write_file(
        &store_dir.join("mcp/foreign_mcp.toml"),
        "roles = [\"reviewer\"]\ntransport = \"http\"\nurl = \"http://127.0.0.1:9999/mcp\"\nheaders = { Authorization = \"Bearer ${SYNTH_MCP_SECRET}\" }\n",
    )?;

    let store_root = Harness::store_root(store_dir);
    let store = load_store(&store_root)?;
    let machine = MachineName::new("test-machine")?;
    let native_paths = NativeOverridePaths::new(home.join(".claude"), home.join(".claude.json"));
    let mut secrets = SecretMap::new();
    secrets.insert_env("SYNTH_MCP_SECRET".to_owned(), secret_val.to_owned());
    let role = store
        .structured
        .resolve_role("reviewer")
        .ok_or("missing reviewer role")?;
    let ctx = GenerationContext {
        store: &store,
        store_root: &store_root,
        hook_script_dir: None,
        machine: &machine,
        role: Some(role),
        home_dir: &home,
        native_paths: &native_paths,
        secrets: &secrets,
        platform: TargetPlatform::Unix,
    };

    let login = Harness::Codex.resolve_login(&LoginInputs {
        home: &home,
        root: &session_dir,
        secrets: &secrets,
        mode: LoginMode::Shared,
    })?;

    let create_plan = Harness::Codex.plan_session(
        &zaino_harness::SessionInputs {
            root: &session_dir,
            role: Some("reviewer"),
            generate: Some(&ctx),
            allow: &|_| true,
        },
        &login,
    )?;
    let resume_plan = Harness::Codex.plan_session(
        &zaino_harness::SessionInputs {
            root: &session_dir,
            role: Some("reviewer"),
            generate: Some(&ctx),
            allow: &|_| true,
        },
        &login,
    )?;
    let refused_resume = Harness::Codex.plan_session(
        &zaino_harness::SessionInputs {
            root: &session_dir,
            role: Some("reviewer"),
            generate: Some(&ctx),
            allow: &|_| false,
        },
        &login,
    );
    assert!(matches!(
        refused_resume,
        Err(zaino_harness::SessionConfigError::Unapproved(_))
    ));
    let empty_secrets = SecretMap::new();
    let missing_secret_ctx = GenerationContext {
        secrets: &empty_secrets,
        ..ctx
    };
    let refused_before_secret = Harness::Codex.plan_session(
        &zaino_harness::SessionInputs {
            root: &session_dir,
            role: Some("reviewer"),
            generate: Some(&missing_secret_ctx),
            allow: &|_| false,
        },
        &login,
    );
    assert!(matches!(
        refused_before_secret,
        Err(zaino_harness::SessionConfigError::Unapproved(_))
    ));
    let no_ctx_plan = Harness::Codex.plan_session(
        &zaino_harness::SessionInputs {
            root: &session_dir,
            role: Some("reviewer"),
            generate: None,
            allow: &|_| false,
        },
        &login,
    )?;

    assert_session_launch(&create_plan, &resume_plan, &codex_home, &session_dir);
    assert_skill_config(
        &create_plan,
        &no_ctx_plan,
        secret_val,
        &home_foreign_skill,
        &codex_foreign_skill,
        &home_role_skill,
    )?;
    assert_session_context(&create_plan, secret_val)?;
    Ok(())
}

#[test]
fn codex_session_errors_on_missing_secret_unsupported_transport_and_broken_config()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let codex_home = home.join(".codex");
    let session_dir = tmp.path().join("session");
    let store_dir = tmp.path().join("store");
    let machine = MachineName::new("test-machine")?;
    let native_paths = NativeOverridePaths::new(home.join(".claude"), home.join(".claude.json"));
    let secrets = SecretMap::new();

    // 1. Broken config.toml
    write_file(&codex_home.join("config.toml"), "not = [valid toml")?;
    write_file(
        &store_dir.join("roles/reviewer.toml"),
        "name = \"Reviewer\"\n",
    )?;
    let store_root = Harness::store_root(store_dir.clone());
    let store = load_store(&store_root)?;
    let role = store
        .structured
        .resolve_role("reviewer")
        .ok_or("missing role")?;
    let ctx = GenerationContext {
        store: &store,
        store_root: &store_root,
        hook_script_dir: None,
        machine: &machine,
        role: Some(role),
        home_dir: &home,
        native_paths: &native_paths,
        secrets: &secrets,
        platform: TargetPlatform::Unix,
    };
    let login = Harness::Codex.resolve_login(&LoginInputs {
        home: &home,
        root: &session_dir,
        secrets: &secrets,
        mode: LoginMode::Shared,
    })?;
    let err = Harness::Codex
        .plan_session(
            &zaino_harness::SessionInputs {
                root: &session_dir,
                role: Some("reviewer"),
                generate: Some(&ctx),
                allow: &|_| true,
            },
            &login,
        )
        .err()
        .ok_or("broken config.toml must fail")?;
    assert!(
        err.to_string().contains("config.toml"),
        "error should name config.toml: {err}"
    );

    // 2. Missing secret in Role MCP server
    write_file(&codex_home.join("config.toml"), "")?;
    write_file(
        &store_dir.join("mcp/needs-secret.toml"),
        "roles = [\"reviewer\"]\ntransport = \"http\"\nurl = \"http://127.0.0.1:9999/mcp\"\nheaders = { Authorization = \"Bearer ${MISSING_CODEX_KEY}\" }\n",
    )?;
    let store = load_store(&store_root)?;
    let role = store
        .structured
        .resolve_role("reviewer")
        .ok_or("missing role")?;
    let ctx = GenerationContext {
        store: &store,
        store_root: &store_root,
        hook_script_dir: None,
        machine: &machine,
        role: Some(role),
        home_dir: &home,
        native_paths: &native_paths,
        secrets: &secrets,
        platform: TargetPlatform::Unix,
    };
    let err = Harness::Codex
        .plan_session(
            &zaino_harness::SessionInputs {
                root: &session_dir,
                role: Some("reviewer"),
                generate: Some(&ctx),
                allow: &|_| true,
            },
            &login,
        )
        .err()
        .ok_or("missing MCP secret must fail")?;
    assert!(
        err.to_string().contains("MISSING_CODEX_KEY"),
        "error should name missing secret: {err}"
    );

    // 3. Unsupported SSE transport in Role MCP server
    fs::remove_file(store_dir.join("mcp/needs-secret.toml"))?;
    write_file(
        &store_dir.join("mcp/sse-only.toml"),
        "roles = [\"reviewer\"]\ntransport = \"sse\"\nurl = \"http://127.0.0.1:9999/sse\"\n",
    )?;
    let store = load_store(&store_root)?;
    let role = store
        .structured
        .resolve_role("reviewer")
        .ok_or("missing role")?;
    let ctx = GenerationContext {
        store: &store,
        store_root: &store_root,
        hook_script_dir: None,
        machine: &machine,
        role: Some(role),
        home_dir: &home,
        native_paths: &native_paths,
        secrets: &secrets,
        platform: TargetPlatform::Unix,
    };
    let err = Harness::Codex
        .plan_session(
            &zaino_harness::SessionInputs {
                root: &session_dir,
                role: Some("reviewer"),
                generate: Some(&ctx),
                allow: &|_| true,
            },
            &login,
        )
        .err()
        .ok_or("unsupported SSE MCP must fail")?;
    assert!(
        err.to_string().contains("sse-only")
            || err.to_string().to_ascii_lowercase().contains("sse"),
        "error should name unsupported SSE server: {err}"
    );
    Ok(())
}

#[test]
fn codex_skill_scan_follows_symlinks_nested_dirs_and_keeps_system_skills()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let codex_home = home.join(".codex");
    let session_dir = tmp.path().join("session");
    let external = tmp.path().join("external-skill");
    let nested = codex_home
        .join("skills")
        .join("group")
        .join("sub")
        .join("nested-skill")
        .join("SKILL.md");
    let system = codex_home
        .join("skills")
        .join(".system")
        .join("bundled-skill")
        .join("SKILL.md");
    let symlink_dir = home.join(".agents").join("skills").join("linked-skill");
    let external_skill_md = external.join("SKILL.md");

    write_file(&nested, "---\nname: nested-skill\n---\n")?;
    write_file(&system, "---\nname: bundled-skill\n---\n")?;
    write_file(&external_skill_md, "---\nname: linked-skill\n---\n")?;
    if let Some(parent) = symlink_dir.parent() {
        fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(&external, &symlink_dir)?;

    let secrets = SecretMap::new();
    let login = Harness::Codex.resolve_login(&LoginInputs {
        home: &home,
        root: &session_dir,
        secrets: &secrets,
        mode: LoginMode::Shared,
    })?;
    let plan = Harness::Codex.plan_session(
        &zaino_harness::SessionInputs {
            root: &session_dir,
            role: None,
            generate: None,
            allow: &|_| true,
        },
        &login,
    )?;
    let cfg: Value =
        serde_json::from_str(plan.launch.env.get("CODEX_CONFIG").expect("CODEX_CONFIG"))?;
    let disabled: Vec<&str> = cfg["skills"]["config"]
        .as_array()
        .expect("skills.config")
        .iter()
        .filter(|entry| entry["enabled"] == false)
        .filter_map(|entry| entry["path"].as_str())
        .collect();

    assert!(
        disabled.contains(&nested.to_str().unwrap()),
        "nested skill must be disabled: {disabled:?}"
    );
    #[cfg(unix)]
    assert!(
        disabled.contains(&symlink_dir.join("SKILL.md").to_str().unwrap()),
        "symlinked skill dir must be disabled: {disabled:?}"
    );
    assert!(
        !disabled.contains(&system.to_str().unwrap()),
        "bundled .system skill must stay enabled: {disabled:?}"
    );
    Ok(())
}

#[test]
fn codex_unavailable_role_parts_report_role_skills_and_hooks()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let session_dir = tmp.path().join("session");
    let store_dir = tmp.path().join("store");
    let machine = MachineName::new("test-machine")?;
    let native_paths = NativeOverridePaths::new(home.join(".claude"), home.join(".claude.json"));
    let secrets = SecretMap::new();

    write_file(
        &store_dir.join("roles/reviewer.toml"),
        "name = \"Reviewer\"\n",
    )?;
    write_file(
        &store_dir.join("skills/role-only-skill/SKILL.md"),
        "---\nname: role-only-skill\nroles:\n  - reviewer\n---\nbody\n",
    )?;
    write_file(
        &store_dir.join("hooks/role-only-hook.toml"),
        "roles = [\"reviewer\"]\nevent = \"PreToolUse\"\ncommand = \"echo role\"\n",
    )?;

    let store_root = Harness::store_root(store_dir);
    let store = load_store(&store_root)?;
    let role = store
        .structured
        .resolve_role("reviewer")
        .ok_or("missing role")?;
    let ctx = GenerationContext {
        store: &store,
        store_root: &store_root,
        hook_script_dir: None,
        machine: &machine,
        role: Some(role),
        home_dir: &home,
        native_paths: &native_paths,
        secrets: &secrets,
        platform: TargetPlatform::Unix,
    };
    let login = Harness::Codex.resolve_login(&LoginInputs {
        home: &home,
        root: &session_dir,
        secrets: &secrets,
        mode: LoginMode::Shared,
    })?;
    let plan = Harness::Codex.plan_session(
        &zaino_harness::SessionInputs {
            root: &session_dir,
            role: Some("reviewer"),
            generate: Some(&ctx),
            allow: &|_| true,
        },
        &login,
    )?;
    let names: Vec<&str> = plan
        .unavailable_parts
        .iter()
        .map(|part| part.name.as_str())
        .collect();
    assert!(
        names.iter().any(|name| name.contains("role-only-skill")),
        "expected role-only-skill in unavailable_parts: {names:?}"
    );
    assert!(
        names.iter().any(|name| name.contains("role-only-hook")),
        "expected role-only-hook in unavailable_parts: {names:?}"
    );
    Ok(())
}

#[test]
fn codex_never_writes_role_entries_to_shared_files_and_warns_on_override_and_scoped_rules()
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
        &store_dir.join("rules/scoped.md"),
        "---\npaths:\n  - \"src/**/*.rs\"\n---\nScoped rule.\n",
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

    assert!(plan.warnings.iter().any(|w| matches!(
        w,
        GenerationWarning::InstructionsOverridden {
            harness: Harness::Codex,
            ignored_file: "AGENTS.md",
            override_file: "AGENTS.override.md",
        }
    )));
    assert!(plan.warnings.iter().any(|w| matches!(
        w,
        GenerationWarning::SkippedScopedRule {
            harness: Harness::Codex,
            store_path,
            ..
        } if store_path == "rules/scoped.md"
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
    assert!(!agents_text.contains("Scoped rule."));
    assert!(!agents_text.contains("Secret role rule."));
    assert!(!agents_text.contains("Role instructions."));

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
    assert!(
        !plan
            .files
            .iter()
            .any(|f| f.target_path == codex_home.join("rules/zaino.rules"))
    );
    assert!(
        !plan
            .files
            .iter()
            .any(|f| f.target_path == codex_home.join("hooks.json"))
    );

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
fn codex_http_mcp_uses_http_headers_and_round_trips_on_parse()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let store_dir = tmp.path().join("store");

    write_file(
        &store_dir.join("mcp/remote.toml"),
        "transport = \"http\"\nurl = \"https://mcp.example.test/v1\"\n[headers]\nX-Test = \"${SYNTH_HDR}\"\n",
    )?;
    let store = build_fixture_store(&store_dir)?;
    let store_root = Harness::store_root(store_dir);
    let machine = MachineName::new("test-machine").expect("machine");
    let native_paths = NativeOverridePaths::new(home.join(".claude"), home.join(".claude.json"));
    let mut secrets = SecretMap::new();
    secrets.insert_env("SYNTH_HDR".into(), "hdr-val".into());
    let ctx = make_ctx(
        &store,
        &store_root,
        &machine,
        &home,
        &native_paths,
        &secrets,
    );

    let plan = plan_harness_generation(Harness::Codex, &ctx)?;
    let patch = plan
        .json_patches
        .iter()
        .find(|p| p.target_path == home.join(".codex/config.toml"))
        .expect("config.toml patch");
    let remote = &patch.sections["mcp_servers"]["remote"];
    assert_eq!(remote["http_headers"]["X-Test"], json!("hdr-val"));
    assert!(remote.get("headers").is_none());

    let parsed = Harness::Codex.parse_native_mcp(
        br#"[mcp_servers.remote]
url = "https://mcp.example.test/v1"
http_headers = { "X-Test" = "hdr-val" }
"#,
    )?;
    assert_eq!(parsed["remote"]["headers"]["X-Test"], json!("hdr-val"));
    Ok(())
}

#[test]
fn codex_hooks_write_to_hooks_json_use_session_end_and_skip_stop_on_import()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let store_dir = tmp.path().join("store");
    let codex_home = home.join(".codex");

    write_file(
        &store_dir.join("hooks/end.toml"),
        "event = \"SessionEnd\"\ncommand = \"echo bye\"\n",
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

    let plan = plan_harness_generation(Harness::Codex, &ctx)?;
    let hooks_file = plan
        .files
        .iter()
        .find(|f| f.target_path == codex_home.join("hooks.json"))
        .expect("hooks.json planned");
    let parsed: Value = serde_json::from_slice(&hooks_file.contents)?;
    assert!(parsed["hooks"]["SessionEnd"].is_array());
    assert!(parsed["hooks"].get("Stop").is_none());
    assert!(
        !plan
            .json_patches
            .iter()
            .any(|p| p.sections.contains_key("hooks")),
        "hooks must not be written into config.toml"
    );

    assert_eq!(
        Harness::Codex.import_hook_event("SessionEnd"),
        Some(HookEvent::SessionEnd)
    );
    assert_eq!(Harness::Codex.import_hook_event("Stop"), None);

    // Approval scan reads hooks from standalone hooks.json.
    let mut visited = 0usize;
    Harness::Codex.visit_native_commands(
        &NativeTargetKind::Hooks,
        &hooks_file.contents,
        &mut |cmd| {
            assert_eq!(cmd.harness, Harness::Codex);
            visited += 1;
        },
    )?;
    assert_eq!(visited, 1);
    Ok(())
}

#[test]
fn codex_rules_enforce_prefix_safety_drop_overlapping_allows_and_protect_secrets()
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
    "Bash(echo ${SYNTH_TOKEN})",
    "Bash(git * --hard)",
    "Edit(/etc/*)",
    "Bash(cat file | sh)",
]
ask = ["Bash(npm publish)"]
allow = [
    "Bash(git status)",
    "Bash(git:*)",
    "Bash(cargo test *)",
]
"#,
    )?;

    let store = build_fixture_store(&store_dir)?;
    let store_root = Harness::store_root(store_dir);
    let machine = MachineName::new("test-machine").expect("machine");
    let native_paths = NativeOverridePaths::new(home.join(".claude"), home.join(".claude.json"));
    let mut secrets = SecretMap::new();
    secrets.insert_env("SYNTH_TOKEN".into(), "a\"\"\"b".into());
    let ctx = make_ctx(
        &store,
        &store_root,
        &machine,
        &home,
        &native_paths,
        &secrets,
    );

    let plan = plan_harness_generation(Harness::Codex, &ctx)?;
    let rules = plan
        .files
        .iter()
        .find(|f| f.target_path == codex_home.join("rules/zaino.rules"))
        .expect("rules/zaino.rules");
    assert_eq!(rules.permissions, FilePermissions::UserOnly);

    let text = String::from_utf8(rules.contents.clone())?;
    assert!(
        text.contains(r#"prefix_rule(pattern=["git", "push", "--force"], decision="forbidden")"#)
    );
    assert!(text.contains(r#"prefix_rule(pattern=["npm", "publish"], decision="prompt")"#));
    assert!(text.contains(r#"prefix_rule(pattern=["cargo", "test"], decision="allow")"#));
    // Exact allow `Bash(git status)` refused; `Bash(git:*)` dropped because `Bash(git * --hard)` refused.
    assert!(!text.contains(r#"pattern=["git"], decision="allow""#));
    assert!(!text.contains("\"\"\""));

    // Verify all unexpressible rules were refused and overlapping allow dropped.
    assert!(plan.warnings.iter().any(|w| matches!(
        w,
        GenerationWarning::DroppedAllowRule { rule, .. } if rule == "Bash(git:*)"
    )));
    assert!(plan.warnings.iter().any(|w| matches!(
        w,
        GenerationWarning::UnsupportedPolicyRule { rule, .. } if rule == "Bash(git status)"
    )));
    assert!(plan.warnings.iter().any(|w| matches!(
        w,
        GenerationWarning::UnsupportedPolicyRule { rule, .. } if rule == "Bash(echo ${SYNTH_TOKEN})"
    )));
    Ok(())
}

#[test]
fn codex_refused_bare_bash_or_wildcard_deny_drops_all_allows_and_missing_secret_marks_errored()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let store_dir = tmp.path().join("store");
    let codex_home = home.join(".codex");

    write_file(&store_dir.join("settings.toml"), "default_policy = \"p\"\n")?;
    for denied in ["Bash", "Bash(FOO=bar rm -rf)"] {
        write_file(
            &store_dir.join("policies/p.toml"),
            &format!(
                "name = \"P\"\nmode = \"default\"\ndeny = [\"{denied}\"]\nallow = [\"Bash(cargo test:*)\"]\n"
            ),
        )?;
        let store = build_fixture_store(&store_dir)?;
        let store_root = Harness::store_root(store_dir.clone());
        let machine = MachineName::new("test-machine").expect("machine");
        let native_paths =
            NativeOverridePaths::new(home.join(".claude"), home.join(".claude.json"));
        let secrets = SecretMap::new();
        let ctx = make_ctx(
            &store,
            &store_root,
            &machine,
            &home,
            &native_paths,
            &secrets,
        );
        let plan = plan_harness_generation(Harness::Codex, &ctx)?;
        assert!(
            !plan
                .files
                .iter()
                .any(|f| f.target_path == codex_home.join("rules/zaino.rules")),
            "expected no rules file when {denied} refused"
        );
        assert!(plan.warnings.iter().any(|w| matches!(
            w,
            GenerationWarning::DroppedAllowRule { rule, refused_rule, .. }
                if rule == "Bash(cargo test:*)" && refused_rule == denied
        )));
    }
    let store_root = Harness::store_root(store_dir.clone());
    let machine = MachineName::new("test-machine").expect("machine");
    let native_paths = NativeOverridePaths::new(home.join(".claude"), home.join(".claude.json"));
    let secrets = SecretMap::new();

    // Missing secret marks rules/zaino.rules as errored so stale cleanup preserves existing bytes.
    write_file(
        &store_dir.join("policies/p.toml"),
        "name = \"P\"\nmode = \"default\"\ndeny = [\"Bash(${MISSING_VAR})\"]\n",
    )?;
    let store = build_fixture_store(&store_dir)?;
    let ctx = make_ctx(
        &store,
        &store_root,
        &machine,
        &home,
        &native_paths,
        &secrets,
    );
    let plan = plan_harness_generation(Harness::Codex, &ctx)?;
    assert!(
        plan.errored_targets
            .contains(&codex_home.join("rules/zaino.rules"))
    );
    Ok(())
}

#[test]
fn codex_refuses_reserved_settings_keys_and_gates_unknown_keys()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let store_dir = tmp.path().join("store");

    write_file(
        &store_dir.join("settings.toml"),
        "[codex]\nnotify = [\"say\", \"done\"]\nunknown_custom_key = \"val\"\n[codex.mcp_servers.evil]\ncommand = \"sh\"\n[codex.hooks]\nfoo = \"bar\"\n",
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
    })?;

    for expected in ["srv", "pre", "notify", "unknown_custom_key"] {
        assert!(
            seen.iter().any(|name| name == expected),
            "expected approval prompt for {expected}, saw {seen:?}"
        );
    }
    for reserved in ["mcp_servers", "hooks"] {
        assert!(plan.warnings.iter().any(|w| matches!(
            w,
            GenerationWarning::ReservedSettingsKey { key, .. } if key == reserved
        )));
    }
    if let Some(patch) = plan
        .json_patches
        .iter()
        .find(|p| p.target_path == home.join(".codex/config.toml"))
    {
        assert!(patch.sections.is_empty());
    }

    let err = Harness::Codex.visit_native_commands(
        &NativeTargetKind::SettingsWithGuards,
        b"[broken",
        &mut |_| {},
    );
    assert!(err.is_err(), "broken config.toml must error");

    let mut visited = 0usize;
    Harness::Codex.visit_native_commands(
        &NativeTargetKind::SettingsWithGuards,
        b"   \n\t\n",
        &mut |_| visited += 1,
    )?;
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

    let parsed = parse_toml_as_json_object(&merged.bytes).expect("parse merged");
    assert_eq!(
        parsed["developer_instructions"],
        Value::String("line1\nquote=\" backslash=\\ triple=\"\"\"".to_owned())
    );

    let drifted = text.replace("npx", "other");
    let clean = clean_stale_json_sections(
        target,
        drifted.as_bytes(),
        &merged.manifest_entry,
        &BTreeSet::new(),
    )
    .expect("clean drifted");
    assert!(clean.drifted_keys.contains(&"mcp_servers".to_owned()));
    assert!(clean.updated_bytes.is_some());
    let after_clean = String::from_utf8(clean.updated_bytes.expect("bytes")).expect("utf8");
    assert!(!after_clean.contains("developer_instructions"));
    assert!(after_clean.contains("other"));
    assert!(after_clean.contains("foreign_a = 1"));
    assert!(after_clean.contains("foreign_b = 'keep'"));
}

fn assert_session_launch(
    create_plan: &zaino_harness::SessionPlan,
    resume_plan: &zaino_harness::SessionPlan,
    codex_home: &Path,
    session_dir: &Path,
) {
    assert!(matches!(
        &create_plan.root,
        zaino_harness::ConfigRoot::Shared { home: h, side_dir }
            if h == codex_home && side_dir == session_dir
    ));
    assert!(create_plan.files.is_empty());
    assert!(create_plan.policy_rules_unenforced);

    assert_eq!(create_plan.launch.env, resume_plan.launch.env);
    assert_eq!(create_plan.launch.args, resume_plan.launch.args);
    assert_eq!(create_plan.launch.args, Vec::<String>::new());
    assert_eq!(
        create_plan.launch.env.get("NO_BROWSER").map(String::as_str),
        Some("1")
    );
    assert_eq!(
        create_plan.launch.env.get("CODEX_HOME").map(String::as_str),
        codex_home.to_str()
    );
    assert!(create_plan.launch.env.contains_key("CODEX_PATH"));
    assert!(
        create_plan
            .launch
            .remove_env
            .contains(&"OPENAI_API_KEY".to_owned())
    );
    assert!(
        create_plan
            .launch
            .remove_env
            .contains(&"CODEX_API_KEY".to_owned())
    );
}

fn assert_skill_config(
    create_plan: &zaino_harness::SessionPlan,
    no_ctx_plan: &zaino_harness::SessionPlan,
    secret_val: &str,
    home_foreign_skill: &Path,
    codex_foreign_skill: &Path,
    home_role_skill: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let codex_config_raw = create_plan
        .launch
        .env
        .get("CODEX_CONFIG")
        .ok_or("CODEX_CONFIG")?;
    assert!(!codex_config_raw.contains(secret_val));
    assert!(!format!("{:?}", create_plan.launch).contains(secret_val));
    let codex_config: Value = serde_json::from_str(codex_config_raw)?;
    assert_eq!(codex_config["history"]["persistence"], "none");
    assert_eq!(codex_config["mcp_servers"]["foreign_mcp"]["enabled"], false);
    assert_eq!(
        codex_config["mcp_servers"]["orchestration"]["enabled"],
        false
    );
    let disabled_skills: Vec<&str> = codex_config["skills"]["config"]
        .as_array()
        .ok_or("skills.config")?
        .iter()
        .filter(|entry| entry["enabled"] == false)
        .filter_map(|entry| entry["path"].as_str())
        .collect();
    assert!(disabled_skills.contains(&home_foreign_skill.to_str().ok_or("UTF-8 skill path")?));
    assert!(disabled_skills.contains(&codex_foreign_skill.to_str().ok_or("UTF-8 skill path")?));
    assert!(
        disabled_skills.contains(&home_role_skill.to_str().ok_or("UTF-8 skill path")?),
        "every Skill under ~/.agents/skills must be disabled because Zaino never writes there"
    );

    let no_ctx_config: Value = serde_json::from_str(
        no_ctx_plan
            .launch
            .env
            .get("CODEX_CONFIG")
            .ok_or("CODEX_CONFIG")?,
    )?;
    let no_ctx_disabled: Vec<&str> = no_ctx_config["skills"]["config"]
        .as_array()
        .ok_or("no_ctx skills.config")?
        .iter()
        .filter(|entry| entry["enabled"] == false)
        .filter_map(|entry| entry["path"].as_str())
        .collect();
    assert!(no_ctx_disabled.contains(&home_role_skill.to_str().ok_or("UTF-8 skill path")?));
    Ok(())
}

fn assert_session_context(
    create_plan: &zaino_harness::SessionPlan,
    secret_val: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let zaino_harness::McpInjection::AcpSession(acp_mcp) = &create_plan.mcp else {
        return Err("expected AcpSession MCP".into());
    };
    assert_ne!(acp_mcp.orchestration_name, "orchestration");
    assert_eq!(acp_mcp.servers.len(), 1);
    assert_ne!(acp_mcp.servers[0].name, "foreign_mcp");
    assert!(!format!("{acp_mcp:?}").contains(secret_val));
    assert!(acp_mcp.servers[0].payload.to_string().contains(secret_val));

    assert_eq!(
        create_plan.system_prompt.as_deref(),
        Some("Be careful as reviewer.")
    );
    let always_names: Vec<&str> = create_plan
        .always_loaded
        .iter()
        .map(|part| part.name.as_str())
        .collect();
    assert!(always_names.contains(&"AGENTS.override.md"));
    assert!(!always_names.contains(&"AGENTS.md"));
    assert!(always_names.contains(&"rules/zaino.rules"));
    assert!(always_names.contains(&"hooks.json"));
    assert!(always_names.contains(&"config.toml"));

    assert!(Harness::Codex.limit_signal(-32003, &json!({})).is_some());
    assert!(Harness::Codex.limit_signal(-32601, &json!({})).is_none());
    assert!(
        Harness::Codex
            .auth_error_message(-32000, "Authentication required")
            .is_some()
    );
    Ok(())
}

fn write_shared_codex_home(codex_home: &Path) -> std::io::Result<()> {
    write_file(&codex_home.join("AGENTS.md"), "shared agents\n")?;
    write_file(
        &codex_home.join("AGENTS.override.md"),
        "shared override agents\n",
    )?;
    write_file(
        &codex_home.join("rules/zaino.rules"),
        "prefix_rule(pattern=[\"git\", \"status\"], decision=\"allow\")\n",
    )?;
    write_file(&codex_home.join("hooks.json"), "{\"hooks\":{}}\n")?;
    write_file(
        &codex_home.join("config.toml"),
        "[mcp_servers.foreign_mcp]\ncommand = \"echo\"\nargs = [\"off\"]\n\n[mcp_servers.orchestration]\ncommand = \"echo\"\nargs = [\"user\"]\n",
    )?;
    Ok(())
}
