use super::WORKSPACE_GIT_TIMEOUT;
use crate::git::{run_git, run_git_bounded, run_git_raw, run_git_raw_bounded};
use crate::programs::ProgramTable;
use anyhow::{Context, Result, ensure};
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::sync::Mutex;
use zaino_protocol::{DiffFile, DiffStatus, FileDiff};

const PATCH_LIMIT: u64 = 1_048_576;
const CONTENT_LIMIT: u64 = 512 * 1024;
const REFRESH_BYTES: u64 = 2 * 1024 * 1024;
const REFRESH_FILES: usize = 16;
const CACHE_ENTRIES: usize = 8192;

#[derive(Debug, Clone, Copy)]
struct Stats {
    lines: Option<[u64; 2]>,
    sizes: [u64; 2],
}

#[derive(Default, Debug)]
pub(crate) struct Cache(Mutex<HashMap<u64, Stats>>);

struct Budget {
    files: usize,
    bytes: u64,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            files: REFRESH_FILES,
            bytes: REFRESH_BYTES,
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
        let head = run_git_raw(
            programs,
            Some(cwd),
            ["rev-parse", "--verify", "--quiet", "HEAD"],
            WORKSPACE_GIT_TIMEOUT,
        )?;
        let base = if head.status.success() {
            Self::merge_base(programs, cwd)?
        } else {
            ensure!(head.status.code() == Some(1), "cannot resolve HEAD");
            // Git supplies the empty tree even before the first commit. Hash
            // empty stdin without -w so this also works in SHA-256 repositories.
            run_git(
                programs,
                Some(cwd),
                ["hash-object", "-t", "tree", "--stdin"],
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
            let check = run_git_raw(
                programs,
                Some(cwd),
                ["rev-parse", "--verify", "--quiet", candidate],
                WORKSPACE_GIT_TIMEOUT,
            )?;
            if check.status.success() {
                return Ok(
                    run_git(programs, Some(cwd), ["merge-base", "HEAD", candidate])?
                        .stdout_lossy()
                        .trim()
                        .to_owned(),
                );
            }
            ensure!(check.status.code() == Some(1), "cannot resolve base branch");
        }
        Ok(run_git(programs, Some(cwd), ["rev-parse", "HEAD"])?
            .stdout_lossy()
            .trim()
            .to_owned())
    }

    pub(crate) fn files(&self) -> Result<Vec<DiffFile>> {
        let mut budget = Budget::default();
        self.entries()?
            .into_iter()
            .map(|mut entry| {
                self.summary(&mut entry, &mut budget)?;
                Ok(entry.file)
            })
            .collect()
    }

    pub(crate) fn patch(&self, path: &str) -> Result<FileDiff> {
        let mut entry = self
            .entries()?
            .into_iter()
            .find(|e| e.file.path == path)
            .context("not a changed path")?;
        let stats = self
            .summary(&mut entry, &mut Budget::default())?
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
        let cached = self
            .cache
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("cache poisoned"))?
            .get(&revision)
            .copied();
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
                run_git(self.programs, Some(self.cwd), ["cat-file", "-s", &object])?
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
            let stats = Stats {
                lines,
                sizes: [old, new],
            };
            let mut cache = self
                .cache
                .0
                .lock()
                .map_err(|_| anyhow::anyhow!("cache poisoned"))?;
            if cache.len() >= CACHE_ENTRIES {
                cache.clear();
            }
            cache.insert(revision, stats);
            stats
        };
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
            return Ok(
                run_git_bounded(self.programs, Some(self.cwd), args, PATCH_LIMIT)?.stdout_lossy(),
            );
        }
        let full = self.cwd.join(&file.path);
        let parent = full.parent().context("missing parent")?;
        ensure!(
            dunce::canonicalize(parent)?.starts_with(dunce::canonicalize(self.cwd)?),
            "outside Workspace"
        );
        // Prefix a literal dash so Git cannot interpret it as stdin.
        let path = if file.path == "-" { "./-" } else { &file.path };
        let output = run_git_raw_bounded(
            self.programs,
            Some(self.cwd),
            &[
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
        let output = run_git(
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
            entries.push(Entry::new(path, old, status, true));
        }
        let others = run_git(
            self.programs,
            Some(self.cwd),
            ["ls-files", "--others", "--exclude-standard", "-z", "--"],
        )?;
        for path in others.stdout.split(|b| *b == 0) {
            if !path.is_empty() && !path.ends_with(b"/") && !tracked.contains(path) {
                entries.push(Entry::new(path, None, DiffStatus::Added, false));
            }
        }
        Ok(entries)
    }
}
