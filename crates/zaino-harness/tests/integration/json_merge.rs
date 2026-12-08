use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde_json::{Value, json};
use zaino_config::canonical_json_hash;
use zaino_harness::{
    FilePermissions, Harness, JsonMergeError, PlannedJsonPatch, apply_json_patch,
    clean_stale_json_sections,
};

#[test]
fn apply_json_patch_preserves_unrelated_keys_and_tracks_section_hashes() {
    let target = PathBuf::from("/tmp/home/.claude.json");
    let existing = serde_json::to_vec_pretty(&json!({
        "numStartups": 42,
        "cachedStatsigGates": { "flag_a": true, "flag_b": false },
        "projects": { "/work/app": { "allowedTools": ["Bash"] } },
        "mcpServers": { "legacy-old": { "command": "old" } }
    }))
    .expect("serialize existing");

    let patch = PlannedJsonPatch {
        target_path: target,
        harness: Harness::Claude,
        sources: vec!["mcp/github.toml".to_owned()],
        sections: BTreeMap::from([(
            "mcpServers".to_owned(),
            json!({ "github": { "command": "npx", "args": ["-y", "server-github"] } }),
        )]),
        permissions: FilePermissions::Default,
    };

    let merged = apply_json_patch(Some(&existing), &patch, None, &BTreeSet::new())
        .expect("merge patch into existing json");
    let parsed: Value = serde_json::from_slice(&merged.bytes).expect("parse merged json");

    assert_eq!(parsed["numStartups"], json!(42));
    assert_eq!(
        parsed["cachedStatsigGates"],
        json!({ "flag_a": true, "flag_b": false })
    );
    assert_eq!(
        parsed["projects"],
        json!({ "/work/app": { "allowedTools": ["Bash"] } })
    );
    assert_eq!(
        parsed["mcpServers"],
        json!({ "github": { "command": "npx", "args": ["-y", "server-github"] } })
    );
    assert_eq!(merged.drifted_stale_keys, Vec::<String>::new());

    let expected_sec_hash =
        canonical_json_hash(&parsed["mcpServers"]).expect("hash mcpServers section");
    assert_eq!(
        merged
            .manifest_entry
            .owned_sections
            .as_ref()
            .and_then(|s| s.get("mcpServers"))
            .map(String::as_str),
        Some(expected_sec_hash.as_str())
    );
}

#[test]
fn apply_json_patch_removes_clean_stale_keys_and_retains_drifted_and_errored_keys() {
    let target = PathBuf::from("/tmp/home/.claude/settings.json");
    let first_patch = PlannedJsonPatch {
        target_path: target.clone(),
        harness: Harness::Claude,
        sources: vec!["settings.toml".to_owned()],
        sections: BTreeMap::from([
            ("model".to_owned(), json!("sonnet")),
            ("enableArtifact".to_owned(), json!(false)),
            ("erroredKey".to_owned(), json!("initial")),
        ]),
        permissions: FilePermissions::Default,
    };
    let first = apply_json_patch(
        Some(br#"{"theme":"dark","custom":[1,2]}"#),
        &first_patch,
        None,
        &BTreeSet::new(),
    )
    .expect("initial patch");

    // Simulate hand-editing `model` before removing both `model` and `enableArtifact` from Store,
    // while `erroredKey` failed to regenerate due to a missing ${VAR}.
    let mut on_disk: Value = serde_json::from_slice(&first.bytes).expect("parse first output");
    on_disk["model"] = json!("opus");
    let disk_bytes = serde_json::to_vec_pretty(&on_disk).expect("serialize drifted disk json");

    let second_patch = PlannedJsonPatch {
        target_path: target,
        harness: Harness::Claude,
        sources: vec!["settings.toml".to_owned()],
        sections: BTreeMap::from([("permissions".to_owned(), json!({ "defaultMode": "auto" }))]),
        permissions: FilePermissions::Default,
    };
    let errored = BTreeSet::from(["erroredKey".to_owned()]);
    let second = apply_json_patch(
        Some(&disk_bytes),
        &second_patch,
        Some(&first.manifest_entry),
        &errored,
    )
    .expect("second patch");

    let updated: Value = serde_json::from_slice(&second.bytes).expect("parse second output");
    assert_eq!(updated["theme"], json!("dark"));
    assert_eq!(updated["custom"], json!([1, 2]));
    assert!(
        updated.get("enableArtifact").is_none(),
        "clean stale key must be removed"
    );
    assert_eq!(
        updated["model"],
        json!("opus"),
        "drifted stale key must survive"
    );
    assert_eq!(
        updated["erroredKey"],
        json!("initial"),
        "errored key must survive"
    );
    assert_eq!(updated["permissions"], json!({ "defaultMode": "auto" }));
    assert_eq!(second.drifted_stale_keys, vec!["model".to_owned()]);
    assert_eq!(
        second
            .manifest_entry
            .owned_sections
            .as_ref()
            .and_then(|s| s.get("model")),
        first
            .manifest_entry
            .owned_sections
            .as_ref()
            .and_then(|s| s.get("model"))
    );
}

#[test]
fn clean_stale_json_sections_keeps_file_when_empty_and_preserves_drifted_keys() {
    let target = PathBuf::from("/tmp/home/.gemini/config/config.json");
    let initial = PlannedJsonPatch {
        target_path: target.clone(),
        harness: Harness::Agy,
        sources: vec!["settings.toml".to_owned()],
        sections: BTreeMap::from([
            ("cleanKey".to_owned(), json!("abc")),
            ("driftKey".to_owned(), json!(1)),
        ]),
        permissions: FilePermissions::Default,
    };
    let seeded = apply_json_patch(None, &initial, None, &BTreeSet::new()).expect("seed config");

    // Case 1: nothing drifted -> removes both keys leaving `{}` rather than deleting file.
    let clean_res = clean_stale_json_sections(
        &target,
        &seeded.bytes,
        &seeded.manifest_entry,
        &BTreeSet::new(),
    )
    .expect("clean non-drifted");
    let rewritten: Value = serde_json::from_slice(
        clean_res
            .updated_bytes
            .as_deref()
            .expect("rewritten json bytes"),
    )
    .expect("parse cleaned json");
    assert_eq!(rewritten, json!({}));
    assert!(clean_res.remaining_entry.is_none());
    assert_eq!(clean_res.drifted_keys, Vec::<String>::new());

    // Case 2: `driftKey` drifted -> only `cleanKey` removed, `driftKey` kept and reported.
    let mut drifted_doc: Value = serde_json::from_slice(&seeded.bytes).expect("parse seeded");
    drifted_doc["driftKey"] = json!(99);
    let drifted_bytes = serde_json::to_vec_pretty(&drifted_doc).expect("serialize drifted");
    let drift_res = clean_stale_json_sections(
        &target,
        &drifted_bytes,
        &seeded.manifest_entry,
        &BTreeSet::new(),
    )
    .expect("clean with drift");
    let partial_doc: Value = serde_json::from_slice(
        drift_res
            .updated_bytes
            .as_deref()
            .expect("rewritten partial json"),
    )
    .expect("parse partial");
    assert_eq!(partial_doc, json!({ "driftKey": 99 }));
    assert_eq!(drift_res.drifted_keys, vec!["driftKey".to_owned()]);
    assert!(
        drift_res
            .remaining_entry
            .as_ref()
            .and_then(|e| e.owned_sections.as_ref())
            .is_some_and(|s| s.contains_key("driftKey") && !s.contains_key("cleanKey"))
    );
}

#[test]
fn rejects_non_object_or_invalid_existing_json() {
    let target = PathBuf::from("/tmp/home/.claude.json");
    let patch = PlannedJsonPatch {
        target_path: target,
        harness: Harness::Claude,
        sources: vec![],
        sections: BTreeMap::from([("mcpServers".to_owned(), json!({}))]),
        permissions: FilePermissions::Default,
    };

    assert!(matches!(
        apply_json_patch(Some(b"[1, 2, 3]"), &patch, None, &BTreeSet::new()),
        Err(JsonMergeError::ExpectedObject { .. })
    ));
    assert!(matches!(
        apply_json_patch(Some(b"{not-json"), &patch, None, &BTreeSet::new()),
        Err(JsonMergeError::ParseExisting { .. })
    ));
}
