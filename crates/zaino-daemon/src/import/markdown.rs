//! Markdown rules, skills, commands, and custom subagents import into the Store.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use zaino_config::{
    is_secret_value_pattern, is_valid_var_name, redact_secret_preview, suggest_var_name,
};
use zaino_harness::{FilePermissions, Harness, MarkdownImportOptions, convert_markdown_for_store};

use super::{
    ImportError, ImportReport, OverwriteMode, ReplacedSecret, SecretCandidate, SecretDecision,
    SecretPrompter, SkippedSecret, write_store_file,
};

pub(super) fn import_all_markdown(
    home_dir: &Path,
    store_root: &Path,
    overwrite: OverwriteMode,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    import_root_rules(home_dir, store_root, overwrite, prompter, report)?;
    import_topic_rules(home_dir, store_root, overwrite, prompter, report)?;
    import_skills(home_dir, store_root, overwrite, prompter, report)?;
    import_claude_commands(home_dir, store_root, overwrite, prompter, report)?;
    import_claude_agents(home_dir, store_root, overwrite, prompter, report)?;
    Ok(())
}

fn import_root_rules(
    home_dir: &Path,
    store_root: &Path,
    overwrite: OverwriteMode,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let claude_path = home_dir.join(".claude").join("CLAUDE.md");
    let agy_path = home_dir.join(".gemini").join("config").join("AGENTS.md");

    let claude_raw = read_optional_utf8(&claude_path)?
        .map(|raw| sanitize_markdown_secrets(&claude_path, &raw, prompter, report))
        .transpose()?;
    let agy_raw = read_optional_utf8(&agy_path)?
        .map(|raw| sanitize_markdown_secrets(&agy_path, &raw, prompter, report))
        .transpose()?;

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
    store_root: &Path,
    overwrite: OverwriteMode,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let claude_dir = home_dir.join(".claude").join("rules");
    let agy_dir = home_dir.join(".gemini").join("config").join("rules");

    let claude_files = collect_md_files(&claude_dir)?;
    let agy_files = collect_md_files(&agy_dir)?;

    let mut seen_claude: BTreeMap<String, (String, String)> = BTreeMap::new();
    for (name, path) in claude_files {
        let raw = sanitize_markdown_secrets(&path, &read_utf8(&path)?, prompter, report)?;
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
        let raw = sanitize_markdown_secrets(&path, &read_utf8(&path)?, prompter, report)?;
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

fn import_skills(
    home_dir: &Path,
    store_root: &Path,
    overwrite: OverwriteMode,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let claude_skills = collect_skill_dirs(&home_dir.join(".claude").join("skills"))?;
    let agy_skills = collect_skill_dirs(&home_dir.join(".gemini").join("config").join("skills"))?;

    for (name, c_dir) in &claude_skills {
        let c_files = collect_dir_tree(c_dir, &mut report.warnings)?;
        if let Some(a_dir) = agy_skills.get(name) {
            let a_files = collect_dir_tree(a_dir, &mut report.warnings)?;
            if skills_equal(c_dir, &c_files, a_dir, &a_files)? {
                write_skill_dir(
                    c_dir,
                    &c_files,
                    &store_root.join("skills").join(name),
                    None,
                    overwrite,
                    prompter,
                    report,
                )?;
            } else {
                write_skill_dir(
                    c_dir,
                    &c_files,
                    &store_root.join("skills").join(name),
                    Some(Harness::Claude),
                    overwrite,
                    prompter,
                    report,
                )?;
                write_skill_dir(
                    a_dir,
                    &a_files,
                    &store_root.join("skills").join(format!("{name}-agy")),
                    Some(Harness::Agy),
                    overwrite,
                    prompter,
                    report,
                )?;
            }
        } else {
            write_skill_dir(
                c_dir,
                &c_files,
                &store_root.join("skills").join(name),
                None,
                overwrite,
                prompter,
                report,
            )?;
        }
    }

    for (name, a_dir) in &agy_skills {
        if !claude_skills.contains_key(name) {
            let a_files = collect_dir_tree(a_dir, &mut report.warnings)?;
            write_skill_dir(
                a_dir,
                &a_files,
                &store_root.join("skills").join(name),
                None,
                overwrite,
                prompter,
                report,
            )?;
        }
    }

    Ok(())
}

pub(super) fn import_single_skill_file(
    skill_src_file: &Path,
    skill_name: &str,
    rel_path: &Path,
    harness: Harness,
    store_root: &Path,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let valid_skill_name = !skill_name.is_empty()
        && skill_name != "."
        && skill_name != ".."
        && !skill_name.contains(['/', '\\']);
    let valid_rel = !rel_path.as_os_str().is_empty()
        && rel_path
            .components()
            .all(|comp| matches!(comp, std::path::Component::Normal(_)));
    if !valid_skill_name || !valid_rel {
        return Err(ImportError::UnsupportedSingleFile {
            path: skill_src_file.to_path_buf(),
        });
    }
    if is_denylisted_skill_rel_path(rel_path) {
        report.warnings.push(format!(
            "skipped denylisted skill file: {}",
            skill_src_file.display()
        ));
        return Ok(());
    }
    let meta = fs::symlink_metadata(skill_src_file).map_err(|source| ImportError::ReadFile {
        path: skill_src_file.to_path_buf(),
        source,
    })?;
    if meta.file_type().is_symlink() {
        report.warnings.push(format!(
            "skipped symlink skill file: {}",
            skill_src_file.display()
        ));
        return Ok(());
    }
    let target = store_root.join("skills").join(skill_name).join(rel_path);
    if rel_path == Path::new("SKILL.md") {
        let raw = sanitize_markdown_secrets(
            skill_src_file,
            &read_utf8(skill_src_file)?,
            prompter,
            report,
        )?;
        let converted = convert_markdown_for_store(
            &raw,
            MarkdownImportOptions {
                harness,
                is_root: false,
                tag_claude_only: false,
                force_harness_tag: None,
            },
        )?;
        write_store_file(
            store_root,
            &target,
            converted.as_bytes(),
            FilePermissions::Default,
            OverwriteMode::Overwrite,
            report,
        )
    } else {
        let bytes = fs::read(skill_src_file).map_err(|source| ImportError::ReadFile {
            path: skill_src_file.to_path_buf(),
            source,
        })?;
        write_store_file(
            store_root,
            &target,
            &bytes,
            FilePermissions::Default,
            OverwriteMode::Overwrite,
            report,
        )
    }
}

fn write_skill_dir(
    src_dir: &Path,
    rel_files: &[PathBuf],
    dest_dir: &Path,
    force_harness: Option<Harness>,
    overwrite: OverwriteMode,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let store_root = dest_dir
        .parent()
        .and_then(Path::parent)
        .unwrap_or(dest_dir);
    for rel in rel_files {
        let src_file = src_dir.join(rel);
        let meta = fs::symlink_metadata(&src_file).map_err(|source| ImportError::ReadFile {
            path: src_file.clone(),
            source,
        })?;
        if !meta.file_type().is_file() {
            report.warnings.push(format!(
                "skipped non-regular file in skill directory: {}",
                src_file.display()
            ));
            continue;
        }
        let dest_file = dest_dir.join(rel);
        if rel == Path::new("SKILL.md") {
            let raw =
                sanitize_markdown_secrets(&src_file, &read_utf8(&src_file)?, prompter, report)?;
            let converted = convert_markdown_for_store(
                &raw,
                MarkdownImportOptions {
                    harness: force_harness.unwrap_or(Harness::Claude),
                    is_root: false,
                    tag_claude_only: false,
                    force_harness_tag: force_harness,
                },
            )?;
            write_store_file(
                store_root,
                &dest_file,
                converted.as_bytes(),
                FilePermissions::Default,
                overwrite,
                report,
            )?;
        } else {
            let bytes = fs::read(&src_file).map_err(|source| ImportError::ReadFile {
                path: src_file,
                source,
            })?;
            write_store_file(
                store_root,
                &dest_file,
                &bytes,
                FilePermissions::Default,
                overwrite,
                report,
            )?;
        }
    }
    Ok(())
}

fn skills_equal(
    c_dir: &Path,
    c_files: &[PathBuf],
    a_dir: &Path,
    a_files: &[PathBuf],
) -> Result<bool, ImportError> {
    if c_files != a_files {
        return Ok(false);
    }
    for rel in c_files {
        let c_path = c_dir.join(rel);
        let a_path = a_dir.join(rel);
        if rel == Path::new("SKILL.md") {
            let c_norm = convert_markdown_for_store(
                &read_utf8(&c_path)?,
                MarkdownImportOptions {
                    harness: Harness::Claude,
                    is_root: false,
                    tag_claude_only: false,
                    force_harness_tag: None,
                },
            )?;
            let a_norm = convert_markdown_for_store(
                &read_utf8(&a_path)?,
                MarkdownImportOptions {
                    harness: Harness::Agy,
                    is_root: false,
                    tag_claude_only: false,
                    force_harness_tag: None,
                },
            )?;
            if c_norm != a_norm {
                return Ok(false);
            }
        } else {
            let c_bytes = fs::read(&c_path).map_err(|source| ImportError::ReadFile {
                path: c_path,
                source,
            })?;
            let a_bytes = fs::read(&a_path).map_err(|source| ImportError::ReadFile {
                path: a_path,
                source,
            })?;
            if c_bytes != a_bytes {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn import_claude_commands(
    home_dir: &Path,
    store_root: &Path,
    overwrite: OverwriteMode,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let dir = home_dir.join(".claude").join("commands");
    for (name, path) in collect_md_files(&dir)? {
        let raw = sanitize_markdown_secrets(&path, &read_utf8(&path)?, prompter, report)?;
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
    home_dir: &Path,
    store_root: &Path,
    overwrite: OverwriteMode,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let dir = home_dir.join(".claude").join("agents");
    for (name, path) in collect_md_files(&dir)? {
        let raw = sanitize_markdown_secrets(&path, &read_utf8(&path)?, prompter, report)?;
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

fn collect_skill_dirs(dir: &Path) -> Result<BTreeMap<String, PathBuf>, ImportError> {
    let mut dirs = BTreeMap::new();
    if !dir.is_dir() {
        return Ok(dirs);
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
        if file_type.is_dir()
            && fs::symlink_metadata(path.join("SKILL.md"))
                .is_ok_and(|meta| meta.file_type().is_file())
            && let Some(name) = path.file_name().and_then(|s| s.to_str())
        {
            dirs.insert(name.to_owned(), path);
        }
    }
    Ok(dirs)
}

fn is_denylisted_skill_component(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    name == ".git"
        || name == "node_modules"
        || name == ".DS_Store"
        || name.starts_with(".env")
        || name.starts_with("id_")
        || lower.ends_with(".pem")
        || lower.ends_with(".key")
}

fn is_denylisted_skill_rel_path(rel_path: &Path) -> bool {
    rel_path.components().any(|comp| {
        matches!(
            comp,
            std::path::Component::Normal(part)
                if part.to_str().is_some_and(is_denylisted_skill_component)
        )
    })
}

fn collect_dir_tree(root: &Path, warnings: &mut Vec<String>) -> Result<Vec<PathBuf>, ImportError> {
    let mut out = Vec::new();
    collect_dir_tree_inner(root, root, warnings, &mut out)?;
    out.sort();
    Ok(out)
}

fn collect_dir_tree_inner(
    root: &Path,
    current: &Path,
    warnings: &mut Vec<String>,
    out: &mut Vec<PathBuf>,
) -> Result<(), ImportError> {
    for entry in fs::read_dir(current).map_err(|source| ImportError::ReadDir {
        path: current.to_path_buf(),
        source,
    })? {
        let entry = entry.map_err(|source| ImportError::ReadDir {
            path: current.to_path_buf(),
            source,
        })?;
        let file_type = entry.file_type().map_err(|source| ImportError::ReadDir {
            path: current.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        if file_type.is_symlink() {
            warnings.push(format!(
                "skipped symlink in skill directory: {}",
                path.display()
            ));
            continue;
        }
        if let Some(name) = entry.file_name().to_str()
            && is_denylisted_skill_component(name)
        {
            warnings.push(format!(
                "skipped denylisted entry in skill directory: {}",
                path.display()
            ));
            continue;
        }
        if file_type.is_dir() {
            collect_dir_tree_inner(root, &path, warnings, out)?;
        } else if file_type.is_file()
            && let Ok(rel) = path.strip_prefix(root)
        {
            out.push(rel.to_path_buf());
        }
    }
    Ok(())
}

pub(super) fn read_optional_utf8(path: &Path) -> Result<Option<String>, ImportError> {
    if !path.is_file() {
        return Ok(None);
    }
    read_utf8(path).map(Some)
}

pub(super) fn read_utf8(path: &Path) -> Result<String, ImportError> {
    fs::read_to_string(path).map_err(|source| ImportError::ReadFile {
        path: path.to_path_buf(),
        source,
    })
}

pub(super) fn sanitize_markdown_secrets(
    src_path: &Path,
    raw: &str,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<String, ImportError> {
    let file_stem = src_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("MARKDOWN");
    let mut kept_lines = Vec::new();

    for (line_idx, line) in raw.lines().enumerate() {
        let line_num = line_idx + 1;
        let field_path = format!("line {line_num}");
        let mut rebuilt = String::with_capacity(line.len());
        let mut cursor = 0usize;
        let mut drop_line = false;

        for (start, end) in whitespace_token_spans(line) {
            rebuilt.push_str(&line[cursor..start]);
            let tok = &line[start..end];
            if is_secret_value_pattern(tok) {
                let candidate = SecretCandidate {
                    source_path: src_path.to_path_buf(),
                    field_path: field_path.clone(),
                    suggested_var: suggest_var_name(file_stem, Some(&format!("LINE_{line_num}"))),
                    redacted_preview: redact_secret_preview(tok),
                };
                match prompter.confirm_secret(&candidate)? {
                    SecretDecision::ReplaceWithVar(var_name) => {
                        if !is_valid_var_name(&var_name) {
                            return Err(ImportError::InvalidVarName { name: var_name });
                        }
                        rebuilt.push_str(&format!("${{{var_name}}}"));
                        report.replaced_secrets.push(ReplacedSecret {
                            field_path: field_path.clone(),
                            var_name,
                        });
                    }
                    SecretDecision::Skip => {
                        report.skipped_secrets.push(SkippedSecret {
                            source_path: src_path.to_path_buf(),
                            field_path: field_path.clone(),
                        });
                        report.warnings.push(format!(
                            "dropped line {line_num} in {} containing secret-like value",
                            src_path.display()
                        ));
                        drop_line = true;
                        break;
                    }
                }
            } else {
                rebuilt.push_str(tok);
            }
            cursor = end;
        }

        if !drop_line {
            rebuilt.push_str(&line[cursor..]);
            kept_lines.push(rebuilt);
        }
    }

    let mut out = kept_lines.join("\n");
    if raw.ends_with('\n') && !kept_lines.is_empty() {
        out.push('\n');
    }
    Ok(out)
}

fn whitespace_token_spans(line: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut in_tok = None;
    for (idx, ch) in line.char_indices() {
        if ch.is_whitespace() {
            if let Some(start) = in_tok.take() {
                spans.push((start, idx));
            }
        } else if in_tok.is_none() {
            in_tok = Some(idx);
        }
    }
    if let Some(start) = in_tok {
        spans.push((start, line.len()));
    }
    spans
}
