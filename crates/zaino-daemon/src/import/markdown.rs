//! Markdown rules, skills, commands, and custom subagents import into the Store.

mod skills;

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
pub(super) use skills::import_single_skill_file;
use skills::import_skills;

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
    let mut in_pem_private_key = false;

    for (line_idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim_start();
        if in_pem_private_key {
            if trimmed.contains("-----END") {
                in_pem_private_key = false;
            }
            continue;
        }
        if trimmed.starts_with("-----BEGIN ") && trimmed.contains("PRIVATE KEY") {
            in_pem_private_key = true;
            continue;
        }

        let line_num = line_idx + 1;
        let field_path = format!("line {line_num}");
        let mut rebuilt = String::with_capacity(line.len());
        let mut cursor = 0usize;
        let mut drop_line = false;
        let spans = whitespace_token_spans(line);
        let auth_tokens = auth_scheme_credential_tokens(line, &spans);

        for (index, &(start, end)) in spans.iter().enumerate() {
            rebuilt.push_str(&line[cursor..start]);
            let tok = &line[start..end];
            if is_secret_value_pattern(tok) || auth_tokens[index] {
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
                        rebuilt.push_str("${");
                        rebuilt.push_str(&var_name);
                        rebuilt.push('}');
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

fn auth_scheme_credential_tokens(line: &str, spans: &[(usize, usize)]) -> Vec<bool> {
    let mut tokens = vec![false; spans.len()];
    for index in 0..spans.len().saturating_sub(1) {
        let scheme =
            line[spans[index].0..spans[index].1].trim_matches(|ch: char| !ch.is_ascii_alphabetic());
        if !scheme.eq_ignore_ascii_case("bearer") && !scheme.eq_ignore_ascii_case("basic") {
            continue;
        }
        let token = trim_auth_token(&line[spans[index + 1].0..spans[index + 1].1]);
        if looks_like_credential(token) {
            tokens[index + 1] = true;
        }
    }
    tokens
}

fn trim_auth_token(token: &str) -> &str {
    token.trim_matches(|ch: char| {
        !ch.is_ascii_alphanumeric() && !matches!(ch, '-' | '_' | '.' | '+' | '/' | '=')
    })
}

fn looks_like_credential(token: &str) -> bool {
    if token.len() < 16 || token.chars().any(char::is_whitespace) {
        return false;
    }
    let has_lower = token.chars().any(|ch| ch.is_ascii_lowercase());
    let has_upper = token.chars().any(|ch| ch.is_ascii_uppercase());
    let has_digit = token.chars().any(|ch| ch.is_ascii_digit());
    let has_symbol = token.chars().any(|ch| !ch.is_ascii_alphanumeric());
    let classes = [has_lower, has_upper, has_digit, has_symbol]
        .into_iter()
        .filter(|present| *present)
        .count();
    if classes >= 2 {
        return true;
    }
    token.split('.').count() == 3 && token.split('.').all(|segment| segment.len() >= 4)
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
