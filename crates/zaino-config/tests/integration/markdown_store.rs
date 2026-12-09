use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;
use zaino_config::{MarkdownStore, StoreLoadError, StoreRoot, init_store, load_markdown_store};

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
    assert_eq!(loaded, MarkdownStore::default());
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

fn try_symlink_file(original: &Path, link: &Path) -> std::io::Result<bool> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(original, link)?;
        Ok(true)
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_file(original, link) {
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

fn try_symlink_dir(original: &Path, link: &Path) -> std::io::Result<bool> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(original, link)?;
        Ok(true)
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_dir(original, link) {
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
fn rejects_file_and_loop_symlinks_inside_markdown_store() {
    let tmp = TempDir::new().expect("create temp dir");
    let outside = tmp.path().join("outside-secret.key");
    fs::write(&outside, "SECRET\n").expect("write outside secret");

    // 1. Symlinked supporting file inside skills/x/
    let root1 = StoreRoot::new(tmp.path().join("store-skill-file"));
    init_store(&root1).expect("init store1");
    let skill_dir = root1.as_path().join("skills").join("x");
    fs::create_dir_all(&skill_dir).expect("mkdir skill");
    fs::write(skill_dir.join("SKILL.md"), "# X\n").expect("write SKILL.md");
    let link_file = skill_dir.join("k");
    if !try_symlink_file(&outside, &link_file).expect("create supporting file symlink") {
        return;
    }
    let err = load_markdown_store(&root1).expect_err("supporting file symlink must fail");
    assert!(matches!(
        err,
        StoreLoadError::SymlinkNotAllowed { ref path } if path == &link_file
    ));

    // 2. Directory symlink loop inside skills/x/loop -> ..
    let root2 = StoreRoot::new(tmp.path().join("store-skill-loop"));
    init_store(&root2).expect("init store2");
    let loop_skill = root2.as_path().join("skills").join("x");
    fs::create_dir_all(&loop_skill).expect("mkdir loop skill");
    fs::write(loop_skill.join("SKILL.md"), "# X\n").expect("write SKILL.md");
    let loop_link = loop_skill.join("loop");
    if !try_symlink_dir(Path::new(".."), &loop_link).expect("create directory loop symlink") {
        return;
    }
    let loop_err = load_markdown_store(&root2).expect_err("directory symlink loop must fail");
    assert!(matches!(
        loop_err,
        StoreLoadError::SymlinkNotAllowed { ref path } if path == &loop_link
    ));

    // 3. Symlinked SKILL.md and symlinked rule file.
    let root3 = StoreRoot::new(tmp.path().join("store-skill-md"));
    init_store(&root3).expect("init store3");
    let sym_skill = root3.as_path().join("skills").join("sym");
    fs::create_dir_all(&sym_skill).expect("mkdir sym skill");
    let skill_md_link = sym_skill.join("SKILL.md");
    if !try_symlink_file(&outside, &skill_md_link).expect("create SKILL.md symlink") {
        return;
    }
    let skill_md_err = load_markdown_store(&root3).expect_err("symlinked SKILL.md must fail");
    assert!(matches!(
        skill_md_err,
        StoreLoadError::SymlinkNotAllowed { ref path } if path == &skill_md_link
    ));

    let root4 = StoreRoot::new(tmp.path().join("store-rule-link"));
    init_store(&root4).expect("init store4");
    let rule_link = root4.as_path().join("rules").join("leak.md");
    if !try_symlink_file(&outside, &rule_link).expect("create rule symlink") {
        return;
    }
    let rule_err = load_markdown_store(&root4).expect_err("symlinked rule must fail");
    assert!(matches!(
        rule_err,
        StoreLoadError::SymlinkNotAllowed { ref path } if path == &rule_link
    ));
}
