use super::{
    ImportReport, MAX_STORE_FILE_BYTES, PreviewBeforeState, changed_paths_from,
    import_preview_fingerprint, preview_before_state, preview_import, promote_import_preview,
    read_import_source, reanchor_preview_error,
};
use crate::{DaemonPaths, PathOverrides};
use zaino_harness::{FilePermissions, NativeTargetKind, classify_native_path};

#[test]
fn preview_promotion_commits_previewed_bytes_after_source_change() -> anyhow::Result<()> {
    let tmp = tempfile::TempDir::new()?;
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home)?;
    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home.clone()),
        store_dir: Some(tmp.path().join("store")),
        config_dir: Some(tmp.path().join("config")),
        data_dir: Some(tmp.path().join("data")),
        ..PathOverrides::default()
    })?;
    zaino_config::init_store(paths.store_root())?;
    let store = paths.store_root().as_path();
    let untouched = store.join("mcp/keep.toml");
    std::fs::write(&untouched, "command = \"keep\"\n")?;

    let source = home.join(".claude.json");
    std::fs::write(
        &source,
        r#"{"mcpServers":{"from-preview":{"command":"preview-bin"}}}"#,
    )?;
    let canonical_home = std::fs::canonicalize(paths.home_dir())?;
    let native_paths = paths.native_override_paths();
    let source = std::fs::canonicalize(&source)?;
    let classified = classify_native_path(&canonical_home, &native_paths, &source);
    assert!(matches!(
        classified,
        Some(NativeTargetKind::ClaudeMcpConfig)
    ));
    let source_bytes = read_import_source(&source).map_err(|err| anyhow::anyhow!(err.message))?;
    let preview = preview_import(
        &paths,
        &source,
        source_bytes,
        classified.as_ref(),
        None,
        true,
    )
    .map_err(|err| anyhow::anyhow!(err.message))?;

    std::fs::write(
        &source,
        r#"{"mcpServers":{"from-commit":{"command":"commit-bin"}}}"#,
    )?;
    promote_import_preview(
        &paths,
        &preview.paths,
        &preview.report,
        &source,
        &preview.source_bytes,
        None,
    )
    .map_err(|err| anyhow::anyhow!(err.error.message))?;

    assert!(store.join("mcp/from-preview.toml").is_file());
    assert!(!store.join("mcp/from-commit.toml").exists());
    assert_eq!(std::fs::read_to_string(&untouched)?, "command = \"keep\"\n");
    Ok(())
}

#[test]
fn import_source_rejects_files_over_max_store_file_bytes() -> anyhow::Result<()> {
    let tmp = tempfile::TempDir::new()?;
    let source = tmp.path().join("oversized.sh");
    let oversized = usize::try_from(MAX_STORE_FILE_BYTES + 1)?;
    std::fs::write(&source, vec![b'A'; oversized])?;
    let source = std::fs::canonicalize(&source)?;
    let error = read_import_source(&source)
        .err()
        .ok_or_else(|| anyhow::anyhow!("oversized source must be rejected"))?;
    assert!(
        error.message.contains("exceeds maximum size"),
        "error: {}",
        error.message
    );
    Ok(())
}

#[test]
fn oversized_existing_store_file_has_a_distinct_preview_state() -> anyhow::Result<()> {
    let tmp = tempfile::TempDir::new()?;
    let target = tmp.path().join("mcp/demo.toml");
    std::fs::create_dir_all(target.parent().expect("target parent"))?;
    let oversized = usize::try_from(MAX_STORE_FILE_BYTES + 1)?;
    std::fs::write(&target, vec![b'A'; oversized])?;
    let meta = std::fs::metadata(&target)?;
    let existing = crate::import::read_bounded_bytes(&target, MAX_STORE_FILE_BYTES)?;
    assert!(
        existing.is_none(),
        "fixture must exceed the Store file bound"
    );

    let oversized_state = preview_before_state(meta.len(), existing.as_deref());
    assert_eq!(
        oversized_state,
        PreviewBeforeState::Oversized { len: meta.len() }
    );
    assert_ne!(oversized_state, PreviewBeforeState::Missing);

    let source = tmp.path().join(".claude.json");
    let written = zaino_config::sha256_hex(b"new-demo");
    let missing_changes = std::collections::BTreeMap::from([(
        "mcp/demo.toml".to_owned(),
        (PreviewBeforeState::Missing, Some(written.clone())),
    )]);
    let oversized_changes = std::collections::BTreeMap::from([(
        "mcp/demo.toml".to_owned(),
        (oversized_state, Some(written)),
    )]);
    let missing_fingerprint = import_preview_fingerprint(&source, &missing_changes)
        .map_err(|err| anyhow::anyhow!(err.message))?;
    let oversized_fingerprint = import_preview_fingerprint(&source, &oversized_changes)
        .map_err(|err| anyhow::anyhow!(err.message))?;
    assert_ne!(
        missing_fingerprint, oversized_fingerprint,
        "missing and oversized destinations must not share a preview ID"
    );
    Ok(())
}

#[test]
fn reanchor_preview_error_maps_every_store_path() {
    use crate::import::ImportError;
    use std::path::PathBuf;

    let preview = PathBuf::from("/tmp/preview/store");
    let real = PathBuf::from("/home/user/.zaino");
    let preview_file = preview.join("rules/a.md");
    let real_file = real.join("rules/a.md");
    let native = PathBuf::from("/home/user/.claude/rules/a.md");
    let cases = vec![
        ImportError::ReadDir {
            path: preview_file.clone(),
            source: std::io::Error::other("io"),
        },
        ImportError::ReadFile {
            path: preview_file.clone(),
            source: std::io::Error::other("io"),
        },
        ImportError::FileTooLarge {
            path: preview_file.clone(),
            max_bytes: 1,
        },
        ImportError::WriteFile {
            path: preview_file.clone(),
            source: std::io::Error::other("io"),
        },
        ImportError::CreateDir {
            path: preview_file.clone(),
            source: std::io::Error::other("io"),
        },
        ImportError::MissingSourceFile {
            path: preview_file.clone(),
        },
        ImportError::UnsupportedSingleFile {
            path: preview_file.clone(),
        },
        ImportError::UnclassifiedRootRule {
            path: preview_file.clone(),
        },
        ImportError::SymlinkTarget {
            path: preview_file.clone(),
        },
        ImportError::UnmappableAdopt {
            native_path: native.clone(),
            store_path: preview_file.clone(),
            reason: "unmappable".to_owned(),
        },
    ];

    for error in cases {
        let message = reanchor_preview_error(error, &preview, &real).to_string();
        assert!(
            !message.contains(&preview.display().to_string()),
            "preview path leaked to the client: {message}"
        );
        assert!(
            message.contains(&real_file.display().to_string()),
            "real Store path missing: {message}"
        );
    }
}

fn test_paths(root: &std::path::Path, name: &str) -> anyhow::Result<DaemonPaths> {
    let base = root.join(name);
    Ok(DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(base.join("home")),
        store_dir: Some(base.join("store")),
        config_dir: Some(base.join("config")),
        data_dir: Some(base.join("data")),
        ..PathOverrides::default()
    })?)
}

#[test]
fn promotion_keeps_a_file_that_still_exists_in_the_preview_store() -> anyhow::Result<()> {
    let tmp = tempfile::TempDir::new()?;
    let real = test_paths(tmp.path(), "real")?;
    let preview = test_paths(tmp.path(), "preview")?;
    let real_target = real.store_root().as_path().join("mcp/overlap.toml");
    let preview_target = preview.store_root().as_path().join("mcp/overlap.toml");
    std::fs::create_dir_all(real_target.parent().expect("real parent"))?;
    std::fs::create_dir_all(preview_target.parent().expect("preview parent"))?;
    std::fs::write(&real_target, "old")?;
    std::fs::write(&preview_target, "new")?;

    let mut report = ImportReport::default();
    report.imported_files.push(preview_target.clone());
    report
        .imported_permissions
        .insert(preview_target.clone(), FilePermissions::Default);
    report.removed_files.push(preview_target);
    let source = tmp.path().join("source.json");
    std::fs::write(&source, b"{}")?;
    promote_import_preview(&real, &preview, &report, &source, b"{}", None)
        .map_err(|err| anyhow::anyhow!(err.error.message))?;

    assert_eq!(std::fs::read_to_string(&real_target)?, "new");
    Ok(())
}

#[cfg(unix)]
#[test]
fn promotion_refuses_a_symlink_at_the_second_target_before_writing() -> anyhow::Result<()> {
    let tmp = tempfile::TempDir::new()?;
    let real = test_paths(tmp.path(), "real")?;
    let preview = test_paths(tmp.path(), "preview")?;
    let real_first = real.store_root().as_path().join("mcp/first.toml");
    let preview_first = preview.store_root().as_path().join("mcp/first.toml");
    let preview_second = preview.store_root().as_path().join("mcp/second.toml");
    std::fs::create_dir_all(real_first.parent().expect("real parent"))?;
    std::fs::create_dir_all(preview_first.parent().expect("preview parent"))?;
    std::fs::write(&preview_first, "first")?;
    std::fs::write(&preview_second, "second")?;
    let outside = tmp.path().join("outside.toml");
    std::fs::write(&outside, "outside")?;
    std::os::unix::fs::symlink(
        &outside,
        real.store_root().as_path().join("mcp/second.toml"),
    )?;

    let mut report = ImportReport::default();
    for preview_file in [&preview_first, &preview_second] {
        report.imported_files.push(preview_file.clone());
        report
            .imported_permissions
            .insert(preview_file.clone(), FilePermissions::Default);
    }
    let source = tmp.path().join("source.json");
    std::fs::write(&source, b"{}")?;
    let failure = promote_import_preview(&real, &preview, &report, &source, b"{}", None)
        .expect_err("second target is a symlink");

    assert!(!real_first.exists(), "first target must not be written");
    assert_eq!(std::fs::read_to_string(&outside)?, "outside");
    assert_eq!(
        failure.report.imported_files,
        Vec::<std::path::PathBuf>::new()
    );
    Ok(())
}

#[test]
fn promotion_write_failure_lists_only_written_paths() -> anyhow::Result<()> {
    let tmp = tempfile::TempDir::new()?;
    let real = test_paths(tmp.path(), "real")?;
    let preview = test_paths(tmp.path(), "preview")?;
    let real_first = real.store_root().as_path().join("mcp/first.toml");
    let preview_first = preview.store_root().as_path().join("mcp/first.toml");
    let preview_second = preview.store_root().as_path().join("mcp/second.toml");
    std::fs::create_dir_all(real_first.parent().expect("real parent"))?;
    std::fs::create_dir_all(preview_first.parent().expect("preview parent"))?;
    std::fs::write(&preview_first, "first")?;
    std::fs::write(&preview_second, "second")?;
    // The preview report is synthetic (built by hand below), so the directory at the
    // second real target blocks the atomic rename for every user without touching a preview.
    std::fs::create_dir(real.store_root().as_path().join("mcp/second.toml"))?;

    let mut report = ImportReport::default();
    for preview_file in [&preview_first, &preview_second] {
        report.imported_files.push(preview_file.clone());
        report
            .imported_permissions
            .insert(preview_file.clone(), FilePermissions::Default);
    }
    let source = tmp.path().join("source.json");
    std::fs::write(&source, b"{}")?;
    let failure = promote_import_preview(&real, &preview, &report, &source, b"{}", None)
        .expect_err("second target is a directory");

    assert_eq!(std::fs::read_to_string(&real_first)?, "first");
    assert!(
        failure.error.message.contains("mcp/second.toml"),
        "error must name the failed target: {}",
        failure.error.message
    );
    assert_eq!(failure.report.imported_files, vec![real_first]);
    assert_eq!(
        changed_paths_from(&real, &failure.report),
        vec!["mcp/first.toml".to_owned()]
    );
    Ok(())
}

#[test]
fn promotion_returns_the_partial_report_after_a_later_read_fails() -> anyhow::Result<()> {
    let tmp = tempfile::TempDir::new()?;
    let real = test_paths(tmp.path(), "real")?;
    let preview = test_paths(tmp.path(), "preview")?;
    let real_first = real.store_root().as_path().join("mcp/first.toml");
    let preview_first = preview.store_root().as_path().join("mcp/first.toml");
    let preview_second = preview.store_root().as_path().join("mcp/second.toml");
    std::fs::create_dir_all(real_first.parent().expect("real parent"))?;
    std::fs::create_dir_all(preview_first.parent().expect("preview parent"))?;
    std::fs::write(&preview_first, "first")?;

    let mut report = ImportReport::default();
    for preview_file in [&preview_first, &preview_second] {
        report.imported_files.push(preview_file.clone());
        report
            .imported_permissions
            .insert(preview_file.clone(), FilePermissions::Default);
    }
    let source = tmp.path().join("source.json");
    std::fs::write(&source, b"{}")?;
    let failure = promote_import_preview(&real, &preview, &report, &source, b"{}", None)
        .expect_err("second preview file is missing");

    assert!(real_first.is_file());
    assert!(failure.report.imported_files.contains(&real_first));
    Ok(())
}

#[test]
fn preview_preserves_claude_config_dir_when_equal_to_home_dot_claude() -> anyhow::Result<()> {
    let tmp = tempfile::TempDir::new()?;
    let home = tmp.path().join("home");
    let cc = home.join(".claude");
    std::fs::create_dir_all(&cc)?;
    let paths = DaemonPaths::resolve(&PathOverrides {
        home_dir: Some(home),
        store_dir: Some(tmp.path().join("store")),
        config_dir: Some(tmp.path().join("config")),
        data_dir: Some(tmp.path().join("data")),
        workspace_root: None,
        native_config_dir: Some(cc.clone()),
    })?;
    zaino_config::init_store(paths.store_root())?;

    let source = cc.join(".claude.json");
    std::fs::write(
        &source,
        r#"{"mcpServers":{"vps-mcp":{"command":"vps-bin"}}}"#,
    )?;
    let source = std::fs::canonicalize(&source)?;
    let canonical_home = std::fs::canonicalize(paths.home_dir())?;
    let classified = classify_native_path(&canonical_home, &paths.native_override_paths(), &source);
    assert!(matches!(
        classified,
        Some(NativeTargetKind::ClaudeMcpConfig)
    ));

    let source_bytes = read_import_source(&source).map_err(|err| anyhow::anyhow!(err.message))?;
    let preview = preview_import(
        &paths,
        &source,
        source_bytes,
        classified.as_ref(),
        None,
        true,
    )
    .map_err(|err| anyhow::anyhow!(err.message))?;
    assert!(
        preview
            .paths
            .store_root()
            .as_path()
            .join("mcp/vps-mcp.toml")
            .is_file(),
        "expected mcp/vps-mcp.toml in preview store, got imported_files: {:?}",
        preview.report.imported_files
    );
    Ok(())
}

#[test]
fn regenerate_result_shows_paths_without_the_verbatim_prefix() -> anyhow::Result<()> {
    let verbatim = |name: &str| std::path::PathBuf::from(format!(r"\\?\C:\Users\ana\{name}"));
    let result = super::regenerate_result(crate::generate::GenerateReport {
        machine: zaino_config::MachineName::new("laptop")?,
        written_files: vec![verbatim("written")],
        removed_files: vec![verbatim("removed")],
        skipped_drifted: vec![verbatim("drifted")],
        skipped_unmanaged: Vec::new(),
        warnings: Vec::new(),
        entry_errors: Vec::new(),
        pending_approvals: Vec::new(),
    });
    assert_eq!(result.written_files, [r"C:\Users\ana\written"]);
    assert_eq!(result.removed_files, [r"C:\Users\ana\removed"]);
    assert_eq!(result.skipped_drifted, [r"C:\Users\ana\drifted"]);
    Ok(())
}
