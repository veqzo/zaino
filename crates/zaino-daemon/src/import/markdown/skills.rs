//! Skill directory and single-file skill import into the Store.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use zaino_harness::{FilePermissions, Harness, MarkdownImportOptions, NativeTargetKind};

use super::super::{
    ImportError, ImportReport, ImportSource, MAX_STORE_FILE_BYTES, OverwriteMode, SecretPrompter,
    convert_markdown, read_bounded_bytes, write_store_file,
};
use super::{
    KeyArmorKind, is_pem_body_line, is_pem_header_line, read_utf8, sanitize_markdown_secrets,
    sanitize_support_file_secrets, trim_pem_candidate,
};

const PEM_BEGIN_PREFIX: &str = "-----BEGIN ";
const PEM_PRIVATE_KEY_SUFFIX: &str = "PRIVATE KEY-----";
const PEM_PGP_PRIVATE_KEY_SUFFIX: &str = "PRIVATE KEY BLOCK-----";

pub(super) fn import_skills(
    home_dir: &Path,
    claude: &zaino_harness::ClaudePaths,
    store_root: &Path,
    overwrite: OverwriteMode,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let claude_skills = collect_skill_dirs(&claude.root_dir.join("skills"))?;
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
                    None,
                    overwrite,
                    prompter,
                    report,
                )?;
                write_skill_dir(
                    a_dir,
                    &a_files,
                    &store_root
                        .join("skills")
                        .join(super::disambiguate_store_name(name, "agy")),
                    Some(Harness::Agy),
                    Some(name),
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
                None,
                overwrite,
                prompter,
                report,
            )?;
        }
    }

    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "single-file skill import needs the native identity, resolved Store target, Adopt state, and report state"
)]
pub(in super::super) fn import_single_skill_file(
    source: ImportSource<'_>,
    skill_name: &str,
    rel_path: &Path,
    harness: Harness,
    store_dir: &Path,
    store_root: &Path,
    kind: Option<&NativeTargetKind>,
    adopt: super::super::AdoptContext<'_>,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let skill_src_file = source.path;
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
    if source.bytes.len() as u64 > MAX_STORE_FILE_BYTES {
        report.warnings.push(format!(
            "skipped oversized skill file: {}",
            skill_src_file.display()
        ));
        return Ok(());
    }
    let variant = store_dir != store_root.join("skills").join(skill_name);
    let target = store_dir.join(rel_path);
    if rel_path == Path::new("SKILL.md") {
        let Some(raw) =
            sanitize_markdown_secrets(skill_src_file, source.text()?, prompter, report)?
        else {
            return Ok(());
        };
        let opts = if variant {
            super::variant_markdown_options(skill_name, harness)
        } else {
            MarkdownImportOptions {
                harness,
                is_root: false,
                tag_claude_only: false,
                force_harness_tag: None,
                native_name: None,
            }
        };
        let converted = super::super::merge_or_convert_markdown_for_store(
            skill_src_file,
            store_root,
            &target,
            &raw,
            &opts,
            kind,
            adopt,
        )?;
        let converted = if adopt.tracked_sources.is_none() {
            super::preserve_existing_routing(&converted, &target)?
        } else {
            converted
        };
        write_store_file(
            store_root,
            &target,
            converted.as_bytes(),
            FilePermissions::Default,
            OverwriteMode::Overwrite,
            report,
        )
    } else {
        match sanitize_skill_support_bytes(skill_src_file, source.bytes, prompter, report)? {
            Some(bytes) => write_store_file(
                store_root,
                &target,
                &bytes,
                FilePermissions::Default,
                OverwriteMode::Overwrite,
                report,
            ),
            None => Ok(()),
        }
    }
}

fn sanitize_skill_support_file(
    path: &Path,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<Option<Vec<u8>>, ImportError> {
    let Some(bytes) =
        read_bounded_bytes(path, MAX_STORE_FILE_BYTES).map_err(|source| ImportError::ReadFile {
            path: path.to_path_buf(),
            source,
        })?
    else {
        report.warnings.push(format!(
            "skipped oversized skill support file: {}",
            path.display()
        ));
        return Ok(None);
    };
    sanitize_skill_support_bytes(path, &bytes, prompter, report)
}

fn sanitize_skill_support_bytes(
    path: &Path,
    bytes: &[u8],
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<Option<Vec<u8>>, ImportError> {
    if bytes.len() as u64 > MAX_STORE_FILE_BYTES {
        report.warnings.push(format!(
            "skipped oversized skill support file: {}",
            path.display()
        ));
        return Ok(None);
    }
    let Ok(raw) = std::str::from_utf8(bytes) else {
        report.warnings.push(format!(
            "skipped non-UTF-8 skill support file: {}",
            path.display()
        ));
        return Ok(None);
    };
    if contains_pem_private_key_block(raw) {
        report.warnings.push(format!(
            "skipped PEM private key skill support file: {}",
            path.display()
        ));
        return Ok(None);
    }
    let replaced_before = report.replaced_secrets.len();
    let skipped_before = report.skipped_secrets.len();
    let Some(sanitized) = sanitize_support_file_secrets(path, raw, prompter, report)? else {
        return Ok(None);
    };
    if report.replaced_secrets.len() == replaced_before
        && report.skipped_secrets.len() == skipped_before
    {
        return Ok(Some(bytes.to_vec()));
    }
    Ok(Some(sanitized.into_bytes()))
}

fn contains_pem_private_key_block(raw: &str) -> bool {
    let lines: Vec<&str> = raw.lines().collect();
    for (index, line) in lines.iter().enumerate() {
        let Some(begin) = line.find(PEM_BEGIN_PREFIX) else {
            continue;
        };
        let Some((marker_end, armor_kind)) = find_private_key_marker_end(&line[begin..]) else {
            continue;
        };
        let after_marker = &line[begin + marker_end..];
        if let Some(escaped) = after_marker
            .find("\\n")
            .map(|offset| &after_marker[offset + 2..])
            && escaped
                .split("\\n")
                .map(trim_pem_candidate)
                .find(|segment| !segment.is_empty())
                .is_some_and(|segment| {
                    is_pem_header_line(segment, armor_kind) || is_pem_body_line(segment)
                })
        {
            return true;
        }
        let Some(next) = lines[index + 1..]
            .iter()
            .map(|candidate| trim_pem_candidate(candidate))
            .find(|candidate| !candidate.is_empty())
        else {
            return false;
        };
        if is_pem_header_line(next, armor_kind) || is_pem_body_line(next) {
            return true;
        }
    }
    false
}

fn find_private_key_marker_end(line: &str) -> Option<(usize, KeyArmorKind)> {
    [
        (PEM_PRIVATE_KEY_SUFFIX, KeyArmorKind::Pem),
        (PEM_PGP_PRIVATE_KEY_SUFFIX, KeyArmorKind::Pgp),
    ]
    .into_iter()
    .filter_map(|(suffix, kind)| line.find(suffix).map(|pos| (pos + suffix.len(), kind)))
    .min_by_key(|(end, _)| *end)
}

#[expect(
    clippy::too_many_arguments,
    reason = "private skill directory writer passes source, target, variant metadata, and output state"
)]
fn write_skill_dir(
    src_dir: &Path,
    rel_files: &[PathBuf],
    dest_dir: &Path,
    force_harness: Option<Harness>,
    native_name: Option<&str>,
    overwrite: OverwriteMode,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let store_root = dest_dir.parent().and_then(Path::parent).unwrap_or(dest_dir);
    let skill_md_index = rel_files
        .iter()
        .position(|rel| rel == Path::new("SKILL.md"));
    let ordered_indices = skill_md_index
        .into_iter()
        .chain((0..rel_files.len()).filter(move |&idx| Some(idx) != skill_md_index));

    for idx in ordered_indices {
        let rel = &rel_files[idx];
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
            let Some(skill_bytes) =
                read_bounded_bytes(&src_file, MAX_STORE_FILE_BYTES).map_err(|source| {
                    ImportError::ReadFile {
                        path: src_file.clone(),
                        source,
                    }
                })?
            else {
                report.warnings.push(format!(
                    "skipped oversized file in skill directory: {}",
                    src_file.display()
                ));
                continue;
            };
            let raw_text = String::from_utf8(skill_bytes).map_err(|err| ImportError::ReadFile {
                path: src_file.clone(),
                source: std::io::Error::new(std::io::ErrorKind::InvalidData, err),
            })?;
            let Some(raw) = sanitize_markdown_secrets(&src_file, &raw_text, prompter, report)?
            else {
                report.warnings.push(format!(
                    "skipped skill directory {}: SKILL.md contains skipped secret",
                    src_dir.display()
                ));
                return Ok(());
            };
            let converted = convert_markdown(
                &src_file,
                &raw,
                &MarkdownImportOptions {
                    harness: force_harness.unwrap_or(Harness::Claude),
                    is_root: false,
                    tag_claude_only: false,
                    force_harness_tag: force_harness,
                    native_name: native_name.map(str::to_owned),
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
        } else if let Some(bytes) = sanitize_skill_support_file(&src_file, prompter, report)? {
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
            let (Some(c_raw), Some(a_raw)) = (read_utf8(&c_path)?, read_utf8(&a_path)?) else {
                return Ok(false);
            };
            let c_norm = convert_markdown(
                &c_path,
                &c_raw,
                &MarkdownImportOptions {
                    harness: Harness::Claude,
                    is_root: false,
                    tag_claude_only: false,
                    force_harness_tag: None,
                    native_name: None,
                },
            )?;
            let a_norm = convert_markdown(
                &a_path,
                &a_raw,
                &MarkdownImportOptions {
                    harness: Harness::Agy,
                    is_root: false,
                    tag_claude_only: false,
                    force_harness_tag: None,
                    native_name: None,
                },
            )?;
            if c_norm != a_norm {
                return Ok(false);
            }
        } else {
            let Some(c_bytes) =
                read_bounded_bytes(&c_path, MAX_STORE_FILE_BYTES).map_err(|source| {
                    ImportError::ReadFile {
                        path: c_path,
                        source,
                    }
                })?
            else {
                return Ok(false);
            };
            let Some(a_bytes) =
                read_bounded_bytes(&a_path, MAX_STORE_FILE_BYTES).map_err(|source| {
                    ImportError::ReadFile {
                        path: a_path,
                        source,
                    }
                })?
            else {
                return Ok(false);
            };
            if c_bytes != a_bytes {
                return Ok(false);
            }
        }
    }
    Ok(true)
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
    lower == ".git"
        || lower == "node_modules"
        || lower == ".ds_store"
        || lower.starts_with(".env")
        || lower.starts_with("id_")
        || lower.starts_with("credentials")
        || lower.starts_with("secrets.")
        || lower == ".npmrc"
        || lower == ".netrc"
        || Path::new(&lower).extension().is_some_and(|ext| {
            matches!(
                ext.to_str(),
                Some("pem" | "key" | "p12" | "pfx" | "keystore")
            )
        })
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
