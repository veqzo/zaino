use super::{SessionTestHarness, WsClient, initialize_v3, send_rpc};
use serde_json::json;
use std::fs;
use zaino_protocol::{
    METHOD_RTK_INSTALL, METHOD_RTK_STATUS, METHOD_RTK_WIRE, RtkInstallParams, RtkStatus,
};

// Both confirmed installs share the process-wide Daemon install lock.
static INSTALL_TEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(super) async fn configure(
    harness: SessionTestHarness,
    missing: bool,
) -> anyhow::Result<(SessionTestHarness, WsClient)> {
    configure_probe(harness, missing, "--fake-rtk").await
}

async fn configure_probe(
    harness: SessionTestHarness,
    missing: bool,
    mode: &str,
) -> anyhow::Result<(SessionTestHarness, WsClient)> {
    let settings = harness.tmp.path().join("config/daemon.toml");
    let existing = fs::read_to_string(&settings)?;
    let fake = toml::Value::String(env!("CARGO_BIN_EXE_fake-acp-agent").to_owned());
    let command = if missing {
        toml::Value::String(harness.tmp.path().join("missing").display().to_string())
    } else {
        fake.clone()
    };
    let installer = if mode == "--broken-rtk" {
        "--version"
    } else {
        "--record-launch"
    };
    let record = toml::Value::String(
        harness
            .tmp
            .path()
            .join("install.json")
            .display()
            .to_string(),
    );
    fs::write(
        settings,
        format!(
            r#"{existing}
[programs.rtk]
command = {command}
args = ["{mode}"]
[programs.rtk-installer]
command = {fake}
args = ["--fake-rtk", "{installer}", {record}]
"#
        ),
    )?;
    let harness = harness.restart().await?;
    let mut ws = harness.connect().await?;
    initialize_v3(&mut ws, 1).await?;
    Ok((harness, ws))
}

#[tokio::test]
async fn installed_version_round_trips_with_long_help() -> anyhow::Result<()> {
    for mode in ["--fake-rtk", "--path-rtk"] {
        let (_h, mut ws) = configure_probe(SessionTestHarness::start().await?, false, mode).await?;
        let response = send_rpc(&mut ws, 2, METHOD_RTK_STATUS, None).await?;
        let status: RtkStatus = serde_json::from_value(response["result"].clone())?;
        assert_eq!(status.version.as_deref(), Some("rtk 1.3.0"));
        assert!(!status.other_tool);
        assert!(!status.wired);
        assert_eq!(serde_json::to_value(status)?, response["result"]);
    }
    Ok(())
}

#[tokio::test]
async fn namesake_cannot_wire_even_with_matching_version() -> anyhow::Result<()> {
    let (h, mut ws) =
        configure_probe(SessionTestHarness::start().await?, false, "--namesake").await?;
    let response = send_rpc(&mut ws, 2, METHOD_RTK_STATUS, None).await?;
    assert_eq!(
        response["result"],
        json!({"version":null,"wired":false,"other_tool":true})
    );
    let response = send_rpc(&mut ws, 3, METHOD_RTK_WIRE, None).await?;
    assert!(
        response["error"]["message"]
            .to_string()
            .contains("Other tool named rtk")
    );
    for name in ["rtk-claude.toml", "rtk-agy.toml"] {
        assert!(!h.tmp.path().join(".zaino/hooks").join(name).exists());
    }
    Ok(())
}

#[tokio::test]
async fn missing_version() -> anyhow::Result<()> {
    let (_h, mut ws) = configure(SessionTestHarness::start().await?, true).await?;
    let response = send_rpc(&mut ws, 2, METHOD_RTK_STATUS, None).await?;
    assert_eq!(response["result"], json!({"version":null,"wired":false}));
    Ok(())
}

#[tokio::test]
async fn missing_cannot_wire() -> anyhow::Result<()> {
    let (h, mut ws) = configure(SessionTestHarness::start().await?, true).await?;
    let response = send_rpc(&mut ws, 2, METHOD_RTK_WIRE, None).await?;
    assert!(response["error"].is_object());
    assert!(!h.tmp.path().join(".zaino/hooks/rtk-claude.toml").exists());
    Ok(())
}

#[tokio::test]
async fn no_install_without_consent() -> anyhow::Result<()> {
    let (h, mut ws) = configure(SessionTestHarness::start().await?, true).await?;
    for params in [None, Some(json!({})), Some(json!({"confirmed":false}))] {
        let response = send_rpc(&mut ws, 2, METHOD_RTK_INSTALL, params).await?;
        assert!(response["error"].is_object());
    }
    assert!(!h.tmp.path().join("install.json").exists());
    Ok(())
}

#[tokio::test]
async fn confirmed_install_blocks_status_and_wire_then_reports_reason() -> anyhow::Result<()> {
    let _guard = INSTALL_TEST.lock().await;
    let (h, mut ws) = configure(SessionTestHarness::start().await?, true).await?;
    let params = serde_json::to_value(RtkInstallParams { confirmed: true })?;
    let mut observer = h.connect().await?;
    initialize_v3(&mut observer, 1).await?;
    let record = h.tmp.path().join("install.json");
    let hold = record.with_extension("hold");
    fs::write(&hold, [])?;
    let observe = async {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !record.exists() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await?;
        for method in [METHOD_RTK_STATUS, METHOD_RTK_WIRE] {
            let response = send_rpc(&mut observer, 2, method, None).await?;
            assert_eq!(response["error"]["message"], "RTK install in progress");
        }
        fs::remove_file(hold)?;
        Ok::<_, anyhow::Error>(())
    };
    let (response, ()) = tokio::try_join!(
        send_rpc(&mut ws, 2, METHOD_RTK_INSTALL, Some(params)),
        observe
    )?;
    assert!(
        response["error"]["message"]
            .to_string()
            .contains("package unavailable"),
        "{response}"
    );
    assert!(h.tmp.path().join("install.json").exists());
    Ok(())
}

#[tokio::test]
async fn wire_is_repeatable() -> anyhow::Result<()> {
    let (_h, mut ws) = configure(SessionTestHarness::start().await?, false).await?;
    for method in [METHOD_RTK_WIRE, METHOD_RTK_WIRE, METHOD_RTK_STATUS] {
        let response = send_rpc(&mut ws, 2, method, None).await?;
        assert_eq!(response["result"]["wired"], true, "{response}");
    }
    Ok(())
}

#[tokio::test]
async fn foreign_bytes_block_both_hooks() -> anyhow::Result<()> {
    let (h, mut ws) = configure(SessionTestHarness::start().await?, false).await?;
    let hooks = h.tmp.path().join(".zaino/hooks");
    let foreign = hooks.join("rtk-agy.toml");
    fs::write(&foreign, [255, 0])?;
    let response = send_rpc(&mut ws, 2, METHOD_RTK_WIRE, None).await?;
    assert!(response["error"].is_object());
    assert_eq!(fs::read(foreign)?, [255, 0]);
    assert!(!hooks.join("rtk-claude.toml").exists());
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
#[expect(
    clippy::disallowed_methods,
    reason = "Integration test moves a hook file before linking it"
)]
async fn wire_refuses_a_link_to_matching_bytes() -> anyhow::Result<()> {
    let (h, mut ws) = configure(SessionTestHarness::start().await?, false).await?;
    let hooks = h.tmp.path().join(".zaino/hooks");
    let path = hooks.join("rtk-claude.toml");
    let outside = h.tmp.path().join("foreign");
    let wired = send_rpc(&mut ws, 2, METHOD_RTK_WIRE, None).await?;
    assert_eq!(wired["result"]["wired"], true);
    fs::rename(&path, &outside)?;
    std::os::unix::fs::symlink(&outside, &path)?;
    let response = send_rpc(&mut ws, 3, METHOD_RTK_WIRE, None).await?;
    assert!(response["error"].is_object());
    assert_eq!(fs::read_link(path)?, outside);
    Ok(())
}

#[tokio::test]
async fn broken_version_reports_last_error_before_and_after_install() -> anyhow::Result<()> {
    let _guard = INSTALL_TEST.lock().await;
    let (_h, mut ws) =
        configure_probe(SessionTestHarness::start().await?, false, "--broken-rtk").await?;
    for (method, params) in [
        (METHOD_RTK_STATUS, None),
        (METHOD_RTK_INSTALL, Some(json!({"confirmed":true}))),
    ] {
        let response = send_rpc(&mut ws, 2, method, params).await?;
        let message = response["error"]["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("fake-acp-agent") && message.contains('7'),
            "{response}"
        );
        assert!(message.ends_with("version unavailable"), "{response}");
        assert!(!message.contains("private detail"));
    }
    Ok(())
}
