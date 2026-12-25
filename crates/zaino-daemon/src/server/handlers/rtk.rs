use super::{
    CancellationToken, JsonRpcError, ServerState, Value, parse_required_params,
    reject_unexpected_params, run_blocking, to_json,
};
use crate::programs::{ExternalProgram, ProgramSpec};
use std::{
    fs,
    io::{self, Write},
    path::Path,
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt as _},
    process::Command,
};
use zaino_protocol::{METHOD_RTK_INSTALL, METHOD_RTK_WIRE, RtkInstallParams, RtkStatus};

const RTK_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

// Reject overlapping installs across connections without blocking Store edits.
fn reserve_install() -> Result<tokio::sync::MutexGuard<'static, ()>, JsonRpcError> {
    static INSTALL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    INSTALL
        .try_lock()
        .map_err(|_| JsonRpcError::domain_error("RTK install already running"))
}

#[test]
fn overlapping_install_is_rejected_until_guard_drops() {
    let first = reserve_install();
    assert!(first.is_ok());
    assert!(reserve_install().is_err());
    drop(first);
    assert!(reserve_install().is_ok());
}

pub(super) async fn handle(
    state: &ServerState,
    method: &str,
    params: Option<Value>,
    cancel: CancellationToken,
) -> Result<Value, JsonRpcError> {
    let programs = state.paths.programs();
    let _install_guard;
    let _exclusive;
    let _probe;
    if method == METHOD_RTK_INSTALL {
        if !parse_required_params::<RtkInstallParams>(params)?.confirmed {
            return Err(JsonRpcError::invalid_params(
                "Confirm RTK installation first",
            ));
        }
        _install_guard = reserve_install()?;
        // Wait for earlier probes and exclude new ones through post-install verification.
        _exclusive = state.rtk_probes.write().await;
        run(programs.get(ExternalProgram::RtkInstaller), &[], &cancel).await?;
    } else {
        reject_unexpected_params(params)?;
        _probe = state
            .rtk_probes
            .try_read()
            .map_err(|_| JsonRpcError::domain_error("RTK install in progress"))?;
    }
    let spec = programs.get(ExternalProgram::Rtk);
    // Verified locally with RTK 1.3.0: `rtk --version` and `rtk gain --help`.
    // A namesake can print the same version prefix but lack token accounting.
    let probe = run(spec, &["--version"], &cancel).await?;
    let found = probe.is_some();
    let mut version = probe.filter(|line| {
        line.starts_with("rtk ") && line.len() <= 128 && !line.contains(char::is_control)
    });
    if version.is_some() {
        let help = run(spec, &["gain", "--help"], &cancel).await?;
        if !help.is_some_and(|text| is_gain_help(&text)) {
            version = None;
        }
    }
    let other_tool = found && version.is_none();
    if other_tool && matches!(method, METHOD_RTK_INSTALL | METHOD_RTK_WIRE) {
        return Err(JsonRpcError::domain_error(
            "Other tool named rtk on the Daemon PATH",
        ));
    }
    if version.is_none() && method == METHOD_RTK_INSTALL {
        return Err(JsonRpcError::domain_error(
            "Installer finished but rtk is missing from the Daemon PATH",
        ));
    }
    let wire = method == METHOD_RTK_WIRE;
    if wire && version.is_none() {
        return Err(JsonRpcError::domain_error("Install RTK before wiring"));
    }
    let dir = state.paths.store_root().as_path().join("hooks");
    let lock = state.mutation_lock.clone();
    let guard = if wire {
        Some(lock.lock_owned().await)
    } else {
        None
    };
    let wired = run_blocking(move || {
        let _guard = guard;
        if cancel.is_cancelled() {
            return Err(JsonRpcError::domain_error("RTK request cancelled"));
        }
        hooks(&dir, wire).map_err(|e| JsonRpcError::domain_error(format!("RTK Store hooks: {e}")))
    })
    .await?;
    to_json(&RtkStatus {
        version,
        wired,
        other_tool,
    })
}

fn is_gain_help(text: &str) -> bool {
    text.contains("token savings")
        && text.lines().any(|line| {
            let Some((program, rest)) = line
                .trim()
                .strip_prefix("Usage: ")
                .and_then(|usage| usage.rsplit_once(" gain"))
            else {
                return false;
            };
            let file = program.rsplit(['/', '\\']).next().unwrap_or_default();
            (rest.is_empty() || rest.starts_with(' '))
                && Path::new(file)
                    .file_stem()
                    .is_some_and(|stem| stem.eq_ignore_ascii_case("rtk"))
        })
}

async fn run(
    spec: &ProgramSpec,
    args: &[&str],
    cancel: &CancellationToken,
) -> Result<Option<String>, JsonRpcError> {
    let name = spec.command().to_string_lossy();
    let mut command = Command::new(spec.command());
    command
        .args(spec.leading_args())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command.args(args);
    let install = args.is_empty();
    let timeout = if install {
        zaino_protocol::daemon_timeout(METHOD_RTK_INSTALL)
            .ok_or_else(|| JsonRpcError::domain_error("rtk.install has no Daemon time limit"))?
    } else {
        RTK_PROBE_TIMEOUT
    };
    let mut child = match command.spawn() {
        Err(e) if !install && e.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result.map_err(|e| JsonRpcError::domain_error(format!("{name}: {e}")))?,
    };
    let mut stdout = Vec::new();
    let mut stdout_tail = TailBuffer::default();
    let mut stderr = TailBuffer::default();
    let out = child.stdout.take();
    let err = child.stderr.take();
    // kill_on_drop also covers a disconnected WebSocket dropping the request.
    let result = tokio::select! {
        biased;
        () = cancel.cancelled() => Err(io::Error::other("request cancelled")),
        result = async {
            let wait = async {
                tokio::time::timeout(timeout, child.wait()).await
                    .map_err(|_| io::Error::other("timed out"))?
            };
            tokio::pin!(wait);
            let pipes = async {
                if install {
                    tokio::try_join!(
                        drain_tail(out, &mut stdout_tail),
                        drain_tail(err, &mut stderr),
                    )
                } else {
                    tokio::try_join!(
                        drain_start(out, &mut stdout),
                        drain_tail(err, &mut stderr),
                    )
                }
            };
            tokio::pin!(pipes);
            tokio::select! {
                drained = &mut pipes => {
                    drained?;
                    wait.await
                }
                status = &mut wait => {
                    let status = status?;
                    // Descendants may inherit the pipes. Keep partial output and
                    // let the direct child's exit decide the result.
                    if let Ok(Err(error)) = tokio::time::timeout(Duration::from_millis(150), pipes).await {
                        tracing::debug!(%error, "RTK pipe read failed after exit");
                    }
                    Ok(status)
                }
            }
        } => result,
    };
    let diagnostic = || {
        let err_line = stderr.last_line();
        if install && err_line.is_empty() {
            stdout_tail.last_line()
        } else {
            err_line
        }
    };
    let status = match result {
        Ok(output) => output,
        Err(e) => {
            drop(child.kill().await);
            return Err(process_error(&name, &e, diagnostic()));
        }
    };
    if !status.success() && args == ["gain", "--help"] {
        // The executable exists but rejected the identity probe.
        return Ok(Some(String::new()));
    }
    if !status.success() {
        return Err(process_error(&name, &status, diagnostic()));
    }
    if install {
        return Ok(None);
    }
    Ok(Some(String::from_utf8_lossy(&stdout).trim().to_owned()))
}

fn contains_secret(line: &str) -> bool {
    if zaino_config::is_secret_value_pattern(line) {
        return true;
    }
    line.split_whitespace().any(|token| {
        let trimmed = token.trim_matches(|ch: char| matches!(ch, ',' | ';' | ')' | '('));
        let unquoted = trimmed
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| {
                trimmed
                    .strip_prefix('\'')
                    .and_then(|s| s.strip_suffix('\''))
            })
            .unwrap_or(trimmed);
        let Some((key, value)) = unquoted.split_once('=') else {
            return false;
        };
        let key = key.trim_start_matches('-');
        zaino_config::secret_key_value(key, value, false, false)
    })
}

fn process_error(name: &str, status: &dyn std::fmt::Display, bytes: &[u8]) -> JsonRpcError {
    let output = String::from_utf8_lossy(bytes);
    let line = output
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default();
    let reason = if contains_secret(line) {
        "[redacted]".to_owned()
    } else {
        line.chars().take(240).collect::<String>()
    };
    JsonRpcError::domain_error(format!("{name} failed ({status}): {reason}"))
}

#[test]
fn process_error_hides_credentials_before_truncation() {
    let line = format!("{}Bearer syntheticcredential1234567890", " ".repeat(225));
    let error = process_error("rtk", &"timed out", line.as_bytes());
    assert_eq!(error.message, "rtk failed (timed out): [redacted]");
    let safe = process_error("rtk", &"timed out", b"version unavailable");
    assert!(safe.message.ends_with("version unavailable"));
}

#[test]
fn process_error_redacts_url_credentials_and_password_assignments() {
    for secret in [
        "proxy error via https://user:syntheticpass@proxy.example/rtk",
        "login failed: password=syntheticpass",
        "curl --password=syntheticpass https://example.test",
    ] {
        let error = process_error("rtk", &"exit status: 1", secret.as_bytes());
        assert_eq!(
            error.message, "rtk failed (exit status: 1): [redacted]",
            "{secret}"
        );
    }
    for safe in [
        "proxy error via https://user@proxy.example/rtk",
        "login failed: password=redacted",
        "formula=rtk-ai/tap/rtk",
    ] {
        let error = process_error("rtk", &"exit status: 1", safe.as_bytes());
        assert!(error.message.ends_with(safe), "{}: {safe}", error.message);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn long_last_line_redacts_before_truncating_tail() -> anyhow::Result<()> {
    let line = format!(
        "{} Bearer syntheticcredential1234567890{}",
        "a".repeat(90),
        "z".repeat(4080)
    );
    let spec = ProgramSpec::new(
        "sh",
        ["-c", &format!("printf '%s\\n' '{line}' >&2; exit 1")],
    );
    let err = run(&spec, &[], &CancellationToken::new())
        .await
        .expect_err("non-zero exit should fail");
    assert_eq!(err.message, "sh failed (exit status: 1): [redacted]");
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn install_cancel_falls_back_to_stdout_when_stderr_is_empty() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let ready = dir.path().join("ready");
    let spec = ProgramSpec::new(
        "sh",
        [
            "-c",
            "printf 'stdout cancel reason\\n'; touch \"$1\"; sleep 5",
            "sh",
            &ready.to_string_lossy(),
        ],
    );
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    let watcher = tokio::spawn(async move {
        while !ready.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // Allow the pipe read task a moment to drain the flushed line before cancelling.
        tokio::time::sleep(Duration::from_millis(50)).await;
        trigger.cancel();
    });
    let err = run(&spec, &[], &cancel)
        .await
        .expect_err("cancelled install should fail");
    watcher.await?;
    assert_eq!(
        err.message,
        "sh failed (request cancelled): stdout cancel reason"
    );
    Ok(())
}

const TAIL_LINE_LIMIT: usize = 4096;

#[derive(Default)]
struct TailBuffer {
    last_nonempty: Vec<u8>,
    current: Vec<u8>,
    current_has_non_ws: bool,
}

impl TailBuffer {
    fn push(&mut self, chunk: &[u8]) {
        for &byte in chunk {
            if byte == b'\n' {
                if self.current_has_non_ws {
                    std::mem::swap(&mut self.last_nonempty, &mut self.current);
                }
                self.current.clear();
                self.current_has_non_ws = false;
                continue;
            }
            if !byte.is_ascii_whitespace() {
                self.current_has_non_ws = true;
            }
            if self.current.len() < TAIL_LINE_LIMIT {
                self.current.push(byte);
            }
        }
    }

    fn last_line(&self) -> &[u8] {
        if self.current_has_non_ws {
            &self.current
        } else {
            &self.last_nonempty
        }
    }
}

// Drain both pipes concurrently. Package managers can emit long progress logs.
async fn drain_start(pipe: Option<impl AsyncRead + Unpin>, bytes: &mut Vec<u8>) -> io::Result<()> {
    let mut pipe = pipe.ok_or_else(|| io::Error::other("missing process pipe"))?;
    let mut buffer = [0; 4096];
    loop {
        let n = pipe.read(&mut buffer).await?;
        if n == 0 {
            return Ok(());
        }
        let count = n.min(65536 - bytes.len());
        bytes.extend_from_slice(&buffer[..count]);
    }
}

async fn drain_tail(pipe: Option<impl AsyncRead + Unpin>, tail: &mut TailBuffer) -> io::Result<()> {
    let mut pipe = pipe.ok_or_else(|| io::Error::other("missing process pipe"))?;
    let mut buffer = [0; 4096];
    loop {
        let n = pipe.read(&mut buffer).await?;
        if n == 0 {
            return Ok(());
        }
        tail.push(&buffer[..n]);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn installer_exit_wins_over_inherited_unix_pipes() -> anyhow::Result<()> {
    let spec = ProgramSpec::new("sh", ["-c", "sleep 4 & exit 0"]);
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        run(&spec, &[], &CancellationToken::new()),
    )
    .await?;
    assert!(result.is_ok(), "{result:?}");
    Ok(())
}

fn hooks(dir: &Path, wire: bool) -> io::Result<bool> {
    match dir.symlink_metadata() {
        Ok(meta) if !meta.is_dir() => {
            return Err(io::Error::other("hooks must be a real directory"));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if !wire {
                return Ok(false);
            }
            fs::create_dir(dir)?;
        }
        Err(e) => return Err(e),
        Ok(_) => {}
    }
    // Preflight both names. A failed second publish leaves the first complete
    // and a retry skips it. Never replace a foreign file, including a symlink.
    let mut pending = Vec::new();
    for harness in zaino_harness::Harness::ALL {
        let Some(body) = harness.rtk_hook() else {
            continue;
        };
        let name = format!("rtk-{harness}.toml");
        let path = dir.join(&name);
        match path.symlink_metadata() {
            Ok(meta)
                if meta.is_file()
                    && meta.len() == body.len() as u64
                    && fs::read(&path)? == body.as_bytes() => {}
            Ok(_) if !wire => return Ok(false),
            Ok(_) => return Err(io::Error::other(format!("refusing to replace {name}"))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if !wire {
                    return Ok(false);
                }
                let mut file = tempfile::NamedTempFile::new_in(dir)?;
                file.write_all(body.as_bytes())?;
                pending.push((file, path));
            }
            Err(e) => return Err(e),
        }
    }
    for (file, path) in pending {
        file.persist_noclobber(path)?;
    }
    Ok(true)
}
