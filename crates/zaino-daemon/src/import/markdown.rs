//! Markdown rules, skills, commands, and custom subagents import into the Store.

mod pem;
mod rules;
mod scan;
mod skills;

#[cfg(test)]
#[path = "../../tests/unit/import_audit.rs"]
mod audit_cases;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use zaino_config::parse_markdown_document;
use zaino_harness::{FilePermissions, Harness, ImportLayout, MarkdownImportOptions};

use super::{
    ImportError, ImportReport, MAX_STORE_FILE_BYTES, OverwriteMode, SecretPrompter,
    convert_markdown, read_bounded_bytes, write_store_file,
};
use scan::sanitize_support_file_secrets;
pub(super) use scan::{sanitize_markdown_secrets, shell_command_has_secret};
pub(super) use skills::import_single_skill_file;
use skills::import_skills;
pub(super) use skills::{is_denylisted_skill_rel_path, sanitize_skill_support_bytes};

pub(super) fn import_all_markdown(
    imports: &[(Harness, ImportLayout)],
    store_root: &Path,
    overwrite: OverwriteMode,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    import_root_rules(imports, store_root, overwrite, prompter, report)?;
    import_topic_rules(imports, store_root, overwrite, prompter, report)?;
    import_skills(imports, store_root, overwrite, prompter, report)?;
    for (harness, layout) in imports {
        for (store_dir, native_dir) in &layout.routed_markdown {
            for (name, path) in collect_md_files(native_dir)? {
                let Some(raw) = read_import_markdown(&path, prompter, report)? else {
                    continue;
                };
                let converted = convert_markdown(
                    &path,
                    &raw,
                    &MarkdownImportOptions {
                        harness: *harness,
                        is_root: false,
                        force_harness_tag: Some(*harness),
                        native_name: None,
                    },
                )?;
                write_store_file(
                    store_root,
                    &store_root.join(store_dir).join(name),
                    converted.as_bytes(),
                    FilePermissions::Default,
                    overwrite,
                    report,
                )?;
            }
        }
    }
    Ok(())
}

fn read_import_markdown(
    path: &Path,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<Option<String>, ImportError> {
    if let Some(raw) = read_markdown_utf8(path, report)? {
        sanitize_markdown_secrets(path, &raw, prompter, report)
    } else {
        Ok(None)
    }
}

fn import_root_rules(
    imports: &[(Harness, ImportLayout)],
    store_root: &Path,
    overwrite: OverwriteMode,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let mut roots = Vec::new();
    for (harness, layout) in imports {
        if layout.root_rule.is_file()
            && let Some(raw) = read_import_markdown(&layout.root_rule, prompter, report)?
        {
            roots.push((harness, layout, raw));
        }
    }
    let rules_dir = store_root.join("rules");
    let mut converted = Vec::new();
    for (harness, layout, raw) in &roots {
        converted.push(convert_markdown(
            &layout.root_rule,
            raw,
            &MarkdownImportOptions {
                harness: **harness,
                is_root: true,
                force_harness_tag: None,
                native_name: None,
            },
        )?);
    }
    if let Some(first) = converted.first()
        && converted.len() > 1
        && converted.iter().all(|body| body == first)
    {
        return write_store_file(
            store_root,
            &rules_dir.join("root.md"),
            first.as_bytes(),
            FilePermissions::Default,
            overwrite,
            report,
        );
    }
    let mut outputs = Vec::new();
    let separate = roots.len() > 1;
    for ((harness, layout, raw), shared) in roots.into_iter().zip(converted) {
        let body = if separate {
            convert_markdown(
                &layout.root_rule,
                &raw,
                &MarkdownImportOptions {
                    harness: *harness,
                    is_root: true,
                    force_harness_tag: Some(*harness),
                    native_name: None,
                },
            )?
        } else {
            shared
        };
        outputs.push((rules_dir.join(layout.root_store_name), body));
    }
    for (path, body) in outputs {
        write_store_file(
            store_root,
            &path,
            body.as_bytes(),
            FilePermissions::Default,
            overwrite,
            report,
        )?;
    }
    Ok(())
}

struct ImportedRule {
    harness: Harness,
    path: PathBuf,
    raw: String,
    converted: String,
}

fn import_topic_rules(
    imports: &[(Harness, ImportLayout)],
    store_root: &Path,
    overwrite: OverwriteMode,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let mut groups = imports
        .iter()
        .map(|(harness, layout)| Ok((*harness, collect_md_files(&layout.rules_dir)?)))
        .collect::<Result<Vec<_>, ImportError>>()?;
    let Some((last, files)) = groups.pop() else {
        return Ok(());
    };
    let mut pending = BTreeMap::<String, Vec<ImportedRule>>::new();
    for (harness, files) in groups {
        for (name, path) in files {
            if let Some(rule) = read_topic_rule(harness, path, prompter, report)? {
                pending.entry(name).or_default().push(rule);
            }
        }
    }
    for (name, path) in files {
        if let Some(rule) = read_topic_rule(last, path, prompter, report)? {
            let mut rules = pending.remove(&name).unwrap_or_default();
            rules.push(rule);
            write_topic_rules(store_root, &name, rules, overwrite, report)?;
        }
    }
    for (name, rules) in pending {
        write_topic_rules(store_root, &name, rules, overwrite, report)?;
    }
    Ok(())
}

fn read_topic_rule(
    harness: Harness,
    path: PathBuf,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<Option<ImportedRule>, ImportError> {
    let Some(raw) = read_import_markdown(&path, prompter, report)? else {
        return Ok(None);
    };
    let converted = convert_markdown(
        &path,
        &raw,
        &MarkdownImportOptions {
            harness,
            is_root: false,
            force_harness_tag: None,
            native_name: None,
        },
    )?;
    Ok(Some(ImportedRule {
        harness,
        path,
        raw,
        converted,
    }))
}

fn write_topic_rules(
    store_root: &Path,
    name: &str,
    rules: Vec<ImportedRule>,
    overwrite: OverwriteMode,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let rules_dir = store_root.join("rules");
    let Some(first) = rules.first() else {
        return Ok(());
    };
    if rules.iter().all(|rule| rule.converted == first.converted) {
        write_store_file(
            store_root,
            &rules_dir.join(name),
            first.converted.as_bytes(),
            FilePermissions::Default,
            overwrite,
            report,
        )?;
        return Ok(());
    }
    let mut outputs = Vec::new();
    for (index, rule) in rules.into_iter().enumerate() {
        let stem = name.strip_suffix(".md").unwrap_or(name);
        let (file_name, opts) = if index == 0 {
            (
                name.to_owned(),
                MarkdownImportOptions {
                    harness: rule.harness,
                    is_root: false,
                    force_harness_tag: Some(rule.harness),
                    native_name: None,
                },
            )
        } else {
            (
                disambiguate_store_name(name, rule.harness.as_str()),
                variant_markdown_options(stem, rule.harness),
            )
        };
        outputs.push((
            rules_dir.join(file_name),
            convert_markdown(&rule.path, &rule.raw, &opts)?,
        ));
    }
    for (path, body) in outputs {
        write_store_file(
            store_root,
            &path,
            body.as_bytes(),
            FilePermissions::Default,
            overwrite,
            report,
        )?;
    }
    Ok(())
}

pub(super) fn disambiguate_store_name(name: &str, suffix: &str) -> String {
    match name.strip_suffix(".md") {
        Some(stem) => format!("{stem}-{suffix}.md"),
        None => format!("{name}-{suffix}"),
    }
}

/// Returns the Markdown import options used for a disambiguated Harness variant.
pub(super) fn variant_markdown_options(
    native_name: &str,
    harness: Harness,
) -> MarkdownImportOptions {
    MarkdownImportOptions {
        harness,
        is_root: false,
        force_harness_tag: Some(harness),
        native_name: Some(native_name.to_owned()),
    }
}

/// Keeps `harnesses`, `roles`, `machines`, and `native_name` from an existing Store item.
pub(super) fn preserve_existing_routing(
    converted: &str,
    target: &Path,
) -> Result<String, ImportError> {
    let Some(existing_raw) = super::read_existing_markdown(target)? else {
        return Ok(converted.to_owned());
    };
    let markdown_error = |source| ImportError::Markdown {
        path: target.to_path_buf(),
        source,
    };
    let existing = parse_markdown_document(&existing_raw).map_err(&markdown_error)?;
    let routing = existing.frontmatter.routing().map_err(&markdown_error)?;
    let native_name = existing
        .frontmatter
        .get_native_name()
        .map_err(&markdown_error)?;
    let doc = parse_markdown_document(converted).map_err(&markdown_error)?;
    // Keep routing exactly as the existing item has it, including absent keys. A forced
    // Harness tag must not apply to an item that is already in the Store.
    let mut frontmatter = doc.frontmatter.without_routing_keys();
    if let Some(harnesses) = routing.harnesses.as_deref() {
        let values: Vec<&str> = harnesses.iter().map(String::as_str).collect();
        frontmatter = frontmatter.with_string_list("harnesses", &values);
    }
    if let Some(roles) = routing.roles.as_deref() {
        let values: Vec<&str> = roles.iter().map(String::as_str).collect();
        frontmatter = frontmatter.with_string_list("roles", &values);
    }
    if let Some(machines) = routing.machines.as_deref() {
        let values: Vec<&str> = machines.iter().map(String::as_str).collect();
        frontmatter = frontmatter.with_string_list("machines", &values);
    }
    if let Some(name) = native_name.as_deref() {
        frontmatter = frontmatter.with_string("native_name", name);
    }
    frontmatter
        .render_markdown(&doc.body)
        .map_err(&markdown_error)
}

/// Adds `native_name` when an Adopt merge into a variant would otherwise drop it.
pub(super) fn ensure_native_name(
    converted: &str,
    native_name: &str,
    target: &Path,
) -> Result<String, ImportError> {
    let markdown_error = |source| ImportError::Markdown {
        path: target.to_path_buf(),
        source,
    };
    let doc = parse_markdown_document(converted).map_err(&markdown_error)?;
    if doc
        .frontmatter
        .get_native_name()
        .map_err(&markdown_error)?
        .is_some()
    {
        return Ok(converted.to_owned());
    }
    let frontmatter = doc.frontmatter.with_string("native_name", native_name);
    frontmatter
        .render_markdown(&doc.body)
        .map_err(&markdown_error)
}

fn collect_md_files(dir: &Path) -> Result<BTreeMap<String, PathBuf>, ImportError> {
    let mut files = BTreeMap::new();
    if !dir.is_dir() {
        return Ok(files);
    }
    for entry in fs::read_dir(dir).map_err(|source| ImportError::ReadDir {
        path: dir.to_path_buf(),
        source,
    })? {
        let entry = entry.map_err(|source| ImportError::ReadDir {
            path: dir.to_path_buf(),
            source,
        })?;
        let file_type = entry.file_type().map_err(|source| ImportError::ReadDir {
            path: dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        if file_type.is_file()
            && let Some(name) = path.file_name().and_then(|s| s.to_str())
            && Path::new(name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
        {
            files.insert(name.to_owned(), path);
        }
    }
    Ok(files)
}

pub(super) fn read_optional_utf8(path: &Path) -> Result<Option<String>, ImportError> {
    if !path.is_file() {
        return Ok(None);
    }
    match read_utf8(path)? {
        Some(text) => Ok(Some(text)),
        None => Err(ImportError::FileTooLarge {
            path: path.to_path_buf(),
            max_bytes: MAX_STORE_FILE_BYTES,
        }),
    }
}

pub(super) fn read_markdown_utf8(
    path: &Path,
    report: &mut ImportReport,
) -> Result<Option<String>, ImportError> {
    let Some(text) = read_utf8(path)? else {
        report
            .warnings
            .push(format!("skipped oversized file: {}", path.display()));
        return Ok(None);
    };
    Ok(Some(text))
}

pub(super) fn read_utf8(path: &Path) -> Result<Option<String>, ImportError> {
    let Some(bytes) =
        read_bounded_bytes(path, MAX_STORE_FILE_BYTES).map_err(|source| ImportError::ReadFile {
            path: path.to_path_buf(),
            source,
        })?
    else {
        return Ok(None);
    };
    let text = String::from_utf8(bytes).map_err(|err| ImportError::ReadFile {
        path: path.to_path_buf(),
        source: std::io::Error::new(std::io::ErrorKind::InvalidData, err),
    })?;
    Ok(Some(text))
}
