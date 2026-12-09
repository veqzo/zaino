use std::fs;

use tempfile::TempDir;
use zaino_config::{ManifestEntry, StateManifest, sha256_hex};

use super::{daemon_cmd, stderr_text, stdout_text, write_store_file};

#[test]
fn state_manifest_tracks_hashes_outside_store_and_cleans_only_stale_zaino_files() {
    let tmp = TempDir::new().expect("create temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success());

    let store = tmp.path().join(".zaino");
    write_store_file(&store, "rules/keep.md", b"# Keep\n").expect("write keep rule");
    write_store_file(&store, "rules/remove-me.md", b"# Remove\n").expect("write removable rule");
    write_store_file(
        &store,
        "skills/stale-skill/SKILL.md",
        b"---\nname: stale-skill\n---\n\n# Stale Skill\n",
    )
    .expect("write stale skill");
    write_store_file(
        &store,
        "skills/stale-skill/references/note.txt",
        b"reference\n",
    )
    .expect("write stale supporting file");

    // Pre-existing unmanaged files that Zaino did not generate must never be deleted.
    let unmanaged_rule = tmp
        .path()
        .join(".claude")
        .join("rules")
        .join("unmanaged.md");
    fs::create_dir_all(unmanaged_rule.parent().expect("parent")).expect("create unmanaged dir");
    fs::write(&unmanaged_rule, "# Hand-written rule\n").expect("write unmanaged rule");

    let unmanaged_in_skill = tmp
        .path()
        .join(".claude")
        .join("skills")
        .join("stale-skill")
        .join("local-notes.txt");
    fs::create_dir_all(unmanaged_in_skill.parent().expect("parent")).expect("create skill dir");
    fs::write(&unmanaged_in_skill, "keep my local note\n")
        .expect("write unmanaged file in skill dir");

    let first = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run first generate");
    assert!(first.status.success(), "{}", stderr_text(&first));

    let manifest_path = tmp.path().join("data").join("state-manifest.json");
    assert!(manifest_path.exists());
    assert!(!store.join("state-manifest.json").exists());

    let claude_keep = tmp.path().join(".claude").join("rules").join("keep.md");
    let first_manifest = StateManifest::from_json_str(
        &fs::read_to_string(&manifest_path).expect("read first manifest"),
    )
    .expect("parse first manifest");
    assert_eq!(
        first_manifest
            .entries
            .get(&claude_keep)
            .map(|entry| entry.content_hash.as_str()),
        Some(sha256_hex(&fs::read(&claude_keep).expect("read keep.md")).as_str())
    );
    assert!(!first_manifest.entries.contains_key(&unmanaged_rule));

    // Delete Store entries and re-run generate.
    fs::remove_file(store.join("rules").join("remove-me.md")).expect("remove rule from store");
    fs::remove_dir_all(store.join("skills").join("stale-skill")).expect("remove skill from store");

    let second = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run second generate");
    assert!(second.status.success(), "{}", stderr_text(&second));
    assert!(stdout_text(&second).contains("removed"));

    // Stale Zaino files deleted, along with now-empty agy skill dir.
    assert!(
        !tmp.path()
            .join(".claude")
            .join("rules")
            .join("remove-me.md")
            .exists()
    );
    assert!(
        !tmp.path()
            .join(".gemini")
            .join("config")
            .join("rules")
            .join("remove-me.md")
            .exists()
    );
    assert!(
        !tmp.path()
            .join(".gemini")
            .join("config")
            .join("skills")
            .join("stale-skill")
            .exists()
    );
    assert!(
        !tmp.path()
            .join(".claude")
            .join("skills")
            .join("stale-skill")
            .join("SKILL.md")
            .exists()
    );

    // Unmanaged files (and non-empty parent dirs containing them) remain intact.
    assert_eq!(
        fs::read_to_string(&unmanaged_rule).expect("unmanaged rule preserved"),
        "# Hand-written rule\n"
    );
    assert_eq!(
        fs::read_to_string(&unmanaged_in_skill).expect("unmanaged skill note preserved"),
        "keep my local note\n"
    );
    assert!(claude_keep.exists());

    let second_manifest = StateManifest::from_json_str(
        &fs::read_to_string(&manifest_path).expect("read second manifest"),
    )
    .expect("parse second manifest");
    assert!(
        !second_manifest.entries.contains_key(
            &tmp.path()
                .join(".claude")
                .join("rules")
                .join("remove-me.md")
        )
    );
}

#[test]
fn drifted_stale_file_is_preserved_kept_in_manifest_and_reported() {
    let tmp = TempDir::new().expect("create temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_store_file(&store, "rules/drift-me.md", b"# Drift Me\n").expect("write drift-me");
    write_store_file(&store, "rules/clean-remove.md", b"# Clean Remove\n")
        .expect("write clean-remove");

    let first = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run first generate");
    assert!(first.status.success(), "{}", stderr_text(&first));

    let manifest_path = tmp.path().join("data").join("state-manifest.json");
    let first_manifest = StateManifest::from_json_str(
        &fs::read_to_string(&manifest_path).expect("read first manifest"),
    )
    .expect("parse first manifest");

    let claude_drift = tmp.path().join(".claude").join("rules").join("drift-me.md");
    let agy_drift = tmp
        .path()
        .join(".gemini")
        .join("config")
        .join("rules")
        .join("drift-me.md");
    let claude_clean = tmp
        .path()
        .join(".claude")
        .join("rules")
        .join("clean-remove.md");
    let agy_clean = tmp
        .path()
        .join(".gemini")
        .join("config")
        .join("rules")
        .join("clean-remove.md");

    let original_hash = first_manifest
        .entries
        .get(&claude_drift)
        .expect("original drift-me manifest entry")
        .content_hash
        .clone();

    fs::write(&claude_drift, "# Hand-edited locally\n").expect("hand-edit generated file");

    fs::remove_file(store.join("rules").join("drift-me.md")).expect("delete drift-me from store");
    fs::remove_file(store.join("rules").join("clean-remove.md"))
        .expect("delete clean-remove from store");

    let second = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run second generate");
    assert!(second.status.success(), "{}", stderr_text(&second));

    let second_out = stdout_text(&second);
    let drift_path_str = claude_drift.display().to_string();
    assert!(second_out.contains("drifted"), "stdout: {second_out}");
    assert!(
        second_out.contains(&drift_path_str),
        "stdout missing drifted path `{drift_path_str}`: {second_out}"
    );

    assert_eq!(
        fs::read_to_string(&claude_drift).expect("read preserved drifted file"),
        "# Hand-edited locally\n"
    );
    assert!(!agy_drift.exists());
    assert!(!claude_clean.exists());
    assert!(!agy_clean.exists());

    let second_manifest = StateManifest::from_json_str(
        &fs::read_to_string(&manifest_path).expect("read second manifest"),
    )
    .expect("parse second manifest");
    assert_eq!(
        second_manifest
            .entries
            .get(&claude_drift)
            .map(|entry| entry.content_hash.as_str()),
        Some(original_hash.as_str())
    );
    assert!(!second_manifest.entries.contains_key(&agy_drift));
    assert!(!second_manifest.entries.contains_key(&claude_clean));
    assert!(!second_manifest.entries.contains_key(&agy_clean));

    let third = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run third generate");
    assert!(third.status.success(), "{}", stderr_text(&third));
    let third_out = stdout_text(&third);
    assert!(third_out.contains(&drift_path_str), "stdout: {third_out}");
    assert_eq!(
        fs::read_to_string(&claude_drift).expect("read drifted file on third generate"),
        "# Hand-edited locally\n"
    );
    let third_manifest = StateManifest::from_json_str(
        &fs::read_to_string(&manifest_path).expect("read third manifest"),
    )
    .expect("parse third manifest");
    assert_eq!(
        third_manifest
            .entries
            .get(&claude_drift)
            .map(|entry| entry.content_hash.as_str()),
        Some(original_hash.as_str())
    );
}

#[test]
fn stale_manifest_entry_outside_native_roots_errors_without_deleting_file() {
    let tmp = TempDir::new().expect("create temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_store_file(&store, "rules/keep.md", b"# Keep\n").expect("write keep rule");

    let first = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run first generate");
    assert!(first.status.success(), "{}", stderr_text(&first));

    let outside = tmp.path().join("outside-secret.txt");
    fs::write(&outside, "do not delete\n").expect("write outside file");
    let traversal = tmp.path().join("traversal-target.txt");
    fs::write(&traversal, "do not traverse\n").expect("write traversal target");

    let manifest_path = tmp.path().join("data").join("state-manifest.json");
    let base_manifest =
        StateManifest::from_json_str(&fs::read_to_string(&manifest_path).expect("read manifest"))
            .expect("parse manifest");

    let mut outside_manifest = base_manifest.clone();
    outside_manifest.entries.insert(
        outside.clone(),
        ManifestEntry {
            harness: "claude".to_owned(),
            sources: vec!["rules/forged.md".to_owned()],
            content_hash: sha256_hex(b"do not delete\n"),
            owned_sections: None,
            owned_sub_entries: None,
        },
    );
    fs::write(
        &manifest_path,
        outside_manifest
            .to_json_string()
            .expect("serialize forged manifest"),
    )
    .expect("write forged manifest");

    let outside_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate with outside manifest path");
    assert!(!outside_out.status.success());
    let outside_err = stderr_text(&outside_out);
    assert!(
        outside_err.contains("outside-secret.txt"),
        "stderr missing offending path: {outside_err}"
    );
    assert_eq!(
        fs::read_to_string(&outside).expect("outside file preserved"),
        "do not delete\n"
    );

    let mut traversal_manifest = base_manifest;
    let traversal_entry = tmp
        .path()
        .join(".claude")
        .join("..")
        .join("traversal-target.txt");
    traversal_manifest.entries.insert(
        traversal_entry,
        ManifestEntry {
            harness: "claude".to_owned(),
            sources: vec!["rules/traversal.md".to_owned()],
            content_hash: sha256_hex(b"do not traverse\n"),
            owned_sections: None,
            owned_sub_entries: None,
        },
    );
    fs::write(
        &manifest_path,
        traversal_manifest
            .to_json_string()
            .expect("serialize traversal manifest"),
    )
    .expect("write traversal manifest");

    let traversal_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate with traversal manifest path");
    assert!(!traversal_out.status.success());
    let traversal_err = stderr_text(&traversal_out);
    assert!(
        traversal_err.contains("traversal-target.txt"),
        "stderr missing traversal path: {traversal_err}"
    );
    assert_eq!(
        fs::read_to_string(&traversal).expect("traversal target preserved"),
        "do not traverse\n"
    );
}

#[test]
fn legacy_v1_manifest_upgrades_as_fresh_while_future_version_fails() {
    let tmp = TempDir::new().expect("create temp dir");
    let init_out = daemon_cmd(&tmp)
        .args(["init", "--machine", "workstation"])
        .output()
        .expect("run init");
    assert!(init_out.status.success(), "{}", stderr_text(&init_out));

    let store = tmp.path().join(".zaino");
    write_store_file(&store, "rules/fresh.md", b"# Fresh\n").expect("write rule");

    let data_dir = tmp.path().join("data");
    fs::create_dir_all(&data_dir).expect("mkdir data");
    let manifest_path = data_dir.join("state-manifest.json");
    fs::write(
        &manifest_path,
        r#"{
  "version": 1,
  "machine": "workstation",
  "entries": {
    "/tmp/old.md": {
      "harness": "claude",
      "sources": ["rules/old.md"],
      "content_hash": "deadbeef",
      "claude_hooks": {}
    }
  }
}
"#,
    )
    .expect("write legacy v1 manifest");

    let upgrade_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate on v1 manifest");
    assert!(
        upgrade_out.status.success(),
        "{}",
        stderr_text(&upgrade_out)
    );
    let upgraded =
        StateManifest::from_json_str(&fs::read_to_string(&manifest_path).expect("read upgraded"))
            .expect("parse upgraded manifest");
    assert_eq!(upgraded.version, zaino_config::STATE_MANIFEST_VERSION);
    assert!(
        upgraded
            .entries
            .contains_key(&tmp.path().join(".claude").join("rules").join("fresh.md"))
    );

    let future_json = fs::read_to_string(&manifest_path)
        .expect("read manifest")
        .replacen(
            &format!("\"version\": {}", zaino_config::STATE_MANIFEST_VERSION),
            "\"version\": 99",
            1,
        );
    fs::write(&manifest_path, future_json).expect("write v99 manifest");
    let future_out = daemon_cmd(&tmp)
        .arg("generate")
        .output()
        .expect("run generate on v99 manifest");
    assert!(
        !future_out.status.success(),
        "future manifest version must fail"
    );
    assert!(stderr_text(&future_out).contains("99"));
}
