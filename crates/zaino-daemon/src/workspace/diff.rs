use super::WORKSPACE_GIT_TIMEOUT;
use crate::git::{run_git, run_git_raw};
use crate::programs::ProgramTable;
use anyhow::{Context, Result, ensure};
use std::path::Path;
use zaino_protocol::{DiffFile, DiffStatus};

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
        let file = self
            .files()?
            .into_iter()
            .find(|f| f.path == path)
            .context("not a changed path")?;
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
        let output = crate::git::run_git_bounded(self.programs, Some(self.cwd), args, 1_048_576)?;
        Ok(zaino_protocol::FileDiff {
            file,
            patch: output.stdout_lossy(),
            sizes: None,
        })
    }

    pub(crate) fn files(&self) -> Result<Vec<DiffFile>> {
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
