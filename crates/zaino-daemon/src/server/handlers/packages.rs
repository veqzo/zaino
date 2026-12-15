//! Skill package management RPC handlers.

use serde_json::Value;
use tokio_util::sync::CancellationToken;
use zaino_protocol::{
    DiscoveredSkillDto, JsonRpcError, PackageListItemDto, PackageSkillPatchDto,
    PackageUpdateCheckDto, PackageUpdateConflictData, PackageUpdateOutcomeDto, PackagesAddParams,
    PackagesAddResult, PackagesCheckUpdatesResult, PackagesDiscoverParams, PackagesDiscoverResult,
    PackagesListResult, PackagesRemoveParams, PackagesRemoveResult, PackagesUpdateParams,
    PackagesUpdateResult, UpstreamStatusDto,
};

use crate::package::{
    PackageAddOptions, PackageError, PackageUpdateOptions, UpstreamStatus, add_package,
    discover_package, list_packages, remove_package, update_packages,
};

use super::{
    ServerState, emit_packages_changed, parse_params, parse_required_params,
    reject_unexpected_params, run_git_blocking, to_json,
};

fn convert_upstream_status(status: UpstreamStatus) -> UpstreamStatusDto {
    match status {
        UpstreamStatus::UpToDate => UpstreamStatusDto::UpToDate,
        UpstreamStatus::UpdateAvailable { commit } => UpstreamStatusDto::UpdateAvailable { commit },
        UpstreamStatus::PinnedToCommit => UpstreamStatusDto::PinnedToCommit,
        UpstreamStatus::CheckFailed(reason) => UpstreamStatusDto::CheckFailed { reason },
    }
}

fn package_update_error_to_rpc(err: &PackageError) -> JsonRpcError {
    if let PackageError::MergeConflict {
        packages,
        conflicts,
    } = err
    {
        let data = PackageUpdateConflictData::merge_conflict(packages.clone(), conflicts.clone());
        let mut rpc = JsonRpcError::domain_error(err.to_string());
        rpc.data = serde_json::to_value(data).ok();
        return rpc;
    }
    JsonRpcError::domain_error(err.to_string())
}

pub(super) async fn handle_packages_list(
    state: &ServerState,
    params: Option<Value>,
    cancellation: CancellationToken,
) -> Result<Value, JsonRpcError> {
    reject_unexpected_params(params)?;
    let paths = state.paths.clone();
    let result = run_git_blocking(cancellation, move || {
        let entries =
            list_packages(&paths).map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        let packages = entries
            .into_iter()
            .map(|entry| PackageListItemDto {
                name: entry.manifest.name.as_str().to_owned(),
                repo: entry.manifest.repo,
                git_ref: entry.manifest.git_ref,
                commit: entry.manifest.commit,
                license: entry.manifest.license,
                skills: entry.manifest.skills.into_iter().map(|s| s.name).collect(),
                patches: entry
                    .patches
                    .into_iter()
                    .map(|p| PackageSkillPatchDto {
                        skill: p.skill,
                        added: p.added,
                        removed: p.removed,
                        patch_path: p.patch_path,
                    })
                    .collect(),
                upstream: convert_upstream_status(entry.upstream),
            })
            .collect();
        Ok(PackagesListResult { packages })
    })
    .await?;
    to_json(&result)
}

pub(super) async fn handle_packages_discover(
    state: &ServerState,
    params: Option<Value>,
    cancellation: CancellationToken,
) -> Result<Value, JsonRpcError> {
    let parsed: PackagesDiscoverParams = parse_required_params(params)?;
    let paths = state.paths.clone();
    let result = run_git_blocking(cancellation, move || {
        let report = discover_package(&paths, &parsed.repo, parsed.git_ref.as_deref())
            .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        Ok(PackagesDiscoverResult {
            repo: report.repo,
            commit: report.commit,
            skills: report
                .skills
                .into_iter()
                .map(|s| DiscoveredSkillDto {
                    name: s.name,
                    rel_path: s.rel_path,
                    license: s.license,
                })
                .collect(),
        })
    })
    .await?;
    to_json(&result)
}

pub(super) async fn handle_packages_add(
    state: &ServerState,
    params: Option<Value>,
    cancellation: CancellationToken,
) -> Result<Value, JsonRpcError> {
    let parsed: PackagesAddParams = parse_required_params(params)?;
    let _guard = state.mutation_lock.lock().await;
    let paths = state.paths.clone();
    let result = run_git_blocking(cancellation, move || {
        let report = add_package(
            &paths,
            &PackageAddOptions {
                repo: parsed.repo,
                git_ref: parsed.git_ref,
                skills: parsed.skills,
            },
        )
        .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        Ok(PackagesAddResult {
            name: report.manifest.name.as_str().to_owned(),
            commit: report.manifest.commit,
            skills: report.manifest.skills.into_iter().map(|s| s.name).collect(),
            notices_path: report.notices_path.display().to_string(),
        })
    })
    .await?;

    emit_packages_changed(&state.notifications, "add");
    to_json(&result)
}

pub(super) async fn handle_packages_check_updates(
    state: &ServerState,
    params: Option<Value>,
    cancellation: CancellationToken,
) -> Result<Value, JsonRpcError> {
    reject_unexpected_params(params)?;
    let paths = state.paths.clone();
    let result = run_git_blocking(cancellation, move || {
        let entries =
            list_packages(&paths).map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        let packages = entries
            .into_iter()
            .map(|entry| PackageUpdateCheckDto {
                name: entry.manifest.name.as_str().to_owned(),
                current_commit: entry.manifest.commit,
                upstream: convert_upstream_status(entry.upstream),
            })
            .collect();
        Ok(PackagesCheckUpdatesResult { packages })
    })
    .await?;
    to_json(&result)
}

pub(super) async fn handle_packages_update(
    state: &ServerState,
    params: Option<Value>,
    cancellation: CancellationToken,
) -> Result<Value, JsonRpcError> {
    let parsed: PackagesUpdateParams = parse_params(params)?;
    let _guard = state.mutation_lock.lock().await;
    let paths = state.paths.clone();
    let result = run_git_blocking(cancellation, move || {
        let report = update_packages(
            &paths,
            &PackageUpdateOptions {
                name: parsed.name,
                git_ref: parsed.git_ref,
                write_conflicts: parsed.write_conflicts,
            },
        )
        .map_err(|err| package_update_error_to_rpc(&err))?;
        let outcomes = report
            .outcomes
            .into_iter()
            .map(|o| PackageUpdateOutcomeDto {
                name: o.name.as_str().to_owned(),
                old_commit: o.old_commit,
                new_commit: o.new_commit,
                updated: o.updated,
                conflicts: o.conflicts,
            })
            .collect();
        Ok(PackagesUpdateResult { outcomes })
    })
    .await?;

    if result.outcomes.iter().any(|o| o.updated) {
        emit_packages_changed(&state.notifications, "update");
    }
    to_json(&result)
}

pub(super) async fn handle_packages_remove(
    state: &ServerState,
    params: Option<Value>,
    cancellation: CancellationToken,
) -> Result<Value, JsonRpcError> {
    let parsed: PackagesRemoveParams = parse_required_params(params)?;
    let _guard = state.mutation_lock.lock().await;
    let paths = state.paths.clone();
    let result = run_git_blocking(cancellation, move || {
        let report = remove_package(&paths, &parsed.name, parsed.force)
            .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        Ok(PackagesRemoveResult {
            name: report.name.as_str().to_owned(),
            removed_skills: report.removed_skills,
        })
    })
    .await?;

    emit_packages_changed(&state.notifications, "remove");
    to_json(&result)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::package_update_error_to_rpc;
    use crate::package::PackageError;

    #[test]
    fn merge_conflict_error_carries_structured_data() {
        let rpc = package_update_error_to_rpc(&PackageError::MergeConflict {
            packages: vec!["conflict-pack".to_owned()],
            conflicts: vec!["skills/core/SKILL.md".to_owned()],
        });

        assert_eq!(
            rpc.data,
            Some(json!({
                "kind": "merge_conflict",
                "packages": ["conflict-pack"],
                "conflicts": ["skills/core/SKILL.md"],
            }))
        );
    }

    #[test]
    fn non_conflict_package_errors_have_no_structured_data() {
        let rpc = package_update_error_to_rpc(&PackageError::RefWithoutPackageName);
        assert!(rpc.data.is_none());
    }
}
