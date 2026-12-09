use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::Context as _;
use tempfile::TempDir;
use zaino::daemon_client::{DaemonClient, DaemonNotification, MockDaemonClient};
use zaino::daemon_launcher::{DaemonLaunchConfig, DaemonLaunchError, connect_or_launch};
use zaino::model::ConnectionState;
use zaino_protocol::{ConfigListParams, PROTOCOL_VERSION};

#[test]
fn client_uses_current_protocol_version() {
    assert_eq!(zaino::protocol_version().as_u32(), PROTOCOL_VERSION);
}

#[tokio::test]
async fn mock_daemon_client_supports_offline_and_notifications() -> anyhow::Result<()> {
    let mock = MockDaemonClient::new();
    let init = mock.initialize().await?;
    assert_eq!(init.protocol_version.as_u32(), PROTOCOL_VERSION);

    mock.set_offline(Some("daemon stopped".to_owned()));
    let Err(err) = mock.initialize().await else {
        anyhow::bail!("offline error expected");
    };
    assert!(err.to_string().contains("daemon stopped"));

    let mut rx = mock.subscribe_notifications();
    mock.emit_notification(DaemonNotification::ConfigChanged(
        zaino_protocol::ConfigChangedNotification {
            paths: vec!["rules/test.md".to_owned()],
            reason: "filesystem".to_owned(),
        },
    ));
    let notif = rx.recv().await?;
    assert!(matches!(notif, DaemonNotification::ConfigChanged(_)));
    Ok(())
}

#[tokio::test]
async fn launch_reports_spawn_error_when_daemon_binary_is_missing() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let data_dir = tmp.path().join("data");
    write_token(&data_dir)?;

    // A free port with nothing listening makes the first connect fail with ConnectionRefused.
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let bind_addr = listener.local_addr()?;
    drop(listener);

    let config = DaemonLaunchConfig {
        bind_addr,
        data_dir,
        daemon_bin: Some(tmp.path().join("missing-zaino-daemon")),
        startup_timeout: Duration::from_millis(50),
        env_overrides: Vec::new(),
    };

    let result = connect_or_launch(&config).await;
    assert!(matches!(result, Err(DaemonLaunchError::Spawn { .. })));
    Ok(())
}

#[tokio::test]
async fn launch_returns_non_refused_connect_errors_instead_of_spawning() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let data_dir = tmp.path().join("data");
    write_token(&data_dir)?;

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let bind_addr = listener.local_addr()?;
    let _accept = std::thread::spawn(move || {
        if let Ok((stream, _)) = listener.accept() {
            drop(stream);
        }
    });

    let config = DaemonLaunchConfig {
        bind_addr,
        data_dir,
        daemon_bin: Some(tmp.path().join("missing-zaino-daemon")),
        startup_timeout: Duration::from_millis(50),
        env_overrides: Vec::new(),
    };

    let result = connect_or_launch(&config).await;
    assert!(matches!(result, Err(DaemonLaunchError::Client(_))));
    Ok(())
}

fn write_token(data_dir: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(data_dir)?;
    let path = data_dir.join("auth-token");
    std::fs::write(&path, "client-it-token")?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }

    Ok(())
}

#[tokio::test]
async fn ws_daemon_client_auto_starts_live_daemon_and_receives_watch_notifications()
-> anyhow::Result<()> {
    let daemon_bin = resolve_or_build_daemon_bin()?;
    let tmp = TempDir::new()?;
    let home_dir = tmp.path().join("home");
    let store_dir = tmp.path().join("store");
    let config_dir = tmp.path().join("config");
    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&home_dir)?;
    std::fs::create_dir_all(&config_dir)?;
    std::fs::create_dir_all(&data_dir)?;

    let init_out = Command::new(&daemon_bin)
        .args(["init", "--machine", "client-it"])
        .env("ZAINO_HOME", &home_dir)
        .env("ZAINO_STORE_DIR", &store_dir)
        .env("ZAINO_CONFIG_DIR", &config_dir)
        .env("ZAINO_DATA_DIR", &data_dir)
        .output()?;
    anyhow::ensure!(
        init_out.status.success(),
        "zaino-daemon init failed: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );

    let free_port = allocate_free_loopback_port()?;
    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), free_port);

    let launch_cfg = DaemonLaunchConfig {
        bind_addr,
        data_dir: data_dir.clone(),
        daemon_bin: Some(daemon_bin),
        startup_timeout: Duration::from_secs(10),
        env_overrides: vec![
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
        ],
    };

    let mut launched = connect_or_launch(&launch_cfg).await?;
    assert!(launched.process.is_some(), "expected child process launch");
    assert_eq!(launched.init.protocol_version.as_u32(), PROTOCOL_VERSION);
    assert_eq!(launched.init.machine.as_deref(), Some("client-it"));

    // Verify daemon.status RPC round-trip.
    let status = launched.client.daemon_status().await?;
    assert_eq!(status.machine.as_deref(), Some("client-it"));
    assert_eq!(status.protocol_version.as_u32(), PROTOCOL_VERSION);

    // Subscribe to live notifications before mutating the Store on disk.
    let mut rx = launched.client.subscribe_notifications();

    let rule_path = store_dir.join("rules").join("client-live-test.md");
    let rules_dir = rule_path.parent().context("rules parent")?;
    std::fs::create_dir_all(rules_dir)?;
    std::fs::write(&rule_path, "# Client live watch test\n")?;

    // Verify config.list RPC round-trip sees the new Store file.
    let list = launched
        .client
        .config_list(ConfigListParams::default())
        .await?;
    assert!(
        list.entries
            .iter()
            .any(|entry| entry.path == "rules/client-live-test.md"),
        "expected rules/client-live-test.md in {:?}",
        list.entries
    );

    // Verify live file-watch notification (`config.changed`).
    let notif = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match rx.recv().await {
                Ok(DaemonNotification::ConfigChanged(ev)) => return Ok(ev),
                Ok(_) => {}
                Err(err) => return Err(err),
            }
        }
    })
    .await??;
    assert_ne!(notif.paths.len(), 0);

    // Kill the child and verify the closed transport reaches the offline state.
    if let Some(proc_guard) = launched.process.as_mut() {
        proc_guard.stop();
    }
    let closed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match rx.recv().await {
                Ok(notification @ DaemonNotification::ConnectionClosed { .. }) => {
                    return Ok(notification);
                }
                Ok(_) => {}
                Err(err) => return Err(err),
            }
        }
    })
    .await??;
    let mut connection = ConnectionState::default();
    connection.mark_connected(launched.init.clone());
    connection.apply_notification(&closed);
    assert!(connection.is_offline());
    Ok(())
}

fn allocate_free_loopback_port() -> anyhow::Result<u16> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    Ok(listener.local_addr()?.port())
}

fn resolve_or_build_daemon_bin() -> anyhow::Result<PathBuf> {
    if let Some(path) = std::env::var_os("ZAINO_DAEMON_BIN").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(path));
    }

    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .context("workspace root")?;
    let exe_name = if cfg!(windows) {
        "zaino-daemon.exe"
    } else {
        "zaino-daemon"
    };

    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .map_or_else(|| workspace_root.join("target"), PathBuf::from);
    let candidate = target_dir.join("debug").join(exe_name);
    if candidate.is_file() {
        return Ok(candidate);
    }

    let cargo_bin = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let out = Command::new(cargo_bin)
        .current_dir(workspace_root)
        .args(["build", "-p", "zaino-daemon", "--bin", "zaino-daemon"])
        .output()?;
    anyhow::ensure!(
        out.status.success(),
        "failed to build zaino-daemon: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(candidate)
}
