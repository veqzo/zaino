use super::{
    ApprovedCommands, BTreeMap, ConditionContext, ConfigCategory, DaemonPaths,
    EffectiveConfigReport, EffectiveConfigRequest, EffectiveConfigRow, GenerationContext, Harness,
    ItemSource, LoadTiming, MachineName, McpProber, McpSchemaCache, NativeTargetKind, RoleSource,
    SecretMap, StateManifest, StatusError, TargetPlatform, TokenEstimate, build_store_mcp_target,
    check_directory, discover_project_items, discover_unmanaged_items, display_path,
    estimate_tokens, evaluate_conditionals, is_file_drifted, is_harness_installed,
    load_optional_manifest, load_optional_secrets, plan_harness_generation_with_command_filter,
};
use std::collections::BTreeSet;
pub(super) fn evaluate_snapshot(
    paths: &DaemonPaths,
    machine: &MachineName,
    request: &EffectiveConfigRequest<'_>,
    prober: &dyn McpProber,
    store: &zaino_config::StoreSnapshot,
    session: Option<&zaino_harness::SessionPlan>,
) -> Result<EffectiveConfigReport, StatusError> {
    let skip_project = session.is_some_and(|p| !p.loads_project_config);
    let private_session = skip_project
        || session.is_some_and(|p| matches!(p.root, zaino_harness::ConfigRoot::Private(_)));
    let (role_entry, role_is_machine) = resolve_preview_role(request, store)?;
    let (harness_installed, harness_notice, role_notice) =
        preview_notices(paths, request, role_entry, role_is_machine);
    let compute_drift = !private_session && (role_entry.is_none() || role_is_machine);

    let directory_issue = check_directory(request.dir);
    let manifest = load_optional_manifest(paths);
    let (mut cache, mut cache_dirty) = McpSchemaCache::load(paths);

    let project_discovery = if !skip_project && directory_issue.is_none() {
        Some(discover_project_items(
            request.dir,
            paths.home_dir(),
            paths.store_root().as_path(),
            request.harness,
            manifest.as_ref(),
            &mut cache,
            prober,
            &mut cache_dirty,
            request.probe_project_mcp,
        ))
    } else {
        None
    };

    let empty_set = std::collections::BTreeSet::new();
    let project_skills = project_discovery
        .as_ref()
        .map_or(&empty_set, |d| &d.project_skills);
    let project_mcp = project_discovery
        .as_ref()
        .map_or(&empty_set, |d| &d.project_mcp);

    let secrets = load_optional_secrets(paths);
    let cond_ctx = ConditionContext {
        harness: Some(request.harness.as_str()),
        role: role_entry.map(|r| r.id.as_str()),
        machine: Some(machine.as_str()),
    };

    let native = request
        .harness
        .import_layout(paths.home_dir(), &paths.native_override_paths());
    let mut rows = Vec::new();

    let ctx = RowContext {
        machine,
        store,
        harness: request.harness,
        role_entry,
        native: &native,
    };
    append_rules(
        &ctx,
        &mut rows,
        &cond_ctx,
        manifest.as_ref(),
        compute_drift,
        role_is_machine,
    )?;
    append_skills(
        &ctx,
        &mut rows,
        &cond_ctx,
        manifest.as_ref(),
        compute_drift,
        project_skills,
    )?;
    let policy = append_policy(&ctx, &mut rows)?;
    let approvals = ApprovedCommands::read(paths);
    append_hooks(&ctx, &mut rows, paths, &approvals, &secrets);
    append_servers(
        &ctx,
        &mut rows,
        project_mcp,
        &approvals,
        &secrets,
        prober,
        (&mut cache, &mut cache_dirty),
    );
    rows.push(display_server());
    // 6. Unmanaged native items
    if !private_session {
        rows.extend(discover_unmanaged_items(
            paths.home_dir(),
            &paths.native_override_paths(),
            request.harness,
            manifest.as_ref(),
            &mut cache,
            prober,
            &mut cache_dirty,
        ));
    }

    // 7. Project items & Leaks
    if let Some(discovery) = project_discovery {
        rows.extend(
            discovery
                .rows
                .into_iter()
                .filter(|row| !private_session || !matches!(row.source, ItemSource::Leak { .. })),
        );
    }

    if !private_session
        && cache_dirty
        && let Err(err) = cache.save(paths)
    {
        tracing::debug!(?err, "failed to persist MCP schema cache");
    }

    let mut at_start_rows = Vec::new();
    let mut on_demand_rows = Vec::new();
    let mut at_start_tokens = 0usize;
    let mut at_start_by_category = BTreeMap::new();
    let mut has_unknown_tokens = false;

    for row in rows {
        match row.timing {
            LoadTiming::AtStart => {
                let val = row.tokens.numeric_or_zero();
                if matches!(row.tokens, TokenEstimate::Unknown { .. }) {
                    has_unknown_tokens = true;
                }
                at_start_tokens += val;
                *at_start_by_category.entry(row.category).or_insert(0) += val;
                at_start_rows.push(row);
            }
            LoadTiming::OnDemand => {
                on_demand_rows.push(row);
            }
        }
    }

    Ok(EffectiveConfigReport {
        dir: request.dir.to_path_buf(),
        harness: request.harness,
        machine: machine.clone(),
        role_id: role_entry.map(|r| r.id.clone()),
        role_name: role_entry.map(|r| r.name.clone()),
        policy_id: policy.id,
        harness_installed,
        harness_notice,
        role_notice,
        directory_issue,
        at_start_tokens,
        at_start_by_category,
        has_unknown_tokens,
        at_start_rows,
        on_demand_rows,
    })
}

fn resolve_preview_role<'a>(
    request: &EffectiveConfigRequest<'_>,
    store: &'a zaino_config::StoreSnapshot,
) -> Result<(Option<&'a zaino_config::RoleEntry>, bool), StatusError> {
    let explicit_role = request.role;
    let role_is_machine = explicit_role.is_none_or(|role| {
        request
            .machine_role
            .is_some_and(|machine| machine.id == role)
    });
    let role_id = if role_is_machine {
        request.machine_role.map(|role| role.id.as_str())
    } else {
        explicit_role.filter(|role| *role != "Default")
    };
    let role_entry =
        match role_id {
            Some(role_id) => {
                let found = store.structured.resolve_role(role_id).ok_or_else(|| {
                    StatusError::UnknownRole {
                        role: role_id.to_owned(),
                        origin: if role_is_machine {
                            request
                                .machine_role
                                .map_or(RoleSource::Settings, |role| role.source)
                        } else {
                            RoleSource::Explicit
                        },
                    }
                })?;
                Some(found)
            }
            None => None,
        };
    Ok((role_entry, role_is_machine))
}

struct RowContext<'a> {
    machine: &'a MachineName,
    store: &'a zaino_config::StoreSnapshot,
    harness: Harness,
    role_entry: Option<&'a zaino_config::RoleEntry>,
    native: &'a zaino_harness::ImportLayout,
}

fn append_rules(
    ctx: &RowContext<'_>,
    rows: &mut Vec<EffectiveConfigRow>,
    cond_ctx: &ConditionContext<'_>,
    manifest: Option<&StateManifest>,
    compute_drift: bool,
    role_is_machine: bool,
) -> Result<(), StatusError> {
    for rule in &ctx.store.markdown.rules {
        let selected = match ctx.role_entry {
            Some(role) => role.selects_rule(rule, ctx.harness.as_str(), ctx.machine),
            None => rule
                .doc
                .routing
                .matches_default_generate(ctx.harness.as_str(), ctx.machine),
        };
        if !selected {
            continue;
        }
        let body = evaluate_conditionals(&rule.doc.body, cond_ctx).map_err(|source| {
            StatusError::Conditional {
                store_path: rule.store_path.clone(),
                source,
            }
        })?;
        let timing = if !rule.is_root && rule.paths.as_deref().is_some_and(|p| !p.is_empty()) {
            LoadTiming::OnDemand
        } else {
            LoadTiming::AtStart
        };
        let native_file = rule.native_file_name();
        let native_path = if rule.is_root {
            ctx.native.root_rule.clone()
        } else {
            ctx.native.rules_dir.join(&native_file)
        };
        let drifted = compute_drift && is_file_drifted(manifest, &native_path);

        rows.push(EffectiveConfigRow {
            name: native_file,
            path: display_path(&native_path),
            category: ConfigCategory::Rules,
            timing,
            source: ItemSource::Zaino {
                store_path: rule.store_path.clone(),
                drifted,
                overridden_by_project: false,
            },
            tokens: TokenEstimate::Exact(estimate_tokens(&body)),
        });
    }

    // 2. Role instructions (on Role preview, not for the Machine Role)
    if !role_is_machine
        && let Some(role) = ctx.role_entry
        && let Some(instructions) = &role.instructions
    {
        let evaluated = evaluate_conditionals(instructions, cond_ctx).map_err(|source| {
            StatusError::Conditional {
                store_path: role.store_path.clone(),
                source,
            }
        })?;
        rows.push(EffectiveConfigRow {
            name: format!("role:{} instructions", role.id),
            path: role.store_path.clone(),
            category: ConfigCategory::Rules,
            timing: LoadTiming::AtStart,
            source: ItemSource::Zaino {
                store_path: role.store_path.clone(),
                drifted: false,
                overridden_by_project: false,
            },
            tokens: TokenEstimate::Exact(estimate_tokens(&evaluated)),
        });
    }
    Ok(())
}

fn append_skills(
    ctx: &RowContext<'_>,
    rows: &mut Vec<EffectiveConfigRow>,
    cond_ctx: &ConditionContext<'_>,
    manifest: Option<&StateManifest>,
    compute_drift: bool,
    project_skills: &BTreeSet<String>,
) -> Result<(), StatusError> {
    for skill in &ctx.store.markdown.skills {
        if !ctx.harness.supports_skill(skill) {
            continue;
        }
        let selected = match ctx.role_entry {
            Some(role) => role.selects_skill(skill, ctx.harness.as_str(), ctx.machine),
            None => skill
                .doc
                .routing
                .matches_default_generate(ctx.harness.as_str(), ctx.machine),
        };
        if !selected {
            continue;
        }
        let body = evaluate_conditionals(&skill.doc.body, cond_ctx).map_err(|source| {
            StatusError::Conditional {
                store_path: skill.store_path.clone(),
                source,
            }
        })?;
        let native_skill = skill.native_name();
        let display_name = skill
            .doc
            .frontmatter
            .get_string("name")
            .ok()
            .flatten()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| native_skill.to_owned());
        let description = skill
            .doc
            .frontmatter
            .get_string("description")
            .ok()
            .flatten()
            .unwrap_or_default();
        let at_start_text = if description.trim().is_empty() {
            display_name.clone()
        } else {
            format!("{display_name}\n{description}")
        };
        let overridden = project_skills.contains(native_skill);
        let native_path = ctx.native.skills_dir.join(native_skill).join("SKILL.md");
        let drifted = compute_drift && is_file_drifted(manifest, &native_path);
        let source = ItemSource::Zaino {
            store_path: skill.store_path.clone(),
            drifted,
            overridden_by_project: overridden,
        };

        rows.push(EffectiveConfigRow {
            name: display_name.clone(),
            path: display_path(&native_path),
            category: ConfigCategory::Skills,
            timing: LoadTiming::AtStart,
            source: source.clone(),
            tokens: TokenEstimate::Exact(estimate_tokens(&at_start_text)),
        });
        rows.push(EffectiveConfigRow {
            name: display_name,
            path: display_path(&native_path),
            category: ConfigCategory::Skills,
            timing: LoadTiming::OnDemand,
            source,
            tokens: TokenEstimate::Exact(estimate_tokens(&body)),
        });
    }
    Ok(())
}

fn append_policy(
    ctx: &RowContext<'_>,
    rows: &mut Vec<EffectiveConfigRow>,
) -> Result<zaino_config::ResolvedPolicy, StatusError> {
    // Resolve the Session policy for every Harness, so callers can show the policy
    // that a Session would use even when this Harness has no policy row.
    let resolved_settings = ctx
        .store
        .structured
        .settings
        .as_ref()
        .map_or_default(|s| s.resolve_for_machine(ctx.machine));
    let policy_id = ctx
        .role_entry
        .and_then(|r| r.policy.as_deref())
        .or(resolved_settings.default_policy.as_deref())
        .unwrap_or("standard-dev");
    let policy = ctx
        .store
        .structured
        .resolve_policy(policy_id)
        .ok_or_else(|| StatusError::UnknownPolicy {
            policy: policy_id.to_owned(),
        })?;

    // 4. Active policy and hooks
    if ctx.native.settings.1 == NativeTargetKind::SettingsWithGuards {
        let summary = format!(
            "mode={:?} allow={:?} ask={:?} deny={:?}",
            policy.mode, policy.allow, policy.ask, policy.deny
        );
        let store_path = policy
            .store_path
            .clone()
            .unwrap_or_else(|| format!("builtin:{policy_id}"));
        rows.push(EffectiveConfigRow {
            name: format!("policy:{}", policy.id),
            path: display_path(&ctx.native.settings.0),
            category: ConfigCategory::Policy,
            timing: LoadTiming::AtStart,
            source: ItemSource::Zaino {
                store_path,
                drifted: false,
                overridden_by_project: false,
            },
            tokens: TokenEstimate::Exact(estimate_tokens(&summary)),
        });
    }
    Ok(policy)
}

fn append_hooks(
    ctx: &RowContext<'_>,
    rows: &mut Vec<EffectiveConfigRow>,
    paths: &DaemonPaths,
    approvals: &Result<ApprovedCommands, crate::generate::GenerateError>,
    secrets: &SecretMap,
) {
    let mut hook_approvals = BTreeMap::new();
    if !ctx.store.structured.hooks.is_empty() {
        let hook_script_dir = paths.data_dir().join("approved-hook-scripts");
        let generation = GenerationContext {
            store: ctx.store,
            store_root: paths.store_root(),
            hook_script_dir: Some(&hook_script_dir),
            machine: ctx.machine,
            role: ctx.role_entry,
            home_dir: paths.home_dir(),
            native_paths: &paths.native_override_paths(),
            secrets,
            platform: TargetPlatform::current(),
        };
        // Keep partial results on planning errors. Unseen hooks remain unchecked.
        drop(plan_harness_generation_with_command_filter(
            ctx.harness,
            &generation,
            &mut |command| {
                if !matches!(command.kind, zaino_harness::CommandKind::Hook { .. }) {
                    return true;
                }
                let decision = match approvals {
                    Ok(approved) if approved.contains(&command) => Ok(()),
                    Ok(_) => Err("Store hook pending approval on this Machine".to_owned()),
                    Err(error) => Err(format!("Store hook approvals unavailable: {error}")),
                };
                let allowed = decision.is_ok();
                hook_approvals.insert(command.store_path.to_owned(), decision);
                allowed
            },
        ));
    }
    for hook in &ctx.store.structured.hooks {
        if !hook.enabled {
            continue;
        }
        let selected = match ctx.role_entry {
            Some(role) => role.selects_hook(hook, ctx.harness.as_str(), ctx.machine),
            None => hook
                .routing
                .matches_default_generate(ctx.harness.as_str(), ctx.machine),
        };
        if !selected {
            continue;
        }
        let native_hooks_path = ctx.native.hooks.as_ref().unwrap_or(&ctx.native.settings.0);
        let hook_summary = format!("{:?} {:?} {:?}", hook.event, hook.matcher, hook.command);
        rows.push(EffectiveConfigRow {
            name: format!("hook:{}", hook.name),
            path: display_path(native_hooks_path),
            category: ConfigCategory::Policy,
            timing: LoadTiming::AtStart,
            source: ItemSource::Zaino {
                store_path: hook.store_path.clone(),
                drifted: false,
                overridden_by_project: false,
            },
            tokens: match hook_approvals.remove(&hook.store_path) {
                Some(Ok(())) => TokenEstimate::Exact(estimate_tokens(&hook_summary)),
                Some(Err(hint)) => TokenEstimate::Unknown { hint },
                None => TokenEstimate::Unknown {
                    hint: "Store hook approval not checked: Zaino could not plan this hook"
                        .to_owned(),
                },
            },
        });
    }
}

fn display_server() -> EffectiveConfigRow {
    let display_tokens = crate::server::display_tools()
        .iter()
        .filter_map(|tool| tool["description"].as_str())
        .map(estimate_tokens)
        .sum();
    EffectiveConfigRow {
        name: "display".into(),
        path: "Built-in Session server".into(),
        category: ConfigCategory::Mcp,
        timing: LoadTiming::AtStart,
        source: ItemSource::Zaino {
            store_path: String::new(),
            drifted: false,
            overridden_by_project: false,
        },
        tokens: TokenEstimate::Exact(display_tokens),
    }
}

fn append_servers(
    ctx: &RowContext<'_>,
    rows: &mut Vec<EffectiveConfigRow>,
    project_mcp: &BTreeSet<String>,
    approvals: &Result<ApprovedCommands, crate::generate::GenerateError>,
    secrets: &SecretMap,
    prober: &dyn McpProber,
    (cache, cache_dirty): (&mut McpSchemaCache, &mut bool),
) {
    for mcp in &ctx.store.structured.mcp_servers {
        if !mcp.enabled {
            continue;
        }
        if !ctx.harness.supports_mcp(&mcp.config) {
            continue;
        }
        let selected = match ctx.role_entry {
            Some(role) => role.selects_mcp(mcp, ctx.harness.as_str(), ctx.machine),
            None => mcp
                .routing
                .matches_default_generate(ctx.harness.as_str(), ctx.machine),
        };
        if !selected {
            continue;
        }
        let overridden = project_mcp.contains(&mcp.name);
        let native_mcp_path = &ctx.native.mcp_config;
        let target = match approvals {
            Ok(approved) if approved.contains_mcp(ctx.harness, mcp) => {
                build_store_mcp_target(&mcp.config, secrets)
            }
            Ok(_) => Err("Store MCP server pending approval on this Machine".to_owned()),
            Err(error) => Err(format!("Store MCP approvals unavailable: {error}")),
        };
        let tokens = match target {
            Ok(target) => {
                let cache_key = format!("store:{}:{}", ctx.harness.as_str(), mcp.name);
                match cache.lookup_or_probe(&cache_key, &mcp.name, &target, prober, cache_dirty) {
                    Ok(count) => TokenEstimate::Exact(count),
                    Err(hint) => TokenEstimate::Unknown { hint },
                }
            }
            Err(hint) => TokenEstimate::Unknown { hint },
        };

        rows.push(EffectiveConfigRow {
            name: mcp.name.clone(),
            path: display_path(native_mcp_path),
            category: ConfigCategory::Mcp,
            timing: LoadTiming::AtStart,
            source: ItemSource::Zaino {
                store_path: mcp.store_path.clone(),
                drifted: false,
                overridden_by_project: overridden,
            },
            tokens,
        });
    }
}

fn preview_notices(
    paths: &DaemonPaths,
    request: &EffectiveConfigRequest<'_>,
    role_entry: Option<&zaino_config::RoleEntry>,
    role_is_machine: bool,
) -> (bool, Option<String>, Option<String>) {
    let harness_installed = is_harness_installed(
        paths.programs(),
        request.harness,
        &std::collections::BTreeMap::new(),
    );
    let harness_notice = (!harness_installed).then(|| {
        format!(
            "{} is not installed on this Machine. This is what it would load.",
            request.harness.display_name()
        )
    });
    let role_notice = role_entry.and_then(|_| {
        (!role_is_machine).then(|| match request.machine_role {
            Some(machine_role) => format!(
                "Preview. Today the Machine Role `{}` loads. From Phase 2, Sessions with this Role load this.",
                machine_role.id
            ),
            None => "Preview. Today the Default loads. From Phase 2, Sessions with this Role load this."
                .to_owned(),
        })
    });
    (harness_installed, harness_notice, role_notice)
}
