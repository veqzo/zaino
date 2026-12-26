use std::collections::VecDeque;
use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::{Value, json};
use tempfile::TempDir;
use zaino_config::{HookEvent, HookTool, PolicyMode, StoreRoot, parse_markdown_document};
use zaino_daemon::{
    ConfigCategory, DaemonPaths, ENV_CONFIG_DIR, ENV_DATA_DIR, ENV_HOME, ENV_MACHINE,
    ENV_NATIVE_CONFIG_DIR, ENV_ROLE, ENV_STORE_DIR, EffectiveConfigRequest, GenerateOptions,
    ImportError, ItemSource, LoadTiming, McpProbeTarget, McpProber, PathOverrides, SecretCandidate,
    SecretDecision, SecretPrompter, TerminalSecretPrompter, evaluate_effective_config, import_path,
    run_generate_with_options, run_import, run_import_with_options,
};
use zaino_harness::Harness;
use zaino_harness::load_store;

struct NoopMcpProber;

impl McpProber for NoopMcpProber {
    fn probe_tools_list(&self, _name: &str, _target: &McpProbeTarget) -> Result<usize, String> {
        Ok(0)
    }
}

#[derive(Debug, Default, Clone)]
struct ScriptedSecretPrompter {
    decisions: VecDeque<SecretDecision>,
}

impl ScriptedSecretPrompter {
    fn new<I>(decisions: I) -> Self
    where
        I: IntoIterator<Item = SecretDecision>,
    {
        Self {
            decisions: decisions.into_iter().collect(),
        }
    }
}

impl SecretPrompter for ScriptedSecretPrompter {
    fn confirm_secret(
        &mut self,
        _candidate: &SecretCandidate,
    ) -> Result<SecretDecision, ImportError> {
        Ok(self.decisions.pop_front().unwrap_or(SecretDecision::Skip))
    }
}

pub(super) fn daemon_cmd(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_zaino-daemon"));
    cmd.env_remove(ENV_HOME)
        .env_remove(ENV_STORE_DIR)
        .env_remove(ENV_CONFIG_DIR)
        .env_remove(ENV_DATA_DIR)
        .env_remove(ENV_MACHINE)
        .env_remove(ENV_ROLE)
        .env_remove(ENV_NATIVE_CONFIG_DIR)
        .env(ENV_HOME, home)
        .env(ENV_CONFIG_DIR, home.join("config"))
        .env(ENV_DATA_DIR, home.join("data"));
    cmd
}

fn write_fixture(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        assert!(
            fs::create_dir_all(parent).is_ok(),
            "create fixture parent dir: {}",
            parent.display()
        );
    }
    assert!(
        fs::write(path, content).is_ok(),
        "write fixture file: {}",
        path.display()
    );
}

#[test]
fn cli_import_migrates_claude_and_agy_fixtures_with_conversions() {
    let tmp = TempDir::new().expect("create temp dir");
    let home = tmp.path();

    // Claude Code fixtures
    write_fixture(
        &home.join(".claude/CLAUDE.md"),
        "<!-- claude-only -->\nUse Claude.\n<!-- /claude-only -->\n\n<!-- orchestrator -->\nDelegate.\n<!-- /orchestrator -->\n",
    );
    write_fixture(
        &home.join(".claude/rules/rust.md"),
        "---\npaths:\n  - \"**/*.rs\"\n---\n\n# Rust\n\nWrite idiomatic Rust.\n",
    );
    write_fixture(
        &home.join(".claude/skills/my-skill/SKILL.md"),
        "---\nname: my-skill\n---\n\nSkill instructions.\n",
    );
    write_fixture(
        &home.join(".claude/skills/my-skill/references/guide.md"),
        "Reference guide.\n",
    );
    write_fixture(
        &home.join(".claude/commands/deploy.md"),
        "---\ndescription: Deploy app\n---\n\nRun deploy.\n",
    );
    write_fixture(
        &home.join(".claude/agents/reviewer.md"),
        "---\ndescription: Code reviewer\n---\n\nReview changes.\n",
    );
    write_fixture(
        &home.join(".claude.json"),
        r#"{
  "mcpServers": {
    "github": {
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-github"],
      "env": {
        "GITHUB_TOKEN": "ghp_fake000000000000"
      }
    }
  }
}"#,
    );
    write_fixture(
        &home.join(".claude/settings.json"),
        r#"{
  "model": "sonnet",
  "env": {
    "OPENAI_API_KEY": "sk-fake-000000000000"
  },
  "permissions": {
    "defaultMode": "auto",
    "allow": ["Bash(git status*)"],
    "ask": ["Bash(git push *)"],
    "deny": ["Read(~/.claude.json)"]
  },
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "Bash|PowerShell",
        "hooks": [
          { "type": "command", "command": "node guard.js", "timeout": 30 },
          { "type": "command", "command": "bash ~/.claude/hooks/sync.sh" }
        ]
      }
    ],
    "SessionEnd": [
      {
        "hooks": [
          { "type": "command", "command": "bash ~/.claude/hooks/push.sh" }
        ]
      }
    ]
  }
}"#,
    );

    // agy fixtures
    write_fixture(
        &home.join(".gemini/config/AGENTS.md"),
        "# Workspace Rules\n\nFollow agy guidelines.\n",
    );
    write_fixture(
        &home.join(".gemini/config/rules/agy-style.md"),
        "---\ntrigger: model_decision\ndescription: Style guide\npaths:\n  - \"**/*.ts\"\n---\n\n# Style\n",
    );
    write_fixture(
        &home.join(".gemini/config/skills/agy-skill/SKILL.md"),
        "---\nname: agy-skill\n---\n\nAgy skill.\n",
    );
    write_fixture(
        &home.join(".gemini/config/mcp_config.json"),
        r#"{
  "mcpServers": {
    "docs": {
      "url": "https://mcp.example.com/sse",
      "type": "sse"
    }
  }
}"#,
    );
    write_fixture(
        &home.join(".gemini/config/hooks.json"),
        r#"{
  "agy-lint": {
    "PostToolUse": [
      {
        "matcher": "write_to_file|replace_file_content|multi_replace_file_content",
        "hooks": [
          { "type": "command", "command": "node post-edit.js" }
        ]
      }
    ]
  },
  "legacy-push": {
    "Stop": [
      { "type": "command", "command": "bash push.sh" }
    ]
  }
}"#,
    );
    write_fixture(
        &home.join(".gemini/config/config.json"),
        r#"{
  "theme": "dark"
}"#,
    );

    let output = daemon_cmd(home)
        .args(["import", "--non-interactive"])
        .output()
        .expect("run zaino-daemon import");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "import failed: {stderr}");

    let store_root = home.join(".zaino");
    let store =
        load_store(&StoreRoot::new(store_root.clone())).expect("imported Store must load cleanly");

    check_converted_rules(&store_root).expect("check converted rules");

    // Skill supporting files copied
    assert!(
        store_root
            .join("skills/my-skill/references/guide.md")
            .is_file()
    );
    assert!(store_root.join("skills/agy-skill/SKILL.md").is_file());

    // Claude commands and agents tagged with harnesses: [claude]
    let deploy_cmd = store
        .markdown
        .commands
        .iter()
        .find(|c| c.name == "deploy")
        .expect("deploy cmd");
    assert_eq!(
        deploy_cmd.doc.routing.harnesses.as_deref(),
        Some(&["claude".to_owned()][..])
    );
    let reviewer_agent = store
        .markdown
        .agents
        .iter()
        .find(|a| a.name == "reviewer")
        .expect("reviewer agent");
    assert_eq!(
        reviewer_agent.doc.routing.harnesses.as_deref(),
        Some(&["claude".to_owned()][..])
    );

    check_imported_secrets(&store_root).expect("check imported secrets");

    // Permissions imported
    let policy = store
        .structured
        .policies
        .iter()
        .find(|p| p.id == "imported")
        .expect("imported policy");
    assert_eq!(policy.mode, PolicyMode::Auto);
    assert_eq!(policy.allow, vec!["Bash(git status*)"]);

    // Legacy sync.sh / push.sh hooks skipped; real hooks imported with abstract tool mapping
    assert_eq!(store.structured.hooks.len(), 2);
    assert!(
        store
            .structured
            .hooks
            .iter()
            .any(|h| h.event == HookEvent::PreToolUse
                && h.matcher == Some(zaino_config::HookMatcher::Tool(HookTool::Shell)))
    );
    assert!(
        store
            .structured
            .hooks
            .iter()
            .any(|h| h.event == HookEvent::PostToolUse
                && h.matcher == Some(zaino_config::HookMatcher::Tool(HookTool::Edit)))
    );
}

#[test]
fn piped_and_non_interactive_stdin_secrets_are_never_written_to_store() {
    let tmp = TempDir::new().expect("create temp dir");
    let home = tmp.path();

    write_fixture(
        &home.join(".claude.json"),
        r#"{
  "mcpServers": {
    "github": {
      "command": "npx",
      "args": ["-y", "server-github"],
      "env": {
        "GITHUB_TOKEN": "ghp_neverwrite000000"
      }
    }
  }
}"#,
    );

    // 1. Piped stdin is not a TTY, so it falls back to non-interactive and ignores "n\n".
    let mut child = daemon_cmd(home)
        .arg("import")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn import");
    {
        let stdin = child.stdin.as_mut().expect("open stdin");
        stdin.write_all(b"n\n").expect("decline secret");
    }
    let out_declined = child.wait_with_output().expect("wait");
    assert!(out_declined.status.success());
    let mcp_declined =
        fs::read_to_string(home.join(".zaino/mcp/github.toml")).expect("read github.toml");
    assert!(!mcp_declined.contains("ghp_neverwrite000000"));
    assert!(!mcp_declined.contains("GITHUB_TOKEN"));

    // 2. Non-interactive flag
    let out_non_int = daemon_cmd(home)
        .args(["import", "--non-interactive"])
        .output()
        .expect("run --non-interactive");
    assert!(out_non_int.status.success());
    let mcp_non_int =
        fs::read_to_string(home.join(".zaino/mcp/github.toml")).expect("read github.toml");
    assert!(!mcp_non_int.contains("ghp_neverwrite000000"));
    assert!(!mcp_non_int.contains("GITHUB_TOKEN"));
}

#[test]
fn single_file_import_cli_and_library_api_work_for_native_files() {
    let tmp = TempDir::new().expect("create temp dir");
    let home = tmp.path();

    let cmd_file = home.join(".claude/commands/solo.md");
    write_fixture(
        &cmd_file,
        "<!-- claude-only -->\nSolo command.\n<!-- /claude-only -->\n",
    );

    let output = daemon_cmd(home)
        .args([
            "import",
            cmd_file.to_str().expect("utf8 path"),
            "--non-interactive",
        ])
        .output()
        .expect("run single-file import");
    assert!(
        output.status.success(),
        "single-file import failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let imported_cmd =
        fs::read_to_string(home.join(".zaino/commands/solo.md")).expect("read solo.md");
    let doc = parse_markdown_document(&imported_cmd).expect("parse solo.md");
    assert_eq!(
        doc.routing.harnesses.as_deref(),
        Some(&["claude".to_owned()][..])
    );
    assert!(doc.body.contains("<!-- harness: claude -->"));

    // Reusable library API (`import_path`) with ScriptedSecretPrompter
    let mcp_file = home.join(".gemini/config/mcp_config.json");
    write_fixture(
        &mcp_file,
        r#"{
  "mcpServers": {
    "remote": {
      "url": "https://api.example.com/mcp",
      "headers": {
        "Authorization": "Bearer secret_token_12345"
      }
    }
  }
}"#,
    );

    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home.to_path_buf()),
        store_dir: Some(home.join(".zaino")),
        config_dir: Some(home.join("config")),
        data_dir: Some(home.join("data")),
        ..PathOverrides::default()
    })
    .expect("resolve paths");

    let mut prompter =
        ScriptedSecretPrompter::new([SecretDecision::ReplaceWithVar("CUSTOM_MCP_AUTH".to_owned())]);
    let report = import_path(&paths, &mcp_file, &mut prompter).expect("library import_path");
    assert_eq!(report.replaced_secrets.len(), 1);

    let remote_toml =
        fs::read_to_string(home.join(".zaino/mcp/remote.toml")).expect("read remote.toml");
    assert!(!remote_toml.contains("secret_token_12345"));
    assert!(remote_toml.contains("Bearer ${CUSTOM_MCP_AUTH}"));
}

#[test]
fn single_file_import_rejects_path_traversal_and_sets_root_harness_tags() {
    let tmp = TempDir::new().expect("create temp dir");
    let home = tmp.path().join("home");
    let outside = tmp.path().join("outside");
    let escaped_file = outside.join("x.md");
    write_fixture(&escaped_file, "# escaped\n");
    // Ensure `.claude/skills/foo` exists so `..` segments can traverse through it.
    fs::create_dir_all(home.join(".claude/skills/foo")).expect("create skill dir");

    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home.clone()),
        store_dir: Some(home.join(".zaino")),
        config_dir: Some(home.join("config")),
        data_dir: Some(home.join("data")),
        ..PathOverrides::default()
    })
    .expect("resolve paths");

    let traversal_path = home.join(".claude/skills/foo/../../../../outside/x.md");
    let mut prompter = ScriptedSecretPrompter::new([]);
    assert!(
        import_path(&paths, &traversal_path, &mut prompter).is_err(),
        "path traversal with .. must be rejected"
    );
    assert!(
        !tmp.path().join("outside_written").exists() && !home.join(".zaino/skills/x.md").exists(),
        "traversal must not write into store or outside"
    );

    // Relative path with `..` must also be rejected.
    assert!(
        import_path(&paths, Path::new("../outside/x.md"), &mut prompter).is_err(),
        "relative path with .. must be rejected"
    );

    // Single-file import of CLAUDE.md and AGENTS.md must set harness tags.
    let native_config_root = home.join(".claude/CLAUDE.md");
    let agy_root = home.join(".gemini/config/AGENTS.md");
    write_fixture(&native_config_root, "# Claude Root\n");
    write_fixture(&agy_root, "# Agy Root\n");

    import_path(&paths, &native_config_root, &mut prompter).expect("import CLAUDE.md");
    import_path(&paths, &agy_root, &mut prompter).expect("import AGENTS.md");

    let claude_doc = parse_markdown_document(
        &fs::read_to_string(home.join(".zaino/rules/claude.md")).expect("read claude.md"),
    )
    .expect("parse claude.md");
    assert_eq!(
        claude_doc.routing.harnesses.as_deref(),
        Some(&["claude".to_owned()][..])
    );

    let agy_doc = parse_markdown_document(
        &fs::read_to_string(home.join(".zaino/rules/agents.md")).expect("read agents.md"),
    )
    .expect("parse agents.md");
    assert_eq!(
        agy_doc.routing.harnesses.as_deref(),
        Some(&["agy".to_owned()][..])
    );
}

#[test]
fn structured_import_preserves_other_harness_settings_handles_collisions_and_normalizes_zeros() {
    let tmp = TempDir::new().expect("create temp dir");
    let home = tmp.path().join("home");
    let store_root = home.join(".zaino");
    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home.clone()),
        store_dir: Some(store_root.clone()),
        config_dir: Some(home.join("config")),
        data_dir: Some(home.join("data")),
        ..PathOverrides::default()
    })
    .expect("resolve paths");

    // 1. Seed settings.toml via agy config.json, then single-file import claude settings.json.
    let agy_config = home.join(".gemini/config/config.json");
    write_fixture(&agy_config, r#"{"theme": "dark"}"#);
    let claude_settings = home.join(".claude/settings.json");
    write_fixture(
        &claude_settings,
        r#"{
  "model": "sonnet",
  "permissions": {
    "defaultMode": "default",
    "allow": ["Bash(git *)", "", "   "]
  },
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "Bash|PowerShell",
        "hooks": [{ "type": "command", "command": "echo check", "timeout": 0 }]
      }
    ]
  }
}"#,
    );
    let mut prompter = ScriptedSecretPrompter::new([]);
    import_path(&paths, &agy_config, &mut prompter).expect("import agy config.json");
    import_path(&paths, &claude_settings, &mut prompter).expect("import claude settings.json");

    let settings_toml =
        fs::read_to_string(store_root.join("settings.toml")).expect("read settings.toml");
    assert!(
        settings_toml.contains("[agy]") && settings_toml.contains("theme = \"dark\""),
        "single-file import of settings.json must preserve existing [agy] section: {settings_toml}"
    );
    assert!(
        settings_toml.contains("[claude]") && settings_toml.contains("model = \"sonnet\""),
        "settings.toml must contain imported [claude] section"
    );

    // 2. Agy hooks with several events under the same hook name must not overwrite each other.
    let agy_hooks = home.join(".gemini/config/hooks.json");
    write_fixture(
        &agy_hooks,
        r#"{
  "audit": {
    "PreToolUse": [{ "command": "echo pre", "timeout": 0 }],
    "PostToolUse": [{ "command": "echo post" }]
  }
}"#,
    );
    import_path(&paths, &agy_hooks, &mut prompter).expect("import agy hooks.json");

    // 3. MCP servers `my.server` and `my/server` must both survive, and single-file import
    // from the other harness with a differing same-named server must not overwrite.
    let claude_mcp = home.join(".claude.json");
    write_fixture(
        &claude_mcp,
        r#"{
  "mcpServers": {
    "my.server": { "command": "npx", "args": ["dot"] },
    "my/server": { "command": "npx", "args": ["slash"] },
    "shared": { "command": "npx", "args": ["claude-ver"] }
  }
}"#,
    );
    let agy_mcp = home.join(".gemini/config/mcp_config.json");
    write_fixture(
        &agy_mcp,
        r#"{
  "mcpServers": {
    "shared": { "command": "npx", "args": ["agy-ver"] }
  }
}"#,
    );
    import_path(&paths, &claude_mcp, &mut prompter).expect("import claude mcp");
    import_path(&paths, &agy_mcp, &mut prompter).expect("import agy mcp");

    // Store must load cleanly (timeout: 0 and empty permissions were normalized/skipped).
    let store =
        load_store(&StoreRoot::new(store_root)).expect("store must load cleanly after imports");

    let audit_hooks: Vec<_> = store
        .structured
        .hooks
        .iter()
        .filter(|h| h.name.starts_with("audit"))
        .collect();
    assert_eq!(
        audit_hooks.len(),
        2,
        "both PreToolUse and PostToolUse audit hooks must be preserved: {:?}",
        audit_hooks.iter().map(|h| &h.name).collect::<Vec<_>>()
    );

    let my_servers: Vec<_> = store
        .structured
        .mcp_servers
        .iter()
        .filter(|m| m.name.starts_with("my-server"))
        .collect();
    assert_eq!(
        my_servers.len(),
        2,
        "my.server and my/server must be disambiguated: {:?}",
        my_servers.iter().map(|m| &m.name).collect::<Vec<_>>()
    );

    let shared_servers: Vec<_> = store
        .structured
        .mcp_servers
        .iter()
        .filter(|m| m.name.starts_with("shared"))
        .collect();
    assert_eq!(
        shared_servers.len(),
        2,
        "differing same-named MCP server from agy must not overwrite claude's: {:?}",
        shared_servers.iter().map(|m| &m.name).collect::<Vec<_>>()
    );
}

#[test]
fn unrelated_import_preserves_each_harness_settings_section() {
    for harness in Harness::ALL {
        let tmp = TempDir::new().expect("create temp dir");
        let home = tmp.path().join("home");
        let store_root = home.join(".zaino");
        let paths = DaemonPaths::resolve(&PathOverrides {
            home_dir: Some(home.clone()),
            store_dir: Some(store_root.clone()),
            config_dir: Some(home.join("config")),
            data_dir: Some(home.join("data")),
            ..PathOverrides::default()
        })
        .expect("resolve paths");

        let section = harness.as_str();
        let settings_path = store_root.join("settings.toml");
        write_fixture(
            &settings_path,
            &format!("[{section}]\nmodel = \"sample-model\"\ntheme = \"dark\"\n"),
        );

        let unrelated = Harness::ALL
            .into_iter()
            .find(|candidate| *candidate != harness)
            .expect("at least two Harness variants");
        let layout = unrelated.import_layout(&home, &paths.native_override_paths());
        write_fixture(&layout.settings.0, r#"{"unrelatedImportKey": "kept"}"#);

        let mut prompter = ScriptedSecretPrompter::new([]);
        import_path(&paths, &layout.settings.0, &mut prompter).expect("unrelated import");

        let raw = fs::read_to_string(&settings_path).expect("read settings.toml");
        let parsed_result = toml::from_str::<toml::Value>(&raw);
        assert!(
            parsed_result.is_ok(),
            "parse settings.toml for [{section}]: {:?}\n{raw}",
            parsed_result.as_ref().err()
        );
        let parsed = parsed_result.expect("validated settings.toml");
        let table = parsed.get(section).and_then(toml::Value::as_table);
        assert!(
            table.is_some(),
            "settings.toml must keep [{section}] section: {raw}"
        );
        let table = table.expect("validated section table");
        assert_eq!(
            table.get("model").and_then(toml::Value::as_str),
            Some("sample-model"),
            "settings.toml must keep [{section}] keys after an unrelated import: {raw}"
        );
        assert_eq!(
            table.get("theme").and_then(toml::Value::as_str),
            Some("dark"),
            "settings.toml must keep [{section}] keys after an unrelated import: {raw}"
        );

        let original = format!(
            "foreign  = 'keep' # custom\n\n[{section}] # original\nmodel  = 'sample-model'\ntheme = 'dark'\n"
        );
        write_fixture(&settings_path, &original);

        import_path(&paths, &layout.settings.0, &mut prompter).expect("import with foreign keys");
        let raw = fs::read_to_string(&settings_path).expect("read settings.toml");
        assert!(raw.contains("unrelatedImportKey"), "{raw}");
        assert!(raw.contains(&original), "{raw}");
        write_fixture(&layout.settings.0, "{invalid");
        assert!(import_path(&paths, &layout.settings.0, &mut prompter).is_err());
        assert_eq!(
            fs::read_to_string(&settings_path).expect("unchanged settings"),
            raw
        );
    }
}

#[test]
fn terminal_secret_prompter_accepts_custom_var_name_without_exposing_raw_secret() {
    let mut input = std::io::Cursor::new(b"CUSTOM_TOKEN_VAR\n");
    let mut err_buf = Vec::new();
    let mut prompter = TerminalSecretPrompter::new(&mut input, &mut err_buf);

    let candidate = SecretCandidate {
        source_path: std::path::PathBuf::from("/home/user/.claude.json"),
        field_path: "mcpServers.github.env.GITHUB_TOKEN".to_owned(),
        suggested_var: "GITHUB_TOKEN".to_owned(),
        redacted_preview: zaino_config::redact_secret_preview("ghp_fake_never_print_raw_secret"),
    };
    let decision = prompter
        .confirm_secret(&candidate)
        .expect("confirm custom var name");
    assert_eq!(
        decision,
        SecretDecision::ReplaceWithVar("CUSTOM_TOKEN_VAR".to_owned())
    );

    let stderr_text = String::from_utf8(err_buf).expect("utf8 prompt output");
    assert!(stderr_text.contains("GITHUB_TOKEN"));
    assert!(!stderr_text.contains("ghp_fake_never_print_raw_secret"));
}

#[test]
fn lenient_frontmatter_imports_open_source_skill_with_valid_store_yaml() {
    let tmp = TempDir::new().expect("create temp dir");
    let home = tmp.path().join("home");
    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home.clone()),
        store_dir: Some(home.join(".zaino")),
        config_dir: Some(home.join("config")),
        data_dir: Some(home.join("data")),
        ..PathOverrides::default()
    })
    .expect("resolve paths");

    let description = "Prepare a repo for public launch: write or update the README, check history for secrets, offer missing community files, and set the About box.";
    let skill_file = home.join(".claude/skills/open-source/SKILL.md");
    write_fixture(
        &skill_file,
        &format!(
            "---\nname: open-source\ndescription: {description}\ndisable-model-invocation: true\n---\n\nBody.\n"
        ),
    );

    let mut prompter = ScriptedSecretPrompter::new([]);
    import_path(&paths, &skill_file, &mut prompter).expect("import open-source SKILL.md");

    let imported = fs::read_to_string(home.join(".zaino/skills/open-source/SKILL.md"))
        .expect("read imported SKILL.md");
    let yaml = imported
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .map(|(frontmatter, _)| frontmatter)
        .expect("Store skill must have frontmatter");
    let parsed: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(yaml).expect("Store frontmatter must be valid YAML");
    assert_eq!(
        parsed
            .get("description")
            .and_then(serde_yaml_ng::Value::as_str),
        Some(description)
    );
    assert_eq!(
        parsed
            .get("disable-model-invocation")
            .and_then(serde_yaml_ng::Value::as_bool),
        Some(true)
    );
}

#[test]
fn empty_native_json_configs_import_as_no_entries_with_exit_zero() {
    let tmp = TempDir::new().expect("create temp dir");
    let home = tmp.path();

    write_fixture(&home.join(".claude.json"), "");
    write_fixture(&home.join(".claude/settings.json"), "");
    write_fixture(&home.join(".gemini/config/mcp_config.json"), "  \n\t\n");
    write_fixture(&home.join(".gemini/config/hooks.json"), "");
    write_fixture(&home.join(".gemini/config/config.json"), "");

    let output = daemon_cmd(home)
        .args(["import", "--non-interactive"])
        .output()
        .expect("run import");
    assert!(
        output.status.success(),
        "empty native JSON configs must not fail import: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let store = load_store(&StoreRoot::new(home.join(".zaino"))).expect("load Store");
    assert!(
        store.structured.mcp_servers.is_empty(),
        "empty native JSON must yield no MCP servers"
    );
    let mcp_entries = fs::read_dir(home.join(".zaino/mcp"))
        .expect("read Store MCP dir")
        .count();
    assert_eq!(
        mcp_entries, 0,
        "empty native JSON must not create Store MCP files"
    );
}

#[test]
fn import_error_for_invalid_frontmatter_names_source_path() {
    let tmp = TempDir::new().expect("create temp dir");
    let home = tmp.path().join("home");
    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home.clone()),
        store_dir: Some(home.join(".zaino")),
        config_dir: Some(home.join("config")),
        data_dir: Some(home.join("data")),
        ..PathOverrides::default()
    })
    .expect("resolve paths");

    let skill_file = home.join(".claude/skills/broken/SKILL.md");
    write_fixture(&skill_file, "---\nharnesses: [unclosed\n---\n\nBody.\n");

    let mut prompter = ScriptedSecretPrompter::new([]);
    let err = import_path(&paths, &skill_file, &mut prompter)
        .expect_err("invalid frontmatter must fail the import");
    let message = err.to_string();
    let canonical = fs::canonicalize(&skill_file).expect("canonical source path");
    assert!(
        message.contains(&canonical.display().to_string()),
        "frontmatter parse error must name the file path: {message}"
    );
    assert!(
        matches!(err, ImportError::Markdown { .. }),
        "unexpected error variant: {err}"
    );
}

#[test]
fn import_error_for_invalid_json_names_source_path() {
    let tmp = TempDir::new().expect("create temp dir");
    let home = tmp.path().join("home");
    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home.clone()),
        store_dir: Some(home.join(".zaino")),
        config_dir: Some(home.join("config")),
        data_dir: Some(home.join("data")),
        ..PathOverrides::default()
    })
    .expect("resolve paths");

    let mcp_file = home.join(".gemini/config/mcp_config.json");
    write_fixture(&mcp_file, "{ not json");

    let mut prompter = ScriptedSecretPrompter::new([]);
    let err = import_path(&paths, &mcp_file, &mut prompter)
        .expect_err("invalid JSON must fail the import");
    let message = err.to_string();
    let canonical = fs::canonicalize(&mcp_file).expect("canonical source path");
    assert!(
        message.contains(&canonical.display().to_string()),
        "JSON parse error must name the file path: {message}"
    );
    assert!(
        matches!(err, ImportError::ParseJson { .. }),
        "unexpected error variant: {err}"
    );
}

#[test]
fn single_file_import_rejects_non_md_unsupported_path() {
    let tmp = TempDir::new().expect("create temp dir");
    let home = tmp.path().join("home");
    let notes = home.join("notes.txt");
    write_fixture(&notes, "not a markdown file\n");

    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home.clone()),
        store_dir: Some(home.join(".zaino")),
        config_dir: Some(home.join("config")),
        data_dir: Some(home.join("data")),
        ..PathOverrides::default()
    })
    .expect("resolve paths");

    let mut prompter = ScriptedSecretPrompter::new([]);
    let err = import_path(&paths, &notes, &mut prompter)
        .expect_err("non-.md file outside native locations must fail");
    assert!(
        matches!(err, ImportError::UnsupportedSingleFile { .. }),
        "unexpected error variant: {err}"
    );
}

#[test]
fn missing_default_mode_imports_as_claude_default_mode() {
    let tmp = TempDir::new().expect("create temp dir");
    let home = tmp.path();
    let settings = home.join(".claude/settings.json");
    write_fixture(
        &settings,
        r#"{"permissions":{"allow":["Bash(git status*)"]}}"#,
    );

    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home.to_path_buf()),
        store_dir: Some(home.join(".zaino")),
        config_dir: Some(home.join("config")),
        data_dir: Some(home.join("data")),
        ..PathOverrides::default()
    })
    .expect("resolve paths");

    let mut prompter = ScriptedSecretPrompter::new([]);
    let report = import_path(&paths, &settings, &mut prompter).expect("import settings.json");
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);

    let store = load_store(&StoreRoot::new(home.join(".zaino"))).expect("load store");
    let policy = store
        .structured
        .policies
        .iter()
        .find(|p| p.id == "imported")
        .expect("imported policy");
    assert_eq!(policy.mode, PolicyMode::Default);
}

#[test]
fn unknown_default_mode_warns_and_falls_back_to_default_mode() {
    let tmp = TempDir::new().expect("create temp dir");
    let home = tmp.path();
    let settings = home.join(".claude/settings.json");
    write_fixture(
        &settings,
        r#"{"permissions":{"defaultMode":"bypassPermissions"}}"#,
    );

    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home.to_path_buf()),
        store_dir: Some(home.join(".zaino")),
        config_dir: Some(home.join("config")),
        data_dir: Some(home.join("data")),
        ..PathOverrides::default()
    })
    .expect("resolve paths");

    let mut prompter = ScriptedSecretPrompter::new([]);
    let report = import_path(&paths, &settings, &mut prompter).expect("import settings.json");
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("bypassPermissions")),
        "warning must name the unknown mode: {:?}",
        report.warnings
    );

    let store = load_store(&StoreRoot::new(home.join(".zaino"))).expect("load store");
    let policy = store
        .structured
        .policies
        .iter()
        .find(|p| p.id == "imported")
        .expect("imported policy");
    assert_eq!(policy.mode, PolicyMode::Default);
}

#[test]
fn import_then_generate_round_trips_native_permission_mode() {
    let tmp = TempDir::new().expect("create temp dir");
    let home = tmp.path();
    let settings = home.join(".claude/settings.json");
    write_fixture(
        &settings,
        r#"{"permissions":{"defaultMode":"acceptEdits"}}"#,
    );

    let init_out = daemon_cmd(home)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(
        init_out.status.success(),
        "{}",
        String::from_utf8_lossy(&init_out.stderr)
    );

    let import_out = daemon_cmd(home)
        .args([
            "import",
            settings.to_str().expect("utf8 path"),
            "--non-interactive",
        ])
        .output()
        .expect("run import");
    assert!(
        import_out.status.success(),
        "{}",
        String::from_utf8_lossy(&import_out.stderr)
    );

    let generate_out = daemon_cmd(home)
        .arg("generate")
        .output()
        .expect("run generate");
    assert!(
        generate_out.status.success(),
        "{}",
        String::from_utf8_lossy(&generate_out.stderr)
    );

    let generated: Value =
        serde_json::from_str(&fs::read_to_string(&settings).expect("read generated settings.json"))
            .expect("parse generated settings.json");
    assert_eq!(
        generated["permissions"]["defaultMode"],
        json!("acceptEdits")
    );
}

// On Windows the `directories` crate ignores `HOME` (Known Folder API), so `ZAINO_HOME`-free
// sandboxing via `HOME` is only isolated on Unix.
#[cfg(unix)]
#[test]
fn import_honors_claude_config_dir_without_zaino_home() {
    let tmp = TempDir::new().expect("create temp dir");
    let home = tmp.path().join("home");
    let cc = tmp.path().join("cc");
    fs::create_dir_all(&home).expect("create home");

    write_fixture(&cc.join("CLAUDE.md"), "# Root rule\n");
    write_fixture(&cc.join("rules/topic.md"), "# Topic rule\n");
    write_fixture(
        &cc.join("skills/my-skill/SKILL.md"),
        "---\nname: my-skill\ndescription: Skill desc\n---\nBody.\n",
    );
    write_fixture(&cc.join("commands/ship.md"), "# Ship command\n");
    write_fixture(&cc.join("agents/reviewer.md"), "# Reviewer agent\n");
    write_fixture(&cc.join("settings.json"), r#"{"theme":"dark"}"#);
    write_fixture(
        &cc.join(".claude.json"),
        r#"{"mcpServers":{"context7":{"command":"npx","args":["-y","@upstash/context7-mcp"]}}}"#,
    );

    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_zaino-daemon"))
            .env_remove(ENV_HOME)
            .env_remove(ENV_STORE_DIR)
            .env_remove(ENV_CONFIG_DIR)
            .env_remove(ENV_DATA_DIR)
            .env_remove(ENV_MACHINE)
            .env_remove(ENV_ROLE)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_DATA_HOME")
            .env("HOME", &home)
            .env(ENV_NATIVE_CONFIG_DIR, &cc)
            .args(args)
            .output()
            .expect("run zaino-daemon")
    };

    let init_out = run(&["init", "--machine", "workstation"]);
    assert!(
        init_out.status.success(),
        "{}",
        String::from_utf8_lossy(&init_out.stderr)
    );

    let import_out = run(&["import", "--non-interactive"]);
    assert!(
        import_out.status.success(),
        "{}",
        String::from_utf8_lossy(&import_out.stderr)
    );

    let store = home.join(".zaino");
    assert!(store.join("rules/claude.md").is_file());
    assert!(store.join("rules/topic.md").is_file());
    assert!(store.join("skills/my-skill/SKILL.md").is_file());
    assert!(store.join("commands/ship.md").is_file());
    assert!(store.join("agents/reviewer.md").is_file());
    assert!(store.join("settings.toml").is_file());
    assert!(store.join("mcp/context7.toml").is_file());
}

#[test]
fn agy_variant_import_sets_native_name_and_generate_overwrites_without_unmanaged_leftover() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let cc = tmp.path().join("cc");
    let store = tmp.path().join("store");
    let config_dir = tmp.path().join("config");
    let data_dir = tmp.path().join("data");
    fs::create_dir_all(&home).expect("mkdir home");
    fs::create_dir_all(&config_dir).expect("mkdir config");
    fs::create_dir_all(&data_dir).expect("mkdir data");

    // Different Claude and agy topic rules with the same name.
    write_fixture(&cc.join("rules/coding-style.md"), "# Claude coding style\n");
    write_fixture(
        &home.join(".gemini/config/rules/coding-style.md"),
        "---\ntrigger: always_on\n---\n\n# Agy coding style\n",
    );

    // Different Claude and agy skill directories with the same name.
    write_fixture(
        &cc.join("skills/paseo-advisor/SKILL.md"),
        "---\nname: paseo-advisor\ndescription: Claude advisor\n---\n\n# Claude Advisor\n",
    );
    write_fixture(
        &home.join(".gemini/config/skills/paseo-advisor/SKILL.md"),
        "---\nname: paseo-advisor\ndescription: Agy advisor\n---\n\n# Agy Advisor\n",
    );
    write_fixture(
        &home.join(".gemini/config/skills/paseo-advisor/references/guide.md"),
        "Agy guide\n",
    );

    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home.clone()),
        workspace_root: None,
        native_config_dir: Some(cc.clone()),
        store_dir: Some(store.clone()),
        config_dir: Some(config_dir),
        data_dir: Some(data_dir),
    })
    .expect("resolve paths");
    zaino_config::init_store(paths.store_root()).expect("init store");

    let mut prompter = ScriptedSecretPrompter::new(Vec::new());
    run_import(&paths, &mut prompter).expect("import");

    check_variant_metadata(&store).expect("check variant metadata");

    // Generate with --overwrite writes native paths without -agy suffix.
    let machine = zaino_config::MachineName::new("workstation").expect("machine");
    let native_agy_rule = home.join(".gemini/config/rules/coding-style.md");
    let native_agy_skill = home.join(".gemini/config/skills/paseo-advisor/SKILL.md");
    run_generate_with_options(
        &paths,
        &machine,
        &GenerateOptions {
            overwrite: vec![
                native_agy_rule.clone(),
                native_agy_skill.clone(),
                home.join(".gemini/config/skills/paseo-advisor/references/guide.md"),
                cc.join("rules/coding-style.md"),
                cc.join("skills/paseo-advisor/SKILL.md"),
            ],
            role: None,
        },
    )
    .expect("generate --overwrite");

    check_variant_native_files(&home, &native_agy_rule, &native_agy_skill)
        .expect("check variant native files");

    // Effective config (status --harness agy) lists each skill once (no Unmanaged leftover).
    let report = evaluate_effective_config(
        &paths,
        &machine,
        &EffectiveConfigRequest {
            dir: tmp.path(),
            harness: Harness::Agy,
            role: None,
            machine_role: None,
            probe_project_mcp: false,
        },
        &NoopMcpProber,
    )
    .expect("effective_config agy");

    let all_rows: Vec<_> = report
        .at_start_rows
        .iter()
        .chain(report.on_demand_rows.iter())
        .collect();
    assert!(
        !all_rows
            .iter()
            .any(|row| matches!(row.source, ItemSource::Unmanaged)),
        "no Unmanaged leftovers expected after generate --overwrite: {all_rows:?}"
    );
    let skill_at_start: Vec<_> = report
        .at_start_rows
        .iter()
        .filter(|row| row.category == ConfigCategory::Skills && row.timing == LoadTiming::AtStart)
        .collect();
    assert_eq!(skill_at_start.len(), 1, "skill should be listed once");
    assert_eq!(skill_at_start[0].name, "paseo-advisor");
    assert_eq!(
        Path::new(&skill_at_start[0].path),
        native_agy_skill.as_path()
    );
    assert!(matches!(
        &skill_at_start[0].source,
        ItemSource::Zaino {
            store_path,
            drifted: false,
            ..
        } if store_path == "skills/paseo-advisor-agy/SKILL.md"
    ));

    let rule_rows: Vec<_> = report
        .at_start_rows
        .iter()
        .filter(|row| row.category == ConfigCategory::Rules)
        .collect();
    assert_eq!(rule_rows.len(), 1);
    assert_eq!(rule_rows[0].name, "coding-style.md");
    assert_eq!(Path::new(&rule_rows[0].path), native_agy_rule.as_path());
}

#[test]
fn single_file_cli_import_routes_agy_variant_to_the_disambiguated_store_entry() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).expect("mkdir home");

    write_fixture(
        &home.join(".claude/rules/coding-style.md"),
        "# Claude style\n",
    );
    write_fixture(
        &home.join(".gemini/config/rules/coding-style.md"),
        "---\ntrigger: always_on\n---\n\n# Agy style\n",
    );
    write_fixture(
        &home.join(".claude/skills/paseo-advisor/SKILL.md"),
        "---\nname: paseo-advisor\ndescription: Claude advisor\n---\n\n# Claude Advisor\n",
    );
    write_fixture(
        &home.join(".gemini/config/skills/paseo-advisor/SKILL.md"),
        "---\nname: paseo-advisor\ndescription: Agy advisor\n---\n\n# Agy Advisor\n",
    );
    write_fixture(
        &home.join(".gemini/config/skills/paseo-advisor/references/guide.md"),
        "Agy guide\n",
    );

    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home.clone()),
        store_dir: Some(home.join(".zaino")),
        config_dir: Some(home.join("config")),
        data_dir: Some(home.join("data")),
        ..PathOverrides::default()
    })
    .expect("resolve paths");

    let mut prompter = ScriptedSecretPrompter::new([]);
    run_import(&paths, &mut prompter).expect("seed store from full import");

    let store = home.join(".zaino");
    let claude_rule_before =
        fs::read_to_string(store.join("rules/coding-style.md")).expect("read claude rule before");
    let claude_skill_before = fs::read_to_string(store.join("skills/paseo-advisor/SKILL.md"))
        .expect("read claude skill before");

    // Change only the native agy files, then import each one by path.
    write_fixture(
        &home.join(".gemini/config/rules/coding-style.md"),
        "---\ntrigger: always_on\n---\n\n# Updated Agy style\n",
    );
    write_fixture(
        &home.join(".gemini/config/skills/paseo-advisor/SKILL.md"),
        "---\nname: paseo-advisor\ndescription: Updated Agy advisor\n---\n\n# Updated Agy Advisor\n",
    );
    write_fixture(
        &home.join(".gemini/config/skills/paseo-advisor/references/guide.md"),
        "Updated Agy guide\n",
    );

    for native in [
        home.join(".gemini/config/rules/coding-style.md"),
        home.join(".gemini/config/skills/paseo-advisor/SKILL.md"),
        home.join(".gemini/config/skills/paseo-advisor/references/guide.md"),
    ] {
        let output = daemon_cmd(&home)
            .args([
                "import",
                native.to_str().expect("utf8 path"),
                "--non-interactive",
            ])
            .output()
            .expect("run single-file import");
        assert!(
            output.status.success(),
            "single-file import of {} failed: {}",
            native.display(),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let agy_rule =
        fs::read_to_string(store.join("rules/coding-style-agy.md")).expect("read agy rule after");
    assert!(agy_rule.contains("Updated Agy style"));
    let agy_rule_doc = parse_markdown_document(&agy_rule).expect("parse agy rule");
    assert_eq!(
        agy_rule_doc
            .frontmatter
            .get_native_name()
            .expect("native_name")
            .as_deref(),
        Some("coding-style")
    );
    assert_eq!(
        agy_rule_doc.routing.harnesses.as_deref(),
        Some(&["agy".to_owned()][..])
    );
    assert_eq!(
        fs::read_to_string(store.join("rules/coding-style.md")).expect("read claude rule after"),
        claude_rule_before,
        "single-file agy import must not touch the Claude rule"
    );

    let agy_skill = fs::read_to_string(store.join("skills/paseo-advisor-agy/SKILL.md"))
        .expect("read agy skill after");
    assert!(agy_skill.contains("Updated Agy Advisor"));
    let agy_skill_doc = parse_markdown_document(&agy_skill).expect("parse agy skill");
    assert_eq!(
        agy_skill_doc
            .frontmatter
            .get_native_name()
            .expect("native_name")
            .as_deref(),
        Some("paseo-advisor")
    );
    assert_eq!(
        fs::read_to_string(store.join("skills/paseo-advisor/SKILL.md"))
            .expect("read claude skill after"),
        claude_skill_before,
        "single-file agy import must not touch the Claude skill"
    );
    assert_eq!(
        fs::read_to_string(store.join("skills/paseo-advisor-agy/references/guide.md"))
            .expect("read agy support file after"),
        "Updated Agy guide\n"
    );

    load_store(paths.store_root()).expect("store still loads after single-file imports");
}

#[test]
fn single_file_import_prefers_the_manifest_store_source_for_a_variant() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let cc = tmp.path().join("cc");
    let store = tmp.path().join("store");
    fs::create_dir_all(&home).expect("mkdir home");

    write_fixture(&cc.join("rules/coding-style.md"), "# Claude style\n");
    write_fixture(
        &home.join(".gemini/config/rules/coding-style.md"),
        "---\ntrigger: always_on\n---\n\n# Agy style\n",
    );

    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home.clone()),
        workspace_root: None,
        native_config_dir: Some(cc.clone()),
        store_dir: Some(store.clone()),
        config_dir: Some(tmp.path().join("config")),
        data_dir: Some(tmp.path().join("data")),
    })
    .expect("resolve paths");
    let machine = zaino_config::MachineName::new("workstation").expect("machine");

    let mut prompter = ScriptedSecretPrompter::new([]);
    run_import(&paths, &mut prompter).expect("seed store from full import");
    run_generate_with_options(
        &paths,
        &machine,
        &GenerateOptions {
            overwrite: vec![
                home.join(".gemini/config/rules/coding-style.md"),
                cc.join("rules/coding-style.md"),
            ],
            role: None,
        },
    )
    .expect("generate");

    // Drop `native_name` so only the manifest can route the native path back to the variant.
    let variant_path = store.join("rules/coding-style-agy.md");
    let variant = fs::read_to_string(&variant_path).expect("read variant");
    assert!(variant.contains("native_name: coding-style"));
    let variant_without_native_name = variant
        .lines()
        .filter(|line| !line.starts_with("native_name:"))
        .collect::<Vec<_>>()
        .join("\n");
    write_fixture(&variant_path, &format!("{variant_without_native_name}\n"));

    let claude_before =
        fs::read_to_string(store.join("rules/coding-style.md")).expect("read claude rule before");
    let native_agy = home.join(".gemini/config/rules/coding-style.md");
    write_fixture(
        &native_agy,
        "---\ntrigger: always_on\n---\n\n# Updated Agy style\n",
    );

    import_path(&paths, &native_agy, &mut prompter).expect("single-file import");

    let agy_after =
        fs::read_to_string(&variant_path).expect("read variant after single-file import");
    assert!(agy_after.contains("Updated Agy style"));
    assert_eq!(
        fs::read_to_string(store.join("rules/coding-style.md")).expect("read claude rule after"),
        claude_before,
        "manifest-routed agy import must not touch the Claude rule"
    );
    let agy_doc = parse_markdown_document(&agy_after).expect("parse variant");
    assert_eq!(
        agy_doc
            .frontmatter
            .get_native_name()
            .expect("native_name")
            .as_deref(),
        Some("coding-style")
    );
    load_store(paths.store_root()).expect("store still loads");
}

#[test]
fn reimporting_a_generated_skill_support_file_updates_the_existing_store_file() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let cc = tmp.path().join("cc");
    let store = tmp.path().join("store");
    let config_dir = tmp.path().join("config");
    let data_dir = tmp.path().join("data");
    fs::create_dir_all(&home).expect("mkdir home");
    fs::create_dir_all(&config_dir).expect("mkdir config");
    fs::create_dir_all(&data_dir).expect("mkdir data");

    let native_skill = cc.join("skills/foo/SKILL.md");
    let native_support = cc.join("skills/foo/scripts/run.sh");
    write_fixture(&native_skill, "---\nname: foo\n---\n\n# Foo\n");
    write_fixture(&native_support, "#!/bin/sh\necho original\n");

    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home.clone()),
        workspace_root: None,
        native_config_dir: Some(cc.clone()),
        store_dir: Some(store.clone()),
        config_dir: Some(config_dir),
        data_dir: Some(data_dir),
    })
    .expect("resolve paths");
    zaino_config::init_store(paths.store_root()).expect("init store");

    let mut prompter = ScriptedSecretPrompter::new([]);
    run_import(&paths, &mut prompter).expect("seed store");
    let machine = zaino_config::MachineName::new("workstation").expect("machine");
    run_generate_with_options(
        &paths,
        &machine,
        &GenerateOptions {
            overwrite: vec![native_skill.clone(), native_support.clone()],
            role: None,
        },
    )
    .expect("generate");

    write_fixture(&native_support, "#!/bin/sh\necho updated\n");
    import_path(&paths, &native_support, &mut prompter).expect("re-import support file");

    assert_eq!(
        fs::read_to_string(store.join("skills/foo/scripts/run.sh")).expect("read Store support"),
        "#!/bin/sh\necho updated\n",
        "re-import must update the Store support file in place"
    );
    assert!(
        !store.join("skills/foo/scripts/scripts/run.sh").exists(),
        "re-import must not append the relative path twice"
    );
    load_store(paths.store_root()).expect("store still loads");
}

#[test]
fn stale_manifest_does_not_override_the_store_variant_on_single_file_import() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let cc = tmp.path().join("cc");
    let store = tmp.path().join("store");
    fs::create_dir_all(&home).expect("mkdir home");

    write_fixture(&cc.join("rules/coding-style.md"), "# Shared style\n");

    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home.clone()),
        workspace_root: None,
        native_config_dir: Some(cc.clone()),
        store_dir: Some(store.clone()),
        config_dir: Some(tmp.path().join("config")),
        data_dir: Some(tmp.path().join("data")),
    })
    .expect("resolve paths");
    zaino_config::init_store(paths.store_root()).expect("init store");

    let mut prompter = ScriptedSecretPrompter::new([]);
    run_import(&paths, &mut prompter).expect("seed shared rule");
    let machine = zaino_config::MachineName::new("workstation").expect("machine");
    let native_claude = cc.join("rules/coding-style.md");
    let native_agy = home.join(".gemini/config/rules/coding-style.md");
    run_generate_with_options(
        &paths,
        &machine,
        &GenerateOptions {
            overwrite: vec![native_claude.clone(), native_agy.clone()],
            role: None,
        },
    )
    .expect("generate");

    // The native files now differ, so a full import splits the shared rule.
    write_fixture(
        &native_agy,
        "---\ntrigger: always_on\n---\n\n# Agy differs\n",
    );
    run_import_with_options(&paths, true, &mut prompter).expect("split shared rule");

    let claude_path = store.join("rules/coding-style.md");
    let agy_path = store.join("rules/coding-style-agy.md");
    let claude_before = fs::read_to_string(&claude_path).expect("read Claude rule before");
    let claude_before_doc =
        parse_markdown_document(&claude_before).expect("parse Claude rule before");
    assert_eq!(
        claude_before_doc.routing.harnesses.as_deref(),
        Some(&["claude".to_owned()][..]),
        "full import must tag the Claude side: {claude_before}"
    );

    write_fixture(
        &native_agy,
        "---\ntrigger: always_on\n---\n\n# Updated through stale manifest\n",
    );
    import_path(&paths, &native_agy, &mut prompter).expect("single-file agy import");

    let agy_after = fs::read_to_string(&agy_path).expect("read agy rule after");
    assert!(agy_after.contains("Updated through stale manifest"));
    assert_eq!(
        fs::read_to_string(&claude_path).expect("read Claude rule after"),
        claude_before,
        "a stale manifest source must not overwrite the Claude rule"
    );
    load_store(paths.store_root()).expect("store still loads");
}

#[test]
fn single_file_import_creates_variants_instead_of_overwriting_other_harness_items() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let store = tmp.path().join("store");
    fs::create_dir_all(&home).expect("mkdir home");

    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home.clone()),
        store_dir: Some(store.clone()),
        config_dir: Some(tmp.path().join("config")),
        data_dir: Some(tmp.path().join("data")),
        ..PathOverrides::default()
    })
    .expect("resolve paths");
    zaino_config::init_store(paths.store_root()).expect("init store");

    let claude_rule = store.join("rules/shared.md");
    let claude_skill = store.join("skills/shared/SKILL.md");
    write_fixture(
        &claude_rule,
        "---\nharnesses: [claude]\n---\n\n# Claude rule\n",
    );
    write_fixture(
        &claude_skill,
        "---\nname: shared\nharnesses: [claude]\n---\n\n# Claude skill\n",
    );
    let claude_rule_before = fs::read_to_string(&claude_rule).expect("read Claude rule");
    let claude_skill_before = fs::read_to_string(&claude_skill).expect("read Claude skill");

    let native_rule = home.join(".gemini/config/rules/shared.md");
    let native_skill = home.join(".gemini/config/skills/shared/SKILL.md");
    write_fixture(&native_rule, "---\ntrigger: always_on\n---\n\n# Agy rule\n");
    write_fixture(
        &native_skill,
        "---\nname: shared\ndescription: Agy skill\n---\n\n# Agy skill\n",
    );

    let mut prompter = ScriptedSecretPrompter::new([]);
    import_path(&paths, &native_rule, &mut prompter).expect("import agy rule");
    import_path(&paths, &native_skill, &mut prompter).expect("import agy skill");

    assert_eq!(
        fs::read_to_string(&claude_rule).expect("read Claude rule after"),
        claude_rule_before,
        "agy single-file import must not overwrite the Claude-only rule"
    );
    let agy_rule_raw =
        fs::read_to_string(store.join("rules/shared-agy.md")).expect("read agy rule variant");
    let agy_rule = parse_markdown_document(&agy_rule_raw).expect("parse agy rule variant");
    assert!(agy_rule.body.contains("Agy rule"));
    assert_eq!(
        agy_rule.routing.harnesses.as_deref(),
        Some(&["agy".to_owned()][..])
    );
    assert_eq!(
        agy_rule
            .frontmatter
            .get_native_name()
            .expect("native_name")
            .as_deref(),
        Some("shared")
    );

    assert_eq!(
        fs::read_to_string(&claude_skill).expect("read Claude skill after"),
        claude_skill_before,
        "agy single-file import must not overwrite the Claude-only skill"
    );
    let agy_skill_raw = fs::read_to_string(store.join("skills/shared-agy/SKILL.md"))
        .expect("read agy skill variant");
    let agy_skill = parse_markdown_document(&agy_skill_raw).expect("parse agy skill variant");
    assert!(agy_skill.body.contains("Agy skill"));
    assert_eq!(
        agy_skill.routing.harnesses.as_deref(),
        Some(&["agy".to_owned()][..])
    );
    assert_eq!(
        agy_skill
            .frontmatter
            .get_native_name()
            .expect("native_name")
            .as_deref(),
        Some("shared")
    );
    load_store(paths.store_root()).expect("store still loads");
}

#[test]
fn single_file_reimport_keeps_an_existing_item_without_a_harness_tag() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let store = tmp.path().join("store");
    fs::create_dir_all(&home).expect("mkdir home");

    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home.clone()),
        store_dir: Some(store.clone()),
        config_dir: Some(tmp.path().join("config")),
        data_dir: Some(tmp.path().join("data")),
        ..PathOverrides::default()
    })
    .expect("resolve paths");
    zaino_config::init_store(paths.store_root()).expect("init store");

    let store_rule = store.join("rules/style-shared.md");
    write_fixture(
        &store_rule,
        "---\nnative_name: style\n---\n\n# Shared style\n",
    );

    let machine = zaino_config::MachineName::new("workstation").expect("machine");
    let claude_native = home.join(".claude/rules/style.md");
    let agy_native = home.join(".gemini/config/rules/style.md");
    let mut prompter = ScriptedSecretPrompter::new([]);
    run_generate_with_options(
        &paths,
        &machine,
        &GenerateOptions {
            overwrite: vec![claude_native.clone(), agy_native.clone()],
            role: None,
        },
    )
    .expect("initial generate");

    write_fixture(
        &agy_native,
        "---\ntrigger: always_on\n---\n\n# Updated style\n",
    );
    import_path(&paths, &agy_native, &mut prompter).expect("single-file import");

    let rule_raw = fs::read_to_string(&store_rule).expect("read Store rule");
    let rule = parse_markdown_document(&rule_raw).expect("parse Store rule");
    assert!(rule.body.contains("Updated style"));
    assert_eq!(
        rule.routing.harnesses, None,
        "re-import must keep the existing item's absent harnesses: {rule_raw}"
    );
    assert_eq!(
        rule.frontmatter
            .get_native_name()
            .expect("native_name")
            .as_deref(),
        Some("style")
    );

    run_generate_with_options(
        &paths,
        &machine,
        &GenerateOptions {
            overwrite: vec![claude_native.clone(), agy_native.clone()],
            role: None,
        },
    )
    .expect("regenerate");

    assert!(
        claude_native.is_file(),
        "generate must still write the Claude rule"
    );
    assert!(
        agy_native.is_file(),
        "generate must still write the agy rule"
    );
    assert!(
        fs::read_to_string(&claude_native)
            .expect("read Claude rule")
            .contains("Updated style")
    );
    assert!(
        fs::read_to_string(&agy_native)
            .expect("read agy rule")
            .contains("Updated style")
    );
    load_store(paths.store_root()).expect("store still loads");
}

#[test]
fn single_file_reimport_preserves_existing_roles_and_machines() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let store = tmp.path().join("store");
    fs::create_dir_all(&home).expect("mkdir home");

    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home.clone()),
        store_dir: Some(store.clone()),
        config_dir: Some(tmp.path().join("config")),
        data_dir: Some(tmp.path().join("data")),
        ..PathOverrides::default()
    })
    .expect("resolve paths");
    zaino_config::init_store(paths.store_root()).expect("init store");

    write_fixture(
        &store.join("rules/shared.md"),
        "---\nharnesses: [claude]\n---\n\n# Claude rule\n",
    );
    write_fixture(
        &store.join("rules/shared-agy.md"),
        "---\nharnesses: [agy]\nroles: [ops]\nmachines: [workstation]\nnative_name: shared\n---\n\n# Old agy rule\n",
    );
    write_fixture(
        &store.join("skills/shared/SKILL.md"),
        "---\nname: shared\nharnesses: [claude]\n---\n\n# Claude skill\n",
    );
    write_fixture(
        &store.join("skills/shared-agy/SKILL.md"),
        "---\nname: shared\nharnesses: [agy]\nroles: [ops]\nmachines: [workstation]\nnative_name: shared\n---\n\n# Old agy skill\n",
    );

    let native_rule = home.join(".gemini/config/rules/shared.md");
    let native_skill = home.join(".gemini/config/skills/shared/SKILL.md");
    write_fixture(
        &native_rule,
        "---\ntrigger: always_on\n---\n\n# Updated agy rule\n",
    );
    write_fixture(
        &native_skill,
        "---\nname: shared\ndescription: Updated agy skill\n---\n\n# Updated agy skill\n",
    );

    let mut prompter = ScriptedSecretPrompter::new([]);
    import_path(&paths, &native_rule, &mut prompter).expect("re-import agy rule");
    import_path(&paths, &native_skill, &mut prompter).expect("re-import agy skill");

    let rule_raw = fs::read_to_string(store.join("rules/shared-agy.md")).expect("read agy rule");
    let rule = parse_markdown_document(&rule_raw).expect("parse agy rule");
    assert!(rule.body.contains("Updated agy rule"));
    assert_eq!(
        rule.routing.harnesses.as_deref(),
        Some(&["agy".to_owned()][..])
    );
    assert_eq!(rule.routing.roles.as_deref(), Some(&["ops".to_owned()][..]));
    assert_eq!(
        rule.routing.machines.as_deref(),
        Some(&["workstation".to_owned()][..])
    );
    assert_eq!(
        rule.frontmatter
            .get_native_name()
            .expect("native_name")
            .as_deref(),
        Some("shared")
    );

    let skill_raw =
        fs::read_to_string(store.join("skills/shared-agy/SKILL.md")).expect("read agy skill");
    let skill = parse_markdown_document(&skill_raw).expect("parse agy skill");
    assert!(skill.body.contains("Updated agy skill"));
    assert_eq!(
        skill.routing.harnesses.as_deref(),
        Some(&["agy".to_owned()][..])
    );
    assert_eq!(
        skill.routing.roles.as_deref(),
        Some(&["ops".to_owned()][..])
    );
    assert_eq!(
        skill.routing.machines.as_deref(),
        Some(&["workstation".to_owned()][..])
    );
    assert_eq!(
        skill
            .frontmatter
            .get_native_name()
            .expect("native_name")
            .as_deref(),
        Some("shared")
    );
    load_store(paths.store_root()).expect("store still loads");
}

#[test]
fn single_file_import_refuses_to_overwrite_an_unrelated_rule_variant() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let store = tmp.path().join("store");
    fs::create_dir_all(&home).expect("mkdir home");

    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home.clone()),
        store_dir: Some(store.clone()),
        config_dir: Some(tmp.path().join("config")),
        data_dir: Some(tmp.path().join("data")),
        ..PathOverrides::default()
    })
    .expect("resolve paths");
    zaino_config::init_store(paths.store_root()).expect("init store");

    let claude_rule = store.join("rules/foo.md");
    let agy_rule = store.join("rules/foo-agy.md");
    write_fixture(
        &claude_rule,
        "---\nharnesses: [claude]\n---\n\n# Claude foo\n",
    );
    write_fixture(
        &agy_rule,
        "---\nharnesses: [agy]\nnative_name: foo-agy\n---\n\n# Agy foo-agy\n",
    );
    let claude_before = fs::read_to_string(&claude_rule).expect("read Claude rule before");
    let agy_before = fs::read_to_string(&agy_rule).expect("read agy rule before");

    let native_rule = home.join(".gemini/config/rules/foo.md");
    write_fixture(
        &native_rule,
        "---\ntrigger: always_on\n---\n\n# Native foo\n",
    );

    let mut prompter = ScriptedSecretPrompter::new([]);
    let err = import_path(&paths, &native_rule, &mut prompter)
        .expect_err("must not overwrite an unrelated variant target");
    let msg = err.to_string();
    assert!(
        msg.contains("foo-agy.md") && msg.contains("foo.md"),
        "error must name both paths: {msg}"
    );

    assert_eq!(
        fs::read_to_string(&claude_rule).expect("read Claude rule after"),
        claude_before
    );
    assert_eq!(
        fs::read_to_string(&agy_rule).expect("read agy rule after"),
        agy_before
    );
    load_store(paths.store_root()).expect("store still loads");
}

#[test]
fn single_file_import_refuses_to_overwrite_an_unrelated_skill_variant() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let store = tmp.path().join("store");
    fs::create_dir_all(&home).expect("mkdir home");

    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home.clone()),
        store_dir: Some(store.clone()),
        config_dir: Some(tmp.path().join("config")),
        data_dir: Some(tmp.path().join("data")),
        ..PathOverrides::default()
    })
    .expect("resolve paths");
    zaino_config::init_store(paths.store_root()).expect("init store");

    let claude_skill = store.join("skills/foo/SKILL.md");
    let agy_skill = store.join("skills/foo-agy/SKILL.md");
    write_fixture(
        &claude_skill,
        "---\nname: foo\nharnesses: [claude]\n---\n\n# Claude foo\n",
    );
    write_fixture(
        &agy_skill,
        "---\nname: foo-agy\nharnesses: [agy]\nnative_name: foo-agy\n---\n\n# Agy foo-agy\n",
    );
    let claude_before = fs::read_to_string(&claude_skill).expect("read Claude skill before");
    let agy_before = fs::read_to_string(&agy_skill).expect("read agy skill before");

    let native_skill = home.join(".gemini/config/skills/foo/SKILL.md");
    write_fixture(
        &native_skill,
        "---\nname: foo\ndescription: Native foo\n---\n\n# Native foo\n",
    );

    let mut prompter = ScriptedSecretPrompter::new([]);
    let err = import_path(&paths, &native_skill, &mut prompter)
        .expect_err("must not overwrite an unrelated skill variant");
    let msg = err.to_string();
    assert!(
        msg.contains("foo-agy") && msg.contains("foo"),
        "error must name both paths: {msg}"
    );

    assert_eq!(
        fs::read_to_string(&claude_skill).expect("read Claude skill after"),
        claude_before
    );
    assert_eq!(
        fs::read_to_string(&agy_skill).expect("read agy skill after"),
        agy_before
    );
    load_store(paths.store_root()).expect("store still loads");
}

#[test]
fn codex_import_warns_on_unsupported_mcp_fields_and_preserves_http_headers() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let store = tmp.path().join("store");
    fs::create_dir_all(&home).expect("mkdir home");
    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home.clone()),
        store_dir: Some(store),
        config_dir: Some(tmp.path().join("config")),
        data_dir: Some(tmp.path().join("data")),
        ..PathOverrides::default()
    })
    .expect("resolve paths");
    zaino_config::init_store(paths.store_root()).expect("init store");
    let config = home.join(".codex/config.toml");
    write_fixture(
        &config,
        "[mcp_servers.remote]\nurl = \"https://mcp.example.test/v1\"\nhttp_headers = { \"X-Test\" = \"val\" }\nbearer_token_env_var = \"MY_TOKEN\"\n",
    );
    let mut prompter = ScriptedSecretPrompter::new([]);
    let report = run_import(&paths, &mut prompter).expect("import codex config");
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains("remote") && w.contains("bearer_token_env_var")),
        "expected warning for unsupported field: {:?}",
        report.warnings
    );
}

#[test]
fn opencode_import_maps_mcp_fields_permissions_and_warns_on_unsupported() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let store = tmp.path().join("store");
    fs::create_dir_all(&home).expect("mkdir home");
    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home.clone()),
        store_dir: Some(store.clone()),
        config_dir: Some(tmp.path().join("config")),
        data_dir: Some(tmp.path().join("data")),
        ..PathOverrides::default()
    })
    .expect("resolve paths");
    zaino_config::init_store(paths.store_root()).expect("init store");
    let config = home.join(".config/opencode/opencode.json");
    write_fixture(
        &config,
        r#"{
  "mcp": {
    "servers": {
      "local": {
        "type": "local",
        "command": ["npx", "-y", "demo-mcp"],
        "environment": { "LOG_LEVEL": "info" },
        "timeout": 5000
      },
      "remote": {
        "type": "remote",
        "url": "https://mcp.example.test/v1",
        "headers": { "X-Test": "val" }
      }
    }
  },
  "permissions": [
    { "action": "shell", "resource": "git status", "effect": "allow" },
    { "action": "shell", "resource": "git push *", "effect": "ask" },
    { "action": "shell", "resource": "rm -rf /", "effect": "deny" },
    { "action": "edit", "resource": "*", "effect": "ask" }
  ]
}"#,
    );
    let mut prompter = ScriptedSecretPrompter::new([]);
    let report = run_import(&paths, &mut prompter).expect("import opencode config");

    let local_toml = fs::read_to_string(store.join("mcp/local.toml")).expect("read local.toml");
    assert!(local_toml.contains("command = \"npx\""));
    assert!(local_toml.contains("args = ["));
    assert!(local_toml.contains("LOG_LEVEL = \"info\""));
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains("local") && w.contains("timeout")),
        "expected warning for unsupported MCP field `timeout`: {:?}",
        report.warnings
    );

    let remote_toml = fs::read_to_string(store.join("mcp/remote.toml")).expect("read remote.toml");
    assert!(remote_toml.contains("transport = \"http\""));
    assert!(remote_toml.contains("X-Test = \"val\""));

    let policy_toml =
        fs::read_to_string(store.join("policies/imported.toml")).expect("read imported.toml");
    assert!(policy_toml.contains("Bash(git status)"));
    assert!(policy_toml.contains("Bash(git push:*)"));
    assert!(policy_toml.contains("Bash(rm -rf /)"));
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains("unsupported permission action `edit`")),
        "expected warning for unsupported permission action `edit`: {:?}",
        report.warnings
    );
}

#[test]
fn opencode_import_checks_secrets_in_permission_resources() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let store = tmp.path().join("store");
    fs::create_dir_all(&home).expect("mkdir home");
    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home.clone()),
        store_dir: Some(store.clone()),
        config_dir: Some(tmp.path().join("config")),
        data_dir: Some(tmp.path().join("data")),
        ..PathOverrides::default()
    })
    .expect("resolve paths");
    zaino_config::init_store(paths.store_root()).expect("init store");
    let synthetic = "ghp_SyntheticToken1234567890abcdef"; // secret-scan:allow
    let config = home.join(".config/opencode/opencode.json");
    write_fixture(
        &config,
        &format!(
            r#"{{
  "permissions": [
    {{ "action": "shell", "resource": "curl -H Authorization:{synthetic} *", "effect": "allow" }}
  ]
}}"#
        ),
    );
    let mut prompter =
        ScriptedSecretPrompter::new([SecretDecision::ReplaceWithVar("OC_PERM_TOKEN".to_owned())]);
    run_import(&paths, &mut prompter).expect("import opencode config");
    let policy_toml =
        fs::read_to_string(store.join("policies/imported.toml")).expect("read imported.toml");
    assert!(
        !policy_toml.contains(synthetic),
        "raw secret leaked into imported.toml: {policy_toml}"
    );
}

#[test]
fn opencode_and_codex_import_preserve_disabled_mcp_servers() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let store = tmp.path().join("store");
    fs::create_dir_all(&home).expect("mkdir home");
    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home.clone()),
        store_dir: Some(store.clone()),
        config_dir: Some(tmp.path().join("config")),
        data_dir: Some(tmp.path().join("data")),
        ..PathOverrides::default()
    })
    .expect("resolve paths");
    zaino_config::init_store(paths.store_root()).expect("init store");
    write_fixture(
        &home.join(".config/opencode/opencode.json"),
        r#"{
  "mcp": {
    "timeout": 30000,
    "servers": {
      "off-oc": { "type": "local", "command": ["demo"], "disabled": true }
    }
  },
  "permissions": [
    { "action": "shell", "resource": "git *", "effect": "deny" },
    { "action": "shell", "resource": "git status", "effect": "allow" }
  ]
}"#,
    );
    write_fixture(
        &home.join(".codex/config.toml"),
        "[mcp_servers.off-codex]\ncommand = \"demo\"\nenabled = false\n",
    );
    let mut prompter = ScriptedSecretPrompter::new([]);
    let report = run_import(&paths, &mut prompter).expect("import configs");

    let off_oc = fs::read_to_string(store.join("mcp/off-oc.toml")).expect("off-oc.toml");
    assert!(off_oc.contains("enabled = false"), "{off_oc}");
    let off_codex = fs::read_to_string(store.join("mcp/off-codex.toml")).expect("off-codex.toml");
    assert!(off_codex.contains("enabled = false"), "{off_codex}");
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains("mcp.timeout") || w.contains("timeout")),
        "expected warning for mcp.timeout: {:?}",
        report.warnings
    );
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains("last-match") || w.contains("stricter")),
        "expected warning for permission order inversion: {:?}",
        report.warnings
    );
}

#[test]
fn import_and_status_ignore_unread_rules_dirs_and_load_project_skills() {
    struct NoopProber;
    impl zaino_daemon::McpProber for NoopProber {
        fn probe_tools_list(
            &self,
            _name: &str,
            _target: &zaino_daemon::McpProbeTarget,
        ) -> Result<usize, String> {
            Ok(0)
        }
    }
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let store = tmp.path().join("store");
    let project = tmp.path().join("project");
    fs::create_dir_all(project.join(".git")).expect("mkdir .git");
    write_fixture(
        &home.join(".config/opencode/rules/ignored.md"),
        "# Ignored\n",
    );
    write_fixture(&project.join(".opencode/rules/ignored.md"), "# Ignored\n");
    write_fixture(&project.join("rules/ignored.md"), "# Ignored\n");
    write_fixture(
        &project.join(".codex/rules/rules/ignored.md"),
        "# Ignored\n",
    );
    write_fixture(
        &project.join(".codex/skills/cx-skill/SKILL.md"),
        "---\nname: cx-skill\ndescription: CX\n---\n# CX\n",
    );
    write_fixture(
        &project.join(".opencode/skills/oc-skill/SKILL.md"),
        "---\nname: oc-skill\ndescription: OC\n---\n# OC\n",
    );
    write_fixture(
        &project.join(".agents/skills/ag-skill/SKILL.md"),
        "---\nname: ag-skill\ndescription: AG\n---\n# AG\n",
    );
    write_fixture(
        &project.join(".claude/skills/cl-skill/SKILL.md"),
        "---\nname: cl-skill\ndescription: CL\n---\n# CL\n",
    );

    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home),
        store_dir: Some(store.clone()),
        config_dir: Some(tmp.path().join("config")),
        data_dir: Some(tmp.path().join("data")),
        ..PathOverrides::default()
    })
    .expect("resolve paths");
    zaino_config::init_store(paths.store_root()).expect("init store");
    let mut prompter = ScriptedSecretPrompter::new([]);
    run_import(&paths, &mut prompter).expect("import");
    assert!(!store.join("rules/ignored.md").exists());

    let machine = zaino_config::MachineName::new("ws").expect("machine");
    let expected_skills: [(Harness, &[&str]); 2] = [
        (Harness::OpenCode, &["oc-skill", "ag-skill", "cl-skill"]),
        (Harness::Codex, &["cx-skill", "ag-skill"]),
    ];
    for (harness, skills) in expected_skills {
        let report = zaino_daemon::evaluate_effective_config(
            &paths,
            &machine,
            &zaino_daemon::EffectiveConfigRequest {
                dir: &project,
                harness,
                role: None,
                machine_role: None,
                probe_project_mcp: false,
            },
            &NoopProber,
        )
        .expect("status");
        let names: Vec<&str> = report
            .at_start_rows
            .iter()
            .chain(&report.on_demand_rows)
            .map(|row| row.name.as_str())
            .collect();
        assert!(!names.contains(&"ignored.md"), "unexpected rule: {names:?}");
        for expected in skills {
            assert!(
                names.contains(expected),
                "missing project skill `{expected}` in {names:?}"
            );
        }
    }
}

#[test]
fn opencode_daemon_full_round_trip() -> Result<(), Box<dyn std::error::Error>> {
    use std::process::Command;

    let tmp = TempDir::new()?;
    let home = tmp.path().join("home");
    let store = tmp.path().join("store");
    let config = tmp.path().join("config");
    let data = tmp.path().join("data");
    let oc_dir = home.join(".config/opencode");
    fs::create_dir_all(&oc_dir)?;
    let oc_json = oc_dir.join("opencode.json");
    fs::write(
        &oc_json,
        r#"{"model":"keep/me","mcp":{"timeout":30000,"servers":{}}}"#,
    )?;

    let run = |args: &[&str], store_dir: &Path| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_zaino-daemon"));
        cmd.args(args)
            .env_remove("OPENCODE_CONFIG_DIR")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_STATE_HOME")
            .env_remove("CODEX_HOME")
            .env_remove("OPENAI_API_KEY")
            .env_remove("CODEX_API_KEY")
            .env("HOME", &home)
            .env("ZAINO_HOME", &home)
            .env("ZAINO_STORE_DIR", store_dir)
            .env("ZAINO_CONFIG_DIR", &config)
            .env("ZAINO_DATA_DIR", &data)
            .env("ZAINO_MACHINE", "ws");
        cmd.output()
    };

    let init = run(&["init", "--machine", "ws"], &store)?;
    assert!(
        init.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    write_fixture(
        &store.join("rules/01-core.md"),
        "---\nroot: true\n---\n# Core\n",
    );
    write_fixture(
        &store.join("skills/demo/SKILL.md"),
        "---\nname: demo\ndescription: Demo\n---\n# Demo\n",
    );
    write_fixture(
        &store.join("mcp/srv.toml"),
        "transport = \"stdio\"\ncommand = \"demo-mcp\"\nargs = [\"--flag\"]\n",
    );
    write_fixture(
        &store.join("policies/guard.toml"),
        "name = \"Guard\"\ndescription = \"\"\nmode = \"default\"\nallow = [\"Bash(git status)\"]\ndeny = [\"Bash(rm -rf /)\"]\n",
    );
    write_fixture(
        &store.join("settings.toml"),
        "default_policy = \"guard\"\n[opencode]\nshare = \"disabled\"\n",
    );

    // Bootstrap approval record, then approve pending entries.
    let _ = run(&["generate"], &store)?;
    let approve = run(&["approve", "--all", "--yes"], &store)?;
    assert!(
        approve.status.success(),
        "{}",
        String::from_utf8_lossy(&approve.stderr)
    );
    let oc_json_str = oc_json.display().to_string();
    let gen1 = run(&["generate", "--overwrite", &oc_json_str], &store)?;
    assert!(
        gen1.status.success(),
        "{}",
        String::from_utf8_lossy(&gen1.stderr)
    );

    let after_gen1 = fs::read(&oc_json)?;
    let parsed: serde_json::Value = serde_json::from_slice(&after_gen1)?;
    assert_eq!(parsed["model"], "keep/me");
    assert_eq!(parsed["mcp"]["timeout"], 30000);
    assert_eq!(
        parsed["share"],
        "disabled",
        "parsed={parsed}\napprove_stderr={}\ngen1_stderr={}",
        String::from_utf8_lossy(&approve.stderr),
        String::from_utf8_lossy(&gen1.stderr)
    );
    assert_eq!(
        parsed["mcp"]["servers"]["srv"]["command"],
        serde_json::json!(["demo-mcp", "--flag"])
    );
    assert_eq!(parsed["permissions"].as_array().map(Vec::len), Some(2));
    assert!(oc_dir.join("AGENTS.md").is_file());
    assert!(oc_dir.join("skills/demo/SKILL.md").is_file());

    // Second generate changes zero bytes.
    let gen2 = run(&["generate"], &store)?;
    assert!(gen2.status.success());
    assert_eq!(fs::read(&oc_json)?, after_gen1);

    // Manual edit of permissions shows as Drift.
    let mut drifted = parsed.clone();
    drifted["permissions"] = serde_json::json!([]);
    fs::write(&oc_json, serde_json::to_vec_pretty(&drifted)?)?;
    let daemon_paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home.clone()),
        store_dir: Some(store),
        config_dir: Some(config.clone()),
        data_dir: Some(data.clone()),
        ..PathOverrides::default()
    })?;
    let drift_report = zaino_daemon::detect_drift(&daemon_paths)?;
    assert!(
        drift_report.drifted.iter().any(|item| item.path == oc_json),
        "expected drift for opencode.json in {:?}",
        drift_report.drifted
    );

    // Restore generated permissions and import into an empty Store.
    fs::write(&oc_json, &after_gen1)?;
    let empty_store = tmp.path().join("empty-store");
    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home),
        store_dir: Some(empty_store.clone()),
        config_dir: Some(config),
        data_dir: Some(data),
        ..PathOverrides::default()
    })?;
    zaino_config::init_store(paths.store_root())?;
    let mut prompter = ScriptedSecretPrompter::new([]);
    run_import(&paths, &mut prompter)?;
    let root_rule = if empty_store.join("rules/root.md").is_file() {
        empty_store.join("rules/root.md")
    } else {
        empty_store.join("rules/opencode.md")
    };
    assert!(
        fs::read_to_string(&root_rule)?.contains("# Core"),
        "expected imported root rule in {}",
        root_rule.display()
    );
    assert!(empty_store.join("mcp/srv.toml").is_file());
    assert!(empty_store.join("policies/imported.toml").is_file());
    Ok(())
}

fn check_converted_rules(store_root: &std::path::Path) -> anyhow::Result<()> {
    use anyhow::Context as _;
    // Root rules + legacy comment conversions
    let claude_rule =
        fs::read_to_string(store_root.join("rules/claude.md")).context("read claude.md")?;
    assert!(claude_rule.contains("root: true"));
    assert!(claude_rule.contains("<!-- harness: claude -->"));
    assert!(claude_rule.contains("<!-- role: orchestrator -->"));
    assert!(!claude_rule.contains("<!-- claude-only -->"));
    assert!(!claude_rule.contains("<!-- orchestrator -->"));

    let agents_rule =
        fs::read_to_string(store_root.join("rules/agents.md")).context("read agents.md")?;
    assert!(agents_rule.contains("root: true"));

    // agy topic rule had `trigger` stripped
    let agy_style =
        fs::read_to_string(store_root.join("rules/agy-style.md")).context("read agy-style.md")?;
    let agy_doc = parse_markdown_document(&agy_style).context("parse agy-style.md")?;
    assert!(!agy_doc.frontmatter.contains_key("trigger"));
    assert_eq!(
        agy_doc
            .frontmatter
            .get_string("description")
            .context("desc")?
            .as_deref(),
        Some("Style guide")
    );
    Ok(())
}

fn check_imported_secrets(store_root: &std::path::Path) -> anyhow::Result<()> {
    use anyhow::Context as _;
    // Non-interactive import omits secrets and never writes raw values.
    let github_mcp_raw =
        fs::read_to_string(store_root.join("mcp/github.toml")).context("read github.toml")?;
    assert!(!github_mcp_raw.contains("ghp_fake000000000000"));
    assert!(!github_mcp_raw.contains("GITHUB_TOKEN"));

    let settings_raw =
        fs::read_to_string(store_root.join("settings.toml")).context("read settings.toml")?;
    assert!(!settings_raw.contains("sk-fake-000000000000"));
    assert!(!settings_raw.contains("OPENAI_API_KEY"));
    Ok(())
}

fn check_variant_metadata(store: &std::path::Path) -> anyhow::Result<()> {
    use anyhow::Context as _;
    // Store has both variants; -agy variant records native_name.
    assert!(store.join("rules/coding-style.md").is_file());
    let agy_rule_raw =
        fs::read_to_string(store.join("rules/coding-style-agy.md")).context("read agy rule")?;
    let agy_rule_doc = parse_markdown_document(&agy_rule_raw).context("parse agy rule")?;
    assert_eq!(
        agy_rule_doc
            .frontmatter
            .get_native_name()
            .context("native_name")?
            .as_deref(),
        Some("coding-style")
    );

    assert!(store.join("skills/paseo-advisor/SKILL.md").is_file());
    let agy_skill_raw = fs::read_to_string(store.join("skills/paseo-advisor-agy/SKILL.md"))
        .context("read agy skill")?;
    let agy_skill_doc = parse_markdown_document(&agy_skill_raw).context("parse agy skill")?;
    assert_eq!(
        agy_skill_doc
            .frontmatter
            .get_native_name()
            .context("native_name")?
            .as_deref(),
        Some("paseo-advisor")
    );
    Ok(())
}

fn check_variant_native_files(
    home: &std::path::Path,
    native_agy_rule: &std::path::Path,
    native_agy_skill: &std::path::Path,
) -> anyhow::Result<()> {
    use anyhow::Context as _;
    assert!(native_agy_rule.is_file());
    let native_agy_rule_text = fs::read_to_string(native_agy_rule).context("read native rule")?;
    assert!(!native_agy_rule_text.contains("native_name"));
    assert!(native_agy_rule_text.contains("Agy coding style"));
    assert!(
        !home
            .join(".gemini/config/rules/coding-style-agy.md")
            .exists()
    );

    assert!(native_agy_skill.is_file());
    let native_agy_skill_text =
        fs::read_to_string(native_agy_skill).context("read native skill")?;
    assert!(!native_agy_skill_text.contains("native_name"));
    assert!(native_agy_skill_text.contains("Agy Advisor"));
    assert!(
        !home
            .join(".gemini/config/skills/paseo-advisor-agy")
            .exists()
    );
    Ok(())
}
