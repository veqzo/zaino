//! Pure native Agent config planning for `agy` (`~/.gemini/config`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use zaino_config::{
    ConditionContext, ExpansionMode, Frontmatter, HookEvent, HookMatcher, HookTool,
    McpServerConfig, McpTransport, SecretMap, expand_json_value, extract_first_h1,
};

use crate::hooks::{
    ExpandedHookCommand, expand_hook_command, expand_raw_matcher, is_legacy_sync_hook,
    push_inline_hook_warnings, record_missing_hook_vars, render_posix_shell_call,
    render_powershell_call, retain_approved_script, wrap_powershell_encoded_command,
};
use crate::markdown::{evaluate_body, plan_root_rules, plan_skills, render_with_frontmatter};
use crate::mcp::{McpJsonFormat, expand_mcp_entry, mcp_approval_template, mcp_to_json};
use crate::plan::{
    CommandFilter, PlannedCommand, selects_hook, selects_mcp, selects_rule, selects_skill,
    serialize_json_pretty,
};
use crate::{
    EntryGenerationError, FilePermissions, GenerationContext, GenerationPlan, GenerationWarning,
    Harness, HarnessGenerationError, PatchCarryover, PlannedFile, PlannedJsonPatch,
    StandaloneJsonCarryover, TargetPlatform,
};

/// Maximum UTF-8 byte size enforced by `agy` for any single rule file (24 KB).
pub const AGY_RULE_MAX_BYTES: usize = 24 * 1024;

/// Total `agy` always-on token budget (`AGENTS.md` + `trigger: always_on` rules).
pub const AGY_ALWAYS_ON_TOKEN_BUDGET: usize = 20_000;

/// Threshold (80% of `AGY_ALWAYS_ON_TOKEN_BUDGET`) at which `generate` warns.
pub const AGY_ALWAYS_ON_WARN_THRESHOLD: usize = 16_000;

pub(crate) fn root_dir(home_dir: &Path) -> PathBuf {
    home_dir.join(".gemini").join("config")
}

pub(crate) fn mcp_config_path(home_dir: &Path) -> PathBuf {
    root_dir(home_dir).join("mcp_config.json")
}

pub(crate) fn hooks_path(home_dir: &Path) -> PathBuf {
    root_dir(home_dir).join("hooks.json")
}

pub(crate) fn config_path(home_dir: &Path) -> PathBuf {
    root_dir(home_dir).join("config.json")
}

pub(crate) fn cleanup_boundaries(home_dir: &Path) -> Vec<PathBuf> {
    let root = root_dir(home_dir);
    vec![root.clone(), root.join("rules"), root.join("skills")]
}

pub(crate) fn plan(
    ctx: &GenerationContext<'_>,
    plan: &mut GenerationPlan,
    allow: &mut CommandFilter<'_>,
) -> Result<(), HarnessGenerationError> {
    let root = root_dir(ctx.home_dir);
    let md_store = &ctx.store.markdown;
    let cond_ctx = ConditionContext {
        harness: Some(Harness::Agy.as_str()),
        role: ctx.role.map(|role| role.id.as_str()),
        machine: Some(ctx.machine.as_str()),
    };

    let mut always_on_tokens = 0usize;

    if let Some(root_file) = plan_root_rules(
        Harness::Agy,
        &md_store.rules,
        &cond_ctx,
        root.join("AGENTS.md"),
        |rule| selects_rule(ctx, Harness::Agy, rule),
    )? {
        enforce_agy_rule_limit(&root_file.sources.join(", "), &root_file)?;
        always_on_tokens += root_file.approx_tokens.unwrap_or(0);
        plan.files.push(root_file);
    }

    let rules_dir = root.join("rules");
    for rule in &md_store.rules {
        if rule.is_root || !selects_rule(ctx, Harness::Agy, rule) {
            continue;
        }

        let body = evaluate_body(&rule.store_path, &rule.doc.body, &cond_ctx)?;
        let native_fm = rule_native_frontmatter(
            &rule.doc.frontmatter,
            rule.paths.as_deref(),
            rule.description.as_deref(),
            rule.native_stem(),
            &body,
        );
        let is_always_on = !matches!(rule.paths.as_deref(), Some(globs) if !globs.is_empty());

        let planned = render_with_frontmatter(
            Harness::Agy,
            &rule.store_path,
            rules_dir.join(rule.native_file_name()),
            vec![rule.store_path.clone()],
            &native_fm,
            &body,
        )?;
        enforce_agy_rule_limit(&rule.store_path, &planned)?;
        if is_always_on {
            always_on_tokens += planned.approx_tokens.unwrap_or(0);
        }
        plan.files.push(planned);
    }

    if always_on_tokens >= AGY_ALWAYS_ON_WARN_THRESHOLD {
        plan.warnings.push(GenerationWarning::AgyAlwaysOnBudget {
            tokens: always_on_tokens,
            warn_threshold: AGY_ALWAYS_ON_WARN_THRESHOLD,
            budget: AGY_ALWAYS_ON_TOKEN_BUDGET,
        });
    }

    plan.files.extend(plan_skills(
        Harness::Agy,
        &md_store.skills,
        &cond_ctx,
        &root.join("skills"),
        |skill| selects_skill(ctx, Harness::Agy, skill) && skill.agy_generate_included(),
    )?);

    // Phase 1 `agy` skips Store `commands/`, `agents/`, and global `policies/` without error.

    plan_mcp(ctx, plan, allow)?;
    plan_hooks(ctx, plan, allow)?;
    plan_config_json(ctx, plan);

    Ok(())
}

fn plan_mcp(
    ctx: &GenerationContext<'_>,
    plan: &mut GenerationPlan,
    allow: &mut CommandFilter<'_>,
) -> Result<(), HarnessGenerationError> {
    let mut servers = Map::new();
    let mut sources = Vec::new();
    let mut any_substituted = false;
    let mut failed_servers = BTreeMap::new();

    for server in &ctx.store.structured.mcp_servers {
        if !selects_mcp(ctx, Harness::Agy, server) {
            continue;
        }
        if matches!(server.config, McpServerConfig::Sse { .. }) {
            plan.warnings
                .push(GenerationWarning::AgyUnsupportedMcpTransport {
                    store_path: server.store_path.clone(),
                    server_name: server.name.clone(),
                    transport: McpTransport::Sse,
                });
            continue;
        }

        match expand_mcp_entry(server, ctx.secrets, ExpansionMode::Substitute, Harness::Agy) {
            Ok((expanded, sub)) => {
                let rendered = mcp_to_json(expanded, McpJsonFormat::WithoutRemoteTransportType);
                if !allow(PlannedCommand {
                    harness: Harness::Agy,
                    store_path: &server.store_path,
                    name: &server.name,
                    hook: None,
                    claude_setting: false,
                    script_hash: None,
                    value: &mcp_approval_template(&server.config),
                }) {
                    failed_servers.insert(server.name.clone(), server.store_path.clone());
                    continue;
                }
                any_substituted |= sub;
                servers.insert(server.name.clone(), rendered);
                sources.push(server.store_path.clone());
            }
            Err(err) => {
                failed_servers.insert(server.name.clone(), server.store_path.clone());
                plan.entry_errors.push(err);
            }
        }
    }

    let target = mcp_config_path(ctx.home_dir);
    if !servers.is_empty() {
        let mut root_obj = Map::new();
        root_obj.insert("mcpServers".to_owned(), Value::Object(servers));
        let contents = serialize_json_pretty(&target, &Value::Object(root_obj))?;
        plan.files.push(PlannedFile {
            target_path: target.clone(),
            harness: Harness::Agy,
            sources,
            contents,
            approx_tokens: None,
            permissions: if any_substituted {
                FilePermissions::UserOnly
            } else {
                FilePermissions::Default
            },
        });
    } else if !failed_servers.is_empty() {
        plan.errored_targets.insert(target.clone());
    }

    if !failed_servers.is_empty() {
        plan.standalone_json_carryovers
            .push(StandaloneJsonCarryover {
                target_path: target,
                harness: Harness::Agy,
                container_key: Some("mcpServers".to_owned()),
                failed_entries: failed_servers,
            });
    }

    Ok(())
}

fn plan_hooks(
    ctx: &GenerationContext<'_>,
    plan: &mut GenerationPlan,
    allow: &mut CommandFilter<'_>,
) -> Result<(), HarnessGenerationError> {
    let mut hooks_root = Map::new();
    let mut sources = Vec::new();
    let mut any_substituted = false;
    let mut failed_hooks = BTreeMap::new();

    for hook in &ctx.store.structured.hooks {
        if !selects_hook(ctx, Harness::Agy, hook) {
            continue;
        }
        if is_legacy_sync_hook(hook) {
            plan.warnings
                .push(GenerationWarning::SkippedLegacySyncHook {
                    store_path: hook.store_path.clone(),
                });
            continue;
        }
        let mut missing = Vec::new();
        let mut hook_sub = false;
        let Some(agy_matcher) = translate_agy_matcher(
            hook.event,
            hook.matcher.as_ref(),
            ctx.secrets,
            &mut missing,
            &mut hook_sub,
        ) else {
            if hook
                .routing
                .explicitly_includes_harness(Harness::Agy.as_str())
            {
                plan.warnings
                    .push(GenerationWarning::AgyUnsupportedHookTool {
                        store_path: hook.store_path.clone(),
                        hook_name: hook.name.clone(),
                        tool: HookTool::Subagent,
                    });
            }
            continue;
        };

        let expanded_res =
            expand_hook_command(hook, Harness::Agy, ctx, plan, &mut missing, &mut hook_sub)?;

        if record_missing_hook_vars(plan, &mut failed_hooks, Harness::Agy, hook, missing) {
            continue;
        }

        push_inline_hook_warnings(
            &mut plan.warnings,
            Harness::Agy,
            hook,
            expanded_res.inline_substituted_vars,
        );

        if !allow(PlannedCommand {
            harness: Harness::Agy,
            store_path: &hook.store_path,
            name: &hook.name,
            hook: Some(("", None)),
            claude_setting: false,
            script_hash: expanded_res.script_hash.as_deref(),
            value: &agy_hook_handler(expanded_res.template, ctx.platform, hook.timeout),
        }) {
            failed_hooks.insert(hook.name.clone(), hook.store_path.clone());
            continue;
        }
        retain_approved_script(plan, expanded_res.script_hash.as_deref());
        let value = agy_hook_handler(expanded_res.command, ctx.platform, hook.timeout);
        any_substituted |= hook_sub;
        sources.push(hook.store_path.clone());

        let mut hook_spec = Map::new();
        match hook.event {
            HookEvent::SessionStart => {
                hook_spec.insert("SessionStart".to_owned(), Value::Array(vec![value]));
            }
            HookEvent::SessionEnd => {
                hook_spec.insert("Stop".to_owned(), Value::Array(vec![value]));
            }
            HookEvent::PreToolUse => {
                hook_spec.insert(
                    "PreToolUse".to_owned(),
                    Value::Array(vec![grouped_agy_hook(agy_matcher, value)]),
                );
            }
            HookEvent::PostToolUse => {
                hook_spec.insert(
                    "PostToolUse".to_owned(),
                    Value::Array(vec![grouped_agy_hook(agy_matcher, value)]),
                );
            }
        }

        hooks_root.insert(hook.name.clone(), Value::Object(hook_spec));
    }

    let target = hooks_path(ctx.home_dir);
    if !hooks_root.is_empty() {
        let contents = serialize_json_pretty(&target, &Value::Object(hooks_root))?;
        plan.files.push(PlannedFile {
            target_path: target.clone(),
            harness: Harness::Agy,
            sources,
            contents,
            approx_tokens: None,
            permissions: if any_substituted {
                FilePermissions::UserOnly
            } else {
                FilePermissions::Default
            },
        });
    } else if !failed_hooks.is_empty() {
        plan.errored_targets.insert(target.clone());
    }

    if !failed_hooks.is_empty() {
        plan.standalone_json_carryovers
            .push(StandaloneJsonCarryover {
                target_path: target,
                harness: Harness::Agy,
                container_key: None,
                failed_entries: failed_hooks,
            });
    }

    Ok(())
}

fn grouped_agy_hook(matcher: String, handler: Value) -> Value {
    let mut group = Map::new();
    group.insert("matcher".to_owned(), Value::String(matcher));
    group.insert("hooks".to_owned(), Value::Array(vec![handler]));
    Value::Object(group)
}

fn agy_hook_handler(
    command: ExpandedHookCommand,
    platform: TargetPlatform,
    timeout: Option<u64>,
) -> Value {
    let command = match command {
        ExpandedHookCommand::Inline(cmd) if platform == TargetPlatform::Windows => {
            wrap_powershell_encoded_command(&cmd)
        }
        ExpandedHookCommand::Inline(cmd) => cmd,
        ExpandedHookCommand::Script { command, args } => {
            let mut tokens = Vec::with_capacity(1 + args.len());
            tokens.push(command);
            tokens.extend(args);
            if platform == TargetPlatform::Windows {
                wrap_powershell_encoded_command(&render_powershell_call(&tokens))
            } else {
                render_posix_shell_call(&tokens)
            }
        }
    };
    let mut handler = Map::new();
    handler.insert("type".to_owned(), Value::String("command".to_owned()));
    handler.insert("command".to_owned(), Value::String(command));
    if let Some(timeout) = timeout {
        handler.insert("timeout".to_owned(), Value::from(timeout));
    }
    Value::Object(handler)
}

fn translate_agy_matcher(
    event: HookEvent,
    matcher: Option<&HookMatcher>,
    secrets: &SecretMap,
    missing: &mut Vec<String>,
    substituted: &mut bool,
) -> Option<String> {
    if matches!(event, HookEvent::SessionStart | HookEvent::SessionEnd) {
        return match matcher {
            Some(HookMatcher::Tool(HookTool::Subagent)) => None,
            _ => Some(String::new()),
        };
    }
    match matcher {
        None => Some("*".to_owned()),
        Some(HookMatcher::Tool(tool)) => match tool {
            HookTool::Shell => Some("run_command".to_owned()),
            HookTool::Edit => {
                Some("write_to_file|replace_file_content|multi_replace_file_content".to_owned())
            }
            HookTool::Subagent => None,
        },
        Some(HookMatcher::Raw(raw)) => Some(
            expand_raw_matcher(raw, secrets, missing, substituted)
                .unwrap_or_else(|| "*".to_owned()),
        ),
    }
}

fn plan_config_json(ctx: &GenerationContext<'_>, plan: &mut GenerationPlan) {
    let Some(settings) = &ctx.store.structured.settings else {
        return;
    };
    let resolved = settings.resolve_for_machine(ctx.machine);
    if resolved.agy.is_empty() {
        return;
    }

    let target = config_path(ctx.home_dir);
    let mut sections = BTreeMap::new();
    let mut errored_keys = BTreeSet::new();
    let mut any_substituted = false;
    let mut carryover = PatchCarryover {
        errored_section_requires_user_only: true,
        ..PatchCarryover::default()
    };

    for (key, val) in resolved.agy {
        match expand_json_value(&val, ctx.secrets, ExpansionMode::Substitute) {
            Ok((expanded, sub)) => {
                any_substituted |= sub;
                sections.insert(key, expanded);
            }
            Err(source) => {
                plan.entry_errors.push(EntryGenerationError {
                    harness: Harness::Agy,
                    store_path: "settings.toml".to_owned(),
                    entry: format!("agy.{key}"),
                    source,
                });
                carryover
                    .errored_section_sources
                    .insert(key.clone(), vec!["settings.toml".to_owned()]);
                errored_keys.insert(key);
            }
        }
    }

    if !errored_keys.is_empty() {
        plan.errored_json_sections
            .insert(target.clone(), errored_keys);
    }

    if !sections.is_empty() {
        plan.json_patches.push(PlannedJsonPatch {
            target_path: target,
            harness: Harness::Agy,
            sources: vec!["settings.toml".to_owned()],
            sections,
            permissions: if any_substituted {
                FilePermissions::UserOnly
            } else {
                FilePermissions::Default
            },
            carryover,
        });
    }
}

fn enforce_agy_rule_limit(
    store_path: &str,
    planned: &PlannedFile,
) -> Result<(), HarnessGenerationError> {
    if planned.contents.len() > AGY_RULE_MAX_BYTES {
        return Err(HarnessGenerationError::AgyRuleTooLarge {
            store_path: store_path.to_owned(),
            target_path: planned.target_path.clone(),
            bytes: planned.contents.len(),
            max_bytes: AGY_RULE_MAX_BYTES,
        });
    }
    Ok(())
}

pub(crate) fn rule_native_frontmatter(
    frontmatter: &Frontmatter,
    paths: Option<&[String]>,
    description: Option<&str>,
    rule_name: &str,
    body: &str,
) -> Frontmatter {
    let base_fm = frontmatter.without_keys(&[
        "harnesses",
        "roles",
        "machines",
        "root",
        "paths",
        "trigger",
        "native_name",
    ]);

    match paths {
        Some(globs) if !globs.is_empty() => {
            let description = description
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map_or_else(
                    || synthesize_model_decision_description(rule_name, body, globs),
                    str::to_owned,
                );
            base_fm
                .without_keys(&["description"])
                .with_prepended_strings(&[
                    ("trigger", "model_decision"),
                    ("description", &description),
                ])
        }
        _ => base_fm.with_prepended_strings(&[("trigger", "always_on")]),
    }
}

fn synthesize_model_decision_description(rule_name: &str, body: &str, globs: &[String]) -> String {
    let heading = extract_first_h1(body).unwrap_or_else(|| rule_name.to_owned());
    let clean_heading = heading.trim().trim_end_matches('.');
    format!(
        "{clean_heading}. Read this rule before you read or edit files that match {}",
        globs.join(", ")
    )
}
