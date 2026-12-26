//! Computed local patch generation (`packages/<name>/patches/<skill>.patch`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use tempfile::TempDir;
use zaino_config::{PackageManifest, StoreRoot};

use super::PackageError;
use super::cache::{
    PackageReadBudget, read_dir_files, read_license_files, read_tree_files, store_skills_root,
    write_tree_files,
};
use crate::git::{DEFAULT_GIT_TIMEOUT, GitError, run_git_raw};
use crate::programs::ProgramTable;

/// Summary of computed local patches for one skill in a package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageSkillPatch {
    /// Local skill name (`skills/<name>/`).
    pub skill: String,
    /// Store-relative POSIX path to the `.patch` file when non-empty.
    pub patch_path: Option<String>,
    /// Added lines counted from the unified diff.
    pub added: usize,
    /// Removed lines counted from the unified diff.
    pub removed: usize,
}

/// Recomputes `packages/<name>/patches/*.patch` by diffing the pristine cached upstream commit
/// against `~/.zaino/skills/<skill>/`.
pub(super) fn sync_package_patches(
    programs: &ProgramTable,
    store_root: &StoreRoot,
    cache_dir: &Path,
    manifest: &PackageManifest,
) -> Result<Vec<PackageSkillPatch>, PackageError> {
    let patches_dir = store_root
        .as_path()
        .join("packages")
        .join(manifest.name.as_str())
        .join("patches");

    let mut summaries = Vec::with_capacity(manifest.skills.len());
    let mut active_patch_files = Vec::new();
    let skills_root = store_skills_root(store_root.as_path())?;
    let mut budget = PackageReadBudget::default();
    let root_files = if manifest.skills.iter().any(|skill| skill.license_from_root) {
        read_license_files(programs, cache_dir, &manifest.commit, ".", &mut budget)?.files
    } else {
        BTreeMap::new()
    };

    let mut pristine_skills = Vec::with_capacity(manifest.skills.len());
    for skill in &manifest.skills {
        let mut pristine = read_tree_files(
            programs,
            cache_dir,
            &manifest.commit,
            &skill.upstream_path,
            &mut budget,
        )?
        .files;

        // Include the auto-copied root license in the pristine baseline so copying a root
        // license during `package add`/`update` is not reported as a local edit.
        if skill.license_from_root
            && let Some(license_file) = &skill.license_file
            && let Some(bytes) = root_files.get(Path::new(license_file))
        {
            budget.charge(license_file, bytes.len() as u64)?;
            pristine
                .entry(PathBuf::from(license_file))
                .or_insert_with(|| bytes.clone());
        }
        pristine_skills.push((skill, pristine));
    }

    for (skill, pristine) in pristine_skills {
        let vendored_dir = store_root.as_path().join("skills").join(&skill.name);
        let vendored = read_dir_files(&vendored_dir, std::slice::from_ref(&skills_root))?.files;

        let diff_bytes = compute_dir_diff(programs, &skill.name, &pristine, &vendored)?;
        let patch_file = patches_dir.join(format!("{}.patch", skill.name));

        if diff_bytes.is_empty() {
            if patch_file.exists() {
                std::fs::remove_file(&patch_file).map_err(|source| PackageError::Io {
                    path: patch_file.clone(),
                    source,
                })?;
            }
            summaries.push(PackageSkillPatch {
                skill: skill.name.clone(),
                patch_path: None,
                added: 0,
                removed: 0,
            });
        } else {
            std::fs::create_dir_all(&patches_dir).map_err(|source| PackageError::Io {
                path: patches_dir.clone(),
                source,
            })?;
            std::fs::write(&patch_file, &diff_bytes).map_err(|source| PackageError::Io {
                path: patch_file.clone(),
                source,
            })?;
            let (added, removed) = count_diff_lines(&diff_bytes);
            let rel_patch = format!("packages/{}/patches/{}.patch", manifest.name, skill.name);
            active_patch_files.push(patch_file);
            summaries.push(PackageSkillPatch {
                skill: skill.name.clone(),
                patch_path: Some(rel_patch),
                added,
                removed,
            });
        }
    }

    cleanup_stale_patches(&patches_dir, &active_patch_files)?;
    Ok(summaries)
}

/// Reads existing `.patch` summaries from disk when the upstream cache is not present locally.
pub(super) fn read_existing_patch_summaries(
    store_root: &StoreRoot,
    manifest: &PackageManifest,
) -> Result<Vec<PackageSkillPatch>, PackageError> {
    let patches_dir = store_root
        .as_path()
        .join("packages")
        .join(manifest.name.as_str())
        .join("patches");
    let mut summaries = Vec::with_capacity(manifest.skills.len());

    for skill in &manifest.skills {
        let patch_file = patches_dir.join(format!("{}.patch", skill.name));
        if patch_file.is_file() {
            let bytes = std::fs::read(&patch_file).map_err(|source| PackageError::Io {
                path: patch_file.clone(),
                source,
            })?;
            let (added, removed) = count_diff_lines(&bytes);
            summaries.push(PackageSkillPatch {
                skill: skill.name.clone(),
                patch_path: Some(format!(
                    "packages/{}/patches/{}.patch",
                    manifest.name, skill.name
                )),
                added,
                removed,
            });
        } else {
            summaries.push(PackageSkillPatch {
                skill: skill.name.clone(),
                patch_path: None,
                added: 0,
                removed: 0,
            });
        }
    }
    Ok(summaries)
}

fn compute_dir_diff(
    programs: &ProgramTable,
    skill_name: &str,
    pristine: &std::collections::BTreeMap<PathBuf, Vec<u8>>,
    vendored: &std::collections::BTreeMap<PathBuf, Vec<u8>>,
) -> Result<Vec<u8>, PackageError> {
    if pristine == vendored {
        return Ok(Vec::new());
    }

    let tmp = TempDir::new().map_err(|source| PackageError::Io {
        path: PathBuf::from("<temp-diff>"),
        source,
    })?;
    let a_dir = tmp.path().join("a").join(skill_name);
    let b_dir = tmp.path().join("b").join(skill_name);
    write_tree_files(&a_dir, pristine)?;
    write_tree_files(&b_dir, vendored)?;

    let a_rel = format!("a/{skill_name}");
    let b_rel = format!("b/{skill_name}");
    let output = run_git_raw(
        programs,
        Some(tmp.path()),
        ["diff", "--no-index", "--", &a_rel, &b_rel],
        DEFAULT_GIT_TIMEOUT,
    )?;

    match output.status.code() {
        Some(0) => Ok(Vec::new()),
        Some(1) => Ok(output.stdout),
        code => Err(GitError::CommandFailed {
            args: format!("diff --no-index -- {a_rel} {b_rel}"),
            code: code.map_or_else(|| "signal".to_owned(), |c| c.to_string()),
            stderr: output.stderr_lossy().trim().to_owned(),
        }
        .into()),
    }
}

fn count_diff_lines(diff_bytes: &[u8]) -> (usize, usize) {
    let text = String::from_utf8_lossy(diff_bytes);
    let mut added = 0;
    let mut removed = 0;
    for line in text.lines() {
        if line.starts_with("+++ ") || line.starts_with("--- ") {
            continue;
        }
        if line.starts_with('+') {
            added += 1;
        } else if line.starts_with('-') {
            removed += 1;
        }
    }
    (added, removed)
}

fn cleanup_stale_patches(patches_dir: &Path, active: &[PathBuf]) -> Result<(), PackageError> {
    if !patches_dir.is_dir() {
        return Ok(());
    }
    let entries = std::fs::read_dir(patches_dir).map_err(|source| PackageError::Io {
        path: patches_dir.to_path_buf(),
        source,
    })?;
    let mut remaining = 0usize;
    for entry in entries {
        let entry = entry.map_err(|source| PackageError::Io {
            path: patches_dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        if active.iter().any(|keep| keep == &path) {
            remaining += 1;
        } else if path.is_file() {
            std::fs::remove_file(&path).map_err(|source| PackageError::Io { path, source })?;
        }
    }

    if remaining == 0 {
        remove_empty_patch_dirs(patches_dir);
    }
    Ok(())
}

fn remove_empty_patch_dirs(patches_dir: &Path) {
    remove_empty_dir(patches_dir, "failed to remove empty patches dir");
    if let Some(pkg_dir) = patches_dir.parent() {
        remove_empty_dir(pkg_dir, "failed to remove empty package dir");
    }
}

fn remove_empty_dir(dir: &Path, message: &str) {
    if let Err(err) = std::fs::remove_dir(dir) {
        tracing::debug!(?err, path = %dir.display(), "{message}");
    }
}
