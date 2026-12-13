//! Input limit for the index-pack subprocess used by package clone and fetch.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{
    CaptureLimits, DEFAULT_GIT_TIMEOUT, GitError, GitOutput, format_git_args, require_git_success,
    run_git_raw, run_git_raw_full,
};

#[cfg(test)]
#[derive(Default)]
pub(crate) struct GuardEvidence {
    pub(crate) limited: bool,
    pub(crate) refused: bool,
    pub(crate) pack_limit_error: bool,
}

#[cfg(test)]
thread_local! {
    pub(crate) static GUARD_EVIDENCE: std::cell::Cell<GuardEvidence> =
        std::cell::Cell::new(GuardEvidence::default());
}

pub(super) struct TransferBudget {
    git: PathBuf,
    path: OsString,
    wrapper: PathBuf,
    objects: PathBuf,
    limit: u64,
}

impl TransferBudget {
    pub(super) fn configure(&self, cmd: &mut Command) {
        cmd.env("GIT_EXEC_PATH", &self.wrapper)
            .env("PATH", &self.path)
            .env("ZAINO_TRANSFER_GIT", &self.git)
            .env("ZAINO_TRANSFER_STATE", &self.wrapper)
            .env("ZAINO_TRANSFER_OBJECTS", &self.objects)
            .env("ZAINO_TRANSFER_LIMIT", self.limit.to_string());
    }
}

/// Runs Git with a pack input budget and checks the full object database before publication.
pub(crate) fn run_git_transfer(
    cwd: Option<&Path>,
    args: &[&str],
    allow_file: bool,
    objects: &Path,
    limit: u64,
) -> Result<GitOutput, GitError> {
    #[cfg(test)]
    GUARD_EVIDENCE.set(GuardEvidence::default());
    let args_display = format_git_args(args);
    let io_error = |source| GitError::Wait {
        args: args_display.clone(),
        source,
    };
    let too_large = || GitError::TransferTooLarge {
        args: args_display.clone(),
        limit,
    };
    let exceeds_limit = || {
        let mut remaining = limit;
        objects_exceed_limit(objects, &mut remaining).map_err(io_error)
    };
    if exceeds_limit()? {
        return Err(too_large());
    }

    let exec_path_args = ["--exec-path"];
    let output = require_git_success(
        run_git_raw(None, exec_path_args, DEFAULT_GIT_TIMEOUT)?,
        &exec_path_args,
    )?;
    let exec_path = PathBuf::from(output.stdout_lossy().trim());
    let original_path = env::var_os("PATH").unwrap_or_default();
    let git = std::iter::once(exec_path.clone())
        .chain(env::split_paths(&original_path))
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(format!("git{}", env::consts::EXE_SUFFIX)))
        .find(|git| git.is_file())
        .ok_or_else(|| io_error(io::Error::new(io::ErrorKind::NotFound, "Git executable")))?;
    let paths = std::iter::once(exec_path.clone())
        .chain(env::split_paths(&original_path))
        .filter(|dir| dir.is_absolute());
    // A daemon launched from Windows can have System32's find ahead of Git's
    // POSIX tools, and Git's usr/bin does not have to be on the inherited PATH.
    #[cfg(windows)]
    let paths = std::iter::once(
        exec_path
            .ancestors()
            .chain(git.ancestors())
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join("usr/bin"))
            .find(|dir| {
                ["find.exe", "od.exe", "awk.exe", "sh.exe"]
                    .iter()
                    .all(|tool| dir.join(tool).is_file())
            })
            .ok_or_else(|| {
                io_error(io::Error::new(
                    io::ErrorKind::NotFound,
                    "Git's usr/bin tools",
                ))
            })?,
    )
    .chain(paths);
    let path = env::join_paths(paths).map_err(|source| io_error(io::Error::other(source)))?;

    let wrapper = tempfile::tempdir().map_err(io_error)?;
    let script = wrapper.path().join("git");
    fs::write(&script, include_str!("transfer-wrapper.sh")).map_err(io_error)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).map_err(io_error)?;
    }
    let transfer = TransferBudget {
        git,
        path,
        wrapper: wrapper.path().to_path_buf(),
        objects: objects.to_path_buf(),
        limit,
    };
    let limits = CaptureLimits {
        transfer: Some(&transfer),
        ..CaptureLimits::default()
    };
    // Fail before downloading if Git cannot launch the input guard, for example
    // when the temporary directory is on a noexec volume.
    let probe = [
        "-c",
        "alias.zaino-limit-probe=!git zaino-transfer-probe",
        "zaino-limit-probe",
    ];
    require_git_success(
        run_git_raw_full(
            Some(wrapper.path()),
            probe,
            DEFAULT_GIT_TIMEOUT,
            false,
            None,
            limits,
        )?,
        &probe,
    )?;
    if !wrapper.path().join("ready").is_file() {
        return Err(io_error(io::Error::other(
            "Git could not load its pack input guard",
        )));
    }
    let output = run_git_raw_full(cwd, args, DEFAULT_GIT_TIMEOUT, allow_file, None, limits)?;
    let refused = transfer.wrapper.join("refused").is_file();
    let pack_limit_error = !output.status.success()
        && output
            .stderr_lossy()
            .lines()
            .any(|line| line.starts_with("fatal: pack exceeds maximum allowed size ("));
    #[cfg(test)]
    GUARD_EVIDENCE.set(GuardEvidence {
        limited: transfer.wrapper.join("limited").is_file(),
        refused,
        pack_limit_error,
    });
    if refused || pack_limit_error || exceeds_limit()? {
        return Err(too_large());
    }
    Ok(output)
}

fn objects_exceed_limit(objects: &Path, remaining: &mut u64) -> io::Result<bool> {
    let entries = match fs::read_dir(objects) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err),
    };
    for entry in entries {
        let entry = entry?;
        let metadata = entry.metadata()?;
        if metadata.is_dir() {
            if objects_exceed_limit(&entry.path(), remaining)? {
                return Ok(true);
            }
        } else if let Some(left) = remaining.checked_sub(metadata.len()) {
            *remaining = left;
        } else {
            return Ok(true);
        }
    }
    Ok(false)
}
