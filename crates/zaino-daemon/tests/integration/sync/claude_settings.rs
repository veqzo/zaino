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
        run(&publisher, &["approve", "--all", "--yes"])?;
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
            if gated {
                assert_eq!(fs::read(&native)?, before);
            }
        }
        let listed = stdout_text(&run(&receiver, &["approve"])?);
        assert_eq!(listed.contains("Pending approval"), gated);
        let approved = stdout_text(&run(&receiver, &["approve", "--all", "--yes"])?);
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

#[cfg(unix)]
#[test]
fn pty_generate_approval_persists_a_record_and_writes_the_native_value() -> anyhow::Result<()> {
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
    let write_store = |setting: &Value| -> anyhow::Result<()> {
        let store = toml::to_string(&json!({"claude":{"statusLine":setting}}))?;
        fs::write(publisher.path().join(".zaino/settings.toml"), store)?;
        Ok(())
    };

    // Publish a gated setting and pull it onto the receiver without applying it.
    let approved_value = json!({"type":"command","command":"echo pty-approved"});
    write_store(&approved_value)?;
    run(&publisher, &["sync"])?;
    run(&publisher, &["approve", "--all", "--yes"])?;
    let before = fs::read(&native)?;
    let pending = stderr_text(&run(&receiver, &["sync"])?);
    assert_eq!(pending.matches("Pending approval ").count(), 1, "{pending}");
    assert_eq!(fs::read(&native)?, before);

    // Answer the pty prompt with `y`.
    let generated = generate_under_pty(&receiver, b"y\n")?;
    assert!(generated.status.success(), "{}", stderr_text(&generated));
    let prompt = stderr_text(&generated);
    assert!(prompt.contains("[y/N]"), "{prompt}");
    assert!(prompt.contains("Pending approval "), "{prompt}");
    let id = prompt
        .lines()
        .find_map(|line| line.strip_prefix("Pending approval "))
        .and_then(|line| line.split_whitespace().next())
        .ok_or_else(|| anyhow::anyhow!("missing approval ID in pty prompt"))?;
    let installed: Value = serde_json::from_slice(&fs::read(&native)?)?;
    assert_eq!(
        installed,
        json!({"foreign":true, "statusLine":approved_value})
    );

    // The Machine-local approval record remembers the approved command.
    let record: Value = serde_json::from_slice(&fs::read(
        receiver.path().join("data/command-approvals.json"),
    )?)?;
    assert_eq!(record["pending"], json!([]), "{record}");
    assert!(
        record["approved"]
            .as_array()
            .is_some_and(|approved| approved.contains(&json!(id))),
        "{record}"
    );

    // A following generate does not prompt and keeps the native value.
    let generated = run(&receiver, &["generate"])?;
    assert!(
        !stderr_text(&generated).contains("Pending approval"),
        "{}",
        stderr_text(&generated)
    );
    let installed: Value = serde_json::from_slice(&fs::read(&native)?)?;
    assert_eq!(installed["statusLine"], approved_value);

    // Refusing the next gated change leaves the native bytes unchanged.
    write_store(&json!({"type":"command","command":"echo pty-refused"}))?;
    run(&publisher, &["sync"])?;
    let before_refusal = fs::read(&native)?;
    let pending = stderr_text(&run(&receiver, &["sync"])?);
    assert!(pending.contains("Pending approval "), "{pending}");
    assert_eq!(fs::read(&native)?, before_refusal);
    let refused = generate_under_pty(&receiver, b"n\n")?;
    assert!(refused.status.success(), "{}", stderr_text(&refused));
    let refused_prompt = stderr_text(&refused);
    assert!(refused_prompt.contains("[y/N]"), "{refused_prompt}");
    assert!(
        refused_prompt.contains("Pending approval "),
        "{refused_prompt}"
    );
    assert_eq!(fs::read(&native)?, before_refusal);
    Ok(())
}

/// Runs `generate` on a real pty, waits for the approval prompt, writes `answer`, and reaps
/// the child. Every wait has a deadline; on timeout the child is killed and reaped.
#[cfg(unix)]
#[expect(clippy::disallowed_methods, reason = "Integration test timing")]
fn generate_under_pty(home: &TempDir, answer: &[u8]) -> anyhow::Result<std::process::Output> {
    use std::io::{Read as _, Write as _};
    use std::process::Stdio;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let tty = nix::pty::openpty(None, None)?;
    let mut master = fs::File::from(tty.master);
    let mut child = daemon_cmd(home)
        .arg("generate")
        .stdin(Stdio::from(tty.slave))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow::anyhow!("generate stdout is piped"))?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow::anyhow!("generate stderr is piped"))?;

    let stdout_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _read = stdout.read_to_end(&mut bytes);
        bytes
    });
    let (sender, receiver) = mpsc::channel::<Vec<u8>>();
    let stderr_reader = std::thread::spawn(move || {
        let mut buf = [0_u8; 4096];
        loop {
            match stderr.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(read) => {
                    if sender.send(buf[..read].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });

    let deadline = Instant::now() + Duration::from_secs(30);
    let mut stderr_bytes = Vec::new();
    let mut answered = false;
    let mut status = None;
    loop {
        if !answered && String::from_utf8_lossy(&stderr_bytes).contains("[y/N]") {
            master.write_all(answer)?;
            master.flush()?;
            answered = true;
        }
        if let Some(exit) = child.try_wait()? {
            status = Some(exit);
            break;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match receiver.recv_timeout(remaining) {
            Ok(chunk) => stderr_bytes.extend_from_slice(&chunk),
            Err(mpsc::RecvTimeoutError::Timeout) => break,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                // The child closed stderr, so it is exiting; reap it.
                status = Some(child.wait()?);
            }
        }
    }

    let timed_out = status.is_none();
    if timed_out {
        child.kill()?;
        child.wait()?;
    }
    let stderr_result = stderr_reader.join();
    let stdout_result = stdout_reader.join();
    // Drain chunks that arrived after the loop stopped reading.
    while let Ok(chunk) = receiver.try_recv() {
        stderr_bytes.extend_from_slice(&chunk);
    }
    if timed_out {
        anyhow::bail!(
            "generate did not finish under the pty before the deadline; stderr: {}",
            String::from_utf8_lossy(&stderr_bytes)
        );
    }
    stderr_result.map_err(|_| anyhow::anyhow!("stderr reader thread panicked"))?;
    let stdout = stdout_result.map_err(|_| anyhow::anyhow!("stdout reader thread panicked"))?;
    let status = status.ok_or_else(|| anyhow::anyhow!("generate exited without a status"))?;
    Ok(std::process::Output {
        status,
        stdout,
        stderr: stderr_bytes,
    })
}
