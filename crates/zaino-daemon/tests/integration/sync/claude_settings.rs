use std::fs;

use serde_json::{Value, json};
use tempfile::TempDir;

use super::{daemon_cmd, init_bare_remote, stderr_text, stdout_text};

#[test]
fn marketplace_sources_need_approval() -> anyhow::Result<()> {
    let source = |repo| json!({"fixture":{"source":{"source":"github","repo":repo}}});
    check_setting(
        "extraKnownMarketplaces",
        source("fixture/one"),
        source("fixture/two"),
        true,
    )
}

#[test]
fn enabled_plugins_need_approval() -> anyhow::Result<()> {
    check_setting(
        "enabledPlugins",
        json!({"first@fixture":true}),
        json!({"second@fixture":true}),
        true,
    )
}

#[test]
fn environment_needs_approval() -> anyhow::Result<()> {
    check_setting(
        "env",
        json!({"FIXTURE":"one"}),
        json!({"FIXTURE":"two"}),
        true,
    )
}

#[test]
fn status_line_needs_approval() -> anyhow::Result<()> {
    let command = |word| json!({"type":"command","command":word});
    check_setting("statusLine", command("echo one"), command("echo two"), true)
}

#[test]
fn unknown_key_needs_approval() -> anyhow::Result<()> {
    check_setting("futureSetting", json!(1), json!(2), true)
}

#[test]
fn spinner_tips_apply_without_approval() -> anyhow::Result<()> {
    check_setting("spinnerTipsEnabled", json!(false), json!(true), false)
}

#[test]
fn malformed_spinner_tips_need_approval() -> anyhow::Result<()> {
    check_setting("spinnerTipsEnabled", json!("one"), json!("two"), true)
}

fn check_setting(key: &str, first: Value, second: Value, gated: bool) -> anyhow::Result<()> {
    let remote = TempDir::new()?;
    init_bare_remote(remote.path());
    let publisher = TempDir::new()?;
    let receiver = TempDir::new()?;
    for (home, name) in [(&publisher, "alpha"), (&receiver, "beta")] {
        let init = daemon_cmd(home)
            .args(["init", "--machine", name, "--remote"])
            .arg(remote.path())
            .output()?;
        assert!(init.status.success(), "{}", stderr_text(&init));
    }
    let native_dir = receiver.path().join(".claude");
    fs::create_dir_all(&native_dir)?;
    let native = native_dir.join("settings.json");
    fs::write(&native, b"{  \"foreign\" : true }\n")?;
    let run = |home, args: &[&str]| -> anyhow::Result<_> {
        let output = daemon_cmd(home).args(args).output()?;
        assert!(output.status.success(), "{}", stderr_text(&output));
        Ok(output)
    };

    for value in [first, second] {
        let before = fs::read(&native)?;
        let store = toml::to_string(&json!({"claude":{(key):value}}))?;
        fs::write(publisher.path().join(".zaino/settings.toml"), store)?;
        run(&publisher, &["sync"])?;
        run(&publisher, &["approve", "--all"])?;
        let synced = stderr_text(&run(&receiver, &["sync"])?);
        assert_eq!(
            synced.matches("Pending approval ").count(),
            usize::from(gated),
            "{synced}"
        );
        if gated {
            assert!(synced.contains(key), "{synced}");
            assert_eq!(fs::read(&native)?, before);
        } else {
            let installed: Value = serde_json::from_slice(&fs::read(&native)?)?;
            assert_eq!(installed, json!({"foreign":true, (key):value}));
        }
        #[cfg(unix)]
        {
            use std::io::Write as _;
            let tty = nix::pty::openpty(None, None)?;
            let mut input = fs::File::from(tty.master);
            input.write_all(b"n\n")?;
            let generated = daemon_cmd(&receiver)
                .arg("generate")
                .stdin(tty.slave)
                .output()?;
            assert!(generated.status.success(), "{}", stderr_text(&generated));
            assert_eq!(stderr_text(&generated).contains("[y/N]"), gated);
            assert_eq!(stderr_text(&generated).contains("Pending approval"), gated);
        }
        let listed = stdout_text(&run(&receiver, &["approve"])?);
        assert_eq!(listed.contains("Pending approval"), gated);
        let approved = stdout_text(&run(&receiver, &["approve", "--all"])?);
        assert!(approved.contains(&format!("Approved {} command(s)", usize::from(gated))));
        if gated {
            assert_eq!(fs::read(&native)?, before);
        }
        let generated = stderr_text(&run(&receiver, &["generate"])?);
        assert!(!generated.contains("Pending approval"), "{generated}");
        let installed: Value = serde_json::from_slice(&fs::read(&native)?)?;
        assert_eq!(installed, json!({"foreign":true, (key):value}));
    }
    Ok(())
}
