use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::{Value, json};
use tempfile::TempDir;
use zaino_config::{StateManifest, canonical_json_hash, parse_markdown_document};
use zaino_daemon::{
    DaemonPaths, ENV_CONFIG_DIR, ENV_DATA_DIR, ENV_HOME, ENV_MACHINE, ENV_NATIVE_CONFIG_DIR,
    ENV_ROLE, ENV_STORE_DIR, NativeDriftState, PathOverrides, detect_drift,
};

fn daemon_cmd(tmp: &TempDir) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_zaino-daemon"));
    cmd.env_remove(ENV_HOME)
        .env_remove(ENV_STORE_DIR)
        .env_remove(ENV_CONFIG_DIR)
        .env_remove(ENV_DATA_DIR)
        .env_remove(ENV_MACHINE)
        .env_remove(ENV_ROLE)
        .env_remove(ENV_NATIVE_CONFIG_DIR)
        .env(ENV_HOME, tmp.path())
        .env(ENV_CONFIG_DIR, tmp.path().join("config"))
        .env(ENV_DATA_DIR, tmp.path().join("data"));
    cmd
}

fn daemon_paths(tmp: &TempDir) -> DaemonPaths {
    let res = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(tmp.path().to_path_buf()),
        store_dir: Some(tmp.path().join(".zaino")),
        config_dir: Some(tmp.path().join("config")),
        data_dir: Some(tmp.path().join("data")),
        ..PathOverrides::default()
    });
    assert!(res.is_ok(), "resolve daemon paths: {res:?}");
    match res {
        Ok(paths) => paths,
        Err(_) => unreachable!(),
    }
}

fn stdout_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn write_store_file(store_root: &Path, rel: &str, content: &[u8]) {
    let path = store_root.join(rel);
    if let Some(parent) = path.parent() {
        let dir_res = fs::create_dir_all(parent);
        assert!(dir_res.is_ok(), "create store parent: {dir_res:?}");
    }
    let write_res = fs::write(path, content);
    assert!(write_res.is_ok(), "write store file: {write_res:?}");
}

fn write_native_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        let dir_res = fs::create_dir_all(parent);
        assert!(dir_res.is_ok(), "create native parent: {dir_res:?}");
    }
    let write_res = fs::write(path, content);
    assert!(write_res.is_ok(), "write native file: {write_res:?}");
}

#[test]
fn drift_detection_distinguishes_in_sync_drifted_and_unmanaged_for_standalone_and_partial_json() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_store_file(
        &store,
        "rules/00-core.md",
        b"---\nroot: true\n---\n# Core\n",
    );
    write_store_file(&store, "rules/clean.md", b"# Clean Rule\n");
    write_store_file(
        &store,
        "mcp/demo.toml",
        b"transport = \"stdio\"\ncommand = \"npx\"\n",
    );
    write_store_file(
        &store,
        "settings.toml",
        b"default_policy = \"standard-dev\"\n\n[claude]\nmodel = \"sonnet\"\n\n[agy]\ntheme = \"dark\"\n",
    );

    let gen_out = super::with_fixture_approval(daemon_cmd(&tmp).arg("generate"), daemon_cmd(&tmp))
        .expect("generate");
    assert!(gen_out.status.success(), "{}", stderr_text(&gen_out));

    let claude_md = tmp.path().join(".claude").join("CLAUDE.md");
    let clean_rule = tmp.path().join(".claude").join("rules").join("clean.md");
    let claude_json = tmp.path().join(".claude.json");
    let claude_settings = tmp.path().join(".claude").join("settings.json");
    let agy_config = tmp
        .path()
        .join(".gemini")
        .join("config")
        .join("config.json");

    // Mutate only undeclared runtime/UI keys in partial JSON files; Drift must remain empty.
    for (path, extra_key, extra_val) in [
        (&claude_json, "numStartups", json!(42)),
        (&claude_settings, "uiTheme", json!("dark-daltonized")),
        (&agy_config, "telemetry", json!(false)),
    ] {
        let mut obj: Value = serde_json::from_str(&fs::read_to_string(path).expect("read json"))
            .expect("parse json");
        obj.as_object_mut()
            .expect("json object")
            .insert(extra_key.to_owned(), extra_val);
        fs::write(
            path,
            format!("{}\n", serde_json::to_string_pretty(&obj).expect("pretty")),
        )
        .expect("write json with runtime key");
    }

    let paths = daemon_paths(&tmp);
    let initial_report = detect_drift(&paths).expect("detect drift with runtime keys");
    assert!(
        initial_report.drifted.is_empty(),
        "undeclared runtime keys must not trigger drift: {:?}",
        initial_report.drifted
    );
    assert!(
        initial_report
            .in_sync
            .iter()
            .any(|s| s.path == claude_md && s.state == NativeDriftState::InSync)
    );
    assert!(
        initial_report
            .in_sync
            .iter()
            .any(|s| s.path == claude_json && s.state == NativeDriftState::InSync)
    );

    // Introduce local Drift in standalone + owned JSON sections, plus an Unmanaged native file.
    fs::write(&claude_md, "# Hand-edited CLAUDE.md\n").expect("edit CLAUDE.md");

    let mut cj: Value =
        serde_json::from_str(&fs::read_to_string(&claude_json).expect("read .claude.json"))
            .expect("parse .claude.json");
    cj["mcpServers"]["demo"]["command"] = json!("uvx");
    fs::write(
        &claude_json,
        format!("{}\n", serde_json::to_string_pretty(&cj).expect("pretty")),
    )
    .expect("write drifted .claude.json");

    let mut cs: Value =
        serde_json::from_str(&fs::read_to_string(&claude_settings).expect("read settings.json"))
            .expect("parse settings.json");
    cs["permissions"]["defaultMode"] = json!("plan");
    fs::write(
        &claude_settings,
        format!("{}\n", serde_json::to_string_pretty(&cs).expect("pretty")),
    )
    .expect("write drifted settings.json");

    let mut ac: Value =
        serde_json::from_str(&fs::read_to_string(&agy_config).expect("read config.json"))
            .expect("parse config.json");
    ac["theme"] = json!("light");
    fs::write(
        &agy_config,
        format!("{}\n", serde_json::to_string_pretty(&ac).expect("pretty")),
    )
    .expect("write drifted config.json");

    let unmanaged_rule = tmp
        .path()
        .join(".claude")
        .join("rules")
        .join("hand-written.md");
    write_native_file(&unmanaged_rule, "# Unmanaged hand-written rule\n");

    let report = detect_drift(&paths).expect("detect drift after edits");
    assert!(
        report
            .in_sync
            .iter()
            .any(|s| s.path == clean_rule && s.state == NativeDriftState::InSync),
        "clean.md should be InSync: {:?}",
        report.in_sync
    );

    for expected_drifted in [&claude_md, &claude_json, &claude_settings, &agy_config] {
        assert!(
            report
                .drifted
                .iter()
                .any(|s| &s.path == expected_drifted && s.state == NativeDriftState::Drifted),
            "expected {} to be Drifted: {:?}",
            expected_drifted.display(),
            report.drifted
        );
    }
    let cj_status = report
        .drifted
        .iter()
        .find(|s| s.path == claude_json)
        .expect(".claude.json status");
    assert_eq!(cj_status.drifted_sections, vec!["mcpServers".to_owned()]);

    assert!(
        report
            .unmanaged
            .iter()
            .any(|s| s.path == unmanaged_rule && s.state == NativeDriftState::Unmanaged),
        "expected {} to be Unmanaged: {:?}",
        unmanaged_rule.display(),
        report.unmanaged
    );
}

#[test]
fn generate_skips_drifted_standalone_and_partial_json_files_and_reports_paths() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_store_file(&store, "rules/drifted.md", b"# Original\n");
    write_store_file(&store, "rules/clean.md", b"# Clean v1\n");
    write_store_file(
        &store,
        "mcp/demo.toml",
        b"transport = \"stdio\"\ncommand = \"npx\"\n",
    );

    let first = super::with_fixture_approval(daemon_cmd(&tmp).arg("generate"), daemon_cmd(&tmp))
        .expect("first");
    assert!(first.status.success(), "{}", stderr_text(&first));

    let drifted_rule = tmp.path().join(".claude").join("rules").join("drifted.md");
    let clean_rule = tmp.path().join(".claude").join("rules").join("clean.md");
    let claude_json = tmp.path().join(".claude.json");

    fs::write(&drifted_rule, "# Hand edit in native file\n").expect("edit drifted.md");
    let mut cj: Value =
        serde_json::from_str(&fs::read_to_string(&claude_json).expect("read .claude.json"))
            .expect("parse .claude.json");
    cj["mcpServers"]["demo"]["command"] = json!("custom-bin");
    fs::write(
        &claude_json,
        format!("{}\n", serde_json::to_string_pretty(&cj).expect("pretty")),
    )
    .expect("edit .claude.json");

    // Update all Store entries, then run generate without --overwrite.
    write_store_file(&store, "rules/drifted.md", b"# Store v2\n");
    write_store_file(&store, "rules/clean.md", b"# Clean v2\n");
    write_store_file(&store, "mcp/demo.toml", b"command = \"node\"\n");

    let second = daemon_cmd(&tmp).arg("generate").output().expect("second");
    assert!(second.status.success(), "{}", stderr_text(&second));
    let out = stdout_text(&second);

    assert!(out.contains(&drifted_rule.display().to_string()), "{out}");
    assert!(out.contains(&claude_json.display().to_string()), "{out}");

    assert_eq!(
        fs::read_to_string(&drifted_rule).expect("read drifted.md"),
        "# Hand edit in native file\n"
    );
    let cj_after: Value =
        serde_json::from_str(&fs::read_to_string(&claude_json).expect("read .claude.json"))
            .expect("parse .claude.json");
    assert_eq!(
        cj_after["mcpServers"]["demo"]["command"],
        json!("custom-bin")
    );
    assert_eq!(
        fs::read_to_string(&clean_rule).expect("read clean.md"),
        "# Clean v2\n"
    );
}

#[test]
fn deleting_store_entry_preserves_drifted_native_file_and_reports_it() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_store_file(&store, "rules/keep-drifted.md", b"# Original\n");
    write_store_file(&store, "rules/delete-clean.md", b"# Clean\n");

    let first = daemon_cmd(&tmp).arg("generate").output().expect("first");
    assert!(first.status.success(), "{}", stderr_text(&first));

    let drifted_path = tmp
        .path()
        .join(".claude")
        .join("rules")
        .join("keep-drifted.md");
    let clean_path = tmp
        .path()
        .join(".claude")
        .join("rules")
        .join("delete-clean.md");
    fs::write(&drifted_path, "# Hand edited before delete\n").expect("edit drifted rule");

    fs::remove_file(store.join("rules/keep-drifted.md")).expect("remove keep-drifted");
    fs::remove_file(store.join("rules/delete-clean.md")).expect("remove delete-clean");

    let second = daemon_cmd(&tmp).arg("generate").output().expect("second");
    assert!(second.status.success(), "{}", stderr_text(&second));
    let out = stdout_text(&second);

    assert!(drifted_path.exists(), "drifted native file must survive");
    assert!(!clean_path.exists(), "clean stale file must be deleted");
    assert!(out.contains(&drifted_path.display().to_string()), "{out}");
}

#[test]
fn deleting_store_entry_preserves_drifted_partial_json_section_and_reports_it() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_store_file(
        &store,
        "mcp/demo.toml",
        b"transport = \"stdio\"\ncommand = \"npx\"\n",
    );

    let first = super::with_fixture_approval(daemon_cmd(&tmp).arg("generate"), daemon_cmd(&tmp))
        .expect("first");
    assert!(first.status.success(), "{}", stderr_text(&first));

    let claude_json = tmp.path().join(".claude.json");
    let mut edited: Value =
        serde_json::from_str(&fs::read_to_string(&claude_json).expect("read .claude.json"))
            .expect("parse .claude.json");
    edited["mcpServers"]["demo"]["command"] = json!("hand-edited-cmd");
    edited["numStartups"] = json!(3);
    fs::write(
        &claude_json,
        format!(
            "{}\n",
            serde_json::to_string_pretty(&edited).expect("pretty")
        ),
    )
    .expect("drift .claude.json");

    fs::remove_file(store.join("mcp/demo.toml")).expect("delete Store MCP entry");

    let second = daemon_cmd(&tmp).arg("generate").output().expect("second");
    assert!(second.status.success(), "{}", stderr_text(&second));
    let out = stdout_text(&second);
    assert!(
        out.contains("Skipped drifted file:") && out.contains(&claude_json.display().to_string()),
        "deleted entry with a drifted section must be reported: {out}"
    );

    let after: Value =
        serde_json::from_str(&fs::read_to_string(&claude_json).expect("read .claude.json"))
            .expect("parse .claude.json");
    assert_eq!(
        after["mcpServers"]["demo"]["command"],
        json!("hand-edited-cmd"),
        "drifted section must survive Store deletion"
    );
    assert_eq!(after["numStartups"], json!(3));

    let manifest = read_state_manifest(&tmp);
    let entry = manifest
        .entries
        .get(&claude_json)
        .expect("drifted partial JSON section must stay owned");
    assert!(
        entry
            .owned_sections
            .as_ref()
            .is_some_and(|sections| sections.contains_key("mcpServers")),
        "drifted section ownership must remain: {entry:?}"
    );

    let report = detect_drift(&daemon_paths(&tmp)).expect("detect drift after delete");
    let status = report
        .drifted
        .iter()
        .find(|status| status.path == claude_json)
        .expect("deleted drifted section must still report drift");
    assert_eq!(status.drifted_sections, vec!["mcpServers".to_owned()]);

    let overwrite = daemon_cmd(&tmp)
        .arg("generate")
        .arg("--overwrite")
        .arg(&claude_json)
        .output()
        .expect("generate --overwrite");
    assert!(overwrite.status.success(), "{}", stderr_text(&overwrite));
    let cleaned: Value =
        serde_json::from_str(&fs::read_to_string(&claude_json).expect("read .claude.json"))
            .expect("parse .claude.json");
    assert!(cleaned["mcpServers"].get("demo").is_none());
    assert_eq!(cleaned["numStartups"], json!(3));
    assert!(
        !read_state_manifest(&tmp).entries.contains_key(&claude_json),
        "force clean must drop the stale partial JSON entry"
    );
}

#[test]
fn generate_overwrite_accepts_relative_and_parent_dir_paths() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_store_file(
        &store,
        "rules/00-core.md",
        b"---\nroot: true\n---\n# Store Core\n",
    );
    let claude_md = tmp.path().join(".claude").join("CLAUDE.md");
    write_native_file(&claude_md, "# Hand-written existing CLAUDE.md\n");
    fs::create_dir_all(tmp.path().join(".claude").join("rules")).expect("create native rules dir");

    let first = daemon_cmd(&tmp).arg("generate").output().expect("first");
    assert!(first.status.success(), "{}", stderr_text(&first));
    assert!(stdout_text(&first).contains("Skipped unmanaged file:"));

    let relative = daemon_cmd(&tmp)
        .current_dir(tmp.path())
        .args(["generate", "--overwrite", ".claude/CLAUDE.md"])
        .output()
        .expect("generate --overwrite with relative path");
    assert!(relative.status.success(), "{}", stderr_text(&relative));
    assert!(
        fs::read_to_string(&claude_md)
            .expect("read relative overwrite CLAUDE.md")
            .contains("# Store Core")
    );

    fs::write(&claude_md, "# Hand edited again\n").expect("drift CLAUDE.md again");

    let parent_dir = daemon_cmd(&tmp)
        .current_dir(tmp.path())
        .args(["generate", "--overwrite", ".claude/rules/../CLAUDE.md"])
        .output()
        .expect("generate --overwrite with .. path");
    assert!(parent_dir.status.success(), "{}", stderr_text(&parent_dir));
    assert!(
        fs::read_to_string(&claude_md)
            .expect("read parent-dir overwrite CLAUDE.md")
            .contains("# Store Core")
    );
}

#[test]
fn generate_overwrite_restores_store_version_for_standalone_and_partial_json_and_clears_drift() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_store_file(
        &store,
        "rules/00-core.md",
        b"---\nroot: true\n---\n# Store Core\n",
    );
    write_store_file(
        &store,
        "mcp/demo.toml",
        b"transport = \"stdio\"\ncommand = \"npx\"\n",
    );

    let first = super::with_fixture_approval(daemon_cmd(&tmp).arg("generate"), daemon_cmd(&tmp))
        .expect("first");
    assert!(first.status.success(), "{}", stderr_text(&first));

    let claude_md = tmp.path().join(".claude").join("CLAUDE.md");
    let claude_json = tmp.path().join(".claude.json");

    fs::write(&claude_md, "# Drifted CLAUDE.md\n").expect("drift CLAUDE.md");
    let mut cj: Value =
        serde_json::from_str(&fs::read_to_string(&claude_json).expect("read .claude.json"))
            .expect("parse .claude.json");
    cj.as_object_mut()
        .expect("obj")
        .insert("numStartups".to_owned(), json!(7));
    cj["mcpServers"]["demo"]["command"] = json!("drifted-cmd");
    fs::write(
        &claude_json,
        format!("{}\n", serde_json::to_string_pretty(&cj).expect("pretty")),
    )
    .expect("drift .claude.json");

    let overwrite_out = daemon_cmd(&tmp)
        .arg("generate")
        .arg("--overwrite")
        .arg(&claude_md)
        .arg("--overwrite")
        .arg(&claude_json)
        .output()
        .expect("generate --overwrite");
    assert!(
        overwrite_out.status.success(),
        "{}",
        stderr_text(&overwrite_out)
    );

    assert!(
        fs::read_to_string(&claude_md)
            .expect("read restored CLAUDE.md")
            .contains("# Store Core")
    );
    let restored_cj: Value = serde_json::from_str(
        &fs::read_to_string(&claude_json).expect("read restored .claude.json"),
    )
    .expect("parse restored .claude.json");
    assert_eq!(restored_cj["mcpServers"]["demo"]["command"], json!("npx"));
    assert_eq!(restored_cj["numStartups"], json!(7));

    let report = detect_drift(&daemon_paths(&tmp)).expect("detect drift after overwrite");
    assert!(
        report.drifted.is_empty(),
        "drift should be cleared: {report:?}"
    );
}

#[test]
fn import_path_adopts_drifted_standalone_and_partial_json_and_clears_drift() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_store_file(
        &store,
        "rules/claude.md",
        b"---\nroot: true\nharness: claude\n---\n# Original\n",
    );
    write_store_file(
        &store,
        "mcp/demo.toml",
        b"harnesses = [\"claude\"]\ntransport = \"stdio\"\ncommand = \"npx\"\n",
    );

    let first = super::with_fixture_approval(daemon_cmd(&tmp).arg("generate"), daemon_cmd(&tmp))
        .expect("first");
    assert!(first.status.success(), "{}", stderr_text(&first));

    let claude_md = tmp.path().join(".claude").join("CLAUDE.md");
    let claude_json = tmp.path().join(".claude.json");

    fs::write(&claude_md, "# Adopted native edit\n").expect("edit CLAUDE.md");
    let mut cj: Value =
        serde_json::from_str(&fs::read_to_string(&claude_json).expect("read .claude.json"))
            .expect("parse .claude.json");
    cj.as_object_mut()
        .expect("obj")
        .insert("numStartups".to_owned(), json!(11));
    cj["mcpServers"]["demo"]["command"] = json!("adopted-bin");
    fs::write(
        &claude_json,
        format!("{}\n", serde_json::to_string_pretty(&cj).expect("pretty")),
    )
    .expect("edit .claude.json");

    let import_md = daemon_cmd(&tmp)
        .arg("import")
        .arg(&claude_md)
        .arg("--non-interactive")
        .output()
        .expect("import CLAUDE.md");
    assert!(import_md.status.success(), "{}", stderr_text(&import_md));

    let import_cj = daemon_cmd(&tmp)
        .arg("import")
        .arg(&claude_json)
        .arg("--non-interactive")
        .output()
        .expect("import .claude.json");
    assert!(import_cj.status.success(), "{}", stderr_text(&import_cj));

    assert!(
        fs::read_to_string(store.join("rules/claude.md"))
            .expect("read store claude.md")
            .contains("# Adopted native edit")
    );
    assert!(
        fs::read_to_string(store.join("mcp/demo.toml"))
            .expect("read store demo.toml")
            .contains("adopted-bin")
    );

    let report = detect_drift(&daemon_paths(&tmp)).expect("detect drift after adopt");
    assert!(
        report.drifted.is_empty(),
        "drift should be cleared: {report:?}"
    );

    let regen = daemon_cmd(&tmp).arg("generate").output().expect("regen");
    assert!(regen.status.success(), "{}", stderr_text(&regen));
    let regen_out = stdout_text(&regen);
    assert!(!regen_out.contains("Skipped drifted"), "{regen_out}");
    assert!(
        fs::read_to_string(&claude_md)
            .expect("read CLAUDE.md after regen")
            .contains("# Adopted native edit")
    );
    let cj_after: Value =
        serde_json::from_str(&fs::read_to_string(&claude_json).expect("read .claude.json"))
            .expect("parse .claude.json");
    assert_eq!(
        cj_after["mcpServers"]["demo"]["command"],
        json!("adopted-bin")
    );
    assert_eq!(cj_after["numStartups"], json!(11));
}

#[test]
fn first_generate_skips_unmanaged_native_file_and_reports_it_until_overwritten() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let claude_md = tmp.path().join(".claude").join("CLAUDE.md");
    write_native_file(&claude_md, "# Hand-written existing CLAUDE.md\n");

    let store = tmp.path().join(".zaino");
    write_store_file(
        &store,
        "rules/00-core.md",
        b"---\nroot: true\n---\n# Zaino Core\n",
    );

    let first = daemon_cmd(&tmp).arg("generate").output().expect("first");
    assert!(first.status.success(), "{}", stderr_text(&first));
    let out = stdout_text(&first);

    assert!(out.contains("Skipped unmanaged file:"), "{out}");
    assert!(out.contains(&claude_md.display().to_string()), "{out}");
    assert_eq!(
        fs::read_to_string(&claude_md).expect("read untouched unmanaged CLAUDE.md"),
        "# Hand-written existing CLAUDE.md\n"
    );

    let report_before = detect_drift(&daemon_paths(&tmp)).expect("detect unmanaged");
    assert!(
        report_before
            .unmanaged
            .iter()
            .any(|s| s.path == claude_md && s.state == NativeDriftState::Unmanaged)
    );

    let overwrite = daemon_cmd(&tmp)
        .arg("generate")
        .arg("--overwrite")
        .arg(&claude_md)
        .output()
        .expect("generate --overwrite");
    assert!(overwrite.status.success(), "{}", stderr_text(&overwrite));

    assert!(
        fs::read_to_string(&claude_md)
            .expect("read overwritten CLAUDE.md")
            .contains("# Zaino Core")
    );
    let report_after = detect_drift(&daemon_paths(&tmp)).expect("detect in-sync");
    assert!(
        report_after
            .in_sync
            .iter()
            .any(|s| s.path == claude_md && s.state == NativeDriftState::InSync)
    );
    assert_eq!(report_after.unmanaged, Vec::new());
}

#[expect(clippy::expect_used, reason = "test helper")]
fn read_state_manifest(tmp: &TempDir) -> StateManifest {
    let path = tmp.path().join("data").join("state-manifest.json");
    StateManifest::from_json_str(&fs::read_to_string(&path).expect("read state manifest"))
        .expect("parse state manifest")
}

#[test]
fn detect_drift_reports_unmanaged_agy_config_files() {
    let tmp = TempDir::new().expect("temp dir");
    let agy_root = tmp.path().join(".gemini").join("config");
    let agents_md = agy_root.join("AGENTS.md");
    let custom_rule = agy_root.join("rules").join("custom.md");
    write_native_file(&agents_md, "# Hand-written agy root\n");
    write_native_file(&custom_rule, "# Hand-written agy rule\n");

    let report = detect_drift(&daemon_paths(&tmp)).expect("detect unmanaged agy files");
    for path in [&agents_md, &custom_rule] {
        assert!(
            report
                .unmanaged
                .iter()
                .any(|s| &s.path == path && s.state == NativeDriftState::Unmanaged),
            "expected {} to be Unmanaged: {:?}",
            path.display(),
            report.unmanaged
        );
    }
}

#[test]
fn first_generate_skips_unmanaged_partial_json_owned_keys_without_overwrite() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_store_file(
        &store,
        "mcp/demo.toml",
        b"transport = \"stdio\"\ncommand = \"npx\"\n",
    );

    let claude_json = tmp.path().join(".claude.json");
    write_native_file(
        &claude_json,
        "{\n  \"mcpServers\": {\"local\": {\"command\": \"local-cmd\"}},\n  \"numStartups\": 5\n}\n",
    );

    let first = daemon_cmd(&tmp).arg("generate").output().expect("first");
    assert!(first.status.success(), "{}", stderr_text(&first));
    let out = stdout_text(&first);
    assert!(out.contains("Skipped unmanaged file:"), "{out}");
    assert!(out.contains(&claude_json.display().to_string()), "{out}");

    let untouched: Value =
        serde_json::from_str(&fs::read_to_string(&claude_json).expect("read .claude.json"))
            .expect("parse .claude.json");
    assert_eq!(
        untouched["mcpServers"]["local"]["command"],
        json!("local-cmd")
    );
    assert!(untouched["mcpServers"].get("demo").is_none());

    let overwrite = super::with_fixture_approval(
        daemon_cmd(&tmp)
            .arg("generate")
            .arg("--overwrite")
            .arg(&claude_json),
        daemon_cmd(&tmp),
    )
    .expect("generate --overwrite");
    assert!(overwrite.status.success(), "{}", stderr_text(&overwrite));

    let replaced: Value =
        serde_json::from_str(&fs::read_to_string(&claude_json).expect("read .claude.json"))
            .expect("parse .claude.json");
    assert_eq!(replaced["mcpServers"]["demo"]["command"], json!("npx"));
    assert!(replaced["mcpServers"].get("local").is_none());
    assert_eq!(replaced["numStartups"], json!(5));
}

#[test]
fn overwrite_stale_partial_json_keeps_manifest_entry_for_errored_sections() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_store_file(
        &store,
        "settings.toml",
        b"[agy]\nalpha = \"one\"\nbeta = \"two\"\n",
    );
    let first = daemon_cmd(&tmp).arg("generate").output().expect("first");
    assert!(first.status.success(), "{}", stderr_text(&first));

    let agy_config = tmp
        .path()
        .join(".gemini")
        .join("config")
        .join("config.json");
    let mut edited: Value =
        serde_json::from_str(&fs::read_to_string(&agy_config).expect("read config.json"))
            .expect("parse config.json");
    edited["alpha"] = json!("changed");
    fs::write(
        &agy_config,
        format!(
            "{}\n",
            serde_json::to_string_pretty(&edited).expect("pretty")
        ),
    )
    .expect("write drifted config.json");

    write_store_file(
        &store,
        "settings.toml",
        b"[agy]\nbeta = \"${MISSING_SETTINGS_VAR}\"\n",
    );
    let overwrite = daemon_cmd(&tmp)
        .arg("generate")
        .arg("--overwrite")
        .arg(&agy_config)
        .output()
        .expect("generate --overwrite with errored section");
    assert!(
        !overwrite.status.success(),
        "entry errors must fail the run: {}",
        stdout_text(&overwrite)
    );

    let after: Value =
        serde_json::from_str(&fs::read_to_string(&agy_config).expect("read config.json"))
            .expect("parse config.json");
    assert!(after.get("alpha").is_none(), "{after}");
    assert_eq!(after["beta"], json!("two"));

    let manifest = read_state_manifest(&tmp);
    let entry = manifest
        .entries
        .get(&agy_config)
        .expect("errored section must stay owned");
    let sections = entry.owned_sections.as_ref().expect("owned sections");
    assert_eq!(sections.keys().cloned().collect::<Vec<_>>(), vec!["beta"]);
}

#[test]
fn import_path_adopts_hooks_sub_entries_and_new_top_level_sections() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_store_file(&store, "settings.toml", b"[claude]\nmodel = \"sonnet\"\n");
    write_store_file(
        &store,
        "hooks/h.toml",
        b"event = \"SessionStart\"\ncommand = \"echo original\"\n",
    );
    let first = super::with_fixture_approval(daemon_cmd(&tmp).arg("generate"), daemon_cmd(&tmp))
        .expect("first");
    assert!(first.status.success(), "{}", stderr_text(&first));

    let settings_json = tmp.path().join(".claude").join("settings.json");
    let mut edited: Value =
        serde_json::from_str(&fs::read_to_string(&settings_json).expect("read settings.json"))
            .expect("parse settings.json");
    edited["hooks"]["SessionStart"][0]["hooks"][0]["command"] = json!("echo adopted");
    edited["statusLine"] = json!({"type": "command", "command": "status"});
    fs::write(
        &settings_json,
        format!(
            "{}\n",
            serde_json::to_string_pretty(&edited).expect("pretty")
        ),
    )
    .expect("write adopted settings.json");

    let import = daemon_cmd(&tmp)
        .arg("import")
        .arg(&settings_json)
        .arg("--non-interactive")
        .output()
        .expect("import settings.json");
    assert!(import.status.success(), "{}", stderr_text(&import));

    let adopted_handler = &edited["hooks"]["SessionStart"][0]["hooks"][0];
    let expected_hash = canonical_json_hash(adopted_handler).expect("hash adopted hook");
    let manifest = read_state_manifest(&tmp);
    let entry = manifest
        .entries
        .get(&settings_json)
        .expect("settings entry");
    assert!(
        entry
            .owned_sections
            .as_ref()
            .is_some_and(|sections| sections.contains_key("statusLine")),
        "newly present section must be owned: {:?}",
        entry.owned_sections
    );
    assert_eq!(
        entry
            .owned_sub_entries
            .as_ref()
            .and_then(|sections| sections.get("hooks"))
            .and_then(|hooks| hooks.get("h"))
            .map(|sub| sub.content_hash.clone()),
        Some(expected_hash)
    );

    let report = detect_drift(&daemon_paths(&tmp)).expect("detect drift after adopt");
    assert!(
        report
            .in_sync
            .iter()
            .any(|s| s.path == settings_json && s.state == NativeDriftState::InSync),
        "settings.json should be InSync: {report:?}"
    );
}

#[test]
fn generate_recognizes_an_imported_native_rule() {
    let tmp = TempDir::new().expect("temp dir");
    let init = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init.status.success(), "{}", stderr_text(&init));

    let rule = tmp.path().join(".claude/rules/imported.md");
    write_native_file(&rule, "# Imported rule\n");
    let import = daemon_cmd(&tmp)
        .arg("import")
        .arg(&rule)
        .arg("--non-interactive")
        .output()
        .expect("import native rule");
    assert!(import.status.success(), "{}", stderr_text(&import));

    let generate = daemon_cmd(&tmp).arg("generate").output().expect("generate");
    assert!(generate.status.success(), "{}", stderr_text(&generate));
    let report = detect_drift(&daemon_paths(&tmp)).expect("detect drift after generate");
    assert!(
        report.in_sync.iter().any(|entry| entry.path == rule),
        "imported rule must stay managed: {report:?}"
    );
}

#[cfg(unix)]
#[test]
fn import_records_the_imported_harness_path_when_sibling_paths_are_symlinked() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let agy_rule = tmp.path().join(".gemini/config/AGENTS.md");
    write_native_file(&agy_rule, "# Shared rule\n");
    let claude_dir = tmp.path().join(".claude");
    fs::create_dir_all(&claude_dir).expect("claude dir");
    let claude_rule = claude_dir.join("CLAUDE.md");
    std::os::unix::fs::symlink(&agy_rule, &claude_rule).expect("symlink claude rule");

    let import = daemon_cmd(&tmp)
        .arg("import")
        .arg(&agy_rule)
        .arg("--non-interactive")
        .output()
        .expect("import agy rule");
    assert!(import.status.success(), "{}", stderr_text(&import));

    let manifest_raw =
        fs::read_to_string(daemon_paths(&tmp).state_manifest_path()).expect("read manifest");
    let manifest = StateManifest::from_json_str(&manifest_raw).expect("parse manifest");
    let entry = manifest
        .entries
        .get(&agy_rule)
        .expect("manifest must key the imported agy path");
    assert_eq!(entry.harness, "agy");
    assert!(
        !manifest.entries.contains_key(&claude_rule),
        "symlinked Claude path must not take over the entry: {manifest_raw}"
    );
}

#[cfg(unix)]
#[test]
fn adopt_updates_only_the_imported_harness_entry_when_sibling_paths_are_symlinked() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_store_file(
        &store,
        "rules/claude.md",
        b"---\nroot: true\nharnesses: [claude]\n---\n# Claude root\n",
    );
    write_store_file(
        &store,
        "rules/agents.md",
        b"---\nroot: true\nharnesses: [agy]\n---\n# Agy root\n",
    );
    let gen_out = daemon_cmd(&tmp).arg("generate").output().expect("generate");
    assert!(gen_out.status.success(), "{}", stderr_text(&gen_out));

    let agy_rule = tmp.path().join(".gemini/config/AGENTS.md");
    let claude_rule = tmp.path().join(".claude/CLAUDE.md");
    fs::remove_file(&claude_rule).expect("remove generated claude rule");
    std::os::unix::fs::symlink(&agy_rule, &claude_rule).expect("symlink claude rule");

    let manifest_path = daemon_paths(&tmp).state_manifest_path();
    let read_manifest = || {
        let raw = fs::read_to_string(&manifest_path).expect("read manifest");
        StateManifest::from_json_str(&raw).expect("parse manifest")
    };
    let before = read_manifest();
    let claude_before = before
        .entries
        .get(&claude_rule)
        .expect("generate must key the claude rule")
        .clone();
    let agy_before = before
        .entries
        .get(&agy_rule)
        .expect("generate must key the agy rule")
        .clone();
    let claude_store_before =
        fs::read_to_string(store.join("rules/claude.md")).expect("read claude store rule");

    let generated_agy = fs::read_to_string(&agy_rule).expect("read generated agy rule");
    fs::write(&agy_rule, format!("{generated_agy}Edited natively.\n")).expect("edit agy rule");
    let import = daemon_cmd(&tmp)
        .arg("import")
        .arg(&agy_rule)
        .arg("--non-interactive")
        .output()
        .expect("adopt agy edit");
    assert!(import.status.success(), "{}", stderr_text(&import));

    let after = read_manifest();
    assert_eq!(
        after.entries.get(&claude_rule),
        Some(&claude_before),
        "claude entry must stay untouched"
    );
    let agy_after = after.entries.get(&agy_rule).expect("agy entry must remain");
    assert_ne!(
        agy_after.content_hash, agy_before.content_hash,
        "agy entry must record the adopted bytes"
    );
    assert_eq!(
        fs::read_to_string(store.join("rules/claude.md")).expect("read claude store rule"),
        claude_store_before,
        "claude Store rule must not receive the agy edit"
    );
    let agy_store = fs::read_to_string(store.join("rules/agents.md")).expect("read agy store rule");
    assert!(
        agy_store.contains("Edited natively."),
        "agy Store rule must receive the edit:\n{agy_store}"
    );
}

#[test]
fn import_path_creates_manifest_entry_when_manifest_is_absent() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let claude_md = tmp.path().join(".claude").join("CLAUDE.md");
    write_native_file(&claude_md, "# Imported before first generate\n");

    let import = daemon_cmd(&tmp)
        .arg("import")
        .arg(&claude_md)
        .arg("--non-interactive")
        .output()
        .expect("import CLAUDE.md");
    assert!(import.status.success(), "{}", stderr_text(&import));

    let report = detect_drift(&daemon_paths(&tmp)).expect("detect drift after import");
    assert!(
        report
            .in_sync
            .iter()
            .any(|s| s.path == claude_md && s.state == NativeDriftState::InSync),
        "imported file must be InSync: {report:?}"
    );
    assert!(
        !report.unmanaged.iter().any(|s| s.path == claude_md),
        "imported file must not stay Unmanaged: {report:?}"
    );
}

#[test]
fn adopt_keeps_frontmatter_and_matching_harness_block_on_append() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store_rule = tmp.path().join(".zaino/rules/git-workflow.md");
    let original_store = "\
---
harnesses: [claude]
---
# Git Workflow

<!-- harness: claude -->
Use gh CLI for GitHub operations.
<!-- /harness -->
";
    write_native_file(&store_rule, original_store);

    let gen_out = daemon_cmd(&tmp).arg("generate").output().expect("generate");
    assert!(gen_out.status.success(), "{}", stderr_text(&gen_out));

    let claude_rule = tmp.path().join(".claude/rules/git-workflow.md");
    let agy_rule = tmp.path().join(".gemini/antigravity/rules/git-workflow.md");
    assert!(claude_rule.exists(), "claude rule must be generated");
    assert!(!agy_rule.exists(), "agy must not get claude-only rule");

    let mut edited_native = fs::read_to_string(&claude_rule).expect("read native claude rule");
    edited_native.push_str("Hand-appended line.\n");
    fs::write(&claude_rule, &edited_native).expect("append to native claude rule");

    let import_out = daemon_cmd(&tmp)
        .arg("import")
        .arg(&claude_rule)
        .arg("--non-interactive")
        .output()
        .expect("adopt claude rule");
    assert!(import_out.status.success(), "{}", stderr_text(&import_out));

    let adopted_store = fs::read_to_string(&store_rule).expect("read adopted store rule");
    let adopted_doc = parse_markdown_document(&adopted_store).expect("parse adopted store rule");
    assert_eq!(
        adopted_doc
            .frontmatter
            .get_string_or_list("harnesses")
            .expect("parse harnesses")
            .as_deref(),
        Some(&["claude".to_owned()][..]),
        "Store must keep the claude harness:\n{adopted_store}"
    );
    assert!(
        adopted_store.contains("<!-- harness: claude -->")
            && adopted_store.contains("<!-- /harness -->"),
        "Store must keep conditional block markers:\n{adopted_store}"
    );
    assert!(
        adopted_store.contains("Hand-appended line."),
        "Store must contain hand-appended line:\n{adopted_store}"
    );

    let regen_out = daemon_cmd(&tmp).arg("generate").output().expect("generate");
    assert!(regen_out.status.success(), "{}", stderr_text(&regen_out));
    assert!(!agy_rule.exists(), "agy must still get no file after adopt");
    assert_eq!(
        fs::read_to_string(&claude_rule).expect("read regenerated native rule"),
        edited_native,
        "generate must reproduce the adopted native bytes"
    );
}

#[test]
fn adopt_of_claude_edit_keeps_agy_conditional_block_unchanged() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store_rule = tmp.path().join(".zaino/rules/mixed.md");
    let original_store = "\
# Mixed Rule

Shared line 1.

<!-- harness: agy -->
Agy-only instruction.
<!-- /harness -->

Shared line 2.
";
    write_native_file(&store_rule, original_store);

    let gen_out = daemon_cmd(&tmp).arg("generate").output().expect("generate");
    assert!(gen_out.status.success(), "{}", stderr_text(&gen_out));

    let claude_rule = tmp.path().join(".claude/rules/mixed.md");
    let native = fs::read_to_string(&claude_rule).expect("read native claude rule");
    assert!(
        !native.contains("Agy-only instruction."),
        "agy block must be stripped in claude output"
    );
    let edited = native.replace("Shared line 1.", "Shared line 1 edited.");
    fs::write(&claude_rule, &edited).expect("write edited claude rule");

    let import_out = daemon_cmd(&tmp)
        .arg("import")
        .arg(&claude_rule)
        .arg("--non-interactive")
        .output()
        .expect("adopt claude edit");
    assert!(import_out.status.success(), "{}", stderr_text(&import_out));

    let adopted_store = fs::read_to_string(&store_rule).expect("read adopted store rule");
    assert!(
        adopted_store.contains("Shared line 1 edited."),
        "Store must contain Claude edit:\n{adopted_store}"
    );
    assert!(
        adopted_store.contains("<!-- harness: agy -->\nAgy-only instruction.\n<!-- /harness -->"),
        "Store must keep agy block unchanged:\n{adopted_store}"
    );

    let regen_out = daemon_cmd(&tmp).arg("generate").output().expect("generate");
    assert!(regen_out.status.success(), "{}", stderr_text(&regen_out));
    assert_eq!(
        fs::read_to_string(&claude_rule).expect("read regenerated native rule"),
        edited,
        "generate must reproduce the adopted native bytes"
    );
}

#[test]
fn adopt_rejects_native_frontmatter_edit_and_leaves_store_unchanged() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    let store_agent = store.join("agents/reviewer.md");
    let original_store = "\
---
name: reviewer
description: Reviews code
---
# Reviewer

Review carefully.
";
    write_store_file(&store, "agents/reviewer.md", original_store.as_bytes());

    let gen_out = daemon_cmd(&tmp).arg("generate").output().expect("generate");
    assert!(gen_out.status.success(), "{}", stderr_text(&gen_out));

    let native_agent = tmp.path().join(".claude/agents/reviewer.md");
    let native = fs::read_to_string(&native_agent).expect("read native agent");
    assert!(native.contains("description: Reviews code"), "{native}");
    fs::write(
        &native_agent,
        native.replace(
            "description: Reviews code",
            "description: Changed code review",
        ),
    )
    .expect("edit native agent frontmatter");

    let import_out = daemon_cmd(&tmp)
        .arg("import")
        .arg(&native_agent)
        .arg("--non-interactive")
        .output()
        .expect("adopt agent with frontmatter edit");
    assert!(
        !import_out.status.success(),
        "frontmatter edit must fail Adopt: {}",
        stdout_text(&import_out)
    );
    let stderr = stderr_text(&import_out);
    assert!(
        stderr.contains("reviewer.md"),
        "error must name the file: {stderr}"
    );
    assert!(
        stderr.contains("frontmatter"),
        "error must explain the frontmatter change: {stderr}"
    );

    assert_eq!(
        fs::read_to_string(&store_agent).expect("read store agent after failed adopt"),
        original_store,
        "Store file must stay unchanged"
    );
}

#[test]
fn adopt_keeps_store_frontmatter_bytes_and_flow_style() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    let store_rule = store.join("rules/flow.md");
    let original_store = "\
---
# keep this YAML comment
harnesses: [claude] # flow style survives
---
# Flow

Original body.
";
    write_store_file(&store, "rules/flow.md", original_store.as_bytes());

    let gen_out = daemon_cmd(&tmp).arg("generate").output().expect("generate");
    assert!(gen_out.status.success(), "{}", stderr_text(&gen_out));

    let native_rule = tmp.path().join(".claude/rules/flow.md");
    let native = fs::read_to_string(&native_rule).expect("read native rule");
    fs::write(
        &native_rule,
        native.replace("Original body.", "Edited body."),
    )
    .expect("edit native body");

    let import_out = daemon_cmd(&tmp)
        .arg("import")
        .arg(&native_rule)
        .arg("--non-interactive")
        .output()
        .expect("adopt rule");
    assert!(import_out.status.success(), "{}", stderr_text(&import_out));

    let adopted = fs::read_to_string(&store_rule).expect("read adopted store rule");
    assert!(
        adopted.contains("# keep this YAML comment\nharnesses: [claude] # flow style survives\n"),
        "frontmatter bytes must survive:\n{adopted}"
    );
    assert!(adopted.contains("Edited body."), "{adopted}");
}

#[test]
fn adopt_keeps_store_crlf_line_endings_and_missing_final_newline() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    let store_rule = store.join("rules/crlf.md");
    let original_store = "---\r\nname: crlf\r\n---\r\n\r\n# CRLF\r\nOriginal body.";
    write_store_file(&store, "rules/crlf.md", original_store.as_bytes());

    let gen_out = daemon_cmd(&tmp).arg("generate").output().expect("generate");
    assert!(gen_out.status.success(), "{}", stderr_text(&gen_out));

    let native_rule = tmp.path().join(".claude/rules/crlf.md");
    let native = fs::read_to_string(&native_rule).expect("read native rule");
    fs::write(
        &native_rule,
        native.replace("Original body.", "Edited body."),
    )
    .expect("edit native body");

    let import_out = daemon_cmd(&tmp)
        .arg("import")
        .arg(&native_rule)
        .arg("--non-interactive")
        .output()
        .expect("adopt rule");
    assert!(import_out.status.success(), "{}", stderr_text(&import_out));

    assert_eq!(
        fs::read_to_string(&store_rule).expect("read adopted store rule"),
        "---\r\nname: crlf\r\n---\r\n\r\n# CRLF\r\nEdited body."
    );
}

#[test]
fn adopt_keeps_bom_and_frontmatter_of_store_file() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store_rule = tmp.path().join(".zaino/rules/bom.md");
    let original_store = "\u{feff}---\nharnesses: [claude]\n---\n\n# BOM\nOriginal body.\n";
    write_native_file(&store_rule, original_store);

    let gen_out = daemon_cmd(&tmp).arg("generate").output().expect("generate");
    assert!(gen_out.status.success(), "{}", stderr_text(&gen_out));

    let native_rule = tmp.path().join(".claude/rules/bom.md");
    let native = fs::read_to_string(&native_rule).expect("read native rule");
    fs::write(
        &native_rule,
        native.replace("Original body.", "Edited body."),
    )
    .expect("edit native body");

    let import_out = daemon_cmd(&tmp)
        .arg("import")
        .arg(&native_rule)
        .arg("--non-interactive")
        .output()
        .expect("adopt rule");
    assert!(import_out.status.success(), "{}", stderr_text(&import_out));

    assert_eq!(
        fs::read_to_string(&store_rule).expect("read adopted store rule"),
        "\u{feff}---\nharnesses: [claude]\n---\n\n# BOM\nEdited body.\n",
        "Store must keep its BOM and frontmatter"
    );
}

#[test]
fn import_rejects_root_rule_that_merges_multiple_store_sources() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_store_file(
        &store,
        "rules/claude.md",
        b"---\nroot: true\n---\n# Claude Core\n",
    );
    write_store_file(
        &store,
        "rules/shared.md",
        b"---\nroot: true\n---\n# Shared Core\n",
    );

    let gen_out = daemon_cmd(&tmp).arg("generate").output().expect("generate");
    assert!(gen_out.status.success(), "{}", stderr_text(&gen_out));

    let claude_md = tmp.path().join(".claude").join("CLAUDE.md");
    let native = fs::read_to_string(&claude_md).expect("read CLAUDE.md");
    fs::write(&claude_md, format!("{native}Appended line.\n")).expect("append to CLAUDE.md");

    let import_out = daemon_cmd(&tmp)
        .arg("import")
        .arg(&claude_md)
        .arg("--non-interactive")
        .output()
        .expect("import CLAUDE.md");
    assert!(
        !import_out.status.success(),
        "root rule with several Store sources must not be adopted"
    );
    let stderr = stderr_text(&import_out);
    assert!(
        stderr.contains("cannot safely adopt"),
        "error must explain the refused adopt: {stderr}"
    );

    assert_eq!(
        fs::read_to_string(store.join("rules/claude.md")).expect("read claude rule"),
        "---\nroot: true\n---\n# Claude Core\n",
        "Store file must stay unchanged"
    );
    assert_eq!(
        fs::read_to_string(store.join("rules/shared.md")).expect("read shared rule"),
        "---\nroot: true\n---\n# Shared Core\n",
        "other root rule must stay unchanged"
    );
}

#[test]
fn import_adopts_root_rule_with_single_store_source() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_store_file(
        &store,
        "rules/claude.md",
        b"---\nroot: true\n---\n# Root\nBody.\n",
    );

    let gen_out = daemon_cmd(&tmp).arg("generate").output().expect("generate");
    assert!(gen_out.status.success(), "{}", stderr_text(&gen_out));

    let claude_md = tmp.path().join(".claude").join("CLAUDE.md");
    let native = fs::read_to_string(&claude_md).expect("read CLAUDE.md");
    fs::write(&claude_md, format!("{native}Appended line.\n")).expect("append to CLAUDE.md");

    let import_out = daemon_cmd(&tmp)
        .arg("import")
        .arg(&claude_md)
        .arg("--non-interactive")
        .output()
        .expect("import CLAUDE.md");
    assert!(import_out.status.success(), "{}", stderr_text(&import_out));

    let adopted = fs::read_to_string(store.join("rules/claude.md")).expect("read claude rule");
    assert!(adopted.contains("root: true"), "{adopted}");
    assert!(adopted.contains("Appended line."), "{adopted}");
}

fn init_source_adopt_store(tmp: &TempDir) -> std::io::Result<std::path::PathBuf> {
    let output = daemon_cmd(tmp)
        .args(["init", "--machine", "workstation"])
        .output()?;
    assert!(output.status.success(), "{}", stderr_text(&output));
    Ok(tmp.path().join(".zaino"))
}

fn generate_source_adopt_fixture(tmp: &TempDir) -> std::io::Result<()> {
    let mut output = daemon_cmd(tmp).arg("generate").output()?;
    if stderr_text(&output).contains("Pending approval ") {
        // A new MCP or hook command needs approval before generate writes it.
        let approval = daemon_cmd(tmp)
            .args(["approve", "--all", "--yes"])
            .output()?;
        assert!(approval.status.success(), "{}", stderr_text(&approval));
        output = daemon_cmd(tmp).arg("generate").output()?;
    }
    assert!(output.status.success(), "{}", stderr_text(&output));
    Ok(())
}

fn adopt_source(tmp: &TempDir, native: &Path) -> std::io::Result<Output> {
    daemon_cmd(tmp)
        .current_dir(tmp.path())
        .args(["import", "--into-source"])
        .arg(native)
        .output()
}

#[test]
fn adopt_into_source_replaces_only_the_recorded_root_rule() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let store = init_source_adopt_store(&tmp)?;
    let core = b"---\nroot: true\nharnesses: [claude]\n---\n# Original\n";
    write_store_file(&store, "rules/01-core.md", core);
    generate_source_adopt_fixture(&tmp)?;
    let native = Path::new(".claude/CLAUDE.md");
    let edited = "# Edited\n";
    write_native_file(&tmp.path().join(native), edited);

    let output = adopt_source(&tmp, native)?;
    assert!(output.status.success(), "{}", stderr_text(&output));
    assert!(stdout_text(&output).contains("rules/01-core.md"));
    assert_eq!(detect_drift(&daemon_paths(&tmp))?.drifted, []);
    generate_source_adopt_fixture(&tmp)?;
    assert_eq!(fs::read(tmp.path().join(native))?, edited.as_bytes());
    assert_eq!(
        fs::read(store.join("rules/01-core.md"))?,
        b"---\nroot: true\nharnesses: [claude]\n---\n# Edited\n"
    );
    assert_eq!(fs::read_dir(store.join("rules"))?.count(), 1);
    Ok(())
}

#[cfg(unix)]
#[test]
fn adopt_into_source_matches_both_spellings_of_a_linked_ancestor() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let parent = tmp.path().canonicalize()?;
    let real = parent.join("real");
    fs::create_dir(&real)?;
    let link = parent.join("link");
    std::os::unix::fs::symlink(&real, &link)?;
    for record_link in [true, false] {
        let home = tempfile::tempdir_in(if record_link { &link } else { &real })?;
        let store = init_source_adopt_store(&home)?;
        let source = "rules/01-core.md";
        write_store_file(&store, source, b"---\nroot: true\n---\n# Original\n");
        generate_source_adopt_fixture(&home)?;
        let relative = Path::new(".claude/CLAUDE.md");
        write_native_file(&home.path().join(relative), "# Edited\n");
        // A relative argument uses the physical cwd. Pass an absolute alias for the reverse case.
        let argument = if record_link {
            relative.to_owned()
        } else {
            link.join(home.path().strip_prefix(&real)?).join(relative)
        };
        let output = adopt_source(&home, &argument)?;
        assert!(output.status.success(), "{}", stderr_text(&output));
        assert_eq!(
            fs::read(store.join(source))?,
            b"---\nroot: true\n---\n# Edited\n"
        );
        assert_eq!(detect_drift(&daemon_paths(&home))?.drifted, []);
    }
    Ok(())
}

#[test]
fn adopt_into_source_refuses_old_manifest_without_sources() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let store = init_source_adopt_store(&tmp)?;
    write_store_file(
        &store,
        "rules/01-core.md",
        b"---\nroot: true\n---\n# Original\n",
    );
    generate_source_adopt_fixture(&tmp)?;
    let native = tmp.path().join(".claude/CLAUDE.md");
    let manifest = daemon_paths(&tmp).state_manifest_path();
    let mut legacy: Value = serde_json::from_slice(&fs::read(&manifest)?)?;
    for entry in legacy["entries"]
        .as_object_mut()
        .expect("manifest entries")
        .values_mut()
    {
        entry.as_object_mut().expect("entry").remove("sources");
    }
    fs::write(&manifest, serde_json::to_vec(&legacy)?)?;
    assert_eq!(detect_drift(&daemon_paths(&tmp))?.drifted.len(), 0);
    write_native_file(&native, "# Edited\n");
    assert_adopt_refuses_without_writes(
        &tmp,
        &native,
        &[&store.join("rules/01-core.md")],
        "no Store source is recorded",
    )
}

#[test]
fn adopt_into_source_updates_agy_root_rule() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let store = init_source_adopt_store(&tmp)?;
    write_store_file(
        &store,
        "rules/01-core.md",
        b"---\nroot: true\nharnesses: [agy]\n---\n# Original\n",
    );
    generate_source_adopt_fixture(&tmp)?;
    let native = tmp.path().join(".gemini/config/AGENTS.md");
    write_native_file(&native, "# Edited\n");
    let output = adopt_source(&tmp, &native)?;
    assert!(output.status.success(), "{}", stderr_text(&output));
    assert_eq!(
        fs::read(store.join("rules/01-core.md"))?,
        b"---\nroot: true\nharnesses: [agy]\n---\n# Edited\n"
    );
    assert_eq!(fs::read(native)?, b"# Edited\n");
    Ok(())
}

#[test]
fn adopt_into_source_refuses_edited_native_frontmatter_that_cannot_round_trip() -> anyhow::Result<()>
{
    let tmp = TempDir::new()?;
    let store = init_source_adopt_store(&tmp)?;
    let source = "rules/01-core.md";
    write_store_file(&store, source, b"---\nroot: true\n---\n# Original\n");
    generate_source_adopt_fixture(&tmp)?;
    let native = tmp.path().join(".claude/CLAUDE.md");
    write_native_file(&native, "---\nname: native edit\n---\n# Edited\n");
    assert_adopt_refuses_without_writes(
        &tmp,
        &native,
        &[&store.join(source)],
        "cannot reproduce the edited native file losslessly",
    )
}

#[test]
fn adopt_into_source_refuses_concatenated_root_rule() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let store = init_source_adopt_store(&tmp)?;
    for (name, bytes) in [
        (
            "rules/01-core.md",
            b"---\nroot: true\n---\n# First\n".as_slice(),
        ),
        (
            "rules/02-core.md",
            b"---\nroot: true\n---\n# Second\n".as_slice(),
        ),
    ] {
        write_store_file(&store, name, bytes);
    }
    generate_source_adopt_fixture(&tmp)?;
    let native = tmp.path().join(".claude/CLAUDE.md");
    write_native_file(&native, "# Edited concatenation\n");
    assert_adopt_refuses_without_writes(
        &tmp,
        &native,
        &[
            &store.join("rules/01-core.md"),
            &store.join("rules/02-core.md"),
        ],
        "multiple Store sources",
    )
}

#[test]
fn adopt_into_source_preserves_hidden_mixed_line_endings_by_refusing() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let store = init_source_adopt_store(&tmp)?;
    let source = "rules/01-core.md";
    write_store_file(&store, source,
        b"---\r\nroot: true\r\n---\r\n# Original\r\n<!-- harness: agy -->\nHidden body.\n<!-- /harness -->\n");
    generate_source_adopt_fixture(&tmp)?;
    let native = tmp.path().join(".claude/CLAUDE.md");
    write_native_file(&native, "# Edited\n");
    assert_adopt_refuses_without_writes(&tmp, &native, &[&store.join(source)], "mixed line endings")
}

#[test]
fn adopt_into_source_refuses_partial_json_with_foreign_bytes() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let store = init_source_adopt_store(&tmp)?;
    write_store_file(&store, "mcp/demo.toml", b"command = \"demo\"\n");
    generate_source_adopt_fixture(&tmp)?;
    let native = tmp.path().join(".claude.json");
    write_native_file(
        &native,
        "{ \"foreign\" : [1, 2], \"mcpServers\": {\"demo\": {\"command\": \"edited\"}} }\n",
    );
    assert_adopt_refuses_without_writes(
        &tmp,
        &native,
        &[&store.join("mcp/demo.toml")],
        "partially owned JSON sections",
    )
}

#[test]
fn import_without_into_source_still_creates_a_new_root_rule() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let store = init_source_adopt_store(&tmp)?;
    let core = b"---\nroot: true\n---\n# Original\n";
    write_store_file(&store, "rules/01-core.md", core);
    let native = tmp.path().join(".claude/CLAUDE.md");
    write_native_file(&native, "# Native rule\n");
    let output = daemon_cmd(&tmp).arg("import").arg(&native).output()?;
    assert!(output.status.success(), "{}", stderr_text(&output));
    assert_eq!(fs::read(store.join("rules/01-core.md"))?, core);
    assert!(fs::read_to_string(store.join("rules/claude.md"))?.contains("# Native rule"));
    Ok(())
}

#[cfg(windows)]
#[test]
fn adopt_into_source_retries_after_manifest_replacement_is_blocked() -> anyhow::Result<()> {
    use std::os::windows::fs::OpenOptionsExt as _;

    let tmp = TempDir::new()?;
    let store = init_source_adopt_store(&tmp)?;
    let source = store.join("rules/01-core.md");
    write_store_file(
        &store,
        "rules/01-core.md",
        b"---\nroot: true\n---\n# Original\n",
    );
    generate_source_adopt_fixture(&tmp)?;
    let native = tmp.path().join(".claude/CLAUDE.md");
    write_native_file(&native, "# Edited\n");
    let manifest = daemon_paths(&tmp).state_manifest_path();
    let before = fs::read(&manifest)?;
    // Allow readers and writers to open the existing manifest, but deny replacement.
    let locked = fs::OpenOptions::new()
        .read(true)
        .share_mode(0x3)
        .open(&manifest)?;
    let failure = adopt_source(&tmp, &native)?;
    assert!(!failure.status.success());
    assert!(
        stderr_text(&failure).contains("contains the adopted edit, but Drift was not cleared"),
        "{}",
        stderr_text(&failure)
    );
    assert_eq!(fs::read(&manifest)?, before);
    assert_eq!(fs::read(&source)?, b"---\nroot: true\n---\n# Edited\n");
    assert_eq!(fs::read(&native)?, b"# Edited\n");
    drop(locked);

    let retry = adopt_source(&tmp, &native)?;
    assert!(retry.status.success(), "{}", stderr_text(&retry));
    assert!(stdout_text(&retry).contains("(0 bytes)"));
    assert_eq!(detect_drift(&daemon_paths(&tmp))?.drifted, []);
    Ok(())
}

fn assert_adopt_refuses_without_writes(
    tmp: &TempDir,
    native: &Path,
    sources: &[&Path],
    reason: &str,
) -> anyhow::Result<()> {
    let manifest = daemon_paths(tmp).state_manifest_path();
    let before: Vec<_> = sources
        .iter()
        .copied()
        .chain([native, manifest.as_path()])
        .map(|path| fs::read(path).map(|bytes| (path, bytes)))
        .collect::<std::io::Result<_>>()?;
    let output = adopt_source(tmp, native)?;
    assert!(!output.status.success());
    assert!(
        stderr_text(&output).contains(reason),
        "{}",
        stderr_text(&output)
    );
    for (path, bytes) in before {
        assert_eq!(fs::read(path)?, bytes, "{}", path.display());
    }
    Ok(())
}

#[test]
fn import_adopts_agy_skill_named_rules() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_store_file(
        &store,
        "skills/rules/SKILL.md",
        b"---\nharnesses: [agy]\nname: rules\n---\n# Rules skill\n\nOriginal body.\n",
    );

    let gen_out = daemon_cmd(&tmp).arg("generate").output().expect("generate");
    assert!(gen_out.status.success(), "{}", stderr_text(&gen_out));

    let native_skill = tmp.path().join(".gemini/config/skills/rules/SKILL.md");
    let native = fs::read_to_string(&native_skill).expect("read native skill");
    fs::write(
        &native_skill,
        native.replace("Original body.", "Edited body."),
    )
    .expect("edit native skill");

    let import_out = daemon_cmd(&tmp)
        .arg("import")
        .arg(&native_skill)
        .arg("--non-interactive")
        .output()
        .expect("adopt skill");
    assert!(import_out.status.success(), "{}", stderr_text(&import_out));

    let adopted = fs::read_to_string(store.join("skills/rules/SKILL.md")).expect("read skill");
    assert!(adopted.contains("name: rules"), "{adopted}");
    assert!(adopted.contains("Edited body."), "{adopted}");
}

#[test]
fn importing_an_unmanaged_file_keeps_its_own_frontmatter() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_store_file(
        &store,
        "rules/existing.md",
        b"---\nname: store-name\n---\n# Store version\n",
    );

    let native_rule = tmp.path().join(".claude/rules/existing.md");
    write_native_file(
        &native_rule,
        "---\nname: native-name\ndescription: From native\n---\n# Native version\n",
    );

    let import_out = daemon_cmd(&tmp)
        .arg("import")
        .arg(&native_rule)
        .arg("--non-interactive")
        .output()
        .expect("import unmanaged rule");
    assert!(import_out.status.success(), "{}", stderr_text(&import_out));

    let adopted = fs::read_to_string(store.join("rules/existing.md")).expect("read adopted rule");
    assert!(
        adopted.contains("name: native-name"),
        "unmanaged import must keep its own frontmatter:\n{adopted}"
    );
    assert!(adopted.contains("description: From native"), "{adopted}");
    assert!(!adopted.contains("name: store-name"), "{adopted}");
    assert!(adopted.contains("# Native version"), "{adopted}");
}

#[test]
fn adopt_rejects_unmappable_edit_and_leaves_store_unchanged() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store_rule = tmp.path().join(".zaino/rules/unmappable.md");
    let original_store = "\
# Top

<!-- harness: agy -->
Agy-only section.
<!-- /harness -->

# Bottom
";
    write_native_file(&store_rule, original_store);

    let gen_out = daemon_cmd(&tmp).arg("generate").output().expect("generate");
    assert!(gen_out.status.success(), "{}", stderr_text(&gen_out));

    let claude_rule = tmp.path().join(".claude/rules/unmappable.md");
    // Replace the entire file so both anchors around the hidden agy block are gone.
    fs::write(&claude_rule, "# Completely rewritten\n").expect("write unmappable edit");

    let import_out = daemon_cmd(&tmp)
        .arg("import")
        .arg(&claude_rule)
        .arg("--non-interactive")
        .output()
        .expect("run unmappable adopt");
    assert!(!import_out.status.success(), "unmappable adopt must fail");

    let stderr = stderr_text(&import_out);
    assert!(
        stderr.contains("unmappable.md"),
        "error must name the file: {stderr}"
    );
    assert!(
        stderr.contains("generate --overwrite"),
        "error must suggest `generate --overwrite`: {stderr}"
    );

    let store_after = fs::read_to_string(&store_rule).expect("read store rule after failure");
    assert_eq!(
        store_after, original_store,
        "Store file must remain unchanged on unmappable adopt"
    );
}
