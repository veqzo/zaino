use super::{IsolatedCheckout, ProgramTable, Result, WorkspaceGitAccess, bail};
pub(super) fn check_clean_checkout(programs: &ProgramTable, repo: &IsolatedCheckout) -> Result<()> {
    let entries = repo.run(
        programs,
        &["ls-files", "--stage", "-z"],
        WorkspaceGitAccess::ReadOnly,
    )?;
    let submodules = entries
        .stdout
        .split(|byte| *byte == 0)
        .any(|entry| entry.starts_with(b"160000 "));
    // Recursive status loads each submodule's own config, so
    // `--ignore-submodules=dirty` keeps it out of the submodules.
    let status = repo.run(
        programs,
        &[
            "status",
            "--porcelain=v1",
            "--untracked-files=all",
            "--ignore-submodules=dirty",
        ],
        WorkspaceGitAccess::ReadOnly,
    )?;
    let dirty = !status.stdout.is_empty();
    // One refusal names every reason: a confirmed archive skips both checks.
    match (submodules, dirty) {
        (false, false) => Ok(()),
        (false, true) => {
            bail!("worktree has uncommitted changes; confirmation required")
        }
        (true, false) => {
            bail!("worktree contains submodules; confirmation required")
        }
        (true, true) => {
            bail!("worktree contains submodules and has uncommitted changes; confirmation required")
        }
    }
}
