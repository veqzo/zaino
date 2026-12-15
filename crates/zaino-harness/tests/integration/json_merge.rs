use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde_json::{Value, json};
use zaino_config::{ManifestSubEntry, canonical_json_hash, sha256_hex};
use zaino_harness::{
    FilePermissions, GenerationPlan, Harness, JsonMergeError, PatchCarryover, PlannedFile,
    PlannedJsonPatch, SectionCarryover, StandaloneJsonCarryover, apply_json_patch,
    apply_standalone_json_carryover, clean_stale_json_sections,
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
        carryover: PatchCarryover::default(),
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
        carryover: PatchCarryover::default(),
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
        carryover: PatchCarryover::default(),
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
        carryover: PatchCarryover::default(),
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
        carryover: PatchCarryover::default(),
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

#[test]
fn apply_json_patch_carries_over_failed_map_keys_and_claude_hooks() {
    let target = PathBuf::from("/tmp/home/.claude/settings.json");
    let first_hook = json!({ "type": "command", "command": "echo a-1" });
    let second_hook = json!({ "type": "command", "command": "echo b-1" });
    let first_hook_hash = canonical_json_hash(&first_hook).expect("hash hook a");
    let second_hook_hash = canonical_json_hash(&second_hook).expect("hash hook b");
    let matcher_hash = sha256_hex(b"Bash|PowerShell");

    let mut initial_carryover = PatchCarryover::default();
    let initial_hooks = initial_carryover
        .owned_sub_entries
        .entry("hooks".to_owned())
        .or_default();
    initial_hooks.insert(
        "01-a".to_owned(),
        ManifestSubEntry {
            locator: vec!["PreToolUse".to_owned(), matcher_hash.clone()],
            content_hash: first_hook_hash,
            store_path: "hooks/01-a.toml".to_owned(),
        },
    );
    initial_hooks.insert(
        "02-b".to_owned(),
        ManifestSubEntry {
            locator: vec!["PreToolUse".to_owned(), matcher_hash.clone()],
            content_hash: second_hook_hash.clone(),
            store_path: "hooks/02-b.toml".to_owned(),
        },
    );

    let first_patch = PlannedJsonPatch {
        target_path: target.clone(),
        harness: Harness::Claude,
        sources: vec![
            "hooks/01-a.toml".to_owned(),
            "hooks/02-b.toml".to_owned(),
            "settings.toml".to_owned(),
        ],
        sections: BTreeMap::from([
            ("env".to_owned(), json!({ "A": "1", "B": "old-b" })),
            (
                "hooks".to_owned(),
                json!({
                    "PreToolUse": [{
                        "matcher": "Bash|PowerShell",
                        "hooks": [first_hook, second_hook]
                    }]
                }),
            ),
        ]),
        permissions: FilePermissions::UserOnly,
        carryover: initial_carryover,
    };
    let first = apply_json_patch(None, &first_patch, None, &BTreeSet::new()).expect("first merge");

    // Second run: A updates, B fails in both `env` and `hooks`.
    let hook_a_v2 = json!({ "type": "command", "command": "echo a-2" });
    let mut second_carryover = PatchCarryover::default();
    second_carryover
        .owned_sub_entries
        .entry("hooks".to_owned())
        .or_default()
        .insert(
            "01-a".to_owned(),
            ManifestSubEntry {
                locator: vec!["PreToolUse".to_owned(), matcher_hash],
                content_hash: canonical_json_hash(&hook_a_v2).expect("hash hook a v2"),
                store_path: "hooks/01-a.toml".to_owned(),
            },
        );
    second_carryover.sections.insert(
        "env".to_owned(),
        SectionCarryover::MapKeys {
            entries: BTreeMap::from([("B".to_owned(), "settings.toml".to_owned())]),
            requires_user_only: true,
        },
    );
    second_carryover.sections.insert(
        "hooks".to_owned(),
        SectionCarryover::HarnessSubEntries {
            entries: BTreeMap::from([("02-b".to_owned(), "hooks/02-b.toml".to_owned())]),
        },
    );

    let second_patch = PlannedJsonPatch {
        target_path: target,
        harness: Harness::Claude,
        sources: vec!["hooks/01-a.toml".to_owned(), "settings.toml".to_owned()],
        sections: BTreeMap::from([
            ("env".to_owned(), json!({ "A": "2" })),
            (
                "hooks".to_owned(),
                json!({
                    "PreToolUse": [{
                        "matcher": "Bash|PowerShell",
                        "hooks": [hook_a_v2]
                    }]
                }),
            ),
        ]),
        permissions: FilePermissions::Default,
        carryover: second_carryover,
    };

    let second = apply_json_patch(
        Some(&first.bytes),
        &second_patch,
        Some(&first.manifest_entry),
        &BTreeSet::new(),
    )
    .expect("second merge with carryover");
    assert!(second.changed);
    assert_eq!(second.permissions, FilePermissions::UserOnly);

    let parsed: Value = serde_json::from_slice(&second.bytes).expect("parse merged settings");
    assert_eq!(parsed["env"], json!({ "A": "2", "B": "old-b" }));
    let handlers = parsed["hooks"]["PreToolUse"][0]["hooks"]
        .as_array()
        .expect("handlers");
    assert_eq!(handlers.len(), 2);
    assert_eq!(handlers[0]["command"], json!("echo a-2"));
    assert_eq!(handlers[1]["command"], json!("echo b-1"));
    assert!(
        second
            .manifest_entry
            .sources
            .contains(&"hooks/02-b.toml".to_owned())
    );
    assert_eq!(
        second
            .manifest_entry
            .owned_sub_entries
            .as_ref()
            .and_then(|s| s.get("hooks"))
            .and_then(|h| h.get("02-b"))
            .map(|r| r.content_hash.as_str()),
        Some(second_hook_hash.as_str())
    );
}

#[test]
fn apply_json_patch_carries_over_failed_map_key_sub_entry() {
    let target = PathBuf::from("/tmp/home/.claude.json");
    let kept = json!({ "command": "kept-command" });
    let failed = json!({ "command": "failed-command" });
    let failed_sub_entry = ManifestSubEntry {
        locator: Vec::new(),
        content_hash: canonical_json_hash(&failed).expect("hash failed server"),
        store_path: "mcp/failed.toml".to_owned(),
    };

    let prev_entry = zaino_config::ManifestEntry {
        harness: "claude".to_owned(),
        sources: vec!["mcp/failed.toml".to_owned()],
        content_hash: sha256_hex(b"{}"),
        owned_sections: Some(BTreeMap::from([(
            "mcpServers".to_owned(),
            sha256_hex(b"{}"),
        )])),
        owned_sub_entries: Some(BTreeMap::from([(
            "mcpServers".to_owned(),
            BTreeMap::from([("failed".to_owned(), failed_sub_entry)]),
        )])),
    };
    let existing = serde_json::to_vec(&json!({
        "mcpServers": { "kept": kept, "failed": failed }
    }))
    .expect("serialize existing claude json");

    let mut carryover = PatchCarryover::default();
    carryover
        .owned_sub_entries
        .entry("mcpServers".to_owned())
        .or_default()
        .insert(
            "kept".to_owned(),
            ManifestSubEntry {
                locator: Vec::new(),
                content_hash: canonical_json_hash(&kept).expect("hash kept server"),
                store_path: "mcp/kept.toml".to_owned(),
            },
        );
    carryover.sections.insert(
        "mcpServers".to_owned(),
        SectionCarryover::MapKeys {
            entries: BTreeMap::from([("failed".to_owned(), "mcp/failed.toml".to_owned())]),
            requires_user_only: false,
        },
    );

    let patch = PlannedJsonPatch {
        target_path: target,
        harness: Harness::Claude,
        sources: vec!["mcp/kept.toml".to_owned()],
        sections: BTreeMap::from([("mcpServers".to_owned(), json!({ "kept": kept }))]),
        permissions: FilePermissions::Default,
        carryover,
    };

    let merged = apply_json_patch(Some(&existing), &patch, Some(&prev_entry), &BTreeSet::new())
        .expect("merge with failed mcp server carryover");
    let parsed: Value = serde_json::from_slice(&merged.bytes).expect("parse merged json");
    assert_eq!(parsed["mcpServers"]["failed"], failed);
    assert!(
        merged
            .manifest_entry
            .owned_sub_entries
            .as_ref()
            .and_then(|s| s.get("mcpServers"))
            .is_some_and(|servers| servers.contains_key("kept") && servers.contains_key("failed"))
    );
}

#[test]
fn standalone_json_carryover_preserves_failed_entries_and_drops_deleted_siblings() {
    let target = PathBuf::from("/tmp/home/.gemini/config/mcp_config.json");
    let carryover = StandaloneJsonCarryover {
        target_path: target.clone(),
        harness: Harness::Agy,
        container_key: Some("mcpServers".to_owned()),
        failed_entries: BTreeMap::from([("b".to_owned(), "mcp/b.toml".to_owned())]),
    };

    // When disk file does not exist and planned is None, nothing is created.
    let absent = apply_standalone_json_carryover(None, None, &carryover).expect("absent disk");
    assert!(absent.is_none());

    // When sibling `a` was deleted and `b` failed, only `b` is preserved.
    let existing = serde_json::to_vec_pretty(&json!({
        "mcpServers": {
            "a": { "command": "a-cmd" },
            "b": { "command": "b-cmd", "env": { "TOK": "b1" } }
        }
    }))
    .expect("serialize existing");
    let carried = apply_standalone_json_carryover(None, Some(&existing), &carryover)
        .expect("carryover without planned")
        .expect("carried file");
    assert_eq!(carried.permissions, FilePermissions::UserOnly);
    assert_eq!(carried.sources, vec!["mcp/b.toml".to_owned()]);
    let carried_json: Value = serde_json::from_slice(&carried.contents).expect("parse carried");
    assert!(carried_json["mcpServers"].get("a").is_none());
    assert_eq!(carried_json["mcpServers"]["b"]["env"]["TOK"], json!("b1"));

    // When planned contains `a`, `b` is merged in alongside `a`.
    let planned = PlannedFile {
        target_path: target,
        harness: Harness::Agy,
        sources: vec!["mcp/a.toml".to_owned()],
        contents: serde_json::to_vec_pretty(&json!({
            "mcpServers": { "a": { "command": "a-new" } }
        }))
        .expect("serialize planned"),
        approx_tokens: None,
        permissions: FilePermissions::Default,
    };
    let merged = apply_standalone_json_carryover(Some(&planned), Some(&existing), &carryover)
        .expect("merge planned with carryover")
        .expect("merged file");
    assert_eq!(merged.permissions, FilePermissions::UserOnly);
    assert_eq!(
        merged.sources,
        vec!["mcp/a.toml".to_owned(), "mcp/b.toml".to_owned()]
    );
    let merged_json: Value = serde_json::from_slice(&merged.contents).expect("parse merged");
    assert_eq!(merged_json["mcpServers"]["a"]["command"], json!("a-new"));
    assert_eq!(merged_json["mcpServers"]["b"]["env"]["TOK"], json!("b1"));
}

#[test]
fn apply_json_patch_and_stale_clean_preserve_user_key_order_and_floats() {
    let target = PathBuf::from("/tmp/home/.claude.json");
    let existing = concat!(
        "{\n",
        "  \"zebra\": 1,\n",
        "  \"ratio\": 0.12345678901234568,\n",
        "  \"middle\": {\n",
        "    \"z\": 1,\n",
        "    \"a\": 2\n",
        "  },\n",
        "  \"alpha\": \"first\"\n",
        "}\n"
    )
    .as_bytes();

    let patch = PlannedJsonPatch {
        target_path: target.clone(),
        harness: Harness::Claude,
        sources: vec!["mcp/github.toml".to_owned()],
        sections: BTreeMap::from([(
            "mcpServers".to_owned(),
            json!({ "github": { "command": "npx" } }),
        )]),
        permissions: FilePermissions::Default,
        carryover: PatchCarryover::default(),
    };

    let merged = apply_json_patch(Some(existing), &patch, None, &BTreeSet::new())
        .expect("merge patch into existing json");
    let merged_text = std::str::from_utf8(&merged.bytes).expect("utf-8");

    let pos_zebra = merged_text.find("\"zebra\"").expect("zebra key");
    let pos_ratio = merged_text.find("\"ratio\"").expect("ratio key");
    let pos_middle = merged_text.find("\"middle\"").expect("middle key");
    let pos_alpha = merged_text.find("\"alpha\"").expect("alpha key");
    let pos_mcp = merged_text.find("\"mcpServers\"").expect("mcpServers key");
    assert!(pos_zebra < pos_ratio);
    assert!(pos_ratio < pos_middle);
    assert!(pos_middle < pos_alpha);
    assert!(pos_alpha < pos_mcp);

    let pos_nested_z = merged_text.find("\"z\"").expect("nested z");
    let pos_nested_a = merged_text.find("\"a\"").expect("nested a");
    assert!(pos_nested_z < pos_nested_a);
    assert!(merged_text.contains("0.12345678901234568"));

    // Removing a stale owned key from the middle via shift_remove must preserve surrounding order.
    let stale_target = PathBuf::from("/tmp/home/.gemini/config/config.json");
    let seeded_with_owned = concat!(
        "{\n",
        "  \"zebra\": 1,\n",
        "  \"owned\": true,\n",
        "  \"beta\": 2,\n",
        "  \"alpha\": 3\n",
        "}\n"
    )
    .as_bytes();
    let entry = zaino_config::ManifestEntry {
        harness: "agy".to_owned(),
        sources: vec!["settings.toml".to_owned()],
        content_hash: sha256_hex(b"{\"owned\":true}"),
        owned_sections: Some(BTreeMap::from([(
            "owned".to_owned(),
            canonical_json_hash(&json!(true)).expect("hash owned"),
        )])),
        owned_sub_entries: None,
    };
    let cleaned =
        clean_stale_json_sections(&stale_target, seeded_with_owned, &entry, &BTreeSet::new())
            .expect("clean stale key");
    let cleaned_bytes = cleaned.updated_bytes.expect("updated bytes");
    let cleaned_text = std::str::from_utf8(&cleaned_bytes).expect("utf-8");
    let c_zebra = cleaned_text.find("\"zebra\"").expect("zebra");
    let c_beta = cleaned_text.find("\"beta\"").expect("beta");
    let c_alpha = cleaned_text.find("\"alpha\"").expect("alpha");
    assert!(!cleaned_text.contains("\"owned\""));
    assert!(c_zebra < c_beta);
    assert!(c_beta < c_alpha);
}

#[test]
fn debug_implementations_redact_substituted_contents() {
    let target = PathBuf::from("/tmp/home/.claude/settings.json");
    let fixture_val_one = "hidden-payload-alpha";
    let fixture_val_two = "hidden-payload-beta";
    let fixture_val_three = "hidden-payload-gamma";

    let file = PlannedFile {
        target_path: PathBuf::from("/tmp/home/.gemini/config/hooks.json"),
        harness: Harness::Agy,
        sources: vec!["hooks/guard.toml".to_owned()],
        contents: format!("{{\"cmd\":\"{fixture_val_one}\"}}\n").into_bytes(),
        approx_tokens: None,
        permissions: FilePermissions::UserOnly,
    };
    let file_dbg = format!("{file:?}");
    assert!(file_dbg.contains("hooks.json"));
    assert!(file_dbg.contains("contents_len"));
    assert!(!file_dbg.contains(fixture_val_one));

    let patch = PlannedJsonPatch {
        target_path: target.clone(),
        harness: Harness::Claude,
        sources: vec!["settings.toml".to_owned()],
        sections: BTreeMap::from([("env".to_owned(), json!({ "TOK": fixture_val_two }))]),
        permissions: FilePermissions::UserOnly,
        carryover: PatchCarryover::default(),
    };
    let patch_dbg = format!("{patch:?}");
    assert!(patch_dbg.contains("settings.json"));
    assert!(patch_dbg.contains("section_keys"));
    assert!(patch_dbg.contains("env"));
    assert!(!patch_dbg.contains(fixture_val_two));

    let merged = apply_json_patch(None, &patch, None, &BTreeSet::new()).expect("merge");
    let merged_dbg = format!("{merged:?}");
    assert!(merged_dbg.contains("bytes_len"));
    assert!(!merged_dbg.contains(fixture_val_two));

    let cleaned_entry = zaino_config::ManifestEntry {
        harness: "claude".to_owned(),
        sources: vec!["settings.toml".to_owned()],
        content_hash: sha256_hex(b"{}"),
        owned_sections: Some(BTreeMap::from([(
            "env".to_owned(),
            canonical_json_hash(&json!({ "TOK": fixture_val_three })).expect("hash"),
        )])),
        owned_sub_entries: None,
    };
    let disk_with_secret = serde_json::to_vec(&json!({
        "env": { "TOK": fixture_val_three },
        "drifted": fixture_val_three
    }))
    .expect("serialize disk json");
    let cleaned =
        clean_stale_json_sections(&target, &disk_with_secret, &cleaned_entry, &BTreeSet::new())
            .expect("clean stale");
    let cleaned_dbg = format!("{cleaned:?}");
    assert!(cleaned_dbg.contains("updated_bytes_len"));
    assert!(!cleaned_dbg.contains(fixture_val_three));

    let plan = GenerationPlan {
        files: vec![file],
        json_patches: vec![patch],
        ..GenerationPlan::default()
    };
    let plan_dbg = format!("{plan:?}");
    assert!(!plan_dbg.contains(fixture_val_one));
    assert!(!plan_dbg.contains(fixture_val_two));
}

#[test]
fn apply_json_patch_errors_instead_of_silently_dropping_hook_on_malformed_section() {
    let target = PathBuf::from("/tmp/home/.claude/settings.json");
    let existing_handler = json!({ "type": "command", "command": "echo b-1" });
    let existing_handler_hash = canonical_json_hash(&existing_handler).expect("hash handler");

    let mut previous_sub_entries = BTreeMap::new();
    previous_sub_entries
        .entry("hooks".to_owned())
        .or_insert_with(|| {
            BTreeMap::from([(
                "02-b".to_owned(),
                ManifestSubEntry {
                    locator: vec!["PreToolUse".to_owned()],
                    content_hash: existing_handler_hash.clone(),
                    store_path: "hooks/02-b.toml".to_owned(),
                },
            )])
        });

    let prev_entry = zaino_config::ManifestEntry {
        harness: "claude".to_owned(),
        sources: vec!["hooks/02-b.toml".to_owned()],
        content_hash: sha256_hex(b"{}"),
        owned_sections: Some(BTreeMap::from([("hooks".to_owned(), sha256_hex(b"{}"))])),
        owned_sub_entries: Some(previous_sub_entries),
    };

    let existing_bytes = serde_json::to_vec(&json!({
        "hooks": {
            "PreToolUse": [{ "hooks": [existing_handler] }]
        }
    }))
    .expect("serialize existing settings");

    let mut carryover = PatchCarryover::default();
    carryover.sections.insert(
        "hooks".to_owned(),
        SectionCarryover::HarnessSubEntries {
            entries: BTreeMap::from([("02-b".to_owned(), "hooks/02-b.toml".to_owned())]),
        },
    );

    let malformed_patch = PlannedJsonPatch {
        target_path: target,
        harness: Harness::Claude,
        sources: vec![],
        sections: BTreeMap::from([("hooks".to_owned(), json!({ "PreToolUse": "not-an-array" }))]),
        permissions: FilePermissions::Default,
        carryover,
    };

    let err = apply_json_patch(
        Some(&existing_bytes),
        &malformed_patch,
        Some(&prev_entry),
        &BTreeSet::new(),
    )
    .expect_err("malformed hooks event section must error");
    assert!(matches!(
        err,
        JsonMergeError::MalformedSection {
            ref section,
            expected: "array",
            ..
        } if section == "hooks.PreToolUse"
    ));
}
