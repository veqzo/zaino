use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};
use tempfile::TempDir;
use zaino_daemon::{
    DaemonPaths, ENV_CONFIG_DIR, ENV_DATA_DIR, ENV_HOME, PathOverrides, RebaseConflictError,
    sync_status,
};

mod claude_settings;

fn daemon_cmd(tmp: &TempDir) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_zaino-daemon"));
    cmd.env_clear();
    for key in [
        "PATH",
        "SystemRoot",
        "WINDIR",
        "SystemDrive",
        "COMSPEC",
        "PATHEXT",
        "TEMP",
        "TMP",
        "LANG",
    ] {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }
    cmd.env(ENV_HOME, tmp.path())
        .env(ENV_CONFIG_DIR, tmp.path().join("config"))
        .env(ENV_DATA_DIR, tmp.path().join("data"))
        .env("GIT_AUTHOR_NAME", "Zaino Test")
        .env("GIT_AUTHOR_EMAIL", "zaino-test@example.com")
        .env("GIT_COMMITTER_NAME", "Zaino Test")
        .env("GIT_COMMITTER_EMAIL", "zaino-test@example.com");
    cmd
}

#[expect(clippy::expect_used, reason = "integration test helper")]
pub(super) fn git_cmd(cwd: &Path, args: &[&str]) -> Output {
    let output = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_AUTHOR_NAME", "Zaino Test")
        .env("GIT_AUTHOR_EMAIL", "zaino-test@example.com")
        .env("GIT_COMMITTER_NAME", "Zaino Test")
        .env("GIT_COMMITTER_EMAIL", "zaino-test@example.com")
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

#[expect(clippy::expect_used, reason = "integration test helper")]
pub(super) fn init_bare_remote(dir: &Path) {
    let output = Command::new("git")
        .args(["init", "--bare", "-b", "main"])
        .arg(dir)
        .output()
        .expect("init bare git repo");
    assert!(
        output.status.success(),
        "git init --bare failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[expect(clippy::expect_used, reason = "integration test helper")]
fn write_store_file(store_root: &Path, rel: &str, bytes: &[u8]) {
    let path = store_root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create store parent");
    }
    fs::write(path, bytes).expect("write store file");
}

fn stdout_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn sync_status_reports_unknown_until_a_remote_comparison_exists() -> anyhow::Result<()> {
    let remote = TempDir::new()?;
    let bare = remote.path().join("store.git");
    init_bare_remote(&bare);
    let bare_str = bare
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("bare remote path is not UTF-8"))?;

    let home = TempDir::new()?;
    let init = daemon_cmd(&home)
        .args(["init", "--machine", "alpha", "--remote"])
        .arg(&bare)
        .output()?;
    assert!(init.status.success(), "{}", stderr_text(&init));

    let store = home.path().join(".zaino");
    write_store_file(&store, "rules/core.md", b"# Core Rule\n");
    git_cmd(&store, &["init", "-b", "main"]);
    git_cmd(&store, &["add", "-A"]);
    git_cmd(&store, &["commit", "-m", "local commit"]);
    git_cmd(&store, &["remote", "add", "origin", bare_str]);

    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home.path().to_path_buf()),
        config_dir: Some(home.path().join("config")),
        data_dir: Some(home.path().join("data")),
        ..PathOverrides::default()
    })?;

    let before = sync_status(&paths)?;
    assert!(before.initialized, "{before:?}");
    assert!(before.remote.is_some(), "{before:?}");
    assert!(!before.dirty, "{before:?}");
    assert_eq!((before.ahead, before.behind), (0, 0), "{before:?}");
    assert_eq!(before.state, "unknown", "{before:?}");

    let sync = daemon_cmd(&home).arg("sync").output()?;
    assert!(sync.status.success(), "{}", stderr_text(&sync));

    let after = sync_status(&paths)?;
    assert!(after.initialized, "{after:?}");
    assert!(after.remote.is_some(), "{after:?}");
    assert!(!after.dirty, "{after:?}");
    assert_eq!((after.ahead, after.behind), (0, 0), "{after:?}");
    assert_eq!(after.state, "idle", "{after:?}");
    Ok(())
}

#[test]
fn sync_round_trip_between_two_machines_commits_pulls_pushes_and_generates() {
    let root = TempDir::new().expect("create root temp dir");
    let remote = root.path().join("remote.git");
    init_bare_remote(&remote);
    let remote_str = remote.to_str().expect("utf8 remote path");

    let machine_a = TempDir::new().expect("create machine A");
    let machine_b = TempDir::new().expect("create machine B");

    let init_a = daemon_cmd(&machine_a)
        .args(["init", "--machine", "alpha", "--remote", remote_str])
        .output()
        .expect("init alpha");
    assert!(init_a.status.success(), "{}", stderr_text(&init_a));

    let init_b = daemon_cmd(&machine_b)
        .args(["init", "--machine", "beta", "--remote", remote_str])
        .output()
        .expect("init beta");
    assert!(init_b.status.success(), "{}", stderr_text(&init_b));

    write_store_file(
        &machine_a.path().join(".zaino"),
        "rules/shared.md",
        b"# Shared Rule\n\nFrom alpha.\n",
    );

    let alpha_first_sync = daemon_cmd(&machine_a)
        .arg("sync")
        .output()
        .expect("sync alpha 1");
    assert!(
        alpha_first_sync.status.success(),
        "{}",
        stderr_text(&alpha_first_sync)
    );

    let out_a = stdout_text(&alpha_first_sync);
    assert!(
        out_a.contains("Committed") && out_a.contains("rules/shared.md"),
        "sync output must list committed paths: {out_a}"
    );

    let log_a =
        String::from_utf8_lossy(&git_cmd(&remote, &["log", "-1", "--pretty=%B", "main"]).stdout)
            .into_owned();
    assert!(log_a.contains("alpha"), "commit log missing alpha: {log_a}");
    assert!(
        log_a.contains("rules/shared.md"),
        "commit log missing changed path: {log_a}"
    );
    assert!(
        machine_a
            .path()
            .join(".claude")
            .join("rules")
            .join("shared.md")
            .exists()
    );

    let beta_first_sync = daemon_cmd(&machine_b)
        .arg("sync")
        .output()
        .expect("sync beta 1");
    assert!(
        beta_first_sync.status.success(),
        "{}",
        stderr_text(&beta_first_sync)
    );
    assert_eq!(
        fs::read_to_string(
            machine_b
                .path()
                .join(".claude")
                .join("rules")
                .join("shared.md")
        )
        .expect("read shared.md on beta"),
        "# Shared Rule\n\nFrom alpha.\n"
    );

    write_store_file(
        &machine_b.path().join(".zaino"),
        "rules/from-beta.md",
        b"# Beta Rule\n",
    );
    let beta_second_sync = daemon_cmd(&machine_b)
        .arg("sync")
        .output()
        .expect("sync beta 2");
    assert!(
        beta_second_sync.status.success(),
        "{}",
        stderr_text(&beta_second_sync)
    );

    let log_b =
        String::from_utf8_lossy(&git_cmd(&remote, &["log", "-1", "--pretty=%B", "main"]).stdout)
            .into_owned();
    assert!(log_b.contains("beta"), "commit log missing beta: {log_b}");
    assert!(
        log_b.contains("rules/from-beta.md"),
        "commit log missing beta path: {log_b}"
    );

    let alpha_second_sync = daemon_cmd(&machine_a)
        .arg("sync")
        .output()
        .expect("sync alpha 2");
    assert!(
        alpha_second_sync.status.success(),
        "{}",
        stderr_text(&alpha_second_sync)
    );
    assert_eq!(
        fs::read_to_string(
            machine_a
                .path()
                .join(".claude")
                .join("rules")
                .join("from-beta.md")
        )
        .expect("read from-beta.md on alpha"),
        "# Beta Rule\n"
    );
}

#[test]
fn sync_requires_local_approval_for_a_pushed_hook_change() -> anyhow::Result<()> {
    let remote = TempDir::new()?;
    let bare = remote.path().join("store.git");
    init_bare_remote(&bare);
    let alpha = TempDir::new()?;
    let beta = TempDir::new()?;
    for (home, name) in [(&alpha, "alpha"), (&beta, "beta")] {
        let init = daemon_cmd(home)
            .args(["init", "--machine", name, "--remote"])
            .arg(&bare)
            .output()?;
        assert!(init.status.success(), "{}", stderr_text(&init));
    }

    let set_hook = |command| {
        write_store_file(
            &alpha.path().join(".zaino"),
            "hooks/check.toml",
            format!(
                "harnesses = [\"claude\"]\nevent = \"SessionStart\"\ncommand = \"{command}\"\n"
            )
            .as_bytes(),
        );
    };
    let run = |home, args: &[&str]| -> anyhow::Result<Output> {
        let output = daemon_cmd(home).args(args).output()?;
        assert!(output.status.success(), "{}", stderr_text(&output));
        Ok(output)
    };
    set_hook("echo original-hook");
    run(&alpha, &["sync"])?;
    let first = run(&beta, &["sync"])?;
    assert!(stderr_text(&first).contains("Pending approval"));
    let settings = beta.path().join(".claude/settings.json");
    let first_settings = fs::read_to_string(&settings).unwrap_or_default();
    assert!(!first_settings.contains("original-hook"));
    run(&beta, &["approve", "--all", "--yes"])?;
    run(&beta, &["sync"])?;
    let before = fs::read(&settings)?;
    assert!(String::from_utf8_lossy(&before).contains("original-hook"));

    set_hook("echo changed-hook");
    write_store_file(
        &alpha.path().join(".zaino"),
        "rules/shared.md",
        b"# Pulled rule\n",
    );
    run(&alpha, &["sync"])?;
    run(&alpha, &["approve", "--all", "--yes"])?;
    let blocked = run(&beta, &["sync"])?;
    let pending = stderr_text(&blocked);
    assert!(pending.contains("Pending approval"), "{pending}");
    assert!(
        pending.contains("Old: {\"command\":\"echo original-hook\",\"event\":\"SessionStart\"}"),
        "{pending}"
    );
    assert!(
        pending.contains("New: {\"command\":\"echo changed-hook\",\"event\":\"SessionStart\"}"),
        "{pending}"
    );
    let carried: Value = serde_json::from_slice(&fs::read(&settings)?)?;
    let before: Value = serde_json::from_slice(&before)?;
    assert_eq!(carried, before);
    assert!(beta.path().join(".claude/rules/shared.md").is_file());
    assert!(!beta.path().join(".zaino/command-approvals.json").exists());
    let id = pending
        .lines()
        .find_map(|line| line.strip_prefix("Pending approval "))
        .and_then(|line| line.split_whitespace().next())
        .ok_or_else(|| anyhow::anyhow!("missing approval ID"))?;
    run(&beta, &["approve", id])?;
    let generated = run(&beta, &["sync"])?;
    assert!(!stderr_text(&generated).contains("Pending approval"));
    assert!(fs::read_to_string(&settings)?.contains("changed-hook"));
    assert!(!stderr_text(&run(&beta, &["sync"])?).contains("Pending approval"));
    Ok(())
}

#[test]
fn sync_requires_local_approval_for_pushed_claude_settings() -> anyhow::Result<()> {
    let remote = TempDir::new()?;
    let bare = remote.path().join("store.git");
    init_bare_remote(&bare);
    let alpha = TempDir::new()?;
    let beta = TempDir::new()?;
    for (home, name) in [(&alpha, "alpha"), (&beta, "beta")] {
        let init = daemon_cmd(home)
            .args(["init", "--machine", name, "--remote"])
            .arg(&bare)
            .output()?;
        assert!(init.status.success(), "{}", stderr_text(&init));
    }

    let settings = beta.path().join(".claude/settings.json");
    fs::create_dir_all(
        settings
            .parent()
            .ok_or_else(|| anyhow::anyhow!("settings parent"))?,
    )?;
    fs::write(&settings, r#"{"foreign":true}"#)?;
    let run = |home, args: &[&str]| -> anyhow::Result<Output> {
        let output = daemon_cmd(home).args(args).output()?;
        assert!(output.status.success(), "{}", stderr_text(&output));
        Ok(output)
    };
    write_store_file(
        &alpha.path().join(".zaino"),
        "settings.toml",
        br#"[claude]
spinnerTipsEnabled = false
statusLine = { type = "command", command = "echo fixture-status" }
apiKeyHelper = "echo fixture-api"
awsAuthRefresh = "echo fixture-aws"
otelHeadersHelper = "echo fixture-otel"
futureSetting = { nested = [{ command = "echo fixture-future" }] }

[claude.env]
NODE_OPTIONS = "--require=./fixture.js"
"#,
    );
    run(&alpha, &["sync"])?;
    let pending = stderr_text(&run(&beta, &["sync"])?);
    assert_eq!(pending.matches("Pending approval ").count(), 6, "{pending}");
    for command in ["status", "api", "aws", "otel", "future"] {
        assert!(
            pending.contains(&format!("echo fixture-{command}")),
            "{pending}"
        );
    }
    assert!(pending.contains("NODE_OPTIONS"), "{pending}");
    assert!(!pending.contains("--require"), "{pending}");
    let blocked: Value = serde_json::from_slice(&fs::read(&settings)?)?;
    assert_eq!(
        blocked,
        serde_json::json!({"foreign":true, "spinnerTipsEnabled":false})
    );

    run(&beta, &["approve", "--all", "--yes"])?;
    assert!(!stderr_text(&run(&beta, &["sync"])?).contains("Pending approval"));
    let approved: Value = serde_json::from_slice(&fs::read(&settings)?)?;
    assert_eq!(approved["statusLine"]["command"], "echo fixture-status");
    assert_eq!(approved["apiKeyHelper"], "echo fixture-api");
    assert_eq!(approved["awsAuthRefresh"], "echo fixture-aws");
    assert_eq!(approved["otelHeadersHelper"], "echo fixture-otel");
    assert_eq!(
        approved["futureSetting"]["nested"][0]["command"],
        "echo fixture-future"
    );
    assert_eq!(approved["env"]["NODE_OPTIONS"], "--require=./fixture.js");
    assert_eq!(approved["foreign"], true);

    let store_settings = alpha.path().join(".zaino/settings.toml");
    let changed = fs::read_to_string(&store_settings)?.replace("fixture.js", "changed.js");
    fs::write(store_settings, changed)?;
    run(&alpha, &["sync"])?;
    let pending = stderr_text(&run(&beta, &["sync"])?);
    assert_eq!(pending.matches("Pending approval ").count(), 1, "{pending}");
    let retained: Value = serde_json::from_slice(&fs::read(&settings)?)?;
    assert_eq!(retained, approved);
    Ok(())
}

#[test]
fn sync_skips_and_reports_drifted_native_files_without_overwriting() {
    let root = TempDir::new().expect("create root temp dir");
    let remote = root.path().join("remote.git");
    init_bare_remote(&remote);
    let remote_str = remote.to_str().expect("utf8 remote path");

    let machine_a = TempDir::new().expect("create machine A");
    let machine_b = TempDir::new().expect("create machine B");

    assert!(
        daemon_cmd(&machine_a)
            .args(["init", "--machine", "alpha", "--remote", remote_str])
            .output()
            .expect("init alpha")
            .status
            .success()
    );
    assert!(
        daemon_cmd(&machine_b)
            .args(["init", "--machine", "beta", "--remote", remote_str])
            .output()
            .expect("init beta")
            .status
            .success()
    );

    write_store_file(
        &machine_a.path().join(".zaino"),
        "rules/drift.md",
        b"# Original\n",
    );
    assert!(
        daemon_cmd(&machine_a)
            .arg("sync")
            .output()
            .expect("sync alpha 1")
            .status
            .success()
    );
    assert!(
        daemon_cmd(&machine_b)
            .arg("sync")
            .output()
            .expect("sync beta 1")
            .status
            .success()
    );

    let claude_drift = machine_b
        .path()
        .join(".claude")
        .join("rules")
        .join("drift.md");
    let agy_drift = machine_b
        .path()
        .join(".gemini")
        .join("config")
        .join("rules")
        .join("drift.md");
    fs::write(&claude_drift, "# Local hand edit\n").expect("hand-edit claude native file");

    write_store_file(
        &machine_a.path().join(".zaino"),
        "rules/drift.md",
        b"# Updated from alpha\n",
    );
    assert!(
        daemon_cmd(&machine_a)
            .arg("sync")
            .output()
            .expect("sync alpha 2")
            .status
            .success()
    );

    let sync_b2 = daemon_cmd(&machine_b)
        .arg("sync")
        .output()
        .expect("sync beta 2");
    assert!(sync_b2.status.success(), "{}", stderr_text(&sync_b2));
    let out_b2 = stdout_text(&sync_b2);
    let drift_str = claude_drift.display().to_string();
    assert!(
        out_b2.contains("drifted"),
        "stdout missing drifted: {out_b2}"
    );
    assert!(
        out_b2.contains(&drift_str),
        "stdout missing drifted path `{drift_str}`: {out_b2}"
    );
    assert_eq!(
        fs::read_to_string(&claude_drift).expect("read preserved drifted file"),
        "# Local hand edit\n"
    );
    assert_eq!(
        fs::read_to_string(&agy_drift).expect("read updated non-drifted agy file"),
        "---\ntrigger: always_on\n---\n\n# Updated from alpha\n"
    );
}

#[test]
fn sync_skips_drifted_partial_json_patches_and_reports_them() {
    let root = TempDir::new().expect("create root temp dir");
    let remote = root.path().join("remote.git");
    init_bare_remote(&remote);
    let remote_str = remote.to_str().expect("utf8 remote path");

    let machine_a = TempDir::new().expect("create machine A");
    let machine_b = TempDir::new().expect("create machine B");

    assert!(
        daemon_cmd(&machine_a)
            .args(["init", "--machine", "alpha", "--remote", remote_str])
            .output()
            .expect("init alpha")
            .status
            .success()
    );
    assert!(
        daemon_cmd(&machine_b)
            .args(["init", "--machine", "beta", "--remote", remote_str])
            .output()
            .expect("init beta")
            .status
            .success()
    );

    write_store_file(
        &machine_a.path().join(".zaino"),
        "mcp/demo.toml",
        b"\ncommand = \"npx\"\nargs = [\"-y\", \"demo-mcp\"]\n",
    );
    assert!(
        daemon_cmd(&machine_a)
            .arg("sync")
            .output()
            .expect("sync alpha 1")
            .status
            .success()
    );
    let baseline =
        super::with_fixture_approval(daemon_cmd(&machine_b).arg("sync"), daemon_cmd(&machine_b))
            .expect("approve MCP fixture on beta");
    assert!(baseline.status.success(), "{}", stderr_text(&baseline));
    let claude_json_b = machine_b.path().join(".claude.json");
    let mut hand_edited: Value =
        serde_json::from_str(&fs::read_to_string(&claude_json_b).expect("read beta .claude.json"))
            .expect("parse beta .claude.json");
    hand_edited["mcpServers"]["demo"]["args"] = json!(["-y", "hand-edited"]);
    fs::write(
        &claude_json_b,
        serde_json::to_string_pretty(&hand_edited).expect("serialize hand edit"),
    )
    .expect("hand-edit beta .claude.json");

    write_store_file(
        &machine_a.path().join(".zaino"),
        "mcp/demo.toml",
        b"\ncommand = \"npx\"\nargs = [\"-y\", \"demo-mcp-v2\"]\n",
    );
    assert!(
        daemon_cmd(&machine_a)
            .arg("sync")
            .output()
            .expect("sync alpha 2")
            .status
            .success()
    );

    let sync_b2 = daemon_cmd(&machine_b)
        .arg("sync")
        .output()
        .expect("sync beta 2");
    assert!(sync_b2.status.success(), "{}", stderr_text(&sync_b2));
    let out_b2 = stdout_text(&sync_b2);
    let drift_str = claude_json_b.display().to_string();
    assert!(
        out_b2.contains("drifted"),
        "stdout missing drifted: {out_b2}"
    );
    assert!(
        out_b2.contains(&drift_str),
        "stdout missing drifted path `{drift_str}`: {out_b2}"
    );

    let after_sync: Value = serde_json::from_str(
        &fs::read_to_string(&claude_json_b).expect("read .claude.json after sync"),
    )
    .expect("parse .claude.json after sync");
    assert_eq!(
        after_sync["mcpServers"]["demo"]["args"],
        json!(["-y", "hand-edited"]),
        "hand-edited MCP entry must be preserved"
    );
}

#[test]
fn rebase_conflict_error_without_known_files_does_not_print_an_empty_list() {
    let error = RebaseConflictError {
        files: Vec::new(),
        store_root: PathBuf::from("/tmp/store"),
    };

    let text = error.to_string();

    assert!(
        !text.contains("Conflicting files:"),
        "empty conflict list must not be printed: {text}"
    );
    assert!(
        text.contains("did not report any conflicting files"),
        "missing empty-conflict explanation: {text}"
    );
}

#[test]
fn sync_refuses_to_start_while_a_rebase_is_in_progress() {
    let root = TempDir::new().expect("create root temp dir");
    let remote = root.path().join("remote.git");
    init_bare_remote(&remote);
    let remote_str = remote.to_str().expect("utf8 remote path");

    let machine_a = TempDir::new().expect("create machine A");
    let machine_b = TempDir::new().expect("create machine B");

    assert!(
        daemon_cmd(&machine_a)
            .args(["init", "--machine", "alpha", "--remote", remote_str])
            .output()
            .expect("init alpha")
            .status
            .success()
    );
    assert!(
        daemon_cmd(&machine_b)
            .args(["init", "--machine", "beta", "--remote", remote_str])
            .output()
            .expect("init beta")
            .status
            .success()
    );

    let store_b = machine_b.path().join(".zaino");
    write_store_file(&store_b, "rules/base.md", b"base\n");
    assert!(
        daemon_cmd(&machine_b)
            .arg("sync")
            .output()
            .expect("sync beta 1")
            .status
            .success()
    );

    // Leave a real rebase conflicted in progress before the next sync.
    git_cmd(&store_b, &["checkout", "-b", "topic"]);
    write_store_file(&store_b, "rules/base.md", b"topic edit\n");
    git_cmd(&store_b, &["add", "-A"]);
    git_cmd(&store_b, &["commit", "-m", "topic edit"]);
    git_cmd(&store_b, &["checkout", "main"]);
    write_store_file(&store_b, "rules/base.md", b"main edit\n");
    git_cmd(&store_b, &["add", "-A"]);
    git_cmd(&store_b, &["commit", "-m", "main edit"]);
    git_cmd(&store_b, &["checkout", "topic"]);
    let conflicted_rebase = Command::new("git")
        .current_dir(&store_b)
        .args(["rebase", "main"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_AUTHOR_NAME", "Zaino Test")
        .env("GIT_AUTHOR_EMAIL", "zaino-test@example.com")
        .env("GIT_COMMITTER_NAME", "Zaino Test")
        .env("GIT_COMMITTER_EMAIL", "zaino-test@example.com")
        .output()
        .expect("start conflicting rebase");
    assert!(
        !conflicted_rebase.status.success(),
        "expected rebase conflict"
    );
    let pre_sync_head = String::from_utf8_lossy(&git_cmd(&store_b, &["rev-parse", "HEAD"]).stdout)
        .trim()
        .to_owned();

    // An invalid Store file must not mask the clearer rebase-in-progress error.
    write_store_file(
        &store_b,
        "mcp/b6test.toml",
        b"type = \"stdio\"\ncommand = \"npx\"\n",
    );

    let sync = daemon_cmd(&machine_b)
        .arg("sync")
        .output()
        .expect("sync beta with rebase in progress");
    assert!(!sync.status.success(), "sync must refuse to run");
    let err = stderr_text(&sync);
    assert!(
        err.contains("rebase in progress"),
        "stderr missing rebase-in-progress error: {err}"
    );
    assert!(
        !err.contains("invalid Store"),
        "rebase-in-progress error must win over Store validation: {err}"
    );

    // The user's rebase must still be in progress and HEAD must be unchanged.
    assert!(
        store_b.join(".git").join("rebase-merge").exists()
            || store_b.join(".git").join("rebase-apply").exists(),
        "user rebase was aborted"
    );
    let post_sync_head = String::from_utf8_lossy(&git_cmd(&store_b, &["rev-parse", "HEAD"]).stdout)
        .trim()
        .to_owned();
    assert_eq!(post_sync_head, pre_sync_head);
}

#[test]
fn sync_rebase_conflict_aborts_restores_pre_sync_store_and_writes_no_native_files() {
    let root = TempDir::new().expect("create root temp dir");
    let remote = root.path().join("remote.git");
    init_bare_remote(&remote);
    let remote_str = remote.to_str().expect("utf8 remote path");

    let machine_a = TempDir::new().expect("create machine A");
    let machine_b = TempDir::new().expect("create machine B");

    assert!(
        daemon_cmd(&machine_a)
            .args(["init", "--machine", "alpha", "--remote", remote_str])
            .output()
            .expect("init alpha")
            .status
            .success()
    );
    assert!(
        daemon_cmd(&machine_b)
            .args(["init", "--machine", "beta", "--remote", remote_str])
            .output()
            .expect("init beta")
            .status
            .success()
    );

    write_store_file(
        &machine_a.path().join(".zaino"),
        "rules/conflict.md",
        b"line 1\n",
    );
    assert!(
        daemon_cmd(&machine_a)
            .arg("sync")
            .output()
            .expect("sync alpha 1")
            .status
            .success()
    );
    assert!(
        daemon_cmd(&machine_b)
            .arg("sync")
            .output()
            .expect("sync beta 1")
            .status
            .success()
    );

    let store_b = machine_b.path().join(".zaino");
    let pre_sync_head = String::from_utf8_lossy(&git_cmd(&store_b, &["rev-parse", "HEAD"]).stdout)
        .trim()
        .to_owned();

    // Machine A updates and pushes rules/conflict.md.
    write_store_file(
        &machine_a.path().join(".zaino"),
        "rules/conflict.md",
        b"alpha edit\n",
    );
    assert!(
        daemon_cmd(&machine_a)
            .arg("sync")
            .output()
            .expect("sync alpha 2")
            .status
            .success()
    );

    // Machine B makes a conflicting local change and an unrelated local addition without committing.
    write_store_file(&store_b, "rules/conflict.md", b"beta edit\n");
    write_store_file(&store_b, "rules/local-only.md", b"# Local Only\n");

    let sync_b2 = daemon_cmd(&machine_b)
        .arg("sync")
        .output()
        .expect("sync beta conflict");
    assert!(!sync_b2.status.success(), "expected conflict failure");
    let err = stderr_text(&sync_b2);
    assert!(
        err.contains("rules/conflict.md"),
        "stderr missing conflicting file path: {err}"
    );

    // Rebase must be aborted and HEAD restored to pre-sync state.
    assert!(!store_b.join(".git").join("rebase-merge").exists());
    assert!(!store_b.join(".git").join("rebase-apply").exists());
    let post_conflict_head =
        String::from_utf8_lossy(&git_cmd(&store_b, &["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_owned();
    assert_eq!(post_conflict_head, pre_sync_head);

    // Store files must retain beta's pre-sync edits with zero conflict markers.
    let store_conflict_text =
        fs::read_to_string(store_b.join("rules").join("conflict.md")).expect("read conflict.md");
    assert_eq!(store_conflict_text, "beta edit\n");
    assert!(!store_conflict_text.contains("<<<<<<<"));
    assert_eq!(
        fs::read_to_string(store_b.join("rules").join("local-only.md"))
            .expect("read local-only.md"),
        "# Local Only\n"
    );

    // Zero native writes during a conflicted sync.
    assert_eq!(
        fs::read_to_string(
            machine_b
                .path()
                .join(".claude")
                .join("rules")
                .join("conflict.md")
        )
        .expect("read native conflict.md"),
        "line 1\n"
    );
    assert!(
        !machine_b
            .path()
            .join(".claude")
            .join("rules")
            .join("local-only.md")
            .exists()
    );
}

#[test]
fn sync_conflict_on_unborn_head_restores_empty_repository_state() {
    let root = TempDir::new().expect("create root temp dir");
    let remote = root.path().join("remote.git");
    init_bare_remote(&remote);
    let remote_str = remote.to_str().expect("utf8 remote path");

    let machine_a = TempDir::new().expect("create machine A");
    let machine_b = TempDir::new().expect("create machine B");

    assert!(
        daemon_cmd(&machine_a)
            .args(["init", "--machine", "alpha", "--remote", remote_str])
            .output()
            .expect("init alpha")
            .status
            .success()
    );
    assert!(
        daemon_cmd(&machine_b)
            .args(["init", "--machine", "beta", "--remote", remote_str])
            .output()
            .expect("init beta")
            .status
            .success()
    );

    write_store_file(
        &machine_a.path().join(".zaino"),
        "rules/unborn-conflict.md",
        b"line 1\n",
    );
    assert!(
        daemon_cmd(&machine_a)
            .arg("sync")
            .output()
            .expect("sync alpha")
            .status
            .success()
    );

    // Beta has never committed, so its pre-sync HEAD is unborn.
    let store_b = machine_b.path().join(".zaino");
    write_store_file(&store_b, "rules/unborn-conflict.md", b"beta edit\n");

    let sync_b = daemon_cmd(&machine_b)
        .arg("sync")
        .output()
        .expect("sync beta conflict");
    assert!(!sync_b.status.success(), "expected conflict failure");
    let err = stderr_text(&sync_b);
    assert!(
        err.contains("rules/unborn-conflict.md"),
        "stderr missing conflicting file path: {err}"
    );

    let head_check = Command::new("git")
        .current_dir(&store_b)
        .args(["rev-parse", "--verify", "HEAD"])
        .output()
        .expect("check HEAD");
    assert!(
        !head_check.status.success(),
        "pre-sync unborn HEAD must be restored"
    );
    assert!(!store_b.join(".git").join("rebase-merge").exists());
    assert!(!store_b.join(".git").join("rebase-apply").exists());
    let preserved = fs::read_to_string(store_b.join("rules").join("unborn-conflict.md"))
        .expect("read preserved conflict file");
    assert_eq!(preserved, "beta edit\n");
    assert!(!preserved.contains("<<<<<<<"));
}

#[test]
fn sync_rejects_invalid_store_before_commit_and_push() {
    let root = TempDir::new().expect("create root temp dir");
    let remote = root.path().join("remote.git");
    init_bare_remote(&remote);
    let remote_str = remote.to_str().expect("utf8 remote path");

    let machine = TempDir::new().expect("create machine");
    assert!(
        daemon_cmd(&machine)
            .args(["init", "--machine", "alpha", "--remote", remote_str])
            .output()
            .expect("init alpha")
            .status
            .success()
    );

    let store = machine.path().join(".zaino");
    write_store_file(&store, "rules/base.md", b"# Base\n");
    assert!(
        daemon_cmd(&machine)
            .arg("sync")
            .output()
            .expect("sync alpha 1")
            .status
            .success()
    );

    let local_head_before =
        String::from_utf8_lossy(&git_cmd(&store, &["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_owned();
    let remote_head_before =
        String::from_utf8_lossy(&git_cmd(&remote, &["rev-parse", "main"]).stdout)
            .trim()
            .to_owned();

    write_store_file(
        &store,
        "mcp/b6test.toml",
        b"type = \"stdio\"\ncommand = \"npx\"\n",
    );

    let sync = daemon_cmd(&machine)
        .arg("sync")
        .output()
        .expect("sync alpha with invalid Store");
    assert!(
        !sync.status.success(),
        "sync must fail on an invalid Store: {}",
        stdout_text(&sync)
    );
    let err = stderr_text(&sync);
    assert!(
        err.contains("mcp/b6test.toml"),
        "stderr must name the invalid file: {err}"
    );

    let local_head_after = String::from_utf8_lossy(&git_cmd(&store, &["rev-parse", "HEAD"]).stdout)
        .trim()
        .to_owned();
    assert_eq!(
        local_head_after, local_head_before,
        "local HEAD must not move"
    );

    let remote_head_after =
        String::from_utf8_lossy(&git_cmd(&remote, &["rev-parse", "main"]).stdout)
            .trim()
            .to_owned();
    assert_eq!(
        remote_head_after, remote_head_before,
        "remote must not receive a new commit"
    );
}

#[test]
fn sync_fails_clearly_when_machine_remote_or_unreachable() {
    let uninit = TempDir::new().expect("create uninit temp dir");
    let no_machine = daemon_cmd(&uninit)
        .arg("sync")
        .output()
        .expect("sync without machine");
    assert!(!no_machine.status.success());
    let no_machine_err = stderr_text(&no_machine);
    assert!(
        no_machine_err.contains("no Machine name configured"),
        "unexpected error: {no_machine_err}"
    );

    let no_remote_dir = TempDir::new().expect("create no-remote temp dir");
    assert!(
        daemon_cmd(&no_remote_dir)
            .args(["init", "--machine", "alpha"])
            .output()
            .expect("init without remote")
            .status
            .success()
    );
    let no_remote = daemon_cmd(&no_remote_dir)
        .arg("sync")
        .output()
        .expect("sync without remote");
    assert!(!no_remote.status.success());
    let no_remote_err = stderr_text(&no_remote);
    assert!(
        no_remote_err.contains("no git remote configured"),
        "unexpected error: {no_remote_err}"
    );

    let unreachable_dir = TempDir::new().expect("create unreachable temp dir");
    let missing_remote = unreachable_dir.path().join("does-not-exist.git");
    assert!(
        daemon_cmd(&unreachable_dir)
            .args([
                "init",
                "--machine",
                "alpha",
                "--remote",
                missing_remote.to_str().expect("utf8 path"),
            ])
            .output()
            .expect("init with missing remote")
            .status
            .success()
    );
    write_store_file(
        &unreachable_dir.path().join(".zaino"),
        "rules/pending.md",
        b"# Pending\n",
    );
    let unreachable = daemon_cmd(&unreachable_dir)
        .arg("sync")
        .output()
        .expect("sync with unreachable remote");
    assert!(!unreachable.status.success());
    let unreachable_err = stderr_text(&unreachable);
    assert!(
        unreachable_err.contains("unreachable"),
        "unexpected error: {unreachable_err}"
    );

    // Unreachable remote must not leave a stray auto-commit.
    let head_check = Command::new("git")
        .current_dir(unreachable_dir.path().join(".zaino"))
        .args(["rev-parse", "--verify", "HEAD"])
        .output()
        .expect("check HEAD");
    assert!(!head_check.status.success());
}

#[test]
fn sync_does_not_commit_stray_dotenv_in_store() {
    let root = TempDir::new().expect("create root temp dir");
    let remote = root.path().join("remote.git");
    init_bare_remote(&remote);
    let remote_str = remote.to_str().expect("utf8 remote path");

    let machine = TempDir::new().expect("create machine");
    let init = daemon_cmd(&machine)
        .args(["init", "--machine", "alpha", "--remote", remote_str])
        .output()
        .expect("init alpha");
    assert!(init.status.success(), "{}", stderr_text(&init));

    write_store_file(
        &machine.path().join(".zaino"),
        ".env",
        b"STRAY_SECRET=do-not-commit\n",
    );

    let sync = daemon_cmd(&machine).arg("sync").output().expect("sync");
    assert!(sync.status.success(), "{}", stderr_text(&sync));

    let tree_out = git_cmd(remote.as_path(), &["ls-tree", "-r", "--name-only", "main"]);
    let tree = String::from_utf8_lossy(&tree_out.stdout).into_owned();
    let tracked: Vec<&str> = tree.lines().collect();
    assert!(
        !tracked.contains(&".env"),
        "stray .env was committed:\n{tree}"
    );
    assert!(
        tracked.contains(&".gitignore"),
        "default .gitignore was not committed:\n{tree}"
    );
}
