use zaino_config::{LocalSettings, MachineName, validate_remote_url};

#[test]
fn valid_machine_names_trim_and_round_trip() {
    for raw in ["vps", "workstation-01", "mac.studio_2", "  laptop  "] {
        let name = MachineName::new(raw).expect("expected valid machine name");
        assert_eq!(name.as_str(), raw.trim());
        assert_eq!(name.to_string(), raw.trim());
    }
}

#[test]
fn invalid_machine_names_are_rejected() {
    for raw in ["", "   ", "bad/name", "bad name", ".", "..", "a\\b"] {
        assert!(
            MachineName::new(raw).is_err(),
            "expected `{raw}` to be rejected"
        );
    }

    let bad_toml = "machine = \"bad/name\"\n";
    assert!(LocalSettings::from_toml_str(bad_toml).is_err());
}

#[test]
fn remote_url_validation_rejects_empty_and_whitespace() {
    assert_eq!(
        validate_remote_url("  git@github.com:veqzo/store.git  ").expect("valid remote"),
        "git@github.com:veqzo/store.git"
    );
    for bad in [
        "",
        "   ",
        "https://example.com/my repo.git",
        "bad\nurl",
        "https://user:secret@example.com/repo.git",
        "https://ghp_token@github.com/org/repo.git",
        "ssh://user:pass@example.com/repo.git",
    ] {
        assert!(
            validate_remote_url(bad).is_err(),
            "expected `{bad}` to be rejected"
        );
    }
}

#[test]
fn remote_url_validation_rejects_git_protocol_and_embedded_passwords() {
    assert!(validate_remote_url("git://example.test/repo.git").is_err());
    assert!(validate_remote_url("GIT://example.test/repo.git").is_err());
    assert!(validate_remote_url("https://user:secret@example.test/repo.git").is_err());
    assert!(validate_remote_url("user:secret@example.test:org/repo.git").is_err());

    for ok in [
        "https://example.test/repo.git",
        "ssh://git@example.test:2222/org/repo.git",
        "git@example.test:org/repo.git",
    ] {
        assert_eq!(
            validate_remote_url(ok).expect("valid remote"),
            ok,
            "expected `{ok}` to be valid"
        );
    }
}

#[test]
fn local_settings_toml_round_trips_with_and_without_remote() {
    let with_remote = LocalSettings {
        machine: MachineName::new("workstation").expect("valid machine"),
        remote: Some("git@github.com:veqzo/store.git".to_owned()),
        role: None,
    };
    let encoded = with_remote.to_toml_string().expect("serialize settings");
    let decoded = LocalSettings::from_toml_str(&encoded).expect("deserialize settings");
    assert_eq!(decoded, with_remote);

    let without_remote = LocalSettings {
        machine: MachineName::new("vps").expect("valid machine"),
        remote: None,
        role: None,
    };
    let encoded_minimal = without_remote
        .to_toml_string()
        .expect("serialize minimal settings");
    assert!(!encoded_minimal.contains("remote"));
    let decoded_minimal =
        LocalSettings::from_toml_str(&encoded_minimal).expect("deserialize minimal settings");
    assert_eq!(decoded_minimal, without_remote);
}
