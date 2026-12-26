use std::fs;

use tempfile::TempDir;
use zaino_daemon::ENV_MACHINE;

use super::{daemon_cmd, stderr_text, stdout_text, write_store_file};

#[test]
fn generate_emits_claude_and_agy_with_filtering_conditionals_and_supporting_files() {
    let tmp = TempDir::new().expect("create temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_store_file(
        &store,
        "rules/01-core.md",
        b"---\nroot: true\nroles: [planner]\n---\n\n# Core\n\n<!-- harness: claude -->Claude block.<!-- /harness --><!-- harness: agy -->Agy block.<!-- /harness -->\n",
    )
    .expect("write 01-core");
    write_store_file(
        &store,
        "rules/02-ext.md",
        b"---\nroot: true\n---\n\n<!-- role: orchestrator -->Hidden in Default.<!-- /role -->\n<!-- machine: workstation -->WS only.<!-- /machine -->\n<!-- machine: vps -->VPS only.<!-- /machine -->\n",
    )
    .expect("write 02-ext");
    write_store_file(
        &store,
        "rules/rust.md",
        b"---\npaths:\n  - \"**/*.rs\"\n  - Cargo.toml\nroles: [implementer]\n---\n\n# Rust Rules\n\n```markdown\n<!-- harness: claude -->Literal inside fence<!-- /harness -->\n```\n",
    )
    .expect("write rust rule");
    write_store_file(
        &store,
        "rules/style.md",
        b"---\nharnesses: [claude, agy]\nmachines: [workstation]\n---\n\n# Style\n\nUse rustfmt.\n",
    )
    .expect("write style rule");
    write_store_file(
        &store,
        "rules/vps-only.md",
        b"---\nmachines: [vps]\n---\n\n# VPS\n",
    )
    .expect("write vps-only rule");

    write_store_file(
        &store,
        "skills/manual-skill/SKILL.md",
        b"---\nname: manual-skill\ndisable-model-invocation: true\n---\n\n# Manual\n",
    )
    .expect("write manual skill");
    write_store_file(&store, "skills/manual-skill/LICENSE", b"Apache-2.0\n")
        .expect("write manual LICENSE");

    let binary_asset = vec![0_u8, 159, 146, 150, 255];
    write_store_file(
        &store,
        "skills/shared-skill/SKILL.md",
        b"---\nname: shared-skill\nharnesses: [claude, agy]\ndisable-model-invocation: true\n---\n\n# Shared\n",
    )
    .expect("write shared skill");
    write_store_file(
        &store,
        "skills/shared-skill/references/data.bin",
        &binary_asset,
    )
    .expect("write supporting binary file");

    write_store_file(
        &store,
        "commands/deploy.md",
        b"---\nargument-hint: \"[env]\"\n---\n\nDeploy service.\n",
    )
    .expect("write command");
    write_store_file(
        &store,
        "agents/reviewer.md",
        b"---\nharnesses: [claude]\nmodel: sonnet\n---\n\nReview carefully.\n",
    )
    .expect("write agent");

    let gen_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate");
    assert!(gen_out.status.success(), "{}", stderr_text(&gen_out));
    assert_eq!(stderr_text(&gen_out), "");
    assert!(stdout_text(&gen_out).contains("workstation"));

    check_generated_rules(&tmp).expect("check generated rules");

    check_supporting_files(&tmp, &binary_asset).expect("check supporting files");

    // ZAINO_MACHINE override activates VPS-only rule on next generate.
    let vps_out = daemon_cmd(&tmp)
        .env(ENV_MACHINE, "vps")
        .arg("generate")
        .output()
        .expect("run generate for vps");
    assert!(vps_out.status.success(), "{}", stderr_text(&vps_out));
    assert!(
        tmp.path()
            .join(".claude")
            .join("rules")
            .join("vps-only.md")
            .exists()
    );
    assert!(
        !tmp.path()
            .join(".claude")
            .join("rules")
            .join("style.md")
            .exists()
    );
}

#[test]
fn agy_24kb_limit_aborts_cleanly_without_writing_native_files_or_manifest() {
    let tmp = TempDir::new().expect("create temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success());

    let store = tmp.path().join(".zaino");
    write_store_file(&store, "rules/good.md", b"# Good\n").expect("write good rule");
    let oversized = format!("{}\n", "x".repeat(25_000));
    write_store_file(&store, "rules/oversized.md", oversized.as_bytes())
        .expect("write oversized rule");

    let gen_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate");
    assert!(!gen_out.status.success());
    let err = stderr_text(&gen_out);
    assert!(err.contains("rules/oversized.md"), "stderr: {err}");
    assert!(err.contains("24 KB"), "stderr: {err}");

    assert!(!tmp.path().join(".claude").exists());
    assert!(!tmp.path().join(".gemini").exists());
    assert!(!tmp.path().join("data").join("state-manifest.json").exists());
}

#[test]
fn agy_20k_always_on_budget_warns_while_model_decision_does_not() {
    let tmp = TempDir::new().expect("create temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success());

    let store = tmp.path().join(".zaino");
    let big_model_decision = format!(
        "---\nharnesses: [agy]\npaths: [\"**/*.rs\"]\n---\n\n{}\n",
        "m".repeat(20_000)
    );
    for idx in 1..=4 {
        write_store_file(
            &store,
            &format!("rules/md-{idx}.md"),
            big_model_decision.as_bytes(),
        )
        .expect("write model_decision rule");
    }

    let clean_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate with model_decision rules");
    assert!(clean_out.status.success(), "{}", stderr_text(&clean_out));
    assert_eq!(stderr_text(&clean_out), "");

    let big_always_on = format!("{}\n", "a".repeat(18_000));
    for idx in 1..=4 {
        write_store_file(
            &store,
            &format!("rules/ao-{idx}.md"),
            big_always_on.as_bytes(),
        )
        .expect("write always_on rule");
    }

    let warn_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate near 20k budget");
    assert!(warn_out.status.success(), "{}", stderr_text(&warn_out));
    let err = stderr_text(&warn_out);
    assert!(err.contains("warning:"), "stderr: {err}");
    assert!(
        err.contains("20000-token always-on budget"),
        "stderr: {err}"
    );
    assert!(
        tmp.path()
            .join(".gemini")
            .join("config")
            .join("rules")
            .join("ao-1.md")
            .exists()
    );
}

// On Windows the `directories` crate ignores `HOME` (Known Folder API), so `ZAINO_HOME`-free
// sandboxing via `HOME` is only isolated on Unix.
#[cfg(unix)]
#[test]
fn generate_honors_claude_config_dir_and_writes_nothing_to_home_claude() {
    let tmp = TempDir::new().expect("create temp dir");
    let home = tmp.path().join("home");
    let cc = tmp.path().join("cc");
    fs::create_dir_all(&home).expect("create home");

    let run = |args: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_zaino-daemon"))
            .env_remove("ZAINO_HOME")
            .env_remove("ZAINO_STORE_DIR")
            .env_remove("ZAINO_CONFIG_DIR")
            .env_remove("ZAINO_DATA_DIR")
            .env_remove(ENV_MACHINE)
            .env_remove(zaino_daemon::ENV_ROLE)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_DATA_HOME")
            .env("HOME", &home)
            .env("CLAUDE_CONFIG_DIR", &cc)
            .args(args)
            .output()
            .expect("run zaino-daemon")
    };

    let init_out = run(&["init", "--machine", "workstation"]);
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = home.join(".zaino");
    write_store_file(&store, "rules/root.md", b"---\nroot: true\n---\n\nRoot.\n")
        .expect("write root rule");
    write_store_file(&store, "rules/topic.md", b"# Topic\n").expect("write topic rule");
    write_store_file(
        &store,
        "skills/my-skill/SKILL.md",
        b"---\nname: my-skill\ndescription: Desc\n---\nBody.\n",
    )
    .expect("write skill");
    write_store_file(&store, "commands/ship.md", b"# Ship\n").expect("write command");
    write_store_file(&store, "agents/reviewer.md", b"# Reviewer\n").expect("write agent");
    write_store_file(&store, "settings.toml", b"[claude]\ntheme = \"dark\"\n")
        .expect("write settings");
    write_store_file(
        &store,
        "mcp/context7.toml",
        b"command = \"npx\"\nargs = [\"-y\", \"@upstash/context7-mcp\"]\n",
    )
    .expect("write mcp");

    let pending = run(&["generate"]);
    assert!(pending.status.success());
    assert!(String::from_utf8_lossy(&pending.stderr).contains("Pending approval"));
    assert!(run(&["approve", "--all", "--yes"]).status.success());
    let gen_out = run(&["generate"]);
    assert!(gen_out.status.success(), "{}", stderr_text(&gen_out));

    assert!(cc.join("CLAUDE.md").is_file());
    assert!(cc.join("rules/topic.md").is_file());
    assert!(cc.join("skills/my-skill/SKILL.md").is_file());
    assert!(cc.join("commands/ship.md").is_file());
    assert!(cc.join("agents/reviewer.md").is_file());
    assert!(cc.join("settings.json").is_file());
    let claude_json = fs::read_to_string(cc.join(".claude.json")).expect("read cc/.claude.json");
    assert!(claude_json.contains("mcpServers"));
    assert!(claude_json.contains("context7"));

    assert!(!home.join(".claude").exists());
    assert!(!home.join(".claude.json").exists());
}

fn check_generated_rules(tmp: &TempDir) -> anyhow::Result<()> {
    use anyhow::Context as _;
    let native_config_root = fs::read_to_string(tmp.path().join(".claude").join("CLAUDE.md"))
        .context("read CLAUDE.md")?;
    assert_eq!(native_config_root, "# Core\n\nClaude block.\n\nWS only.\n");

    let agy_root = fs::read_to_string(tmp.path().join(".gemini").join("config").join("AGENTS.md"))
        .context("read AGENTS.md")?;
    assert_eq!(agy_root, "# Core\n\nAgy block.\n\nWS only.\n");

    let claude_rust = fs::read_to_string(tmp.path().join(".claude").join("rules").join("rust.md"))
        .context("read claude rust rule")?;
    assert!(!claude_rust.contains("roles:"));
    assert!(claude_rust.contains("paths:"));
    assert!(claude_rust.contains("<!-- harness: claude -->Literal inside fence<!-- /harness -->"));

    let agy_rust = fs::read_to_string(
        tmp.path()
            .join(".gemini")
            .join("config")
            .join("rules")
            .join("rust.md"),
    )
    .context("read agy rust rule")?;
    assert!(agy_rust.contains("trigger: model_decision"));
    assert!(agy_rust.contains(
        "description: Rust Rules. Read this rule before you read or edit files that match **/*.rs, Cargo.toml"
    ));
    assert!(!agy_rust.contains("paths:"));

    let agy_style = fs::read_to_string(
        tmp.path()
            .join(".gemini")
            .join("config")
            .join("rules")
            .join("style.md"),
    )
    .context("read agy style rule")?;
    assert!(agy_style.contains("trigger: always_on"));
    assert!(!agy_style.contains("harnesses:"));
    assert!(!agy_style.contains("machines:"));
    Ok(())
}

fn check_supporting_files(tmp: &TempDir, binary_asset: &[u8]) -> anyhow::Result<()> {
    use anyhow::Context as _;
    assert!(
        !tmp.path()
            .join(".claude")
            .join("rules")
            .join("vps-only.md")
            .exists()
    );

    assert!(
        tmp.path()
            .join(".claude")
            .join("skills")
            .join("manual-skill")
            .join("SKILL.md")
            .exists()
    );
    assert!(
        tmp.path()
            .join(".claude")
            .join("skills")
            .join("manual-skill")
            .join("LICENSE")
            .exists()
    );
    assert!(
        !tmp.path()
            .join(".gemini")
            .join("config")
            .join("skills")
            .join("manual-skill")
            .exists()
    );

    let agy_bin = fs::read(
        tmp.path()
            .join(".gemini")
            .join("config")
            .join("skills")
            .join("shared-skill")
            .join("references")
            .join("data.bin"),
    )
    .context("read agy binary supporting file")?;
    assert_eq!(agy_bin, binary_asset);

    assert!(
        tmp.path()
            .join(".claude")
            .join("commands")
            .join("deploy.md")
            .exists()
    );
    assert!(
        tmp.path()
            .join(".claude")
            .join("agents")
            .join("reviewer.md")
            .exists()
    );
    assert!(
        !tmp.path()
            .join(".gemini")
            .join("config")
            .join("commands")
            .exists()
    );
    assert!(
        !tmp.path()
            .join(".gemini")
            .join("config")
            .join("agents")
            .exists()
    );
    Ok(())
}
