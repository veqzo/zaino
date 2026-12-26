//! Windows directory junction cases for Store loading.
//!
//! Creating a junction needs no symlink privilege, so these run where the
//! symlink tests in `markdown_store` and `structured_store` return early.

use std::fs;
use std::path::Path;
use std::process::Command;

use tempfile::TempDir;
use zaino_config::{
    StoreLoadError, StoreRoot, init_store, load_markdown_store, load_structured_store,
};

fn create_junction(target: &Path, link: &Path) -> std::io::Result<()> {
    let output = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "mklink /J failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )))
    }
}

#[test]
fn junction_to_outside_directory_inside_skill_is_rejected() {
    let tmp = TempDir::new().expect("temp dir");
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&outside).expect("create outside dir");
    fs::write(outside.join("secret.key"), "SECRET\n").expect("write outside secret");

    let root = StoreRoot::new(tmp.path().join(".zaino"));
    init_store(&root).expect("init store");
    let skill_dir = root.as_path().join("skills").join("x");
    fs::create_dir_all(&skill_dir).expect("create skill dir");
    fs::write(skill_dir.join("SKILL.md"), "# X\n").expect("write SKILL.md");
    let link = skill_dir.join("ext");
    create_junction(&outside, &link).expect("create junction");

    let err = load_markdown_store(&root).expect_err("junction inside skill must fail");
    assert!(matches!(
        err,
        StoreLoadError::SymlinkNotAllowed { ref path } if path == &link
    ));
}

#[test]
fn junction_loop_inside_skill_is_rejected() {
    let tmp = TempDir::new().expect("temp dir");
    let root = StoreRoot::new(tmp.path().join(".zaino"));
    init_store(&root).expect("init store");
    let skill_dir = root.as_path().join("skills").join("x");
    fs::create_dir_all(&skill_dir).expect("create skill dir");
    fs::write(skill_dir.join("SKILL.md"), "# X\n").expect("write SKILL.md");
    let link = skill_dir.join("loop");
    create_junction(&skill_dir, &link).expect("create junction");

    let err = load_markdown_store(&root).expect_err("junction loop must fail");
    assert!(matches!(
        err,
        StoreLoadError::SymlinkNotAllowed { ref path } if path == &link
    ));
}

#[test]
fn junction_as_skill_directory_is_rejected() {
    let tmp = TempDir::new().expect("temp dir");
    let outside = tmp.path().join("outside-skill");
    fs::create_dir_all(&outside).expect("create outside skill");
    fs::write(outside.join("SKILL.md"), "# Evil\n").expect("write outside SKILL.md");

    let root = StoreRoot::new(tmp.path().join(".zaino"));
    init_store(&root).expect("init store");
    let link = root.as_path().join("skills").join("evil");
    create_junction(&outside, &link).expect("create junction");

    let err = load_markdown_store(&root).expect_err("junction skill dir must fail");
    assert!(matches!(
        err,
        StoreLoadError::SymlinkNotAllowed { ref path } if path == &link
    ));
}

#[test]
fn junction_loop_in_hook_scripts_is_rejected() {
    let tmp = TempDir::new().expect("temp dir");
    let root = StoreRoot::new(tmp.path().join(".zaino"));
    init_store(&root).expect("init store");
    let scripts = root.as_path().join("hooks").join("scripts");
    let link = scripts.join("loop");
    create_junction(&scripts, &link).expect("create junction");

    let err = load_structured_store(&root, &[]).expect_err("hook scripts junction loop must fail");
    assert!(matches!(
        err,
        StoreLoadError::SymlinkNotAllowed { ref path } if path == &link
    ));
}
