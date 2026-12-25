//! Unix shutdown signal proof for the real Daemon binary.

use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::Context as _;
use futures_util::{SinkExt as _, StreamExt as _};
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpStream;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
use zaino_protocol::{
    DaemonAuth, METHOD_INITIALIZE, METHOD_SESSION_CREATE, METHOD_WORKSPACE_ADD, PROTOCOL_VERSION,
};

type WsClient = WebSocketStream<MaybeTlsStream<TcpStream>>;

const READY_TIMEOUT: Duration = Duration::from_secs(20);
const EXIT_TIMEOUT: Duration = Duration::from_secs(10);
const POLL_INTERVAL: Duration = Duration::from_millis(10);

struct RunningDaemon {
    child: tokio::process::Child,
    daemon_pid: u32,
    harness_pid: u32,
    _tmp: TempDir,
    token_path: PathBuf,
}

impl RunningDaemon {
    async fn start() -> anyhow::Result<Self> {
        let tmp = TempDir::new()?;
        let home = tmp.path().join("home");
        let store = tmp.path().join("store");
        let config = tmp.path().join("config");
        let data = tmp.path().join("data");
        let claude = tmp.path().join("claude");
        std::fs::create_dir_all(&home)?;
        std::fs::create_dir_all(&store)?;
        std::fs::create_dir_all(&config)?;
        std::fs::create_dir_all(&data)?;
        std::fs::create_dir_all(&claude)?;

        let daemon_bin = env!("CARGO_BIN_EXE_zaino-daemon");
        let init = std::process::Command::new(daemon_bin)
            .args(["init", "--machine", "signals-test"])
            .env_remove("ZAINO_ROLE")
            .env("ZAINO_HOME", &home)
            .env("ZAINO_STORE_DIR", &store)
            .env("ZAINO_CONFIG_DIR", &config)
            .env("ZAINO_DATA_DIR", &data)
            .output()?;
        anyhow::ensure!(
            init.status.success(),
            "zaino-daemon init failed: {}",
            String::from_utf8_lossy(&init.stderr)
        );

        let pid_path = tmp.path().join("harness.pid");
        write_daemon_settings(&config, &pid_path)?;

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        drop(listener);

        let log_path = tmp.path().join("daemon.log");
        let stderr = std::fs::File::create(&log_path)?;
        let mut child = tokio::process::Command::new(daemon_bin)
            .args(["serve", "--bind", &format!("127.0.0.1:{port}")])
            .env("ZAINO_HOME", &home)
            .env("ZAINO_STORE_DIR", &store)
            .env("ZAINO_CONFIG_DIR", &config)
            .env("ZAINO_DATA_DIR", &data)
            .env("ZAINO_ROLE", "Default")
            .env("CLAUDE_CONFIG_DIR", &claude)
            .env(
                "CLAUDE_CODE_OAUTH_TOKEN",
                "synthetic-signals-login", // secret-scan:allow
            )
            .env("RUST_LOG", "zaino_daemon=warn")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr))
            .kill_on_drop(true)
            .spawn()?;
        let daemon_pid = child.id().context("Daemon process id")?;

        let token_path = data.join("auth-token");
        let deadline = Instant::now() + READY_TIMEOUT;
        let token = loop {
            if let Ok(raw) = std::fs::read_to_string(&token_path)
                && !raw.trim().is_empty()
            {
                break raw;
            }
            if let Some(status) = child.try_wait()? {
                let log = std::fs::read_to_string(&log_path).unwrap_or_default();
                anyhow::bail!("Daemon exited before ready with {status}: {log}");
            }
            anyhow::ensure!(
                Instant::now() < deadline,
                "Daemon did not publish its auth token"
            );
            tokio::time::sleep(POLL_INTERVAL).await;
        };

        let repo = tmp.path().join("repo");
        init_git_repo(&repo)?;
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let mut ws = connect(addr, &token).await?;
        let initialized = send_rpc(
            &mut ws,
            1,
            METHOD_INITIALIZE,
            Some(json!({
                "protocol_version": PROTOCOL_VERSION,
                "nonce": ([42_u8; 32]),
                "client_name": "signals-test",
                "client_version": "0.1.0",
                "capabilities": { "live_notifications": true, "session_progress": true }
            })),
        )
        .await?;
        anyhow::ensure!(
            initialized["error"].is_null(),
            "initialize failed: {initialized}"
        );

        let added = send_rpc(
            &mut ws,
            2,
            METHOD_WORKSPACE_ADD,
            Some(json!({ "path": repo })),
        )
        .await?;
        let workspace_id = added["result"]["workspace"]["id"]
            .as_str()
            .context("workspace id")?
            .to_owned();
        let created = send_rpc(
            &mut ws,
            3,
            METHOD_SESSION_CREATE,
            Some(json!({
                "workspace_id": workspace_id,
                "harness": "claude",
                "title": "Signal shutdown"
            })),
        )
        .await?;
        anyhow::ensure!(created["error"].is_null(), "create failed: {created}");

        let harness_pid = wait_for_pid(&pid_path).await?;
        anyhow::ensure!(
            process_alive(harness_pid),
            "Harness process {harness_pid} was not running before the signal"
        );
        Ok(Self {
            child,
            daemon_pid,
            harness_pid,
            _tmp: tmp,
            token_path,
        })
    }

    async fn stop_cleanly_on(&mut self, signal: Signal) -> anyhow::Result<()> {
        let pid = i32::try_from(self.daemon_pid).context("Daemon pid fits in i32")?;
        kill(Pid::from_raw(pid), signal).context("send first signal")?;
        // A second signal during shutdown must not skip cleanup.
        let _second = kill(Pid::from_raw(pid), signal);
        let status = tokio::time::timeout(EXIT_TIMEOUT, self.child.wait())
            .await
            .with_context(|| format!("Daemon did not exit after {signal:?}"))??;
        anyhow::ensure!(
            status.success() && status.signal().is_none(),
            "Daemon did not exit cleanly after {signal:?}: {status:?}"
        );
        anyhow::ensure!(
            !self.token_path.exists(),
            "auth-token remained after {signal:?}"
        );
        wait_for_process_gone(self.harness_pid).await
    }
}

impl Drop for RunningDaemon {
    fn drop(&mut self) {
        force_kill(self.harness_pid);
        force_kill(self.daemon_pid);
    }
}

#[tokio::test]
async fn serve_stops_cleanly_on_sigterm() -> anyhow::Result<()> {
    for signal in [Signal::SIGTERM, Signal::SIGHUP] {
        let mut daemon = RunningDaemon::start().await?;
        daemon.stop_cleanly_on(signal).await?;
    }
    Ok(())
}

#[tokio::test]
async fn serve_stops_cleanly_on_sigint() -> anyhow::Result<()> {
    let mut daemon = RunningDaemon::start().await?;
    daemon.stop_cleanly_on(Signal::SIGINT).await
}

fn write_daemon_settings(config_dir: &Path, pid_path: &Path) -> anyhow::Result<()> {
    let path = config_dir.join("daemon.toml");
    let existing = match std::fs::read_to_string(&path) {
        Ok(contents) => contents,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(err.into()),
    };
    let programs = format!(
        "[programs.\"claude-agent-acp\"]\ncommand = {}\nargs = [{}, {}, {}]\n",
        toml_string(env!("CARGO_BIN_EXE_fake-acp-agent")),
        toml_string("--ignore-stdin-eof"),
        toml_string("--pid-file"),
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

fn init_git_repo(dir: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir)?;
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["init", "-b", "main"])
        .output()?;
    anyhow::ensure!(
        out.status.success(),
        "git init failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}

async fn connect(addr: SocketAddr, token: &str) -> anyhow::Result<WsClient> {
    let url = format!("ws://{addr}");
    let mut req = url.into_client_request()?;
    let key = req
        .headers()
        .get(http::header::SEC_WEBSOCKET_KEY)
        .context("WebSocket key")?
        .as_bytes()
        .to_vec();
    let credential = DaemonAuth::new(token.trim()).upgrade_token(&key);
    req.headers_mut().insert(
        http::header::AUTHORIZATION,
        format!("Bearer {credential}").parse()?,
    );
    let (ws, _) = connect_async(req).await?;
    Ok(ws)
}

async fn send_rpc(
    ws: &mut WsClient,
    id: i64,
    method: &str,
    params: Option<Value>,
) -> anyhow::Result<Value> {
    let mut payload = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
    });
    if let Some(params) = params {
        payload["params"] = params;
    }
    ws.send(Message::Text(payload.to_string().into())).await?;
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        anyhow::ensure!(
            Instant::now() < deadline,
            "timed out waiting for reply to {method}"
        );
        let message = tokio::time::timeout(READY_TIMEOUT, ws.next())
            .await?
            .context("WebSocket closed")??;
        if let Message::Text(text) = message {
            let value: Value = serde_json::from_str(&text)?;
            if value.get("id").and_then(Value::as_i64) == Some(id) {
                return Ok(value);
            }
        }
    }
}

async fn wait_for_pid(path: &Path) -> anyhow::Result<u32> {
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        if let Ok(raw) = std::fs::read_to_string(path)
            && let Ok(pid) = raw.trim().parse::<u32>()
        {
            return Ok(pid);
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "Harness did not write its PID file {}",
            path.display()
        );
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

async fn wait_for_process_gone(pid: u32) -> anyhow::Result<()> {
    let deadline = Instant::now() + EXIT_TIMEOUT;
    while process_alive(pid) {
        anyhow::ensure!(
            Instant::now() < deadline,
            "Harness process {pid} survived Daemon shutdown"
        );
        tokio::time::sleep(POLL_INTERVAL).await;
    }
    Ok(())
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
        let _signal_result = kill(Pid::from_raw(pid), Signal::SIGKILL);
    }
}
