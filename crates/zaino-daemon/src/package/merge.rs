//! Three-way merge via `git merge-file` for `zaino-daemon package update`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use tempfile::TempDir;
use zaino_config::{PackageManifest, PackageSkill, StoreRoot, detect_license_name};

use super::PackageError;
use super::cache::{
    LICENSE_CANDIDATES, PackageReadBudget, content_hash, ensure_not_symlink, read_dir_files,
    read_license_files, read_tree_files, store_skills_root, write_tree_files,
};
use crate::git::{DEFAULT_GIT_TIMEOUT, GitError, run_git_raw_with_ceiling};
use crate::programs::ProgramTable;

/// Staged result of merging one skill directory during `package update`.
pub(super) struct StagedSkillMerge {
    pub(super) skill: PackageSkill,
    pub(super) merged_files: BTreeMap<PathBuf, Vec<u8>>,
    pub(super) conflicts: Vec<String>,
    pub(super) detected_license: Option<String>,
    /// Symlinked paths that were skipped in the upstream or store tree.
    pub(super) skipped_symlinks: Vec<String>,
}

/// Performs an in-memory + temp-dir three-way merge for all skills in `manifest`.
/// Never modifies `store_root`.
pub(super) fn stage_package_merge(
    programs: &ProgramTable,
    store_root: &StoreRoot,
    cache_dir: &Path,
    manifest: &PackageManifest,
    new_commit: &str,
) -> Result<Vec<StagedSkillMerge>, PackageError> {
    let mut old_budget = PackageReadBudget::default();
    let mut new_budget = PackageReadBudget::default();
    let old_root_files =
        read_license_files(programs, cache_dir, &manifest.commit, ".", &mut old_budget)?.files;
    let new_root_files =
        read_license_files(programs, cache_dir, new_commit, ".", &mut new_budget)?.files;

    let old_root_license = find_license_in_tree(&old_root_files);
    let new_root_license = find_license_in_tree(&new_root_files);
    let skills_root = store_skills_root(store_root.as_path())?;

    let mut staged = Vec::with_capacity(manifest.skills.len());
    for skill in &manifest.skills {
        let mut base_files = read_tree_files(
            programs,
            cache_dir,
            &manifest.commit,
            &skill.upstream_path,
            &mut old_budget,
        )?
        .files;
        if skill.license_from_root
            && let Some(license_file) = &skill.license_file
            && let Some(bytes) = old_root_files.get(&PathBuf::from(license_file))
        {
            old_budget.charge(license_file, bytes.len() as u64)?;
            base_files
                .entry(PathBuf::from(license_file))
                .or_insert_with(|| bytes.clone());
        } else if skill.license_from_root
            && let Some((name, bytes)) = &old_root_license
        {
            old_budget.charge(name, bytes.len() as u64)?;
            base_files
                .entry(PathBuf::from(name))
                .or_insert_with(|| bytes.clone());
        }

        let other_read = read_tree_files(
            programs,
            cache_dir,
            new_commit,
            &skill.upstream_path,
            &mut new_budget,
        )?;
        let mut other_files = other_read.files;
        let mut skipped_symlinks = other_read.skipped_symlinks;
        let (license_file, license_from_root, detected_license) =
            if let Some((name, bytes)) = find_license_in_tree(&other_files) {
                let label = detect_license_name(&String::from_utf8_lossy(&bytes), &name);
                (Some(name), false, Some(label))
            } else if skill.upstream_path != "."
                && let Some((name, bytes)) = &new_root_license
            {
                new_budget.charge(name, bytes.len() as u64)?;
                let label = detect_license_name(&String::from_utf8_lossy(bytes), name);
                other_files
                    .entry(PathBuf::from(name))
                    .or_insert_with(|| bytes.clone());
                (Some(name.clone()), true, Some(label))
            } else {
                (None, false, None)
            };

        let vendored_dir = store_root.as_path().join("skills").join(&skill.name);
        let current_read = read_dir_files(&vendored_dir, std::slice::from_ref(&skills_root))?;
        skipped_symlinks.extend(current_read.skipped_symlinks);
        let current_files = current_read.files;

        let legacy_checkout = skill
            .content_hash
            .as_ref()
            .is_some_and(|hash| *hash != content_hash(&base_files));
        let merge_result = three_way_merge_trees(
            programs,
            &skill.name,
            &current_files,
            &base_files,
            &other_files,
            legacy_checkout,
        )?;

        staged.push(StagedSkillMerge {
            skill: PackageSkill {
                name: skill.name.clone(),
                upstream_path: skill.upstream_path.clone(),
                license_file,
                license_from_root,
                // Hash the pristine upstream tree, not the merged result, so local edits
                // keep removal guarded by `--force`.
                content_hash: Some(content_hash(&other_files)),
            },
            merged_files: merge_result.merged,
            conflicts: merge_result.conflicts,
            detected_license,
            skipped_symlinks,
        });
    }

    Ok(staged)
}

/// Applies staged skill trees into `~/.zaino/skills/<skill>/`, removing deleted files.
pub(super) fn apply_staged_skill_trees(
    store_root: &StoreRoot,
    staged: &[StagedSkillMerge],
) -> Result<(), PackageError> {
    for item in staged {
        let skill_dir = store_root.as_path().join("skills").join(&item.skill.name);
        if ensure_not_symlink(&skill_dir)? {
            std::fs::remove_dir_all(&skill_dir).map_err(|source| PackageError::Io {
                path: skill_dir.clone(),
                source,
            })?;
        }
        write_tree_files(&skill_dir, &item.merged_files)?;
    }
    Ok(())
}

pub(super) fn find_license_in_tree(
    files: &BTreeMap<PathBuf, Vec<u8>>,
) -> Option<(String, Vec<u8>)> {
    for candidate in LICENSE_CANDIDATES {
        for (path, bytes) in files {
            if path.components().count() == 1
                && let Some(name) = path.file_name().and_then(|n| n.to_str())
                && name.eq_ignore_ascii_case(candidate)
            {
                return Some((name.to_owned(), bytes.clone()));
            }
        }
    }
    None
}

struct MergeTreeResult {
    merged: BTreeMap<PathBuf, Vec<u8>>,
    conflicts: Vec<String>,
}

fn three_way_merge_trees(
    programs: &ProgramTable,
    skill_name: &str,
    current: &BTreeMap<PathBuf, Vec<u8>>,
    base: &BTreeMap<PathBuf, Vec<u8>>,
    other: &BTreeMap<PathBuf, Vec<u8>>,
    legacy_checkout: bool,
) -> Result<MergeTreeResult, PackageError> {
    let mut all_paths = BTreeSet::new();
    all_paths.extend(current.keys().cloned());
    all_paths.extend(base.keys().cloned());
    all_paths.extend(other.keys().cloned());

    let mut merged = BTreeMap::new();
    let mut conflicts = Vec::new();
    let tmp = TempDir::new().map_err(|source| PackageError::Io {
        path: PathBuf::from("<temp-merge>"),
        source,
    })?;

    for rel in all_paths {
        let store_rel = format!(
            "skills/{skill_name}/{}",
            rel.to_string_lossy().replace('\\', "/")
        );
        match (current.get(&rel), base.get(&rel), other.get(&rel)) {
            (Some(cur), Some(bas), Some(oth)) => {
                if cur == oth || bas == oth {
                    merged.insert(rel, cur.clone());
                } else if matches_base(cur, bas, legacy_checkout) {
                    merged.insert(rel, oth.clone());
                } else {
                    let (bytes, has_conflict) =
                        merge_file_bytes(programs, tmp.path(), cur, bas, oth)?;
                    if has_conflict {
                        conflicts.push(store_rel);
                    }
                    merged.insert(rel, bytes);
                }
            }
            (Some(cur), Some(bas), None) => {
                if !matches_base(cur, bas, legacy_checkout) {
                    // Invariant: a modify/delete file has no conflict markers, so the report note
                    // is the only record of which side `--write-conflicts` kept (local here).
                    conflicts.push(format!(
                        "{store_rel} (modify/delete: kept local file, upstream deleted it)"
                    ));
                    merged.insert(rel, cur.clone());
                }
            }
            (None, Some(bas), Some(oth)) => {
                if bas != oth {
                    // Same invariant: upstream version is kept, and the note records that.
                    conflicts.push(format!(
                        "{store_rel} (delete/modify: kept upstream file, you deleted it locally)"
                    ));
                    merged.insert(rel, oth.clone());
                }
            }
            (Some(cur), None, Some(oth)) => {
                if cur == oth {
                    merged.insert(rel, cur.clone());
                } else {
                    let (bytes, has_conflict) =
                        merge_file_bytes(programs, tmp.path(), cur, &[], oth)?;
                    if has_conflict {
                        conflicts.push(store_rel);
                    }
                    merged.insert(rel, bytes);
                }
            }
            (Some(cur), None, None) => {
                merged.insert(rel, cur.clone());
            }
            (None, None, Some(oth)) => {
                merged.insert(rel, oth.clone());
            }
            (None, Some(_) | None, None) => {}
        }
    }

    Ok(MergeTreeResult { merged, conflicts })
}

fn matches_base(current: &[u8], base: &[u8], legacy_checkout: bool) -> bool {
    if current == base {
        return true;
    }
    // Older installs copied the checkout, which could apply Windows CRLF conversion.
    if !legacy_checkout || current.contains(&0) || base.contains(&0) {
        return false;
    }
    let (Ok(current), Ok(base)) = (std::str::from_utf8(current), std::str::from_utf8(base)) else {
        return false;
    };
    current.ends_with('\n') == base.ends_with('\n') && current.lines().eq(base.lines())
}

fn merge_file_bytes(
    programs: &ProgramTable,
    tmp_dir: &Path,
    current: &[u8],
    base: &[u8],
    other: &[u8],
) -> Result<(Vec<u8>, bool), PackageError> {
    let cur_path = tmp_dir.join("current");
    let base_path = tmp_dir.join("base");
    let other_path = tmp_dir.join("other");

    std::fs::write(&cur_path, current).map_err(|source| PackageError::Io {
        path: cur_path.clone(),
        source,
    })?;
    std::fs::write(&base_path, base).map_err(|source| PackageError::Io {
        path: base_path.clone(),
        source,
    })?;
    std::fs::write(&other_path, other).map_err(|source| PackageError::Io {
        path: other_path.clone(),
        source,
    })?;

    // Keep `merge-file` inside the temporary directory so a repository in the process cwd
    // cannot supply config or attributes.
    let ceiling = tmp_dir.parent().unwrap_or(tmp_dir);
    let output = run_git_raw_with_ceiling(
        programs,
        Some(tmp_dir),
        [
            "merge-file",
            "-L",
            "local",
            "-L",
            "base",
            "-L",
            "upstream",
            &cur_path.to_string_lossy(),
            &base_path.to_string_lossy(),
            &other_path.to_string_lossy(),
        ],
        DEFAULT_GIT_TIMEOUT,
        Some(ceiling),
    )?;

    let merged_bytes = std::fs::read(&cur_path).map_err(|source| PackageError::Io {
        path: cur_path,
        source,
    })?;

    match output.status.code() {
        Some(0) => Ok((merged_bytes, false)),
        Some(code) if (1..=127).contains(&code) => Ok((merged_bytes, true)),
        code => Err(GitError::CommandFailed {
            args: "merge-file".to_owned(),
            code: code.map_or_else(|| "signal".to_owned(), |c| c.to_string()),
            stderr: output.stderr_lossy().trim().to_owned(),
        }
        .into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_package_checkout_matches_base_only_for_line_endings() {
        assert!(matches_base(b"skill\r\n", b"skill\n", true));
        assert!(!matches_base(b"skill\r\n", b"skill\n", false));
        assert!(!matches_base(b"edited\r\n", b"skill\n", true));
        assert!(!matches_base(b"skill", b"skill\n", true));
        assert!(!matches_base(b"binary\0\r\n", b"binary\0\n", true));
    }

    fn run(cwd: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .current_dir(cwd)
            .args(args)
            .output()
            .expect("spawn git");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn merge_file_ignores_a_git_repository_above_the_temp_directory() {
        let root = tempfile::tempdir().expect("tempdir");
        run(root.path(), &["init", "--initial-branch=main"]);
        run(root.path(), &["config", "merge.conflictStyle", "diff3"]);
        let work = root.path().join("merge");
        std::fs::create_dir_all(&work).expect("merge dir");

        let (merged, conflicted) = merge_file_bytes(
            &ProgramTable::default(),
            &work,
            b"a\nY\nc\n",
            b"a\nb\nc\n",
            b"a\nX\nc\n",
        )
        .expect("merge files");
        assert!(conflicted);
        let text = String::from_utf8_lossy(&merged);
        assert!(
            !text.contains("||||||| base"),
            "merge-file read the repository above its cwd: {text}"
        );
    }
}
