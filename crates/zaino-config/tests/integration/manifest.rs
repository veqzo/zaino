use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::json;
use zaino_config::{
    MachineName, ManifestEntry, ManifestError, ManifestSubEntry, STATE_MANIFEST_VERSION,
    StateManifest, canonical_json_hash, sha256_hex,
};

#[test]
fn sha256_hex_matches_known_nist_vector() {
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn canonical_json_hash_ignores_object_key_insertion_order() {
    let mut first = serde_json::Map::new();
    first.insert("b".to_owned(), json!(2));
    first.insert("a".to_owned(), json!({ "y": 1, "x": 0 }));

    let mut second = serde_json::Map::new();
    second.insert("a".to_owned(), json!({ "x": 0, "y": 1 }));
    second.insert("b".to_owned(), json!(2));

    let h1 = canonical_json_hash(&serde_json::Value::Object(first)).expect("hash first");
    let h2 = canonical_json_hash(&serde_json::Value::Object(second)).expect("hash second");
    assert_eq!(h1, h2);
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
            owned_sections: None,
            owned_sub_entries: None,
        },
    );
    manifest.entries.insert(
        PathBuf::from("/tmp/home/.claude.json"),
        ManifestEntry {
            harness: "claude".to_owned(),
            sources: vec!["mcp/github.toml".to_owned()],
            content_hash: sha256_hex(b"{}"),
            owned_sections: Some(BTreeMap::from([(
                "mcpServers".to_owned(),
                sha256_hex(b"{}"),
            )])),
            owned_sub_entries: Some(BTreeMap::from([(
                "hooks".to_owned(),
                BTreeMap::from([(
                    "guard".to_owned(),
                    ManifestSubEntry {
                        locator: vec!["PreToolUse".to_owned(), sha256_hex(b"Bash|PowerShell")],
                        content_hash: sha256_hex(b"{}"),
                        store_path: "hooks/guard.toml".to_owned(),
                    },
                )]),
            )])),
        },
    );

    let encoded = manifest.to_json_string().expect("serialize manifest");
    assert!(encoded.ends_with('\n'));
    let decoded = StateManifest::from_json_str(&encoded).expect("deserialize manifest");
    assert_eq!(decoded, manifest);
    assert_eq!(decoded.version, STATE_MANIFEST_VERSION);
    assert!(
        !decoded
            .entries
            .get(&PathBuf::from("/tmp/home/.claude/CLAUDE.md"))
            .expect("claude md entry")
            .is_partial_json()
    );
    assert!(
        decoded
            .entries
            .get(&PathBuf::from("/tmp/home/.claude.json"))
            .expect("claude json entry")
            .is_partial_json()
    );

    let future = encoded.replacen("\"version\": 2", "\"version\": 99", 1);
    let err = StateManifest::from_json_str(&future).expect_err("unsupported version must fail");
    assert!(matches!(
        err,
        ManifestError::UnsupportedVersion { version: 99 }
    ));

    // Version 1 manifest (including legacy `claude_hooks` field) reports UnsupportedVersion { version: 1 }.
    let legacy_v1 = json!({
        "version": 1,
        "machine": "workstation",
        "entries": {
            "/tmp/home/.claude/settings.json": {
                "harness": "claude",
                "sources": ["hooks/guard.toml"],
                "content_hash": sha256_hex(b"{}"),
                "owned_sections": { "hooks": sha256_hex(b"{}") },
                "claude_hooks": {
                    "guard": {
                        "event": "PreToolUse",
                        "handler_hash": sha256_hex(b"{}"),
                        "store_path": "hooks/guard.toml"
                    }
                }
            }
        }
    })
    .to_string();
    let v1_err = StateManifest::from_json_str(&legacy_v1).expect_err("v1 must report unsupported");
    assert!(matches!(
        v1_err,
        ManifestError::UnsupportedVersion { version: 1 }
    ));
}
