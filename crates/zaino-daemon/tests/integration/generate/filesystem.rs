use std::fs;
use std::path::Path;

use tempfile::TempDir;
use zaino_config::StateManifest;

use super::{daemon_cmd, stderr_text, stdout_text, write_store_file};

fn try_create_file_symlink(original: &Path, link: &Path) -> std::io::Result<bool> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(original, link)?;
        Ok(true)
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_file(original, link) {
            Ok(()) => Ok(true),
            // Creating symlinks on Windows requires Developer Mode or SeCreateSymbolicLinkPrivilege (1314).
            Err(err)
                if err.kind() == std::io::ErrorKind::PermissionDenied
                    || err.raw_os_error() == Some(1314) =>
            {
                Ok(false)
            }
            Err(err) => Err(err),
        }
    }
}

#[test]
fn symlink_inside_store_fails_without_copying_target() {
    let tmp = TempDir::new().expect("create temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let outside_secret = tmp.path().join("outside-key.txt");
    fs::write(&outside_secret, "SECRET-PRIVATE-KEY\n").expect("write outside secret");

    let store = tmp.path().join(".zaino");
    let skill_dir = store.join("skills").join("evil");
    write_store_file(
        &store,
        "skills/evil/SKILL.md",
        b"---\nname: evil\n---\n\n# Evil\n",
    )
    .expect("write evil skill");

    let symlink_path = skill_dir.join("k");
    if !try_create_file_symlink(&outside_secret, &symlink_path).expect("create symlink") {
        // Windows requires Developer Mode or SeCreateSymbolicLinkPrivilege to create symlinks in tests.
        return;
    }

    let gen_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate");
    assert!(!gen_out.status.success(), "generate must reject symlink");
    let err = stderr_text(&gen_out);
    assert!(
        err.contains(&symlink_path.display().to_string()),
        "stderr missing symlink path: {err}"
    );
    assert!(!err.contains("SECRET-PRIVATE-KEY"));
    assert!(
        !tmp.path()
            .join(".claude")
            .join("skills")
            .join("evil")
            .exists()
    );
    assert!(
        !tmp.path()
            .join(".gemini")
            .join("config")
            .join("skills")
            .join("evil")
            .exists()
    );
}

fn is_case_insensitive(dir: &Path) -> bool {
    fs::write(dir.join("CaseProbe"), b"").is_ok() && dir.join("caseprobe").exists()
}

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "Test arranges a case-only Store rename"
)]
fn case_only_rename_preserves_new_file_on_host_filesystem() {
    let tmp = TempDir::new().expect("create temp dir");
    if !is_case_insensitive(tmp.path()) {
        // Case-sensitive hosts (Linux) treat Style.md and style.md as different files.
        return;
    }
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_store_file(&store, "rules/Style.md", b"# Style\n").expect("write Style.md");

    let run1 = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run1 generate");
    assert!(run1.status.success(), "{}", stderr_text(&run1));

    let claude_upper = tmp.path().join(".claude").join("rules").join("Style.md");
    let claude_lower = tmp.path().join(".claude").join("rules").join("style.md");
    let agy_upper = tmp
        .path()
        .join(".gemini")
        .join("config")
        .join("rules")
        .join("Style.md");
    let agy_lower = tmp
        .path()
        .join(".gemini")
        .join("config")
        .join("rules")
        .join("style.md");
    assert!(claude_upper.exists());
    assert!(agy_upper.exists());

    // Case-only rename keeping identical content: on case-insensitive FS, Style.md aliases style.md.
    fs::rename(
        store.join("rules").join("Style.md"),
        store.join("rules").join("style.md"),
    )
    .expect("case-only rename Style.md -> style.md");

    let run2 = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run2 generate");
    assert!(run2.status.success(), "{}", stderr_text(&run2));
    let run2_out = stdout_text(&run2);
    assert!(!run2_out.contains("removed"), "stdout: {run2_out}");
    assert!(!run2_out.contains("drifted"), "stdout: {run2_out}");

    assert_eq!(
        fs::read_to_string(&claude_lower).expect("claude style.md must survive"),
        "# Style\n"
    );
    let agy_text = fs::read_to_string(&agy_lower).expect("agy style.md must survive");
    assert!(agy_text.contains("trigger: always_on"));
    assert!(agy_text.contains("# Style"));

    let manifest_path = tmp.path().join("data").join("state-manifest.json");
    check_renamed_manifest(
        &manifest_path,
        &claude_lower,
        &agy_lower,
        &claude_upper,
        &agy_upper,
    )
    .expect("check renamed manifest");

    // Case-only rename accompanied by a content update must not report drift or keep old entry.
    fs::rename(
        store.join("rules").join("style.md"),
        store.join("rules").join("STYLE.md"),
    )
    .expect("case-only rename style.md -> STYLE.md");
    write_store_file(&store, "rules/STYLE.md", b"# Style v2\n").expect("update STYLE.md");

    let run3 = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run3 generate");
    assert!(run3.status.success(), "{}", stderr_text(&run3));
    let run3_out = stdout_text(&run3);
    assert!(!run3_out.contains("removed"), "stdout: {run3_out}");
    assert!(!run3_out.contains("drifted"), "stdout: {run3_out}");

    let claude_caps = tmp.path().join(".claude").join("rules").join("STYLE.md");
    assert_eq!(
        fs::read_to_string(&claude_caps).expect("claude STYLE.md must exist"),
        "# Style v2\n"
    );
    let manifest3 =
        StateManifest::from_json_str(&fs::read_to_string(&manifest_path).expect("read manifest3"))
            .expect("parse manifest3");
    assert!(manifest3.entries.contains_key(&claude_caps));
    assert!(!manifest3.entries.contains_key(&claude_lower));
}

fn check_renamed_manifest(
    manifest_path: &std::path::Path,
    claude_lower: &std::path::Path,
    agy_lower: &std::path::Path,
    claude_upper: &std::path::Path,
    agy_upper: &std::path::Path,
) -> anyhow::Result<()> {
    use anyhow::Context as _;
    let manifest2 =
        StateManifest::from_json_str(&fs::read_to_string(manifest_path).context("read manifest2")?)
            .context("parse manifest2")?;
    assert!(manifest2.entries.contains_key(claude_lower));
    assert!(manifest2.entries.contains_key(agy_lower));
    assert!(!manifest2.entries.contains_key(claude_upper));
    assert!(!manifest2.entries.contains_key(agy_upper));
    Ok(())
}
