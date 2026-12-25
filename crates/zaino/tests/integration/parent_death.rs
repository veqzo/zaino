//! Native Unix proof that a killed Client parent takes its auto-started Daemon with it.
//!
//! The test re-executes itself as a helper parent, lets the real launcher start the real
//! `zaino-daemon` with the parent-death pipe, then sends `SIGKILL` to the helper so no
//! `Drop` guard runs. The Daemon must reach EOF on stdin, remove its auth token, and exit.

use std::io::Write as _;
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use tempfile::TempDir;
use zaino::daemon_launcher::{DaemonLaunchConfig, connect_or_launch};

const HELPER_TEST: &str = "parent_death::parent_death_helper";
const ENV_HELPER: &str = "ZAINO_TEST_PARENT_DEATH_HELPER";
const ENV_READY: &str = "ZAINO_TEST_PARENT_DEATH_READY";
const ENV_DAEMON_BIN: &str = "ZAINO_TEST_PARENT_DEATH_DAEMON_BIN";
const ENV_BIND: &str = "ZAINO_TEST_PARENT_DEATH_BIND";
const ENV_HOME: &str = "ZAINO_TEST_PARENT_DEATH_HOME";
const ENV_STORE: &str = "ZAINO_TEST_PARENT_DEATH_STORE";
const ENV_CONFIG: &str = "ZAINO_TEST_PARENT_DEATH_CONFIG";
const ENV_DATA: &str = "ZAINO_TEST_PARENT_DEATH_DATA";
const ENV_CLAUDE: &str = "ZAINO_TEST_PARENT_DEATH_CLAUDE";

const READY_TIMEOUT: Duration = Duration::from_secs(30);
const EXIT_TIMEOUT: Duration = Duration::from_secs(10);
const POLL_INTERVAL: Duration = Duration::from_millis(25);

#[test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
fn sigkill_of_the_parent_stops_the_auto_started_daemon_and_removes_its_token() -> anyhow::Result<()>
{
    let daemon_bin = super::client::resolve_or_build_daemon_bin()?;
    let tmp = TempDir::new()?;
    let home_dir = tmp.path().join("home");
    let store_dir = tmp.path().join("store");
    let config_dir = tmp.path().join("config");
    let data_dir = tmp.path().join("data");
    let claude_dir = tmp.path().join("claude");
    std::fs::create_dir_all(&home_dir)?;
    std::fs::create_dir_all(&config_dir)?;
    std::fs::create_dir_all(&data_dir)?;
    std::fs::create_dir_all(&claude_dir)?;

    let init = Command::new(&daemon_bin)
        .args(["init", "--machine", "parent-death-it"])
        .env_remove("ZAINO_ROLE")
        .env("ZAINO_HOME", &home_dir)
        .env("ZAINO_STORE_DIR", &store_dir)
        .env("ZAINO_CONFIG_DIR", &config_dir)
        .env("ZAINO_DATA_DIR", &data_dir)
        .env("CLAUDE_CONFIG_DIR", &claude_dir)
        .output()?;
    anyhow::ensure!(
        init.status.success(),
        "zaino-daemon init failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );

    let bind_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, allocate_free_loopback_port()?));
    let ready_path = tmp.path().join("ready");
    let helper = Command::new(std::env::current_exe()?)
        .args(["--ignored", "--exact", HELPER_TEST])
        .env(ENV_HELPER, "1")
        .env(ENV_READY, &ready_path)
        .env(ENV_DAEMON_BIN, &daemon_bin)
        .env(ENV_BIND, bind_addr.to_string())
        .env(ENV_HOME, &home_dir)
        .env(ENV_STORE, &store_dir)
        .env(ENV_CONFIG, &config_dir)
        .env(ENV_DATA, &data_dir)
        .env(ENV_CLAUDE, &claude_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()?;

    // Kill and reap the helper and the Daemon on every early return.
    let mut cleanup = Cleanup {
        helper: Some(helper),
        daemon_pid: None,
    };
    let daemon_pid = wait_for_ready(
        &ready_path,
        cleanup.helper.as_mut().context("helper child")?,
    )?;
    cleanup.daemon_pid = Some(daemon_pid);

    let token_path = data_dir.join("auth-token");
    assert!(
        token_path.is_file(),
        "Daemon did not publish its auth token at {}",
        token_path.display()
    );
    assert!(
        process_alive(daemon_pid),
        "Daemon process {daemon_pid} must be running before the parent dies"
    );

    // SIGKILL skips every destructor in the helper, so only the closed pipe can stop the Daemon.
    let mut helper = cleanup.helper.take().context("helper child")?;
    assert!(
        helper.try_wait()?.is_none(),
        "helper parent exited before the test killed it"
    );
    helper.kill()?;
    let status = helper.wait()?;
    assert_eq!(
        status.signal(),
        Some(Signal::SIGKILL as i32),
        "helper parent must die from SIGKILL without running destructors"
    );

    let deadline = Instant::now() + EXIT_TIMEOUT;
    loop {
        let daemon_alive = process_alive(daemon_pid);
        let token_present = token_path.exists();
        if !daemon_alive && !token_present {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Daemon survived its parent: process alive={daemon_alive}, auth token present={token_present}"
        );
        std::thread::sleep(POLL_INTERVAL);
    }
    cleanup.daemon_pid = None;
    Ok(())
}

/// Starts the real Daemon through the real launcher, then waits to be killed.
#[test]
#[ignore = "helper process for the parent-death test in #89"]
fn parent_death_helper() -> anyhow::Result<()> {
    if std::env::var_os(ENV_HELPER).is_none() {
        return Ok(());
    }

    let config = DaemonLaunchConfig {
        bind_addr: std::env::var(ENV_BIND)?.parse()?,
        data_dir: PathBuf::from(std::env::var(ENV_DATA)?),
        daemon_bin: Some(PathBuf::from(std::env::var(ENV_DAEMON_BIN)?)),
        startup_timeout: Duration::from_secs(10),
        env_overrides: vec![
            ("ZAINO_HOME".to_owned(), std::env::var(ENV_HOME)?),
            ("ZAINO_STORE_DIR".to_owned(), std::env::var(ENV_STORE)?),
            ("ZAINO_CONFIG_DIR".to_owned(), std::env::var(ENV_CONFIG)?),
            ("ZAINO_DATA_DIR".to_owned(), std::env::var(ENV_DATA)?),
            ("ZAINO_ROLE".to_owned(), "Default".to_owned()),
            ("CLAUDE_CONFIG_DIR".to_owned(), std::env::var(ENV_CLAUDE)?),
        ],
    };

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let launched = runtime.block_on(connect_or_launch(&config))?;
    anyhow::ensure!(
        launched.process.is_some(),
        "helper must auto-start the Daemon through the launcher"
    );

    let daemon_pid = only_child_pid(std::process::id())?;
    write_ready(Path::new(&std::env::var(ENV_READY)?), daemon_pid)?;

    // Keep the launcher's pipe write end open until the parent test kills this process.
    loop {
        std::thread::sleep(Duration::from_secs(1));
    }
}

struct Cleanup {
    helper: Option<Child>,
    daemon_pid: Option<u32>,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Some(pid) = self.daemon_pid.take() {
            force_kill(pid);
        }
        if let Some(mut helper) = self.helper.take() {
            // The helper may have died before it reported the Daemon PID. Kill its child
            // processes while the parent link is still meaningful, then reap the helper.
            for pid in child_pids(helper.id()) {
                force_kill(pid);
            }
            drop(helper.kill());
            drop(helper.wait());
        }
    }
}

#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
fn wait_for_ready(path: &Path, helper: &mut Child) -> anyhow::Result<u32> {
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        if let Ok(contents) = std::fs::read_to_string(path)
            && let Ok(pid) = contents.trim().parse::<u32>()
        {
            return Ok(pid);
        }
        if let Some(status) = helper.try_wait()? {
            anyhow::bail!("helper parent exited before the Daemon became ready: {status}");
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "timed out waiting for the helper parent and the Daemon"
        );
        std::thread::sleep(POLL_INTERVAL);
    }
}

/// Returns the single child process of `parent` from the OS process table.
fn only_child_pid(parent: u32) -> anyhow::Result<u32> {
    let children = child_pids(parent);
    let child = *children.first().context("Daemon child process")?;
    anyhow::ensure!(
        children.len() == 1,
        "helper parent has more than one child process: {children:?}"
    );
    Ok(child)
}

/// Returns the direct child processes of `parent` that run `zaino-daemon`.
fn child_pids(parent: u32) -> Vec<u32> {
    let Ok(output) = Command::new("ps")
        .args(["-axo", "pid=,ppid=,comm="])
        .output()
    else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&output.stdout);
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let child_pid = fields.next()?.parse::<u32>().ok()?;
            let parent_pid = fields.next()?.parse::<u32>().ok()?;
            // Exclude the short-lived `ps` child that produced this list.
            let comm = fields.collect::<Vec<_>>().join(" ");
            (parent_pid == parent && comm.contains("zaino-daemon")).then_some(child_pid)
        })
        .collect()
}

#[expect(
    clippy::disallowed_methods,
    reason = "Test publishes the ready marker through a temporary file"
)]
fn write_ready(path: &Path, daemon_pid: u32) -> std::io::Result<()> {
    let part = path.with_extension("part");
    let mut file = std::fs::File::create(&part)?;
    writeln!(file, "{daemon_pid}")?;
    file.sync_all()?;
    std::fs::rename(&part, path)
}

fn process_alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    !matches!(
        kill(Pid::from_raw(pid), None),
        Err(nix::errno::Errno::ESRCH)
    )
}

fn force_kill(pid: u32) {
    if let Ok(pid) = i32::try_from(pid) {
        // The Daemon may have exited already; a test has no place to report the signal.
        let _signal_result = kill(Pid::from_raw(pid), Signal::SIGKILL);
    }
}

fn allocate_free_loopback_port() -> anyhow::Result<u16> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    Ok(listener.local_addr()?.port())
}
