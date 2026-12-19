use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;
use zaino_daemon::{
    ENV_CONFIG_DIR, ENV_DATA_DIR, ENV_HOME, ENV_MACHINE, ENV_NATIVE_CONFIG_DIR, ENV_ROLE,
    ENV_STORE_DIR,
};

fn daemon_cmd(home: &TempDir) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_zaino-daemon"));
    cmd.env_remove(ENV_HOME)
        .env_remove(ENV_STORE_DIR)
        .env_remove(ENV_CONFIG_DIR)
        .env_remove(ENV_DATA_DIR)
        .env_remove(ENV_MACHINE)
        .env_remove(ENV_ROLE)
        .env_remove(ENV_NATIVE_CONFIG_DIR)
        .env(ENV_HOME, home.path())
        .env(ENV_CONFIG_DIR, home.path().join("config"))
        .env(ENV_DATA_DIR, home.path().join("data"));
    cmd
}

#[expect(clippy::expect_used, reason = "test helper")]
fn run_git_ok(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Zaino Test")
        .env("GIT_AUTHOR_EMAIL", "test@zaino.local")
        .env("GIT_COMMITTER_NAME", "Zaino Test")
        .env("GIT_COMMITTER_EMAIL", "test@zaino.local")
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[expect(clippy::expect_used, reason = "test fixture helper")]
fn create_skill_repo(root: &TempDir) -> PathBuf {
    let bare = root.path().join("skills.git");
    let work = root.path().join("work");
    fs::create_dir_all(&bare).expect("create bare dir");
    fs::create_dir_all(&work).expect("create work dir");
    run_git_ok(&bare, &["init", "--bare", "--initial-branch=main"]);
    run_git_ok(&work, &["init", "--initial-branch=main"]);
    run_git_ok(&work, &["config", "user.name", "Zaino Test"]);
    run_git_ok(&work, &["config", "user.email", "test@zaino.local"]);
    run_git_ok(&work, &["remote", "add", "origin", &bare.to_string_lossy()]);
    let skill_dir = work.join("skills").join("alpha");
    fs::create_dir_all(&skill_dir).expect("create skill dir");
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: alpha\ndescription: Alpha\n---\n\nBody\n",
    )
    .expect("write skill");
    run_git_ok(&work, &["add", "-A"]);
    run_git_ok(&work, &["commit", "-m", "fixture"]);
    run_git_ok(&work, &["push", "-u", "origin", "main"]);
    bare
}

#[expect(clippy::expect_used, reason = "test helper")]
fn write_git_wrapper(dir: &Path) -> (String, Vec<String>) {
    #[cfg(unix)]
    {
        let script = dir.join("git-wrapper.sh");
        fs::write(
            &script,
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$ZAINO_TEST_GIT_WRAPPER_LOG\"\nexec git \"$@\"\n",
        )
        .expect("write git wrapper script");
        ("sh".to_owned(), vec![script.to_string_lossy().into_owned()])
    }
    #[cfg(windows)]
    {
        let script = dir.join("git-wrapper.ps1");
        fs::write(
            &script,
            "Add-Content -LiteralPath $env:ZAINO_TEST_GIT_WRAPPER_LOG -Value ($args -join ' ')\n& git @args\nexit $LASTEXITCODE\n",
        )
        .expect("write git wrapper script");
        (
            "powershell.exe".to_owned(),
            vec![
                "-NoProfile".to_owned(),
                "-ExecutionPolicy".to_owned(),
                "Bypass".to_owned(),
                "-File".to_owned(),
                script.to_string_lossy().into_owned(),
            ],
        )
    }
}

#[expect(clippy::expect_used, reason = "test helper")]
fn append_programs_git_settings(path: &Path, command: &str, args: &[String]) {
    let existing = fs::read_to_string(path).expect("read daemon.toml");
    let git = toml::Table::from_iter([
        (
            "command".to_owned(),
            toml::Value::String(command.to_owned()),
        ),
        (
            "args".to_owned(),
            toml::Value::Array(
                args.iter()
                    .map(|arg| toml::Value::String(arg.clone()))
                    .collect(),
            ),
        ),
    ]);
    let programs = toml::Value::Table(toml::Table::from_iter([(
        "programs".to_owned(),
        toml::Value::Table(toml::Table::from_iter([(
            "git".to_owned(),
            toml::Value::Table(git),
        )])),
    )]));
    let append = toml::to_string(&programs).expect("serialize program override");
    fs::write(path, format!("{existing}\n{append}")).expect("write daemon.toml");
}

fn stderr_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn git_program_table_override_uses_configured_wrapper() {
    let home = TempDir::new().expect("create home dir");
    let init = daemon_cmd(&home)
        .args(["init", "--machine", "test-machine"])
        .output()
        .expect("run init");
    assert!(init.status.success(), "stderr: {}", stderr_text(&init));

    let repo_root = TempDir::new().expect("create repo temp dir");
    let bare = create_skill_repo(&repo_root);

    let wrapper_log = home.path().join("git-wrapper.log");
    let (command, args) = write_git_wrapper(home.path());
    let settings_path = home.path().join("config").join("daemon.toml");
    append_programs_git_settings(&settings_path, &command, &args);

    let out = daemon_cmd(&home)
        .env("ZAINO_TEST_GIT_WRAPPER_LOG", &wrapper_log)
        .args(["package", "add", &bare.to_string_lossy()])
        .output()
        .expect("run package add");
    assert!(out.status.success(), "stderr: {}", stderr_text(&out));

    let log = fs::read_to_string(&wrapper_log).expect("wrapper log must exist");
    assert!(
        log.contains("clone") && log.contains("ls-tree"),
        "wrapper did not observe the Daemon's git calls: {log}"
    );
    assert!(
        home.path()
            .join(".zaino")
            .join("skills")
            .join("alpha")
            .join("SKILL.md")
            .is_file(),
        "package add through the wrapper must still vendor the skill"
    );
}
