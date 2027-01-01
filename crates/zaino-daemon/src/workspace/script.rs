use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};
use tokio_util::sync::CancellationToken;
use zaino_config::{WorkspaceScripts, read_bounded};
use zaino_protocol::{ScriptOutputEvent, WORKSPACE_SCRIPT_TIMEOUT, WorkspaceScript};

use crate::git::ChildGuard;
use crate::wake::{ExitBackoff, on_cancel};

const MAX_CONFIG_BYTES: u64 = 64 * 1024;

#[derive(Debug, thiserror::Error)]
#[error("Workspace script requires approval")]
pub(crate) struct ApprovalRequired;

#[expect(clippy::disallowed_methods, reason = "Workspace script timeout")]
pub(crate) fn run_script(
    mcp: Option<(&crate::paths::DaemonPaths, bool)>,
    cwd: &Path,
    script: WorkspaceScript,
    cancellation: &CancellationToken,
    emit: impl Fn(ScriptOutputEvent),
) -> Result<Option<i32>> {
    let canonical;
    let cwd = if mcp.is_some() {
        canonical = dunce::canonicalize(cwd)?;
        ensure!(canonical == cwd, "Workspace path changed");
        &canonical
    } else {
        cwd
    };
    let scripts = load_scripts(cwd)?;
    let command = match script {
        WorkspaceScript::Setup => {
            let Some(setup) = scripts.setup else {
                return Ok(None);
            };
            setup
        }
        WorkspaceScript::Check => scripts.check.context("no check script in zaino.toml")?,
    };
    ensure!(!command.trim().is_empty(), "Workspace script is empty");
    ensure!(!cancellation.is_cancelled(), "Workspace script cancelled");
    if let Some((paths, unattended)) = mcp {
        let name = match script {
            WorkspaceScript::Setup => "setup",
            WorkspaceScript::Check => "check",
        };
        if !crate::generate::approval::workspace_script(
            paths,
            cwd.to_str().context("invalid Workspace path")?,
            name,
            &command,
            !unattended,
        )? {
            return Err(ApprovalRequired.into());
        }
    }
    let mut command = shell_command(&command);
    crate::arena::restore(&mut command);
    if mcp.is_some() {
        command.env_clear();
        for key in [
            "PATH",
            "HOME",
            "USERPROFILE",
            "HOMEDRIVE",
            "HOMEPATH",
            "SystemRoot",
            "PATHEXT",
            "TEMP",
            "TMP",
            "TMPDIR",
        ] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
    }
    ensure!(!cancellation.is_cancelled(), "Workspace script cancelled");
    command
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = ChildGuard::spawn(&mut command).context("start Workspace script")?;
    let (sender, receiver) = mpsc::sync_channel(32);
    let cancel_sender = sender.clone();
    let _cancel = on_cancel(cancellation, move || {
        // A full queue wakes the loop too.
        drop(cancel_sender.try_send(Woke::Cancelled));
    });
    let stdout = child
        .child_mut()
        .stdout
        .take()
        .context("missing script stdout")?;
    let stderr = child
        .child_mut()
        .stderr
        .take()
        .context("missing script stderr")?;
    stream(stdout, sender.clone(), |text| ScriptOutputEvent::Stdout {
        text,
    })?;
    stream(stderr, sender, |text| ScriptOutputEvent::Stderr { text })?;
    emit(ScriptOutputEvent::Started);

    let deadline = Instant::now() + WORKSPACE_SCRIPT_TIMEOUT;
    let mut open_pipes = 2;
    let mut backoff = ExitBackoff::default();
    loop {
        ensure!(!cancellation.is_cancelled(), "Workspace script cancelled");
        let remaining = deadline.saturating_duration_since(Instant::now());
        ensure!(
            !remaining.is_zero(),
            "Workspace script timed out after {} seconds",
            WORKSPACE_SCRIPT_TIMEOUT.as_secs()
        );
        let delay = if open_pipes == 0 {
            if let Some(status) = child.try_wait()? {
                if let Some(code) = status.code() {
                    return Ok(Some(code));
                }
                bail!("Workspace script terminated without an exit code");
            }
            backoff.next_delay().min(remaining)
        } else {
            remaining
        };
        match receiver.recv_timeout(delay) {
            Ok(Woke::Output(event)) => emit(event.context("read Workspace script output")?),
            Ok(Woke::PipeClosed) => open_pipes -= 1,
            Ok(Woke::Cancelled) | Err(RecvTimeoutError::Timeout) => {}
            // The cancel registration holds a sender.
            Err(RecvTimeoutError::Disconnected) => bail!("Workspace script output was lost"),
        }
    }
}

pub(crate) fn load_scripts(cwd: &Path) -> Result<WorkspaceScripts> {
    let path = cwd.join("zaino.toml");
    match fs::symlink_metadata(&path) {
        Ok(metadata) => ensure!(metadata.is_file(), "zaino.toml must be a regular file"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(WorkspaceScripts::default());
        }
        Err(error) => return Err(error).context("inspect zaino.toml"),
    }
    let bytes = read_bounded(
        File::open(path).context("open zaino.toml")?,
        MAX_CONFIG_BYTES,
    )?
    .context("zaino.toml exceeds the size limit")?;
    let text = std::str::from_utf8(&bytes).context("zaino.toml is not UTF-8")?;
    WorkspaceScripts::parse(text).map_err(|error| {
        // TOML diagnostics can quote arbitrary repository values.
        anyhow::anyhow!(
            "invalid Workspace scripts in zaino.toml at byte {}",
            error.span().map_or(0, |span| span.start)
        )
    })
}

/// Why the wait for a script woke.
enum Woke {
    Output(io::Result<ScriptOutputEvent>),
    PipeClosed,
    Cancelled,
}

fn stream(
    mut pipe: impl Read + Send + 'static,
    sender: SyncSender<Woke>,
    event: impl Fn(String) -> ScriptOutputEvent + Send + 'static,
) -> io::Result<()> {
    std::thread::Builder::new()
        .spawn(move || {
            let mut bytes = [0; 4096];
            let mut carry = 0;
            loop {
                match pipe.read(&mut bytes[carry..]) {
                    Ok(0) => {
                        if carry != 0 {
                            drop(sender.send(Woke::Output(Ok(event(
                                String::from_utf8_lossy(&bytes[..carry]).into_owned(),
                            )))));
                        }
                        break;
                    }
                    Ok(n) => {
                        let end = carry + n;
                        // Keep a partial UTF-8 character until the next pipe read.
                        carry = bytes[..end]
                            .utf8_chunks()
                            .last()
                            .as_ref()
                            .map(std::str::Utf8Chunk::invalid)
                            .filter(|tail| {
                                std::str::from_utf8(tail)
                                    .is_err_and(|err| err.error_len().is_none())
                            })
                            .map_or(0, <[u8]>::len);
                        let complete = end - carry;
                        if complete != 0
                            && sender
                                .send(Woke::Output(Ok(event(
                                    String::from_utf8_lossy(&bytes[..complete]).into_owned(),
                                ))))
                                .is_err()
                        {
                            break;
                        }
                        bytes.copy_within(complete..end, 0);
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => {
                        drop(sender.send(Woke::Output(Err(error))));
                        break;
                    }
                }
            }
            drop(sender.send(Woke::PipeClosed));
        })
        .map(drop)
}

#[cfg(not(windows))]
fn shell_command(script: &str) -> Command {
    let mut command = crate::arena::child("/bin/sh");
    command.args(["-c", script]);
    command
}

#[cfg(windows)]
fn shell_command(script: &str) -> Command {
    use std::os::windows::process::CommandExt as _;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut command = crate::arena::child("cmd.exe");
    command
        .creation_flags(CREATE_NO_WINDOW)
        .args(["/D", "/S", "/C"])
        .raw_arg(format!("\"{script}\""));
    command
}
