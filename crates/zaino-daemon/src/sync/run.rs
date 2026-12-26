use super::{
    DEFAULT_GIT_TIMEOUT, DaemonPaths, GenerateOptions, GitError, MachineName, Path, ProgramTable,
    RebaseConflictError, SyncError, SyncOutcome, SyncReport, auto_commit_pending_changes,
    current_branch, detect_remote_default_branch, is_local_repo, is_rebase_in_progress,
    list_unmerged_files, load_store, redact_git_arg, redact_git_text, ref_exists,
    resolve_machine_role, rev_parse_head_opt, rollback_or, run_generate_with_options, run_git,
    run_git_raw_with_protocol, run_git_with_protocol, validate_branch_name,
};
pub(super) fn run_sync_inner(
    paths: &DaemonPaths,
    machine: &MachineName,
    remote: Option<&str>,
    env_role: Option<&str>,
) -> Result<SyncOutcome, SyncError> {
    let store_root = paths.store_root().as_path();
    let programs = paths.programs();
    if is_rebase_in_progress(programs, store_root)? {
        return Err(SyncError::RebaseInProgress {
            store_root: store_root.to_path_buf(),
        });
    }
    load_store(paths.store_root()).map_err(|source| SyncError::InvalidStore(Box::new(source)))?;

    let pre_sync_head = rev_parse_head_opt(programs, store_root)?;
    let branch = current_branch(programs, store_root)?;
    validate_branch_name(programs, store_root, &branch)?;
    let (branch, has_remote_branch) = fetch_branch(
        programs,
        store_root,
        remote,
        pre_sync_head.as_deref(),
        branch,
    )?;
    let (committed_paths, commit_sha) = auto_commit_pending_changes(programs, store_root, machine)?;
    let created_commit = commit_sha.is_some();

    let mut pulled_rebased = false;
    let mut head_moved = false;
    if has_remote_branch && let Some(remote_url) = remote {
        let allow_file = is_local_repo(remote_url);
        let head_before_pull = rev_parse_head_opt(programs, store_root)?;
        let pull_refspec = format!("refs/heads/{branch}");
        let pull_args = [
            "-c",
            "core.autocrlf=false",
            "pull",
            "--rebase",
            "origin",
            "--",
            pull_refspec.as_str(),
        ];
        let pull_out = match run_git_raw_with_protocol(
            programs,
            Some(store_root),
            pull_args,
            DEFAULT_GIT_TIMEOUT,
            allow_file,
        ) {
            Ok(output) => output,
            Err(err) => {
                return Err(rollback_or(
                    programs,
                    store_root,
                    pre_sync_head.as_deref(),
                    created_commit,
                    SyncError::Git(err),
                ));
            }
        };
        if !pull_out.status.success() {
            let (in_rebase, unmerged) = match is_rebase_in_progress(programs, store_root) {
                Ok(in_rebase) => match list_unmerged_files(programs, store_root) {
                    Ok(unmerged) => (in_rebase, unmerged),
                    Err(err) => {
                        return Err(rollback_or(
                            programs,
                            store_root,
                            pre_sync_head.as_deref(),
                            created_commit,
                            SyncError::Git(err),
                        ));
                    }
                },
                Err(err) => {
                    return Err(rollback_or(
                        programs,
                        store_root,
                        pre_sync_head.as_deref(),
                        created_commit,
                        SyncError::Git(err),
                    ));
                }
            };
            let cause = if in_rebase || !unmerged.is_empty() {
                SyncError::RebaseConflict(RebaseConflictError {
                    files: unmerged,
                    store_root: store_root.to_path_buf(),
                })
            } else {
                let code = pull_out
                    .status
                    .code()
                    .map_or_else(|| "signal".to_owned(), |c| c.to_string());
                SyncError::Git(GitError::CommandFailed {
                    args: format!("pull --rebase origin -- {pull_refspec}"),
                    code,
                    stderr: redact_git_text(pull_out.stderr_lossy().trim()),
                })
            };
            return Err(rollback_or(
                programs,
                store_root,
                pre_sync_head.as_deref(),
                created_commit,
                cause,
            ));
        }
        let head_after_pull = rev_parse_head_opt(programs, store_root)?;
        head_moved = head_before_pull != head_after_pull;
        pulled_rebased = true;
    }

    let pushed = if let Some(remote_url) = remote
        && rev_parse_head_opt(programs, store_root)?.is_some()
    {
        let allow_file = is_local_repo(remote_url);
        let push_refspec = format!("refs/heads/{branch}:refs/heads/{branch}");
        run_git_with_protocol(
            programs,
            Some(store_root),
            ["push", "-u", "origin", "--", push_refspec.as_str()],
            allow_file,
        )?;
        true
    } else {
        false
    };

    let generate = run_generate_with_options(
        paths,
        machine,
        &GenerateOptions {
            overwrite: Vec::new(),
            role: resolve_machine_role(paths, env_role)?,
        },
    )?;
    let redacted_remote = remote.map_or_default(redact_git_arg);

    Ok(SyncOutcome {
        report: SyncReport {
            machine: machine.clone(),
            remote: redacted_remote,
            branch,
            committed_paths,
            commit_sha,
            pulled_rebased,
            pushed,
            generate,
        },
        head_moved,
    })
}

fn fetch_branch(
    programs: &ProgramTable,
    store_root: &Path,
    remote: Option<&str>,
    pre_sync_head: Option<&str>,
    mut branch: String,
) -> Result<(String, bool), SyncError> {
    let mut has_remote_branch = false;
    if let Some(remote_url) = remote {
        let allow_file = is_local_repo(remote_url);
        let fetch_out = run_git_raw_with_protocol(
            programs,
            Some(store_root),
            ["fetch", "origin"],
            DEFAULT_GIT_TIMEOUT,
            allow_file,
        )?;
        if !fetch_out.status.success() {
            return Err(SyncError::RemoteUnreachable {
                remote: redact_git_arg(remote_url),
                detail: redact_git_text(fetch_out.stderr_lossy().trim()),
            });
        }

        has_remote_branch = ref_exists(
            programs,
            store_root,
            &format!("refs/remotes/origin/{branch}"),
        )?;
        if !has_remote_branch
            && pre_sync_head.is_none()
            && let Some(remote_default) =
                detect_remote_default_branch(programs, store_root, allow_file)?
        {
            validate_branch_name(programs, store_root, &remote_default)?;
            if ref_exists(
                programs,
                store_root,
                &format!("refs/remotes/origin/{remote_default}"),
            )? {
                run_git(
                    programs,
                    Some(store_root),
                    [
                        "symbolic-ref",
                        "HEAD",
                        &format!("refs/heads/{remote_default}"),
                    ],
                )?;
                branch = remote_default;
                has_remote_branch = true;
            }
        }
    }
    Ok((branch, has_remote_branch))
}
