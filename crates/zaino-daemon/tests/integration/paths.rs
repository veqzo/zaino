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
    };
    let err = DaemonPaths::resolve(&config_inside).expect_err("config inside store must fail");
    assert!(matches!(err, DaemonPathError::LocalStateInsideStore { .. }));

    let data_equal_via_dotdot = PathOverrides {
        home_dir: Some(tmp.path().to_path_buf()),
        store_dir: Some(store.clone()),
        config_dir: Some(tmp.path().join("config")),
        data_dir: Some(store.join("sub").join("..")),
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
        };
        let err = DaemonPaths::resolve(&case_conflict)
            .expect_err("case-insensitive config inside store must fail on Windows");
        assert!(matches!(err, DaemonPathError::LocalStateInsideStore { .. }));
    }
}
