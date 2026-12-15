use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tempfile::TempDir;
use zaino_config::{MachineName, init_store};
use zaino_daemon::{
    DaemonPaths, GenerateError, GenerateOptions, PathOverrides, run_generate_with_options,
};

use super::atomic_write::collect_temp_artifacts;
use super::{daemon_cmd, stderr_text, write_file};

fn try_create_native_file_symlink(original: &Path, link: &Path) -> std::io::Result<bool> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(original, link)?;
        Ok(true)
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_file(original, link) {
            Ok(()) => Ok(true),
            // Creating file symlinks on Windows requires Developer Mode or SeCreateSymbolicLinkPrivilege (1314).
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

fn create_native_dir_link(original: &Path, link: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(original, link)
    }
    #[cfg(windows)]
    {
        let output = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(original)
            .output()?;
        if !output.status.success() {
            return Err(std::io::Error::other(format!(
                "mklink /J failed: {}",
                String::from_utf8_lossy(&output.stderr)
            )));
        }
        Ok(())
    }
}

#[test]
fn atomic_write_preserves_symlinked_native_files() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let dotfiles = tmp.path().join("dotfiles");
    fs::create_dir_all(&dotfiles).expect("create dotfiles dir");
    let dot_claude_md = dotfiles.join("CLAUDE.md");
    let dot_settings = dotfiles.join("settings.json");
    fs::write(&dot_claude_md, "# old dotfile\n").expect("seed dot CLAUDE.md");
    fs::write(&dot_settings, "{\"theme\":\"user-dark\"}\n").expect("seed dot settings.json");

    let claude_dir = tmp.path().join(".claude");
    fs::create_dir_all(&claude_dir).expect("create .claude");
    let link_claude_md = claude_dir.join("CLAUDE.md");
    let link_settings = claude_dir.join("settings.json");
    if !try_create_native_file_symlink(&dot_claude_md, &link_claude_md)
        .expect("create CLAUDE.md symlink")
    {
        // Windows requires elevated privileges for file symlinks.
        return;
    }
    if !try_create_native_file_symlink(&dot_settings, &link_settings)
        .expect("create settings.json symlink")
    {
        // Windows requires elevated privileges for file symlinks.
        return;
    }

    let store = tmp.path().join(".zaino");
    write_file(
        &store,
        "rules/00-core.md",
        b"---\nroot: true\n---\n# Core Rule\n",
    )
    .expect("write root rule");
    write_file(&store, "settings.toml", b"[claude]\nmodel = \"opus\"\n")
        .expect("write settings.toml");

    let gen_out = crate::with_fixture_approval(
        daemon_cmd(&tmp)
            .arg("generate")
            .arg("--overwrite")
            .arg(&link_claude_md),
        daemon_cmd(&tmp),
    )
    .expect("run generate");
    assert!(gen_out.status.success(), "{}", stderr_text(&gen_out));

    assert!(
        fs::symlink_metadata(&link_claude_md)
            .expect("lstat CLAUDE.md")
            .file_type()
            .is_symlink(),
        "CLAUDE.md symlink must be preserved"
    );
    assert!(
        fs::symlink_metadata(&link_settings)
            .expect("lstat settings.json")
            .file_type()
            .is_symlink(),
        "settings.json symlink must be preserved"
    );

    assert!(
        fs::read_to_string(&dot_claude_md)
            .expect("read dot CLAUDE.md")
            .contains("# Core Rule")
    );
    let parsed_settings: Value =
        serde_json::from_str(&fs::read_to_string(&dot_settings).expect("read dot settings.json"))
            .expect("parse dot settings.json");
    assert_eq!(parsed_settings["theme"], json!("user-dark"));
    assert_eq!(parsed_settings["model"], json!("opus"));

    let mut stray = Vec::new();
    collect_temp_artifacts(&dotfiles, &mut stray);
    assert_eq!(stray, Vec::<std::path::PathBuf>::new());
}

#[test]
fn atomic_write_through_linked_native_directory_preserves_link() {
    let tmp = TempDir::new().expect("temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let dot_rules = tmp.path().join("dotfiles").join("rules");
    fs::create_dir_all(&dot_rules).expect("create dotfiles rules dir");
    let claude_dir = tmp.path().join(".claude");
    fs::create_dir_all(&claude_dir).expect("create .claude");
    let linked_rules = claude_dir.join("rules");
    create_native_dir_link(&dot_rules, &linked_rules).expect("link rules dir");

    let store = tmp.path().join(".zaino");
    write_file(&store, "rules/note.md", b"# Through Link\n").expect("write rule");

    let gen_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate");
    assert!(gen_out.status.success(), "{}", stderr_text(&gen_out));

    assert!(
        fs::symlink_metadata(&linked_rules)
            .expect("lstat linked rules dir")
            .file_type()
            .is_symlink(),
        "linked native rules dir must remain a link"
    );
    assert_eq!(
        fs::read_to_string(dot_rules.join("note.md")).expect("read dotfile note.md"),
        "# Through Link\n"
    );

    let mut stray = Vec::new();
    collect_temp_artifacts(&dot_rules, &mut stray);
    assert_eq!(stray, Vec::<std::path::PathBuf>::new());
}

fn create_loop_dir_link_pair(first: &Path, second: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(second, first)?;
        std::os::unix::fs::symlink(first, second)?;
    }
    #[cfg(windows)]
    {
        for (link, target) in [(first, second), (second, first)] {
            let output = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .output()?;
            if !output.status.success() {
                return Err(std::io::Error::other(format!(
                    "mklink /J failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                )));
            }
        }
    }
    Ok(())
}

fn remove_loop_dir_link_pair(first: &Path, second: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        fs::remove_file(first)?;
        fs::remove_file(second)?;
    }
    #[cfg(windows)]
    {
        fs::remove_dir(first)?;
        fs::remove_dir(second)?;
    }
    Ok(())
}

#[test]
fn circular_link_at_stale_target_propagates_canonicalize_error() {
    let tmp = TempDir::new().expect("temp dir");
    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(tmp.path().to_path_buf()),
        store_dir: Some(tmp.path().join(".zaino")),
        config_dir: Some(tmp.path().join("config")),
        data_dir: Some(tmp.path().join("data")),
        ..PathOverrides::default()
    })
    .expect("resolve paths");
    let store = paths.store_root();
    init_store(store).expect("init store");

    let machine = MachineName::new("workstation").expect("valid machine name");
    write_file(store.as_path(), "rules/keep.md", b"# Keep rule\n").expect("write keep rule");
    write_file(store.as_path(), "rules/stale.md", b"# Stale rule\n").expect("write stale rule");

    let initial = run_generate_with_options(&paths, &machine, &GenerateOptions::default())
        .expect("initial generate succeeds");
    assert_eq!(initial.entry_errors, Vec::new());

    fs::remove_file(store.as_path().join("rules").join("stale.md")).expect("remove stale source");

    let stale_claude: PathBuf = tmp.path().join(".claude").join("rules").join("stale.md");
    let loop_peer = tmp.path().join("loop-peer");
    fs::remove_file(&stale_claude).expect("remove generated stale file");
    create_loop_dir_link_pair(&stale_claude, &loop_peer)
        .expect("create circular link at stale path");

    let result = run_generate_with_options(&paths, &machine, &GenerateOptions::default());
    remove_loop_dir_link_pair(&stale_claude, &loop_peer).expect("remove circular links");

    let err = result.expect_err("circular link at stale target must return canonicalize error");
    assert!(
        matches!(err, GenerateError::CanonicalizePath { ref path, .. } if path == &stale_claude),
        "expected CanonicalizePath for {stale_claude:?}, got: {err:?}"
    );
}
