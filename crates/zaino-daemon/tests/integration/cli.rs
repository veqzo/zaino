use std::process::{Command, Output};

use tempfile::TempDir;
use zaino_config::{LocalSettings, STORE_SUBDIRS};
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
fn generate_and_sync_resolve_saved_machine_and_return_not_implemented_stub() {
    let tmp = TempDir::new().expect("create temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success());

    for subcommand in ["generate", "sync"] {
        let output = daemon_cmd(&tmp)
            .arg(subcommand)
            .output()
            .expect("run stub subcommand");
        assert!(!output.status.success());
        let err = stderr_text(&output);
        assert!(
            err.contains("workstation"),
            "stderr missing machine name: {err}"
        );
        assert!(
            err.contains("not implemented in this phase"),
            "stderr missing phase stub error: {err}"
        );
    }
}

#[test]
fn zaino_machine_env_overrides_saved_machine_and_works_without_init() {
    let tmp = TempDir::new().expect("create temp dir");

    for subcommand in ["generate", "sync"] {
        let uninit_out = daemon_cmd(&tmp)
            .env(ENV_MACHINE, "ephemeral-vps")
            .arg(subcommand)
            .output()
            .expect("run with env override before init");
        assert!(!uninit_out.status.success());
        let err = stderr_text(&uninit_out);
        assert!(
            err.contains("ephemeral-vps"),
            "stderr missing override name: {err}"
        );
    }

    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success());

    for subcommand in ["generate", "sync"] {
        let override_out = daemon_cmd(&tmp)
            .env(ENV_MACHINE, "ephemeral-vps")
            .arg(subcommand)
            .output()
            .expect("run with env override after init");
        assert!(!override_out.status.success());
        let err = stderr_text(&override_out);
        assert!(
            err.contains("ephemeral-vps"),
            "stderr missing override name: {err}"
        );
        assert!(
            !err.contains("workstation"),
            "stderr should use override instead of saved name: {err}"
        );
    }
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
