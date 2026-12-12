use tempfile::TempDir;
use zaino_config::{LocalSettings, MachineName, MachineSource};
use zaino_daemon::{
    DaemonPathError, DaemonPaths, MachineIdentityError, PathOverrides, load_local_settings,
    resolve_machine_identity, save_local_settings,
};

fn isolated_paths(tmp: &TempDir) -> Result<DaemonPaths, DaemonPathError> {
    DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(tmp.path().to_path_buf()),
        store_dir: Some(tmp.path().join("store")),
        config_dir: Some(tmp.path().join("config")),
        data_dir: Some(tmp.path().join("data")),
        ..PathOverrides::default()
    })
}

#[test]
fn missing_machine_identity_fails_when_unconfigured() {
    let tmp = TempDir::new().expect("create temp dir");
    let paths = isolated_paths(&tmp).expect("resolve isolated paths");

    let err = resolve_machine_identity(&paths, None).expect_err("expected NotConfigured");
    assert!(matches!(err, MachineIdentityError::NotConfigured));
}

#[test]
fn persisted_settings_and_env_override_resolve_in_order() {
    let tmp = TempDir::new().expect("create temp dir");
    let paths = isolated_paths(&tmp).expect("resolve isolated paths");

    let settings = LocalSettings {
        machine: MachineName::new("workstation").expect("valid machine"),
        remote: Some("git@github.com:veqzo/store.git".to_owned()),
        role: None,
    };
    save_local_settings(&paths, &settings).expect("save local settings");

    let loaded = load_local_settings(&paths)
        .expect("load local settings")
        .expect("settings present");
    assert_eq!(loaded, settings);
    assert!(!paths.store_root().as_path().exists());

    let from_settings = resolve_machine_identity(&paths, None).expect("resolve from settings");
    assert_eq!(from_settings.name.as_str(), "workstation");
    assert_eq!(from_settings.source, MachineSource::LocalSettings);

    let from_env =
        resolve_machine_identity(&paths, Some("ephemeral")).expect("resolve from env override");
    assert_eq!(from_env.name.as_str(), "ephemeral");
    assert_eq!(from_env.source, MachineSource::Env);
}

#[test]
fn empty_or_invalid_env_machine_is_rejected_even_with_saved_settings() {
    let tmp = TempDir::new().expect("create temp dir");
    let paths = isolated_paths(&tmp).expect("resolve isolated paths");

    save_local_settings(
        &paths,
        &LocalSettings {
            machine: MachineName::new("workstation").expect("valid machine"),
            remote: None,
            role: None,
        },
    )
    .expect("save settings");

    for bad in ["", "   ", "bad/name"] {
        let err = resolve_machine_identity(&paths, Some(bad))
            .expect_err("invalid env override must fail");
        assert!(matches!(err, MachineIdentityError::InvalidEnvMachine(_)));
    }
}
