use std::fs;
use std::path::PathBuf;

use tempfile::TempDir;
use zaino_config::{StoreLoadError, StoreRoot, init_store, load_markdown_store};

#[test]
fn loads_sorted_markdown_store_entries_and_binary_skill_files() {
    let tmp = TempDir::new().expect("create temp dir");
    let root = StoreRoot::new(tmp.path().join(".zaino"));
    init_store(&root).expect("init store");

    fs::write(
        root.as_path().join("rules").join("02-rust.md"),
        "---\npaths:\n  - \"**/*.rs\"\ndescription: Rust rules\n---\n\n# Rust\n",
    )
    .expect("write 02-rust.md");
    fs::write(
        root.as_path().join("rules").join("01-core.md"),
        "---\nroot: true\n---\n\n# Core\n",
    )
    .expect("write 01-core.md");
    fs::write(root.as_path().join("rules").join("notes.txt"), "ignored")
        .expect("write non-md file");

    let skill_dir = root.as_path().join("skills").join("tdd");
    fs::create_dir_all(skill_dir.join("references")).expect("create skill references dir");
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: tdd\ndisable-model-invocation: true\n---\n\n# TDD\n",
    )
    .expect("write SKILL.md");
    fs::write(skill_dir.join("LICENSE"), "Apache-2.0\n").expect("write LICENSE");
    let raw_bytes = vec![0_u8, 159, 146, 150, 255];
    fs::write(skill_dir.join("references").join("bin.dat"), &raw_bytes)
        .expect("write binary supporting file");

    fs::write(
        root.as_path().join("commands").join("review.md"),
        "---\nharnesses: [claude]\n---\n\nReview changes.\n",
    )
    .expect("write command");
    fs::write(
        root.as_path().join("agents").join("explorer.md"),
        "# Explorer\n\nInspect files.\n",
    )
    .expect("write agent");

    let loaded = load_markdown_store(&root).expect("load markdown store");
    assert_eq!(loaded.rules.len(), 2);
    assert_eq!(loaded.rules[0].file_name, "01-core.md");
    assert!(loaded.rules[0].is_root);
    assert_eq!(loaded.rules[1].file_name, "02-rust.md");
    assert!(!loaded.rules[1].is_root);
    assert_eq!(
        loaded.rules[1].paths.as_deref(),
        Some(&["**/*.rs".to_owned()][..])
    );
    assert_eq!(loaded.rules[1].description.as_deref(), Some("Rust rules"));

    assert_eq!(loaded.skills.len(), 1);
    assert_eq!(loaded.skills[0].name, "tdd");
    assert!(loaded.skills[0].disable_model_invocation);
    assert_eq!(loaded.skills[0].supporting_files.len(), 2);
    assert_eq!(
        loaded.skills[0].supporting_files[0].relative_path,
        PathBuf::from("LICENSE")
    );
    assert_eq!(
        loaded.skills[0].supporting_files[1].relative_path,
        PathBuf::from("references").join("bin.dat")
    );
    assert_eq!(loaded.skills[0].supporting_files[1].bytes, raw_bytes);
    assert_eq!(
        loaded.skills[0].supporting_files[1].store_path,
        "skills/tdd/references/bin.dat"
    );

    assert_eq!(loaded.commands.len(), 1);
    assert_eq!(loaded.commands[0].file_name, "review.md");
    assert_eq!(loaded.agents.len(), 1);
    assert_eq!(loaded.agents[0].file_name, "explorer.md");
}

#[test]
fn missing_store_fails_while_missing_optional_subdirs_load_empty() {
    let tmp = TempDir::new().expect("create temp dir");
    let missing = StoreRoot::new(tmp.path().join("nonexistent"));
    assert!(matches!(
        load_markdown_store(&missing),
        Err(StoreLoadError::MissingStore { .. })
    ));

    let sparse = StoreRoot::new(tmp.path().join("sparse-store"));
    fs::create_dir_all(sparse.as_path()).expect("create bare store root");
    let loaded = load_markdown_store(&sparse).expect("load sparse store");
    assert!(loaded.rules.is_empty());
    assert!(loaded.skills.is_empty());
    assert!(loaded.commands.is_empty());
    assert!(loaded.agents.is_empty());
}

#[test]
fn skill_directory_without_skill_md_fails_loudly() {
    let tmp = TempDir::new().expect("create temp dir");
    let root = StoreRoot::new(tmp.path().join(".zaino"));
    fs::create_dir_all(root.as_path().join("skills").join("broken")).expect("create broken skill");

    let err = load_markdown_store(&root).expect_err("missing SKILL.md must fail");
    assert!(matches!(
        err,
        StoreLoadError::MissingSkillFile { ref store_path } if store_path == "skills/broken/SKILL.md"
    ));
}
