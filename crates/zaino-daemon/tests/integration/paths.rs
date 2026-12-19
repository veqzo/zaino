use std::path::Path;

use tempfile::TempDir;
use zaino_daemon::{DaemonPathError, DaemonPaths, PathOverrides};

#[test]
fn default_resolution_keeps_machine_local_dirs_outside_store() {
    let paths = DaemonPaths::resolve(&PathOverrides::default()).expect("resolve default paths");
    let store = paths.store_root().as_path();

    assert!(!paths.config_dir().starts_with(store));
    assert!(!paths.data_dir().starts_with(store));
    assert!(!paths.local_settings_path().starts_with(store));
    assert!(!paths.env_file_path().starts_with(store));
    assert!(!paths.state_manifest_path().starts_with(store));
    assert!(!paths.mcp_schema_cache_dir().starts_with(store));
    assert!(!paths.skill_package_cache_dir().starts_with(store));
}

#[test]
fn home_override_derives_isolated_os_dirs_outside_store() {
    let tmp = TempDir::new().expect("create temp dir");
    let overrides = PathOverrides {
        home_dir: Some(tmp.path().to_path_buf()),
        ..PathOverrides::default()
    };

    let paths = DaemonPaths::resolve(&overrides).expect("resolve isolated paths");
    assert_eq!(paths.home_dir(), tmp.path());
    assert_eq!(paths.store_root().as_path(), tmp.path().join(".zaino"));
    assert!(paths.config_dir().starts_with(tmp.path()));
    assert!(paths.data_dir().starts_with(tmp.path()));
    assert!(!paths.config_dir().starts_with(paths.store_root().as_path()));
    assert!(!paths.data_dir().starts_with(paths.store_root().as_path()));
}

#[test]
fn explicit_store_config_and_data_overrides_apply() {
    let tmp = TempDir::new().expect("create temp dir");
    let store = tmp.path().join("custom-store");
    let config = tmp.path().join("custom-config");
    let data = tmp.path().join("custom-data");

    let overrides = PathOverrides {
        home_dir: Some(tmp.path().to_path_buf()),
        store_dir: Some(store.clone()),
        config_dir: Some(config.clone()),
        data_dir: Some(data.clone()),
        ..PathOverrides::default()
    };

    let paths = DaemonPaths::resolve(&overrides).expect("resolve custom paths");
    assert_eq!(paths.store_root().as_path(), store);
    assert_eq!(paths.config_dir(), config);
    assert_eq!(paths.data_dir(), data);
    assert_eq!(paths.local_settings_path(), config.join("daemon.toml"));
    assert_eq!(paths.env_file_path(), config.join(".env"));
    assert_eq!(
        paths.state_manifest_path(),
        data.join("state-manifest.json")
    );
    assert_eq!(
        paths.mcp_schema_cache_dir(),
        data.join("cache").join("mcp-schemas")
    );
    assert_eq!(
        paths.skill_package_cache_dir(),
        data.join("cache").join("packages")
    );
}

#[test]
fn local_state_inside_store_is_rejected() {
    let tmp = TempDir::new().expect("create temp dir");
    let store = tmp.path().join(".zaino");

    let config_inside = PathOverrides {
        home_dir: Some(tmp.path().to_path_buf()),
        store_dir: Some(store.clone()),
        config_dir: Some(store.join("nested")),
        data_dir: Some(tmp.path().join("data")),
        ..PathOverrides::default()
    };
    let err = DaemonPaths::resolve(&config_inside).expect_err("config inside store must fail");
    assert!(matches!(err, DaemonPathError::LocalStateInsideStore { .. }));

    let data_equal_via_dotdot = PathOverrides {
        home_dir: Some(tmp.path().to_path_buf()),
        store_dir: Some(store.clone()),
        config_dir: Some(tmp.path().join("config")),
        data_dir: Some(store.join("sub").join("..")),
        ..PathOverrides::default()
    };
    let err = DaemonPaths::resolve(&data_equal_via_dotdot).expect_err("data == store must fail");
    assert!(matches!(err, DaemonPathError::LocalStateInsideStore { .. }));

    #[cfg(windows)]
    {
        let upper_store = tmp.path().join("ZAINO-STORE");
        let lower_config = tmp.path().join("zaino-store").join("cfg");
        let case_conflict = PathOverrides {
            home_dir: Some(tmp.path().to_path_buf()),
            store_dir: Some(upper_store),
            config_dir: Some(lower_config),
            data_dir: Some(tmp.path().join("data")),
            ..PathOverrides::default()
        };
        let err = DaemonPaths::resolve(&case_conflict)
            .expect_err("case-insensitive config inside store must fail on Windows");
        assert!(matches!(err, DaemonPathError::LocalStateInsideStore { .. }));
    }
}

fn try_symlink_dir(target: &Path, link: &Path) -> std::io::Result<bool> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)?;
        Ok(true)
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_dir(target, link) {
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
fn symlinked_local_state_inside_store_is_rejected() {
    let tmp = TempDir::new().expect("create temp dir");
    let store = tmp.path().join("store");
    let inside_store = store.join("nested");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&inside_store).expect("create store subdir");
    std::fs::create_dir_all(&outside).expect("create outside dir");

    let config_link = tmp.path().join("config-link");
    if !try_symlink_dir(&inside_store, &config_link).expect("create config symlink") {
        return;
    }

    let direct_err = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(tmp.path().to_path_buf()),
        store_dir: Some(store.clone()),
        config_dir: Some(config_link.clone()),
        data_dir: Some(tmp.path().join("data")),
        ..PathOverrides::default()
    })
    .expect_err("symlinked config dir resolving inside store must fail");
    assert!(matches!(
        direct_err,
        DaemonPathError::LocalStateInsideStore { kind: "config", .. }
    ));

    let nested_data_err = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(tmp.path().to_path_buf()),
        store_dir: Some(store.clone()),
        config_dir: Some(tmp.path().join("config")),
        data_dir: Some(config_link.join("future-child")),
        ..PathOverrides::default()
    })
    .expect_err("non-existent data dir under symlink into store must fail");
    assert!(matches!(
        nested_data_err,
        DaemonPathError::LocalStateInsideStore { kind: "data", .. }
    ));

    let outside_link = tmp.path().join("outside-link");
    if !try_symlink_dir(&outside, &outside_link).expect("create outside symlink") {
        return;
    }
    DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(tmp.path().to_path_buf()),
        store_dir: Some(store),
        config_dir: Some(outside_link),
        data_dir: Some(tmp.path().join("data")),
        ..PathOverrides::default()
    })
    .expect("symlink resolving outside store must succeed");
}

fn create_loop_link_pair(dir: &Path) -> std::io::Result<(std::path::PathBuf, std::path::PathBuf)> {
    let first = dir.join("loop-first");
    let second = dir.join("loop-second");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&second, &first)?;
        std::os::unix::fs::symlink(&first, &second)?;
    }
    #[cfg(windows)]
    {
        for (link, target) in [(&first, &second), (&second, &first)] {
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
    Ok((first, second))
}

fn remove_loop_link_pair(first: &Path, second: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::remove_file(first)?;
        std::fs::remove_file(second)?;
    }
    #[cfg(windows)]
    {
        std::fs::remove_dir(first)?;
        std::fs::remove_dir(second)?;
    }
    Ok(())
}

#[test]
fn circular_link_in_local_state_propagates_canonicalize_error() {
    let tmp = TempDir::new().expect("create temp dir");
    let store = tmp.path().join("store");
    std::fs::create_dir_all(&store).expect("create store dir");

    let (loop_first, loop_second) =
        create_loop_link_pair(tmp.path()).expect("create circular directory links");

    let result = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(tmp.path().to_path_buf()),
        store_dir: Some(store),
        config_dir: Some(loop_first.clone()),
        data_dir: Some(tmp.path().join("data")),
        ..PathOverrides::default()
    });

    remove_loop_link_pair(&loop_first, &loop_second).expect("remove circular directory links");

    let err = result.expect_err("circular link in config_dir must return canonicalize error");
    assert!(matches!(
        err,
        DaemonPathError::CanonicalizePath { ref path, .. } if path == &loop_first
    ));
}

#[test]
fn zaino_home_ignores_claude_config_dir() {
    let tmp = TempDir::new().expect("create temp dir");
    let home = tmp.path().join("home");
    let cc = tmp.path().join("cc");
    std::fs::create_dir_all(&home).expect("create home");
    std::fs::create_dir_all(&cc).expect("create cc");

    let run = |args: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_zaino-daemon"))
            .env_remove("ZAINO_STORE_DIR")
            .env_remove("ZAINO_MACHINE")
            .env_remove("ZAINO_ROLE")
            .env("ZAINO_HOME", &home)
            .env("ZAINO_CONFIG_DIR", tmp.path().join("config"))
            .env("ZAINO_DATA_DIR", tmp.path().join("data"))
            .env("CLAUDE_CONFIG_DIR", &cc)
            .args(args)
            .output()
            .expect("run zaino-daemon")
    };

    let init_out = run(&["init", "--machine", "workstation"]);
    assert!(
        init_out.status.success(),
        "{}",
        String::from_utf8_lossy(&init_out.stderr)
    );
    std::fs::write(
        home.join(".zaino/rules/root.md"),
        "---\nroot: true\n---\n\nHi\n",
    )
    .expect("write root rule");

    let gen_out = run(&["generate"]);
    assert!(
        gen_out.status.success(),
        "{}",
        String::from_utf8_lossy(&gen_out.stderr)
    );
    assert!(home.join(".claude/CLAUDE.md").is_file());
    assert!(!cc.join("CLAUDE.md").exists());
}

#[test]
fn relative_claude_config_dir_fails_naming_variable() {
    let tmp = TempDir::new().expect("create temp dir");
    let err = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(tmp.path().to_path_buf()),
        store_dir: Some(tmp.path().join("store")),
        config_dir: Some(tmp.path().join("config")),
        data_dir: Some(tmp.path().join("data")),
        workspace_root: None,
        native_config_dir: Some(std::path::PathBuf::from("relative/cc")),
    })
    .expect_err("relative CLAUDE_CONFIG_DIR must fail");
    let msg = err.to_string();
    assert!(msg.contains("CLAUDE_CONFIG_DIR"), "error: {msg}");
    assert!(msg.contains("absolute"), "error: {msg}");

    let out = std::process::Command::new(env!("CARGO_BIN_EXE_zaino-daemon"))
        .env_remove("ZAINO_HOME")
        .env_remove("ZAINO_STORE_DIR")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_DATA_HOME")
        .env("HOME", tmp.path())
        .env("CLAUDE_CONFIG_DIR", "relative/cc")
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run zaino-daemon");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("CLAUDE_CONFIG_DIR"), "stderr: {stderr}");
}

// On Windows the `directories` crate ignores `HOME` (Known Folder API), so `ZAINO_HOME`-free
// sandboxing via `HOME` is only isolated on Unix.
#[cfg(unix)]
#[test]
fn empty_claude_config_dir_falls_back_to_home_dot_claude() {
    let tmp = TempDir::new().expect("create temp dir");
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).expect("create home");

    let resolved = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home.clone()),
        store_dir: Some(tmp.path().join("store")),
        config_dir: Some(tmp.path().join("config")),
        data_dir: Some(tmp.path().join("data")),
        workspace_root: None,
        native_config_dir: Some(std::path::PathBuf::from("")),
    })
    .expect("empty CLAUDE_CONFIG_DIR must fall back");
    assert_eq!(resolved.native_config_root(), home.join(".claude"));
    assert_eq!(resolved.native_user_json(), home.join(".claude.json"));

    let run = |args: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_zaino-daemon"))
            .env_remove("ZAINO_HOME")
            .env_remove("ZAINO_STORE_DIR")
            .env_remove("ZAINO_CONFIG_DIR")
            .env_remove("ZAINO_DATA_DIR")
            .env_remove("ZAINO_MACHINE")
            .env_remove("ZAINO_ROLE")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_DATA_HOME")
            .env("HOME", &home)
            .env("CLAUDE_CONFIG_DIR", "")
            .args(args)
            .output()
            .expect("run zaino-daemon")
    };

    let init_out = run(&["init", "--machine", "workstation"]);
    assert!(
        init_out.status.success(),
        "{}",
        String::from_utf8_lossy(&init_out.stderr)
    );
    std::fs::write(
        home.join(".zaino/rules/root.md"),
        "---\nroot: true\n---\n\nHi\n",
    )
    .expect("write root rule");

    let gen_out = run(&["generate"]);
    assert!(
        gen_out.status.success(),
        "{}",
        String::from_utf8_lossy(&gen_out.stderr)
    );
    assert!(home.join(".claude/CLAUDE.md").is_file());
}

#[test]
fn too_wide_claude_config_dir_is_rejected() {
    let tmp = TempDir::new().expect("create temp dir");
    let home = tmp.path().join("home");
    let fs_root = home
        .ancestors()
        .last()
        .expect("filesystem root")
        .to_path_buf();
    let home_parent = home.parent().expect("home parent").to_path_buf();
    let home_via_dotdot = home.join("sub").join("..");

    for bad_dir in [fs_root, home.clone(), home_parent, home_via_dotdot] {
        let err = DaemonPaths::resolve(&PathOverrides {
            home_dir: Some(home.clone()),
            store_dir: Some(tmp.path().join("store")),
            config_dir: Some(tmp.path().join("config")),
            data_dir: Some(tmp.path().join("data")),
            workspace_root: None,
            native_config_dir: Some(bad_dir.clone()),
        })
        .expect_err("too-wide CLAUDE_CONFIG_DIR must fail");
        let msg = err.to_string();
        assert!(
            msg.contains("CLAUDE_CONFIG_DIR"),
            "error for {} missing CLAUDE_CONFIG_DIR: {msg}",
            bad_dir.display()
        );
    }
}
