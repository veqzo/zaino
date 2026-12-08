use std::path::PathBuf;

use zaino_config::{
    MachineName, ManifestEntry, ManifestError, STATE_MANIFEST_VERSION, StateManifest, sha256_hex,
};

#[test]
fn sha256_hex_matches_known_nist_vector() {
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn state_manifest_json_round_trips_and_rejects_unsupported_version() {
    let machine = MachineName::new("workstation").expect("valid machine");
    let mut manifest = StateManifest::new(machine);
    manifest.entries.insert(
        PathBuf::from("/tmp/home/.claude/CLAUDE.md"),
        ManifestEntry {
            harness: "claude".to_owned(),
            sources: vec!["rules/01-core.md".to_owned(), "rules/02-rust.md".to_owned()],
            content_hash: sha256_hex(b"hello"),
        },
    );

    let encoded = manifest.to_json_string().expect("serialize manifest");
    assert!(encoded.ends_with('\n'));
    let decoded = StateManifest::from_json_str(&encoded).expect("deserialize manifest");
    assert_eq!(decoded, manifest);
    assert_eq!(decoded.version, STATE_MANIFEST_VERSION);

    let future = encoded.replacen("\"version\": 1", "\"version\": 99", 1);
    let err = StateManifest::from_json_str(&future).expect_err("unsupported version must fail");
    assert!(matches!(
        err,
        ManifestError::UnsupportedVersion { version: 99 }
    ));
}
