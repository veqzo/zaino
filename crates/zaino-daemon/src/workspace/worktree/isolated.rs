use super::{
    IsolatedCheckout, ProgramTable, Result, WORKSPACE_GIT_TIMEOUT, WorkspaceGitAccess, git,
    git_dir, run_workspace_git_raw,
};
use anyhow::{Context, ensure};
use std::fs;
use std::path::Path;
use zaino_config::read_bounded;

// A config scan followed by overrides misses conditional includes and
// concurrent edits. Never give the converting process the real common dir.
pub(super) fn with_isolated_checkout(
    programs: &ProgramTable,
    path: &Path,
    common: &Path,
    operation: impl FnOnce(&IsolatedCheckout) -> Result<()>,
) -> Result<()> {
    let head = git(programs, path, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    let oid = head.stdout_lossy();
    let oid = oid.trim_end_matches(['\r', '\n']);
    ensure!(
        matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid Git object ID"
    );
    let private = tempfile::tempdir()?;
    let directory = private.path();
    fs::create_dir(directory.join("refs"))?;
    fs::write(directory.join("HEAD"), format!("{oid}\n"))?;
    let mut config = checkout_settings(programs, path)?;
    if oid.len() == 64 {
        config.push_str("repositoryformatversion = 1\n[extensions]\nobjectformat = sha256\n");
    }
    fs::write(directory.join("config"), config)?;
    copy_info_exclude(common, directory)?;
    let repo = IsolatedCheckout {
        directory: directory.to_owned(),
        worktree: path.to_owned(),
        objects: common.join("objects"),
        index: git_dir(programs, path)?.join("index"),
    };
    operation(&repo)
}

const MAX_EXCLUDE_BYTES: u64 = 1024 * 1024;

// Without it, locally ignored files count as uncommitted changes. Skipping the
// file keeps that stricter result, so an unusable one needs confirmation.
fn copy_info_exclude(common: &Path, private: &Path) -> Result<()> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    // A FIFO must not block the open.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, nix::libc::O_NONBLOCK);
    let file = match options.open(common.join("info/exclude")) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).context("Cannot open Git exclude file"),
    };
    if !file.metadata()?.is_file() {
        return Ok(());
    }
    let Some(rules) = read_bounded(file, MAX_EXCLUDE_BYTES)? else {
        return Ok(());
    };
    fs::create_dir(private.join("info"))?;
    fs::write(private.join("info/exclude"), rules)?;
    Ok(())
}

// Retain platform-specific checkout semantics. Both halves of each entry
// must match a closed set before they can enter the private config.
fn checkout_settings(programs: &ProgramTable, path: &Path) -> Result<String> {
    let output = run_workspace_git_raw(
        programs,
        Some(path),
        [
            "config",
            "-z",
            "--get-regexp",
            r"^core\.(autocrlf|eol|symlinks|filemode|ignorecase|precomposeunicode|longpaths)$",
        ],
        WORKSPACE_GIT_TIMEOUT,
        WorkspaceGitAccess::ReadOnly,
    )?;
    let mut config = String::from("[core]\n");
    if output.status.code() == Some(1) && output.stderr.is_empty() {
        return Ok(config);
    }
    ensure!(
        output.status.success(),
        "Cannot inspect Git checkout settings"
    );
    for entry in output.stdout_lossy().split_terminator('\0') {
        let (key, value) = entry.split_once('\n').unwrap_or((entry, "true"));
        let value = value.to_ascii_lowercase();
        let name = key.strip_prefix("core.").context("Invalid Git setting")?;
        let valid = match name {
            "eol" => matches!(value.as_str(), "native" | "lf" | "crlf"),
            "autocrlf" if value == "input" => true,
            "autocrlf" | "symlinks" | "filemode" | "ignorecase" | "precomposeunicode"
            | "longpaths" => matches!(
                value.as_str(),
                "true" | "false" | "yes" | "no" | "on" | "off" | "1" | "0" | ""
            ),
            _ => false,
        };
        ensure!(valid, "Unsupported Git checkout setting");
        config.push_str(name);
        config.push_str(" = ");
        config.push_str(&value);
        config.push('\n');
    }
    Ok(config)
}
