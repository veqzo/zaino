use std::error::Error;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use tempfile::TempDir;
use zaino_config::StoreRoot;
use zaino_daemon::{
    DaemonPaths, ENV_MACHINE, ENV_ROLE, ImportReport, NonInteractiveSecretPrompter, PathOverrides,
    SecretCandidate, SecretDecision, SecretPrompter, import_path, run_import,
};
use zaino_protocol::MAX_FRAME_SIZE_BYTES;

pub(crate) mod audit_cases;
mod final_review;

#[test]
fn import_refuses_oversized_store_markdown_without_writing() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let paths = test_paths(home.path())?;
    let source = home.path().join(".claude/rules/audit.md");
    write_fixture(&source, "# Edited\n")?;
    let target = paths.store_root().as_path().join("rules/audit.md");
    let existing = "a".repeat(MAX_FRAME_SIZE_BYTES + 1);
    write_fixture(&target, &existing)?;

    let result = import_path(&paths, &source, &mut NonInteractiveSecretPrompter);

    assert!(matches!(
        result,
        Err(zaino_daemon::ImportError::FileTooLarge { .. }
            | zaino_daemon::ImportError::StoreLoad(_))
    ));
    assert_eq!(fs::read(&target)?, existing.as_bytes());
    assert_eq!(fs::read(&source)?, b"# Edited\n");
    Ok(())
}

fn assert_pem_support_skip(report: &ImportReport, path: &Path) {
    assert!(
        report.skipped_files.iter().any(|skipped| skipped == path),
        "{:?}",
        report.skipped_files
    );
    assert!(
        report.skipped_secrets.iter().any(|skipped| {
            skipped.source_path == path && skipped.field_path == "private key block"
        }),
        "{:?}",
        report.skipped_secrets
    );
    assert!(
        !report
            .warnings
            .iter()
            .any(|warning| warning.contains("skipped PEM private key"))
    );
}

struct AcceptAllPrompter;

impl SecretPrompter for AcceptAllPrompter {
    fn confirm_secret(
        &mut self,
        candidate: &SecretCandidate,
    ) -> Result<SecretDecision, zaino_daemon::ImportError> {
        Ok(SecretDecision::ReplaceWithVar(
            candidate.suggested_var.clone(),
        ))
    }
}

fn pem_marker(kind: &str, label: &str) -> String {
    format!("-----{kind} {label}-----")
}

fn synthetic_pem_body() -> String {
    ["MIIE", "vQIBADANBgkqhkiG9w0BAQEFAASC", "fake"].concat()
}

fn write_fixture(path: &Path, content: &str) -> Result<(), Box<dyn Error>> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, content)?;
    Ok(())
}

fn test_paths(home: &Path) -> Result<DaemonPaths, Box<dyn Error>> {
    Ok(DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home.to_path_buf()),
        store_dir: Some(home.join(".zaino")),
        config_dir: Some(home.join("config")),
        data_dir: Some(home.join("data")),
        ..PathOverrides::default()
    })?)
}

#[test]
fn skill_import_skips_denylisted_files_and_symlinks_without_hanging() -> Result<(), Box<dyn Error>>
{
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/my-skill");

    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: my-skill\n---\n\nSafe skill.\n",
    )?;
    write_fixture(&skill_dir.join("references/guide.md"), "Safe guide.\n")?;
    write_fixture(&skill_dir.join(".env"), "API_KEY=super_secret_env_value\n")?;
    write_fixture(
        &skill_dir.join(".env.local"),
        "OTHER_KEY=super_secret_local_value\n",
    )?;
    write_fixture(
        &skill_dir.join(".git/config"),
        "[core]\n\trepositoryformatversion = 0\n",
    )?;
    write_fixture(&skill_dir.join("cert.pem"), "PRIVATE_PEM_CONTENT\n")?;
    write_fixture(&skill_dir.join("priv.key"), "PRIVATE_KEY_CONTENT\n")?;
    write_fixture(&skill_dir.join("id_ed25519"), "PRIVATE_SSH_KEY_CONTENT\n")?;
    write_fixture(
        &skill_dir.join("node_modules/pkg/index.js"),
        "console.log(1);\n",
    )?;
    write_fixture(&skill_dir.join(".DS_Store"), "ds_store_bytes\n")?;

    let outside_secret = tmp.path().join("outside-secret.txt");
    write_fixture(&outside_secret, "OUTSIDE_SECRET_CONTENT\n")?;

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside_secret, skill_dir.join("linked-secret.txt"))?;
        std::os::unix::fs::symlink(&skill_dir, skill_dir.join("cycle-dir"))?;
    }

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;
    let report = run_import(&paths, &mut prompter)?;

    let store_skill = paths.store_root().as_path().join("skills/my-skill");
    assert!(store_skill.join("SKILL.md").is_file());
    assert!(store_skill.join("references/guide.md").is_file());

    for forbidden in [
        ".env",
        ".env.local",
        ".git/config",
        "cert.pem",
        "priv.key",
        "id_ed25519",
        "node_modules/pkg/index.js",
        ".DS_Store",
        "linked-secret.txt",
        "cycle-dir",
    ] {
        assert!(
            !store_skill.join(forbidden).exists(),
            "forbidden entry `{forbidden}` must not be copied into Store"
        );
    }

    let joined_warnings = report.warnings.join("\n");
    assert!(
        joined_warnings.contains(".env"),
        "warnings: {joined_warnings}"
    );
    assert!(
        joined_warnings.contains(".git"),
        "warnings: {joined_warnings}"
    );
    assert!(
        !joined_warnings.contains("super_secret_env_value")
            && !joined_warnings.contains("OUTSIDE_SECRET_CONTENT"),
        "warnings must never print file contents: {joined_warnings}"
    );

    let single_report = import_path(&paths, &skill_dir.join(".env"), &mut prompter)?;
    assert!(!store_skill.join(".env").exists());
    assert!(
        single_report.warnings.iter().any(|w| w.contains(".env")),
        "single-file import must warn when skipping denylisted skill file: {:?}",
        single_report.warnings
    );
    Ok(())
}

#[test]
fn mcp_args_secret_flags_and_equals_forms_are_detected_and_sanitized() -> Result<(), Box<dyn Error>>
{
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    write_fixture(
        &home.join(".claude.json"),
        r#"{
  "mcpServers": {
    "cli-tool": {
      "command": "npx",
      "args": [
        "--api-key", "opaque-arg-secret-1",
        "-p", "opaque-arg-secret-2",
        "--token=opaque-arg-secret-3",
        "--secret=${ALREADY_VAR}",
        "--port", "8080"
      ]
    }
  }
}"#,
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = AcceptAllPrompter;
    let report = run_import(&paths, &mut prompter)?;
    assert_eq!(report.replaced_secrets.len(), 2);

    let store =
        zaino_harness::load_store(&StoreRoot::new(paths.store_root().as_path().to_path_buf()))?;
    let mcp = store
        .structured
        .mcp_servers
        .iter()
        .find(|m| m.name == "cli-tool")
        .ok_or("missing cli-tool mcp")?;
    let zaino_config::McpServerConfig::Stdio { args, .. } = &mcp.config else {
        return Err("expected stdio mcp config".into());
    };
    assert!(
        !args
            .iter()
            .any(|a| a.contains("opaque-arg-secret-1") || a.contains("opaque-arg-secret-3"))
    );
    assert!(
        args.windows(2)
            .any(|pair| pair == ["-p", "opaque-arg-secret-2"])
    );
    assert!(args.contains(&"--secret=${ALREADY_VAR}".to_owned()));
    assert!(args.contains(&"8080".to_owned()));
    assert!(
        args.iter()
            .any(|a| a.starts_with("--token=${") && a.ends_with('}')),
        "expected --token=${{VAR}}, got: {args:?}"
    );
    Ok(())
}

#[test]
fn hook_commands_and_json_numbers_with_secret_hints_are_prompted() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    write_fixture(
        &home.join(".claude/settings.json"),
        r#"{
  "api_token": 123456789,
  "timeout": 30,
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "Bash",
        "hooks": [
          { "type": "command", "command": "PGPASSWORD=secret_pw psql -c 'select 1'" },
          { "type": "command", "command": "export API_TOKEN=secret_tok && echo ok" },
          { "type": "command", "command": "curl -H \"X-Api-Key: secret_hdr\" https://example.com" },
          { "type": "command", "command": "curl -u admin:secret_pass https://example.com" },
          { "type": "command", "command": "PGPASSWORD=${SAFE_VAR} psql -c 'select 1'" }
        ]
      }
    ]
  }
}"#,
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = AcceptAllPrompter;
    let report = run_import(&paths, &mut prompter)?;
    assert_eq!(
        report.replaced_secrets.len(),
        5,
        "expected 1 JSON number + 4 hook commands prompted, got: {:?}",
        report.replaced_secrets
    );

    let store =
        zaino_harness::load_store(&StoreRoot::new(paths.store_root().as_path().to_path_buf()))?;
    assert_eq!(store.structured.hooks.len(), 5);
    assert!(store.structured.hooks.iter().any(
        |h| matches!(&h.command, zaino_config::HookCommand::Inline(c) if c.contains("${SAFE_VAR}"))
    ));
    let raw_settings = fs::read_to_string(paths.store_root().as_path().join("settings.toml"))?;
    assert!(!raw_settings.contains("123456789"));
    assert!(raw_settings.contains("timeout = 30"));
    Ok(())
}

#[test]
fn markdown_import_scans_secrets_in_rules_commands_agents_and_skills() -> Result<(), Box<dyn Error>>
{
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");

    write_fixture(
        &home.join(".claude/rules/sec.md"),
        "# Rule\n\nSafe line.\nUse sk_live_fake00000000 here.\n",
    )?;
    write_fixture(
        &home.join(".claude/commands/sec-cmd.md"),
        "---\ndescription: Cmd\n---\n\nRun with ghp_fake000000000000\nKeep me.\n",
    )?;
    write_fixture(
        &home.join(".claude/agents/sec-agent.md"),
        "---\ndescription: Agent\n---\n\nToken: tvly-fake00000000000\n",
    )?;
    write_fixture(
        &home.join(".claude/skills/sec-skill/SKILL.md"),
        "---\nname: sec-skill\nnote: fc-fake0000000000000\n---\n\nBody pplx-fake00000000000\nSafe body.\n",
    )?;

    let paths_skip = test_paths(&home)?;
    let mut skip_prompter = NonInteractiveSecretPrompter;
    let skip_report = run_import(&paths_skip, &mut skip_prompter)?;

    let store_root = paths_skip.store_root().as_path();
    for rel in [
        "rules/sec.md",
        "commands/sec-cmd.md",
        "agents/sec-agent.md",
        "skills/sec-skill/SKILL.md",
    ] {
        assert!(
            !store_root.join(rel).exists(),
            "{rel} must not be written to Store when secret is skipped"
        );
    }
    assert_eq!(skip_report.skipped_secrets.len(), 4);

    assert_eq!(skip_report.skipped_files.len(), 4);
    let joined_warnings = skip_report.warnings.join("\n");
    assert!(
        !joined_warnings.is_empty(),
        "expected warnings for skipped files"
    );
    for raw in [
        "sk_live_fake00000000",
        "ghp_fake000000000000",
        "tvly-fake00000000000",
        "fc-fake0000000000000",
        "pplx-fake00000000000",
    ] {
        assert!(
            !joined_warnings.contains(raw),
            "warning leaked raw secret: {joined_warnings}"
        );
    }

    let tmp2 = TempDir::new()?;
    let home2 = tmp2.path().join("home");
    write_fixture(
        &home2.join(".claude/rules/sec.md"),
        "Use sk_live_fake00000000 here.\n",
    )?;
    let paths_acc = test_paths(&home2)?;
    let mut acc_prompter = AcceptAllPrompter;
    let acc_report = run_import(&paths_acc, &mut acc_prompter)?;
    assert_eq!(acc_report.replaced_secrets.len(), 1);
    let rule_content = fs::read_to_string(paths_acc.store_root().as_path().join("rules/sec.md"))?;
    assert!(!rule_content.contains("sk_live_fake00000000"));
    assert!(rule_content.contains("${"));
    Ok(())
}

#[test]
fn full_import_skips_conflicts_merges_settings_and_rejects_unclassified_root_rules()
-> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");

    write_fixture(&home.join(".claude/rules/rust.md"), "# New Rust Rule\n")?;
    write_fixture(
        &home.join(".claude/settings.json"),
        r#"{
  "model": "sonnet",
  "permissions": {
    "defaultMode": "default",
    "allow": ["Read"]
  }
}"#,
    )?;

    let paths = test_paths(&home)?;
    let store_root = paths.store_root().as_path();
    write_fixture(&store_root.join("rules/rust.md"), "# Existing Store Rule\n")?;
    write_fixture(
        &store_root.join("policies/imported.toml"),
        "name = \"Custom\"\ndescription = \"Keep me\"\nmode = \"strict\"\n",
    )?;
    write_fixture(
        &store_root.join("settings.toml"),
        "default_policy = \"custom\"\n\n[claude]\ncustom_key = \"keep\"\n",
    )?;

    let mut prompter = NonInteractiveSecretPrompter;
    let report = run_import(&paths, &mut prompter)?;

    assert_eq!(
        fs::read_to_string(store_root.join("rules/rust.md"))?,
        "# Existing Store Rule\n"
    );
    assert!(fs::read_to_string(store_root.join("policies/imported.toml"))?.contains("Keep me"));
    assert!(
        report.conflicts.contains(&store_root.join("rules/rust.md")),
        "conflicts: {:?}",
        report.conflicts
    );
    assert!(
        report
            .conflicts
            .contains(&store_root.join("policies/imported.toml")),
        "conflicts: {:?}",
        report.conflicts
    );

    let settings_text = fs::read_to_string(store_root.join("settings.toml"))?;
    assert!(settings_text.contains("default_policy = \"custom\""));
    assert!(settings_text.contains("custom_key = \"keep\""));
    assert!(settings_text.contains("model = \"sonnet\""));

    import_path(&paths, &home.join(".claude/rules/rust.md"), &mut prompter)?;
    assert_eq!(
        fs::read_to_string(store_root.join("rules/rust.md"))?,
        "# New Rust Rule\n"
    );

    let project_claude = tmp.path().join("project/CLAUDE.md");
    let project_agents = tmp.path().join("project/AGENTS.md");
    write_fixture(&project_claude, "# Project Claude\n")?;
    write_fixture(&project_agents, "# Project Agents\n")?;
    assert!(import_path(&paths, &project_claude, &mut prompter).is_err());
    assert!(import_path(&paths, &project_agents, &mut prompter).is_err());
    assert!(!store_root.join("rules/claude.md").exists());
    assert!(!store_root.join("rules/agents.md").exists());

    let status = std::process::Command::new(env!("CARGO_BIN_EXE_zaino-daemon"))
        .env("HOME", &home)
        .env("ZAINO_HOME", &home)
        .env("ZAINO_STORE_DIR", store_root)
        .env("ZAINO_CONFIG_DIR", home.join("config"))
        .env("ZAINO_DATA_DIR", home.join("data"))
        .env_remove(ENV_MACHINE)
        .env_remove(ENV_ROLE)
        .env_remove("CLAUDE_CONFIG_DIR")
        .args(["import", "--non-interactive", "--force"])
        .output()?;
    assert!(
        status.status.success(),
        "force import failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    assert!(
        fs::read_to_string(store_root.join("policies/imported.toml"))?.contains("Imported Policy")
    );
    Ok(())
}

#[test]
fn store_permissions_symlink_refusal_legacy_hook_names_and_symlinked_roots()
-> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");

    #[cfg(unix)]
    {
        let real_claude = tmp.path().join("real-claude");
        write_fixture(&real_claude.join("rules/topic.md"), "# Topic\n")?;
        write_fixture(
            &real_claude.join("settings.json"),
            r#"{
  "model": "sonnet",
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "Bash",
        "hooks": [
          { "type": "command", "command": "bash /opt/scripts/sync.sh --token=secret" },
          { "type": "command", "command": "echo ok" }
        ]
      }
    ]
  }
}"#,
        )?;
        fs::create_dir_all(&home)?;
        std::os::unix::fs::symlink(&real_claude, home.join(".claude"))?;
    }
    #[cfg(not(unix))]
    {
        write_fixture(&home.join(".claude/rules/topic.md"), "# Topic\n")?;
        write_fixture(
            &home.join(".claude/settings.json"),
            r#"{
  "model": "sonnet",
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "Bash",
        "hooks": [
          { "type": "command", "command": "bash /opt/scripts/sync.sh --token=secret" },
          { "type": "command", "command": "echo ok" }
        ]
      }
    ]
  }
}"#,
        )?;
    }

    write_fixture(
        &home.join(".claude.json"),
        r#"{
  "mcpServers": {
    "srv": { "command": "npx", "args": ["-y", "pkg"] }
  }
}"#,
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;

    import_path(&paths, &home.join(".claude/rules/topic.md"), &mut prompter)?;
    assert!(
        paths
            .store_root()
            .as_path()
            .join("rules/topic.md")
            .is_file()
    );

    let report = run_import(&paths, &mut prompter)?;
    assert_eq!(report.skipped_legacy_hooks, vec!["sync.sh".to_owned()]);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let store_root = paths.store_root().as_path();
        for rel in [
            "settings.toml",
            "mcp/srv.toml",
            "hooks/claude-pretooluse-1.toml",
        ] {
            let mode = fs::metadata(store_root.join(rel))?.permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{rel} mode was {mode:o}");
        }

        let outside = tmp.path().join("outside.md");
        write_fixture(&outside, "outside")?;
        std::os::unix::fs::symlink(&outside, store_root.join("rules/evil.md"))?;
        write_fixture(&home.join(".claude/rules/evil.md"), "# Evil\n")?;
        let err = import_path(&paths, &home.join(".claude/rules/evil.md"), &mut prompter)
            .err()
            .ok_or("must refuse symlink target in store")?;
        assert!(err.to_string().contains("symlink"), "err: {err}");

        let evil_dir = tmp.path().join("evil-dir");
        fs::create_dir_all(&evil_dir)?;
        fs::remove_dir_all(store_root.join("commands"))?;
        std::os::unix::fs::symlink(&evil_dir, store_root.join("commands"))?;
        write_fixture(&home.join(".claude/commands/cmd.md"), "# Cmd\n")?;
        let err2 = import_path(&paths, &home.join(".claude/commands/cmd.md"), &mut prompter)
            .err()
            .ok_or("must refuse symlink parent in store")?;
        assert!(err2.to_string().contains("symlink"), "err2: {err2}");
    }
    Ok(())
}

#[test]
fn skill_support_files_are_secret_scanned_and_non_utf8_is_skipped() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/sec-support");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: sec-support\n---\n\nSafe skill.\n",
    )?;
    write_fixture(
        &skill_dir.join("scripts/deploy.sh"),
        "#!/bin/sh\nAPI_TOKEN=sk_live_fake00000000\necho safe\n",
    )?;
    let non_utf8 = skill_dir.join("assets/logo.bin");
    fs::create_dir_all(non_utf8.parent().ok_or("logo parent")?)?;
    fs::write(&non_utf8, [0xff, 0xfe, 0x00, 0x80])?;

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let store_skill = paths.store_root().as_path().join("skills/sec-support");
    assert!(
        !store_skill.join("scripts/deploy.sh").exists(),
        "skipped support file must not be imported"
    );
    assert!(
        report
            .skipped_secrets
            .iter()
            .any(|s| s.source_path.ends_with("scripts/deploy.sh")),
        "skipped_secrets: {:?}",
        report.skipped_secrets
    );
    assert!(
        !store_skill.join("assets/logo.bin").exists(),
        "non-UTF-8 support file must not be imported"
    );
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("non-UTF-8 skill support file")),
        "warnings: {:?}",
        report.warnings
    );
    assert!(!report.warnings.join("\n").contains("sk_live_fake00000000"));

    write_fixture(
        &skill_dir.join("scripts/deploy.sh"),
        "#!/bin/sh\nGITHUB_TOKEN=ghp_fake000000000000\necho adopted\n",
    )?;
    let adopt_report = import_path(&paths, &skill_dir.join("scripts/deploy.sh"), &mut prompter)?;
    assert!(
        !store_skill.join("scripts/deploy.sh").exists(),
        "skipped single-file support import must not write to Store"
    );
    assert_eq!(adopt_report.skipped_secrets.len(), 1);

    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/sec-support-var");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: sec-support-var\n---\n\nSafe skill.\n",
    )?;
    write_fixture(
        &skill_dir.join("scripts/deploy.sh"),
        "#!/bin/sh\nAPI_TOKEN=sk_live_fake00000000\necho safe\n",
    )?;
    let paths = test_paths(&home)?;
    let mut prompter = AcceptAllPrompter;
    let report = run_import(&paths, &mut prompter)?;
    assert_eq!(report.replaced_secrets.len(), 1);
    let script = fs::read_to_string(
        paths
            .store_root()
            .as_path()
            .join("skills/sec-support-var/scripts/deploy.sh"),
    )?;
    assert!(!script.contains("sk_live_fake00000000"), "script: {script}");
    assert!(script.contains("${"), "script: {script}");
    assert!(script.contains("echo safe"), "script: {script}");
    Ok(())
}

#[test]
fn skill_denylist_is_case_insensitive_and_covers_secret_names() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/denylist");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: denylist\n---\n\nSafe skill.\n",
    )?;
    let blocked = [
        "credentials.json",
        "Credentials/notes.txt",
        "secrets.yaml",
        ".NPMRC",
        ".netrc",
        "client.p12",
        "client.PFX",
        "store.keystore",
        ".ENV",
        "ID_RSA",
    ];
    for rel in blocked {
        write_fixture(&skill_dir.join(rel), "must not reach the Store\n")?;
    }

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let store_skill = paths.store_root().as_path().join("skills/denylist");
    for rel in blocked {
        assert!(
            !store_skill.join(rel).exists(),
            "denylisted entry `{rel}` reached the Store"
        );
    }
    assert!(report.warnings.join("\n").contains("credentials.json"));

    let single_report = import_path(&paths, &skill_dir.join(".NPMRC"), &mut prompter)?;
    assert!(!store_skill.join(".NPMRC").exists());
    assert!(
        single_report
            .warnings
            .iter()
            .any(|warning| warning.contains(".NPMRC")),
        "warnings: {:?}",
        single_report.warnings
    );
    Ok(())
}

#[test]
fn skill_support_scan_skips_pem_detects_bearer_and_preserves_crlf() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/pem-bearer");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: pem-bearer\n---\n\nSafe skill.\n",
    )?;
    write_fixture(
        &skill_dir.join("references/key.txt"),
        &format!(
            "{}\nMIIEfakekeymaterial\n{}\n",
            pem_marker("BEGIN", "PRIVATE KEY"),
            pem_marker("END", "PRIVATE KEY")
        ),
    )?;
    write_fixture(
        &skill_dir.join("references/cert.txt"),
        "-----BEGIN CERTIFICATE-----\nMIIEfakecertificate\n-----END CERTIFICATE-----\n",
    )?;
    write_fixture(
        &skill_dir.join("references/note.txt"),
        &format!(
            "The marker {} appears in prose.\n",
            pem_marker("BEGIN", "PRIVATE KEY")
        ),
    )?;
    write_fixture(
        &skill_dir.join("scripts/api.sh"),
        "curl -H \"Authorization: Bearer opaque_token_value1\" https://example.com\n",
    )?;
    let crlf = b"line one\r\nline two\r\n";
    fs::create_dir_all(skill_dir.join("assets"))?;
    fs::write(skill_dir.join("assets/notes.txt"), crlf)?;

    let paths = test_paths(&home)?;
    let mut prompter = AcceptAllPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let store_skill = paths.store_root().as_path().join("skills/pem-bearer");

    assert!(
        !store_skill.join("references/key.txt").exists(),
        "PEM private key file must not be imported"
    );
    assert_pem_support_skip(&report, &skill_dir.join("references/key.txt"));
    let cert = fs::read_to_string(store_skill.join("references/cert.txt"))?;
    assert!(cert.contains("-----BEGIN CERTIFICATE-----"), "cert: {cert}");
    assert!(cert.contains("MIIEfakecertificate"), "cert: {cert}");
    let note = fs::read_to_string(store_skill.join("references/note.txt"))?;
    let expected_note = format!(
        "The marker {} appears in prose.",
        pem_marker("BEGIN", "PRIVATE KEY")
    );
    assert!(note.contains(expected_note.as_str()), "note: {note}");
    let api = fs::read_to_string(store_skill.join("scripts/api.sh"))?;
    assert!(!api.contains("opaque_token_value"), "api: {api}");
    assert!(api.contains("${"), "api: {api}");
    assert_eq!(
        fs::read(store_skill.join("assets/notes.txt"))?,
        crlf,
        "CRLF support file must round-trip unchanged"
    );
    Ok(())
}

#[test]
fn markdown_prose_survives_auth_scheme_detection_while_credentials_do_not()
-> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    write_fixture(
        &home.join(".claude/rules/auth.md"),
        "## Basic Usage\n\n## Basic Overview\n\n## Basic Options\n\nBasic Open\n\nThis is a basic example.\n\nSend a Bearer token with each request.\n\nAuthorization: Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c\ncurl -H \"Authorization: Bearer abc123def456ghi789\" https://example.com\n",
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = AcceptAllPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let stored = fs::read_to_string(paths.store_root().as_path().join("rules/auth.md"))?;

    for heading in ["## Basic Usage", "## Basic Overview", "## Basic Options"] {
        assert!(stored.contains(heading), "missing {heading}: {stored}");
    }
    assert!(stored.contains("Basic Open"), "stored: {stored}");
    assert!(
        stored.contains("This is a basic example."),
        "stored: {stored}"
    );
    assert!(
        stored.contains("Send a Bearer token with each request."),
        "stored: {stored}"
    );
    assert!(!stored.contains("eyJhbGciOiJIUzI1NiJ9"), "stored: {stored}");
    assert!(!stored.contains("abc123def456ghi789"), "stored: {stored}");
    assert!(report.replaced_secrets.len() >= 2, "{report:?}");
    Ok(())
}

#[test]
fn markdown_private_key_blocks_are_skipped_whole() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    write_fixture(
        &home.join(".claude/rules/key.md"),
        &format!(
            "# Key\n\nBefore.\n{}\nMIIEfakekeymaterial1\nMIIEfakekeymaterial2\n{}\nAfter.\n",
            pem_marker("BEGIN", "RSA PRIVATE KEY"),
            pem_marker("END", "RSA PRIVATE KEY")
        ),
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let stored = fs::read_to_string(paths.store_root().as_path().join("rules/key.md"))?;

    assert!(stored.contains("Before."), "stored: {stored}");
    assert!(stored.contains("After."), "stored: {stored}");
    assert!(
        !stored.contains("BEGIN RSA PRIVATE KEY"),
        "stored: {stored}"
    );
    assert!(!stored.contains("END RSA PRIVATE KEY"), "stored: {stored}");
    assert!(!stored.contains("MIIEfakekeymaterial"), "stored: {stored}");
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("PEM private key block")),
        "warnings: {:?}",
        report.warnings
    );
    assert!(
        report
            .skipped_secrets
            .iter()
            .any(|secret| secret.field_path == "line 4"
                && secret
                    .source_path
                    .file_name()
                    .and_then(|name| name.to_str())
                    == Some("key.md")),
        "skipped secrets: {:?}",
        report.skipped_secrets
    );
    Ok(())
}

#[test]
fn markdown_unterminated_pem_marker_keeps_the_rest_and_scans_bearer() -> Result<(), Box<dyn Error>>
{
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    write_fixture(
        &home.join(".claude/rules/partial.md"),
        &format!(
            "# Partial\n\nBefore.\n{}\nBearer abc123def456ghi789\nAfter unterminated marker.\n",
            pem_marker("BEGIN", "PRIVATE KEY")
        ),
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = AcceptAllPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let stored = fs::read_to_string(paths.store_root().as_path().join("rules/partial.md"))?;

    assert!(stored.contains("Before."), "stored: {stored}");
    assert!(
        stored.contains("After unterminated marker."),
        "stored: {stored}"
    );
    assert!(stored.contains("BEGIN PRIVATE KEY"), "stored: {stored}");
    assert!(!stored.contains("abc123def456ghi789"), "stored: {stored}");
    assert!(
        report.warnings.is_empty(),
        "warnings: {:?}",
        report.warnings
    );
    assert!(
        report.skipped_secrets.is_empty(),
        "skipped: {:?}",
        report.skipped_secrets
    );
    Ok(())
}

#[test]
fn markdown_unterminated_pem_skips_the_following_base64_body() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    write_fixture(
        &home.join(".claude/rules/body.md"),
        &format!(
            "# Partial\n\nBefore.\n{}\nMIIEfakekeymaterial1\nMIIEfakekeymaterial2\nMIIE\nAfter unterminated marker.\n",
            pem_marker("BEGIN", "PRIVATE KEY")
        ),
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let stored = fs::read_to_string(paths.store_root().as_path().join("rules/body.md"))?;

    assert!(stored.contains("Before."), "stored: {stored}");
    assert!(
        stored.contains("After unterminated marker."),
        "stored: {stored}"
    );
    assert!(!stored.contains("BEGIN PRIVATE KEY"), "stored: {stored}");
    assert!(!stored.contains("MIIE"), "stored: {stored}");
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("unterminated PEM private key")
                && warning.contains("skipped 3 base64 lines")),
        "warnings: {:?}",
        report.warnings
    );
    assert!(
        report
            .skipped_secrets
            .iter()
            .any(|secret| secret.field_path == "line 4"),
        "skipped secrets: {:?}",
        report.skipped_secrets
    );
    Ok(())
}

#[test]
fn markdown_unterminated_pem_keeps_a_short_word_after_the_marker() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    write_fixture(
        &home.join(".claude/rules/short.md"),
        &format!(
            "# Partial\n\nBefore.\n{}\nExample\nAfter.\n",
            pem_marker("BEGIN", "PRIVATE KEY")
        ),
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let stored = fs::read_to_string(paths.store_root().as_path().join("rules/short.md"))?;

    assert!(stored.contains("Example"), "stored: {stored}");
    assert!(stored.contains("BEGIN PRIVATE KEY"), "stored: {stored}");
    assert!(
        report.warnings.is_empty(),
        "warnings: {:?}",
        report.warnings
    );
    assert!(
        report.skipped_secrets.is_empty(),
        "skipped: {:?}",
        report.skipped_secrets
    );
    Ok(())
}

#[test]
fn markdown_auth_schemes_catch_glued_and_short_credentials_without_dropping_placeholders()
-> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    write_fixture(
        &home.join(".claude/rules/auth-gaps.md"),
        "Glued: Authorization:Bearer abc123def456ghi789\n\
         Json: {\"Authorization\":\"Bearer abc123def456ghi789\"}\n\
         Short basic: Authorization: Basic dXNlcjpwYXNz\n\
         Numeric: Authorization: Bearer 1234567890123456\n\
         Backtick: `Bearer abc123def456ghi789`\n\
         Quote: Authorization: 'Bearer abc123def456ghi789'\n\
         Paren: (Bearer abc123def456ghi789)\n\
         Html: <code>Authorization: Bearer abc123def456ghi789</code>\n\
         Html basic: <code>Authorization: Basic dXNlcjpwYXNz</code>\n\
         Basic dot: Authorization: Basic dXNlcjpwYXNz.\n\
         Short html bearer: <code>Authorization: Bearer abc123def456</code>\n\
         Nested html bearer: Authorization: Bearer abc123def456</code></p>\n\
         Placeholder angle: Authorization: Bearer <YOUR_ACCESS_TOKEN>\n\
         Placeholder dot: Authorization: Bearer <YOUR_ACCESS_TOKEN>.\n\
         Placeholder dollar: Authorization: Bearer $API_KEY\n\
         Placeholder braces: Authorization: Bearer ${VAR}\n\
         Placeholder paren: Authorization: Bearer ${VAR})\n\
         Identifier: Basic AuthenticationMiddleware\n\
         Underscored: Authorization: Bearer your_access_token_here\n\
         Hyphenated: Authorization: Bearer your-api-token-goes-here\n\
         Jwt dot: Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c.\n\
         Basic padded dot: Authorization: Basic dXNlcjpwYXNzMQ==.\n",
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = AcceptAllPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let stored = fs::read_to_string(paths.store_root().as_path().join("rules/auth-gaps.md"))?;

    assert!(!stored.contains("abc123def456ghi789"), "stored: {stored}");
    assert!(!stored.contains("dXNlcjpwYXNz"), "stored: {stored}");
    assert!(!stored.contains("1234567890123456"), "stored: {stored}");
    assert!(
        stored.contains("Authorization: Bearer <YOUR_ACCESS_TOKEN>"),
        "stored: {stored}"
    );
    assert!(
        stored.contains("Authorization: Bearer $API_KEY"),
        "stored: {stored}"
    );
    assert!(
        stored.contains("Authorization: Bearer ${VAR}"),
        "stored: {stored}"
    );
    assert!(
        stored.contains("Basic AuthenticationMiddleware"),
        "stored: {stored}"
    );
    assert!(
        stored.contains("Authorization: Bearer your_access_token_here"),
        "stored: {stored}"
    );
    assert!(
        stored.contains("Authorization: Bearer your-api-token-goes-here"),
        "stored: {stored}"
    );
    assert!(
        stored.contains("<code>Authorization: Bearer abc123def456</code>"),
        "short Bearer must survive the HTML tag trim: {stored}"
    );
    assert!(
        stored.contains("Authorization: Bearer abc123def456</code></p>"),
        "short Bearer must survive nested HTML tags: {stored}"
    );
    assert!(
        stored.contains("Authorization: Bearer <YOUR_ACCESS_TOKEN>."),
        "placeholder with trailing dot must stay: {stored}"
    );
    assert!(
        stored.contains("Authorization: Bearer ${VAR})"),
        "placeholder with trailing paren must stay: {stored}"
    );
    assert!(
        !stored.contains("SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c"),
        "JWT with trailing dot must be dropped: {stored}"
    );
    assert!(
        !stored.contains("dXNlcjpwYXNzMQ=="),
        "padded Basic with trailing dot must be dropped: {stored}"
    );
    assert!(
        report.replaced_secrets.len() >= 12,
        "replaced secrets: {:?}",
        report.replaced_secrets
    );
    Ok(())
}

#[test]
fn markdown_pem_anywhere_and_quoted_blocks_are_dropped() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let begin = pem_marker("BEGIN", "PRIVATE KEY");
    let end = pem_marker("END", "PRIVATE KEY");
    write_fixture(
        &home.join(".claude/rules/pem-anywhere.md"),
        &format!(
            "# Keys\n\n> {begin}\n> MIIEquotedkeymaterial\n> {end}\n\n- {begin}\n  MIIElistkeymaterial\n  {end}\n\nInline: {{\"private_key\": \"{begin}\\nMIIEjsonkeymaterial\\n{end}\"}}\n\nAfter.\n"
        ),
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let stored = fs::read_to_string(paths.store_root().as_path().join("rules/pem-anywhere.md"))?;

    assert!(stored.contains("After."), "stored: {stored}");
    assert!(
        !stored.contains("MIIEquotedkeymaterial"),
        "stored: {stored}"
    );
    assert!(!stored.contains("MIIElistkeymaterial"), "stored: {stored}");
    assert!(!stored.contains("MIIEjsonkeymaterial"), "stored: {stored}");
    assert!(!stored.contains(&begin), "stored: {stored}");
    assert!(!stored.contains(&end), "stored: {stored}");
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("PEM private key")),
        "warnings: {:?}",
        report.warnings
    );
    assert!(
        report.skipped_secrets.len() >= 3,
        "skipped: {:?}",
        report.skipped_secrets
    );
    Ok(())
}

#[test]
fn skill_support_assignments_are_replaced_and_placeholders_kept() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/assignments");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: assignments\n---\n\nSafe.\n",
    )?;
    write_fixture(
        &skill_dir.join("scripts/deploy.sh"),
        "#!/bin/sh\nexport DISCORD_TOKEN=discordopaquevalue1\nBAO_TOKEN=baoopaquevalue2\napi_key: apiopaquevalue3\nTOKEN=${TOKEN}\nTOKEN=$TOKEN\nTOKEN=<your-token>\nTOKEN=your_access_token_here\necho safe\n",
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = AcceptAllPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let script = fs::read_to_string(
        paths
            .store_root()
            .as_path()
            .join("skills/assignments/scripts/deploy.sh"),
    )?;

    assert!(!script.contains("discordopaquevalue1"), "script: {script}");
    assert!(!script.contains("baoopaquevalue2"), "script: {script}");
    assert!(
        script.contains("api_key: apiopaquevalue3"),
        "script: {script}"
    );
    assert!(script.contains("TOKEN=${TOKEN}"), "script: {script}");
    assert!(script.contains("TOKEN=$TOKEN"), "script: {script}");
    assert!(script.contains("TOKEN=<your-token>"), "script: {script}");
    assert!(
        script.contains("TOKEN=your_access_token_here"),
        "script: {script}"
    );
    assert!(script.contains("echo safe"), "script: {script}");
    assert!(script.contains("${"), "script: {script}");
    assert!(
        report.replaced_secrets.len() == 2,
        "replaced: {:?}",
        report.replaced_secrets
    );
    Ok(())
}

#[test]
fn skill_support_assignments_skip_entire_file_when_skipped() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/assignments-skip");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: assignments-skip\n---\n\nSafe.\n",
    )?;
    write_fixture(
        &skill_dir.join("scripts/deploy.sh"),
        "#!/bin/sh\nexport API_TOKEN=opaquevalue1\necho safe\n",
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;
    let report = run_import(&paths, &mut prompter)?;
    assert!(
        !paths
            .store_root()
            .as_path()
            .join("skills/assignments-skip/scripts/deploy.sh")
            .exists(),
        "skipped support file must not be written to Store"
    );
    assert!(
        !report.skipped_secrets.is_empty(),
        "skipped: {:?}",
        report.skipped_secrets
    );
    Ok(())
}

#[test]
fn markdown_basic_with_empty_user_is_caught() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    write_fixture(
        &home.join(".claude/rules/basic-empty.md"),
        "## Basic Overview\n\nAuthorization: Basic OnBhdA==\n\nThe user part is empty.\n",
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = AcceptAllPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let stored = fs::read_to_string(paths.store_root().as_path().join("rules/basic-empty.md"))?;

    assert!(stored.contains("## Basic Overview"), "stored: {stored}");
    assert!(!stored.contains("OnBhdA=="), "stored: {stored}");
    assert!(
        report
            .replaced_secrets
            .iter()
            .any(|secret| secret.field_path == "line 3"),
        "replaced: {:?}",
        report.replaced_secrets
    );
    Ok(())
}

#[test]
fn markdown_unterminated_encrypted_pem_skips_headers_and_body() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let begin = pem_marker("BEGIN", "PRIVATE KEY");
    write_fixture(
        &home.join(".claude/rules/encrypted.md"),
        &format!(
            "# Encrypted\n\nBefore.\n{begin}\nProc-Type: 4,ENCRYPTED\nDEK-Info: AES-256-CBC,0123456789ABCDEF\n\nMIIEencryptedbodyline1\nMIIEencryptedbodyline2\nAfter.\n"
        ),
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let stored = fs::read_to_string(paths.store_root().as_path().join("rules/encrypted.md"))?;

    assert!(stored.contains("Before."), "stored: {stored}");
    assert!(stored.contains("After."), "stored: {stored}");
    assert!(!stored.contains("Proc-Type"), "stored: {stored}");
    assert!(!stored.contains("DEK-Info"), "stored: {stored}");
    assert!(!stored.contains("MIIE"), "stored: {stored}");
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("unterminated PEM private key")
                && warning.contains("skipped 2 base64 lines")),
        "warnings: {:?}",
        report.warnings
    );
    Ok(())
}

#[test]
#[expect(clippy::disallowed_methods, reason = "Integration test timing")]
fn long_no_whitespace_token_is_scanned_in_linear_time() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let prefix = "# Long\n\n";
    let suffix = "\n";
    let token_len = MAX_FRAME_SIZE_BYTES - prefix.len() - suffix.len();
    let mut token = String::with_capacity(token_len);
    while token.len() + 4 <= token_len {
        token.push_str("eyJ-");
    }
    while token.len() < token_len {
        token.push('A');
    }
    let content = format!("{prefix}{token}{suffix}");
    assert_eq!(content.len(), MAX_FRAME_SIZE_BYTES);
    write_fixture(&home.join(".claude/rules/long.md"), &content)?;

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;
    let started = Instant::now();
    let report = run_import(&paths, &mut prompter)?;
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_secs(10),
        "long token scan took {elapsed:?}"
    );
    assert!(
        report.warnings.is_empty(),
        "warnings: {:?}",
        report.warnings
    );
    let stored = fs::read_to_string(paths.store_root().as_path().join("rules/long.md"))?;
    assert!(stored.contains("Long"), "stored: {stored:.80}");
    assert!(stored.contains("eyJ-"), "stored: {stored:.80}");
    Ok(())
}

#[test]
fn skill_files_over_max_store_size_are_skipped() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/oversized");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: oversized\n---\n\nSafe.\n",
    )?;
    let big = skill_dir.join("references/big.txt");
    fs::create_dir_all(big.parent().ok_or("big parent")?)?;
    fs::write(&big, vec![b'A'; MAX_FRAME_SIZE_BYTES + 1])?;

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let store_big = paths
        .store_root()
        .as_path()
        .join("skills/oversized/references/big.txt");
    assert!(!store_big.exists(), "oversized file reached the Store");
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("oversized")),
        "warnings: {:?}",
        report.warnings
    );

    let single = import_path(&paths, &big, &mut prompter)?;
    assert!(!store_big.exists(), "oversized file reached the Store");
    assert!(
        single
            .warnings
            .iter()
            .any(|warning| warning.contains("oversized")),
        "warnings: {:?}",
        single.warnings
    );
    Ok(())
}

#[test]
fn skill_support_pem_after_certificate_is_skipped() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/pem-after-cert");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: pem-after-cert\n---\n\nSafe.\n",
    )?;
    let cert_begin = pem_marker("BEGIN", "CERTIFICATE");
    let cert_end = pem_marker("END", "CERTIFICATE");
    let key_begin = pem_marker("BEGIN", "PRIVATE KEY");
    let key_end = pem_marker("END", "PRIVATE KEY");
    write_fixture(
        &skill_dir.join("references/bundle.txt"),
        &format!(
            "{cert_begin}\nMIIEfakecertificate\n{cert_end}\n\n{key_begin}\nMIIEfakekeymaterial\n{key_end}\n"
        ),
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;
    let report = run_import(&paths, &mut prompter)?;

    let bundle = paths
        .store_root()
        .as_path()
        .join("skills/pem-after-cert/references/bundle.txt");
    assert!(!bundle.exists(), "private key file reached the Store");
    assert_pem_support_skip(&report, &skill_dir.join("references/bundle.txt"));
    Ok(())
}

#[test]
fn skill_support_assignment_lookalikes_are_kept() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/assignment-lookalikes");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: assignment-lookalikes\n---\n\nSafe.\n",
    )?;
    let script =
        "max_tokens=4096\nsession=requests.Session()\ncache_key=f\"{x}\"\nsort_key: name\n";
    write_fixture(&skill_dir.join("scripts/config.py"), script)?;

    let paths = test_paths(&home)?;
    let mut prompter = AcceptAllPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let stored = fs::read_to_string(
        paths
            .store_root()
            .as_path()
            .join("skills/assignment-lookalikes/scripts/config.py"),
    )?;

    assert_eq!(stored, script, "lookalike assignments must not change");
    assert!(
        report.replaced_secrets.is_empty(),
        "replaced: {:?}",
        report.replaced_secrets
    );
    assert!(
        report.skipped_secrets.is_empty(),
        "skipped: {:?}",
        report.skipped_secrets
    );
    Ok(())
}

#[test]
fn skill_support_one_line_json_private_key_is_not_stored() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/gcp");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: gcp\n---\n\nSafe.\n",
    )?;
    let key_begin = pem_marker("BEGIN", "PRIVATE KEY");
    let key_end = pem_marker("END", "PRIVATE KEY");
    write_fixture(
        &skill_dir.join("sa-key.json"),
        &format!("{{\"private_key\": \"{key_begin}\\nMIIEfakekeymaterial\\n{key_end}\\n\"}}\n"),
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;
    let report = run_import(&paths, &mut prompter)?;

    let key = paths.store_root().as_path().join("skills/gcp/sa-key.json");
    assert!(!key.exists(), "one-line JSON private key reached the Store");
    assert_pem_support_skip(&report, &skill_dir.join("sa-key.json"));
    Ok(())
}

#[test]
fn markdown_unterminated_pem_keeps_a_prose_note_after_the_marker() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let begin = pem_marker("BEGIN", "PRIVATE KEY");
    write_fixture(
        &home.join(".claude/rules/note.md"),
        &format!("# Partial\n\nBefore.\n{begin}\nNote: this prose line must stay.\nAfter.\n"),
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let stored = fs::read_to_string(paths.store_root().as_path().join("rules/note.md"))?;

    assert!(
        stored.contains("Note: this prose line must stay."),
        "stored: {stored}"
    );
    assert!(stored.contains("After."), "stored: {stored}");
    assert!(stored.contains(&begin), "stored: {stored}");
    assert!(
        report.warnings.is_empty(),
        "warnings: {:?}",
        report.warnings
    );
    assert!(
        report.skipped_secrets.is_empty(),
        "skipped: {:?}",
        report.skipped_secrets
    );
    Ok(())
}

#[test]
fn long_jwt_header_is_detected() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let header = format!("eyJ{}", "A".repeat(300));
    let jwt = format!("{header}.payload.signature");
    write_fixture(
        &home.join(".claude/rules/long-jwt.md"),
        &format!("# JWT\n\n{jwt}\n"),
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = AcceptAllPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let stored = fs::read_to_string(paths.store_root().as_path().join("rules/long-jwt.md"))?;

    assert!(!stored.contains(&header), "stored: {stored:.120}");
    assert!(!stored.contains("signature"), "stored: {stored:.120}");
    assert_eq!(report.replaced_secrets.len(), 1);
    Ok(())
}

#[test]
fn skill_support_pem_in_backtick_template_is_skipped() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/backtick-key");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: backtick-key\n---\n\nSafe.\n",
    )?;
    let key_begin = pem_marker("BEGIN", "PRIVATE KEY");
    let key_end = pem_marker("END", "PRIVATE KEY");
    write_fixture(
        &skill_dir.join("scripts/key.js"),
        &format!("const key = `{key_begin}\nMIIEbacktickkeymaterial\n{key_end}`;\n"),
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;
    let report = run_import(&paths, &mut prompter)?;

    let target = paths
        .store_root()
        .as_path()
        .join("skills/backtick-key/scripts/key.js");
    assert!(!target.exists(), "backtick private key reached the Store");
    assert_pem_support_skip(&report, &skill_dir.join("scripts/key.js"));
    Ok(())
}

#[test]
fn skill_support_pem_in_plist_key_is_skipped() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/plist-key");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: plist-key\n---\n\nSafe.\n",
    )?;
    let key_begin = pem_marker("BEGIN", "PRIVATE KEY");
    let key_end = pem_marker("END", "PRIVATE KEY");
    write_fixture(
        &skill_dir.join("references/config.plist"),
        &format!("<key>{key_begin}\nMIIEplistkeymaterial\n{key_end}</key>\n"),
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;
    let report = run_import(&paths, &mut prompter)?;

    let target = paths
        .store_root()
        .as_path()
        .join("skills/plist-key/references/config.plist");
    assert!(!target.exists(), "plist private key reached the Store");
    assert_pem_support_skip(&report, &skill_dir.join("references/config.plist"));
    Ok(())
}

#[test]
fn skill_support_pem_with_a_blank_line_after_the_marker_is_skipped() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/blank-key");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: blank-key\n---\n\nSafe.\n",
    )?;
    let key_begin = pem_marker("BEGIN", "PRIVATE KEY");
    let key_end = pem_marker("END", "PRIVATE KEY");
    write_fixture(
        &skill_dir.join("scripts/key.txt"),
        &format!("foo {key_begin}\n\nMIIEblankbodyline\n{key_end}\n"),
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;
    let report = run_import(&paths, &mut prompter)?;

    let target = paths
        .store_root()
        .as_path()
        .join("skills/blank-key/scripts/key.txt");
    assert!(!target.exists(), "blank-line private key reached the Store");
    assert_pem_support_skip(&report, &skill_dir.join("scripts/key.txt"));
    Ok(())
}

#[test]
fn markdown_unterminated_pem_skips_a_body_after_a_blank_line() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let begin = pem_marker("BEGIN", "PRIVATE KEY");
    write_fixture(
        &home.join(".claude/rules/blank-body.md"),
        &format!("# Partial\n\nBefore.\n{begin}\n\nMIIEblankbodyline\nAfter.\n"),
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let stored = fs::read_to_string(paths.store_root().as_path().join("rules/blank-body.md"))?;

    assert!(!stored.contains("MIIEblankbodyline"), "stored: {stored}");
    assert!(stored.contains("Before."), "stored: {stored}");
    assert!(stored.contains("After."), "stored: {stored}");
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("unterminated PEM private key")
                && warning.contains("skipped 1 base64 lines")),
        "warnings: {:?}",
        report.warnings
    );
    Ok(())
}

#[test]
fn skill_support_short_and_dotted_assignments_are_replaced() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/short-assignments");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: short-assignments\n---\n\nSafe.\n",
    )?;
    write_fixture(
        &skill_dir.join("scripts/deploy.sh"),
        "password=hunter2\npin=12345678\npassword=Spring.2024\necho safe\n",
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = AcceptAllPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let script = fs::read_to_string(
        paths
            .store_root()
            .as_path()
            .join("skills/short-assignments/scripts/deploy.sh"),
    )?;

    assert!(!script.contains("hunter2"), "script: {script}");
    assert!(!script.contains("12345678"), "script: {script}");
    assert!(!script.contains("Spring.2024"), "script: {script}");
    assert!(script.contains("echo safe"), "script: {script}");
    assert!(script.contains("${"), "script: {script}");
    assert!(
        report.replaced_secrets.len() >= 3,
        "replaced: {:?}",
        report.replaced_secrets
    );
    Ok(())
}

#[test]
fn skill_support_concatenated_js_private_key_is_not_stored() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/js-key");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: js-key\n---\n\nSafe.\n",
    )?;
    let key_begin = pem_marker("BEGIN", "PRIVATE KEY");
    let key_end = pem_marker("END", "PRIVATE KEY");
    let body = format!("MIIEvQIB{}", "A".repeat(56));
    write_fixture(
        &skill_dir.join("scripts/key.js"),
        &format!("const k = \"{key_begin}\\n\" +\n  \"{body}\\n\" +\n  \"{key_end}\";\n"),
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;
    let report = run_import(&paths, &mut prompter)?;

    let target = paths
        .store_root()
        .as_path()
        .join("skills/js-key/scripts/key.js");
    assert!(!target.exists(), "concatenated JS key reached the Store");
    assert_pem_support_skip(&report, &skill_dir.join("scripts/key.js"));
    Ok(())
}

#[test]
fn skill_support_json_array_private_key_is_not_stored() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/json-array-key");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: json-array-key\n---\n\nSafe.\n",
    )?;
    let key_begin = pem_marker("BEGIN", "PRIVATE KEY");
    let key_end = pem_marker("END", "PRIVATE KEY");
    let body = format!("MIIEvQIB{}", "A".repeat(56));
    write_fixture(
        &skill_dir.join("scripts/key.json"),
        &format!("[\n  \"{key_begin}\",\n  \"{body}\",\n  \"{key_end}\"\n]\n"),
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;
    let report = run_import(&paths, &mut prompter)?;

    let target = paths
        .store_root()
        .as_path()
        .join("skills/json-array-key/scripts/key.json");
    assert!(!target.exists(), "JSON array key reached the Store");
    assert_pem_support_skip(&report, &skill_dir.join("scripts/key.json"));
    Ok(())
}

#[test]
fn markdown_concatenated_js_private_key_drops_body() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let key_begin = pem_marker("BEGIN", "PRIVATE KEY");
    let key_end = pem_marker("END", "PRIVATE KEY");
    let body = format!("MIIEvQIB{}", "A".repeat(56));
    write_fixture(
        &home.join(".claude/rules/js-key.md"),
        &format!(
            "# Example\n\n```js\nconst k = \"{key_begin}\\n\" +\n  \"{body}\\n\" +\n  \"{key_end}\";\n```\nAfter.\n"
        ),
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;
    let _report = run_import(&paths, &mut prompter)?;
    let stored = fs::read_to_string(paths.store_root().as_path().join("rules/js-key.md"))?;

    assert!(!stored.contains(&body), "stored: {stored}");
    assert!(!stored.contains(&key_begin), "stored: {stored}");
    assert!(stored.contains("After."), "stored: {stored}");
    Ok(())
}

#[test]
fn skill_support_primary_key_secret_is_replaced() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/azure-key");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: azure-key\n---\n\nSafe.\n",
    )?;
    let secret = format!("q9Xc{}==", "B".repeat(38));
    assert_eq!(secret.len(), 44);
    write_fixture(
        &skill_dir.join("scripts/config.env"),
        &format!("primary_key=\"{secret}\"\n"),
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = AcceptAllPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let stored = fs::read_to_string(
        paths
            .store_root()
            .as_path()
            .join("skills/azure-key/scripts/config.env"),
    )?;

    assert!(!stored.contains(&secret), "stored: {stored}");
    assert!(stored.contains("${"), "stored: {stored}");
    assert!(
        !report.replaced_secrets.is_empty(),
        "replaced: {:?}",
        report.replaced_secrets
    );
    Ok(())
}

#[test]
fn skill_support_yaml_scanner_rule_with_pem_marker_is_imported() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/scanner-rule");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: scanner-rule\n---\n\nSafe.\n",
    )?;
    let rsa_begin = pem_marker("BEGIN", "RSA PRIVATE KEY");
    let rule = format!("pattern: \"{rsa_begin}\"\nseverity: high\n");
    write_fixture(&skill_dir.join("rules/scanner.yaml"), &rule)?;

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let stored = fs::read_to_string(
        paths
            .store_root()
            .as_path()
            .join("skills/scanner-rule/rules/scanner.yaml"),
    )?;

    assert_eq!(stored, rule, "YAML scanner rule must be imported unchanged");
    assert!(
        report.warnings.is_empty(),
        "warnings: {:?}",
        report.warnings
    );
    Ok(())
}

#[test]
fn markdown_unterminated_pem_skips_body_after_two_blank_lines() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let begin = pem_marker("BEGIN", "PRIVATE KEY");
    write_fixture(
        &home.join(".claude/rules/two-blanks.md"),
        &format!("# Partial\n\nBefore.\n{begin}\n\n\nMIIEblankbodyline\nAfter.\n"),
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let stored = fs::read_to_string(paths.store_root().as_path().join("rules/two-blanks.md"))?;

    assert!(!stored.contains("MIIEblankbodyline"), "stored: {stored}");
    assert!(stored.contains("Before."), "stored: {stored}");
    assert!(stored.contains("After."), "stored: {stored}");
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("unterminated PEM private key")
                && warning.contains("skipped 1 base64 lines")),
        "warnings: {:?}",
        report.warnings
    );
    Ok(())
}

#[test]
fn skill_support_spaced_and_json_assignments_are_replaced() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/spaced-assignments");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: spaced-assignments\n---\n\nSafe.\n",
    )?;
    let script = concat!(
        "API_KEY = \"opaque_api_val_one\"\n",
        "DISCORD_TOKEN = \"opaque_discord_val_two\"\n",
        "\"api_key\" : \"opaque_spaced_colon_three\"\n",
        "'api_key':'opaque_single_quote_four'\n",
        "{\"token\":\"opaque_minified_json_five\"}\n",
        "{\"a\":1,\"token\":\"opaque_multi_json_six\"}\n",
    );
    write_fixture(&skill_dir.join("scripts/bot.py"), script)?;

    let paths = test_paths(&home)?;
    let mut prompter = AcceptAllPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let stored = fs::read_to_string(
        paths
            .store_root()
            .as_path()
            .join("skills/spaced-assignments/scripts/bot.py"),
    )?;

    for secret in [
        "opaque_api_val_one",
        "opaque_discord_val_two",
        "opaque_spaced_colon_three",
        "opaque_single_quote_four",
        "opaque_minified_json_five",
        "opaque_multi_json_six",
    ] {
        assert!(!stored.contains(secret), "stored: {stored}");
    }
    assert!(stored.contains("{\"token\":\"${"), "stored: {stored}");
    assert!(
        stored.contains("{\"a\":1,\"token\":\"${"),
        "stored: {stored}"
    );
    assert!(stored.contains("'api_key':'${"), "stored: {stored}");
    assert!(
        report.replaced_secrets.len() >= 6,
        "replaced: {:?}",
        report.replaced_secrets
    );
    Ok(())
}

#[test]
fn skill_support_spaced_and_json_lookalikes_are_kept() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/spaced-lookalikes");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: spaced-lookalikes\n---\n\nSafe.\n",
    )?;
    let script = concat!(
        "max_tokens = 4096\n",
        "sort_key : name\n",
        "session = requests.Session()\n",
        "{\"max_tokens\":4096}\n",
        "'max_tokens':4096\n",
    );
    write_fixture(&skill_dir.join("scripts/config.py"), script)?;

    let paths = test_paths(&home)?;
    let mut prompter = AcceptAllPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let stored = fs::read_to_string(
        paths
            .store_root()
            .as_path()
            .join("skills/spaced-lookalikes/scripts/config.py"),
    )?;

    assert_eq!(stored, script, "spaced/JSON lookalikes must not change");
    assert!(
        report.replaced_secrets.is_empty(),
        "replaced: {:?}",
        report.replaced_secrets
    );
    assert!(
        report.skipped_secrets.is_empty(),
        "skipped: {:?}",
        report.skipped_secrets
    );
    Ok(())
}

#[test]
fn markdown_assignments_are_replaced_in_prose_and_fences() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let rule = concat!(
        "# Rule\n\n",
        "Prose outside fence:\n",
        "export BAO_TOKEN=opaque_prose_token_one\n",
        "API_KEY = \"opaque_prose_key_two\"\n\n",
        "```bash\n",
        "export BAO_TOKEN=opaque_fence_token_three\n",
        "max_tokens = 4096\n",
        "```\n\n",
        "   ~~~python\n",
        "API_KEY = \"opaque_tilde_fence_four\"\n",
        "~~~\n\n",
        "```\n",
        "DISCORD_TOKEN=opaque_unclosed_fence_five\n",
    );
    write_fixture(&home.join(".claude/rules/fenced.md"), rule)?;
    write_fixture(
        &home.join(".claude/skills/fenced-skill/SKILL.md"),
        "---\nname: fenced-skill\n---\n\n```sh\nexport BAO_TOKEN=opaque_skill_fence_six\n```\n",
    )?;
    write_fixture(
        &home.join(".claude/commands/fenced-cmd.md"),
        "Run:\n\n~~~\nAPI_KEY = \"opaque_cmd_fence_seven\"\n~~~\n",
    )?;
    write_fixture(
        &home.join(".claude/agents/fenced-agent.md"),
        "Agent:\n\n```env\nSECRET_KEY=opaque_agent_fence_eight\n```\n",
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = AcceptAllPrompter;
    let report = run_import(&paths, &mut prompter)?;

    let stored_rule = fs::read_to_string(paths.store_root().as_path().join("rules/fenced.md"))?;
    let stored_skill = fs::read_to_string(
        paths
            .store_root()
            .as_path()
            .join("skills/fenced-skill/SKILL.md"),
    )?;
    let stored_cmd =
        fs::read_to_string(paths.store_root().as_path().join("commands/fenced-cmd.md"))?;
    let stored_agent =
        fs::read_to_string(paths.store_root().as_path().join("agents/fenced-agent.md"))?;

    assert!(
        stored_rule.contains("max_tokens = 4096"),
        "lookalike in fence must be kept: {stored_rule}"
    );
    for secret in [
        "opaque_prose_token_one",
        "opaque_prose_key_two",
        "opaque_fence_token_three",
        "opaque_tilde_fence_four",
        "opaque_unclosed_fence_five",
    ] {
        assert!(!stored_rule.contains(secret), "stored_rule: {stored_rule}");
    }
    assert!(
        !stored_skill.contains("opaque_skill_fence_six"),
        "stored_skill: {stored_skill}"
    );
    assert!(
        !stored_cmd.contains("opaque_cmd_fence_seven"),
        "stored_cmd: {stored_cmd}"
    );
    assert!(
        !stored_agent.contains("opaque_agent_fence_eight"),
        "stored_agent: {stored_agent}"
    );
    assert_eq!(report.replaced_secrets.len(), 8);
    Ok(())
}

#[test]
fn pgp_private_key_blocks_are_skipped_in_support_and_dropped_in_markdown()
-> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let pgp_begin = pem_marker("BEGIN", "PGP PRIVATE KEY BLOCK");
    let pgp_end = pem_marker("END", "PGP PRIVATE KEY BLOCK");

    let skill_dir = home.join(".claude/skills/pgp-skill");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: pgp-skill\n---\n\nSafe.\n",
    )?;
    let support_key = format!(
        "{pgp_begin}\nVersion: GnuPG v2\nComment: test key\nHash: SHA256\nCharset: UTF-8\nMessageID: <id@example>\n\nlQOYBGPgpBodyLineOneBase64Data123456\nabcd1234\n=wxyz\n{pgp_end}\n"
    );
    write_fixture(&skill_dir.join("keys/signing.asc"), &support_key)?;

    let terminated_rule = format!(
        "# Terminated PGP\n\nBefore.\n{pgp_begin}\nVersion: GnuPG v2\n\nlQOYBGPgpBodyLineOneBase64Data123456\n=wxyz\n{pgp_end}\nAfter.\n"
    );
    write_fixture(&home.join(".claude/rules/pgp-term.md"), &terminated_rule)?;

    let unterminated_rule = format!(
        "# Unterminated PGP\n\nBefore.\n{pgp_begin}\nVersion: GnuPG v2\nComment: test\nHash: SHA256\nCharset: UTF-8\nMessageID: <id@example>\n\nlQOYBGPgpUnterminatedBodyLine123456\nshorttail\n=abcd\nAfter.\n"
    );
    write_fixture(
        &home.join(".claude/rules/pgp-unterm.md"),
        &unterminated_rule,
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;
    let report = run_import(&paths, &mut prompter)?;

    assert!(
        !paths
            .store_root()
            .as_path()
            .join("skills/pgp-skill/keys/signing.asc")
            .exists(),
        "PGP private key support file must be skipped"
    );

    let stored_term = fs::read_to_string(paths.store_root().as_path().join("rules/pgp-term.md"))?;
    assert!(
        stored_term.contains("Before."),
        "stored_term: {stored_term}"
    );
    assert!(stored_term.contains("After."), "stored_term: {stored_term}");
    assert!(
        !stored_term.contains("lQOYBGPgpBodyLineOneBase64Data123456"),
        "stored_term: {stored_term}"
    );
    assert!(!stored_term.contains("=wxyz"), "stored_term: {stored_term}");

    let stored_unterm =
        fs::read_to_string(paths.store_root().as_path().join("rules/pgp-unterm.md"))?;
    assert!(
        stored_unterm.contains("Before."),
        "stored_unterm: {stored_unterm}"
    );
    assert!(
        stored_unterm.contains("After."),
        "stored_unterm: {stored_unterm}"
    );
    for leaked in [
        "Version: GnuPG v2",
        "Comment: test",
        "Hash: SHA256",
        "Charset: UTF-8",
        "MessageID:",
        "lQOYBGPgpUnterminatedBodyLine123456",
        "shorttail",
        "=abcd",
    ] {
        assert!(
            !stored_unterm.contains(leaked),
            "leaked `{leaked}` in stored_unterm: {stored_unterm}"
        );
    }
    assert_pem_support_skip(&report, &skill_dir.join("keys/signing.asc"));
    Ok(())
}

#[test]
#[expect(clippy::disallowed_methods, reason = "Integration test timing")]
fn repeated_begin_markers_and_inline_assignments_are_scanned_in_linear_time()
-> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/linear-scan");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: linear-scan\n---\n\nSafe.\n",
    )?;

    let begin_prefix = format!("{} ", "-----BEGIN");
    let mut repeated_begins = String::with_capacity(MAX_FRAME_SIZE_BYTES);
    while repeated_begins.len() + begin_prefix.len() <= MAX_FRAME_SIZE_BYTES {
        repeated_begins.push_str(&begin_prefix);
    }
    write_fixture(&skill_dir.join("scripts/begins.txt"), &repeated_begins)?;

    let mut repeated_assigns = String::with_capacity(MAX_FRAME_SIZE_BYTES);
    let mut idx = 0usize;
    while repeated_assigns.len() + 16 <= MAX_FRAME_SIZE_BYTES {
        use std::fmt::Write as _;
        write!(repeated_assigns, "k{idx}=\"v{idx},")?;
        idx += 1;
    }
    write_fixture(&skill_dir.join("scripts/assigns.txt"), &repeated_assigns)?;

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;
    let started = Instant::now();
    let report = run_import(&paths, &mut prompter)?;
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_secs(10),
        "1 MiB repeated marker/assignment scan took {elapsed:?}"
    );
    assert!(
        report.warnings.is_empty(),
        "warnings: {:?}",
        report.warnings
    );
    assert!(
        paths
            .store_root()
            .as_path()
            .join("skills/linear-scan/scripts/begins.txt")
            .exists()
    );
    Ok(())
}

#[test]
fn markdown_rule_over_max_store_file_bytes_is_skipped_with_warning() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let oversized_rule = home.join(".claude/rules/too-big.md");
    write_fixture(&oversized_rule, &"A".repeat(MAX_FRAME_SIZE_BYTES + 1))?;

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;
    let report = run_import(&paths, &mut prompter)?;

    assert!(
        !paths
            .store_root()
            .as_path()
            .join("rules/too-big.md")
            .exists(),
        "oversized rule must not be written to Store"
    );
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("skipped oversized file:")
                && warning.contains("too-big.md")),
        "warnings: {:?}",
        report.warnings
    );
    Ok(())
}

#[test]
fn skill_support_yaml_pem_marker_followed_by_version_is_imported() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/yaml-version");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: yaml-version\n---\n\nSafe.\n",
    )?;
    let rsa_begin = pem_marker("BEGIN", "RSA PRIVATE KEY");
    let rule = format!("pattern: \"{rsa_begin}\"\nVersion: 2\n");
    write_fixture(&skill_dir.join("rules/scanner.yaml"), &rule)?;

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let stored = fs::read_to_string(
        paths
            .store_root()
            .as_path()
            .join("skills/yaml-version/rules/scanner.yaml"),
    )?;

    assert_eq!(stored, rule, "YAML rule with Version: 2 must be imported");
    assert!(
        report.warnings.is_empty(),
        "warnings: {:?}",
        report.warnings
    );
    Ok(())
}

#[test]
fn dollar_prefixed_literals_are_replaced_while_real_var_refs_are_kept() -> Result<(), Box<dyn Error>>
{
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/dollar-vars");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: dollar-vars\n---\n\nSafe.\n",
    )?;
    let script = concat!(
        "export KEEP_BRACED=${DB_PASSWORD}\n",
        "export KEEP_BARE=$DB_PASSWORD\n",
        "export KEEP_MULTI=\"${A}${B}\"\n",
        "export KEEP_QUOTED=\"$HOME\"\n",
        "export SECRET_SQ_LIT='$Summer2024!'\n", // secret-scan:allow
        "export SECRET_DQ_LIT=\"$Summer2024!\"\n", // secret-scan:allow
        "export SECRET_UNQ_LIT=$Summer2024!\n",  // secret-scan:allow
        "export SECRET_SQ_VAR='$DB_PASSWORD'\n", // secret-scan:allow
        "Authorization: Bearer '$DB_PASSWORD_123456'\n",
    );
    write_fixture(&skill_dir.join("scripts/env.sh"), script)?;

    let paths = test_paths(&home)?;
    let mut prompter = AcceptAllPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let stored = fs::read_to_string(
        paths
            .store_root()
            .as_path()
            .join("skills/dollar-vars/scripts/env.sh"),
    )?;

    for kept in [
        "export KEEP_BRACED=${DB_PASSWORD}",
        "export KEEP_BARE=$DB_PASSWORD",
        "export KEEP_MULTI=\"${A}${B}\"",
        "export KEEP_QUOTED=\"$HOME\"",
        "export SECRET_SQ_VAR='$DB_PASSWORD'",
    ] {
        assert!(stored.contains(kept), "must keep `{kept}` in:\n{stored}");
    }
    for leaked in ["$Summer2024!", "'$DB_PASSWORD_123456'"] {
        assert!(
            !stored.contains(leaked),
            "must replace `{leaked}` in:\n{stored}"
        );
    }
    assert_eq!(report.replaced_secrets.len(), 4, "stored:\n{stored}");
    Ok(())
}

#[test]
fn go_walrus_assignments_are_replaced_and_lookalikes_kept() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/go-walrus");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: go-walrus\n---\n\nSafe.\n",
    )?;
    let go_src = concat!(
        "package main\n",
        "func init() {\n",
        "\tapiKey := \"opaque_go_secret_one\"\n",
        "\tapi_key := 'opaque_go_secret_two'\n",
        "\tsecretToken:=\"opaque_go_secret_three\"\n",
        "\tauth_token:= \"opaque_go_secret_four\"\n",
        "\tcount := 4096\n",
        "\tmax_count:=4096\n",
        "\tsort_key := name\n",
        "}\n",
    );
    write_fixture(&skill_dir.join("scripts/main.go"), go_src)?;

    let paths = test_paths(&home)?;
    let mut prompter = AcceptAllPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let stored = fs::read_to_string(
        paths
            .store_root()
            .as_path()
            .join("skills/go-walrus/scripts/main.go"),
    )?;

    for secret in [
        "opaque_go_secret_one",
        "opaque_go_secret_two",
        "opaque_go_secret_three",
        "opaque_go_secret_four",
    ] {
        assert!(
            !stored.contains(secret),
            "must replace `{secret}` in:\n{stored}"
        );
    }
    assert!(
        stored.contains("secretToken:=\"${"),
        "inline := must keep := intact in:\n{stored}"
    );
    for kept in ["count := 4096", "max_count:=4096", "sort_key := name"] {
        assert!(stored.contains(kept), "must keep `{kept}` in:\n{stored}");
    }
    assert_eq!(report.replaced_secrets.len(), 4, "stored:\n{stored}");
    Ok(())
}

#[test]
fn markdown_indented_fences_blockquotes_and_indented_code_are_scanned() -> Result<(), Box<dyn Error>>
{
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let rule = concat!(
        "# Nested and indented code\n\n",
        "Prose outside:\n",
        "export BAO_TOKEN=opaque_prose_keep_one\n",
        "> export BAO_TOKEN=opaque_blockquote_prose_keep_two\n\n",
        "    ```bash\n",
        "    export API_KEY=opaque_indented_fence_three\n",
        "    ```\n\n",
        "> ```sh\n",
        "> export BAO_TOKEN=opaque_bq_fence_four\n",
        "> ```\n\n",
        "> > ~~~env\n",
        "> > SECRET_KEY=opaque_nested_bq_fence_five\n",
        "> > ~~~\n\n",
        "    DISCORD_TOKEN=opaque_indented_spaces_six\n",
        "\tAUTH_TOKEN=opaque_indented_tab_seven\n",
        ">     ACCESS_TOKEN=opaque_bq_indented_eight\n\n",
        "    max_tokens = 4096\n",
        "> > ```\n",
        "> > CLIENT_SECRET=opaque_unclosed_bq_fence_nine\n",
    );
    write_fixture(&home.join(".claude/rules/codeblocks.md"), rule)?;

    let paths = test_paths(&home)?;
    let mut prompter = AcceptAllPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let stored = fs::read_to_string(paths.store_root().as_path().join("rules/codeblocks.md"))?;

    let kept = "    max_tokens = 4096";
    assert!(stored.contains(kept), "must keep `{kept}` in:\n{stored}");
    for secret in [
        "opaque_prose_keep_one",
        "opaque_blockquote_prose_keep_two",
        "opaque_indented_fence_three",
        "opaque_bq_fence_four",
        "opaque_nested_bq_fence_five",
        "opaque_indented_spaces_six",
        "opaque_indented_tab_seven",
        "opaque_bq_indented_eight",
        "opaque_unclosed_bq_fence_nine",
    ] {
        assert!(
            !stored.contains(secret),
            "must replace `{secret}` in:\n{stored}"
        );
    }
    assert_eq!(report.replaced_secrets.len(), 9, "stored:\n{stored}");
    Ok(())
}

#[test]
fn quoted_values_with_spaces_and_escaped_quotes_are_replaced_and_skipped()
-> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/spaced-quotes");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: spaced-quotes\n---\n\nSafe.\n",
    )?;
    let env_src = concat!(
        "PASSPHRASE = \"correct horse battery staple\"\n",
        "API_KEY='single quoted multi word secret'\n",
        "SECRET_KEY=\"escaped \\\"quote\\\" inside secret\"\n",
        "TOKEN=\"one, two\",PASSWD=\"three four\"\n",
        "max_tokens = \"not a secret value\"\n",
    );
    write_fixture(&skill_dir.join("scripts/config.sh"), env_src)?;

    // Replace path
    let replace_paths = test_paths(&home)?;
    let mut replace_prompter = AcceptAllPrompter;
    let replace_report = run_import(&replace_paths, &mut replace_prompter)?;
    let replaced = fs::read_to_string(
        replace_paths
            .store_root()
            .as_path()
            .join("skills/spaced-quotes/scripts/config.sh"),
    )?;

    for leaked in [
        "correct",
        "horse",
        "battery",
        "staple",
        "single quoted multi word secret",
        "escaped",
        "one, two",
        "three four",
    ] {
        assert!(
            !replaced.contains(leaked),
            "replace must remove `{leaked}` in:\n{replaced}"
        );
    }
    assert!(
        replaced.contains("PASSPHRASE = \"${"),
        "must preserve closing quote in:\n{replaced}"
    );
    assert!(
        replaced.contains("}\"\nAPI_KEY='${"),
        "must preserve closing quote and single quotes in:\n{replaced}"
    );
    assert!(
        replaced.contains("max_tokens = \"not a secret value\""),
        "lookalike must stay unchanged in:\n{replaced}"
    );
    assert_eq!(
        replace_report.replaced_secrets.len(),
        5,
        "replaced:\n{replaced}"
    );

    // Skip path
    let skip_home = tmp.path().join("skip-home");
    let skip_skill = skip_home.join(".claude/skills/spaced-quotes");
    write_fixture(
        &skip_skill.join("SKILL.md"),
        "---\nname: spaced-quotes\n---\n\nSafe.\n",
    )?;
    write_fixture(&skip_skill.join("scripts/config.sh"), env_src)?;
    let skip_paths = test_paths(&skip_home)?;
    let mut skip_prompter = NonInteractiveSecretPrompter;
    let skip_report = run_import(&skip_paths, &mut skip_prompter)?;
    assert!(
        !skip_paths
            .store_root()
            .as_path()
            .join("skills/spaced-quotes/scripts/config.sh")
            .exists(),
        "skipped support file must not be written to Store"
    );
    assert_eq!(skip_report.skipped_secrets.len(), 1);
    Ok(())
}

#[test]
fn skills_equal_uses_bounded_reads_for_oversized_support_files() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let c_dir = home.join(".claude/skills/big-support");
    let a_dir = home.join(".gemini/config/skills/big-support");
    let skill_md = "---\nname: big-support\n---\n\nSafe.\n";
    let big_blob = "A".repeat(MAX_FRAME_SIZE_BYTES + 1);

    for dir in [&c_dir, &a_dir] {
        write_fixture(&dir.join("SKILL.md"), skill_md)?;
        write_fixture(&dir.join("assets/blob.txt"), &big_blob)?;
    }

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;
    let report = run_import(&paths, &mut prompter)?;

    assert!(
        paths
            .store_root()
            .as_path()
            .join("skills/big-support-agy/SKILL.md")
            .exists(),
        "oversized support files must cause skills_equal to return Ok(false)"
    );
    assert!(
        !paths
            .store_root()
            .as_path()
            .join("skills/big-support/assets/blob.txt")
            .exists()
    );
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains("skipped oversized skill support file:")),
        "warnings: {:?}",
        report.warnings
    );
    Ok(())
}

#[test]
#[expect(clippy::disallowed_methods, reason = "Integration test timing")]
fn repeated_url_schemes_are_scanned_in_linear_time() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/linear-url-scan");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: linear-url-scan\n---\n\nSafe.\n",
    )?;

    let repeated_urls = "a://".repeat(MAX_FRAME_SIZE_BYTES / 4);
    write_fixture(&skill_dir.join("scripts/urls.txt"), &repeated_urls)?;

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;
    let started = Instant::now();
    let report = run_import(&paths, &mut prompter)?;
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_secs(10),
        "1 MiB repeated URL scheme scan took {elapsed:?}"
    );
    assert!(
        report.warnings.is_empty(),
        "warnings: {:?}",
        report.warnings
    );
    assert!(
        paths
            .store_root()
            .as_path()
            .join("skills/linear-url-scan/scripts/urls.txt")
            .exists()
    );
    Ok(())
}

#[test]
fn bare_dollar_names_are_replaced_in_non_shell_support_files_and_kept_in_shell_files()
-> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/dollar-scope");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: dollar-scope\n---\n\nSafe.\n",
    )?;

    write_fixture(
        &skill_dir.join("config.json"),
        concat!(
            "{\n",
            "  \"password\": \"$Summer2024\",\n",
            "  \"token\": \"${TOKEN}\",\n",
            "  \"auth\": \"Bearer $Summer2024_1234\"\n",
            "}\n",
        ),
    )?;
    write_fixture(
        &skill_dir.join("bot.py"),
        concat!("DB_PASSWORD = \"$Hunter2\"\n", "API_TOKEN = \"${TOKEN}\"\n",),
    )?;
    write_fixture(
        &skill_dir.join("scripts/run.sh"),
        "export TOKEN=$TOKEN\nexport SECRET='$TOKEN'\n",
    )?;
    write_fixture(&skill_dir.join("sample.env"), "TOKEN=$TOKEN\n")?;
    write_fixture(&skill_dir.join("sample.envrc"), "export TOKEN=$TOKEN\n")?;
    write_fixture(&skill_dir.join("Dockerfile"), "ENV TOKEN=$TOKEN\n")?;
    write_fixture(&skill_dir.join("scripts/run.ps1"), "$TOKEN = $TOKEN\n")?;

    let paths = test_paths(&home)?;
    let mut prompter = AcceptAllPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let store = paths.store_root().as_path().join("skills/dollar-scope");

    let json = fs::read_to_string(store.join("config.json"))?;
    assert!(!json.contains("$Summer2024"), "json leaked:\n{json}");
    assert!(
        !json.contains("$Summer2024_1234"),
        "json bearer leaked:\n{json}"
    );
    assert!(json.contains("\"${TOKEN}\""), "json lost braced:\n{json}");

    let py = fs::read_to_string(store.join("bot.py"))?;
    assert!(!py.contains("$Hunter2"), "py leaked:\n{py}");
    assert!(py.contains("\"${TOKEN}\""), "py lost braced:\n{py}");

    let sh = fs::read_to_string(store.join("scripts/run.sh"))?;
    assert!(sh.contains("export TOKEN=$TOKEN"), "sh lost bare:\n{sh}");
    assert!(!sh.contains("'$TOKEN'"), "sh leaked single-quoted:\n{sh}");

    for rel in [
        "sample.env",
        "sample.envrc",
        "Dockerfile",
        "scripts/run.ps1",
    ] {
        let content = fs::read_to_string(store.join(rel))?;
        assert!(
            content.contains("$TOKEN"),
            "{rel} lost bare dollar ref:\n{content}"
        );
    }

    assert_eq!(report.replaced_secrets.len(), 4, "report: {report:?}");
    Ok(())
}

#[test]
fn bare_dollar_names_in_markdown_depend_on_fence_language() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let rules_dir = home.join(".claude/rules");
    write_fixture(
        &rules_dir.join("dollar-fences.md"),
        concat!(
            "Prose Authorization: Bearer $ProseSecret_12345\n",
            "Prose braced Authorization: Bearer ${PROSE_VAR_12345}\n\n",
            "```bash title=\"run\"\n",
            "export TOKEN=$TOKEN\n",
            "Authorization: Bearer $BASH_VAR_12345\n",
            "export SECRET='$TOKEN'\n",
            "```\n\n",
            "```SH\n",
            "export OTHER_TOKEN=$OTHER_TOKEN\n",
            "```\n\n",
            "```json\n",
            "\"password\": \"$JsonSecret\"\n",
            "\"token\": \"${JSON_VAR}\"\n",
            "```\n\n",
            "```\n",
            "TOKEN=$UnlabeledSecret\n",
            "KEEP=${UNLABELED_VAR}\n",
            "```\n\n",
            "    TOKEN=$IndentedSecret\n",
            "    KEEP=${INDENTED_VAR}\n\n",
            ">     TOKEN=$QuoteIndentedSecret\n",
            ">     KEEP=${QUOTE_INDENTED_VAR}\n",
        ),
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = AcceptAllPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let stored = fs::read_to_string(paths.store_root().as_path().join("rules/dollar-fences.md"))?;

    for kept in [
        "Authorization: Bearer ${PROSE_VAR_12345}",
        "export TOKEN=$TOKEN",
        "Authorization: Bearer $BASH_VAR_12345",
        "export OTHER_TOKEN=$OTHER_TOKEN",
        "\"token\": \"${JSON_VAR}\"",
        "KEEP=${UNLABELED_VAR}",
        "KEEP=${INDENTED_VAR}",
        "KEEP=${QUOTE_INDENTED_VAR}",
    ] {
        assert!(stored.contains(kept), "must keep `{kept}` in:\n{stored}");
    }

    for leaked in [
        "$ProseSecret_12345",
        "'$TOKEN'",
        "$JsonSecret",
        "$UnlabeledSecret",
        "$IndentedSecret",
        "$QuoteIndentedSecret",
    ] {
        assert!(
            !stored.contains(leaked),
            "must replace `{leaked}` in:\n{stored}"
        );
    }

    assert_eq!(report.replaced_secrets.len(), 6, "stored:\n{stored}");
    Ok(())
}

#[test]
fn shell_fence_inside_blockquote_does_not_leak_shell_mode() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let rules_dir = home.join(".claude/rules");
    write_fixture(
        &rules_dir.join("blockquote-fence.md"),
        concat!(
            "> ```sh\n",
            "> export KEEP=$KEEP\n",
            "\n",
            "Later indented code:\n\n",
            "    PASSWORD=\"$Summer2024\"\n\n",
            "Later fenced code:\n\n",
            "```json\n",
            "\"password\": \"$Summer2025\"\n",
            "```\n",
        ),
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = AcceptAllPrompter;
    run_import(&paths, &mut prompter)?;
    let stored = fs::read_to_string(
        paths
            .store_root()
            .as_path()
            .join("rules/blockquote-fence.md"),
    )?;

    assert!(
        stored.contains("export KEEP=$KEEP"),
        "blockquote shell fence lost bare ref:\n{stored}"
    );
    for leaked in ["$Summer2024", "$Summer2025"] {
        assert!(
            !stored.contains(leaked),
            "shell mode leaked past blockquote for `{leaked}`:\n{stored}"
        );
    }
    Ok(())
}

#[test]
fn closed_blockquote_shell_fence_keeps_bare_dollar_refs() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let rules_dir = home.join(".claude/rules");
    write_fixture(
        &rules_dir.join("blockquote-closed-fence.md"),
        concat!("> ```sh\n", "> export TOKEN=$TOKEN\n", "> ```\n",),
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = AcceptAllPrompter;
    run_import(&paths, &mut prompter)?;
    let stored = fs::read_to_string(
        paths
            .store_root()
            .as_path()
            .join("rules/blockquote-closed-fence.md"),
    )?;

    assert!(
        stored.contains("export TOKEN=$TOKEN"),
        "closed blockquote shell fence lost bare ref:\n{stored}"
    );
    Ok(())
}

#[test]
fn skill_support_js_identifiers_and_short_values_are_not_flagged() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/impeccable");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: impeccable\n---\n\nSafe skill.\n",
    )?;
    let js_src = concat!(
        "const sessionKey = prefix + '-session';\n",
        "const key = i;\n",
        "let token = \"abc\";\n",
        "const apiKey = rawKey;\n",
        "const auth = ok;\n",
    );
    write_fixture(&skill_dir.join("scripts/live-browser-session.js"), js_src)?;

    let paths = test_paths(&home)?;
    let mut prompter = AcceptAllPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let stored = fs::read_to_string(
        paths
            .store_root()
            .as_path()
            .join("skills/impeccable/scripts/live-browser-session.js"),
    )?;

    assert_eq!(stored, js_src);
    assert!(
        report.replaced_secrets.is_empty(),
        "JS identifiers and short values must not be flagged: {:?}",
        report.replaced_secrets
    );
    Ok(())
}

#[test]
fn markdown_regex_doc_patterns_are_not_flagged_while_real_sk_key_is_flagged()
-> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let commands_dir = home.join(".claude/commands");
    let doc_src = "Match `sk-[A-Za-z0-9]{20,}` or `AKIA[0-9A-Z]{16}` in docs.\n";
    write_fixture(&commands_dir.join("verify.md"), doc_src)?;
    write_fixture(
        &commands_dir.join("real-key.md"),
        "Use sk-aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789abcd here.\n", // secret-scan:allow
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = AcceptAllPrompter;
    let report = run_import(&paths, &mut prompter)?;

    let stored_doc = fs::read_to_string(paths.store_root().as_path().join("commands/verify.md"))?;
    assert!(
        stored_doc.contains("sk-[A-Za-z0-9]{20,}"),
        "doc regex must remain intact: {stored_doc}"
    );
    assert!(
        stored_doc.contains("AKIA[0-9A-Z]{16}"),
        "doc regex must remain intact: {stored_doc}"
    );
    let stored_real =
        fs::read_to_string(paths.store_root().as_path().join("commands/real-key.md"))?;
    assert!(!stored_real.contains("sk-aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789abcd")); // secret-scan:allow
    assert_eq!(
        report.replaced_secrets.len(),
        1,
        "only the real sk- key must be flagged: {:?}",
        report.replaced_secrets
    );
    Ok(())
}

#[test]
fn skipping_secret_leaves_no_partial_file_in_store_and_reports_skipped_path()
-> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/skip-test");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: skip-test\n---\n\nSafe skill.\n",
    )?;
    write_fixture(
        &skill_dir.join("scripts/deploy.sh"),
        "#!/bin/sh\nexport API_TOKEN=opaquevalue1\necho safe\n",
    )?;
    write_fixture(
        &home.join(".claude/commands/sec-cmd.md"),
        "---\ndescription: Cmd\n---\n\nRun with ghp_fake000000000000\nKeep me.\n",
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let store_root = paths.store_root().as_path();

    assert!(
        !store_root
            .join("skills/skip-test/scripts/deploy.sh")
            .exists(),
        "skipped support file must not be written to Store"
    );
    assert!(
        !store_root.join("commands/sec-cmd.md").exists(),
        "skipped markdown file must not be written to Store"
    );
    assert!(
        report
            .skipped_secrets
            .iter()
            .any(|s| s.source_path.ends_with("scripts/deploy.sh")),
        "skipped_secrets must name deploy.sh: {:?}",
        report.skipped_secrets
    );
    assert!(
        report
            .skipped_secrets
            .iter()
            .any(|s| s.source_path.ends_with("commands/sec-cmd.md")),
        "skipped_secrets must name sec-cmd.md: {:?}",
        report.skipped_secrets
    );
    Ok(())
}

#[test]
fn support_file_passwords_and_pins_are_flagged_while_js_expressions_are_not()
-> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/auth-check");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: auth-check\n---\n\nSafe skill.\n",
    )?;
    write_fixture(
        &skill_dir.join("scripts/env.sh"),
        "#!/bin/sh\nexport DB_PASSWORD=correcthorse\nPASSWORD=letmein\npin=1234\nPIN=\"0000\"\n",
    )?;
    let js_src = "const sessionKey = prefix + '-session';\n";
    write_fixture(&skill_dir.join("scripts/app.js"), js_src)?;

    let paths = test_paths(&home)?;
    let mut prompter = AcceptAllPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let store_scripts = paths
        .store_root()
        .as_path()
        .join("skills/auth-check/scripts");

    let stored_sh = fs::read_to_string(store_scripts.join("env.sh"))?;
    assert!(!stored_sh.contains("correcthorse"), "env.sh: {stored_sh}");
    assert!(!stored_sh.contains("letmein"), "env.sh: {stored_sh}");
    assert!(!stored_sh.contains("1234"), "env.sh: {stored_sh}");
    assert!(!stored_sh.contains("0000"), "env.sh: {stored_sh}");
    assert_eq!(
        report.replaced_secrets.len(),
        4,
        "expected 4 replaced secrets: {:?}",
        report.replaced_secrets
    );
    let stored_js = fs::read_to_string(store_scripts.join("app.js"))?;
    assert_eq!(stored_js, js_src);
    Ok(())
}

#[test]
fn strict_files_flag_secrets_followed_by_commands_comments_and_punctuation()
-> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/strict-trailing");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: strict-trailing\n---\n\nSafe.\n",
    )?;
    write_fixture(
        &skill_dir.join("scripts/deploy.sh"),
        concat!(
            "#!/bin/sh\n",
            "PASSWORD=letmein ./start.sh\n",
            "DB_PASSWORD=correcthorse (rotate monthly)\n",
            "BAO_TOKEN=baoopaque # rotate monthly\n",
            "echo safe\n",
        ),
    )?;
    write_fixture(&home.join(".claude/rules/prose.md"), "password: letmein.\n")?;

    let paths = test_paths(&home)?;
    let mut prompter = AcceptAllPrompter;
    let report = run_import(&paths, &mut prompter)?;

    let stored_sh = fs::read_to_string(
        paths
            .store_root()
            .as_path()
            .join("skills/strict-trailing/scripts/deploy.sh"),
    )?;
    for leaked in ["letmein", "correcthorse", "baoopaque"] {
        assert!(
            !stored_sh.contains(leaked),
            "strict shell must flag `{leaked}`:\n{stored_sh}"
        );
    }
    assert!(stored_sh.contains("./start.sh"), "stored_sh: {stored_sh}");
    assert!(
        stored_sh.contains("(rotate monthly)"),
        "stored_sh: {stored_sh}"
    );
    assert!(
        stored_sh.contains("# rotate monthly"),
        "stored_sh: {stored_sh}"
    );

    let stored_md = fs::read_to_string(paths.store_root().as_path().join("rules/prose.md"))?;
    assert!(
        !stored_md.contains("letmein"),
        "markdown prose must flag the value:\n{stored_md}"
    );
    assert!(
        report.replaced_secrets.len() >= 4,
        "replaced: {:?}",
        report.replaced_secrets
    );
    Ok(())
}

#[test]
fn strict_unquoted_prose_values_are_kept_while_quoted_literals_are_flagged()
-> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/prose-values");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: prose-values\n---\n\nSafe.\n",
    )?;
    write_fixture(
        &skill_dir.join("scripts/config.sh"),
        concat!(
            "password = descriptive slug\n",
            "api_key = two words here\n",
            "token = 'quoted two word secret'\n",
            "echo safe\n",
        ),
    )?;
    write_fixture(
        &home.join(".claude/rules/shape.md"),
        "key = descriptive slug\npassword: descriptive slug\n",
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = AcceptAllPrompter;
    let report = run_import(&paths, &mut prompter)?;

    let stored_sh = fs::read_to_string(
        paths
            .store_root()
            .as_path()
            .join("skills/prose-values/scripts/config.sh"),
    )?;
    assert!(
        stored_sh.contains("password = descriptive slug"),
        "unquoted prose value must stay:\n{stored_sh}"
    );
    assert!(
        stored_sh.contains("api_key = two words here"),
        "unquoted prose value must stay:\n{stored_sh}"
    );
    assert!(
        !stored_sh.contains("quoted two word secret"),
        "quoted strict literal must be flagged:\n{stored_sh}"
    );
    let stored_md = fs::read_to_string(paths.store_root().as_path().join("rules/shape.md"))?;
    assert_eq!(
        stored_md, "key = descriptive slug\npassword: descriptive slug\n",
        "markdown prose values with trailing words must stay"
    );
    assert_eq!(
        report.replaced_secrets.len(),
        1,
        "only the quoted strict literal is a secret: {:?}",
        report.replaced_secrets
    );
    Ok(())
}

#[test]
fn js_and_ts_code_values_are_not_flagged_but_string_literals_are() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/code-aware");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: code-aware\n---\n\nSafe.\n",
    )?;
    let js_src = concat!(
        "const sessionKey = prefix + '-session';\n",
        "const key = i;\n",
        "let token = 'abc';\n",
        "const apiKey = rawKey;\n",
        "const auth = ok;\n",
        "const el = session?.mountTargetEl?.firstElementChild || null;\n",
        "parameterGenerationState = ready ? 'ready' : 'none';\n",
        "const tokenValue = getToken();\n",
        "const header = `Bearer ${tokenValue}`;\n",
    );
    write_fixture(&skill_dir.join("scripts/app.js"), js_src)?;
    let ts_src = concat!(
        "token: string;\n",
        "apiKey?: string;\n",
        "const value = config.apiKey;\n",
    );
    write_fixture(&skill_dir.join("scripts/types.ts"), ts_src)?;
    write_fixture(
        &skill_dir.join("scripts/literal.js"),
        "const embedded = { apiKey: \"opaque_js_literal\" };\n",
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = AcceptAllPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let store = paths
        .store_root()
        .as_path()
        .join("skills/code-aware/scripts");

    assert_eq!(
        fs::read_to_string(store.join("app.js"))?,
        js_src,
        "JS identifiers, members, calls and template expressions must stay"
    );
    assert_eq!(
        fs::read_to_string(store.join("types.ts"))?,
        ts_src,
        "TS type annotations must stay"
    );
    let literal = fs::read_to_string(store.join("literal.js"))?;
    assert!(
        !literal.contains("opaque_js_literal"),
        "quoted JS literal with a secret key must be flagged:\n{literal}"
    );
    assert_eq!(
        report.replaced_secrets.len(),
        1,
        "replaced: {:?}",
        report.replaced_secrets
    );
    Ok(())
}

#[test]
fn pin_keys_match_only_digit_values() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    write_fixture(
        &home.join(".claude/rules/pins.md"),
        "pin: true\npin: latest\npin: 1234\n",
    )?;

    let paths = test_paths(&home)?;
    let mut prompter = AcceptAllPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let stored = fs::read_to_string(paths.store_root().as_path().join("rules/pins.md"))?;

    assert!(stored.contains("pin: true"), "stored: {stored}");
    assert!(stored.contains("pin: latest"), "stored: {stored}");
    assert!(!stored.contains("1234"), "stored: {stored}");
    assert_eq!(
        report.replaced_secrets.len(),
        1,
        "only the digit PIN is a secret: {:?}",
        report.replaced_secrets
    );
    Ok(())
}

#[test]
fn impeccable_skill_code_and_prose_shapes_are_not_flagged() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/impeccable");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: impeccable\n---\n\nSafe.\n",
    )?;
    let doc_src = concat!(
        "# ...one entry per extracted color; key = descriptive slug\n",
        "Colors: one entry per extracted color. Key = descriptive slug (`oxblood-deep`, `editorial-magenta`, not `blue-800`).\n",
        "Value = whichever format the project treats as canonical.\n",
    );
    write_fixture(&skill_dir.join("reference/document.md"), doc_src)?;
    let reviewer_line = "- Passwords: argon2/bcrypt, constant-time comparison for tokens, no user enumeration in login errors.";
    let verify_line = "5. **Secrets scan**: grep the diff (`git diff HEAD` plus untracked files) for key patterns such as `AKIA[0-9A-Z]{16}`, `sk-[A-Za-z0-9]{20,}`, `ghp_[A-Za-z0-9]{30,}`, `xox[bp]-`, `-----BEGIN .*PRIVATE KEY-----`...";
    write_fixture(
        &home.join(".claude/agents/security-reviewer.md"),
        &format!("---\ndescription: Review security\n---\n\n{reviewer_line}\n"),
    )?;
    write_fixture(
        &home.join(".claude/commands/verify.md"),
        &format!("---\ndescription: Verify changes\n---\n\n{verify_line}\n"),
    )?;
    let js_src = concat!(
        "            item[entry.item.keyField] = 'impeccable-live-' + index;\n",
        "function getMountedSvelteComponentAnchor(session = svelteComponentSession) {\n",
        "  const el = session?.mountTargetEl?.firstElementChild || null;\n",
        "  if (!el || !document.body.contains(el)) return null;\n",
        "  return rectIsUsableAnchor(el.getBoundingClientRect()) ? el : null;\n",
        "}\n",
        "function resolveSvelteComponentAnchor(session = svelteComponentSession) {\n",
        "  return getMountedSvelteComponentAnchor(session)\n",
        "    || session?.swapAnchor\n",
        "    || null;\n",
        "}\n",
        "parameterGenerationState = ready ? 'ready' : 'none';\n",
        "function removeSvelteComponentVariantStyle(session = svelteComponentSession) {\n",
        "  const style = session?.styleEl;\n",
        "  if (style?.parentNode) style.parentNode.removeChild(style);\n",
        "  if (session) session.styleEl = null;\n",
        "}\n",
        "styleEl.id = discardStateStyleId(sessionId);\n",
        "(document.head || document.documentElement).appendChild(styleEl);\n",
        "styleEl.dataset.impeccableDiscardSession = sessionId;\n",
        "const wrapper = '[data-impeccable-variants=\"' + sessionId + '\"]';\n",
    );
    write_fixture(&skill_dir.join("scripts/live-browser.js"), js_src)?;

    let paths = test_paths(&home)?;
    let mut prompter = AcceptAllPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let root = paths.store_root().as_path();
    let store = root.join("skills/impeccable");
    assert!(fs::read_to_string(root.join("agents/security-reviewer.md"))?.contains(reviewer_line));
    assert!(fs::read_to_string(root.join("commands/verify.md"))?.contains(verify_line));
    assert!(
        report.skipped_files.is_empty(),
        "{:?}",
        report.skipped_files
    );

    assert_eq!(
        fs::read_to_string(store.join("reference/document.md"))?,
        doc_src,
        "markdown prose must not be flagged"
    );
    assert_eq!(
        fs::read_to_string(store.join("scripts/live-browser.js"))?,
        js_src,
        "JS code shapes must not be flagged"
    );
    assert!(
        report.replaced_secrets.is_empty(),
        "replaced: {:?}",
        report.replaced_secrets
    );
    assert!(
        report.skipped_secrets.is_empty(),
        "skipped: {:?}",
        report.skipped_secrets
    );
    assert!(
        report.warnings.is_empty(),
        "warnings: {:?}",
        report.warnings
    );
    Ok(())
}

#[test]
fn skipping_skill_md_skips_entire_skill_directory_and_reports_it() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let skill_dir = home.join(".claude/skills/secret-skill");
    write_fixture(
        &skill_dir.join("SKILL.md"),
        "---\nname: secret-skill\n---\n\nUse ghp_fake000000000000\n",
    )?;
    write_fixture(
        &skill_dir.join("README.md"),
        "Extra doc that sorts before SKILL.md.\n",
    )?;
    write_fixture(&skill_dir.join("scripts/helper.sh"), "#!/bin/sh\necho ok\n")?;

    let paths = test_paths(&home)?;
    let mut prompter = NonInteractiveSecretPrompter;
    let report = run_import(&paths, &mut prompter)?;
    let store_skill = paths.store_root().as_path().join("skills/secret-skill");

    assert!(
        !store_skill.exists(),
        "whole skill directory must be skipped when SKILL.md is skipped"
    );
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains("skipped skill directory") && w.contains("secret-skill")),
        "expected skipped skill directory warning, got: {:?}",
        report.warnings
    );
    Ok(())
}
