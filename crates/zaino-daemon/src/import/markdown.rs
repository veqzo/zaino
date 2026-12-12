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

use zaino_harness::{FilePermissions, Harness, MarkdownImportOptions, convert_markdown_for_store};

use super::{
    ImportError, ImportReport, MAX_STORE_FILE_BYTES, OverwriteMode, SecretPrompter,
    read_bounded_bytes, write_store_file,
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
            let converted = convert_markdown_for_store(
                &raw,
                MarkdownImportOptions {
                    harness: Harness::Claude,
                    is_root: true,
                    tag_claude_only: false,
                    force_harness_tag: None,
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
            let converted = convert_markdown_for_store(
                &raw,
                MarkdownImportOptions {
                    harness: Harness::Agy,
                    is_root: true,
                    tag_claude_only: false,
                    force_harness_tag: None,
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
            let c_shared = convert_markdown_for_store(
                &c_raw,
                MarkdownImportOptions {
                    harness: Harness::Claude,
                    is_root: true,
                    tag_claude_only: false,
                    force_harness_tag: None,
                },
            )?;
            let a_shared = convert_markdown_for_store(
                &a_raw,
                MarkdownImportOptions {
                    harness: Harness::Agy,
                    is_root: true,
                    tag_claude_only: false,
                    force_harness_tag: None,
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
                let c_tagged = convert_markdown_for_store(
                    &c_raw,
                    MarkdownImportOptions {
                        harness: Harness::Claude,
                        is_root: true,
                        tag_claude_only: false,
                        force_harness_tag: Some(Harness::Claude),
                    },
                )?;
                let a_tagged = convert_markdown_for_store(
                    &a_raw,
                    MarkdownImportOptions {
                        harness: Harness::Agy,
                        is_root: true,
                        tag_claude_only: false,
                        force_harness_tag: Some(Harness::Agy),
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

    let mut seen_claude: BTreeMap<String, (String, String)> = BTreeMap::new();
    for (name, path) in claude_files {
        let Some(raw_text) = read_markdown_utf8(&path, report)? else {
            continue;
        };
        let Some(raw) = sanitize_markdown_secrets(&path, &raw_text, prompter, report)? else {
            continue;
        };
        let converted = convert_markdown_for_store(
            &raw,
            MarkdownImportOptions {
                harness: Harness::Claude,
                is_root: false,
                tag_claude_only: false,
                force_harness_tag: None,
            },
        )?;
        seen_claude.insert(name, (raw, converted));
    }

    for (name, path) in agy_files {
        let Some(raw_text) = read_markdown_utf8(&path, report)? else {
            continue;
        };
        let Some(raw) = sanitize_markdown_secrets(&path, &raw_text, prompter, report)? else {
            continue;
        };
        let agy_converted = convert_markdown_for_store(
            &raw,
            MarkdownImportOptions {
                harness: Harness::Agy,
                is_root: false,
                tag_claude_only: false,
                force_harness_tag: None,
            },
        )?;

        if let Some((claude_raw, claude_converted)) = seen_claude.remove(&name) {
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
                let c_tagged = convert_markdown_for_store(
                    &claude_raw,
                    MarkdownImportOptions {
                        harness: Harness::Claude,
                        is_root: false,
                        tag_claude_only: false,
                        force_harness_tag: Some(Harness::Claude),
                    },
                )?;
                let a_tagged = convert_markdown_for_store(
                    &raw,
                    MarkdownImportOptions {
                        harness: Harness::Agy,
                        is_root: false,
                        tag_claude_only: false,
                        force_harness_tag: Some(Harness::Agy),
                    },
                )?;
                let agy_name = disambiguate_md_name(&name, "agy");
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

    for (name, (_, converted)) in seen_claude {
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
        let converted = convert_markdown_for_store(
            &raw,
            MarkdownImportOptions {
                harness: Harness::Claude,
                is_root: false,
                tag_claude_only: true,
                force_harness_tag: None,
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
        let converted = convert_markdown_for_store(
            &raw,
            MarkdownImportOptions {
                harness: Harness::Claude,
                is_root: false,
                tag_claude_only: true,
                force_harness_tag: None,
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

fn disambiguate_md_name(name: &str, suffix: &str) -> String {
    match name.strip_suffix(".md") {
        Some(stem) => format!("{stem}-{suffix}.md"),
        None => format!("{name}-{suffix}"),
    }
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
