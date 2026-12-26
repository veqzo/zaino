//! Upstream git cache, skill discovery, and license resolution for Skill packages.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::{self, File, TryLockError};
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};
use zaino_config::{has_embedded_repo_credentials, read_bounded};
use zaino_protocol::is_safe_tree_component;

use super::PackageError;
use crate::git::{
    DEFAULT_GIT_TIMEOUT, GitError, GitOutput, is_local_repo, is_unc_repo, require_git_success,
    run_git, run_git_bounded, run_git_raw, run_git_transfer,
};
use crate::programs::ProgramTable;

/// Largest single file accepted from an upstream package.
pub(crate) const MAX_BLOB_BYTES: u64 = 5 * 1024 * 1024;
/// Largest total tree accepted for one package read.
pub(crate) const MAX_PACKAGE_BYTES: u64 = 50 * 1024 * 1024;
/// Largest number of files accepted for one package read.
const MAX_FILE_COUNT: usize = 2000;
const MAX_TREE_OUTPUT_BYTES: u64 = 8 * 1024 * 1024;
const MAX_CACHE_OBJECT_BYTES: u64 = 256 * 1024 * 1024;
const TRANSFER_CONFIG: &[&str] = &[
    "-c",
    "transfer.fsckObjects=true",
    "-c",
    "fetch.unpackLimit=1",
    "-c",
    "gc.auto=0",
    "-c",
    "maintenance.auto=false",
    "-c",
    "fetch.writeCommitGraph=false",
    "-c",
    "fetch.negotiationAlgorithm=noop",
    "-c",
    "transfer.bundleURI=false",
    "-c",
    "fetch.bundleURI=",
    "-c",
    "fetch.uriprotocols=",
];
// Request complete history through the smart protocol. Git's dumb HTTP walker
// writes objects directly, so it must refuse the request before downloading.
const FULL_HISTORY: &str = "--depth=2147483647";

/// Read limits applied to one package tree.
#[derive(Debug, Clone, Copy)]
struct PackageLimits {
    blob_bytes: u64,
    total_bytes: u64,
    file_count: usize,
}

impl Default for PackageLimits {
    fn default() -> Self {
        Self {
            blob_bytes: MAX_BLOB_BYTES,
            total_bytes: MAX_PACKAGE_BYTES,
            file_count: MAX_FILE_COUNT,
        }
    }
}

/// Which part of a commit `read_tree` inspects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TreeScope {
    /// Every blob below the given upstream path.
    Subtree,
    /// Only direct children whose names are license candidates.
    Licenses,
}

pub(super) const LICENSE_CANDIDATES: [&str; 9] = [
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

/// A shared budget for upstream files, skipped links, and inherited license copies.
#[derive(Debug, Default)]
pub(super) struct PackageReadBudget {
    limits: PackageLimits,
    bytes: u64,
    files: usize,
}

impl PackageReadBudget {
    pub(super) fn charge(&mut self, path: &str, size: u64) -> Result<(), PackageError> {
        check_blob_size(path, size, self.limits)?;
        check_file_count(self.files, self.limits)?;
        self.bytes = check_total_size(self.bytes, size, self.limits)?;
        self.files += 1;
        Ok(())
    }
}

/// Discovered skill directory inside an upstream repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DiscoveredSkill {
    /// Local skill directory name under `~/.zaino/skills/<name>/`.
    pub(super) local_name: String,
    /// POSIX path inside the upstream repository (`"."` for repository root).
    pub(super) upstream_path: String,
}

/// Files read from an upstream tree or a vendored skill directory.
#[derive(Debug, Default)]
pub(super) struct ReadFiles {
    /// File contents keyed by relative path.
    pub(super) files: BTreeMap<PathBuf, Vec<u8>>,
    /// Symlinked entries that were skipped.
    pub(super) skipped_symlinks: Vec<String>,
}

/// Returns the cache directory's parent and final name.
///
/// Both fall back to the path itself when the cache directory has no parent or
/// no file name, so sidecar state stays next to the cache.
fn cache_parent_and_name(cache_dir: &Path) -> (&Path, &OsStr) {
    (
        cache_dir.parent().unwrap_or_else(|| Path::new(".")),
        cache_dir.file_name().unwrap_or(cache_dir.as_os_str()),
    )
}

/// Keeps the cache stable across Git subprocesses and the staged directory swap.
pub(super) fn lock_cache(cache_dir: &Path) -> Result<File, PackageError> {
    let (parent, name) = cache_parent_and_name(cache_dir);
    // Package names cannot contain spaces, so this directory cannot be a cache.
    let locks = parent.join("package cache locks");
    let path = locks.join(name);
    let io_error = |source| PackageError::Io {
        path: path.clone(),
        source,
    };
    fs::create_dir_all(locks).map_err(io_error)?;
    let file = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(io_error)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => {
            Err(io_error(std::io::Error::other("package cache is busy")))
        }
        Err(TryLockError::Error(source)) => Err(io_error(source)),
    }
}

/// Returns the canonical `skills/` directory under `store_root`.
pub(super) fn store_skills_root(store_root: &Path) -> Result<PathBuf, PackageError> {
    let canonical = std::fs::canonicalize(store_root).map_err(|source| PackageError::Io {
        path: store_root.to_path_buf(),
        source,
    })?;
    Ok(canonical.join("skills"))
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
pub(super) fn sync_cache_repo(
    programs: &ProgramTable,
    cache_dir: &Path,
    repo: &str,
) -> Result<(), PackageError> {
    sync_cache_repo_with_limit(programs, cache_dir, repo, MAX_CACHE_OBJECT_BYTES)
}

#[expect(
    clippy::disallowed_methods,
    reason = "Package cache install moves a directory into place"
)]
fn sync_cache_repo_with_limit(
    programs: &ProgramTable,
    cache_dir: &Path,
    repo: &str,
    limit: u64,
) -> Result<(), PackageError> {
    reject_option_like("repo", repo)?;
    if is_unc_repo(repo) {
        return Err(PackageError::UncRepo);
    }
    if has_embedded_repo_credentials(repo) {
        return Err(PackageError::EmbeddedRepoCredentials);
    }
    let allow_file = is_local_repo(repo);
    recover_cache(programs, cache_dir)?;
    if cache_dir.join(".git").is_dir() {
        let args = [
            "fetch",
            FULL_HISTORY,
            "--no-recurse-submodules",
            "--prune",
            "--tags",
            "origin",
        ];
        require_git_success(
            fetch_staged(programs, cache_dir, &args, allow_file, limit, Some(repo))?,
            &args,
        )?;
        return Ok(());
    }

    let parent = cache_dir.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(|source| PackageError::Io {
        path: parent.to_path_buf(),
        source,
    })?;
    let staging = tempfile::tempdir_in(parent).map_err(|source| PackageError::Io {
        path: parent.to_path_buf(),
        source,
    })?;
    let staged_repo = staging.path().join("repo");
    let dest = staged_repo.to_string_lossy();
    let args = [
        "clone",
        "--no-local",
        "--no-checkout",
        "--template=",
        FULL_HISTORY,
        "--no-single-branch",
        "--",
        repo,
        &dest,
    ];
    let output = cache_transfer(programs, None, &args, allow_file, &staged_repo, limit)?;
    require_git_success(output, &args)?;
    std::fs::rename(&staged_repo, cache_dir).map_err(|source| PackageError::Io {
        path: cache_dir.to_path_buf(),
        source,
    })
}

fn cache_backup(cache_dir: &Path) -> PathBuf {
    let (parent, name) = cache_parent_and_name(cache_dir);
    // Package names cannot contain spaces. Keep recovery data outside the
    // cache so even an interrupted swap leaves the backup discoverable.
    parent.join("package cache recovery").join(name)
}

#[expect(
    clippy::disallowed_methods,
    reason = "Package cache recovery moves a directory back into place"
)]
fn recover_cache(programs: &ProgramTable, cache_dir: &Path) -> Result<(), PackageError> {
    let backup = cache_backup(cache_dir);
    let live_git = cache_dir.join(".git");
    let io_error = |source| PackageError::Io {
        path: backup.clone(),
        source,
    };
    match fs::symlink_metadata(&backup) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => {
            return Err(io_error(std::io::Error::other(
                "expected a cache backup directory",
            )));
        }
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(io_error(err)),
    }
    match fs::symlink_metadata(&live_git) {
        Ok(metadata) if metadata.is_dir() => {
            run_git(
                programs,
                Some(cache_dir),
                ["rev-parse", "--resolve-git-dir", ".git"],
            )?;
            fs::remove_dir_all(&backup).map_err(io_error)
        }
        Ok(_) => Err(io_error(std::io::Error::other(
            "expected a package cache Git directory",
        ))),
        Err(err) if err.kind() == ErrorKind::NotFound => {
            fs::create_dir_all(cache_dir).map_err(io_error)?;
            fs::rename(&backup, live_git).map_err(io_error)
        }
        Err(err) => Err(io_error(err)),
    }
}

fn cache_transfer(
    programs: &ProgramTable,
    cwd: Option<&Path>,
    args: &[&str],
    allow_file: bool,
    repo_dir: &Path,
    limit: u64,
) -> Result<GitOutput, GitError> {
    let transfer_args: Vec<_> = TRANSFER_CONFIG
        .iter()
        .copied()
        .chain(args.iter().copied())
        .collect();
    run_git_transfer(
        programs,
        cwd,
        &transfer_args,
        allow_file,
        &repo_dir.join(".git").join("objects"),
        limit,
    )
}

#[expect(
    clippy::disallowed_methods,
    reason = "Package cache swap moves a directory next to its backup"
)]
fn fetch_staged(
    programs: &ProgramTable,
    cache_dir: &Path,
    args: &[&str],
    allow_file: bool,
    limit: u64,
    repo: Option<&str>,
) -> Result<GitOutput, PackageError> {
    // Validate the source repository with Git before copying its metadata.
    run_git(programs, Some(cache_dir), ["rev-parse", "--git-dir"])?;
    let live_git = cache_dir.join(".git");
    let io_error = |source| PackageError::Io {
        path: live_git.clone(),
        source,
    };
    if !fs::symlink_metadata(&live_git).map_err(io_error)?.is_dir() {
        return Err(io_error(std::io::Error::other(
            "expected a package cache Git directory",
        )));
    }
    let parent = cache_dir.parent().unwrap_or_else(|| Path::new("."));
    let staging = tempfile::tempdir_in(parent).map_err(io_error)?;
    let staged_git = staging.path().join(".git");
    copy_git_dir(&live_git, &staged_git, false).map_err(io_error)?;
    if let Some(repo) = repo {
        run_git(
            programs,
            Some(staging.path()),
            ["remote", "set-url", "origin", "--", repo],
        )?;
    }
    let output = cache_transfer(
        programs,
        Some(staging.path()),
        args,
        allow_file,
        staging.path(),
        limit,
    )?;
    if output.status.success() {
        let backup = cache_backup(cache_dir);
        if let Some(parent) = backup.parent() {
            fs::create_dir_all(parent).map_err(io_error)?;
        }
        fs::rename(&live_git, &backup).map_err(io_error)?;
        if let Err(source) = fs::rename(&staged_git, &live_git) {
            if let Err(restore_error) = fs::rename(&backup, &live_git) {
                tracing::error!(
                    ?restore_error,
                    ?backup,
                    "could not restore the package cache"
                );
            }
            return Err(io_error(source));
        }
        discard_backup(&backup);
    }
    Ok(output)
}

/// Removes a backup superseded by a successful swap.
///
/// The new cache is already live, so failed cleanup is a warning and not an
/// error: the next sync recovers the leftover backup. Reporting failure here
/// would reject an update that actually succeeded.
fn discard_backup(backup: &Path) {
    if let Err(source) = fs::remove_dir_all(backup) {
        tracing::warn!(
            ?source,
            ?backup,
            "could not remove the package cache backup"
        );
    }
}

fn copy_git_dir(from: &Path, to: &Path, in_objects: bool) -> std::io::Result<()> {
    fs::create_dir(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let destination = to.join(entry.file_name());
        if kind.is_dir() {
            copy_git_dir(
                &entry.path(),
                &destination,
                in_objects || entry.file_name() == "objects",
            )?;
        } else if kind.is_file() {
            if in_objects {
                fs::hard_link(entry.path(), destination)?;
            } else {
                fs::copy(entry.path(), destination)?;
            }
        } else {
            return Err(std::io::Error::other(
                "unsupported file in package cache Git directory",
            ));
        }
    }
    Ok(())
}

/// Runs a git lookup in `cache_dir`; only a clean "not found" exit yields `None`.
///
/// `not_found` receives the exit code and trimmed stderr of a failed run. Spawn, wait and
/// timeout errors, and every other failure, propagate as typed errors.
fn lookup(
    programs: &ProgramTable,
    cache_dir: &Path,
    args: &[&str],
    not_found: impl Fn(Option<i32>, &str) -> bool,
) -> Result<Option<GitOutput>, PackageError> {
    let output = run_git_raw(programs, Some(cache_dir), args, DEFAULT_GIT_TIMEOUT)?;
    lookup_result(output, args, not_found)
}

fn lookup_result(
    output: GitOutput,
    args: &[&str],
    not_found: impl Fn(Option<i32>, &str) -> bool,
) -> Result<Option<GitOutput>, PackageError> {
    if output.status.success() {
        return Ok(Some(output));
    }
    let stderr = output.stderr_lossy().trim().to_owned();
    if not_found(output.status.code(), &stderr) {
        return Ok(None);
    }
    Ok(Some(require_git_success(output, args)?))
}

/// Silent exit 1 is how `--quiet` git plumbing reports a missing object or ref.
fn quiet_miss(code: Option<i32>, stderr: &str) -> bool {
    code == Some(1) && stderr.is_empty()
}

/// Resolves a revision expression to a commit SHA; `None` when it does not exist.
fn rev_parse_commit(
    programs: &ProgramTable,
    cache_dir: &Path,
    rev: &str,
) -> Result<Option<String>, PackageError> {
    let spec = format!("{rev}^{{commit}}");
    let found = lookup(
        programs,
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
    Ok(found.map(|out| out.stdout_lossy().trim().to_owned()))
}

/// Resolves `git_ref` (or the repository's default branch) to `(resolved_ref, commit_sha)`.
pub(super) fn resolve_target_commit(
    programs: &ProgramTable,
    cache_dir: &Path,
    git_ref: Option<&str>,
    allow_file: bool,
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
        let args = [
            "fetch",
            FULL_HISTORY,
            "--no-recurse-submodules",
            "--no-tags",
            "--",
            "origin",
            trimmed,
        ];
        let fetched = lookup_result(
            fetch_staged(
                programs,
                cache_dir,
                &args,
                allow_file,
                MAX_CACHE_OBJECT_BYTES,
                None,
            )?,
            &args,
            |_, stderr| {
                stderr.contains("couldn't find remote ref")
                    || stderr.contains("not our ref")
                    || stderr.contains("unadvertised object")
                    || stderr.contains("invalid refspec")
            },
        )?;
        if fetched.is_some()
            && let Some(sha) = rev_parse_commit(programs, cache_dir, "FETCH_HEAD")?
        {
            return Ok((Some(trimmed.to_owned()), sha));
        }

        for candidate in [
            format!("refs/remotes/origin/{trimmed}"),
            format!("refs/tags/{trimmed}"),
            trimmed.to_owned(),
        ] {
            if let Some(sha) = rev_parse_commit(programs, cache_dir, &candidate)? {
                return Ok((Some(trimmed.to_owned()), sha));
            }
        }
        return Err(PackageError::InvalidRef {
            git_ref: trimmed.to_owned(),
        });
    }

    let symbolic = lookup(
        programs,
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
        if let Some(sha) = rev_parse_commit(programs, cache_dir, &branch_ref)? {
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
        if let Some(sha) = rev_parse_commit(programs, cache_dir, fallback)? {
            let branch = fallback
                .strip_prefix("refs/remotes/origin/")
                .map(str::to_owned);
            return Ok((branch, sha));
        }
    }

    Err(PackageError::NoDefaultCommit)
}

fn validate_tree_path(path: &str) -> Result<(), PackageError> {
    if !path.split('/').all(is_safe_tree_component) {
        return Err(PackageError::UnsafeTreePath {
            path: path.to_owned(),
        });
    }
    Ok(())
}

/// Reads all files inside `upstream_path` at `commit` from the cache git object database.
pub(super) fn read_tree_files(
    programs: &ProgramTable,
    cache_dir: &Path,
    commit: &str,
    upstream_path: &str,
    budget: &mut PackageReadBudget,
) -> Result<ReadFiles, PackageError> {
    read_tree(
        programs,
        cache_dir,
        commit,
        Some(upstream_path),
        TreeScope::Subtree,
        budget,
    )
}

/// Reads only direct license candidates at the given upstream path.
pub(super) fn read_license_files(
    programs: &ProgramTable,
    cache_dir: &Path,
    commit: &str,
    upstream_path: &str,
    budget: &mut PackageReadBudget,
) -> Result<ReadFiles, PackageError> {
    read_tree(
        programs,
        cache_dir,
        commit,
        Some(upstream_path),
        TreeScope::Licenses,
        budget,
    )
}

fn read_tree(
    programs: &ProgramTable,
    cache_dir: &Path,
    commit: &str,
    upstream_path: Option<&str>,
    scope: TreeScope,
    budget: &mut PackageReadBudget,
) -> Result<ReadFiles, PackageError> {
    let subtree = upstream_path.filter(|path| *path != ".");
    if let Some(path) = subtree {
        validate_tree_path(path)?;
    }
    let mut args = vec!["ls-tree"];
    if scope == TreeScope::Subtree || subtree.is_some() {
        args.push("-r");
    }
    args.extend(["-l", "-z", "--full-tree", "--end-of-options", commit]);
    if let Some(path) = upstream_path.filter(|path| *path != ".") {
        args.push("--");
        args.push(path);
    }

    let output = run_git_bounded(programs, Some(cache_dir), args, MAX_TREE_OUTPUT_BYTES)?;
    let prefix = upstream_path
        .filter(|path| *path != ".")
        .map_or_default(|path| format!("{}/", path.trim_matches('/')));

    let mut read = ReadFiles::default();
    for record in output.stdout.split(|b| *b == 0) {
        if record.is_empty() {
            continue;
        }
        let line = String::from_utf8_lossy(record);
        let Some((meta, raw_path)) = line.split_once('\t') else {
            continue;
        };
        let mut parts = meta.split_whitespace();
        let Some(mode) = parts.next() else {
            continue;
        };
        let obj_type = parts.next();
        let Some(blob_sha) = parts.next() else {
            continue;
        };
        let size = parts.next().and_then(|value| value.parse::<u64>().ok());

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
        if scope == TreeScope::Licenses && (rel_str.contains('/') || !is_license_candidate(rel_str))
        {
            continue;
        }

        if std::str::from_utf8(record).is_err() {
            return Err(PackageError::UnsafeTreePath {
                path: raw_path.to_owned(),
            });
        }
        validate_tree_path(raw_path)?;
        if mode == "120000" {
            budget.charge(rel_str, 0)?;
            read.skipped_symlinks.push(rel_str.to_owned());
            continue;
        }
        if mode == "160000" || obj_type != Some("blob") {
            continue;
        }

        let Some(size) = size else {
            return Err(PackageError::MissingTreeSize {
                path: rel_str.to_owned(),
            });
        };
        budget.charge(rel_str, size)?;
        // The size in ls-tree belongs to the same immutable Git object.
        let blob = run_git_bounded(
            programs,
            Some(cache_dir),
            ["cat-file", "blob", blob_sha],
            size,
        )?;
        read.files.insert(PathBuf::from(rel_str), blob.stdout);
    }

    Ok(read)
}

fn is_license_candidate(name: &str) -> bool {
    LICENSE_CANDIDATES
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(name))
}

fn check_blob_size(path: &str, size: u64, limits: PackageLimits) -> Result<(), PackageError> {
    if size > limits.blob_bytes {
        return Err(PackageError::BlobTooLarge {
            path: path.to_owned(),
            size,
            limit: limits.blob_bytes,
        });
    }
    Ok(())
}

fn check_total_size(total: u64, size: u64, limits: PackageLimits) -> Result<u64, PackageError> {
    let total = total.saturating_add(size);
    if total > limits.total_bytes {
        return Err(PackageError::PackageTooLarge {
            size: total,
            limit: limits.total_bytes,
        });
    }
    Ok(total)
}

fn check_file_count(count: usize, limits: PackageLimits) -> Result<(), PackageError> {
    if count >= limits.file_count {
        return Err(PackageError::TooManyFiles {
            count: count + 1,
            limit: limits.file_count,
        });
    }
    Ok(())
}

fn read_package_file(
    path: &Path,
    relative: &str,
    total: u64,
    limits: PackageLimits,
) -> Result<Vec<u8>, PackageError> {
    let file = std::fs::File::open(path).map_err(|source| PackageError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    read_package_stream(path, file, relative, total, limits)
}

fn read_package_stream(
    path: &Path,
    reader: impl Read,
    relative: &str,
    total: u64,
    limits: PackageLimits,
) -> Result<Vec<u8>, PackageError> {
    let remaining = limits.total_bytes - total;
    let limit = limits.blob_bytes.min(remaining);
    read_bounded(reader, limit)
        .map_err(|source| PackageError::Io {
            path: path.to_path_buf(),
            source,
        })?
        .ok_or_else(|| {
            // A mutable file can differ from its metadata. Report the first byte
            // that crossed the active limit without reading the rest.
            if remaining < limits.blob_bytes {
                PackageError::PackageTooLarge {
                    size: limits.total_bytes + 1,
                    limit: limits.total_bytes,
                }
            } else {
                PackageError::BlobTooLarge {
                    path: relative.to_owned(),
                    size: limits.blob_bytes + 1,
                    limit: limits.blob_bytes,
                }
            }
        })
}

/// Test-only hook for the aggregate package budget regression test.
#[cfg(feature = "test-support")]
pub(crate) fn probe_bounded_package_read(
    reader: impl Read,
    total: u64,
    blob_bytes: u64,
    total_bytes: u64,
) -> Result<usize, PackageError> {
    let limits = PackageLimits {
        blob_bytes,
        total_bytes,
        file_count: usize::MAX,
    };
    read_package_stream(Path::new("<probe>"), reader, "probe.bin", total, limits)
        .map(|bytes| bytes.len())
}

/// Discovers regular `SKILL.md` markers from a commit, with no working tree.
pub(super) fn discover_skills(
    programs: &ProgramTable,
    repo_dir: &Path,
    commit: &str,
    package_name: &str,
) -> Result<Vec<DiscoveredSkill>, PackageError> {
    let output = run_git_bounded(
        programs,
        Some(repo_dir),
        [
            "ls-tree",
            "-r",
            "-z",
            "--full-tree",
            "--end-of-options",
            commit,
        ],
        MAX_TREE_OUTPUT_BYTES,
    )?;
    let mut found = Vec::new();
    for record in output.stdout.split(|byte| *byte == 0) {
        let line = String::from_utf8_lossy(record);
        let Some((meta, path)) = line.split_once('\t') else {
            continue;
        };
        let (upstream_path, name) = path.rsplit_once('/').unwrap_or((".", path));
        if name != "SKILL.md"
            || !matches!(meta.split_whitespace().next(), Some("100644" | "100755"))
        {
            continue;
        }
        if std::str::from_utf8(record).is_err() {
            return Err(PackageError::UnsafeTreePath {
                path: path.to_owned(),
            });
        }
        validate_tree_path(path)?;
        if upstream_path.chars().any(|c| c.is_control() || c == '`') {
            return Err(PackageError::UnsafeUpstreamPath {
                path: upstream_path.to_owned(),
            });
        }
        let local_name = if upstream_path == "." {
            package_name
        } else {
            upstream_path.rsplit('/').next().unwrap_or(upstream_path)
        };
        check_file_count(found.len(), PackageLimits::default())?;
        found.push(DiscoveredSkill {
            local_name: local_name.to_owned(),
            upstream_path: upstream_path.to_owned(),
        });
    }
    found.sort_by(|a, b| a.upstream_path.cmp(&b.upstream_path));
    Ok(found)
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

/// Returns `Ok(true)` if `path` exists and is not a symlink, `Ok(false)` if missing,
/// and `Err(SymlinkNotAllowed)` if `path` is a symlink.
pub(super) fn ensure_not_symlink(path: &Path) -> Result<bool, PackageError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(PackageError::SymlinkNotAllowed {
            path: path.to_path_buf(),
        }),
        Ok(_) => Ok(true),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(source) => Err(PackageError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Reads all files under `dir` recursively (excluding `.git` and symlinks) keyed by relative path.
///
/// Every real path must stay under one of `allowed_roots` after canonicalization.
pub(super) fn read_dir_files(
    dir: &Path,
    allowed_roots: &[PathBuf],
) -> Result<ReadFiles, PackageError> {
    let mut read = ReadFiles::default();
    if !ensure_not_symlink(dir)? {
        return Ok(read);
    }
    let canon_dir = std::fs::canonicalize(dir).map_err(|source| PackageError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    if !allowed_roots.iter().any(|root| canon_dir.starts_with(root)) {
        return Err(PackageError::UnsafeTreePath {
            path: dir.display().to_string(),
        });
    }
    let mut total_bytes = 0_u64;
    collect_dir_files(
        &canon_dir,
        &canon_dir,
        allowed_roots,
        &mut read,
        &mut total_bytes,
    )?;
    Ok(read)
}

fn collect_dir_files(
    root: &Path,
    current: &Path,
    allowed_roots: &[PathBuf],
    read: &mut ReadFiles,
    total_bytes: &mut u64,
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
        let rel = path.strip_prefix(root).unwrap_or(&path).to_path_buf();
        if file_type.is_symlink() {
            read.skipped_symlinks.push(rel.display().to_string());
            continue;
        }
        if file_type.is_dir() {
            let canon_path = std::fs::canonicalize(&path).map_err(|source| PackageError::Io {
                path: path.clone(),
                source,
            })?;
            if !allowed_roots
                .iter()
                .any(|allowed| canon_path.starts_with(allowed))
            {
                return Err(PackageError::UnsafeTreePath {
                    path: rel.display().to_string(),
                });
            }
            collect_dir_files(root, &canon_path, allowed_roots, read, total_bytes)?;
        } else if file_type.is_file() {
            let rel_str = rel.to_string_lossy();
            let limits = PackageLimits::default();
            check_file_count(read.files.len(), limits)?;
            let bytes = read_package_file(&path, &rel_str, *total_bytes, limits)?;
            *total_bytes += bytes.len() as u64;
            read.files.insert(rel, bytes);
        }
    }
    Ok(())
}

/// Hashes a skill tree deterministically for package ownership checks.
pub(super) fn content_hash(files: &BTreeMap<PathBuf, Vec<u8>>) -> String {
    let mut hasher = Sha256::new();
    for (rel, bytes) in files {
        let rel = rel.to_string_lossy().replace('\\', "/");
        hasher.update((rel.len() as u64).to_le_bytes());
        hasher.update(rel.as_bytes());
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    }
    format!("sha256:{:x}", hasher.finalize())
}

/// Writes `files` into `dest_dir`, creating parent directories as needed.
pub(super) fn write_tree_files(
    dest_dir: &Path,
    files: &BTreeMap<PathBuf, Vec<u8>>,
) -> Result<(), PackageError> {
    for rel in files.keys() {
        let mut has_parts = false;
        for component in rel.components() {
            match component {
                Component::Normal(part) => {
                    has_parts = true;
                    let part_str = part.to_string_lossy();
                    if !is_safe_tree_component(&part_str) {
                        return Err(PackageError::UnsafeTreePath {
                            path: rel.display().to_string(),
                        });
                    }
                }
                _ => {
                    return Err(PackageError::UnsafeTreePath {
                        path: rel.display().to_string(),
                    });
                }
            }
        }
        if !has_parts {
            return Err(PackageError::UnsafeTreePath {
                path: rel.display().to_string(),
            });
        }
    }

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
        let programs = ProgramTable::default();
        for git_ref in [Some("main"), None] {
            assert!(
                matches!(
                    resolve_target_commit(&programs, missing, git_ref, false),
                    Err(PackageError::Git(GitError::Spawn { .. }))
                ),
                "ref {git_ref:?} must surface the spawn error"
            );
        }
    }

    #[test]
    fn validate_tree_path_rejects_ntfs_and_hfs_git_aliases() {
        for bad in [".git.", ".git ", ".GIT", ".g\u{200c}it", "git~1"] {
            assert!(
                matches!(
                    validate_tree_path(bad),
                    Err(PackageError::UnsafeTreePath { .. })
                ),
                "`{bad}` must be rejected"
            );
        }
        for ok in [".gitignore", ".github", "a.b"] {
            assert!(validate_tree_path(ok).is_ok(), "`{ok}` must be accepted");
        }
    }

    #[cfg(unix)]
    #[test]
    fn read_dir_files_rejects_paths_outside_allowed_roots_through_symlinked_parent() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = temp.path().join("store");
        let outside = temp.path().join("outside");
        std::fs::create_dir_all(store.join("skills")).expect("store skills");
        std::fs::create_dir_all(outside.join("sub")).expect("outside sub");
        std::fs::write(outside.join("sub/secret.txt"), "secret").expect("secret");
        std::fs::remove_dir(store.join("skills")).expect("remove skills dir");
        std::os::unix::fs::symlink(&outside, store.join("skills")).expect("symlink skills");

        let allowed = store_skills_root(&store).expect("allowed root");
        let escaped = store.join("skills/sub");
        assert!(
            matches!(
                read_dir_files(&escaped, &[allowed]),
                Err(PackageError::UnsafeTreePath { .. })
            ),
            "a directory behind a symlinked `skills/` must be rejected"
        );
    }

    #[cfg(unix)]
    #[test]
    fn read_dir_files_skips_and_reports_symlinks() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("skills");
        std::fs::create_dir_all(&root).expect("skills dir");
        std::fs::write(root.join("SKILL.md"), "body").expect("skill");
        std::fs::write(temp.path().join("outside.txt"), "secret").expect("outside");
        std::os::unix::fs::symlink(temp.path().join("outside.txt"), root.join("leak.txt"))
            .expect("symlink");

        let allowed = std::fs::canonicalize(&root).expect("canonical root");
        let read = read_dir_files(&root, &[allowed]).expect("read files");
        assert_eq!(read.files.len(), 1);
        assert!(read.files.contains_key(Path::new("SKILL.md")));
        assert_eq!(read.skipped_symlinks, vec!["leak.txt".to_owned()]);
    }

    #[test]
    fn read_dir_files_rejects_oversized_blobs() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("skill");
        std::fs::create_dir_all(&root).expect("skill dir");
        let oversized = usize::try_from(MAX_BLOB_BYTES + 1).expect("limit fits usize");
        std::fs::write(root.join("big.bin"), vec![0_u8; oversized]).expect("big file");

        let allowed = std::fs::canonicalize(&root).expect("canonical root");
        assert!(matches!(
            read_dir_files(&root, &[allowed]),
            Err(PackageError::BlobTooLarge {
                limit: MAX_BLOB_BYTES,
                ..
            })
        ));
    }

    #[test]
    fn write_tree_files_rejects_ntfs_and_hfs_git_aliases() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut files = BTreeMap::new();
        files.insert(PathBuf::from(".git."), Vec::new());
        assert!(matches!(
            write_tree_files(dir.path(), &files),
            Err(PackageError::UnsafeTreePath { .. })
        ));
    }

    #[test]
    fn discard_backup_ignores_a_failed_removal() {
        let temp = tempfile::tempdir().expect("tempdir");
        let backup = temp.path().join("package-cache-backup");
        // A regular file is not a backup directory, so removal must fail.
        fs::write(&backup, b"not a directory").expect("backup file");

        discard_backup(&backup);

        assert!(backup.exists(), "a failed removal must not panic or remove");
    }

    fn commit_fixture(dir: &Path, files: &[(&str, &[u8])]) -> String {
        let run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .current_dir(dir)
                .args(args)
                .env("GIT_AUTHOR_NAME", "Zaino Test")
                .env("GIT_AUTHOR_EMAIL", "test@zaino.local")
                .env("GIT_COMMITTER_NAME", "Zaino Test")
                .env("GIT_COMMITTER_EMAIL", "test@zaino.local")
                .output()
                .expect("spawn git");
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        run(&["init", "--initial-branch=main"]);
        for (rel, bytes) in files {
            let path = dir.join(rel);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("create parent");
            std::fs::write(&path, bytes).expect("write fixture file");
        }
        run(&["add", "-A"]);
        run(&["commit", "-m", "fixture"]);
        run(&["rev-parse", "HEAD"])
    }

    fn small_budget(blob_bytes: u64, total_bytes: u64, file_count: usize) -> PackageReadBudget {
        PackageReadBudget {
            limits: PackageLimits {
                blob_bytes,
                total_bytes,
                file_count,
            },
            ..PackageReadBudget::default()
        }
    }

    #[test]
    fn read_tree_files_applies_limits_to_the_skill_subtree() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path();
        let programs = ProgramTable::default();
        let commit = commit_fixture(
            dir,
            &[
                ("skills/alpha/SKILL.md", b"body"),
                ("skills/alpha/big.txt", b"12345"),
                ("skills/alpha/other.txt", b"1234"),
            ],
        );

        assert!(matches!(
            read_tree(
                &programs,
                dir,
                &commit,
                Some("skills/alpha"),
                TreeScope::Subtree,
                &mut small_budget(4, 1000, 100),
            ),
            Err(PackageError::BlobTooLarge { limit: 4, .. })
        ));
        assert!(matches!(
            read_tree(
                &programs,
                dir,
                &commit,
                Some("skills/alpha"),
                TreeScope::Subtree,
                &mut small_budget(100, 8, 100),
            ),
            Err(PackageError::PackageTooLarge { limit: 8, .. })
        ));
        assert!(matches!(
            read_tree(
                &programs,
                dir,
                &commit,
                Some("skills/alpha"),
                TreeScope::Subtree,
                &mut small_budget(100, 1000, 2),
            ),
            Err(PackageError::TooManyFiles { count: 3, limit: 2 })
        ));
        let read = read_tree(
            &programs,
            dir,
            &commit,
            Some("skills/alpha"),
            TreeScope::Subtree,
            &mut PackageReadBudget::default(),
        )
        .expect("read subtree");
        assert_eq!(read.files.len(), 3);
    }

    #[test]
    fn read_root_license_files_ignores_nested_and_unrelated_top_level_files() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path();
        let programs = ProgramTable::default();
        let commit = commit_fixture(
            dir,
            &[
                ("LICENSE", b"MIT"),
                ("README.md", b"readme"),
                ("skills/alpha/LICENSE", b"nested"),
                ("skills/alpha/SKILL.md", b"body"),
            ],
        );

        let read = read_tree(
            &programs,
            dir,
            &commit,
            None,
            TreeScope::Licenses,
            &mut small_budget(100, 1000, 1),
        )
        .expect("read root licenses");
        assert_eq!(read.files.len(), 1);
        assert_eq!(
            read.files.get(Path::new("LICENSE")).map(Vec::as_slice),
            Some(&b"MIT"[..])
        );
    }

    #[test]
    fn package_budget_spans_root_license_and_multiple_skills() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path();
        let commit = commit_fixture(
            dir,
            &[
                ("LICENSE", b"MIT"),
                ("a/SKILL.md", b"abc"),
                ("b/SKILL.md", b"def"),
            ],
        );
        let programs = ProgramTable::default();
        let mut budget = small_budget(9, 8, 10);
        read_license_files(&programs, dir, &commit, ".", &mut budget).expect("root license fits");
        read_tree_files(&programs, dir, &commit, "a", &mut budget).expect("first skill fits");
        assert!(matches!(
            read_tree_files(&programs, dir, &commit, "b", &mut budget),
            Err(PackageError::PackageTooLarge { size: 9, limit: 8 })
        ));
    }

    #[test]
    fn sync_cache_repo_refuses_unc_paths_before_git_runs() {
        let temp = tempfile::tempdir().expect("tempdir");
        let programs = ProgramTable::default();
        for repo in [r"\\host\share\repo", "//host/share/repo"] {
            let cache = temp.path().join("cache");
            let err = sync_cache_repo_with_limit(&programs, &cache, repo, 4096)
                .expect_err("UNC repository must be refused");
            assert!(matches!(err, PackageError::UncRepo), "{repo}: {err:?}");
            let message = err.to_string();
            assert!(
                message.contains("UNC paths are not supported as package repositories")
                    && message.contains("map a drive letter")
                    && message.contains("ssh/https URL"),
                "{repo}: {message}"
            );
            assert!(!cache.exists(), "{repo}: refusal must not create a cache");
        }
    }

    fn check_rejected_clone(programs: &ProgramTable, cache: &Path, repo: &str, parent: &Path) {
        assert!(matches!(
            sync_cache_repo_with_limit(programs, cache, repo, 1),
            Err(PackageError::Git(GitError::TransferTooLarge {
                limit: 1,
                ..
            }))
        ));
        assert!(!cache.exists());
        assert_eq!(fs::read_dir(parent).expect("fixture parent").count(), 2);
    }

    fn pack_snapshot(packs: &Path) -> BTreeMap<std::ffi::OsString, Vec<u8>> {
        fs::read_dir(packs)
            .expect("pack directory")
            .map(|entry| {
                let entry = entry.expect("pack entry");
                (
                    entry.file_name(),
                    fs::read(entry.path()).expect("pack bytes"),
                )
            })
            .collect()
    }
    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "Test simulates an interrupted package cache swap"
    )]
    fn package_transfer_limits_clone_and_fetch_from_a_bare_repo() {
        let temp = tempfile::tempdir().expect("tempdir");
        let programs = ProgramTable::default();
        let upstream = temp.path().join("upstream.git");
        let source = temp.path().join("source");
        std::fs::create_dir(&source).expect("source");
        let commit = commit_fixture(&source, &[("SKILL.md", b"fixture")]);
        let repo = upstream.to_str().expect("UTF-8 upstream path");
        crate::git::run_git_with_protocol(
            &programs,
            Some(&source),
            ["clone", "--bare", "--", ".", repo],
            true,
        )
        .expect("bare fixture");

        let cache = temp.path().join("cache");
        check_rejected_clone(&programs, &cache, repo, temp.path());

        sync_cache_repo_with_limit(&programs, &cache, repo, 4096).expect("clone within budget");
        sync_cache_repo_with_limit(&programs, &cache, repo, 4096)
            .expect("fetch with no upstream changes");
        assert!(!cache.join("SKILL.md").exists());
        let packs = cache.join(".git/objects/pack");
        let snapshot = || pack_snapshot(&packs);
        let before = snapshot();
        let payload: Vec<u8> = (0_u32..4096)
            .flat_map(|seed| Sha256::digest(seed.to_le_bytes()))
            .collect();
        fs::write(source.join("SKILL.md"), payload).expect("new blob");
        run_git(&programs, Some(&source), ["add", "SKILL.md"]).expect("add blob");
        run_git(
            &programs,
            Some(&source),
            [
                "-c",
                "user.name=Zaino Test",
                "-c",
                "user.email=test@zaino.local",
                "commit",
                "-m",
                "update",
            ],
        )
        .expect("new commit");
        crate::git::run_git_with_protocol(
            &programs,
            Some(&source),
            ["push", "--", repo, "main"],
            true,
        )
        .expect("advance bare upstream");
        let new_commit = rev_parse_commit(&programs, &source, "HEAD").expect("new commit ID");

        // The object count fits and the pack data crosses the remaining budget.
        let limit = 4096;
        let rejected_clone = temp.path().join("rejected-clone");
        assert!(matches!(
            sync_cache_repo_with_limit(&programs, &rejected_clone, repo, limit),
            Err(PackageError::Git(GitError::TransferTooLarge {
                limit: 4096,
                ..
            }))
        ));
        let evidence = crate::git::GUARD_EVIDENCE.take();
        assert!(
            evidence.refused || evidence.pack_limit_error,
            "clone must hit the pack guard"
        );
        assert!(!rejected_clone.exists());
        assert!(matches!(
            sync_cache_repo_with_limit(&programs, &cache, repo, limit),
            Err(PackageError::Git(GitError::TransferTooLarge {
                limit: 4096,
                ..
            }))
        ));
        let evidence = crate::git::GUARD_EVIDENCE.take();
        assert!(
            evidence.refused || evidence.pack_limit_error,
            "fetch must hit the pack guard"
        );
        assert_eq!(snapshot(), before);
        assert_eq!(
            fs::read_dir(temp.path()).expect("fixture parent").count(),
            4
        );
        assert_eq!(
            rev_parse_commit(&programs, &cache, "refs/remotes/origin/main").expect("old commit"),
            Some(commit)
        );

        // Simulate interruption after the live Git directory moved aside.
        let backup = cache_backup(&cache);
        fs::create_dir_all(backup.parent().expect("backup parent")).expect("recovery directory");
        fs::rename(cache.join(".git"), &backup).expect("move live cache to recovery");
        assert!(matches!(
            sync_cache_repo_with_limit(&programs, &cache, repo, limit),
            Err(PackageError::Git(GitError::TransferTooLarge {
                limit: 4096,
                ..
            }))
        ));
        assert!(!backup.exists());
        assert_eq!(snapshot(), before);

        sync_cache_repo_with_limit(&programs, &cache, repo, 192 * 1024)
            .expect("fetch within budget");
        assert!(
            crate::git::GUARD_EVIDENCE.take().limited,
            "successful fetch must use the pack guard"
        );
        assert_eq!(
            rev_parse_commit(&programs, &cache, "refs/remotes/origin/main")
                .expect("updated commit"),
            new_commit
        );
        assert!(snapshot().values().map(Vec::len).sum::<usize>() <= 192 * 1024);
    }

    #[test]
    fn discover_skills_rejects_backticks_in_upstream_paths() {
        let temp = tempfile::tempdir().expect("tempdir");
        let programs = ProgramTable::default();
        let commit = commit_fixture(temp.path(), &[("skills/bad`name/SKILL.md", b"body")]);

        assert!(matches!(
            discover_skills(&programs, temp.path(), &commit, "pkg"),
            Err(PackageError::UnsafeUpstreamPath { .. })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn discover_skills_rejects_control_characters_in_upstream_paths() {
        let temp = tempfile::tempdir().expect("tempdir");
        let programs = ProgramTable::default();
        let commit = commit_fixture(temp.path(), &[("skills/bad\nname/SKILL.md", b"body")]);

        assert!(matches!(
            discover_skills(&programs, temp.path(), &commit, "pkg"),
            Err(PackageError::UnsafeUpstreamPath { .. })
        ));
    }
}
