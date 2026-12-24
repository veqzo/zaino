use std::process::{Command, Output};

use tempfile::TempDir;
use zaino_config::{LocalSettings, STORE_SUBDIRS, StateManifest};
use zaino_daemon::{
    ENV_CONFIG_DIR, ENV_DATA_DIR, ENV_HOME, ENV_MACHINE, ENV_NATIVE_CONFIG_DIR, ENV_ROLE,
    ENV_STORE_DIR,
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

fn stdout_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn init_creates_store_and_persists_machine_and_remote_outside_store() {
    let tmp = TempDir::new().expect("create temp dir");

    let output = daemon_cmd(&tmp)
        .args([
            "init",
            "--machine",
            "workstation",
            "--remote",
            "git@github.com:veqzo/store.git",
        ])
        .output()
        .expect("run zaino-daemon init");

    assert!(
        output.status.success(),
        "expected init success, stderr: {}",
        stderr_text(&output)
    );

    let store_root = tmp.path().join(".zaino");
    assert!(store_root.is_dir());
    for subdir in STORE_SUBDIRS {
        assert!(
            store_root.join(subdir).is_dir(),
            "missing store subdir `{subdir}`"
        );
    }
    assert!(!store_root.join("daemon.toml").exists());

    let settings_path = tmp.path().join("config").join("daemon.toml");
    let raw = std::fs::read_to_string(&settings_path).expect("read daemon.toml");
    let settings = LocalSettings::from_toml_str(&raw).expect("parse daemon.toml");
    assert_eq!(settings.machine.as_str(), "workstation");
    assert_eq!(
        settings.remote.as_deref(),
        Some("git@github.com:veqzo/store.git")
    );
}

#[test]
fn init_without_remote_works_and_reinit_preserves_existing_remote() {
    let tmp = TempDir::new().expect("create temp dir");

    let first = daemon_cmd(&tmp)
        .args(["init", "--machine", "laptop"])
        .output()
        .expect("run first init");
    assert!(first.status.success(), "stderr: {}", stderr_text(&first));

    let settings_path = tmp.path().join("config").join("daemon.toml");
    let first_settings = LocalSettings::from_toml_str(
        &std::fs::read_to_string(&settings_path).expect("read first daemon.toml"),
    )
    .expect("parse first daemon.toml");
    assert_eq!(first_settings.machine.as_str(), "laptop");
    assert_eq!(first_settings.remote, None);

    let with_remote = daemon_cmd(&tmp)
        .args([
            "init",
            "--machine",
            "laptop",
            "--remote",
            "git@github.com:veqzo/store.git",
        ])
        .output()
        .expect("run init with remote");
    assert!(
        with_remote.status.success(),
        "stderr: {}",
        stderr_text(&with_remote)
    );

    let reinit = daemon_cmd(&tmp)
        .args(["init", "--machine", "desktop"])
        .output()
        .expect("run reinit without remote");
    assert!(reinit.status.success(), "stderr: {}", stderr_text(&reinit));

    let final_settings = LocalSettings::from_toml_str(
        &std::fs::read_to_string(&settings_path).expect("read final daemon.toml"),
    )
    .expect("parse final daemon.toml");
    assert_eq!(final_settings.machine.as_str(), "desktop");
    assert_eq!(
        final_settings.remote.as_deref(),
        Some("git@github.com:veqzo/store.git")
    );
}

#[test]
fn generate_and_sync_fail_clearly_without_configured_machine() {
    let tmp = TempDir::new().expect("create temp dir");

    for subcommand in ["generate", "sync"] {
        let output = daemon_cmd(&tmp)
            .arg(subcommand)
            .output()
            .expect("run subcommand without machine");
        assert!(!output.status.success());
        let err = stderr_text(&output);
        assert!(err.contains("init"), "stderr missing init hint: {err}");
        assert!(
            err.contains(ENV_MACHINE),
            "stderr missing ZAINO_MACHINE hint: {err}"
        );
    }
}

#[test]
fn generate_runs_for_saved_machine_while_sync_requires_remote() {
    let tmp = TempDir::new().expect("create temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success());

    let gen_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate");
    assert!(
        gen_out.status.success(),
        "expected generate success, stderr: {}",
        stderr_text(&gen_out)
    );
    assert!(stdout_text(&gen_out).contains("workstation"));

    let sync_out = daemon_cmd(&tmp)
        .arg("sync")
        .output()
        .expect("run sync without remote");
    assert!(!sync_out.status.success());
    let err = stderr_text(&sync_out);
    assert!(
        err.contains("workstation"),
        "stderr missing machine name: {err}"
    );
    assert!(
        err.contains("no git remote configured"),
        "stderr missing remote configuration error: {err}"
    );
}

#[test]
fn zaino_machine_env_overrides_saved_machine_and_works_without_init() {
    let tmp = TempDir::new().expect("create temp dir");

    let uninit_gen = daemon_cmd(&tmp)
        .env(ENV_MACHINE, "ephemeral-vps")
        .arg("generate")
        .output()
        .expect("run generate with env override before init");
    assert!(!uninit_gen.status.success());
    let gen_err = stderr_text(&uninit_gen);
    assert!(
        gen_err.contains("does not exist"),
        "expected missing store error before init, got: {gen_err}"
    );
    assert!(!gen_err.contains("no Machine name configured"));
    assert!(!gen_err.contains("not implemented in this phase"));

    let uninit_sync = daemon_cmd(&tmp)
        .env(ENV_MACHINE, "ephemeral-vps")
        .arg("sync")
        .output()
        .expect("run sync with env override before init");
    assert!(!uninit_sync.status.success());
    let sync_err = stderr_text(&uninit_sync);
    assert!(
        sync_err.contains("does not exist"),
        "expected missing store error before init, got: {sync_err}"
    );

    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success());

    let override_gen = daemon_cmd(&tmp)
        .env(ENV_MACHINE, "ephemeral-vps")
        .arg("generate")
        .output()
        .expect("run generate with env override after init");
    assert!(
        override_gen.status.success(),
        "stderr: {}",
        stderr_text(&override_gen)
    );
    let gen_stdout = stdout_text(&override_gen);
    assert!(gen_stdout.contains("ephemeral-vps"));
    assert!(!gen_stdout.contains("workstation"));

    let manifest_raw = std::fs::read_to_string(tmp.path().join("data").join("state-manifest.json"))
        .expect("read manifest");
    let manifest = StateManifest::from_json_str(&manifest_raw).expect("parse manifest");
    assert_eq!(manifest.machine.as_str(), "ephemeral-vps");

    let override_sync = daemon_cmd(&tmp)
        .env(ENV_MACHINE, "ephemeral-vps")
        .arg("sync")
        .output()
        .expect("run sync with env override after init");
    assert!(!override_sync.status.success());
    let err = stderr_text(&override_sync);
    assert!(
        err.contains("ephemeral-vps"),
        "stderr missing override name: {err}"
    );
    assert!(
        !err.contains("workstation"),
        "stderr should use override instead of saved name: {err}"
    );
}

#[test]
fn invalid_init_arguments_fail_cleanly() {
    let tmp = TempDir::new().expect("create temp dir");

    let bad_machine = daemon_cmd(&tmp)
        .args(["init", "--machine", ""])
        .output()
        .expect("run init with empty machine");
    assert!(!bad_machine.status.success());

    let bad_remote = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation", "--remote", ""])
        .output()
        .expect("run init with empty remote");
    assert!(!bad_remote.status.success());

    assert!(!tmp.path().join("config").join("daemon.toml").exists());
}

#[test]
fn import_reports_partial_skips_for_structured_and_pem_sources() {
    let tmp = TempDir::new().expect("create temp dir");
    let claude = tmp.path().join(".claude");
    std::fs::create_dir_all(claude.join("rules")).expect("create rules dir");
    std::fs::create_dir_all(claude.join("commands")).expect("create commands dir");
    std::fs::write(
        claude.join("settings.json"),
        r#"{"api_token":"opaque_structured_secret","timeout":30}"#,
    )
    .expect("write settings");
    std::fs::write(
        claude.join("rules/partial-pem.md"),
        "-----BEGIN PRIVATE KEY-----\nMIIEpartialpemmaterial\n-----END PRIVATE KEY-----\nAfter.\n",
    )
    .expect("write pem rule");
    std::fs::write(
        claude.join("commands/whole-skip.md"),
        "Use ghp_fake000000000000 here.\n",
    )
    .expect("write whole-skip command");

    let output = daemon_cmd(&tmp)
        .args(["import", "--non-interactive"])
        .output()
        .expect("run non-interactive import");
    let err = stderr_text(&output);
    assert!(output.status.success(), "stderr:\n{err}");

    let settings_line = err
        .lines()
        .find(|line| line.contains("settings.json") && line.contains("secret(s)"))
        .expect("missing partial settings line");
    assert!(
        settings_line.contains("omitted"),
        "structured partial skip must be reported as omitted: {settings_line}"
    );
    assert!(
        !settings_line.contains("never written to Store"),
        "structured file is written without the secret: {settings_line}"
    );

    let pem_line = err
        .lines()
        .find(|line| line.contains("partial-pem.md") && line.contains("secret(s)"))
        .expect("missing partial PEM line");
    assert!(
        pem_line.contains("omitted"),
        "PEM partial skip must be reported as omitted: {pem_line}"
    );
    assert!(
        !pem_line.contains("never written to Store"),
        "PEM file is written without the block: {pem_line}"
    );
    assert!(
        tmp.path()
            .join(".zaino")
            .join("rules")
            .join("partial-pem.md")
            .is_file(),
        "PEM partial import must still write the file"
    );

    let whole_line = err
        .lines()
        .find(|line| line.contains("whole-skip.md") && line.contains("skipped file"))
        .expect("missing whole-file skip line");
    assert!(
        whole_line.contains("skipped file") && whole_line.contains("never written to Store"),
        "whole-file skip must keep the existing line: {whole_line}"
    );
}

#[test]
fn import_with_piped_stdin_falls_back_to_non_interactive_and_skips_secrets() {
    let tmp = TempDir::new().expect("create temp dir");
    let commands_dir = tmp.path().join(".claude").join("commands");
    std::fs::create_dir_all(&commands_dir).expect("create commands dir");
    std::fs::write(
        commands_dir.join("secret-a.md"),
        "Use ghp_fake000000000000 here.\n",
    )
    .expect("write secret-a");
    std::fs::write(
        commands_dir.join("secret-b.md"),
        "Use tvly-fake00000000000 here.\n",
    )
    .expect("write secret-b");
    std::fs::write(commands_dir.join("safe.md"), "# Safe\n\nSafe command.\n").expect("write safe");

    let mut child = daemon_cmd(&tmp)
        .args(["import"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn import with piped stdin");
    {
        use std::io::Write as _;
        let stdin = child.stdin.as_mut().expect("open stdin");
        stdin
            .write_all(b"y\ny\n")
            .expect("write confirmations nobody must read");
    }
    let output = child.wait_with_output().expect("wait for import");

    let err = stderr_text(&output);
    assert!(
        output.status.success(),
        "import with piped stdin must exit 0; stderr:\n{err}"
    );
    assert!(
        !err.contains("Replace with"),
        "piped stdin must not receive secret prompts:\n{err}"
    );
    assert!(
        !err.contains("EOF"),
        "non-interactive fallback must not report an EOF skip:\n{err}"
    );
    assert!(
        tmp.path()
            .join(".zaino")
            .join("commands")
            .join("safe.md")
            .is_file(),
        "safe command must still be imported"
    );
    assert!(
        !tmp.path()
            .join(".zaino")
            .join("commands")
            .join("secret-a.md")
            .exists(),
        "piped `y` must not replace secrets or write secret-a.md"
    );
    assert!(
        !tmp.path()
            .join(".zaino")
            .join("commands")
            .join("secret-b.md")
            .exists(),
        "piped `y` must not replace secrets or write secret-b.md"
    );
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn serve_runs_with_one_malloc_arena_so_freed_history_leaves_memory() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let init = daemon_cmd(&tmp)
        .args(["init", "--machine", "arena"])
        .output()?;
    assert!(init.status.success(), "{}", stderr_text(&init));
    let mut server = daemon_cmd(&tmp)
        .args(["serve", "--bind", "127.0.0.1:0"])
        .env_remove("MALLOC_ARENA_MAX")
        .stderr(std::process::Stdio::null())
        .spawn()?;
    let token = tmp.path().join("data/auth-token");
    for _ in 0..1500 {
        if token.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let environment = std::fs::read(format!("/proc/{}/environ", server.id()));
    server.kill()?;
    server.wait()?;
    assert!(
        environment?
            .split(|byte| *byte == 0)
            .any(|entry| entry == b"MALLOC_ARENA_MAX=1")
    );
    Ok(())
}
