use super::WORKSPACE_GIT_TIMEOUT;
use crate::git::{run_git, run_git_raw, run_git_raw_bounded};
use crate::programs::ProgramTable;
use anyhow::{Context, Result, ensure};
use std::path::Path;
use zaino_protocol::{DiffFile, DiffStatus};

const PATCH_LIMIT: u64 = 1_048_576;

pub(crate) struct Changes<'a> {
    programs: &'a ProgramTable,
    cwd: &'a Path,
    base: String,
}

impl<'a> Changes<'a> {
    pub(crate) fn new(programs: &'a ProgramTable, cwd: &'a Path) -> Result<Self> {
        // Registered Workspaces have no explicit base. Prefer the remote default.
        let mut branch = "HEAD";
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
                branch = candidate;
                break;
            }
            ensure!(check.status.code() == Some(1), "cannot resolve base branch");
        }
        let base = run_git(programs, Some(cwd), ["merge-base", "HEAD", branch])?
            .stdout_lossy()
            .trim()
            .to_owned();
        Ok(Self {
            programs,
            cwd,
            base,
        })
    }

    pub(crate) fn patch(&self, path: &str) -> Result<zaino_protocol::FileDiff> {
        let Some(file) = self.tracked()?.into_iter().find(|f| f.path == path) else {
            let paths = self.untracked()?;
            ensure!(
                paths.split_terminator('\0').any(|p| p == path),
                "not a changed path"
            );
            let file = self.addition(path)?;
            let (text, sizes) = if file.added.is_some() {
                (self.compare_empty(path, "--patch")?, None)
            } else {
                (
                    String::new(),
                    Some([0, self.cwd.join(path).symlink_metadata()?.len()]),
                )
            };
            return Ok(zaino_protocol::FileDiff {
                file,
                patch: text,
                sizes,
            });
        };
        if file.added.is_none() {
            let old = if file.status == DiffStatus::Added {
                0
            } else {
                let object = format!(
                    "{}:{}",
                    self.base,
                    file.old_path.as_ref().unwrap_or(&file.path)
                );
                run_git(self.programs, Some(self.cwd), ["cat-file", "-s", &object])?
                    .stdout_lossy()
                    .trim()
                    .parse()?
            };
            let new = if file.status == DiffStatus::Deleted {
                0
            } else {
                self.cwd.join(&file.path).symlink_metadata()?.len()
            };
            return Ok(zaino_protocol::FileDiff {
                file,
                patch: String::new(),
                sizes: Some([old, new]),
            });
        }
        let mut args = vec![
            "--literal-pathspecs",
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "-M",
            "--unified=3",
            &self.base,
            "--",
            &file.path,
        ];
        if let Some(old) = &file.old_path {
            args.push(old);
        }
        let output = crate::git::run_git_bounded(self.programs, Some(self.cwd), args, PATCH_LIMIT)?;
        Ok(zaino_protocol::FileDiff {
            file,
            patch: output.stdout_lossy(),
            sizes: None,
        })
    }

    pub(crate) fn files(&self) -> Result<Vec<DiffFile>> {
        let mut files = self.tracked()?;
        let tracked: std::collections::HashSet<_> = files.iter().map(|f| f.path.clone()).collect();
        for path in self.untracked()?.split_terminator('\0') {
            if !path.ends_with('/') && !tracked.contains(path) {
                files.push(self.addition(path)?);
            }
        }
        Ok(files)
    }

    fn untracked(&self) -> Result<String> {
        let output = run_git(
            self.programs,
            Some(self.cwd),
            ["ls-files", "--others", "--exclude-standard", "-z", "--"],
        )?;
        Ok(String::from_utf8(output.stdout)?)
    }

    fn addition(&self, path: &str) -> Result<DiffFile> {
        let stats = self.compare_empty(path, "--numstat")?;
        let count = stats.split_once('\t').context("missing numstat")?.0;
        let added = if count == "-" {
            None
        } else {
            Some(count.parse()?)
        };
        Ok(DiffFile {
            path: path.to_owned(),
            old_path: None,
            status: DiffStatus::Added,
            added,
            removed: added.map(|_| 0),
        })
    }

    fn compare_empty(&self, path: &str, format: &str) -> Result<String> {
        let full = self.cwd.join(path);
        let parent = full.parent().context("missing parent")?;
        ensure!(
            dunce::canonicalize(parent)?.starts_with(dunce::canonicalize(self.cwd)?),
            "outside Workspace"
        );
        let kind = full.symlink_metadata()?.file_type();
        ensure!(kind.is_file() || kind.is_symlink(), "not a file");
        // Git treats /dev/null as an empty file on all platforms. With --no-index
        // it reads the link itself and returns 1 for differences.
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

    fn tracked(&self) -> Result<Vec<DiffFile>> {
        let output = run_git(
            self.programs,
            Some(self.cwd),
            [
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "-M",
                "--raw",
                "--numstat",
                "-z",
                &self.base,
                "--",
            ],
        )?;
        // Git emits all raw records, then numstat records in the same order.
        // NUL delimiters keep tabs and newlines in filenames literal.
        let mut fields = std::str::from_utf8(&output.stdout)?
            .split_terminator('\0')
            .peekable();
        let mut files = Vec::new();
        while fields.peek().is_some_and(|field| field.starts_with(':')) {
            let header = fields.next().context("missing header")?;
            let status = match header
                .split_whitespace()
                .next_back()
                .and_then(|s| s.chars().next())
            {
                Some('A') => DiffStatus::Added,
                Some('D') => DiffStatus::Deleted,
                Some('R') => DiffStatus::Renamed,
                _ => DiffStatus::Modified,
            };
            let old_path = if status == DiffStatus::Renamed {
                Some(fields.next().context("missing rename source")?.to_owned())
            } else {
                None
            };
            let path = fields.next().context("missing path")?.to_owned();
            files.push(DiffFile {
                path,
                old_path,
                status,
                added: None,
                removed: None,
            });
        }
        for file in &mut files {
            let mut stats = fields.next().context("missing numstat")?.splitn(3, '\t');
            let added = stats.next().context("missing additions")?;
            let removed = stats.next().context("missing deletions")?;
            if added != "-" {
                file.added = Some(added.parse()?);
                file.removed = Some(removed.parse()?);
            }
            if let Some(old) = &file.old_path {
                ensure!(
                    fields.next() == Some(old.as_str())
                        && fields.next() == Some(file.path.as_str()),
                    "invalid rename statistics"
                );
            } else {
                ensure!(
                    stats.next() == Some(file.path.as_str()),
                    "invalid file statistics"
                );
            }
        }
        Ok(files)
    }
}
