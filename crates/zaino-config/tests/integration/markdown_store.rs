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

#[test]
fn invalid_native_name_is_rejected_with_file_path() {
    let tmp = TempDir::new().expect("tempdir");
    for (idx, bad) in [
        "../x", "a/b", "a\\b", ".", "..", "", "  ", "C:", "a:b", "con", "name.", "COM1", "LPT9",
        "name ",
    ]
    .iter()
    .enumerate()
    {
        let root = StoreRoot::new(tmp.path().join(format!("rule-{idx}")));
        init_store(&root).expect("init store");
        fs::write(
            root.as_path().join("rules").join("bad-rule.md"),
            format!("---\nnative_name: \"{bad}\"\n---\n\n# Bad\n"),
        )
        .expect("write rule");

        let err = load_markdown_store(&root).expect_err("invalid rule native_name must fail");
        let msg = err.to_string();
        assert!(
            msg.contains("rules/bad-rule.md") && msg.contains("native_name"),
            "error for `{bad}` must name the file and key: {msg}"
        );

        let skill_root = StoreRoot::new(tmp.path().join(format!("skill-{idx}")));
        init_store(&skill_root).expect("init skill store");
        let skill_dir = skill_root.as_path().join("skills").join("bad-skill");
        fs::create_dir_all(&skill_dir).expect("mkdir skill");
        fs::write(
            skill_dir.join("SKILL.md"),
            format!("---\nnative_name: \"{bad}\"\n---\n\n# Bad Skill\n"),
        )
        .expect("write SKILL.md");

        let err =
            load_markdown_store(&skill_root).expect_err("invalid skill native_name must fail");
        let msg = err.to_string();
        assert!(
            msg.contains("skills/bad-skill/SKILL.md") && msg.contains("native_name"),
            "skill error for `{bad}` must name the file and key: {msg}"
        );
    }
}

#[test]
fn native_name_rejects_shell_and_glob_characters() {
    let tmp = TempDir::new().expect("tempdir");
    for (idx, bad) in ["<", ">", "\"", "|", "?", "*"].iter().enumerate() {
        let root = StoreRoot::new(tmp.path().join(format!("char-rule-{idx}")));
        init_store(&root).expect("init store");
        fs::write(
            root.as_path().join("rules").join("bad-rule.md"),
            format!("---\nnative_name: '{bad}'\n---\n\n# Bad\n"),
        )
        .expect("write rule");

        let err = load_markdown_store(&root).expect_err("forbidden native_name must fail");
        let msg = err.to_string();
        assert!(
            msg.contains("rules/bad-rule.md") && msg.contains("native_name"),
            "error for `{bad}` must name the file and key: {msg}"
        );
    }
}

#[test]
fn native_name_accepts_com0_but_rejects_other_windows_ports() {
    let tmp = TempDir::new().expect("tempdir");
    let accepted = StoreRoot::new(tmp.path().join("com0"));
    init_store(&accepted).expect("init accepted store");
    fs::write(
        accepted.as_path().join("rules").join("com0.md"),
        "---\nnative_name: COM0\n---\n\n# COM0\n",
    )
    .expect("write COM0 rule");
    let store = load_markdown_store(&accepted).expect("COM0 is not a reserved port name");
    assert_eq!(store.rules[0].native_name.as_deref(), Some("COM0"));

    for (idx, bad) in ["COM1", "LPT9"].iter().enumerate() {
        let root = StoreRoot::new(tmp.path().join(format!("port-{idx}")));
        init_store(&root).expect("init store");
        fs::write(
            root.as_path().join("rules").join("bad-rule.md"),
            format!("---\nnative_name: {bad}\n---\n\n# Bad\n"),
        )
        .expect("write rule");
        let err = load_markdown_store(&root).expect_err("reserved port name must fail");
        assert!(
            err.to_string().contains("native_name"),
            "error for `{bad}` must mention native_name: {err}"
        );
    }
}

const TEST_TARGETS: [(&str, zaino_config::NativeSkills); 2] = [
    ("claude", zaino_config::NativeSkills::All),
    ("agy", zaino_config::NativeSkills::ImplicitOnly),
];

#[test]
fn disjoint_roles_still_collide_for_the_same_native_path() {
    let tmp = TempDir::new().expect("tempdir");
    let root = StoreRoot::new(tmp.path().join("role-collision")).with_native_targets(TEST_TARGETS);
    init_store(&root).expect("init store");
    fs::write(
        root.as_path().join("rules").join("per-role-a.md"),
        "---\nharnesses: [agy]\nroles: [ops]\nnative_name: per-role\n---\n\n# Ops\n",
    )
    .expect("write ops rule");
    fs::write(
        root.as_path().join("rules").join("per-role-b.md"),
        "---\nharnesses: [agy]\nroles: [dev]\nnative_name: per-role\n---\n\n# Dev\n",
    )
    .expect("write dev rule");

    let err = load_markdown_store(&root)
        .expect_err("Phase 1 generate ignores roles, so disjoint roles must still collide");
    assert!(
        matches!(err, StoreLoadError::NativePathCollision { .. }),
        "disjoint roles must not exempt a native path collision: {err}"
    );
}

#[test]
fn native_name_collision_for_same_harness_is_rejected_with_both_files() {
    let tmp = TempDir::new().expect("tempdir");

    // 1. Colliding rules: shared rule + agy variant with native_name targeting the same path.
    let rule_root =
        StoreRoot::new(tmp.path().join("rule-collision")).with_native_targets(TEST_TARGETS);
    init_store(&rule_root).expect("init rule store");
    fs::write(
        rule_root.as_path().join("rules").join("coding-style.md"),
        "---\n---\n\n# Shared\n",
    )
    .expect("write shared rule");
    fs::write(
        rule_root
            .as_path()
            .join("rules")
            .join("coding-style-agy.md"),
        "---\nharnesses: [agy]\nnative_name: coding-style\n---\n\n# Agy\n",
    )
    .expect("write agy rule");

    let err = load_markdown_store(&rule_root).expect_err("colliding rules must fail");
    let msg = err.to_string();
    assert!(
        msg.contains("rules/coding-style.md")
            && msg.contains("rules/coding-style-agy.md")
            && msg.contains("for agy"),
        "rule collision error must name both files and harness: {msg}"
    );

    // 2. Colliding skills: shared skill + agy variant with native_name targeting the same dir.
    let skill_root =
        StoreRoot::new(tmp.path().join("skill-collision")).with_native_targets(TEST_TARGETS);
    init_store(&skill_root).expect("init skill store");
    for (dir_name, fm) in [
        ("paseo-advisor", "---\n---\n"),
        (
            "paseo-advisor-agy",
            "---\nharnesses: [agy]\nnative_name: paseo-advisor\n---\n",
        ),
    ] {
        let dir = skill_root.as_path().join("skills").join(dir_name);
        fs::create_dir_all(&dir).expect("mkdir skill");
        fs::write(dir.join("SKILL.md"), format!("{fm}\n# Skill\n")).expect("write SKILL.md");
    }

    let err = load_markdown_store(&skill_root).expect_err("colliding skills must fail");
    let msg = err.to_string();
    assert!(
        msg.contains("skills/paseo-advisor/SKILL.md")
            && msg.contains("skills/paseo-advisor-agy/SKILL.md")
            && msg.contains("for agy"),
        "skill collision error must name both files and harness: {msg}"
    );

    // 3. A plain harness-tagged rule colliding with an agy variant says `for agy`.
    let tagged_root =
        StoreRoot::new(tmp.path().join("tagged-collision")).with_native_targets(TEST_TARGETS);
    init_store(&tagged_root).expect("init tagged store");
    fs::write(
        tagged_root.as_path().join("rules").join("coding-style.md"),
        "---\nharnesses: [agy]\n---\n\n# Tags\n",
    )
    .expect("write tagged rule");
    fs::write(
        tagged_root
            .as_path()
            .join("rules")
            .join("coding-style-agy.md"),
        "---\nharnesses: [agy]\nnative_name: coding-style\n---\n\n# Variant\n",
    )
    .expect("write variant rule");
    let err = load_markdown_store(&tagged_root).expect_err("tagged collision must fail");
    let msg = err.to_string();
    assert!(
        msg.contains("rules/coding-style.md")
            && msg.contains("rules/coding-style-agy.md")
            && msg.contains("for agy"),
        "tagged collision error must name both files and harness: {msg}"
    );

    // 4. Native path comparison is case-insensitive (Windows/macOS file systems).
    let case_root =
        StoreRoot::new(tmp.path().join("case-collision")).with_native_targets(TEST_TARGETS);
    init_store(&case_root).expect("init case store");
    fs::write(
        case_root.as_path().join("rules").join("coding-style.md"),
        "---\nharnesses: [agy]\n---\n\n# Lower\n",
    )
    .expect("write lower rule");
    fs::write(
        case_root
            .as_path()
            .join("rules")
            .join("coding-style-agy.md"),
        "---\nharnesses: [agy]\nnative_name: Coding-Style\n---\n\n# Upper\n",
    )
    .expect("write upper rule");
    let err = load_markdown_store(&case_root).expect_err("case collision must fail");
    let msg = err.to_string();
    assert!(
        msg.contains("rules/coding-style.md")
            && msg.contains("rules/coding-style-agy.md")
            && msg.contains("for agy"),
        "case collision error must name both files and harness: {msg}"
    );

    // 5. Disjoint harnesses or disjoint machines do not collide.
    let ok_root = StoreRoot::new(tmp.path().join("disjoint-ok")).with_native_targets(TEST_TARGETS);
    init_store(&ok_root).expect("init ok store");
    fs::write(
        ok_root.as_path().join("rules").join("coding-style.md"),
        "---\nharnesses: [claude]\n---\n\n# Claude\n",
    )
    .expect("write claude rule");
    fs::write(
        ok_root.as_path().join("rules").join("coding-style-agy.md"),
        "---\nharnesses: [agy]\nnative_name: coding-style\n---\n\n# Agy\n",
    )
    .expect("write agy rule");
    fs::write(
        ok_root.as_path().join("rules").join("per-machine-a.md"),
        "---\nharnesses: [agy]\nmachines: [mac]\nnative_name: per-machine\n---\n\n# Mac\n",
    )
    .expect("write mac rule");
    fs::write(
        ok_root.as_path().join("rules").join("per-machine-b.md"),
        "---\nharnesses: [agy]\nmachines: [vps]\nnative_name: per-machine\n---\n\n# Vps\n",
    )
    .expect("write vps rule");
    for (dir_name, fm) in [
        (
            "paseo-advisor",
            "---\nname: paseo-advisor\nharnesses: [claude]\n---\n",
        ),
        (
            "paseo-advisor-agy",
            "---\nname: paseo-advisor\nharnesses: [agy]\nnative_name: paseo-advisor\n---\n",
        ),
    ] {
        let dir = ok_root.as_path().join("skills").join(dir_name);
        fs::create_dir_all(&dir).expect("mkdir skill");
        fs::write(dir.join("SKILL.md"), format!("{fm}\n# Skill\n")).expect("write SKILL.md");
    }

    let store = load_markdown_store(&ok_root).expect("disjoint harnesses/machines must succeed");
    assert_eq!(store.rules.len(), 4);
    assert_eq!(store.skills.len(), 2);
    let agy_rule = store
        .rules
        .iter()
        .find(|r| r.file_name == "coding-style-agy.md")
        .expect("agy rule");
    assert_eq!(agy_rule.native_name.as_deref(), Some("coding-style"));
    assert_eq!(agy_rule.native_file_name(), "coding-style.md");
}
