use std::fs;
use std::path::Path;

use tempfile::TempDir;
use zaino_config::{StateManifest, sha256_hex};

use super::{daemon_cmd, stderr_text, write_file};

#[test]
fn malformed_shared_json_aborts_before_any_native_write_or_manifest_update() {
    // Subcase A: fresh run with malformed ~/.claude.json writes zero native files and no manifest.
    let fresh_tmp = TempDir::new().expect("fresh temp dir");
    let init_fresh = daemon_cmd(&fresh_tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init fresh");
    assert!(init_fresh.status.success(), "{}", stderr_text(&init_fresh));

    let fresh_store = fresh_tmp.path().join(".zaino");
    write_file(&fresh_store, "rules/a.md", b"# Rule A\n").expect("write rule a");
    write_file(&fresh_store, "mcp/demo.toml", b"command = \"npx\"\n").expect("write mcp");
    fs::write(fresh_tmp.path().join(".claude.json"), "{bad json").expect("corrupt .claude.json");

    let fresh_out = daemon_cmd(&fresh_tmp)
        .arg("generate")
        .output()
        .expect("run fresh generate");
    assert!(!fresh_out.status.success(), "must fail on malformed json");
    assert!(
        stderr_text(&fresh_out).contains(".claude.json"),
        "stderr: {}",
        stderr_text(&fresh_out)
    );
    assert!(
        !fresh_tmp
            .path()
            .join(".claude")
            .join("rules")
            .join("a.md")
            .exists(),
        "no claude rule file may be written before JSON parse"
    );
    assert!(
        !fresh_tmp
            .path()
            .join(".gemini")
            .join("config")
            .join("rules")
            .join("a.md")
            .exists(),
        "no agy rule file may be written before JSON parse"
    );
    assert!(
        !fresh_tmp
            .path()
            .join("data")
            .join("state-manifest.json")
            .exists(),
        "state manifest must not be created when nothing was written"
    );

    // Subcase B: existing valid run followed by malformed ~/.claude.json preserves all prior files and manifest.
    let tmp = TempDir::new().expect("existing temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init existing");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_file(&store, "rules/a.md", b"# Rule A v1\n").expect("write rule a v1");
    write_file(&store, "mcp/demo.toml", b"command = \"npx\"\n").expect("write mcp");

    let run1 = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run1 generate");
    assert!(run1.status.success(), "{}", stderr_text(&run1));

    let rule_a_path = tmp.path().join(".claude").join("rules").join("a.md");
    let manifest_path = tmp.path().join("data").join("state-manifest.json");
    let rule_a_before = fs::read(&rule_a_path).expect("read rule a v1");
    let manifest_before = fs::read(&manifest_path).expect("read manifest v1");

    fs::write(tmp.path().join(".claude.json"), "{bad json").expect("corrupt .claude.json");
    write_file(&store, "rules/a.md", b"# Rule A v2\n").expect("update rule a v2");
    write_file(&store, "rules/b.md", b"# Rule B\n").expect("write rule b");

    let run2 = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run2 generate");
    assert!(
        !run2.status.success(),
        "must fail on malformed .claude.json"
    );
    assert_eq!(
        fs::read(&rule_a_path).expect("read rule a after failure"),
        rule_a_before
    );
    assert!(
        !tmp.path()
            .join(".claude")
            .join("rules")
            .join("b.md")
            .exists()
    );
    assert_eq!(
        fs::read(&manifest_path).expect("read manifest after failure"),
        manifest_before
    );
}

#[test]
fn mid_run_write_failure_saves_partial_manifest_for_written_files() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_file(&store, "rules/01-ok.md", b"# OK\n").expect("write 01-ok");
    write_file(&store, "rules/02-blocked.md", b"# Blocked\n").expect("write 02-blocked");

    let claude_ok = tmp.path().join(".claude").join("rules").join("01-ok.md");
    let claude_blocked = tmp
        .path()
        .join(".claude")
        .join("rules")
        .join("02-blocked.md");
    fs::create_dir_all(&claude_blocked).expect("mkdir blocker dir");
    fs::write(claude_blocked.join("blocker.txt"), b"keep").expect("write blocker file");

    let out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate with blocked path");
    assert!(!out.status.success(), "blocked path must fail generate");
    let diagnostic = stderr_text(&out);
    assert!(diagnostic.contains("written files: ["), "{diagnostic}");
    assert!(diagnostic.contains("01-ok.md"), "{diagnostic}");
    assert_eq!(
        fs::read_to_string(&claude_ok).expect("01-ok written"),
        "# OK\n"
    );

    let manifest_path = tmp.path().join("data").join("state-manifest.json");
    assert!(
        manifest_path.exists(),
        "manifest must be saved for partial writes"
    );
    let manifest =
        StateManifest::from_json_str(&fs::read_to_string(&manifest_path).expect("read manifest"))
            .expect("parse partial manifest");
    assert_eq!(
        manifest
            .entries
            .get(&claude_ok)
            .map(|entry| entry.content_hash.as_str()),
        Some(sha256_hex(b"# OK\n").as_str())
    );
    assert!(!manifest.entries.contains_key(&claude_blocked));
    assert_eq!(
        fs::read(claude_blocked.join("blocker.txt")).expect("read obstruction"),
        b"keep"
    );
}

pub(super) fn collect_temp_artifacts(dir: &Path, found: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && name.starts_with(".zaino-tmp-")
        {
            found.push(path.clone());
        }
        if path.is_dir() {
            collect_temp_artifacts(&path, found);
        }
    }
}

#[test]
fn atomic_writes_leave_no_temp_files_on_success_or_failed_persist() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_file(&store, "rules/01-ok.md", b"# OK\n").expect("write rule");
    write_file(&store, "mcp/demo.toml", b"command = \"npx\"\n").expect("write mcp");
    write_file(
        &store,
        "settings.toml",
        b"[claude]\nmodel = \"sonnet\"\n[agy]\ntheme = \"dark\"\n",
    )
    .expect("write settings");

    let ok_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run clean generate");
    assert!(ok_out.status.success(), "{}", stderr_text(&ok_out));

    let mut stray_after_ok = Vec::new();
    collect_temp_artifacts(tmp.path(), &mut stray_after_ok);
    assert_eq!(stray_after_ok, Vec::<std::path::PathBuf>::new());

    // Add a blocked target so atomic persist fails and verify no .zaino-tmp-* leaks.
    write_file(&store, "rules/02-blocked.md", b"# Blocked\n").expect("write blocked rule");
    let blocked_dir = tmp
        .path()
        .join(".claude")
        .join("rules")
        .join("02-blocked.md");
    fs::create_dir_all(&blocked_dir).expect("mkdir blocked dir");
    fs::write(blocked_dir.join("blocker.txt"), b"keep").expect("write blocker");

    let fail_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run failing generate");
    assert!(!fail_out.status.success());

    let mut stray_after_fail = Vec::new();
    collect_temp_artifacts(tmp.path(), &mut stray_after_fail);
    assert_eq!(stray_after_fail, Vec::<std::path::PathBuf>::new());
}

#[cfg(windows)]
#[test]
fn windows_replace_retries_while_target_handle_denies_delete() {
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::time::Duration;

    // FILE_SHARE_READ | FILE_SHARE_WRITE, without FILE_SHARE_DELETE.
    const SHARE_READ_WRITE: u32 = 0x0000_0001 | 0x0000_0002;

    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_file(&store, "rules/a.md", b"# First\n").expect("write first rule");
    let first = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("first generate");
    assert!(first.status.success(), "{}", stderr_text(&first));

    let target = tmp.path().join(".claude").join("rules").join("a.md");
    let rules_dir = target.parent().expect("rules parent").to_path_buf();
    let held = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(SHARE_READ_WRITE)
        .open(&target)
        .expect("hold target without delete sharing");
    let release = std::thread::spawn(move || {
        // Wait for the staging file so this does not depend on process startup time.
        for _ in 0..1_000 {
            let staged = fs::read_dir(&rules_dir).is_ok_and(|entries| {
                entries.flatten().any(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with(".zaino-tmp-")
                })
            });
            if staged {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(200));
        drop(held);
    });

    write_file(&store, "rules/a.md", b"# Second\n").expect("write second rule");
    let second = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("second generate");
    release.join().expect("join target release");
    assert!(second.status.success(), "{}", stderr_text(&second));
    assert_eq!(
        fs::read_to_string(&target).expect("read replaced rule"),
        "# Second\n"
    );
}
