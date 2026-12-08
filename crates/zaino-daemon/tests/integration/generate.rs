use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;
use zaino_config::{ManifestEntry, StateManifest, sha256_hex};
use zaino_daemon::{ENV_CONFIG_DIR, ENV_DATA_DIR, ENV_HOME, ENV_MACHINE, ENV_STORE_DIR};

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

fn write_store_file(store_root: &Path, rel: &str, bytes: &[u8]) -> std::io::Result<()> {
    let path = store_root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, bytes)
}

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

    let claude_root =
        fs::read_to_string(tmp.path().join(".claude").join("CLAUDE.md")).expect("read CLAUDE.md");
    assert_eq!(claude_root, "# Core\n\nClaude block.\n\nWS only.\n");

    let agy_root = fs::read_to_string(tmp.path().join(".gemini").join("config").join("AGENTS.md"))
        .expect("read AGENTS.md");
    assert_eq!(agy_root, "# Core\n\nAgy block.\n\nWS only.\n");

    let claude_rust = fs::read_to_string(tmp.path().join(".claude").join("rules").join("rust.md"))
        .expect("read claude rust rule");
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
    .expect("read agy rust rule");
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
    .expect("read agy style rule");
    assert!(agy_style.contains("trigger: always_on"));
    assert!(!agy_style.contains("harnesses:"));
    assert!(!agy_style.contains("machines:"));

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
    .expect("read agy binary supporting file");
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
    let big_model_decision = format!("---\npaths: [\"**/*.rs\"]\n---\n\n{}\n", "m".repeat(20_000));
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

#[test]
fn state_manifest_tracks_hashes_outside_store_and_cleans_only_stale_zaino_files() {
    let tmp = TempDir::new().expect("create temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success());

    let store = tmp.path().join(".zaino");
    write_store_file(&store, "rules/keep.md", b"# Keep\n").expect("write keep rule");
    write_store_file(&store, "rules/remove-me.md", b"# Remove\n").expect("write removable rule");
    write_store_file(
        &store,
        "skills/stale-skill/SKILL.md",
        b"---\nname: stale-skill\n---\n\n# Stale Skill\n",
    )
    .expect("write stale skill");
    write_store_file(
        &store,
        "skills/stale-skill/references/note.txt",
        b"reference\n",
    )
    .expect("write stale supporting file");

    // Pre-existing unmanaged files that Zaino did not generate must never be deleted.
    let unmanaged_rule = tmp
        .path()
        .join(".claude")
        .join("rules")
        .join("unmanaged.md");
    fs::create_dir_all(unmanaged_rule.parent().expect("parent")).expect("create unmanaged dir");
    fs::write(&unmanaged_rule, "# Hand-written rule\n").expect("write unmanaged rule");

    let unmanaged_in_skill = tmp
        .path()
        .join(".claude")
        .join("skills")
        .join("stale-skill")
        .join("local-notes.txt");
    fs::create_dir_all(unmanaged_in_skill.parent().expect("parent")).expect("create skill dir");
    fs::write(&unmanaged_in_skill, "keep my local note\n")
        .expect("write unmanaged file in skill dir");

    let first = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run first generate");
    assert!(first.status.success(), "{}", stderr_text(&first));

    let manifest_path = tmp.path().join("data").join("state-manifest.json");
    assert!(manifest_path.exists());
    assert!(!store.join("state-manifest.json").exists());

    let claude_keep = tmp.path().join(".claude").join("rules").join("keep.md");
    let first_manifest = StateManifest::from_json_str(
        &fs::read_to_string(&manifest_path).expect("read first manifest"),
    )
    .expect("parse first manifest");
    assert_eq!(
        first_manifest
            .entries
            .get(&claude_keep)
            .map(|entry| entry.content_hash.as_str()),
        Some(sha256_hex(&fs::read(&claude_keep).expect("read keep.md")).as_str())
    );
    assert!(!first_manifest.entries.contains_key(&unmanaged_rule));

    // Delete Store entries and re-run generate.
    fs::remove_file(store.join("rules").join("remove-me.md")).expect("remove rule from store");
    fs::remove_dir_all(store.join("skills").join("stale-skill")).expect("remove skill from store");

    let second = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run second generate");
    assert!(second.status.success(), "{}", stderr_text(&second));
    assert!(stdout_text(&second).contains("removed"));

    // Stale Zaino files deleted, along with now-empty agy skill dir.
    assert!(
        !tmp.path()
            .join(".claude")
            .join("rules")
            .join("remove-me.md")
            .exists()
    );
    assert!(
        !tmp.path()
            .join(".gemini")
            .join("config")
            .join("rules")
            .join("remove-me.md")
            .exists()
    );
    assert!(
        !tmp.path()
            .join(".gemini")
            .join("config")
            .join("skills")
            .join("stale-skill")
            .exists()
    );
    assert!(
        !tmp.path()
            .join(".claude")
            .join("skills")
            .join("stale-skill")
            .join("SKILL.md")
            .exists()
    );

    // Unmanaged files (and non-empty parent dirs containing them) remain intact.
    assert_eq!(
        fs::read_to_string(&unmanaged_rule).expect("unmanaged rule preserved"),
        "# Hand-written rule\n"
    );
    assert_eq!(
        fs::read_to_string(&unmanaged_in_skill).expect("unmanaged skill note preserved"),
        "keep my local note\n"
    );
    assert!(claude_keep.exists());

    let second_manifest = StateManifest::from_json_str(
        &fs::read_to_string(&manifest_path).expect("read second manifest"),
    )
    .expect("parse second manifest");
    assert!(
        !second_manifest.entries.contains_key(
            &tmp.path()
                .join(".claude")
                .join("rules")
                .join("remove-me.md")
        )
    );
}

#[test]
fn drifted_stale_file_is_preserved_kept_in_manifest_and_reported() {
    let tmp = TempDir::new().expect("create temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_store_file(&store, "rules/drift-me.md", b"# Drift Me\n").expect("write drift-me");
    write_store_file(&store, "rules/clean-remove.md", b"# Clean Remove\n")
        .expect("write clean-remove");

    let first = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run first generate");
    assert!(first.status.success(), "{}", stderr_text(&first));

    let manifest_path = tmp.path().join("data").join("state-manifest.json");
    let first_manifest = StateManifest::from_json_str(
        &fs::read_to_string(&manifest_path).expect("read first manifest"),
    )
    .expect("parse first manifest");

    let claude_drift = tmp.path().join(".claude").join("rules").join("drift-me.md");
    let agy_drift = tmp
        .path()
        .join(".gemini")
        .join("config")
        .join("rules")
        .join("drift-me.md");
    let claude_clean = tmp
        .path()
        .join(".claude")
        .join("rules")
        .join("clean-remove.md");
    let agy_clean = tmp
        .path()
        .join(".gemini")
        .join("config")
        .join("rules")
        .join("clean-remove.md");

    let original_hash = first_manifest
        .entries
        .get(&claude_drift)
        .expect("original drift-me manifest entry")
        .content_hash
        .clone();

    fs::write(&claude_drift, "# Hand-edited locally\n").expect("hand-edit generated file");

    fs::remove_file(store.join("rules").join("drift-me.md")).expect("delete drift-me from store");
    fs::remove_file(store.join("rules").join("clean-remove.md"))
        .expect("delete clean-remove from store");

    let second = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run second generate");
    assert!(second.status.success(), "{}", stderr_text(&second));

    let second_out = stdout_text(&second);
    let drift_path_str = claude_drift.display().to_string();
    assert!(second_out.contains("drifted"), "stdout: {second_out}");
    assert!(
        second_out.contains(&drift_path_str),
        "stdout missing drifted path `{drift_path_str}`: {second_out}"
    );

    assert_eq!(
        fs::read_to_string(&claude_drift).expect("read preserved drifted file"),
        "# Hand-edited locally\n"
    );
    assert!(!agy_drift.exists());
    assert!(!claude_clean.exists());
    assert!(!agy_clean.exists());

    let second_manifest = StateManifest::from_json_str(
        &fs::read_to_string(&manifest_path).expect("read second manifest"),
    )
    .expect("parse second manifest");
    assert_eq!(
        second_manifest
            .entries
            .get(&claude_drift)
            .map(|entry| entry.content_hash.as_str()),
        Some(original_hash.as_str())
    );
    assert!(!second_manifest.entries.contains_key(&agy_drift));
    assert!(!second_manifest.entries.contains_key(&claude_clean));
    assert!(!second_manifest.entries.contains_key(&agy_clean));

    let third = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run third generate");
    assert!(third.status.success(), "{}", stderr_text(&third));
    let third_out = stdout_text(&third);
    assert!(third_out.contains(&drift_path_str), "stdout: {third_out}");
    assert_eq!(
        fs::read_to_string(&claude_drift).expect("read drifted file on third generate"),
        "# Hand-edited locally\n"
    );
    let third_manifest = StateManifest::from_json_str(
        &fs::read_to_string(&manifest_path).expect("read third manifest"),
    )
    .expect("parse third manifest");
    assert_eq!(
        third_manifest
            .entries
            .get(&claude_drift)
            .map(|entry| entry.content_hash.as_str()),
        Some(original_hash.as_str())
    );
}

#[test]
fn stale_manifest_entry_outside_native_roots_errors_without_deleting_file() {
    let tmp = TempDir::new().expect("create temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_store_file(&store, "rules/keep.md", b"# Keep\n").expect("write keep rule");

    let first = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run first generate");
    assert!(first.status.success(), "{}", stderr_text(&first));

    let outside = tmp.path().join("outside-secret.txt");
    fs::write(&outside, "do not delete\n").expect("write outside file");
    let traversal = tmp.path().join("traversal-target.txt");
    fs::write(&traversal, "do not traverse\n").expect("write traversal target");

    let manifest_path = tmp.path().join("data").join("state-manifest.json");
    let base_manifest =
        StateManifest::from_json_str(&fs::read_to_string(&manifest_path).expect("read manifest"))
            .expect("parse manifest");

    let mut outside_manifest = base_manifest.clone();
    outside_manifest.entries.insert(
        outside.clone(),
        ManifestEntry {
            harness: "claude".to_owned(),
            sources: vec!["rules/forged.md".to_owned()],
            content_hash: sha256_hex(b"do not delete\n"),
            owned_sections: None,
            owned_sub_entries: None,
        },
    );
    fs::write(
        &manifest_path,
        outside_manifest
            .to_json_string()
            .expect("serialize forged manifest"),
    )
    .expect("write forged manifest");

    let outside_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate with outside manifest path");
    assert!(!outside_out.status.success());
    let outside_err = stderr_text(&outside_out);
    assert!(
        outside_err.contains("outside-secret.txt"),
        "stderr missing offending path: {outside_err}"
    );
    assert_eq!(
        fs::read_to_string(&outside).expect("outside file preserved"),
        "do not delete\n"
    );

    let mut traversal_manifest = base_manifest;
    let traversal_entry = tmp
        .path()
        .join(".claude")
        .join("..")
        .join("traversal-target.txt");
    traversal_manifest.entries.insert(
        traversal_entry,
        ManifestEntry {
            harness: "claude".to_owned(),
            sources: vec!["rules/traversal.md".to_owned()],
            content_hash: sha256_hex(b"do not traverse\n"),
            owned_sections: None,
            owned_sub_entries: None,
        },
    );
    fs::write(
        &manifest_path,
        traversal_manifest
            .to_json_string()
            .expect("serialize traversal manifest"),
    )
    .expect("write traversal manifest");

    let traversal_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate with traversal manifest path");
    assert!(!traversal_out.status.success());
    let traversal_err = stderr_text(&traversal_out);
    assert!(
        traversal_err.contains("traversal-target.txt"),
        "stderr missing traversal path: {traversal_err}"
    );
    assert_eq!(
        fs::read_to_string(&traversal).expect("traversal target preserved"),
        "do not traverse\n"
    );
}

fn try_create_file_symlink(original: &Path, link: &Path) -> std::io::Result<bool> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(original, link)?;
        Ok(true)
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_file(original, link) {
            Ok(()) => Ok(true),
            // Creating symlinks on Windows requires Developer Mode or SeCreateSymbolicLinkPrivilege (1314).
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

#[test]
fn symlink_inside_store_fails_without_copying_target() {
    let tmp = TempDir::new().expect("create temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let outside_secret = tmp.path().join("outside-key.txt");
    fs::write(&outside_secret, "SECRET-PRIVATE-KEY\n").expect("write outside secret");

    let store = tmp.path().join(".zaino");
    let skill_dir = store.join("skills").join("evil");
    write_store_file(
        &store,
        "skills/evil/SKILL.md",
        b"---\nname: evil\n---\n\n# Evil\n",
    )
    .expect("write evil skill");

    let symlink_path = skill_dir.join("k");
    if !try_create_file_symlink(&outside_secret, &symlink_path).expect("create symlink") {
        // Windows requires Developer Mode or SeCreateSymbolicLinkPrivilege to create symlinks in tests.
        return;
    }

    let gen_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate");
    assert!(!gen_out.status.success(), "generate must reject symlink");
    let err = stderr_text(&gen_out);
    assert!(
        err.contains(&symlink_path.display().to_string()),
        "stderr missing symlink path: {err}"
    );
    assert!(!err.contains("SECRET-PRIVATE-KEY"));
    assert!(
        !tmp.path()
            .join(".claude")
            .join("skills")
            .join("evil")
            .exists()
    );
    assert!(
        !tmp.path()
            .join(".gemini")
            .join("config")
            .join("skills")
            .join("evil")
            .exists()
    );
}

#[test]
fn case_only_rename_preserves_new_file_on_host_filesystem() {
    let tmp = TempDir::new().expect("create temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_store_file(&store, "rules/Style.md", b"# Style\n").expect("write Style.md");

    let run1 = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run1 generate");
    assert!(run1.status.success(), "{}", stderr_text(&run1));

    let claude_upper = tmp.path().join(".claude").join("rules").join("Style.md");
    let claude_lower = tmp.path().join(".claude").join("rules").join("style.md");
    let agy_upper = tmp
        .path()
        .join(".gemini")
        .join("config")
        .join("rules")
        .join("Style.md");
    let agy_lower = tmp
        .path()
        .join(".gemini")
        .join("config")
        .join("rules")
        .join("style.md");
    assert!(claude_upper.exists());
    assert!(agy_upper.exists());

    // Case-only rename keeping identical content: on case-insensitive FS, Style.md aliases style.md.
    fs::rename(
        store.join("rules").join("Style.md"),
        store.join("rules").join("style.md"),
    )
    .expect("case-only rename Style.md -> style.md");

    let run2 = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run2 generate");
    assert!(run2.status.success(), "{}", stderr_text(&run2));
    let run2_out = stdout_text(&run2);
    assert!(!run2_out.contains("removed"), "stdout: {run2_out}");
    assert!(!run2_out.contains("drifted"), "stdout: {run2_out}");

    assert_eq!(
        fs::read_to_string(&claude_lower).expect("claude style.md must survive"),
        "# Style\n"
    );
    let agy_text = fs::read_to_string(&agy_lower).expect("agy style.md must survive");
    assert!(agy_text.contains("trigger: always_on"));
    assert!(agy_text.contains("# Style"));

    let manifest_path = tmp.path().join("data").join("state-manifest.json");
    let manifest2 =
        StateManifest::from_json_str(&fs::read_to_string(&manifest_path).expect("read manifest2"))
            .expect("parse manifest2");
    assert!(manifest2.entries.contains_key(&claude_lower));
    assert!(manifest2.entries.contains_key(&agy_lower));
    assert!(!manifest2.entries.contains_key(&claude_upper));
    assert!(!manifest2.entries.contains_key(&agy_upper));

    // Case-only rename accompanied by a content update must not report drift or keep old entry.
    fs::rename(
        store.join("rules").join("style.md"),
        store.join("rules").join("STYLE.md"),
    )
    .expect("case-only rename style.md -> STYLE.md");
    write_store_file(&store, "rules/STYLE.md", b"# Style v2\n").expect("update STYLE.md");

    let run3 = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run3 generate");
    assert!(run3.status.success(), "{}", stderr_text(&run3));
    let run3_out = stdout_text(&run3);
    assert!(!run3_out.contains("removed"), "stdout: {run3_out}");
    assert!(!run3_out.contains("drifted"), "stdout: {run3_out}");

    let claude_caps = tmp.path().join(".claude").join("rules").join("STYLE.md");
    assert_eq!(
        fs::read_to_string(&claude_caps).expect("claude STYLE.md must exist"),
        "# Style v2\n"
    );
    let manifest3 =
        StateManifest::from_json_str(&fs::read_to_string(&manifest_path).expect("read manifest3"))
            .expect("parse manifest3");
    assert!(manifest3.entries.contains_key(&claude_caps));
    assert!(!manifest3.entries.contains_key(&claude_lower));
}

#[test]
fn legacy_v1_manifest_upgrades_as_fresh_while_future_version_fails() {
    let tmp = TempDir::new().expect("create temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_store_file(&store, "rules/fresh.md", b"# Fresh\n").expect("write rule");

    let data_dir = tmp.path().join("data");
    fs::create_dir_all(&data_dir).expect("mkdir data");
    let manifest_path = data_dir.join("state-manifest.json");
    fs::write(
        &manifest_path,
        r#"{
  "version": 1,
  "machine": "workstation",
  "entries": {
    "/tmp/old.md": {
      "harness": "claude",
      "sources": ["rules/old.md"],
      "content_hash": "deadbeef",
      "claude_hooks": {}
    }
  }
}
"#,
    )
    .expect("write legacy v1 manifest");

    let upgrade_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate on v1 manifest");
    assert!(
        upgrade_out.status.success(),
        "{}",
        stderr_text(&upgrade_out)
    );
    let upgraded =
        StateManifest::from_json_str(&fs::read_to_string(&manifest_path).expect("read upgraded"))
            .expect("parse upgraded manifest");
    assert_eq!(upgraded.version, zaino_config::STATE_MANIFEST_VERSION);
    assert!(
        upgraded
            .entries
            .contains_key(&tmp.path().join(".claude").join("rules").join("fresh.md"))
    );

    let future_json = fs::read_to_string(&manifest_path)
        .expect("read manifest")
        .replacen(
            &format!("\"version\": {}", zaino_config::STATE_MANIFEST_VERSION),
            "\"version\": 99",
            1,
        );
    fs::write(&manifest_path, future_json).expect("write v99 manifest");
    let future_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate on v99 manifest");
    assert!(
        !future_out.status.success(),
        "future manifest version must fail"
    );
    assert!(stderr_text(&future_out).contains("99"));
}
