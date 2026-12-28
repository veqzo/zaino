//! Native Windows proof that killing the Daemon stops processes its Session started.
//!
//! A real `zaino-daemon` starts a Session whose Harness launch is redirected to
//! `fake-acp-agent` with the `background_child` scenario. The scenario spawns a detached
//! grandchild and records its PID. Killing the Daemon must close the Session's Job Object
//! and stop that grandchild.

use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use tempfile::TempDir;
use zaino::daemon_client::DaemonClient as _;
use zaino::daemon_launcher::{DaemonLaunchConfig, connect_or_launch};
use zaino_protocol::{SessionCreateParams, SessionPromptParams, WorkspaceAddParams};

use super::client::{process_exists, resolve_or_build_daemon_bin, resolve_or_build_fake_acp_bin};

const READY_TIMEOUT: Duration = Duration::from_secs(10);
const EXIT_TIMEOUT: Duration = Duration::from_secs(10);
const POLL_INTERVAL: Duration = Duration::from_millis(25);

#[tokio::test]
async fn killing_daemon_stops_session_background_grandchild() -> anyhow::Result<()> {
    let daemon_bin = resolve_or_build_daemon_bin()?;
    let fake_acp_bin = resolve_or_build_fake_acp_bin()?;
    let tmp = TempDir::new()?;
    let home_dir = tmp.path().join("home");
    let store_dir = tmp.path().join("store");
    let config_dir = tmp.path().join("config");
    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&home_dir)?;
    std::fs::create_dir_all(&config_dir)?;
    std::fs::create_dir_all(&data_dir)?;
    let env = vec![
        ("ZAINO_HOME".to_owned(), home_dir.display().to_string()),
        (
            "ZAINO_STORE_DIR".to_owned(),
            store_dir.display().to_string(),
        ),
        (
            "ZAINO_CONFIG_DIR".to_owned(),
            config_dir.display().to_string(),
        ),
        ("ZAINO_DATA_DIR".to_owned(), data_dir.display().to_string()),
        ("ZAINO_ROLE".to_owned(), "Default".to_owned()),
    ];

    let init = Command::new(&daemon_bin)
        .args(["init", "--machine", "daemon-death-it"])
        .env_remove("ZAINO_ROLE")
        .envs(
            env.iter()
                .map(|(key, value)| (key.as_str(), value.as_str())),
        )
        .output()?;
    anyhow::ensure!(
        init.status.success(),
        "zaino-daemon init failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );

    let pid_path = tmp.path().join("background.pid");
    write_daemon_settings(&config_dir, &fake_acp_bin, &pid_path)?;
    let repo_dir = tmp.path().join("repo");
    std::fs::create_dir_all(&repo_dir)?;
    let git = Command::new("git")
        .arg("-C")
        .arg(&repo_dir)
        .args(["init", "-b", "main"])
        .output()?;
    anyhow::ensure!(
        git.status.success(),
        "git init failed: {}",
        String::from_utf8_lossy(&git.stderr)
    );

    let bind_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, allocate_free_loopback_port()?));
    let mut env_overrides = env;
    env_overrides.push((
        "CLAUDE_CODE_OAUTH_TOKEN".to_owned(),
        "synthetic-daemon-death-login".to_owned(), // secret-scan:allow
    ));
    let mut launched = connect_or_launch(&DaemonLaunchConfig {
        bind_addr,
        data_dir: data_dir.clone(),
        daemon_bin: Some(daemon_bin),
        startup_timeout: READY_TIMEOUT,
        env_overrides,
    })
    .await?;
    anyhow::ensure!(
        launched.process.is_some(),
        "expected connect_or_launch to auto-start the Daemon"
    );

    let workspace = launched
        .client
        .workspace_add(WorkspaceAddParams {
            path: repo_dir.display().to_string(),
            confirmed_common_dir: None,
        })
        .await?
        .workspace;
    let session = launched
        .client
        .session_create(SessionCreateParams {
            workspace_id: workspace.id,
            harness: "claude".to_owned(),
            model: None,
            role: None,
            title: Some("daemon death".to_owned()),
        })
        .await?
        .session;
    launched
        .client
        .session_prompt(SessionPromptParams {
            attachments: Vec::new(),
            mode: zaino_protocol::PromptMode::Immediate,
            session_id: session.id,
            text: "start background child".to_owned(),
            paths: Vec::new(),
            prompt_id: None,
        })
        .await?;

    let pid = read_pid(&pid_path).await?;
    let mut cleanup = BackgroundCleanup(vec![pid]);
    assert!(
        process_exists(pid)?,
        "background grandchild {pid} must be running before the Daemon dies"
    );

    let mut daemon = launched.process.take().expect("managed Daemon process");
    // Terminate the Daemon directly without a shutdown RPC or destructor cleanup.
    daemon.stop();

    wait_for_process_gone(pid).await?;
    cleanup.0.clear();
    Ok(())
}

fn write_daemon_settings(
    config_dir: &Path,
    fake_acp_bin: &Path,
    pid_path: &Path,
) -> anyhow::Result<()> {
    let path = config_dir.join("daemon.toml");
    let existing = match std::fs::read_to_string(&path) {
        Ok(contents) => contents,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(err.into()),
    };
    let programs = format!(
        "[programs.\"claude-agent-acp\"]\ncommand = {}\nargs = [{}, {}, {}, {}]\n",
        toml_string(&fake_acp_bin.display().to_string()),
        toml_string("--scenario"),
        toml_string("background_child"),
        toml_string("--background-pid"),
        toml_string(&pid_path.display().to_string()),
    );
    std::fs::write(path, format!("{existing}\n{programs}"))?;
    Ok(())
}

fn toml_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            control if control.is_control() => {
                use std::fmt::Write as _;
                let _write_result = write!(out, "\\u{:04X}", control as u32);
            }
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
async fn read_pid(path: &Path) -> anyhow::Result<u32> {
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        match std::fs::read_to_string(path) {
            Ok(raw) => {
                if let Ok(pid) = raw.trim().parse::<u32>() {
                    return Ok(pid);
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "timed out waiting for the background PID file {}",
            path.display()
        );
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
async fn wait_for_process_gone(pid: u32) -> anyhow::Result<()> {
    let deadline = Instant::now() + EXIT_TIMEOUT;
    while process_exists(pid)? {
        anyhow::ensure!(
            Instant::now() < deadline,
            "background grandchild {pid} survived Daemon death"
        );
        tokio::time::sleep(POLL_INTERVAL).await;
    }
    Ok(())
}

struct BackgroundCleanup(Vec<u32>);

impl Drop for BackgroundCleanup {
    fn drop(&mut self) {
        for pid in self.0.drain(..) {
            let _taskkill = Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .output();
        }
    }
}

fn allocate_free_loopback_port() -> anyhow::Result<u16> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    Ok(listener.local_addr()?.port())
}
