//! Upstream git cache, skill discovery, and license resolution for Skill packages.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use zaino_config::detect_license_name;

use super::PackageError;
use crate::git::{DEFAULT_GIT_TIMEOUT, GitError, GitOutput, run_git, run_git_raw};

const LICENSE_CANDIDATES: [&str; 9] = [
    "LICENSE",
    "LICENSE.md",
    "LICENSE.txt",
    "LICENCE",
    "LICENCE.md",
    "LICENCE.txt",
    "COPYING",
    "COPYING.md",
    "COPYING.txt",
];

/// Discovered skill directory inside an upstream repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DiscoveredSkill {
    /// Local skill directory name under `~/.zaino/skills/<name>/`.
    pub(super) local_name: String,
    /// POSIX path inside the upstream repository (`"."` for repository root).
    pub(super) upstream_path: String,
}

/// Rejects a user-supplied repo or ref that git could parse as an option.
pub(super) fn reject_option_like(field: &'static str, value: &str) -> Result<(), PackageError> {
    if value.trim_start().starts_with('-') {
        return Err(PackageError::OptionLikeArgument {
            field,
            value: value.to_owned(),
        });
    }
    Ok(())
}

/// Ensures the upstream cache repository exists and is fetched from `repo`.
pub(super) fn sync_cache_repo(cache_dir: &Path, repo: &str) -> Result<(), PackageError> {
    reject_option_like("repo", repo)?;
    if cache_dir.join(".git").is_dir() {
        run_git(Some(cache_dir), ["remote", "set-url", "origin", "--", repo])?;
        run_git(Some(cache_dir), ["fetch", "--prune", "--tags", "origin"])?;
        return Ok(());
    }

    if cache_dir.exists() {
        std::fs::remove_dir_all(cache_dir).map_err(|source| PackageError::Io {
            path: cache_dir.to_path_buf(),
            source,
        })?;
    }
    if let Some(parent) = cache_dir.parent() {
        std::fs::create_dir_all(parent).map_err(|source| PackageError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }

    if let Err(err) = run_git(
        None,
        [
            "clone",
            "--no-checkout",
            "--",
            repo,
            &cache_dir.to_string_lossy(),
        ],
    ) {
        if let Err(rm_err) = std::fs::remove_dir_all(cache_dir) {
            tracing::debug!(?rm_err, path = %cache_dir.display(), "failed to clean partial cache clone");
        }
        return Err(err.into());
    }
    Ok(())
}

/// Runs a git lookup in `cache_dir`; only a clean "not found" exit yields `None`.
///
/// `not_found` receives the exit code and trimmed stderr of a failed run. Spawn, wait and
/// timeout errors, and every other failure, propagate as typed errors.
fn lookup(
    cache_dir: &Path,
    args: &[&str],
    not_found: impl Fn(Option<i32>, &str) -> bool,
) -> Result<Option<GitOutput>, PackageError> {
    let output = run_git_raw(Some(cache_dir), args, DEFAULT_GIT_TIMEOUT)?;
    if output.status.success() {
        return Ok(Some(output));
    }
    let stderr = output.stderr_lossy().trim().to_owned();
    if not_found(output.status.code(), &stderr) {
        return Ok(None);
    }
    Err(GitError::CommandFailed {
        args: args.join(" "),
        code: output
            .status
            .code()
            .map_or_else(|| "signal".to_owned(), |c| c.to_string()),
        stderr,
    }
    .into())
}

/// Silent exit 1 is how `--quiet` git plumbing reports a missing object or ref.
fn quiet_miss(code: Option<i32>, stderr: &str) -> bool {
    code == Some(1) && stderr.is_empty()
}

/// Resolves a revision expression to a commit SHA; `None` when it does not exist.
fn rev_parse_commit(cache_dir: &Path, rev: &str) -> Result<Option<String>, PackageError> {
    let spec = format!("{rev}^{{commit}}");
    let found = lookup(
        cache_dir,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &spec,
        ],
        quiet_miss,
    )?;
    Ok(found
        .map(|out| out.stdout_lossy().trim().to_owned())
        .filter(|sha| !sha.is_empty()))
}

/// Resolves `git_ref` (or the repository's default branch) to `(resolved_ref, commit_sha)`.
pub(super) fn resolve_target_commit(
    cache_dir: &Path,
    git_ref: Option<&str>,
) -> Result<(Option<String>, String), PackageError> {
    if let Some(requested) = git_ref {
        let trimmed = requested.trim();
        if trimmed.is_empty() {
            return Err(PackageError::InvalidRef {
                git_ref: requested.to_owned(),
            });
        }
        reject_option_like("ref", trimmed)?;

        // Try fetching the explicit ref in case it is not in the default refspec.
        let fetched = lookup(
            cache_dir,
            &["fetch", "--", "origin", trimmed],
            |_, stderr| {
                stderr.contains("couldn't find remote ref")
                    || stderr.contains("not our ref")
                    || stderr.contains("unadvertised object")
                    || stderr.contains("invalid refspec")
            },
        )?;
        if fetched.is_some()
            && let Some(sha) = rev_parse_commit(cache_dir, "FETCH_HEAD")?
        {
            return Ok((Some(trimmed.to_owned()), sha));
        }

        for candidate in [
            format!("refs/remotes/origin/{trimmed}"),
            format!("refs/tags/{trimmed}"),
            trimmed.to_owned(),
        ] {
            if let Some(sha) = rev_parse_commit(cache_dir, &candidate)? {
                return Ok((Some(trimmed.to_owned()), sha));
            }
        }
        return Err(PackageError::InvalidRef {
            git_ref: trimmed.to_owned(),
        });
    }

    let symbolic = lookup(
        cache_dir,
        &[
            "symbolic-ref",
            "--short",
            "--quiet",
            "refs/remotes/origin/HEAD",
        ],
        quiet_miss,
    )?;
    if let Some(out) = symbolic {
        let branch_ref = out.stdout_lossy().trim().to_owned();
        if let Some(sha) = rev_parse_commit(cache_dir, &branch_ref)? {
            let short_branch = branch_ref
                .strip_prefix("origin/")
                .unwrap_or(&branch_ref)
                .to_owned();
            return Ok((Some(short_branch), sha));
        }
    }

    for fallback in [
        "refs/remotes/origin/main",
        "refs/remotes/origin/master",
        "HEAD",
    ] {
        if let Some(sha) = rev_parse_commit(cache_dir, fallback)? {
            let branch = fallback
                .strip_prefix("refs/remotes/origin/")
                .map(str::to_owned);
            return Ok((branch, sha));
        }
    }

    Err(PackageError::NoDefaultCommit)
}

/// Checks out `commit` detached in the upstream cache repository.
pub(super) fn checkout_cache_commit(cache_dir: &Path, commit: &str) -> Result<(), PackageError> {
    run_git(Some(cache_dir), ["checkout", "--detach", "--force", commit])?;
    run_git(Some(cache_dir), ["clean", "-fd"])?;
    Ok(())
}

/// Reads all files inside `upstream_path` at `commit` from the cache git object database.
pub(super) fn read_tree_files(
    cache_dir: &Path,
    commit: &str,
    upstream_path: &str,
) -> Result<BTreeMap<PathBuf, Vec<u8>>, PackageError> {
    let mut args = vec!["ls-tree", "-r", "-z", "--full-tree", commit];
    if upstream_path != "." {
        args.push("--");
        args.push(upstream_path);
    }

    let output = run_git(Some(cache_dir), args)?;
    let prefix = if upstream_path == "." {
        String::new()
    } else {
        format!("{}/", upstream_path.trim_matches('/'))
    };

    let mut files = BTreeMap::new();
    for record in output.stdout.split(|b| *b == 0) {
        if record.is_empty() {
            continue;
        }
        let line = String::from_utf8_lossy(record);
        let Some((meta, raw_path)) = line.split_once('\t') else {
            continue;
        };
        let mut parts = meta.split_whitespace();
        let _mode = parts.next();
        let obj_type = parts.next();
        let Some(blob_sha) = parts.next() else {
            continue;
        };
        if obj_type != Some("blob") {
            continue;
        }

        let rel_str = if prefix.is_empty() {
            raw_path
        } else if let Some(stripped) = raw_path.strip_prefix(&prefix) {
            stripped
        } else {
            continue;
        };
        if rel_str.is_empty() {
            continue;
        }

        let blob = run_git(Some(cache_dir), ["cat-file", "blob", blob_sha])?;
        files.insert(PathBuf::from(rel_str), blob.stdout);
    }

    Ok(files)
}

/// Discovers all directories containing `SKILL.md` inside `repo_dir`.
pub(super) fn discover_skills(
    repo_dir: &Path,
    package_name: &str,
) -> Result<Vec<DiscoveredSkill>, PackageError> {
    let mut found = Vec::new();
    collect_skill_dirs(repo_dir, repo_dir, package_name, &mut found)?;
    found.sort_by(|a, b| a.upstream_path.cmp(&b.upstream_path));
    Ok(found)
}

fn collect_skill_dirs(
    root: &Path,
    current: &Path,
    package_name: &str,
    out: &mut Vec<DiscoveredSkill>,
) -> Result<(), PackageError> {
    let entries = std::fs::read_dir(current).map_err(|source| PackageError::Io {
        path: current.to_path_buf(),
        source,
    })?;

    let mut has_skill_md = false;
    let mut subdirs = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| PackageError::Io {
            path: current.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        let name = entry.file_name();
        if name == ".git" {
            continue;
        }
        let file_type = entry.file_type().map_err(|source| PackageError::Io {
            path: path.clone(),
            source,
        })?;
        if file_type.is_file() && name == "SKILL.md" {
            has_skill_md = true;
        } else if file_type.is_dir() {
            subdirs.push(path);
        }
    }

    if has_skill_md {
        let rel = current.strip_prefix(root).unwrap_or(Path::new(""));
        let upstream_path = if rel.as_os_str().is_empty() {
            ".".to_owned()
        } else {
            rel.components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/")
        };
        let local_name = if upstream_path == "." {
            package_name.to_owned()
        } else {
            current.file_name().map_or_else(
                || package_name.to_owned(),
                |n| n.to_string_lossy().into_owned(),
            )
        };
        out.push(DiscoveredSkill {
            local_name,
            upstream_path,
        });
    }

    subdirs.sort();
    for subdir in subdirs {
        collect_skill_dirs(root, &subdir, package_name, out)?;
    }
    Ok(())
}

/// Selects skills matching `--skill` arguments, or all discovered skills when `requested` is empty.
pub(super) fn select_skills(
    discovered: &[DiscoveredSkill],
    requested: &[String],
) -> Result<Vec<DiscoveredSkill>, PackageError> {
    if discovered.is_empty() {
        return Err(PackageError::NoSkillsFound);
    }
    if requested.is_empty() {
        return Ok(discovered.to_vec());
    }

    let mut selected = Vec::with_capacity(requested.len());
    for req in requested {
        let unified = req.trim().replace('\\', "/");
        let normalized = unified.trim_start_matches("./").trim_matches('/');
        let target = if normalized.is_empty() {
            "."
        } else {
            normalized
        };

        if let Some(exact) = discovered.iter().find(|s| s.upstream_path == target) {
            if !selected
                .iter()
                .any(|s: &DiscoveredSkill| s.upstream_path == exact.upstream_path)
            {
                selected.push(exact.clone());
            }
            continue;
        }

        let by_name: Vec<&DiscoveredSkill> = discovered
            .iter()
            .filter(|s| s.local_name == target)
            .collect();
        match by_name.as_slice() {
            [single] => {
                if !selected
                    .iter()
                    .any(|s: &DiscoveredSkill| s.upstream_path == single.upstream_path)
                {
                    selected.push((*single).clone());
                }
            }
            [] => {
                return Err(PackageError::SkillNotFound { skill: req.clone() });
            }
            _ => {
                return Err(PackageError::AmbiguousSkill { skill: req.clone() });
            }
        }
    }
    Ok(selected)
}

/// License file resolved from a skill directory or repository root.
pub(super) struct ResolvedLicense {
    pub(super) file_name: String,
    pub(super) bytes: Vec<u8>,
    pub(super) from_root: bool,
    pub(super) label: String,
}

/// Finds a license file in `skill_dir` first, falling back to `repo_root`.
pub(super) fn resolve_skill_license(
    skill_dir: &Path,
    repo_root: &Path,
) -> Result<Option<ResolvedLicense>, PackageError> {
    if let Some((file_name, bytes)) = find_license_in_dir(skill_dir)? {
        let text = String::from_utf8_lossy(&bytes);
        let label = detect_license_name(&text, &file_name);
        return Ok(Some(ResolvedLicense {
            file_name,
            bytes,
            from_root: false,
            label,
        }));
    }
    if skill_dir != repo_root
        && let Some((file_name, bytes)) = find_license_in_dir(repo_root)?
    {
        let text = String::from_utf8_lossy(&bytes);
        let label = detect_license_name(&text, &file_name);
        return Ok(Some(ResolvedLicense {
            file_name,
            bytes,
            from_root: true,
            label,
        }));
    }
    Ok(None)
}

fn find_license_in_dir(dir: &Path) -> Result<Option<(String, Vec<u8>)>, PackageError> {
    let entries = std::fs::read_dir(dir).map_err(|source| PackageError::Io {
        path: dir.to_path_buf(),
        source,
    })?;

    let mut files = BTreeMap::new();
    for entry in entries {
        let entry = entry.map_err(|source| PackageError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|source| PackageError::Io {
            path: path.clone(),
            source,
        })?;
        if file_type.is_file() {
            let name = entry.file_name().to_string_lossy().into_owned();
            files.insert(name.to_ascii_lowercase(), (name, path));
        }
    }

    for candidate in LICENSE_CANDIDATES {
        if let Some((actual_name, path)) = files.get(&candidate.to_ascii_lowercase()) {
            let bytes = std::fs::read(path).map_err(|source| PackageError::Io {
                path: path.clone(),
                source,
            })?;
            return Ok(Some((actual_name.clone(), bytes)));
        }
    }
    Ok(None)
}

/// Reads all files under `dir` recursively (excluding `.git`) keyed by relative path.
pub(super) fn read_dir_files(dir: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>, PackageError> {
    let mut out = BTreeMap::new();
    if !dir.exists() {
        return Ok(out);
    }
    collect_dir_files(dir, dir, &mut out)?;
    Ok(out)
}

fn collect_dir_files(
    root: &Path,
    current: &Path,
    out: &mut BTreeMap<PathBuf, Vec<u8>>,
) -> Result<(), PackageError> {
    let entries = std::fs::read_dir(current).map_err(|source| PackageError::Io {
        path: current.to_path_buf(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| PackageError::Io {
            path: current.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        let name = entry.file_name();
        if name == ".git" {
            continue;
        }
        let file_type = entry.file_type().map_err(|source| PackageError::Io {
            path: path.clone(),
            source,
        })?;
        if file_type.is_dir() {
            collect_dir_files(root, &path, out)?;
        } else if file_type.is_file() {
            let rel = path.strip_prefix(root).unwrap_or(&path).to_path_buf();
            let bytes = std::fs::read(&path).map_err(|source| PackageError::Io {
                path: path.clone(),
                source,
            })?;
            out.insert(rel, bytes);
        }
    }
    Ok(())
}

/// Writes `files` into `dest_dir`, creating parent directories as needed.
pub(super) fn write_tree_files(
    dest_dir: &Path,
    files: &BTreeMap<PathBuf, Vec<u8>>,
) -> Result<(), PackageError> {
    std::fs::create_dir_all(dest_dir).map_err(|source| PackageError::Io {
        path: dest_dir.to_path_buf(),
        source,
    })?;
    for (rel, bytes) in files {
        let target = dest_dir.join(rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|source| PackageError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        std::fs::write(&target, bytes).map_err(|source| PackageError::Io {
            path: target,
            source,
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_skills_accepts_backslash_separated_selectors() {
        let discovered = vec![DiscoveredSkill {
            local_name: "alpha".to_owned(),
            upstream_path: "skills/alpha".to_owned(),
        }];
        let selected = select_skills(&discovered, &["skills\\alpha".to_owned()]);
        assert_eq!(selected.ok(), Some(discovered));
    }

    #[test]
    fn resolve_target_commit_propagates_git_spawn_errors_instead_of_reporting_a_missing_ref() {
        let missing = Path::new("/nonexistent/zaino-cache-dir");
        for git_ref in [Some("main"), None] {
            assert!(
                matches!(
                    resolve_target_commit(missing, git_ref),
                    Err(PackageError::Git(GitError::Spawn { .. }))
                ),
                "ref {git_ref:?} must surface the spawn error"
            );
        }
    }
}
