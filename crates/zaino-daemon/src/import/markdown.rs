//! Markdown rules, skills, commands, and custom subagents import into the Store.

mod pem;
mod rules;
mod scan;
mod skills;

#[cfg(test)]
mod audit_cases;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use zaino_config::parse_markdown_document;
use zaino_harness::{FilePermissions, Harness, MarkdownImportOptions};

use super::{
    ImportError, ImportReport, MAX_STORE_FILE_BYTES, OverwriteMode, SecretPrompter,
    convert_markdown, read_bounded_bytes, write_store_file,
};
use scan::sanitize_support_file_secrets;
pub(super) use scan::{sanitize_markdown_secrets, shell_command_has_secret};
pub(super) use skills::import_single_skill_file;
use skills::import_skills;

pub(super) fn import_all_markdown(
    home_dir: &Path,
    claude: &zaino_harness::ClaudePaths,
    store_root: &Path,
    overwrite: OverwriteMode,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    import_root_rules(home_dir, claude, store_root, overwrite, prompter, report)?;
    import_topic_rules(home_dir, claude, store_root, overwrite, prompter, report)?;
    import_skills(home_dir, claude, store_root, overwrite, prompter, report)?;
    import_claude_commands(claude, store_root, overwrite, prompter, report)?;
    import_claude_agents(claude, store_root, overwrite, prompter, report)?;
    Ok(())
}

fn import_root_rules(
    home_dir: &Path,
    claude: &zaino_harness::ClaudePaths,
    store_root: &Path,
    overwrite: OverwriteMode,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let claude_path = claude.root_dir.join("CLAUDE.md");
    let agy_path = home_dir.join(".gemini").join("config").join("AGENTS.md");

    let claude_raw = if claude_path.is_file() {
        read_markdown_utf8(&claude_path, report)?
            .map(|raw| sanitize_markdown_secrets(&claude_path, &raw, prompter, report))
            .transpose()?
            .flatten()
    } else {
        None
    };
    let agy_raw = if agy_path.is_file() {
        read_markdown_utf8(&agy_path, report)?
            .map(|raw| sanitize_markdown_secrets(&agy_path, &raw, prompter, report))
            .transpose()?
            .flatten()
    } else {
        None
    };

    match (claude_raw, agy_raw) {
        (None, None) => {}
        (Some(raw), None) => {
            let converted = convert_markdown(
                &claude_path,
                &raw,
                &MarkdownImportOptions {
                    harness: Harness::Claude,
                    is_root: true,
                    tag_claude_only: false,
                    force_harness_tag: None,
                    native_name: None,
                },
            )?;
            let target = store_root.join("rules").join("claude.md");
            write_store_file(
                store_root,
                &target,
                converted.as_bytes(),
                FilePermissions::Default,
                overwrite,
                report,
            )?;
        }
        (None, Some(raw)) => {
            let converted = convert_markdown(
                &agy_path,
                &raw,
                &MarkdownImportOptions {
                    harness: Harness::Agy,
                    is_root: true,
                    tag_claude_only: false,
                    force_harness_tag: None,
                    native_name: None,
                },
            )?;
            let target = store_root.join("rules").join("agents.md");
            write_store_file(
                store_root,
                &target,
                converted.as_bytes(),
                FilePermissions::Default,
                overwrite,
                report,
            )?;
        }
        (Some(c_raw), Some(a_raw)) => {
            let c_shared = convert_markdown(
                &claude_path,
                &c_raw,
                &MarkdownImportOptions {
                    harness: Harness::Claude,
                    is_root: true,
                    tag_claude_only: false,
                    force_harness_tag: None,
                    native_name: None,
                },
            )?;
            let a_shared = convert_markdown(
                &agy_path,
                &a_raw,
                &MarkdownImportOptions {
                    harness: Harness::Agy,
                    is_root: true,
                    tag_claude_only: false,
                    force_harness_tag: None,
                    native_name: None,
                },
            )?;
            if c_shared == a_shared {
                let target = store_root.join("rules").join("root.md");
                write_store_file(
                    store_root,
                    &target,
                    c_shared.as_bytes(),
                    FilePermissions::Default,
                    overwrite,
                    report,
                )?;
            } else {
                let c_tagged = convert_markdown(
                    &claude_path,
                    &c_raw,
                    &MarkdownImportOptions {
                        harness: Harness::Claude,
                        is_root: true,
                        tag_claude_only: false,
                        force_harness_tag: Some(Harness::Claude),
                        native_name: None,
                    },
                )?;
                let a_tagged = convert_markdown(
                    &agy_path,
                    &a_raw,
                    &MarkdownImportOptions {
                        harness: Harness::Agy,
                        is_root: true,
                        tag_claude_only: false,
                        force_harness_tag: Some(Harness::Agy),
                        native_name: None,
                    },
                )?;
                write_store_file(
                    store_root,
                    &store_root.join("rules").join("claude.md"),
                    c_tagged.as_bytes(),
                    FilePermissions::Default,
                    overwrite,
                    report,
                )?;
                write_store_file(
                    store_root,
                    &store_root.join("rules").join("agents.md"),
                    a_tagged.as_bytes(),
                    FilePermissions::Default,
                    overwrite,
                    report,
                )?;
            }
        }
    }
    Ok(())
}

fn import_topic_rules(
    home_dir: &Path,
    claude: &zaino_harness::ClaudePaths,
    store_root: &Path,
    overwrite: OverwriteMode,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let claude_dir = claude.root_dir.join("rules");
    let agy_dir = home_dir.join(".gemini").join("config").join("rules");

    let claude_files = collect_md_files(&claude_dir)?;
    let agy_files = collect_md_files(&agy_dir)?;

    let mut seen_claude: BTreeMap<String, (String, String, PathBuf)> = BTreeMap::new();
    for (name, path) in claude_files {
        let Some(raw_text) = read_markdown_utf8(&path, report)? else {
            continue;
        };
        let Some(raw) = sanitize_markdown_secrets(&path, &raw_text, prompter, report)? else {
            continue;
        };
        let converted = convert_markdown(
            &path,
            &raw,
            &MarkdownImportOptions {
                harness: Harness::Claude,
                is_root: false,
                tag_claude_only: false,
                force_harness_tag: None,
                native_name: None,
            },
        )?;
        seen_claude.insert(name, (raw, converted, path));
    }

    for (name, path) in agy_files {
        let Some(raw_text) = read_markdown_utf8(&path, report)? else {
            continue;
        };
        let Some(raw) = sanitize_markdown_secrets(&path, &raw_text, prompter, report)? else {
            continue;
        };
        let agy_converted = convert_markdown(
            &path,
            &raw,
            &MarkdownImportOptions {
                harness: Harness::Agy,
                is_root: false,
                tag_claude_only: false,
                force_harness_tag: None,
                native_name: None,
            },
        )?;

        if let Some((claude_raw, claude_converted, claude_path)) = seen_claude.remove(&name) {
            if claude_converted == agy_converted {
                write_store_file(
                    store_root,
                    &store_root.join("rules").join(&name),
                    claude_converted.as_bytes(),
                    FilePermissions::Default,
                    overwrite,
                    report,
                )?;
            } else {
                let c_tagged = convert_markdown(
                    &claude_path,
                    &claude_raw,
                    &MarkdownImportOptions {
                        harness: Harness::Claude,
                        is_root: false,
                        tag_claude_only: false,
                        force_harness_tag: Some(Harness::Claude),
                        native_name: None,
                    },
                )?;
                let native_stem = name.strip_suffix(".md").unwrap_or(&name).to_owned();
                let a_tagged = convert_markdown(
                    &path,
                    &raw,
                    &variant_markdown_options(&native_stem, Harness::Agy),
                )?;
                let agy_name = disambiguate_store_name(&name, "agy");
                write_store_file(
                    store_root,
                    &store_root.join("rules").join(&name),
                    c_tagged.as_bytes(),
                    FilePermissions::Default,
                    overwrite,
                    report,
                )?;
                write_store_file(
                    store_root,
                    &store_root.join("rules").join(&agy_name),
                    a_tagged.as_bytes(),
                    FilePermissions::Default,
                    overwrite,
                    report,
                )?;
            }
        } else {
            write_store_file(
                store_root,
                &store_root.join("rules").join(&name),
                agy_converted.as_bytes(),
                FilePermissions::Default,
                overwrite,
                report,
            )?;
        }
    }

    for (name, (_, converted, _)) in seen_claude {
        write_store_file(
            store_root,
            &store_root.join("rules").join(&name),
            converted.as_bytes(),
            FilePermissions::Default,
            overwrite,
            report,
        )?;
    }

    Ok(())
}

fn import_claude_commands(
    claude: &zaino_harness::ClaudePaths,
    store_root: &Path,
    overwrite: OverwriteMode,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let dir = claude.root_dir.join("commands");
    for (name, path) in collect_md_files(&dir)? {
        let Some(raw_text) = read_markdown_utf8(&path, report)? else {
            continue;
        };
        let Some(raw) = sanitize_markdown_secrets(&path, &raw_text, prompter, report)? else {
            continue;
        };
        let converted = convert_markdown(
            &path,
            &raw,
            &MarkdownImportOptions {
                harness: Harness::Claude,
                is_root: false,
                tag_claude_only: true,
                force_harness_tag: None,
                native_name: None,
            },
        )?;
        write_store_file(
            store_root,
            &store_root.join("commands").join(&name),
            converted.as_bytes(),
            FilePermissions::Default,
            overwrite,
            report,
        )?;
    }
    Ok(())
}

fn import_claude_agents(
    claude: &zaino_harness::ClaudePaths,
    store_root: &Path,
    overwrite: OverwriteMode,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let dir = claude.root_dir.join("agents");
    for (name, path) in collect_md_files(&dir)? {
        let Some(raw_text) = read_markdown_utf8(&path, report)? else {
            continue;
        };
        let Some(raw) = sanitize_markdown_secrets(&path, &raw_text, prompter, report)? else {
            continue;
        };
        let converted = convert_markdown(
            &path,
            &raw,
            &MarkdownImportOptions {
                harness: Harness::Claude,
                is_root: false,
                tag_claude_only: true,
                force_harness_tag: None,
                native_name: None,
            },
        )?;
        write_store_file(
            store_root,
            &store_root.join("agents").join(&name),
            converted.as_bytes(),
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
        tag_claude_only: false,
        force_harness_tag: Some(harness),
        native_name: Some(native_name.to_owned()),
    }
}

/// Keeps `harnesses`, `roles`, `machines`, and `native_name` from an existing Store item.
pub(super) fn preserve_existing_routing(
    converted: &str,
    target: &Path,
) -> Result<String, ImportError> {
    let existing_raw = match fs::read_to_string(target) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(converted.to_owned());
        }
        Err(source) => {
            return Err(ImportError::ReadFile {
                path: target.to_path_buf(),
                source,
            });
        }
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
