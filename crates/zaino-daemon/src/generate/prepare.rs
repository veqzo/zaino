//! Pure preparation phase for `generate`: loads Store/secrets, merges patches, and plans stale cleanup.

use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::PathBuf;

use zaino_config::{SecretMap, StateManifest, parse_dotenv, sha256_hex};
use zaino_harness::load_store;
use zaino_harness::{
    GenerationContext, TargetPlatform, allowed_partial_json_targets, apply_json_patch,
    apply_standalone_json_carryover, clean_stale_json_sections, plan_generation,
    plan_generation_with_command_filter,
};
use zaino_protocol::PendingApproval;

use crate::drift::{
    PlannedFileDecision, PlannedPatchDecision, check_planned_file, check_planned_patch,
    matches_overwrite_target,
};
use crate::paths::{DaemonPaths, is_strictly_within, paths_lexically_equal};

use super::{
    GenerateError, GenerateOptions, GenerateWarning, PreparedJsonPatch, PreparedRun,
    PreparedStaleAction, canonicalize_if_exists, read_optional_bytes,
};

pub(super) fn prepare_run(
    paths: &DaemonPaths,
    machine: &zaino_config::MachineName,
    previous: Option<&StateManifest>,
    boundaries: &[PathBuf],
    options: &GenerateOptions,
    approvals: &mut super::approval::Approvals,
    prompt: &mut dyn FnMut(&PendingApproval) -> bool,
) -> Result<PreparedRun, GenerateError> {
    let store = load_store(paths.store_root())?;
    let role = match &options.role {
        None => None,
        Some(role) => Some(store.structured.resolve_role(&role.id).ok_or_else(|| {
            GenerateError::UnknownRole {
                role: role.id.clone(),
                origin: role.source,
            }
        })?),
    };
    let (secrets, mut warnings) = load_secrets(paths)?;
    let native_paths = paths.native_override_paths();
    let hook_script_dir = paths.data_dir().join("approved-hook-scripts");
    let context = GenerationContext {
        store: &store,
        store_root: paths.store_root(),
        hook_script_dir: Some(&hook_script_dir),
        machine,
        role,
        home_dir: paths.home_dir(),
        native_paths: &native_paths,
        secrets: &secrets,
        platform: TargetPlatform::current(),
    };
    let mut plan = plan_generation_with_command_filter(&context, &mut |command| {
        approvals.allow(&command, previous, &secrets, prompt)
    })?;
    warnings.extend(plan.warnings.into_iter().map(GenerateWarning::Harness));

    for carryover in &plan.standalone_json_carryovers {
        let existing = read_optional_bytes(&carryover.target_path)?;
        let existing_idx = plan
            .files
            .iter()
            .position(|file| file.target_path == carryover.target_path);
        let planned_opt = existing_idx.map(|idx| &plan.files[idx]);
        if let Some(merged_file) =
            apply_standalone_json_carryover(planned_opt, existing.as_deref(), carryover)?
        {
            plan.errored_targets.remove(&carryover.target_path);
            if let Some(idx) = existing_idx {
                plan.files[idx] = merged_file;
            } else {
                plan.files.push(merged_file);
            }
        }
    }

    let partial_targets = allowed_partial_json_targets(paths.home_dir(), &native_paths);
    let planned_file_paths: BTreeSet<PathBuf> = plan
        .files
        .iter()
        .map(|file| file.target_path.clone())
        .collect();
    let planned_patch_paths: BTreeSet<PathBuf> = plan
        .json_patches
        .iter()
        .map(|patch| patch.target_path.clone())
        .collect();

    if let Some(prev) = previous {
        validate_stale_manifest_paths(
            prev,
            &planned_file_paths,
            &planned_patch_paths,
            boundaries,
            &partial_targets,
        )?;
    }

    let empty_errored_sections = BTreeSet::new();
    let mut skipped_drifted = Vec::new();
    let mut skipped_unmanaged = Vec::new();
    let mut files = Vec::with_capacity(plan.files.len());
    for file in plan.files {
        match check_planned_file(&file.target_path, previous, &options.overwrite)? {
            PlannedFileDecision::Write => files.push(file),
            PlannedFileDecision::SkipDrifted => skipped_drifted.push(file.target_path),
            PlannedFileDecision::SkipUnmanaged => skipped_unmanaged.push(file.target_path),
        }
    }

    // Filtering must not make an unmanaged section appear absent to the ownership guard.
    let unfiltered = if approvals.has_pending()
        && plan.json_patches.iter().any(|patch| {
            previous.is_none_or(|manifest| !manifest.entries.contains_key(&patch.target_path))
        }) {
        Some(plan_generation(&context)?)
    } else {
        None
    };
    let mut patches = Vec::with_capacity(plan.json_patches.len());
    for patch in plan.json_patches {
        let prev_entry = previous.and_then(|prev| prev.entries.get(&patch.target_path));
        let sections_for_ownership = unfiltered
            .as_ref()
            .and_then(|original| {
                original
                    .json_patches
                    .iter()
                    .find(|p| p.target_path == patch.target_path)
            })
            .map_or(&patch.sections, |p| &p.sections);
        match check_planned_patch(
            &patch.target_path,
            sections_for_ownership,
            prev_entry,
            &options.overwrite,
        )? {
            PlannedPatchDecision::Apply => {}
            PlannedPatchDecision::SkipDrifted => {
                skipped_drifted.push(patch.target_path);
                continue;
            }
            PlannedPatchDecision::SkipUnmanaged => {
                skipped_unmanaged.push(patch.target_path);
                continue;
            }
        }
        let errored_sections = plan
            .errored_json_sections
            .get(&patch.target_path)
            .unwrap_or(&empty_errored_sections);

        let existing = read_optional_bytes(&patch.target_path)?;
        let _dry_run = apply_json_patch(existing.as_deref(), &patch, prev_entry, errored_sections)?;
        patches.push(PreparedJsonPatch {
            patch,
            previous_entry: prev_entry.cloned(),
            errored_sections: errored_sections.clone(),
        });
    }

    let StalePlan {
        aliased_old_paths,
        stale_actions,
    } = prepare_stale(
        previous,
        options,
        &planned_file_paths,
        &planned_patch_paths,
        &plan.errored_targets,
        &plan.errored_json_sections,
    )?;

    Ok(PreparedRun {
        hook_scripts: plan.hook_scripts,
        files,
        patches,
        stale_actions,
        aliased_old_paths,
        skipped_drifted,
        skipped_unmanaged,
        warnings,
        entry_errors: plan.entry_errors,
    })
}

struct StalePlan {
    aliased_old_paths: BTreeMap<PathBuf, Vec<PathBuf>>,
    stale_actions: Vec<PreparedStaleAction>,
}

fn prepare_stale(
    previous: Option<&StateManifest>,
    options: &GenerateOptions,
    planned_file_paths: &BTreeSet<PathBuf>,
    planned_patch_paths: &BTreeSet<PathBuf>,
    errored_targets: &BTreeSet<PathBuf>,
    errored_json_sections: &BTreeMap<PathBuf, BTreeSet<String>>,
) -> Result<StalePlan, GenerateError> {
    let empty_errored_sections = BTreeSet::new();
    let canonical_planned =
        canonical_existing_targets(planned_file_paths.iter().chain(planned_patch_paths.iter()))?;
    let mut aliased_old_paths: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    let mut stale_actions = Vec::new();
    if let Some(prev) = previous {
        for (old_path, old_entry) in &prev.entries {
            if planned_file_paths.contains(old_path) || planned_patch_paths.contains(old_path) {
                continue;
            }
            // Skip stale cleanup when an old path resolves to the same filesystem entry as a planned target
            // (for example, case-only renames on Windows or macOS).
            if let Some(canon_old) = canonicalize_if_exists(old_path)?
                && let Some(planned_target) = canonical_planned.get(&canon_old)
            {
                aliased_old_paths
                    .entry(planned_target.clone())
                    .or_default()
                    .push(old_path.clone());
                continue;
            }
            if errored_targets.contains(old_path) {
                stale_actions.push(PreparedStaleAction::KeepErrored {
                    path: old_path.clone(),
                    entry: old_entry.clone(),
                });
                continue;
            }
            let force_overwrite = matches_overwrite_target(old_path, &options.overwrite)?;
            if old_entry.is_partial_json() {
                let Some(existing) = read_optional_bytes(old_path)? else {
                    stale_actions.push(PreparedStaleAction::DropMissing {
                        path: old_path.clone(),
                    });
                    continue;
                };
                let errored_sections = errored_json_sections
                    .get(old_path)
                    .unwrap_or(&empty_errored_sections);
                let _dry_clean =
                    clean_stale_json_sections(old_path, &existing, old_entry, errored_sections)?;
                stale_actions.push(PreparedStaleAction::CleanPartialJson {
                    path: old_path.clone(),
                    old_entry: old_entry.clone(),
                    errored_sections: errored_sections.clone(),
                    force: force_overwrite,
                });
                continue;
            }

            let current_bytes = match std::fs::read(old_path) {
                Ok(bytes) => bytes,
                Err(err) if err.kind() == ErrorKind::NotFound => {
                    stale_actions.push(PreparedStaleAction::DropMissing {
                        path: old_path.clone(),
                    });
                    continue;
                }
                Err(source) => {
                    return Err(GenerateError::ReadStaleFile {
                        path: old_path.clone(),
                        source,
                    });
                }
            };
            if sha256_hex(&current_bytes) == old_entry.content_hash || force_overwrite {
                stale_actions.push(PreparedStaleAction::DeleteStandalone {
                    path: old_path.clone(),
                });
            } else {
                // Keep the original entry in the manifest so #62 can detect and resolve Drift later.
                stale_actions.push(PreparedStaleAction::KeepDrifted {
                    path: old_path.clone(),
                    entry: old_entry.clone(),
                });
            }
        }
    }
    Ok(StalePlan {
        aliased_old_paths,
        stale_actions,
    })
}

fn canonical_existing_targets<'a>(
    paths: impl IntoIterator<Item = &'a PathBuf>,
) -> Result<BTreeMap<PathBuf, PathBuf>, GenerateError> {
    let mut out = BTreeMap::new();
    for path in paths {
        if let Some(canon) = canonicalize_if_exists(path)? {
            out.entry(canon).or_insert_with(|| path.clone());
        }
    }
    Ok(out)
}

pub(crate) fn load_secrets(
    paths: &DaemonPaths,
) -> Result<(SecretMap, Vec<GenerateWarning>), GenerateError> {
    load_secrets_with_env(paths, std::env::vars_os())
}

pub(crate) fn load_secrets_with_env(
    paths: &DaemonPaths,
    env: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> Result<(SecretMap, Vec<GenerateWarning>), GenerateError> {
    use std::io::Read as _;

    let mut secrets = SecretMap::new();
    let env_path = paths.env_file_path();

    let warnings = match std::fs::File::open(&env_path) {
        Ok(mut file) => {
            #[cfg(unix)]
            let dotenv_warnings = match check_dotenv_permissions(&env_path, &file)? {
                Some(warning) => vec![warning],
                None => Vec::new(),
            };
            #[cfg(not(unix))]
            let dotenv_warnings = Vec::new();
            let mut raw = String::new();
            file.read_to_string(&mut raw)
                .map_err(|source| GenerateError::ReadDotenv {
                    path: env_path.clone(),
                    source,
                })?;
            let parsed = parse_dotenv(&raw).map_err(|source| GenerateError::ParseDotenv {
                path: env_path,
                source,
            })?;
            secrets.extend_dotenv(parsed);
            dotenv_warnings
        }
        Err(err) if err.kind() == ErrorKind::NotFound => Vec::new(),
        Err(source) => {
            return Err(GenerateError::ReadDotenv {
                path: env_path,
                source,
            });
        }
    };

    // Daemon process environment variables take precedence over the optional local `.env` file.
    for (key, val) in env {
        if let (Ok(k), Ok(v)) = (key.into_string(), val.into_string()) {
            secrets.insert_env(k, v);
        }
    }

    Ok((secrets, warnings))
}

#[cfg(unix)]
fn check_dotenv_permissions(
    path: &std::path::Path,
    file: &std::fs::File,
) -> Result<Option<GenerateWarning>, GenerateError> {
    use std::os::unix::fs::PermissionsExt as _;

    let meta = file
        .metadata()
        .map_err(|source| GenerateError::ReadDotenv {
            path: path.to_path_buf(),
            source,
        })?;
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        return Ok(Some(GenerateWarning::InsecureDotenvPermissions {
            path: path.to_path_buf(),
            mode,
        }));
    }
    Ok(None)
}

fn validate_stale_manifest_paths(
    prev: &StateManifest,
    planned_file_paths: &BTreeSet<PathBuf>,
    planned_patch_paths: &BTreeSet<PathBuf>,
    boundaries: &[PathBuf],
    partial_targets: &[PathBuf],
) -> Result<(), GenerateError> {
    for (old_path, old_entry) in &prev.entries {
        if planned_file_paths.contains(old_path) || planned_patch_paths.contains(old_path) {
            continue;
        }
        if old_entry.is_partial_json() {
            if !partial_targets
                .iter()
                .any(|allowed| paths_lexically_equal(old_path, allowed))
            {
                return Err(GenerateError::StalePathOutsideNativeRoots {
                    path: old_path.clone(),
                });
            }
        } else {
            let inside_boundary = boundaries
                .iter()
                .any(|boundary| is_strictly_within(old_path, boundary));
            let is_shared_json = partial_targets
                .iter()
                .any(|allowed| paths_lexically_equal(old_path, allowed));
            if !inside_boundary || is_shared_json {
                return Err(GenerateError::StalePathOutsideNativeRoots {
                    path: old_path.clone(),
                });
            }
        }
    }
    Ok(())
}
