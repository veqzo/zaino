//! Skill package management (`add`, `list`, `update`, `remove`) for `zaino-daemon`.

mod cache;
mod merge;
mod patches;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use thiserror::Error;
use zaino_config::{
    PackageManifest, PackageManifestError, PackageName, PackageNameError, PackageSkill, StoreRoot,
    ThirdPartyNoticeEntry, has_embedded_repo_credentials, is_safe_single_segment,
    load_package_manifest_file, load_package_manifests, render_third_party_notices,
};
use zaino_harness::FilePermissions;

use self::cache::{
    DiscoveredSkill, PackageReadBudget, content_hash, discover_skills, ensure_not_symlink,
    lock_cache, read_dir_files, read_license_files, read_tree_files, reject_option_like,
    resolve_target_commit, select_skills, store_skills_root, sync_cache_repo, write_tree_files,
};

pub(crate) use self::cache::{MAX_BLOB_BYTES, MAX_PACKAGE_BYTES};
use self::merge::{StagedSkillMerge, apply_staged_skill_trees, stage_package_merge};
use self::patches::{read_existing_patch_summaries, sync_package_patches};
use crate::generate::atomic_write::write_bytes_atomic;
use crate::git::{GitError, is_local_repo, run_git_with_protocol};
use crate::paths::DaemonPaths;
use crate::programs::ProgramTable;

#[cfg(feature = "test-support")]
pub(crate) use self::cache::probe_bounded_package_read;
pub use self::patches::PackageSkillPatch;

/// Options for `zaino-daemon package add`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageAddOptions {
    /// Git repository URL or local path.
    pub repo: String,
    /// Optional branch, tag, or commit ref to pin.
    pub git_ref: Option<String>,
    /// Optional skill paths or names to install; empty installs all discovered skills.
    pub skills: Vec<String>,
}

/// Summary returned after `package add`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageAddReport {
    /// Installed package manifest.
    pub manifest: PackageManifest,
    /// Path to `THIRD_PARTY_NOTICES.md`.
    pub notices_path: PathBuf,
    /// Symlinked upstream paths that were skipped.
    pub skipped_symlinks: Vec<String>,
}

/// Discovered skill metadata returned by `discover_package`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredSkillInfo {
    /// Skill name.
    pub name: String,
    /// Repository-relative POSIX path to the skill directory.
    pub rel_path: String,
    /// Detected license name, if any.
    pub license: Option<String>,
}

/// Summary returned by `discover_package`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageDiscoverReport {
    /// Repository URL or path.
    pub repo: String,
    /// Resolved commit SHA.
    pub commit: String,
    /// Discovered skills inside the repository.
    pub skills: Vec<DiscoveredSkillInfo>,
}

/// Upstream status returned by `package list` via `git ls-remote`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpstreamStatus {
    /// Remote ref matches the pinned commit.
    UpToDate,
    /// Remote ref points to a newer/different commit.
    UpdateAvailable {
        /// Upstream commit SHA reported by `git ls-remote`.
        commit: String,
    },
    /// Pinned to a commit SHA, so there is no upstream ref to compare.
    PinnedToCommit,
    /// Checking the upstream ref failed (for example, offline or unreachable).
    CheckFailed(String),
}

/// One installed package entry reported by `package list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageListEntry {
    /// Loaded package manifest.
    pub manifest: PackageManifest,
    /// Local patch summaries per skill.
    pub patches: Vec<PackageSkillPatch>,
    /// Result of checking upstream via `git ls-remote`.
    pub upstream: UpstreamStatus,
}

/// Options for `zaino-daemon package update`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageUpdateOptions {
    /// Optional package name; when `None`, updates all installed packages.
    pub name: Option<String>,
    /// Optional new ref to switch to (only valid when `name` is `Some`).
    pub git_ref: Option<String>,
    /// Write git conflict markers into Store files instead of aborting cleanly.
    pub write_conflicts: bool,
}

/// Outcome for one package processed by `package update`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageUpdateOutcome {
    /// Package name.
    pub name: PackageName,
    /// Commit SHA before update.
    pub old_commit: String,
    /// Commit SHA after update.
    pub new_commit: String,
    /// Whether the commit or ref actually changed.
    pub updated: bool,
    /// Conflicting Store-relative paths (only non-empty when `write_conflicts = true`).
    pub conflicts: Vec<String>,
    /// Symlinked upstream paths that were skipped.
    pub skipped_symlinks: Vec<String>,
}

/// Summary returned after `package update`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageUpdateReport {
    /// Per-package update outcomes.
    pub outcomes: Vec<PackageUpdateOutcome>,
}

/// Summary returned after `package remove`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageRemoveReport {
    /// Removed package name.
    pub name: PackageName,
    /// Local skill names removed from `~/.zaino/skills/`.
    pub removed_skills: Vec<String>,
}

/// Errors produced by `zaino-daemon package` commands.
#[derive(Debug, Error)]
pub enum PackageError {
    /// Store root has not been initialized yet.
    #[error("store directory `{path}` does not exist; run `zaino-daemon init` first")]
    MissingStore {
        /// Missing Store root path.
        path: PathBuf,
    },
    /// Invalid package name derived or provided.
    #[error(transparent)]
    InvalidName(#[from] PackageNameError),
    /// Manifest parsing, validation, or loading failed.
    #[error(transparent)]
    Manifest(#[from] PackageManifestError),
    /// Git subprocess invocation failed or timed out.
    #[error(transparent)]
    Git(#[from] GitError),
    /// Package is already installed.
    #[error("package `{name}` is already installed")]
    AlreadyInstalled {
        /// Existing package name.
        name: String,
    },
    /// Requested package is not installed.
    #[error("package `{name}` is not installed")]
    NotInstalled {
        /// Missing package name.
        name: String,
    },
    /// Target skill directory already exists in `~/.zaino/skills/`.
    #[error("skill `{skill}` already exists in store at `{path}`")]
    SkillAlreadyExists {
        /// Conflicting skill name.
        skill: String,
        /// Existing skill directory path.
        path: PathBuf,
    },
    /// Multiple selected skills resolved to the same local skill name.
    #[error("multiple selected skills map to the same local name `{skill}`")]
    DuplicateSkillName {
        /// Colliding local skill name.
        skill: String,
    },
    /// No `SKILL.md` directories were found in the repository.
    #[error("no skills (directories containing SKILL.md) found in repository")]
    NoSkillsFound,
    /// Requested `--skill` selector did not match any skill in the repository.
    #[error("skill `{skill}` not found in repository")]
    SkillNotFound {
        /// Unmatched `--skill` selector.
        skill: String,
    },
    /// Requested `--skill` selector matched more than one skill in the repository.
    #[error("skill selector `{skill}` is ambiguous; pass the full repository path")]
    AmbiguousSkill {
        /// Ambiguous `--skill` selector.
        skill: String,
    },
    /// Requested `--ref` could not be resolved in the upstream repository.
    #[error("could not resolve ref `{git_ref}` in upstream repository")]
    InvalidRef {
        /// Unresolved ref string.
        git_ref: String,
    },
    /// A repo or ref starts with `-` and could be parsed by git as an option.
    #[error("{field} `{value}` must not start with `-`")]
    OptionLikeArgument {
        /// Rejected input field (`repo` or `ref`).
        field: &'static str,
        /// Rejected value.
        value: String,
    },
    /// Repository URL contains embedded `user:pass@` credentials.
    #[error(
        "repository URL must not contain embedded credentials (user:pass@); configure a git credential helper instead"
    )]
    EmbeddedRepoCredentials,
    /// Repository path is a UNC share, which Git cannot use as a package source here.
    #[error(
        "UNC paths are not supported as package repositories; map a drive letter or use a local clone path or an ssh/https URL"
    )]
    UncRepo,
    /// Upstream repository tree contained an unsafe or traversal path.
    #[error("unsafe path `{path}` in upstream repository")]
    UnsafeTreePath {
        /// Rejected path string.
        path: String,
    },
    /// `git ls-tree` did not report a size for a blob.
    #[error("git did not report a size for `{path}`; refusing to read it")]
    MissingTreeSize {
        /// Path reported by `git ls-tree`.
        path: String,
    },
    /// Discovered upstream path contains characters that are unsafe in rendered output.
    #[error("upstream path `{path}` contains control characters or backticks")]
    UnsafeUpstreamPath {
        /// Rejected upstream path.
        path: String,
    },
    /// Encountered a symlink where a real directory or file is required.
    #[error("refusing to follow symlink at `{path}`")]
    SymlinkNotAllowed {
        /// Symlink path.
        path: PathBuf,
    },
    /// Upstream repository had no default branch or HEAD commit.
    #[error("could not resolve default commit from upstream repository")]
    NoDefaultCommit,
    /// One upstream file exceeds the per-file size limit.
    #[error("file `{path}` is {size} bytes, which exceeds the {limit}-byte limit")]
    BlobTooLarge {
        /// File path relative to the skill directory.
        path: String,
        /// Observed file size in bytes.
        size: u64,
        /// Allowed maximum in bytes.
        limit: u64,
    },
    /// The package tree exceeds the total size limit.
    #[error("package size {size} bytes exceeds the {limit}-byte limit")]
    PackageTooLarge {
        /// Accumulated package size in bytes.
        size: u64,
        /// Allowed maximum in bytes.
        limit: u64,
    },
    /// The package tree contains too many files.
    #[error("package has {count} files, which exceeds the {limit}-file limit")]
    TooManyFiles {
        /// Observed file count.
        count: usize,
        /// Allowed maximum.
        limit: usize,
    },
    /// `package remove` found modified or unverified skills and force was not set.
    #[error(
        "refusing to remove package `{name}`; modified or unverified skills require force:\n{}",
        reasons.iter().map(|r| format!("  {r}")).collect::<Vec<_>>().join("\n")
    )]
    RemoveRefused {
        /// Package name.
        name: String,
        /// Skills that could not be verified.
        reasons: Vec<String>,
    },
    /// `--ref` was passed to `package update` without a package name.
    #[error("`--ref` requires specifying a package name")]
    RefWithoutPackageName,
    /// Three-way merge hit conflicts and `--write-conflicts` was not passed.
    #[error(
        "update aborted for package(s) `{}` due to conflicts (store unchanged):\n{}",
        packages.join("`, `"),
        conflicts.iter().map(|c| format!("  {c}")).collect::<Vec<_>>().join("\n")
    )]
    MergeConflict {
        /// Packages that hit merge conflicts.
        packages: Vec<String>,
        /// Conflicting Store-relative paths across all packages.
        conflicts: Vec<String>,
    },
    /// Filesystem I/O failed.
    #[error("filesystem error at `{path}`: {source}")]
    Io {
        /// Path involved in the failing operation.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: std::io::Error,
    },
}

/// Discovers skills inside a git repository without installing them into the Store.
pub fn discover_package(
    paths: &DaemonPaths,
    repo: &str,
    git_ref: Option<&str>,
) -> Result<PackageDiscoverReport, PackageError> {
    reject_option_like("repo", repo)?;
    if has_embedded_repo_credentials(repo) {
        return Err(PackageError::EmbeddedRepoCredentials);
    }
    if let Some(r) = git_ref {
        reject_option_like("ref", r)?;
    }
    let pkg_name = PackageName::from_repo(repo)?;
    let allow_file = is_local_repo(repo);
    let programs = paths.programs();
    let cache_dir = paths.skill_package_cache_dir().join(pkg_name.as_str());
    let _cache_lock = lock_cache(&cache_dir)?;
    sync_cache_repo(programs, &cache_dir, repo)?;
    let (_resolved_ref, commit) = resolve_target_commit(programs, &cache_dir, git_ref, allow_file)?;
    let discovered = discover_skills(programs, &cache_dir, &commit, pkg_name.as_str())?;
    let mut budget = PackageReadBudget::default();
    let root_files = read_license_files(programs, &cache_dir, &commit, ".", &mut budget)?.files;
    let license_name = |(name, bytes): (String, Vec<u8>)| {
        zaino_config::detect_license_name(&String::from_utf8_lossy(&bytes), &name)
    };
    let root_license = merge::find_license_in_tree(&root_files).map(license_name);
    let mut skills = Vec::with_capacity(discovered.len());
    for skill in discovered {
        let license = if skill.upstream_path == "." {
            root_license.clone()
        } else {
            let files = read_license_files(
                programs,
                &cache_dir,
                &commit,
                &skill.upstream_path,
                &mut budget,
            )?
            .files;
            merge::find_license_in_tree(&files)
                .map(license_name)
                .or_else(|| root_license.clone())
        };
        skills.push(DiscoveredSkillInfo {
            name: skill.local_name,
            rel_path: skill.upstream_path,
            license,
        });
    }

    Ok(PackageDiscoverReport {
        repo: repo.to_owned(),
        commit,
        skills,
    })
}

/// Installs a Skill package from a git repository into the Store.
pub fn add_package(
    paths: &DaemonPaths,
    opts: &PackageAddOptions,
) -> Result<PackageAddReport, PackageError> {
    reject_option_like("repo", &opts.repo)?;
    if has_embedded_repo_credentials(&opts.repo) {
        return Err(PackageError::EmbeddedRepoCredentials);
    }
    if let Some(git_ref) = &opts.git_ref {
        reject_option_like("ref", git_ref)?;
    }
    ensure_store_initialized(paths.store_root())?;
    let pkg_name = PackageName::from_repo(&opts.repo)?;
    let manifest_path = manifest_file_path(paths.store_root(), &pkg_name);
    if manifest_path.exists() {
        return Err(PackageError::AlreadyInstalled {
            name: pkg_name.as_str().to_owned(),
        });
    }

    let allow_file = is_local_repo(&opts.repo);
    let programs = paths.programs();
    let cache_dir = paths.skill_package_cache_dir().join(pkg_name.as_str());
    let _cache_lock = lock_cache(&cache_dir)?;
    sync_cache_repo(programs, &cache_dir, &opts.repo)?;
    let (resolved_ref, commit) =
        resolve_target_commit(programs, &cache_dir, opts.git_ref.as_deref(), allow_file)?;
    let discovered = discover_skills(programs, &cache_dir, &commit, pkg_name.as_str())?;
    let selected = select_skills(&discovered, &opts.skills)?;

    let mut budget = PackageReadBudget::default();
    let root_files = read_license_files(programs, &cache_dir, &commit, ".", &mut budget)?.files;
    let root_license = merge::find_license_in_tree(&root_files);
    let skills_root = store_skills_root(paths.store_root().as_path())?;
    ensure_not_symlink(&skills_root)?;

    let mut seen_names = BTreeSet::new();
    for skill in &selected {
        if !is_safe_single_segment(&skill.local_name) {
            return Err(PackageManifestError::InvalidField {
                field: "skills.name",
                reason: "must be a safe directory name",
            }
            .into());
        }
        if !seen_names.insert(skill.local_name.as_str()) {
            return Err(PackageError::DuplicateSkillName {
                skill: skill.local_name.clone(),
            });
        }
        let dest = skills_root.join(&skill.local_name);
        if dest.exists() {
            return Err(PackageError::SkillAlreadyExists {
                skill: skill.local_name.clone(),
                path: dest,
            });
        }
    }

    let mut manifest_skills = Vec::with_capacity(selected.len());
    let mut detected_licenses = BTreeSet::new();
    let mut written_dirs: Vec<PathBuf> = Vec::new();
    let mut skipped_symlinks = Vec::new();

    let mut prepared_skills = Vec::with_capacity(selected.len());
    for skill in &selected {
        prepared_skills.push(prepare_skill(
            programs,
            &cache_dir,
            &commit,
            skill,
            root_license.as_ref(),
            &mut detected_licenses,
            &mut budget,
        )?);
    }

    std::fs::create_dir_all(&skills_root).map_err(|source| PackageError::Io {
        path: skills_root.clone(),
        source,
    })?;
    for prepared in prepared_skills {
        let skill_name = &prepared.skill.name;
        skipped_symlinks.extend(
            prepared
                .skipped_symlinks
                .into_iter()
                .map(|path| format!("{skill_name}/{path}")),
        );

        let dest_dir = skills_root.join(skill_name);
        // Claim the directory before writing so rollback only removes our own files.
        if let Err(source) = std::fs::create_dir(&dest_dir) {
            rollback_written(&written_dirs);
            return Err(if source.kind() == std::io::ErrorKind::AlreadyExists {
                PackageError::SkillAlreadyExists {
                    skill: skill_name.clone(),
                    path: dest_dir,
                }
            } else {
                PackageError::Io {
                    path: dest_dir,
                    source,
                }
            });
        }
        if let Err(err) = write_tree_files(&dest_dir, &prepared.files) {
            rollback_written(&written_dirs);
            rollback_dir(&dest_dir);
            return Err(err);
        }
        written_dirs.push(dest_dir);
        manifest_skills.push(prepared.skill);
    }

    let license = if detected_licenses.is_empty() {
        None
    } else {
        Some(detected_licenses.into_iter().collect::<Vec<_>>().join(", "))
    };

    let manifest = PackageManifest {
        name: pkg_name,
        repo: opts.repo.clone(),
        git_ref: resolved_ref,
        commit,
        license,
        skills: manifest_skills,
    };
    if let Err(err) = write_manifest(paths.store_root(), &manifest) {
        rollback_written(&written_dirs);
        return Err(err);
    }
    let notices_path =
        match sync_package_patches(programs, paths.store_root(), &cache_dir, &manifest)
            .and_then(|_| sync_third_party_notices(paths.store_root()))
        {
            Ok(notices_path) => notices_path,
            Err(err) => {
                rollback_add(paths.store_root(), &manifest, &written_dirs);
                return Err(err);
            }
        };

    Ok(PackageAddReport {
        manifest,
        notices_path,
        skipped_symlinks,
    })
}

/// One selected skill prepared for writing during `package add`.
struct PreparedSkill {
    skill: PackageSkill,
    files: BTreeMap<PathBuf, Vec<u8>>,
    skipped_symlinks: Vec<String>,
}

/// Reads one selected skill from the same Git blobs that updates use.
fn prepare_skill(
    programs: &ProgramTable,
    cache_dir: &Path,
    commit: &str,
    skill: &DiscoveredSkill,
    root_license: Option<&(String, Vec<u8>)>,
    detected_licenses: &mut BTreeSet<String>,
    budget: &mut PackageReadBudget,
) -> Result<PreparedSkill, PackageError> {
    let read = read_tree_files(programs, cache_dir, commit, &skill.upstream_path, budget)?;
    let mut files = read.files;
    let (license, license_from_root) = if let Some(license) = merge::find_license_in_tree(&files) {
        (Some(license), false)
    } else if skill.upstream_path != "." {
        (root_license.cloned(), root_license.is_some())
    } else {
        (None, false)
    };
    let license_file = if let Some((name, bytes)) = license {
        if license_from_root {
            budget.charge(&name, bytes.len() as u64)?;
        }
        detected_licenses.insert(zaino_config::detect_license_name(
            &String::from_utf8_lossy(&bytes),
            &name,
        ));
        files.entry(PathBuf::from(&name)).or_insert(bytes);
        Some(name)
    } else {
        None
    };

    let package_skill = PackageSkill {
        name: skill.local_name.clone(),
        upstream_path: skill.upstream_path.clone(),
        license_file,
        license_from_root,
        content_hash: Some(content_hash(&files)),
    };
    Ok(PreparedSkill {
        skill: package_skill,
        files,
        skipped_symlinks: read.skipped_symlinks,
    })
}

/// Removes skill directories written before a failed add.
fn rollback_written(written_dirs: &[PathBuf]) {
    for dir in written_dirs {
        rollback_dir(dir);
    }
}

fn rollback_dir(dir: &Path) {
    if let Err(err) = std::fs::remove_dir_all(dir) {
        tracing::debug!(?err, path = %dir.display(), "add rollback remove failed");
    }
}

/// Removes everything `add_package` wrote after a failure past the first write.
fn rollback_add(store_root: &StoreRoot, manifest: &PackageManifest, written_dirs: &[PathBuf]) {
    rollback_written(written_dirs);
    let manifest_path = manifest_file_path(store_root, &manifest.name);
    if let Err(err) = std::fs::remove_file(&manifest_path) {
        tracing::debug!(?err, path = %manifest_path.display(), "add rollback manifest remove failed");
    }
    let patches_dir = store_root
        .as_path()
        .join("packages")
        .join(manifest.name.as_str());
    if let Err(err) = std::fs::remove_dir_all(&patches_dir) {
        tracing::debug!(?err, path = %patches_dir.display(), "add rollback patches remove failed");
    }
    if let Err(err) = sync_third_party_notices(store_root) {
        tracing::debug!(?err, "add rollback notices refresh failed");
    }
}

/// Lists all installed Skill packages, recomputing local patch summaries and checking upstream refs.
pub fn list_packages(paths: &DaemonPaths) -> Result<Vec<PackageListEntry>, PackageError> {
    ensure_store_initialized(paths.store_root())?;
    let manifests = load_package_manifests(paths.store_root())?;
    let programs = paths.programs();
    let mut entries = Vec::with_capacity(manifests.len());

    for manifest in manifests {
        let cache_dir = paths.skill_package_cache_dir().join(manifest.name.as_str());
        let patches = {
            let _cache_lock = lock_cache(&cache_dir)?;
            if cache_dir.join(".git").is_dir() {
                sync_package_patches(programs, paths.store_root(), &cache_dir, &manifest)?
            } else {
                read_existing_patch_summaries(paths.store_root(), &manifest)?
            }
        };

        let upstream = check_upstream_ref(programs, &manifest);
        entries.push(PackageListEntry {
            manifest,
            patches,
            upstream,
        });
    }

    Ok(entries)
}

/// Updates one or all installed Skill packages via three-way merge (`git merge-file`).
pub fn update_packages(
    paths: &DaemonPaths,
    opts: &PackageUpdateOptions,
) -> Result<PackageUpdateReport, PackageError> {
    if let Some(git_ref) = &opts.git_ref {
        reject_option_like("ref", git_ref)?;
    }
    ensure_store_initialized(paths.store_root())?;
    if opts.git_ref.is_some() && opts.name.is_none() {
        return Err(PackageError::RefWithoutPackageName);
    }

    let manifests = match &opts.name {
        Some(raw_name) => {
            let pkg_name = PackageName::new(raw_name)?;
            let path = manifest_file_path(paths.store_root(), &pkg_name);
            if !path.is_file() {
                return Err(PackageError::NotInstalled {
                    name: pkg_name.as_str().to_owned(),
                });
            }
            vec![load_package_manifest_file(&path)?]
        }
        None => load_package_manifests(paths.store_root())?,
    };

    // Phase 1: check out target commit in cache and stage every merge without touching the Store.
    let programs = paths.programs();
    let mut planned = Vec::with_capacity(manifests.len());
    for manifest in manifests {
        if has_embedded_repo_credentials(&manifest.repo) {
            return Err(PackageError::EmbeddedRepoCredentials);
        }
        let allow_file = is_local_repo(&manifest.repo);
        let cache_dir = paths.skill_package_cache_dir().join(manifest.name.as_str());
        let _cache_lock = lock_cache(&cache_dir)?;
        sync_cache_repo(programs, &cache_dir, &manifest.repo)?;

        let requested_ref = opts.git_ref.as_deref().or(manifest.git_ref.as_deref());
        let (resolved_ref, new_commit) =
            resolve_target_commit(programs, &cache_dir, requested_ref, allow_file)?;

        let staged = if new_commit == manifest.commit && opts.git_ref.is_none() {
            None
        } else {
            Some(stage_package_merge(
                programs,
                paths.store_root(),
                &cache_dir,
                &manifest,
                &new_commit,
            )?)
        };
        planned.push(PlannedUpdate {
            manifest,
            cache_dir,
            resolved_ref,
            new_commit,
            staged,
        });
    }

    if !opts.write_conflicts {
        let mut packages = Vec::new();
        let mut conflicts = Vec::new();
        for plan in &planned {
            let found: Vec<String> = plan
                .staged
                .iter()
                .flatten()
                .flat_map(|item| item.conflicts.iter().cloned())
                .collect();
            if !found.is_empty() {
                packages.push(plan.manifest.name.as_str().to_owned());
                conflicts.extend(found);
            }
        }
        if !conflicts.is_empty() {
            return Err(PackageError::MergeConflict {
                packages,
                conflicts,
            });
        }
    }

    // Phase 2: apply. Reached only when no package conflicts or `--write-conflicts` is set.
    let mut outcomes = Vec::with_capacity(planned.len());
    for plan in planned {
        let PlannedUpdate {
            manifest,
            cache_dir,
            resolved_ref,
            new_commit,
            staged,
        } = plan;
        let Some(staged) = staged else {
            sync_package_patches(programs, paths.store_root(), &cache_dir, &manifest)?;
            outcomes.push(PackageUpdateOutcome {
                name: manifest.name,
                old_commit: manifest.commit.clone(),
                new_commit,
                updated: false,
                conflicts: Vec::new(),
                skipped_symlinks: Vec::new(),
            });
            continue;
        };
        let conflicts: Vec<String> = staged
            .iter()
            .flat_map(|item| item.conflicts.iter().cloned())
            .collect();
        let skipped_symlinks: Vec<String> = staged
            .iter()
            .flat_map(|item| {
                item.skipped_symlinks
                    .iter()
                    .map(|path| format!("{}/{path}", item.skill.name))
            })
            .collect();
        let updated_skills: Vec<PackageSkill> =
            staged.iter().map(|item| item.skill.clone()).collect();

        apply_staged_skill_trees(paths.store_root(), &staged)?;

        let detected_licenses: BTreeSet<String> = staged
            .iter()
            .filter_map(|item| item.detected_license.clone())
            .collect();
        let license = if detected_licenses.is_empty() {
            None
        } else {
            Some(detected_licenses.into_iter().collect::<Vec<_>>().join(", "))
        };

        let updated_manifest = PackageManifest {
            name: manifest.name.clone(),
            repo: manifest.repo.clone(),
            git_ref: resolved_ref.or_else(|| manifest.git_ref.clone()),
            commit: new_commit.clone(),
            license,
            skills: updated_skills,
        };

        write_manifest(paths.store_root(), &updated_manifest)?;
        sync_package_patches(programs, paths.store_root(), &cache_dir, &updated_manifest)?;

        outcomes.push(PackageUpdateOutcome {
            name: updated_manifest.name,
            old_commit: manifest.commit,
            new_commit,
            updated: true,
            conflicts,
            skipped_symlinks,
        });
    }

    sync_third_party_notices(paths.store_root())?;
    Ok(PackageUpdateReport { outcomes })
}

/// Removes an installed Skill package, its patches, vendored skills, cache, and notice entry.
///
/// Modified or unverified skill directories are kept unless `force` is set.
pub fn remove_package(
    paths: &DaemonPaths,
    raw_name: &str,
    force: bool,
) -> Result<PackageRemoveReport, PackageError> {
    ensure_store_initialized(paths.store_root())?;
    let pkg_name = PackageName::new(raw_name)?;
    let cache_dir = paths.skill_package_cache_dir().join(pkg_name.as_str());
    let _cache_lock = lock_cache(&cache_dir)?;
    let manifest_path = manifest_file_path(paths.store_root(), &pkg_name);
    if !manifest_path.is_file() {
        return Err(PackageError::NotInstalled {
            name: pkg_name.as_str().to_owned(),
        });
    }

    let manifest = load_package_manifest_file(&manifest_path)?;
    if !force {
        let allowed_roots = vec![store_skills_root(paths.store_root().as_path())?];
        let mut reasons = Vec::new();
        for skill in &manifest.skills {
            let skill_dir = paths
                .store_root()
                .as_path()
                .join("skills")
                .join(&skill.name);
            if !skill_dir.exists() {
                continue;
            }
            let matches = match &skill.content_hash {
                Some(expected) => {
                    content_hash(&read_dir_files(&skill_dir, &allowed_roots)?.files) == *expected
                }
                None => false,
            };
            if matches {
                continue;
            }
            let reason = if skill.content_hash.is_some() {
                format!(
                    "skill `{}` was modified (content hash mismatch)",
                    skill.name
                )
            } else {
                format!(
                    "skill `{}` has no recorded content hash (unverified)",
                    skill.name
                )
            };
            reasons.push(reason);
        }
        if !reasons.is_empty() {
            return Err(PackageError::RemoveRefused {
                name: pkg_name.as_str().to_owned(),
                reasons,
            });
        }
    }

    let mut removed_skills = Vec::with_capacity(manifest.skills.len());
    for skill in &manifest.skills {
        let skill_dir = paths
            .store_root()
            .as_path()
            .join("skills")
            .join(&skill.name);
        match std::fs::symlink_metadata(&skill_dir) {
            Ok(meta) if meta.file_type().is_symlink() => {
                std::fs::remove_file(&skill_dir).map_err(|source| PackageError::Io {
                    path: skill_dir,
                    source,
                })?;
            }
            Ok(_) => {
                std::fs::remove_dir_all(&skill_dir).map_err(|source| PackageError::Io {
                    path: skill_dir,
                    source,
                })?;
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(PackageError::Io {
                    path: skill_dir,
                    source,
                });
            }
        }
        removed_skills.push(skill.name.clone());
    }

    let pkg_patches_dir = paths
        .store_root()
        .as_path()
        .join("packages")
        .join(pkg_name.as_str());
    if pkg_patches_dir.exists() {
        std::fs::remove_dir_all(&pkg_patches_dir).map_err(|source| PackageError::Io {
            path: pkg_patches_dir,
            source,
        })?;
    }

    std::fs::remove_file(&manifest_path).map_err(|source| PackageError::Io {
        path: manifest_path,
        source,
    })?;

    if cache_dir.exists() {
        std::fs::remove_dir_all(&cache_dir).map_err(|source| PackageError::Io {
            path: cache_dir,
            source,
        })?;
    }

    sync_third_party_notices(paths.store_root())?;
    Ok(PackageRemoveReport {
        name: pkg_name,
        removed_skills,
    })
}

fn ensure_store_initialized(store_root: &StoreRoot) -> Result<(), PackageError> {
    if !store_root.as_path().is_dir() {
        return Err(PackageError::MissingStore {
            path: store_root.as_path().to_path_buf(),
        });
    }
    for sub in ["skills", "packages"] {
        let dir = store_root.as_path().join(sub);
        std::fs::create_dir_all(&dir).map_err(|source| PackageError::Io { path: dir, source })?;
    }
    Ok(())
}

fn manifest_file_path(store_root: &StoreRoot, name: &PackageName) -> PathBuf {
    store_root
        .as_path()
        .join("packages")
        .join(format!("{}.toml", name.as_str()))
}

fn write_manifest(store_root: &StoreRoot, manifest: &PackageManifest) -> Result<(), PackageError> {
    let path = manifest_file_path(store_root, &manifest.name);
    let toml_text = manifest.to_toml_string()?;
    write_bytes_atomic(&path, toml_text.as_bytes(), FilePermissions::Default)
        .map_err(|source| PackageError::Io { path, source })?;
    Ok(())
}

fn sync_third_party_notices(store_root: &StoreRoot) -> Result<PathBuf, PackageError> {
    let notices_path = store_root.as_path().join("THIRD_PARTY_NOTICES.md");
    let manifests = load_package_manifests(store_root)?;
    if manifests.is_empty() {
        if notices_path.exists() {
            std::fs::remove_file(&notices_path).map_err(|source| PackageError::Io {
                path: notices_path.clone(),
                source,
            })?;
        }
        return Ok(notices_path);
    }

    let mut entries = Vec::with_capacity(manifests.len());
    for manifest in manifests {
        let mut seen_texts = BTreeSet::new();
        let mut license_texts = Vec::new();
        for skill in &manifest.skills {
            let Some(license_file) = &skill.license_file else {
                continue;
            };
            let skill_dir = store_root.as_path().join("skills").join(&skill.name);
            if !ensure_not_symlink(&skill_dir)? {
                continue;
            }
            let path = skill_dir.join(license_file);
            if !ensure_not_symlink(&path)? {
                continue;
            }
            let canon_skill_dir =
                std::fs::canonicalize(&skill_dir).map_err(|source| PackageError::Io {
                    path: skill_dir.clone(),
                    source,
                })?;
            let canon_path = std::fs::canonicalize(&path).map_err(|source| PackageError::Io {
                path: path.clone(),
                source,
            })?;
            if !canon_path.starts_with(&canon_skill_dir) {
                return Err(PackageError::UnsafeTreePath {
                    path: path.display().to_string(),
                });
            }
            if canon_path.is_file() {
                let text =
                    std::fs::read_to_string(&canon_path).map_err(|source| PackageError::Io {
                        path: path.clone(),
                        source,
                    })?;
                if seen_texts.insert(text.clone()) {
                    let label = if skill.license_from_root {
                        license_file.clone()
                    } else {
                        format!("{} ({})", skill.name, license_file)
                    };
                    license_texts.push((label, text));
                }
            }
        }
        entries.push(ThirdPartyNoticeEntry {
            manifest,
            license_texts,
        });
    }

    let rendered = render_third_party_notices(&entries);
    write_bytes_atomic(&notices_path, rendered.as_bytes(), FilePermissions::Default).map_err(
        |source| PackageError::Io {
            path: notices_path.clone(),
            source,
        },
    )?;
    Ok(notices_path)
}

fn check_upstream_ref(programs: &ProgramTable, manifest: &PackageManifest) -> UpstreamStatus {
    let target = manifest.git_ref.as_deref().unwrap_or("HEAD");
    // The second pattern makes git also list the peeled commit of an annotated tag.
    let peeled_pattern = format!("{target}^{{}}");
    let output = match run_git_with_protocol(
        programs,
        None,
        ["ls-remote", "--", &manifest.repo, target, &peeled_pattern],
        is_local_repo(&manifest.repo),
    ) {
        Ok(out) => out,
        Err(err) => return UpstreamStatus::CheckFailed(err.to_string()),
    };

    // `ls-remote` patterns match by suffix, so take only the exact ref names.
    let stdout = output.stdout_lossy();
    let find = |wanted: &str| {
        stdout.lines().find_map(|line| {
            let (sha, ref_name) = line.split_once(char::is_whitespace)?;
            (ref_name.trim() == wanted).then(|| sha.to_owned())
        })
    };
    let matched_sha = if target == "HEAD" {
        find("HEAD")
    } else if target.starts_with("refs/") {
        find(&format!("{target}^{{}}")).or_else(|| find(target))
    } else {
        find(&format!("refs/heads/{target}"))
            .or_else(|| find(&format!("refs/tags/{target}^{{}}")))
            .or_else(|| find(&format!("refs/tags/{target}")))
    };

    match matched_sha {
        Some(sha) if sha == manifest.commit => UpstreamStatus::UpToDate,
        Some(commit) => UpstreamStatus::UpdateAvailable { commit },
        None if is_fixed_revision(target) => UpstreamStatus::PinnedToCommit,
        None => UpstreamStatus::CheckFailed(format!("ref `{target}` not found on remote")),
    }
}

/// Returns whether `value` is a commit SHA or relative revision rather than a branch/tag ref.
fn is_fixed_revision(value: &str) -> bool {
    is_commit_sha(value) || value.contains(['~', '^']) || value.contains("@{")
}

/// Returns whether `value` looks like a full or short commit SHA.
fn is_commit_sha(value: &str) -> bool {
    (7..=64).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// One package merge staged by `package update` before anything is written.
struct PlannedUpdate {
    manifest: PackageManifest,
    cache_dir: PathBuf,
    resolved_ref: Option<String>,
    new_commit: String,
    /// `None` when the package is already at the target commit.
    staged: Option<Vec<StagedSkillMerge>>,
}
