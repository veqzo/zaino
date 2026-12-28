//! Shared SSH destination validation and probe classification for remote Daemons.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use zaino_protocol::{INCOMPATIBLE_VERSION, InitializeResult, escape_terminal_text};

use super::DaemonClientError;
use super::ws::WsDaemonClient;

pub(crate) struct SshProcess {
    pub(crate) stop: tokio::sync::oneshot::Sender<()>,
    pub(crate) worker: tokio::task::JoinHandle<()>,
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) pid: Option<u32>,
}

impl SshProcess {
    pub(crate) async fn stop(self) {
        drop(self.stop);
        if let Err(err) = self.worker.await {
            tracing::warn!(%err,"SSH cleanup task stopped");
        }
    }
}

/// Validates an SSH destination before any `ssh` subprocess is spawned.
///
/// Refuses empty strings, leading `-` (which SSH parses as an option), control characters,
/// whitespace, non-ASCII characters, and shell metacharacters.
pub(crate) fn validate_ssh_destination(destination: &str) -> Result<(), &'static str> {
    if destination.is_empty()
        || destination.starts_with('-')
        || !destination
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"@._-:[]".contains(&b))
    {
        return Err(
            "Invalid SSH destination. Use user@host or a host alias without spaces or a leading dash.",
        );
    }
    Ok(())
}

/// Extracts the host portion of an SSH destination to pre-fill "Name in Zaino".
pub(crate) fn ssh_destination_host(destination: &str) -> String {
    let trimmed = destination.trim();
    let host_part = trimmed.rsplit_once('@').map_or(trimmed, |(_, host)| host);
    if let Some(rest) = host_part.strip_prefix('[') {
        rest.split_once(']')
            .map_or(rest, |(host, _)| host)
            .to_owned()
    } else {
        host_part
            .split_once(':')
            .map_or(host_part, |(host, _)| host)
            .to_owned()
    }
}

/// Classified failure from testing an SSH Daemon connection (`DESIGN.md` §15.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SshProbeFailure {
    InvalidDestination(String),
    HostUnreachable(String),
    LoginRefused(String),
    ZainoNotInstalled(String),
    VersionTooOld(String),
    Failed(String),
}

impl SshProbeFailure {
    /// Short single-line message naming the reason and the next step.
    pub(crate) fn message(&self) -> &str {
        match self {
            Self::InvalidDestination(msg)
            | Self::HostUnreachable(msg)
            | Self::LoginRefused(msg)
            | Self::ZainoNotInstalled(msg)
            | Self::VersionTooOld(msg)
            | Self::Failed(msg) => msg,
        }
    }
}

/// Future that tests one SSH destination.
pub(crate) type SshProbeFuture =
    Pin<Box<dyn Future<Output = Result<InitializeResult, SshProbeFailure>> + Send>>;
/// Function that starts an SSH probe for a destination.
pub(crate) type SshProbeFn = Arc<dyn Fn(String) -> SshProbeFuture + Send + Sync>;

/// Runs the SSH probe with the real `ssh` command.
pub(crate) fn default_ssh_probe(destination: String) -> SshProbeFuture {
    Box::pin(
        async move { probe_ssh_daemon(tokio::process::Command::new("ssh"), &destination).await },
    )
}

/// Formats a successful probe result for the Add Daemon dialog status line.
pub(crate) fn format_probe_success(init: &InitializeResult) -> String {
    let version = escape_terminal_text(init.daemon_version.trim());
    match init
        .machine
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        Some(machine) => format!(
            "Daemon found · v{version} · {}",
            escape_terminal_text(machine)
        ),
        None => format!("Daemon found · v{version}"),
    }
}

/// Maps a [`DaemonClientError`] from `connect_ssh` into a user-facing probe failure.
///
/// Each message names the reason and the next step. Error text from SSH is already
/// escaped and truncated by `StderrTail` / `stdout_text_before_frame`.
pub(crate) fn classify_ssh_probe_error(err: &DaemonClientError) -> SshProbeFailure {
    match err {
        DaemonClientError::IncompatibleProtocolVersion { received, expected } => {
            SshProbeFailure::VersionTooOld(format!(
                "Daemon version is too old (protocol {received}, need {expected}). Update Zaino on this Machine, then try again."
            ))
        }
        DaemonClientError::Rpc {
            code: INCOMPATIBLE_VERSION,
            ..
        } => SshProbeFailure::VersionTooOld(
            "Daemon version is too old. Update Zaino on this Machine, then try again.".to_owned(),
        ),
        DaemonClientError::Timeout { .. } => SshProbeFailure::HostUnreachable(
            "Host is not reachable. Check the hostname, network, and SSH port, then try again."
                .to_owned(),
        ),
        other => classify_ssh_transport_message(&other.to_string()),
    }
}

fn classify_ssh_transport_message(raw: &str) -> SshProbeFailure {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("invalid ssh destination") {
        return SshProbeFailure::InvalidDestination(
            "Invalid SSH destination. Use user@host or a host alias without spaces or a leading dash."
                .to_owned(),
        );
    }
    if lower.contains("command not found")
        || lower.contains("zaino-daemon: not found")
        || lower.contains("is not recognized as an internal or external command")
        || (lower.contains("zaino-daemon") && lower.contains("no such file or directory"))
        || lower.contains("exit status 127")
    {
        return SshProbeFailure::ZainoNotInstalled(
            "Zaino is not installed on this Machine. Install it there, then try again.".to_owned(),
        );
    }
    if lower.contains("permission denied")
        || lower.contains("authentication failed")
        || lower.contains("host key verification failed")
        || lower.contains("too many authentication failures")
        || lower.contains("no mutual signature")
        || lower.contains("publickey")
    {
        return SshProbeFailure::LoginRefused(
            "SSH login was refused. Check your SSH key, user name, and host key, then try again."
                .to_owned(),
        );
    }
    if lower.contains("could not resolve hostname")
        || lower.contains("name or service not known")
        || lower.contains("nodename nor servname")
        || lower.contains("connection timed out")
        || lower.contains("operation timed out")
        || lower.contains("handshake timed out")
        || lower.contains("connection refused")
        || lower.contains("no route to host")
        || lower.contains("network is unreachable")
    {
        return SshProbeFailure::HostUnreachable(
            "Host is not reachable. Check the hostname, network, and SSH port, then try again."
                .to_owned(),
        );
    }
    let detail = raw
        .lines()
        .find(|line| !line.trim().is_empty())
        .map_or("SSH connection failed", str::trim);
    let safe = escape_terminal_text(detail);
    let limited: String = safe.chars().take(160).collect();
    SshProbeFailure::Failed(format!(
        "{limited}. Check the SSH destination and try again."
    ))
}

/// Tests an SSH Daemon connection using the shared [`WsDaemonClient::connect_ssh`] path.
///
/// Validates `destination` before spawning SSH and cleanly stops the SSH child on success.
/// Dropping the returned future stops and kills the SSH child (`kill_on_drop(true)` and
/// [`SshProcess`]'s drop handler).
pub(crate) async fn probe_ssh_daemon(
    mut ssh: tokio::process::Command,
    destination: &str,
) -> Result<InitializeResult, SshProbeFailure> {
    if let Err(msg) = validate_ssh_destination(destination) {
        return Err(SshProbeFailure::InvalidDestination(msg.to_owned()));
    }
    // The test connection must not forward the SSH agent or ports.
    ssh.args(["-oForwardAgent=no", "-oClearAllForwardings=yes"]);
    match WsDaemonClient::connect_ssh(ssh, destination).await {
        Ok((mut client, init)) => {
            if let Some(ssh) = client.cleanup.take() {
                ssh.stop().await;
            }
            Ok(init)
        }
        Err(err) => Err(classify_ssh_probe_error(&err)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_ssh_destinations_and_refuses_options_and_control_chars() {
        for valid in [
            "build-server",
            "me@build-server",
            "user@host.example.com",
            "user@host.example.com:2222",
            "user@[::1]:2222",
            "my_host-1.local",
        ] {
            assert!(
                validate_ssh_destination(valid).is_ok(),
                "expected valid destination: {valid:?}"
            );
        }

        for invalid in [
            "",
            "-oProxyCommand=id",
            "-bad",
            "--version",
            "me@host\nwhoami",
            "me@host\r",
            "me@host\0",
            "me@host\x1b[31m",
            "me@host with space",
            "me@host;whoami",
            "me@host|cat",
            "me@$(id)",
            "me@`id`",
            "me@höst",
        ] {
            assert!(
                validate_ssh_destination(invalid).is_err(),
                "expected invalid destination: {invalid:?}"
            );
        }
    }

    #[test]
    fn extracts_host_from_destination() {
        assert_eq!(ssh_destination_host("me@build-server"), "build-server");
        assert_eq!(ssh_destination_host("build-server"), "build-server");
        assert_eq!(
            ssh_destination_host("user@host.example.com:2222"),
            "host.example.com"
        );
        assert_eq!(ssh_destination_host("user@[::1]:2222"), "::1");
        assert_eq!(ssh_destination_host("me@"), "");
        assert_eq!(ssh_destination_host("  me@vps  "), "vps");
    }

    #[test]
    fn classifies_all_probe_errors_with_next_step() {
        let invalid = classify_ssh_probe_error(&DaemonClientError::Transport {
            detail: "invalid SSH destination".to_owned(),
        });
        assert!(matches!(invalid, SshProbeFailure::InvalidDestination(_)));

        let unreachable = classify_ssh_probe_error(&DaemonClientError::Transport {
            detail: "ssh: Could not resolve hostname nope.invalid".to_owned(),
        });
        assert!(matches!(unreachable, SshProbeFailure::HostUnreachable(_)));
        assert!(unreachable.message().contains("try again"));

        let refused = classify_ssh_probe_error(&DaemonClientError::Transport {
            detail: "Permission denied (publickey).".to_owned(),
        });
        assert!(matches!(refused, SshProbeFailure::LoginRefused(_)));
        assert!(refused.message().contains("SSH key"));

        let missing = classify_ssh_probe_error(&DaemonClientError::Transport {
            detail: "bash: line 1: zaino-daemon: command not found".to_owned(),
        });
        assert!(matches!(missing, SshProbeFailure::ZainoNotInstalled(_)));
        assert!(missing.message().contains("Install"));

        let old = classify_ssh_probe_error(&DaemonClientError::IncompatibleProtocolVersion {
            received: 1,
            expected: 3,
        });
        assert!(matches!(old, SshProbeFailure::VersionTooOld(_)));
        assert!(old.message().contains("Update Zaino"));

        let old_rpc = classify_ssh_probe_error(&DaemonClientError::Rpc {
            code: INCOMPATIBLE_VERSION,
            message: "old".to_owned(),
            data: None,
        });
        assert!(matches!(old_rpc, SshProbeFailure::VersionTooOld(_)));
    }

    #[test]
    fn fallback_probe_error_escapes_control_characters() {
        let err = classify_ssh_probe_error(&DaemonClientError::Transport {
            detail: "bad\x1b[31merror".to_owned(),
        });
        assert!(!err.message().contains('\x1b'));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn invalid_destination_does_not_start_ssh() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::TempDir::new().unwrap();
        let marker = dir.path().join("started");
        let script = dir.path().join("fake-ssh");
        std::fs::write(
            &script,
            format!("#!/bin/sh\necho started > '{}'\n", marker.display()),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        for bad in ["-oProxyCommand=id", "host\nwhoami", "host;id"] {
            let err = probe_ssh_daemon(tokio::process::Command::new(&script), bad)
                .await
                .expect_err("must refuse bad destination");
            assert!(matches!(err, SshProbeFailure::InvalidDestination(_)));
            assert!(
                !marker.exists(),
                "fake ssh must not have started for {bad:?}"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_passes_forwarding_safe_options_only_for_the_test_connection() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::TempDir::new().unwrap();
        let script = dir.path().join("fake-ssh");
        std::fs::write(
            &script,
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$ARGS_FILE\"\nexit 255\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let probe_args = dir.path().join("probe-args");
        let mut probe_ssh = tokio::process::Command::new(&script);
        probe_ssh.env("ARGS_FILE", &probe_args);
        let err = probe_ssh_daemon(probe_ssh, "me@build-server")
            .await
            .expect_err("fake ssh exits with an error");
        assert!(matches!(
            err,
            SshProbeFailure::LoginRefused(_) | SshProbeFailure::Failed(_)
        ));
        let args = std::fs::read_to_string(&probe_args).unwrap();
        let lines: Vec<&str> = args.lines().collect();
        assert!(lines.contains(&"-oForwardAgent=no"), "{args}");
        assert!(lines.contains(&"-oClearAllForwardings=yes"), "{args}");
        assert!(!args.contains("StrictHostKeyChecking"), "{args}");

        let normal_args = dir.path().join("normal-args");
        let mut normal_ssh = tokio::process::Command::new(&script);
        normal_ssh.env("ARGS_FILE", &normal_args);
        WsDaemonClient::connect_ssh(normal_ssh, "me@build-server")
            .await
            .expect_err("fake ssh exits with an error");
        let normal = std::fs::read_to_string(&normal_args).unwrap();
        assert!(!normal.contains("ForwardAgent"), "{normal}");
        assert!(!normal.contains("ClearAllForwardings"), "{normal}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancelling_probe_kills_fake_ssh_child() {
        use std::os::unix::fs::PermissionsExt as _;
        use std::time::Duration;

        let dir = tempfile::TempDir::new().unwrap();
        let pid_file = dir.path().join("ssh.pid");
        let script = dir.path().join("fake-ssh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho $$ > '{}'\nexec sleep 30\n",
                pid_file.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let task = tokio::spawn(probe_ssh_daemon(
            tokio::process::Command::new(&script),
            "me@build-server",
        ));

        let pid: u32 = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(raw) = std::fs::read_to_string(&pid_file)
                    && let Ok(pid) = raw.trim().parse::<u32>()
                {
                    break pid;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("fake ssh should record its pid");

        task.abort();
        drop(task.await);

        let exited = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let alive = std::path::Path::new(&format!("/proc/{pid}")).exists();
                if !alive {
                    break;
                }
                // Treat a zombie awaiting reaping or already gone as stopped after kill.
                if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat"))
                    && stat.contains(") Z ")
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(
            exited.is_ok(),
            "fake ssh process {pid} should be gone after cancel"
        );
    }
}
