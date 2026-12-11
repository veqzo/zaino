//! Markdown rules, skills, commands, and custom subagents import into the Store.

mod skills;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use zaino_config::{
    is_only_var_refs, is_secret_key_name, is_secret_value_pattern, is_valid_var_name,
    parse_markdown_document, redact_secret_preview, suggest_var_name,
};
use zaino_harness::{FilePermissions, Harness, MarkdownImportOptions};

use super::{
    ImportError, ImportReport, MAX_STORE_FILE_BYTES, OverwriteMode, ReplacedSecret,
    SecretCandidate, SecretDecision, SecretPrompter, SkippedSecret, convert_markdown,
    read_bounded_bytes, write_store_file,
};
pub(super) use skills::import_single_skill_file;
use skills::import_skills;

const PEM_BEGIN_PREFIX: &str = "-----BEGIN ";
const PEM_END_PREFIX: &str = "-----END ";
const PEM_PRIVATE_KEY_WORD: &str = "PRIVATE KEY";
const PEM_PGP_PRIVATE_KEY_SUFFIX: &str = "PRIVATE KEY BLOCK-----";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum KeyArmorKind {
    Pem,
    Pgp,
}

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

#[derive(Clone, Copy, PartialEq, Eq)]
enum VarRefSyntax {
    ShellAndBraced,
    BracedOnly,
}

/// Rules used to judge assignment values in one source line.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ScanMode {
    /// Shell, `.env` and Markdown prose: one token after a secret-like key is a secret.
    Strict,
    /// JS/TS and other code files: only a quoted string literal (or known secret pattern) is a secret.
    Code,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AssignmentScope {
    /// Scan every line and use fence language for fenced code. Prose stays strict.
    Markdown,
    AllLines(VarRefSyntax),
}

fn support_file_var_ref_syntax(path: &Path) -> VarRefSyntax {
    if is_shell_style_file(path) {
        VarRefSyntax::ShellAndBraced
    } else {
        VarRefSyntax::BracedOnly
    }
}

fn support_file_scan_mode(path: &Path) -> ScanMode {
    if is_shell_style_file(path) || is_markdown_file(path) {
        ScanMode::Strict
    } else {
        ScanMode::Code
    }
}

fn is_shell_style_file(path: &Path) -> bool {
    if path
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|name| {
            name.eq_ignore_ascii_case("dockerfile")
                || name == ".env"
                || name == ".envrc"
                || is_shell_env_variant(name)
        })
    {
        return true;
    }
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("sh")
                || ext.eq_ignore_ascii_case("bash")
                || ext.eq_ignore_ascii_case("zsh")
                || ext.eq_ignore_ascii_case("env")
                || ext.eq_ignore_ascii_case("envrc")
                || ext.eq_ignore_ascii_case("ps1")
        })
}

fn is_markdown_file(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown"))
}

/// `.env.*` files are shell files unless the final extension names a structured format.
fn is_shell_env_variant(name: &str) -> bool {
    let Some(suffix) = name.strip_prefix(".env.") else {
        return false;
    };
    let extension = suffix.rsplit('.').next().unwrap_or(suffix);
    !matches!(
        extension.to_ascii_lowercase().as_str(),
        "json" | "yaml" | "yml" | "toml"
    )
}

pub(super) fn sanitize_markdown_secrets(
    src_path: &Path,
    raw: &str,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<Option<String>, ImportError> {
    sanitize_text_secrets(
        src_path,
        raw,
        prompter,
        report,
        AssignmentScope::Markdown,
        ScanMode::Strict,
        false,
    )
}

pub(super) fn sanitize_support_file_secrets(
    src_path: &Path,
    raw: &str,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<Option<String>, ImportError> {
    sanitize_text_secrets(
        src_path,
        raw,
        prompter,
        report,
        AssignmentScope::AllLines(support_file_var_ref_syntax(src_path)),
        support_file_scan_mode(src_path),
        true,
    )
}

fn sanitize_text_secrets(
    src_path: &Path,
    raw: &str,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
    assignment_scope: AssignmentScope,
    scan_mode: ScanMode,
    require_pem_at_start_or_inline: bool,
) -> Result<Option<String>, ImportError> {
    let file_stem = src_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("MARKDOWN");
    let lines: Vec<&str> = raw.lines().collect();
    let replaced_before = report.replaced_secrets.len();
    let mut kept_lines = Vec::new();
    let mut index = 0usize;
    // A BEGIN without an END means no later BEGIN can be terminated either.
    let mut pem_end_exhausted = false;
    // Fence state with the blockquote depth at which it opened.
    let mut open_fence: Option<(u8, usize, VarRefSyntax, ScanMode, usize)> = None;

    while index < lines.len() {
        let line = lines[index];
        if line.contains(PEM_BEGIN_PREFIX) && line.contains(PEM_PRIVATE_KEY_WORD) {
            let armor_kind = if line.contains(PEM_PGP_PRIVATE_KEY_SUFFIX) {
                KeyArmorKind::Pgp
            } else {
                KeyArmorKind::Pem
            };
            let inline_block = line.contains(PEM_END_PREFIX)
                || line
                    .find(PEM_BEGIN_PREFIX)
                    .and_then(|begin| line[begin..].split_once("\\n"))
                    .is_some_and(|(_, after_newline)| {
                        after_newline
                            .split("\\n")
                            .any(|segment| !trim_pem_candidate(segment).is_empty())
                    });
            let marker_at_start = pem_content(line).starts_with(PEM_BEGIN_PREFIX);
            if !require_pem_at_start_or_inline || marker_at_start || inline_block {
                let begin_line = index + 1;
                let field_path = format!("line {begin_line}");
                report.skipped_secrets.push(SkippedSecret {
                    source_path: src_path.to_path_buf(),
                    field_path: field_path.clone(),
                });
                let end_index = if inline_block || pem_end_exhausted {
                    None
                } else {
                    lines[index + 1..]
                        .iter()
                        .position(|candidate| candidate.contains(PEM_END_PREFIX))
                        .map(|offset| index + 1 + offset)
                };
                if inline_block {
                    report.warnings.push(format!(
                        "dropped inline PEM private key at line {begin_line} in {}",
                        src_path.display()
                    ));
                    index += 1;
                } else if let Some(end_index) = end_index {
                    report.warnings.push(format!(
                        "dropped PEM private key block starting at line {begin_line} in {}",
                        src_path.display()
                    ));
                    index = end_index + 1;
                } else {
                    pem_end_exhausted = true;
                    let mut body_start = index + 1;
                    match armor_kind {
                        KeyArmorKind::Pem => {
                            let has_headers = body_start < lines.len()
                                && pem_content(lines[body_start]).starts_with("Proc-Type:");
                            if has_headers {
                                while body_start < lines.len()
                                    && is_pem_header_line(lines[body_start], KeyArmorKind::Pem)
                                {
                                    body_start += 1;
                                }
                            }
                        }
                        KeyArmorKind::Pgp => {
                            while body_start < lines.len()
                                && is_pem_header_line(lines[body_start], KeyArmorKind::Pgp)
                            {
                                body_start += 1;
                            }
                        }
                    }
                    while body_start < lines.len() && pem_content(lines[body_start]).is_empty() {
                        body_start += 1;
                    }
                    let mut body_end = body_start;
                    while body_end < lines.len() && is_pem_body_line(lines[body_end]) {
                        body_end += 1;
                    }
                    if body_end > body_start
                        && body_end < lines.len()
                        && is_pem_tail_line(lines[body_end])
                    {
                        body_end += 1;
                    }
                    if armor_kind == KeyArmorKind::Pgp
                        && body_end > body_start
                        && body_end < lines.len()
                        && is_pgp_checksum_line(lines[body_end])
                    {
                        body_end += 1;
                    }
                    let skipped_body = body_end - body_start;
                    if skipped_body == 0 {
                        report.warnings.push(format!(
                            "dropped unterminated PEM private key marker at line {begin_line} in {}",
                            src_path.display()
                        ));
                    } else {
                        report.warnings.push(format!(
                            "dropped unterminated PEM private key marker at line {begin_line} in {} (skipped {skipped_body} base64 lines)",
                            src_path.display()
                        ));
                    }
                    index = body_end;
                }
                continue;
            }
        }

        let (scan_assignments, var_ref_syntax, line_mode) = match assignment_scope {
            AssignmentScope::AllLines(syntax) => (true, syntax, scan_mode),
            AssignmentScope::Markdown => {
                let stripped = strip_blockquote_prefixes(line);
                let depth = blockquote_depth(line);
                if let Some((fence_char, min_len, fence_syntax, fence_mode, fence_depth)) =
                    open_fence
                    && depth >= fence_depth
                {
                    if is_fence_close(stripped, fence_char, min_len) {
                        open_fence = None;
                        (false, VarRefSyntax::BracedOnly, ScanMode::Strict)
                    } else {
                        (true, fence_syntax, fence_mode)
                    }
                } else {
                    // A fence cannot outlive the blockquote container it opened in.
                    open_fence = None;
                    if let Some((fence_char, min_len, fence_syntax, fence_mode)) =
                        parse_fence_open(stripped)
                    {
                        open_fence = Some((fence_char, min_len, fence_syntax, fence_mode, depth));
                        (false, VarRefSyntax::BracedOnly, ScanMode::Strict)
                    } else {
                        // Markdown prose is strict even without a fence.
                        (true, VarRefSyntax::BracedOnly, ScanMode::Strict)
                    }
                }
            }
        };

        let line_num = index + 1;
        let field_path = format!("line {line_num}");
        let mut rebuilt = String::with_capacity(line.len());
        let mut cursor = 0usize;
        let spans = whitespace_token_spans(line);
        let auth_tokens = auth_scheme_credential_tokens(line, &spans, var_ref_syntax);
        let assignment_values = if scan_assignments {
            assignment_secret_values(line, &spans, var_ref_syntax, line_mode)
        } else {
            Vec::new()
        };

        let mut assignment_cursor = 0usize;
        let mut skip_until_token = 0usize;
        for (token_index, &(start, end)) in spans.iter().enumerate() {
            if token_index < skip_until_token {
                continue;
            }
            rebuilt.push_str(&line[cursor..start]);
            let tok = &line[start..end];
            while assignment_cursor < assignment_values.len()
                && assignment_values[assignment_cursor].token_index < token_index
            {
                assignment_cursor += 1;
            }
            if assignment_cursor < assignment_values.len()
                && assignment_values[assignment_cursor].token_index == token_index
            {
                let mut tok_cursor = start;
                let mut span_end_token = token_index;
                while assignment_cursor < assignment_values.len()
                    && assignment_values[assignment_cursor].token_index <= span_end_token
                {
                    let assignment = assignment_values[assignment_cursor];
                    assignment_cursor += 1;
                    span_end_token = span_end_token.max(assignment.end_token_index);
                    let value = &line[assignment.value_start..assignment.value_end];
                    let candidate = SecretCandidate {
                        source_path: src_path.to_path_buf(),
                        field_path: field_path.clone(),
                        suggested_var: suggest_var_name(
                            file_stem,
                            Some(&format!("LINE_{line_num}")),
                        ),
                        redacted_preview: redact_secret_preview(value),
                    };
                    rebuilt.push_str(&line[tok_cursor..assignment.value_start]);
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
                            report.replaced_secrets.truncate(replaced_before);
                            report.skipped_secrets.push(SkippedSecret {
                                source_path: src_path.to_path_buf(),
                                field_path: field_path.clone(),
                            });
                            report.skipped_files.push(src_path.to_path_buf());
                            report.warnings.push(format!(
                                "skipped {} (unreplaced secret-like value at line {line_num})",
                                src_path.display()
                            ));
                            return Ok(None);
                        }
                    }
                    tok_cursor = assignment.value_end;
                }
                let span_end = spans[span_end_token].1;
                rebuilt.push_str(&line[tok_cursor..span_end]);
                cursor = span_end;
                skip_until_token = span_end_token + 1;
                continue;
            }
            if is_secret_value_pattern(tok) || auth_tokens[token_index] {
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
                        report.replaced_secrets.truncate(replaced_before);
                        report.skipped_secrets.push(SkippedSecret {
                            source_path: src_path.to_path_buf(),
                            field_path: field_path.clone(),
                        });
                        report.skipped_files.push(src_path.to_path_buf());
                        report.warnings.push(format!(
                            "skipped {} (unreplaced secret-like value at line {line_num})",
                            src_path.display()
                        ));
                        return Ok(None);
                    }
                }
            } else {
                rebuilt.push_str(tok);
            }
            cursor = end;
        }

        rebuilt.push_str(&line[cursor..]);
        kept_lines.push(rebuilt);
        index += 1;
    }

    let mut out = kept_lines.join("\n");
    if raw.ends_with('\n') && !kept_lines.is_empty() {
        out.push('\n');
    }
    Ok(Some(out))
}

fn strip_blockquote_prefixes(mut line: &str) -> &str {
    loop {
        let trimmed = line.trim_start_matches([' ', '\t']);
        if let Some(rest) = trimmed.strip_prefix('>') {
            // In CommonMark, one optional space after `>` is part of the quote marker;
            // remaining spaces belong to content indentation (e.g. `>     code`).
            line = rest.strip_prefix(' ').unwrap_or(rest);
        } else {
            return line;
        }
    }
}

fn blockquote_depth(mut line: &str) -> usize {
    let mut depth = 0usize;
    loop {
        let trimmed = line.trim_start_matches([' ', '\t']);
        let Some(rest) = trimmed.strip_prefix('>') else {
            return depth;
        };
        depth += 1;
        line = rest.strip_prefix(' ').unwrap_or(rest);
    }
}

fn parse_fence_open(line: &str) -> Option<(u8, usize, VarRefSyntax, ScanMode)> {
    let rest = line.trim_start_matches([' ', '\t']);
    let first = *rest.as_bytes().first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let len = rest.bytes().take_while(|&b| b == first).count();
    if len < 3 {
        return None;
    }
    let info = &rest[len..];
    if first == b'`' && info.as_bytes().contains(&b'`') {
        return None;
    }
    Some((
        first,
        len,
        fence_var_ref_syntax(info),
        fence_scan_mode(info),
    ))
}

fn fence_scan_mode(info: &str) -> ScanMode {
    let Some(lang) = info.split_whitespace().next() else {
        // An unlabeled snippet keeps the strict Markdown rules.
        return ScanMode::Strict;
    };
    if matches!(
        lang.to_ascii_lowercase().as_str(),
        "js" | "javascript" | "mjs" | "cjs" | "ts" | "typescript" | "tsx" | "jsx"
    ) {
        ScanMode::Code
    } else {
        ScanMode::Strict
    }
}

fn fence_var_ref_syntax(info: &str) -> VarRefSyntax {
    let Some(lang) = info.split_whitespace().next() else {
        return VarRefSyntax::BracedOnly;
    };
    if matches!(
        lang.to_ascii_lowercase().as_str(),
        "sh" | "bash" | "shell" | "zsh" | "console" | "env" | "dotenv" | "powershell" | "ps1"
    ) {
        VarRefSyntax::ShellAndBraced
    } else {
        VarRefSyntax::BracedOnly
    }
}

fn is_fence_close(line: &str, fence_char: u8, min_len: usize) -> bool {
    let rest = line.trim_start_matches([' ', '\t']);
    let len = rest.bytes().take_while(|&b| b == fence_char).count();
    if len < min_len {
        return false;
    }
    rest[len..].bytes().all(|b| matches!(b, b' ' | b'\t'))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AuthScheme {
    Bearer,
    Basic,
}

fn pem_content(line: &str) -> &str {
    let mut content = line.trim();
    while let Some(rest) = content.strip_prefix('>') {
        content = rest.trim_start();
    }
    content
}

pub(super) fn trim_pem_candidate(line: &str) -> &str {
    let mut candidate = pem_content(line);
    loop {
        let trimmed = candidate.trim_matches(|ch: char| {
            ch.is_whitespace() || matches!(ch, '"' | '\'' | '`' | '+' | ',' | ';')
        });
        let next = trimmed
            .strip_suffix("\\n")
            .or_else(|| trimmed.strip_suffix("\\r"))
            .unwrap_or(trimmed);
        if next.len() == candidate.len() {
            return next;
        }
        candidate = next;
    }
}

pub(super) fn is_pem_header_line(line: &str, kind: KeyArmorKind) -> bool {
    let content = trim_pem_candidate(line);
    let prefixes: &[&str] = match kind {
        KeyArmorKind::Pem => &["Proc-Type:", "DEK-Info:", "Comment:"],
        KeyArmorKind::Pgp => &["Version:", "Comment:", "Hash:", "Charset:", "MessageID:"],
    };
    prefixes.iter().any(|prefix| {
        content
            .strip_prefix(prefix)
            .is_some_and(|value| !value.trim().is_empty())
    })
}

pub(super) fn is_pem_body_line(line: &str) -> bool {
    let trimmed = trim_pem_candidate(line);
    trimmed.len() >= 16 && is_base64_text(trimmed)
}

fn is_pem_tail_line(line: &str) -> bool {
    let trimmed = trim_pem_candidate(line);
    (1..16).contains(&trimmed.len()) && is_base64_text(trimmed)
}

fn is_pgp_checksum_line(line: &str) -> bool {
    let trimmed = trim_pem_candidate(line);
    trimmed.len() == 5 && trimmed.starts_with('=') && is_base64_text(&trimmed[1..])
}

fn is_base64_text(text: &str) -> bool {
    text.bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'='))
}

fn auth_scheme_token(token: &str) -> Option<AuthScheme> {
    let lower = token.to_ascii_lowercase();
    for (scheme, kind) in [("bearer", AuthScheme::Bearer), ("basic", AuthScheme::Basic)] {
        let Some(prefix) = lower.strip_suffix(scheme) else {
            continue;
        };
        if prefix.is_empty()
            || prefix
                .chars()
                .next_back()
                .is_some_and(|ch| !ch.is_alphanumeric())
        {
            return Some(kind);
        }
    }
    None
}

fn auth_scheme_credential_tokens(
    line: &str,
    spans: &[(usize, usize)],
    var_ref_syntax: VarRefSyntax,
) -> Vec<bool> {
    let mut tokens = vec![false; spans.len()];
    for index in 0..spans.len().saturating_sub(1) {
        let Some(scheme) = auth_scheme_token(&line[spans[index].0..spans[index].1]) else {
            continue;
        };
        let raw = &line[spans[index + 1].0..spans[index + 1].1];
        if is_placeholder_or_var(raw, var_ref_syntax) {
            continue;
        }
        let token = trim_auth_token(trim_token_suffix(raw));
        let credential = match scheme {
            AuthScheme::Bearer => looks_like_bearer_credential(token),
            AuthScheme::Basic => looks_like_basic_credential(token),
        };
        if credential {
            tokens[index + 1] = true;
        }
    }
    tokens
}

fn is_placeholder_or_var(raw: &str, var_ref_syntax: VarRefSyntax) -> bool {
    let single_quoted = raw.starts_with('\'');
    let candidate = trim_token_suffix(raw);
    is_placeholder_or_var_inner(candidate, single_quoted, var_ref_syntax)
}

fn is_placeholder_or_var_inner(
    candidate: &str,
    single_quoted: bool,
    var_ref_syntax: VarRefSyntax,
) -> bool {
    if let Some(inner) = candidate
        .strip_prefix('<')
        .and_then(|rest| rest.strip_suffix('>'))
    {
        return !inner.is_empty() && !inner.contains(['<', '>']);
    }
    if single_quoted {
        return false;
    }
    if var_ref_syntax == VarRefSyntax::ShellAndBraced
        && let Some(name) = candidate.strip_prefix('$')
        && is_valid_var_name(name)
    {
        return true;
    }
    is_only_var_refs(candidate)
}

#[derive(Clone, Copy)]
struct AssignmentValue {
    token_index: usize,
    end_token_index: usize,
    value_start: usize,
    value_end: usize,
}

fn token_index_for_byte(spans: &[(usize, usize)], start_token: usize, byte_pos: usize) -> usize {
    let mut idx = start_token;
    while idx + 1 < spans.len() && byte_pos > spans[idx].1 {
        idx += 1;
    }
    idx
}

fn assignment_secret_values(
    line: &str,
    spans: &[(usize, usize)],
    var_ref_syntax: VarRefSyntax,
    scan_mode: ScanMode,
) -> Vec<AssignmentValue> {
    let mut values = Vec::new();
    let mut exhausted_quotes = 0u8;
    let mut skip_until_token = 0usize;
    for (index, &(start, end)) in spans.iter().enumerate() {
        if index < skip_until_token {
            continue;
        }
        // Skip tokens already claimed as the RHS of a preceding `name =` or `name :` token.
        if values
            .last()
            .is_some_and(|last: &AssignmentValue| last.end_token_index >= index)
        {
            continue;
        }
        let token = &line[start..end];
        if matches!(token, "=" | ":" | ":=") {
            if let Some(prev_index) = index.checked_sub(1)
                && let Some(&(name_start, name_end)) = spans.get(prev_index)
                && let Some(&(value_start, value_end)) = spans.get(index + 1)
                && let Some((trimmed_start, trimmed_end)) =
                    trimmed_assignment_value(line, value_start, value_end, &mut exhausted_quotes)
            {
                let end_token_index = token_index_for_byte(spans, index + 1, trimmed_end);
                if is_secret_assignment(
                    &line[name_start..name_end],
                    &line[trimmed_start..trimmed_end],
                    &line[value_start..value_end],
                    quote_kind_of(&line[value_start..value_end]),
                    scan_mode,
                    spans.get(end_token_index + 1).map(|&(s, e)| &line[s..e]),
                    var_ref_syntax,
                ) {
                    values.push(AssignmentValue {
                        token_index: index + 1,
                        end_token_index,
                        value_start: trimmed_start,
                        value_end: trimmed_end,
                    });
                    skip_until_token = end_token_index + 1;
                    if trimmed_end + 1 < spans[end_token_index].1 {
                        scan_inline_assignments(
                            line,
                            spans,
                            end_token_index,
                            trimmed_end + 1,
                            spans[end_token_index].1,
                            var_ref_syntax,
                            scan_mode,
                            &mut exhausted_quotes,
                            &mut values,
                        );
                        if let Some(last) = values.last()
                            && last.end_token_index >= skip_until_token
                        {
                            skip_until_token = last.end_token_index + 1;
                        }
                    }
                }
            }
            continue;
        }
        if let Some(name) = token
            .strip_suffix(":=")
            .or_else(|| token.strip_suffix(':'))
            .or_else(|| token.strip_suffix('='))
            && !name.is_empty()
            && !name.contains([':', '='])
        {
            if let Some(&(value_start, value_end)) = spans.get(index + 1)
                && let Some((trimmed_start, trimmed_end)) =
                    trimmed_assignment_value(line, value_start, value_end, &mut exhausted_quotes)
            {
                let end_token_index = token_index_for_byte(spans, index + 1, trimmed_end);
                if is_secret_assignment(
                    name,
                    &line[trimmed_start..trimmed_end],
                    &line[value_start..value_end],
                    quote_kind_of(&line[value_start..value_end]),
                    scan_mode,
                    spans.get(end_token_index + 1).map(|&(s, e)| &line[s..e]),
                    var_ref_syntax,
                ) {
                    values.push(AssignmentValue {
                        token_index: index + 1,
                        end_token_index,
                        value_start: trimmed_start,
                        value_end: trimmed_end,
                    });
                    skip_until_token = end_token_index + 1;
                    if trimmed_end + 1 < spans[end_token_index].1 {
                        scan_inline_assignments(
                            line,
                            spans,
                            end_token_index,
                            trimmed_end + 1,
                            spans[end_token_index].1,
                            var_ref_syntax,
                            scan_mode,
                            &mut exhausted_quotes,
                            &mut values,
                        );
                        if let Some(last) = values.last()
                            && last.end_token_index >= skip_until_token
                        {
                            skip_until_token = last.end_token_index + 1;
                        }
                    }
                }
            }
            continue;
        }
        scan_inline_assignments(
            line,
            spans,
            index,
            start,
            end,
            var_ref_syntax,
            scan_mode,
            &mut exhausted_quotes,
            &mut values,
        );
        while let Some(last) = values.last().copied()
            && last.end_token_index > index
        {
            let tail_token = last.end_token_index;
            skip_until_token = tail_token + 1;
            if last.value_end + 1 < spans[tail_token].1 {
                let before_len = values.len();
                scan_inline_assignments(
                    line,
                    spans,
                    tail_token,
                    last.value_end + 1,
                    spans[tail_token].1,
                    var_ref_syntax,
                    scan_mode,
                    &mut exhausted_quotes,
                    &mut values,
                );
                if values.len() > before_len {
                    continue;
                }
            }
            break;
        }
    }
    values
}

#[expect(
    clippy::too_many_arguments,
    reason = "inline assignment scanner needs line slice, span range, syntax mode, and output accumulators"
)]
fn scan_inline_assignments(
    line: &str,
    spans: &[(usize, usize)],
    token_index: usize,
    start: usize,
    end: usize,
    var_ref_syntax: VarRefSyntax,
    scan_mode: ScanMode,
    exhausted_quotes: &mut u8,
    values: &mut Vec<AssignmentValue>,
) {
    let token = &line[start..end];
    let bytes = token.as_bytes();
    let mut seg_start = 0usize;
    let mut pos = 0usize;
    let mut in_quote: Option<u8> = None;

    while pos < bytes.len() {
        let byte = bytes[pos];
        if let Some(quote) = in_quote {
            if byte == b'\\' && pos + 1 < bytes.len() {
                pos += 2;
                continue;
            }
            if byte == quote {
                in_quote = None;
            }
            pos += 1;
            continue;
        }

        if (byte == b'"' || byte == b'\'')
            && (pos == seg_start
                || matches!(
                    bytes[pos - 1],
                    b'{' | b'[' | b'(' | b',' | b';' | b'=' | b':'
                ))
        {
            in_quote = Some(byte);
            pos += 1;
            continue;
        }

        if byte == b',' || byte == b';' {
            pos += 1;
            seg_start = pos;
            continue;
        }

        if byte != b'=' && byte != b':' {
            pos += 1;
            continue;
        }

        let name = &token[seg_start..pos];
        let val_rel_start = if byte == b':' && bytes.get(pos + 1) == Some(&b'=') {
            pos + 2
        } else {
            pos + 1
        };
        if val_rel_start >= bytes.len() {
            break;
        }

        let (raw_end, next_pos) =
            inline_value_bounds(&token[val_rel_start..], val_rel_start, *exhausted_quotes);
        if let Some((trimmed_start, trimmed_end)) = trimmed_assignment_value(
            line,
            start + val_rel_start,
            start + raw_end,
            exhausted_quotes,
        ) {
            let end_token_index = token_index_for_byte(spans, token_index, trimmed_end);
            if is_secret_assignment(
                name,
                &line[trimmed_start..trimmed_end],
                &line[start + val_rel_start..start + raw_end],
                quote_kind_of(&line[start + val_rel_start..start + raw_end]),
                scan_mode,
                spans.get(end_token_index + 1).map(|&(s, e)| &line[s..e]),
                var_ref_syntax,
            ) {
                values.push(AssignmentValue {
                    token_index,
                    end_token_index,
                    value_start: trimmed_start,
                    value_end: trimmed_end,
                });
                if trimmed_end > end {
                    break;
                }
            }
        }
        pos = next_pos;
        seg_start = next_pos;
    }
}

fn inline_value_bounds(rest: &str, offset: usize, exhausted_quotes: u8) -> (usize, usize) {
    let bytes = rest.as_bytes();
    if let Some(&quote) = bytes.first().filter(|&&b| b == b'"' || b == b'\'') {
        let quote_bit = if quote == b'"' { 1 } else { 2 };
        if (exhausted_quotes & quote_bit) == 0
            && let Some(close_idx) = find_unescaped_quote(&rest[1..], quote)
        {
            let end = offset + 1 + close_idx + 1;
            return (end, end);
        }
    }
    let rel_end = rest.find([',', ';']).unwrap_or(rest.len());
    let next = if rel_end < rest.len() {
        offset + rel_end + 1
    } else {
        offset + rel_end
    };
    (offset + rel_end, next)
}

fn find_unescaped_quote(raw: &str, quote: u8) -> Option<usize> {
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == quote {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn trimmed_assignment_value(
    line: &str,
    start: usize,
    end: usize,
    exhausted_quotes: &mut u8,
) -> Option<(usize, usize)> {
    let raw = &line[start..end];
    if let Some(quote) = raw.bytes().next().filter(|&b| b == b'"' || b == b'\'') {
        let quote_bit = if quote == b'"' { 1 } else { 2 };
        if (*exhausted_quotes & quote_bit) == 0 {
            if let Some(close_idx) = find_unescaped_quote(&line[start + 1..], quote) {
                if close_idx == 0 {
                    return None;
                }
                return Some((start + 1, start + 1 + close_idx));
            }
            *exhausted_quotes |= quote_bit;
        }
    }
    let pre_trimmed = if raw.contains('{') {
        raw
    } else {
        raw.trim_end_matches(['}', ']'])
    };
    let trimmed = trim_token_suffix(pre_trimmed);
    if trimmed.is_empty() {
        return None;
    }
    let offset = raw.find(trimmed)?;
    Some((start + offset, start + offset + trimmed.len()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QuoteKind {
    Unquoted,
    SingleQuoted,
    DoubleQuoted,
}

fn quote_kind_of(raw_value: &str) -> QuoteKind {
    if raw_value.starts_with('\'') {
        QuoteKind::SingleQuoted
    } else if raw_value.starts_with('"') {
        QuoteKind::DoubleQuoted
    } else {
        QuoteKind::Unquoted
    }
}

fn is_secret_assignment(
    name: &str,
    value: &str,
    raw_value: &str,
    quote_kind: QuoteKind,
    scan_mode: ScanMode,
    next_token: Option<&str>,
    var_ref_syntax: VarRefSyntax,
) -> bool {
    let name = name
        .trim_start_matches(['{', '[', '(', ',', ';', '"', '\'', '-'])
        .trim_end_matches(['"', '\'', '?']);
    if name.is_empty() || is_lookalike_assignment_name(name) {
        return false;
    }
    if is_key_name_lookalike(name) && is_plain_identifier(value) {
        return false;
    }
    let is_pin = name.eq_ignore_ascii_case("pin");
    if !(is_secret_key_name(name) || is_pin) {
        return false;
    }
    if is_pin {
        // A PIN key is a secret only when its value consists of digits.
        return !value.is_empty() && value.chars().all(|ch| ch.is_ascii_digit());
    }
    assignment_value_is_secret(
        value,
        raw_value,
        quote_kind,
        scan_mode,
        next_token,
        var_ref_syntax,
    )
}

fn is_lookalike_assignment_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("max_")
        || lower.starts_with("min_")
        || lower.ends_with("_count")
        || lower.ends_with("_limit")
        || lower.ends_with("_size")
}

fn is_key_name_lookalike(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "sort_key" | "cache_key" | "primary_key" | "foreign_key" | "partition_key"
    )
}

fn is_plain_identifier(value: &str) -> bool {
    let value = value.trim_matches(|ch| ch == '"' || ch == '\'');
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    value.chars().count() <= 64
        && (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn assignment_value_is_secret(
    value: &str,
    raw_value: &str,
    quote_kind: QuoteKind,
    scan_mode: ScanMode,
    next_token: Option<&str>,
    var_ref_syntax: VarRefSyntax,
) -> bool {
    let quoted = !matches!(quote_kind, QuoteKind::Unquoted);
    let single_quoted = matches!(quote_kind, QuoteKind::SingleQuoted);
    if value.is_empty()
        || value.contains(['<', '>'])
        || is_placeholder_or_var_inner(value, single_quoted, var_ref_syntax)
        || value.eq_ignore_ascii_case("Bearer")
        || value.eq_ignore_ascii_case("Basic")
        || is_placeholder_word(value)
    {
        return false;
    }
    if is_secret_value_pattern(value) {
        return true;
    }
    match scan_mode {
        ScanMode::Code => {
            // Identifiers, member access, calls, and template expressions are code, not secrets.
            if !quoted || value.chars().any(char::is_whitespace) {
                return false;
            }
        }
        ScanMode::Strict => {
            if !quoted {
                if value.contains(['(', '[', '{']) || is_qualified_identifier(value) {
                    return false;
                }
                // An unquoted token followed by a plain word reads as prose (`key = descriptive slug`).
                // Trailing punctuation or a following command/comment still ends the value.
                let ends_with_punctuation = raw_value
                    .chars()
                    .last()
                    .is_some_and(is_trailing_token_punctuation);
                if next_token.is_some_and(is_auth_scheme_word) {
                    return false;
                }
                if !ends_with_punctuation && next_token.is_some_and(starts_with_prose_word) {
                    return false;
                }
            }
            // Quoted strict literals may contain spaces and remain secrets.
        }
    }
    value.chars().count() >= 6
}

fn starts_with_prose_word(token: &str) -> bool {
    token
        .chars()
        .next()
        .is_some_and(|ch| ch.is_alphabetic() || ch == '_')
}

fn is_auth_scheme_word(token: &str) -> bool {
    token.eq_ignore_ascii_case("Bearer") || token.eq_ignore_ascii_case("Basic")
}

fn is_qualified_identifier(value: &str) -> bool {
    let mut parts = value.split('.');
    let (Some(left), Some(right)) = (parts.next(), parts.next()) else {
        return false;
    };
    parts.next().is_none()
        && !left.is_empty()
        && right
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_')
        && left
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        && right
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn is_placeholder_word(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.starts_with("your_") || lower.starts_with("your-")
}

fn trim_token_suffix(raw: &str) -> &str {
    let mut token = raw.trim_matches(|ch| ch == '"' || ch == '\'');
    loop {
        token = token.trim_end_matches(is_trailing_token_punctuation);
        // Drop each trailing HTML tag such as `</code>` before judging the token.
        let Some(start) = token
            .strip_suffix('>')
            .and_then(|prefix| prefix.rfind('<'))
            .filter(|start| *start > 0)
        else {
            return token;
        };
        token = &token[..start];
    }
}

fn is_trailing_token_punctuation(ch: char) -> bool {
    matches!(ch, '.' | ',' | ';' | ':' | ')' | ']' | '`' | '"' | '\'')
}

fn trim_auth_token(token: &str) -> &str {
    token.trim_matches(|ch: char| {
        !ch.is_ascii_alphanumeric() && !matches!(ch, '-' | '_' | '.' | '+' | '/' | '=')
    })
}

fn looks_like_bearer_credential(token: &str) -> bool {
    if token.len() < 16 || token.chars().any(char::is_whitespace) {
        return false;
    }
    is_jwt_shape(token) || token.chars().any(|ch| ch.is_ascii_digit())
}

fn looks_like_basic_credential(token: &str) -> bool {
    use base64::Engine as _;
    let engine = base64::engine::general_purpose::STANDARD;
    let decoded = engine
        .decode(token)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(token));
    let Ok(bytes) = decoded else {
        return false;
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return false;
    };
    let Some((user, password)) = text.split_once(':') else {
        return false;
    };
    (!user.is_empty() || !password.is_empty()) && !text.chars().any(char::is_control)
}

fn is_jwt_shape(token: &str) -> bool {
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

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{
        ImportError, ImportReport, SecretCandidate, SecretDecision, SecretPrompter,
        sanitize_support_file_secrets,
    };

    struct ReplacePrompter;

    impl SecretPrompter for ReplacePrompter {
        fn confirm_secret(
            &mut self,
            candidate: &SecretCandidate,
        ) -> Result<SecretDecision, ImportError> {
            Ok(SecretDecision::ReplaceWithVar(
                candidate.suggested_var.clone(),
            ))
        }
    }

    #[test]
    fn env_variant_shell_match_excludes_structured_extensions() {
        let mut report = ImportReport::default();
        let mut prompter = ReplacePrompter;

        let json = sanitize_support_file_secrets(
            Path::new(".env.json"),
            "{\n  \"password\": \"$Summer2024\"\n}\n",
            &mut prompter,
            &mut report,
        )
        .expect("sanitize .env.json")
        .expect(".env.json should not be skipped");
        assert!(!json.contains("$Summer2024"), ".env.json leaked:\n{json}");

        let local = sanitize_support_file_secrets(
            Path::new(".env.local"),
            "TOKEN=$TOKEN\n",
            &mut prompter,
            &mut report,
        )
        .expect("sanitize .env.local")
        .expect(".env.local should not be skipped");
        assert!(
            local.contains("TOKEN=$TOKEN"),
            ".env.local lost shell ref:\n{local}"
        );
    }
}
