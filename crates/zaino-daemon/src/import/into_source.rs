//! Write-back for a drifted native file with one reversible Store source.

use std::fs;
use std::path::{Component, Path, PathBuf};

use zaino_config::{
    ConditionContext, MarkdownDocument, MarkdownStore, SecretMap, merge_conditional_body,
    parse_markdown_document, sha256_hex, splice_markdown_body,
};
use zaino_harness::load_store;
use zaino_harness::{
    FilePermissions, GenerationContext, Harness, NativeTarget, NativeTargetKind, TargetPlatform,
    classify_native_path, plan_harness_generation,
};
use zaino_protocol::StoreRelativePath;

use crate::drift::adopt_manifest_slot;
use crate::generate::atomic_write::write_bytes_atomic_nofollow;
use crate::generate::{GenerateError, load_manifest, save_manifest};
use crate::identity::{read_env_machine, resolve_machine_identity, resolve_machine_role};
use crate::paths::{DaemonPaths, paths_lexically_equal};

use super::markdown::{is_denylisted_skill_rel_path, sanitize_skill_support_bytes};
use super::{
    ImportError, ImportReport, ImportSource, MAX_STORE_FILE_BYTES, NonInteractiveSecretPrompter,
    is_store_link, read_bounded_bytes, refuse_store_symlinks, sanitize_markdown_secrets,
};

pub(crate) fn can_adopt_into_source(
    paths: &DaemonPaths,
    native: &Path,
    entry: &zaino_config::ManifestEntry,
) -> bool {
    !entry.is_partial_json()
        && entry.sources.len() == 1
        && classify_native_path(paths.home_dir(), &paths.native_override_paths(), native)
            .is_some_and(|kind| is_reversible(&kind))
}

fn is_reversible(target: &NativeTarget) -> bool {
    match &target.kind {
        NativeTargetKind::RootRule { .. }
        | NativeTargetKind::TopicRule { .. }
        | NativeTargetKind::RoutedMarkdown { .. } => true,
        NativeTargetKind::Skill { rel_path, .. } => !is_denylisted_skill_rel_path(rel_path),
        NativeTargetKind::SharedMcpConfig
        | NativeTargetKind::McpConfig
        | NativeTargetKind::SettingsWithGuards
        | NativeTargetKind::Hooks
        | NativeTargetKind::Settings => false,
    }
}

pub(crate) fn adopt_into_source(
    paths: &DaemonPaths,
    native: &Path,
    expected_store_path: Option<&str>,
    env_role: Option<&str>,
    cancelled: impl Fn() -> bool,
) -> Result<(String, usize), ImportError> {
    if native.components().any(|part| part == Component::ParentDir) {
        return Err(refuse("native path contains a parent directory component"));
    }
    let native = std::path::absolute(native).map_err(|source| ImportError::ReadFile {
        path: native.to_path_buf(),
        source,
    })?;
    let manifest_path = paths.state_manifest_path();
    let mut manifest = load_manifest(&manifest_path)?
        .ok_or_else(|| refuse("no Store source is recorded in the state manifest"))?;
    let (native, entry) = adopt_manifest_slot(&manifest, &native)
        .map(|(native, entry)| (native.clone(), entry))
        .ok_or_else(|| refuse("no Store source is recorded for this native path"))?;
    let native = native.as_path();
    if entry.is_partial_json() {
        return Err(refuse(
            "the native file contains partially owned JSON sections",
        ));
    }
    let store_path = match entry.sources.as_slice() {
        [] => return Err(refuse("no Store source is recorded for this native path")),
        [source] => source.clone(),
        _ => {
            return Err(refuse(
                "the native file was generated from multiple Store sources",
            ));
        }
    };
    let rel = StoreRelativePath::parse(&store_path)
        .ok_or_else(|| refuse("the recorded Store source path is invalid"))?;
    if expected_store_path.is_some_and(|expected| expected != rel.as_str()) {
        return Err(refuse(
            "store_path does not match the recorded Store source",
        ));
    }

    let native_paths = paths.native_override_paths();
    let harness = Harness::ALL
        .into_iter()
        .find(|harness| harness.as_str() == entry.harness)
        .ok_or_else(|| refuse("the manifest names an unknown Harness"))?;
    let native_root = adopt_native_root(paths, harness);
    check_native_target(&native_root, native)?;
    let home =
        fs::canonicalize(paths.home_dir()).unwrap_or_else(|_| paths.home_dir().to_path_buf());
    classify_native_path(&home, &native_paths, native)
        .filter(is_reversible)
        .ok_or_else(|| refuse("the native target has no reversible Store file format"))?;
    let recorded_hash = entry.content_hash.clone();
    let native_bytes = read_existing_file(native)?;
    let native_hash = sha256_hex(&native_bytes);
    if native_hash == recorded_hash {
        return Err(refuse("the native file has no Drift"));
    }

    let env_machine = read_env_machine()?;
    let machine = resolve_machine_identity(paths, env_machine.as_deref())?.name;
    if machine != manifest.machine {
        return Err(refuse("the manifest belongs to a different Machine"));
    }
    let role = resolve_machine_role(paths, env_role)?;
    let root = paths.store_root().as_path();
    let destination = root.join(rel.as_str());
    refuse_store_symlinks(root, &destination)?;
    let existing = read_existing_file(&destination)?;
    let mut store = load_store(paths.store_root())?;

    // Both checks use the same generator as `generate`. The first detects independent
    // Store edits or a changed source mapping. The second protects unrendered Store data
    // and rejects native edits that this Harness cannot reproduce.
    let source = AdoptionSource {
        paths,
        harness,
        native_paths: &native_paths,
        machine: &machine,
        native,
        store_path: &store_path,
        role: role.as_ref().map(|role| role.id.as_str()),
    };

    let before = source.render(&store)?;
    let bytes = if before == native_bytes {
        // A retry after a manifest write failure can finish without rewriting the Store.
        existing.clone()
    } else {
        if sha256_hex(&before) != recorded_hash {
            return Err(refuse(
                "the generated Store content has changed since the manifest was written",
            ));
        }
        let bytes = apply_native_edit(
            &mut store.markdown,
            &store_path,
            ImportSource {
                path: &destination,
                bytes: &existing,
            },
            ImportSource {
                path: native,
                bytes: &native_bytes,
            },
            &ConditionContext {
                harness: Some(harness.as_str()),
                machine: Some(machine.as_str()),
                role: role
                    .as_ref()
                    .and_then(|role| store.structured.resolve_role(&role.id))
                    .map(|role| role.id.as_str()),
            },
        )?;
        if source.render(&store)? != native_bytes {
            return Err(refuse(
                "generation cannot reproduce the edited native file losslessly",
            ));
        }
        bytes
    };

    #[cfg(feature = "test-support")]
    crate::run_import_promotion_intercept(&destination);
    check_native_target(&native_root, native)?;
    refuse_store_symlinks(root, &destination)?;
    if read_existing_file(native)? != native_bytes || read_existing_file(&destination)? != existing
    {
        return Err(refuse(
            "the native file or the Store source changed during Adopt",
        ));
    }
    if load_manifest(&manifest_path)?.as_ref() != Some(&manifest) {
        return Err(refuse("the state manifest changed during Adopt"));
    }
    if cancelled() {
        return Err(refuse("Adopt was cancelled before writing"));
    }
    let mut bytes_written = 0;
    if bytes != existing {
        if bytes.len() as u64 > MAX_STORE_FILE_BYTES {
            return Err(ImportError::FileTooLarge {
                path: destination,
                max_bytes: MAX_STORE_FILE_BYTES,
            });
        }
        write_bytes_atomic_nofollow(&destination, &bytes, FilePermissions::Default).map_err(
            |source| ImportError::WriteFile {
                path: destination,
                source,
            },
        )?;
        bytes_written = bytes.len();
    }
    if let Some(entry) = manifest.entries.get_mut(native) {
        entry.content_hash = native_hash;
    }
    save_manifest(paths, &manifest).map_err(|source| ImportError::IntoSourceManifest {
        store_path: store_path.clone(),
        source: Box::new(source),
    })?;
    Ok((store_path, bytes_written))
}

pub(crate) fn adopt_native_root(paths: &DaemonPaths, harness: Harness) -> PathBuf {
    harness.native_root(paths.home_dir(), &paths.native_override_paths())
}

pub(crate) fn check_native_target(root: &Path, file: &Path) -> Result<PathBuf, ImportError> {
    let relative = file.strip_prefix(root).map_err(|_| {
        refuse("the recorded native path is outside the configured Harness directory")
    })?;
    let metadata = fs::symlink_metadata(file).map_err(|source| ImportError::ReadFile {
        path: file.to_path_buf(),
        source,
    })?;
    let canonical_file = canonicalize(file)?;
    if is_store_link(&metadata)
        || !paths_lexically_equal(&canonical_file, &canonicalize(root)?.join(relative))
    {
        return Err(refuse(
            "the native path resolves through a link outside its recorded location",
        ));
    }
    Ok(canonical_file)
}

fn canonicalize(path: &Path) -> Result<PathBuf, ImportError> {
    fs::canonicalize(path).map_err(|source| ImportError::ReadFile {
        path: path.to_path_buf(),
        source,
    })
}

fn read_existing_file(path: &Path) -> Result<Vec<u8>, ImportError> {
    if !path.is_file() {
        return Err(refuse(format!(
            "expected an existing file at `{}`",
            path.display()
        )));
    }
    read_bounded_bytes(path, MAX_STORE_FILE_BYTES)
        .map_err(|source| ImportError::ReadFile {
            path: path.to_path_buf(),
            source,
        })?
        .ok_or_else(|| ImportError::FileTooLarge {
            path: path.to_path_buf(),
            max_bytes: MAX_STORE_FILE_BYTES,
        })
}

fn apply_native_edit(
    store: &mut MarkdownStore,
    store_path: &str,
    existing: ImportSource<'_>,
    source: ImportSource<'_>,
    context: &ConditionContext<'_>,
) -> Result<Vec<u8>, ImportError> {
    let mut report = ImportReport::default();
    let mut prompter = NonInteractiveSecretPrompter;
    if let Some(support) = store
        .skills
        .iter_mut()
        .flat_map(|skill| &mut skill.supporting_files)
        .find(|file| file.store_path == store_path)
    {
        if support.bytes != existing.bytes {
            return Err(refuse("the Store source changed during Adopt"));
        }
        let bytes =
            sanitize_skill_support_bytes(source.path, source.bytes, &mut prompter, &mut report)?
                .filter(|_| report.skipped_secrets.is_empty())
                .ok_or_else(|| refuse("the skill support file could not be imported safely"))?;
        support.bytes.clone_from(&bytes);
        return Ok(bytes);
    }
    let raw = sanitize_markdown_secrets(source.path, source.text()?, &mut prompter, &mut report)?
        .filter(|_| report.skipped_secrets.is_empty())
        .ok_or_else(|| refuse("the native file contains a suspected secret"))?;
    let document = markdown_document(store, store_path)
        .ok_or_else(|| refuse("the recorded source is not Store Markdown"))?;
    let existing_raw = existing.text()?;
    // The body splicer preserves a uniform LF or CRLF style. It cannot
    // preserve individual line endings in hidden conditional content.
    if existing_raw.contains("\r\n")
        && existing_raw
            .split_inclusive('\n')
            .any(|line| line.ends_with('\n') && !line.ends_with("\r\n"))
    {
        return Err(refuse("the Store source has mixed line endings"));
    }
    let existing_document =
        parse_markdown_document(existing_raw).map_err(|source| ImportError::Markdown {
            path: existing.path.to_path_buf(),
            source,
        })?;
    if *document != existing_document {
        return Err(refuse("the Store source changed during Adopt"));
    }
    let edited = parse_markdown_document(&raw).map_err(|error| ImportError::Markdown {
        path: source.path.to_path_buf(),
        source: error,
    })?;
    let body = merge_conditional_body(&document.body, &edited.body, context)
        .map_err(|error| refuse(error.to_string()))?;
    let contents =
        splice_markdown_body(existing_raw, &body).map_err(|source| ImportError::Markdown {
            path: existing.path.to_path_buf(),
            source,
        })?;
    // Keep frontmatter and parsed routing from the Store. The generator verifies
    // that the merged body reproduces the complete native file.
    document.body = parse_markdown_document(&contents)
        .map_err(|source| ImportError::Markdown {
            path: existing.path.to_path_buf(),
            source,
        })?
        .body;
    Ok(contents.into_bytes())
}

fn markdown_document<'a>(
    store: &'a mut MarkdownStore,
    path: &str,
) -> Option<&'a mut MarkdownDocument> {
    store
        .rules
        .iter_mut()
        .map(|entry| (&entry.store_path, &mut entry.doc))
        .chain(
            store
                .skills
                .iter_mut()
                .map(|entry| (&entry.store_path, &mut entry.doc)),
        )
        .chain(
            store
                .commands
                .iter_mut()
                .map(|entry| (&entry.store_path, &mut entry.doc)),
        )
        .chain(
            store
                .agents
                .iter_mut()
                .map(|entry| (&entry.store_path, &mut entry.doc)),
        )
        .find_map(|(source, document)| (source == path).then_some(document))
}

fn refuse(reason: impl Into<String>) -> ImportError {
    ImportError::IntoSource(reason.into())
}

struct AdoptionSource<'a> {
    paths: &'a DaemonPaths,
    harness: Harness,
    native_paths: &'a zaino_harness::NativeOverridePaths,
    machine: &'a zaino_config::MachineName,
    native: &'a Path,
    store_path: &'a str,
    role: Option<&'a str>,
}

impl AdoptionSource<'_> {
    fn render(&self, store: &zaino_config::StoreSnapshot) -> Result<Vec<u8>, ImportError> {
        let Self {
            paths,
            harness,
            native_paths,
            machine,
            native,
            store_path,
            role,
        } = *self;
        let role = role
            .map(|role| {
                store.structured.resolve_role(role).ok_or_else(|| {
                    refuse(format!(
                        "the active Role `{role}` is missing from the Store"
                    ))
                })
            })
            .transpose()?;
        let plan = plan_harness_generation(
            harness,
            &GenerationContext {
                store,
                store_root: paths.store_root(),
                hook_script_dir: None,
                machine,
                role,
                home_dir: paths.home_dir(),
                native_paths,
                secrets: &SecretMap::default(),
                platform: TargetPlatform::current(),
            },
        )
        .map_err(GenerateError::from)?;
        plan.files
            .into_iter()
            .find(|file| paths_lexically_equal(&file.target_path, native))
            .filter(|file| file.sources == [store_path])
            .map(|file| file.contents)
            .ok_or_else(|| {
                refuse(
                    "the current Store does not generate this path from the recorded source alone",
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{GenerateOptions, PathOverrides, run_generate_with_options, save_local_settings};
    use zaino_config::{LocalSettings, MachineName, init_store};

    #[test]
    fn cancellation_before_write_preserves_the_native_file_store_and_manifest() -> anyhow::Result<()>
    {
        let tmp = tempfile::tempdir()?;
        let paths = DaemonPaths::resolve(&PathOverrides {
            home_dir: Some(tmp.path().to_path_buf()),
            store_dir: Some(tmp.path().join("store")),
            config_dir: Some(tmp.path().join("config")),
            data_dir: Some(tmp.path().join("data")),
            ..PathOverrides::default()
        })?;
        let machine = MachineName::new(read_env_machine()?.as_deref().unwrap_or("workstation"))?;
        save_local_settings(
            &paths,
            &LocalSettings {
                machine: machine.clone(),
                remote: None,
                role: None,
            },
        )?;
        init_store(paths.store_root())?;
        let original = b"---\nroot: true\n---\n# Original\n";
        let source = paths.store_root().as_path().join("rules/01-core.md");
        fs::write(&source, original)?;
        run_generate_with_options(&paths, &machine, &GenerateOptions::default())?;
        let manifest = fs::read(paths.state_manifest_path())?;
        let native = Harness::DEFAULT_MARKDOWN_FORMAT
            .import_layout(paths.home_dir(), &paths.native_override_paths())
            .root_rule;
        let edit = b"# Edited\n";
        fs::write(&native, edit)?;

        let error = adopt_into_source(&paths, &native, None, None, || true);
        assert!(
            matches!(error, Err(ImportError::IntoSource(reason)) if reason.contains("cancelled"))
        );
        assert_eq!(fs::read(&source)?, original);
        assert_eq!(fs::read(&native)?, edit);
        assert_eq!(fs::read(paths.state_manifest_path())?, manifest);
        Ok(())
    }
}
