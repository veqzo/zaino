use super::WORKSPACE_GIT_TIMEOUT;
use crate::git::{
    GitError, WorkspaceGitAccess, run_workspace_git, run_workspace_git_bounded,
    run_workspace_git_raw, run_workspace_git_raw_bounded,
};
use crate::programs::ProgramTable;
use anyhow::{Context, Result, ensure};
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::sync::Mutex;
use zaino_config::FilePermissions;
use zaino_protocol::{DiffFile, DiffStatus, FileDiff};

use crate::generate::atomic_write::write_bytes_atomic_replacing;

const PATCH_LIMIT: u64 = 1_048_576;
const CONTENT_LIMIT: u64 = 512 * 1024;
const REFRESH_BYTES: u64 = 2 * 1024 * 1024;
const REFRESH_FILES: usize = 16;
const CACHE_ENTRIES: usize = if cfg!(test) { 8 } else { 8192 };

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
struct Stats {
    lines: Option<[u64; 2]>,
    sizes: [u64; 2],
}

type Summaries = HashMap<u64, Stats>;

#[derive(Default, Debug)]
pub(crate) struct Cache(Mutex<Snapshots>);

#[derive(Default, Debug)]
struct Snapshots {
    memory: HashMap<u64, Summaries>,
    overflow: Option<tempfile::TempDir>,
}

impl Cache {
    fn snapshots(&self) -> Result<std::sync::MutexGuard<'_, Snapshots>> {
        self.0.lock().map_err(|_| anyhow::anyhow!("cache poisoned"))
    }
}

impl Snapshots {
    // Keep only the latest set of revisions per Workspace. A snapshot that
    // cannot fit in memory would starve later files if we kept evicting it.
    fn load(&self, workspace: u64) -> Result<Summaries> {
        if let Some(stats) = self.memory.get(&workspace) {
            return Ok(stats.clone());
        }
        if let Some(dir) = &self.overflow {
            let path = dir.path().join(workspace.to_string());
            if path.try_exists()? {
                return Ok(serde_json::from_slice(&std::fs::read(path)?)?);
            }
        }
        Ok(Summaries::new())
    }

    fn save(&mut self, workspace: u64, stats: Summaries) -> Result<()> {
        self.memory.remove(&workspace);
        let used = self.memory.values().map(HashMap::len).sum::<usize>();
        if used + stats.len() <= CACHE_ENTRIES {
            if let Some(dir) = &self.overflow {
                let path = dir.path().join(workspace.to_string());
                if path.try_exists()? {
                    std::fs::remove_file(path)?;
                }
            }
            if !stats.is_empty() {
                self.memory.insert(workspace, stats);
            }
        } else {
            if self.overflow.is_none() {
                self.overflow = Some(tempfile::tempdir()?);
            }
            let dir = self
                .overflow
                .as_ref()
                .context("missing overflow directory")?;
            // The temporary folder is private. `UserOnly` would start ACL tools on Windows.
            let permissions = if cfg!(windows) {
                FilePermissions::Default
            } else {
                FilePermissions::UserOnly
            };
            write_bytes_atomic_replacing(
                &dir.path().join(workspace.to_string()),
                &serde_json::to_vec(&stats)?,
                permissions,
            )?;
        }
        Ok(())
    }
}

struct Budget {
    files: usize,
    bytes: u64,
    previous: Summaries,
    current: Summaries,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            files: REFRESH_FILES,
            bytes: REFRESH_BYTES,
            previous: Summaries::new(),
            current: Summaries::new(),
        }
    }
}

struct Entry {
    file: DiffFile,
    tracked: bool,
}

impl Entry {
    fn new(path: &[u8], old: Option<&[u8]>, status: DiffStatus, tracked: bool) -> Self {
        let mut unavailable = None;
        let mut display = |bytes: &[u8]| {
            if let Ok(name) = std::str::from_utf8(bytes) {
                name.to_owned()
            } else {
                unavailable = Some("Non-UTF-8 path".into());
                // Git paths are relative. A leading slash prevents an escaped
                // display label from aliasing a real file in a patch request.
                format!("/{}", bytes.escape_ascii())
            }
        };
        Self {
            tracked,
            file: DiffFile {
                path: display(path),
                old_path: old.map(display),
                status,
                added: None,
                removed: None,
                revision: None,
                unavailable,
            },
        }
    }
}

pub(crate) struct Changes<'a> {
    programs: &'a ProgramTable,
    cwd: &'a Path,
    base: String,
    cache: &'a Cache,
}

impl<'a> Changes<'a> {
    pub(crate) fn new(programs: &'a ProgramTable, cwd: &'a Path, cache: &'a Cache) -> Result<Self> {
        let head = run_workspace_git_raw(
            programs,
            Some(cwd),
            ["rev-parse", "--verify", "--quiet", "HEAD"],
            WORKSPACE_GIT_TIMEOUT,
            WorkspaceGitAccess::ReadOnly,
        )?;
        let base = if head.status.success() {
            Self::merge_base(programs, cwd)?
        } else {
            ensure!(head.status.code() == Some(1), "cannot resolve HEAD");
            // Git supplies the empty tree even before the first commit. Hash
            // empty stdin without -w so this also works in SHA-256 repositories.
            run_workspace_git(
                programs,
                Some(cwd),
                ["hash-object", "-t", "tree", "--stdin"],
                WorkspaceGitAccess::ReadOnly,
            )?
            .stdout_lossy()
            .trim()
            .to_owned()
        };
        Ok(Self {
            programs,
            cwd,
            base,
            cache,
        })
    }

    fn merge_base(programs: &ProgramTable, cwd: &Path) -> Result<String> {
        for candidate in [
            "refs/remotes/origin/HEAD",
            "refs/heads/main",
            "refs/heads/master",
        ] {
            let check = run_workspace_git_raw(
                programs,
                Some(cwd),
                ["rev-parse", "--verify", "--quiet", candidate],
                WORKSPACE_GIT_TIMEOUT,
                WorkspaceGitAccess::ReadOnly,
            )?;
            if check.status.success() {
                return Ok(run_workspace_git(
                    programs,
                    Some(cwd),
                    ["merge-base", "HEAD", candidate],
                    WorkspaceGitAccess::ReadOnly,
                )?
                .stdout_lossy()
                .trim()
                .to_owned());
            }
            ensure!(check.status.code() == Some(1), "cannot resolve base branch");
        }
        Ok(run_workspace_git(
            programs,
            Some(cwd),
            ["rev-parse", "HEAD"],
            WorkspaceGitAccess::ReadOnly,
        )?
        .stdout_lossy()
        .trim()
        .to_owned())
    }

    fn workspace_key(&self) -> u64 {
        let mut key = DefaultHasher::new();
        self.cwd.hash(&mut key);
        key.finish()
    }

    pub(crate) fn files(&self) -> Result<Vec<DiffFile>> {
        let workspace = self.workspace_key();
        let mut budget = Budget {
            previous: self.cache.snapshots()?.load(workspace)?,
            ..Budget::default()
        };
        let mut files = Vec::new();
        for mut entry in self.entries()? {
            if let Err(error) = self.summary(&mut entry, &mut budget) {
                if matches!(
                    error.downcast_ref::<GitError>(),
                    Some(GitError::Cancelled { .. })
                ) {
                    return Err(error);
                }
                entry.file.unavailable = Some("File unavailable".into());
            }
            files.push(entry.file);
        }
        if !budget.previous.is_empty() || budget.files < REFRESH_FILES {
            self.cache.snapshots()?.save(workspace, budget.current)?;
        }
        Ok(files)
    }

    pub(crate) fn patch(&self, path: &str) -> Result<FileDiff> {
        let mut entry = self
            .entries()?
            .into_iter()
            .find(|e| e.file.path == path)
            .context("not a changed path")?;
        let mut budget = Budget {
            previous: self.cache.snapshots()?.load(self.workspace_key())?,
            ..Budget::default()
        };
        let stats = self
            .summary(&mut entry, &mut budget)?
            .context("patch unavailable")?;
        let (text, sizes) = if stats.lines.is_none() {
            (String::new(), Some(stats.sizes))
        } else {
            (self.compare(&entry, "--unified=3")?, None)
        };
        Ok(FileDiff {
            file: entry.file,
            patch: text,
            sizes,
        })
    }

    // Include the merge base, rename source and file identity. Line counts
    // alone miss edits of the same length and replacements at the same path.
    fn revision(&self, entry: &mut Entry) -> Result<Option<(u64, u64)>> {
        let full = self.cwd.join(&entry.file.path);
        let mut key = DefaultHasher::new();
        full.hash(&mut key);
        self.base.hash(&mut key);
        entry.file.old_path.hash(&mut key);
        std::mem::discriminant(&entry.file.status).hash(&mut key);
        entry.tracked.hash(&mut key);
        let new = if entry.file.status == DiffStatus::Deleted {
            0
        } else {
            let Ok(meta) = full.symlink_metadata() else {
                entry.file.unavailable = Some("File unavailable".into());
                return Ok(None);
            };
            if !meta.is_file() && !meta.is_symlink() {
                entry.file.unavailable = Some("Unsupported file".into());
                return Ok(None);
            }
            meta.len().hash(&mut key);
            meta.modified()?.hash(&mut key);
            meta.is_symlink().hash(&mut key);
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt as _;
                (meta.ino(), meta.ctime(), meta.ctime_nsec(), meta.mode()).hash(&mut key);
            }
            meta.len()
        };
        Ok(Some((key.finish(), new)))
    }

    fn summary(&self, entry: &mut Entry, budget: &mut Budget) -> Result<Option<Stats>> {
        if entry.file.unavailable.is_some() {
            return Ok(None);
        }
        let Some((revision, new)) = self.revision(entry)? else {
            return Ok(None);
        };
        let cached = budget.previous.remove(&revision);
        let stats = if let Some(stats) = cached {
            stats
        } else {
            if new > CONTENT_LIMIT {
                entry.file.unavailable = Some("File exceeds 512 KiB".into());
                return Ok(None);
            }
            if budget.files == 0 || new > budget.bytes {
                entry.file.unavailable = Some("Refresh limit".into());
                return Ok(None);
            }
            budget.files -= 1;
            let old = if entry.file.status == DiffStatus::Added {
                0
            } else {
                let object = format!(
                    "{}:{}",
                    self.base,
                    entry.file.old_path.as_ref().unwrap_or(&entry.file.path)
                );
                run_workspace_git(
                    self.programs,
                    Some(self.cwd),
                    ["cat-file", "-s", &object],
                    WorkspaceGitAccess::ReadOnly,
                )?
                .stdout_lossy()
                .trim()
                .parse::<u64>()?
            };
            let lines = if old > CONTENT_LIMIT {
                // Cache the size refusal too. Otherwise large deletions consume
                // the same process slots on every refresh.
                None
            } else {
                if old + new > budget.bytes {
                    entry.file.unavailable = Some("Refresh limit".into());
                    return Ok(None);
                }
                budget.bytes -= old + new;
                let output = self.compare(entry, "--numstat")?;
                let mut fields = output.split('\t');
                match fields.next() {
                    Some("-") => None,
                    Some(added) => Some([
                        added.parse()?,
                        fields.next().context("missing deletions")?.parse()?,
                    ]),
                    None => anyhow::bail!("missing statistics"),
                }
            };
            Stats {
                lines,
                sizes: [old, new],
            }
        };
        budget.current.insert(revision, stats);
        if stats.sizes[0] > CONTENT_LIMIT {
            entry.file.unavailable = Some("Base exceeds 512 KiB".into());
            return Ok(None);
        }
        entry.file.revision = Some(revision);
        if let Some([added, removed]) = stats.lines {
            entry.file.added = Some(added);
            entry.file.removed = Some(removed);
        }
        Ok(Some(stats))
    }

    fn compare(&self, entry: &Entry, format: &str) -> Result<String> {
        let file = &entry.file;
        if entry.tracked {
            let mut args = vec![
                "--literal-pathspecs",
                "diff",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "-M",
                format,
                &self.base,
                "--",
                &file.path,
            ];
            if let Some(old) = &file.old_path {
                args.push(old);
            }
            return Ok(run_workspace_git_bounded(
                self.programs,
                Some(self.cwd),
                args,
                PATCH_LIMIT,
            )?
            .stdout_lossy());
        }
        let full = self.cwd.join(&file.path);
        let parent = full.parent().context("missing parent")?;
        ensure!(
            dunce::canonicalize(parent)?.starts_with(dunce::canonicalize(self.cwd)?),
            "outside Workspace"
        );
        // Prefix a literal dash so Git cannot interpret it as stdin.
        let path = if file.path == "-" { "./-" } else { &file.path };
        let output = run_workspace_git_raw_bounded(
            self.programs,
            Some(self.cwd),
            [
                "diff",
                "--no-index",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                format,
                "--",
                "/dev/null",
                path,
            ],
            PATCH_LIMIT,
        )?;
        ensure!(
            matches!(output.status.code(), Some(0 | 1)),
            "cannot compare untracked file"
        );
        Ok(output.stdout_lossy())
    }

    fn entries(&self) -> Result<Vec<Entry>> {
        let output = run_workspace_git(
            self.programs,
            Some(self.cwd),
            [
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "-M",
                "--raw",
                "-z",
                &self.base,
                "--",
            ],
            WorkspaceGitAccess::ReadOnly,
        )?;
        let mut fields = output.stdout.split(|b| *b == 0);
        let mut entries = Vec::new();
        let mut tracked = HashSet::new();
        while let Some(header) = fields.next().filter(|h| !h.is_empty()) {
            let status = match header.rsplit(|b| *b == b' ').next().and_then(|s| s.first()) {
                Some(b'A') => DiffStatus::Added,
                Some(b'D') => DiffStatus::Deleted,
                Some(b'R') => DiffStatus::Renamed,
                _ => DiffStatus::Modified,
            };
            let old = if status == DiffStatus::Renamed {
                Some(fields.next().context("missing rename source")?)
            } else {
                None
            };
            let path = fields.next().context("missing path")?;
            tracked.insert(path);
            let mut entry = Entry::new(path, old, status, true);
            // Either side can be a gitlink. Its commit belongs to another repository.
            if header.starts_with(b":160000 ")
                || header.split(|b| *b == b' ').nth(1) == Some(b"160000")
            {
                entry
                    .file
                    .unavailable
                    .get_or_insert_with(|| "Submodule".into());
            }
            entries.push(entry);
        }
        let others = run_workspace_git(
            self.programs,
            Some(self.cwd),
            ["ls-files", "--others", "--exclude-standard", "-z", "--"],
            WorkspaceGitAccess::ReadOnly,
        )?;
        for path in others.stdout.split(|b| *b == 0) {
            if !path.is_empty() && !path.ends_with(b"/") && !tracked.contains(path) {
                entries.push(Entry::new(path, None, DiffStatus::Added, false));
            }
        }
        Ok(entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::run_git;
    use std::fs;

    #[test]
    fn summaries_converge_across_workspaces_over_capacity() -> Result<()> {
        let programs = ProgramTable::default();
        let cache = Cache::default();
        let repos = [tempfile::tempdir()?, tempfile::tempdir()?];
        let count = REFRESH_FILES + CACHE_ENTRIES;
        for repo in &repos {
            run_git(&programs, Some(repo.path()), ["init"])?;
            for i in 0..count {
                fs::write(repo.path().join(format!("file{i}")), "line\n")?;
            }
        }
        for round in 0..3 {
            for repo in &repos {
                let files = Changes::new(&programs, repo.path(), &cache)?.files()?;
                assert_eq!(files.len(), count);
                assert_eq!(
                    files.iter().filter(|file| file.added == Some(1)).count(),
                    if round == 0 { REFRESH_FILES } else { count }
                );
            }
        }
        Ok(())
    }

    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "Test hides a Git object inside the repository folder"
    )]
    fn gitlinks_and_large_base_do_not_hide_other_changes() -> Result<()> {
        let programs = ProgramTable::default();
        let cache = Cache::default();
        let repo = tempfile::tempdir()?;
        let root = repo.path();
        let git = |args: &[&str]| run_git(&programs, Some(root), args);
        git(&["init"])?;
        fs::write(root.join("large"), vec![b'x'; 512 * 1024 + 1])?;
        fs::write(root.join("missing"), "missing blob")?;
        git(&["add", "large", "missing"])?;
        let link = |name: &str, digit: &str| {
            git(&[
                "update-index",
                "--add",
                "--cacheinfo",
                "160000",
                &digit.repeat(40),
                name,
            ])
        };
        link("deleted", "1")?;
        link("changed", "2")?;
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-m",
            "base",
        ])?;
        git(&["update-index", "--force-remove", "deleted"])?;
        for name in ["added", "changed"] {
            fs::create_dir(root.join(name))?;
            link(name, "3")?;
        }
        fs::write(root.join("large"), "small")?;
        fs::remove_file(root.join("missing"))?;
        let blob = git(&["rev-parse", "HEAD:missing"])?.stdout_lossy();
        let (prefix, name) = blob.trim().split_at(2);
        fs::rename(
            root.join(".git/objects").join(prefix).join(name),
            root.join(".git/hidden"),
        )?;
        fs::write(root.join("normal"), "line\n")?;
        let changes = Changes::new(&programs, root, &cache)?;
        let files = changes.files()?;
        assert_eq!(files.len(), 6);
        for (path, status) in [
            ("added", DiffStatus::Added),
            ("changed", DiffStatus::Modified),
            ("deleted", DiffStatus::Deleted),
        ] {
            let file = files
                .iter()
                .find(|f| f.path == path)
                .context("missing gitlink")?;
            assert_eq!(file.status, status);
            assert!(file.unavailable.is_some());
            assert_eq!((file.added, file.removed), (None, None));
            assert!(changes.patch(path).is_err());
        }
        assert_eq!(
            files[3].unavailable.as_deref(),
            Some("Base exceeds 512 KiB")
        );
        assert_eq!(files[4].unavailable.as_deref(), Some("File unavailable"));
        assert_eq!(files[5].added, Some(1));
        Ok(())
    }
}
