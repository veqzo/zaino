//! Windows directory junction cases for path resolution and `generate`.
//!
//! Creating a junction needs no symlink privilege, so these run where the
//! symlink tests in `paths` and `generate::filesystem` return early.

use std::fs;
use std::path::Path;
use std::process::Command;

use tempfile::TempDir;
use zaino_config::{MachineName, init_store};
use zaino_daemon::{
    DaemonPathError, DaemonPaths, GenerateOptions, PathOverrides, run_generate_with_options,
};

pub(super) fn create_junction(target: &Path, link: &Path) -> std::io::Result<()> {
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

fn overrides(tmp: &TempDir, store: &Path, config: &Path, data: &Path) -> PathOverrides {
    PathOverrides {
        home_dir: Some(tmp.path().to_path_buf()),
        store_dir: Some(store.to_path_buf()),
        config_dir: Some(config.to_path_buf()),
        data_dir: Some(data.to_path_buf()),
        ..PathOverrides::default()
    }
}

#[test]
fn junction_config_dir_resolving_inside_store_is_rejected() {
    let tmp = TempDir::new().expect("temp dir");
    let store = tmp.path().join("store");
    let inside_store = store.join("nested");
    fs::create_dir_all(&inside_store).expect("create store subdir");
    let config_link = tmp.path().join("config-junction");
    create_junction(&inside_store, &config_link).expect("create junction");

    let err = DaemonPaths::resolve(&overrides(
        &tmp,
        &store,
        &config_link,
        &tmp.path().join("data"),
    ))
    .expect_err("junctioned config dir resolving inside store must fail");
    assert!(matches!(
        err,
        DaemonPathError::LocalStateInsideStore { kind: "config", .. }
    ));
}

#[test]
fn junction_parent_of_missing_data_dir_resolving_inside_store_is_rejected() {
    let tmp = TempDir::new().expect("temp dir");
    let store = tmp.path().join("store");
    let inside_store = store.join("nested");
    fs::create_dir_all(&inside_store).expect("create store subdir");
    let link = tmp.path().join("data-junction");
    create_junction(&inside_store, &link).expect("create junction");

    let err = DaemonPaths::resolve(&overrides(
        &tmp,
        &store,
        &tmp.path().join("config"),
        &link.join("future-child"),
    ))
    .expect_err("missing data dir under junction into store must fail");
    assert!(matches!(
        err,
        DaemonPathError::LocalStateInsideStore { kind: "data", .. }
    ));
}

#[test]
fn junction_to_directory_outside_store_is_accepted() {
    let tmp = TempDir::new().expect("temp dir");
    let store = tmp.path().join("store");
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&store).expect("create store");
    fs::create_dir_all(&outside).expect("create outside dir");
    let link = tmp.path().join("outside-junction");
    create_junction(&outside, &link).expect("create junction");

    DaemonPaths::resolve(&overrides(&tmp, &store, &link, &tmp.path().join("data")))
        .expect("junction to a directory outside the store must resolve");
}

#[test]
fn junction_skill_directory_in_store_fails_generate_without_copying_target() {
    let tmp = TempDir::new().expect("temp dir");
    let paths = DaemonPaths::resolve(&overrides(
        &tmp,
        &tmp.path().join(".zaino"),
        &tmp.path().join("config"),
        &tmp.path().join("data"),
    ))
    .expect("resolve paths");
    init_store(paths.store_root()).expect("init store");

    let outside = tmp.path().join("outside-skill");
    fs::create_dir_all(&outside).expect("create outside skill");
    let sentinel = ["outside", "skill", "sentinel"].join("-");
    let contents = format!("---\nname: evil\n---\n\n# Evil\n\n{sentinel}\n");
    let outside_file = outside.join("SKILL.md");
    fs::write(&outside_file, contents.as_bytes()).expect("write outside SKILL.md");
    let link = paths.store_root().as_path().join("skills").join("evil");
    create_junction(&outside, &link).expect("create junction");

    let machine = MachineName::new("workstation").expect("valid machine name");
    let err = run_generate_with_options(&paths, &machine, &GenerateOptions::default())
        .expect_err("junction in store must fail generate");
    let message = err.to_string();
    assert!(
        message.contains(&link.display().to_string()),
        "error missing junction path: {message}"
    );
    assert!(!message.contains(&sentinel));
    assert_eq!(
        fs::read(outside_file).expect("outside skill"),
        contents.as_bytes()
    );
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
