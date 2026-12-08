//! Pure native Agent config planning for `agy` (`~/.gemini/config`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use zaino_config::{
    ConditionContext, ExpansionMode, HookEvent, HookMatcher, HookTool, McpServerConfig,
    McpTransport, SecretError, SecretMap, expand_json_value, extract_first_h1,
    push_unique_var_names,
};

use crate::hooks::{
    ExpandedHookCommand, expand_hook_command, is_legacy_sync_hook, push_inline_hook_warnings,
    render_posix_shell_call, render_powershell_call, wrap_powershell_encoded_command,
};
use crate::markdown::{evaluate_body, plan_root_rules, plan_skills, render_with_frontmatter};
use crate::mcp::{ExpandedMcp, expand_collecting, expand_mcp_entry};
use crate::plan::serialize_json_pretty;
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

pub(crate) fn plan(ctx: &GenerationContext<'_>) -> Result<GenerationPlan, HarnessGenerationError> {
    let root = root_dir(ctx.home_dir);
    let md_store = &ctx.store.markdown;
    let cond_ctx = ConditionContext {
        harness: Some(Harness::Agy.as_str()),
        role: None,
        machine: Some(ctx.machine.as_str()),
    };

    let mut files = Vec::new();
    let mut always_on_tokens = 0usize;

    if let Some(root_file) = plan_root_rules(
        Harness::Agy,
        &md_store.rules,
        ctx.machine,
        &cond_ctx,
        root.join("AGENTS.md"),
    )? {
        enforce_agy_rule_limit(&root_file.sources.join(", "), &root_file)?;
        always_on_tokens += root_file.approx_tokens.unwrap_or(0);
        files.push(root_file);
    }

    let rules_dir = root.join("rules");
    for rule in &md_store.rules {
        if rule.is_root
            || !rule
                .doc
                .routing
                .matches_default_generate(Harness::Agy.as_str(), ctx.machine)
        {
            continue;
        }

        let body = evaluate_body(&rule.store_path, &rule.doc.body, &cond_ctx)?;
        let base_fm = rule.doc.frontmatter.without_keys(&[
            "harnesses",
            "roles",
            "machines",
            "root",
            "paths",
            "trigger",
        ]);

        let (native_fm, is_always_on) = match rule.paths.as_deref() {
            Some(globs) if !globs.is_empty() => {
                let description = rule
                    .description
                    .as_deref()
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                    .map_or_else(
                        || synthesize_model_decision_description(&rule.name, &body, globs),
                        str::to_owned,
                    );
                let fm = base_fm
                    .without_keys(&["description"])
                    .with_prepended_strings(&[
                        ("trigger", "model_decision"),
                        ("description", &description),
                    ]);
                (fm, false)
            }
            _ => (
                base_fm.with_prepended_strings(&[("trigger", "always_on")]),
                true,
            ),
        };

        let planned = render_with_frontmatter(
            Harness::Agy,
            &rule.store_path,
            rules_dir.join(&rule.file_name),
            vec![rule.store_path.clone()],
            &native_fm,
            &body,
        )?;
        enforce_agy_rule_limit(&rule.store_path, &planned)?;
        if is_always_on {
            always_on_tokens += planned.approx_tokens.unwrap_or(0);
        }
        files.push(planned);
    }

    let mut warnings = Vec::new();
    if always_on_tokens >= AGY_ALWAYS_ON_WARN_THRESHOLD {
        warnings.push(GenerationWarning::AgyAlwaysOnBudget {
            tokens: always_on_tokens,
            warn_threshold: AGY_ALWAYS_ON_WARN_THRESHOLD,
            budget: AGY_ALWAYS_ON_TOKEN_BUDGET,
        });
    }

    files.extend(plan_skills(
        Harness::Agy,
        &md_store.skills,
        &cond_ctx,
        &root.join("skills"),
        |skill| {
            skill
                .doc
                .routing
                .matches_default_generate(Harness::Agy.as_str(), ctx.machine)
                && (!skill.disable_model_invocation
                    || skill
                        .doc
                        .routing
                        .explicitly_includes_harness(Harness::Agy.as_str()))
        },
    )?);

    // Phase 1 `agy` skips Store `commands/`, `agents/`, and global `policies/` without error.

    let mut json_patches = Vec::new();
    let mut entry_errors = Vec::new();
    let mut errored_targets = BTreeSet::new();
    let mut errored_json_sections = BTreeMap::new();
    let mut standalone_json_carryovers = Vec::new();

    plan_mcp(
        ctx,
        &mut files,
        &mut warnings,
        &mut entry_errors,
        &mut errored_targets,
        &mut standalone_json_carryovers,
    )?;
    plan_hooks(
        ctx,
        &mut files,
        &mut warnings,
        &mut entry_errors,
        &mut errored_targets,
        &mut standalone_json_carryovers,
    )?;
    plan_config_json(
        ctx,
        &mut json_patches,
        &mut entry_errors,
        &mut errored_json_sections,
    );

    Ok(GenerationPlan {
        files,
        json_patches,
        warnings,
        entry_errors,
        errored_targets,
        errored_json_sections,
        standalone_json_carryovers,
    })
}

fn plan_mcp(
    ctx: &GenerationContext<'_>,
    files: &mut Vec<PlannedFile>,
    warnings: &mut Vec<GenerationWarning>,
    entry_errors: &mut Vec<EntryGenerationError>,
    errored_targets: &mut BTreeSet<PathBuf>,
    standalone_carryovers: &mut Vec<StandaloneJsonCarryover>,
) -> Result<(), HarnessGenerationError> {
    let mut servers = Map::new();
    let mut sources = Vec::new();
    let mut any_substituted = false;
    let mut failed_servers = BTreeMap::new();

    for server in &ctx.store.structured.mcp_servers {
        if !server.enabled
            || !server
                .routing
                .matches_default_generate(Harness::Agy.as_str(), ctx.machine)
        {
            continue;
        }
        if matches!(server.config, McpServerConfig::Sse { .. }) {
            warnings.push(GenerationWarning::AgyUnsupportedMcpTransport {
                store_path: server.store_path.clone(),
                server_name: server.name.clone(),
                transport: McpTransport::Sse,
            });
            continue;
        }

        match expand_mcp_entry(server, ctx.secrets, ExpansionMode::Substitute, Harness::Agy) {
            Ok((expanded, sub)) => {
                any_substituted |= sub;
                servers.insert(server.name.clone(), mcp_to_agy_json(expanded));
                sources.push(server.store_path.clone());
            }
            Err(err) => {
                failed_servers.insert(server.name.clone(), server.store_path.clone());
                entry_errors.push(err);
            }
        }
    }

    let target = mcp_config_path(ctx.home_dir);
    if !servers.is_empty() {
        let mut root_obj = Map::new();
        root_obj.insert("mcpServers".to_owned(), Value::Object(servers));
        let contents = serialize_json_pretty(&target, &Value::Object(root_obj))?;
        files.push(PlannedFile {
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
        errored_targets.insert(target.clone());
    }

    if !failed_servers.is_empty() {
        standalone_carryovers.push(StandaloneJsonCarryover {
            target_path: target,
            harness: Harness::Agy,
            container_key: Some("mcpServers".to_owned()),
            failed_entries: failed_servers,
        });
    }

    Ok(())
}

fn mcp_to_agy_json(expanded: ExpandedMcp) -> Value {
    let mut obj = Map::new();
    match expanded {
        ExpandedMcp::Stdio { command, args, env } => {
            obj.insert("command".to_owned(), Value::String(command));
            if !args.is_empty() {
                obj.insert(
                    "args".to_owned(),
                    Value::Array(args.into_iter().map(Value::String).collect()),
                );
            }
            if !env.is_empty() {
                let env_obj = env
                    .into_iter()
                    .map(|(k, v)| (k, Value::String(v)))
                    .collect();
                obj.insert("env".to_owned(), Value::Object(env_obj));
            }
        }
        ExpandedMcp::Http { url, headers } | ExpandedMcp::Sse { url, headers } => {
            obj.insert("url".to_owned(), Value::String(url));
            if !headers.is_empty() {
                let headers_obj = headers
                    .into_iter()
                    .map(|(k, v)| (k, Value::String(v)))
                    .collect();
                obj.insert("headers".to_owned(), Value::Object(headers_obj));
            }
        }
    }
    Value::Object(obj)
}

fn plan_hooks(
    ctx: &GenerationContext<'_>,
    files: &mut Vec<PlannedFile>,
    warnings: &mut Vec<GenerationWarning>,
    entry_errors: &mut Vec<EntryGenerationError>,
    errored_targets: &mut BTreeSet<PathBuf>,
    standalone_carryovers: &mut Vec<StandaloneJsonCarryover>,
) -> Result<(), HarnessGenerationError> {
    let mut hooks_root = Map::new();
    let mut sources = Vec::new();
    let mut any_substituted = false;
    let mut failed_hooks = BTreeMap::new();

    for hook in &ctx.store.structured.hooks {
        if !hook.enabled
            || !hook
                .routing
                .matches_default_generate(Harness::Agy.as_str(), ctx.machine)
        {
            continue;
        }
        if is_legacy_sync_hook(hook) {
            warnings.push(GenerationWarning::SkippedLegacySyncHook {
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
                warnings.push(GenerationWarning::AgyUnsupportedHookTool {
                    store_path: hook.store_path.clone(),
                    hook_name: hook.name.clone(),
                    tool: HookTool::Subagent,
                });
            }
            continue;
        };

        let expanded_res = match expand_hook_command(hook, Harness::Agy, ctx)? {
            Ok(res) => {
                hook_sub |= res.substituted;
                Some(res)
            }
            Err(entry_err) => {
                let SecretError::MissingVars { names } = entry_err.source;
                push_unique_var_names(&mut missing, names);
                None
            }
        };

        if !missing.is_empty() {
            failed_hooks.insert(hook.name.clone(), hook.store_path.clone());
            entry_errors.push(EntryGenerationError {
                harness: Harness::Agy,
                store_path: hook.store_path.clone(),
                entry: format!("hooks.{}", hook.name),
                source: SecretError::MissingVars { names: missing },
            });
            continue;
        }
        let Some(expanded_res) = expanded_res else {
            continue;
        };

        push_inline_hook_warnings(
            warnings,
            Harness::Agy,
            hook,
            expanded_res.inline_substituted_vars,
        );

        let command_text = match expanded_res.command {
            ExpandedHookCommand::Inline(cmd) => {
                if ctx.platform == TargetPlatform::Windows {
                    wrap_powershell_encoded_command(&cmd)
                } else {
                    cmd
                }
            }
            ExpandedHookCommand::Script { command, args } => {
                let mut tokens = Vec::with_capacity(1 + args.len());
                tokens.push(command);
                tokens.extend(args);
                if ctx.platform == TargetPlatform::Windows {
                    wrap_powershell_encoded_command(&render_powershell_call(&tokens))
                } else {
                    render_posix_shell_call(&tokens)
                }
            }
        };

        any_substituted |= hook_sub;
        sources.push(hook.store_path.clone());

        let mut handler = Map::new();
        handler.insert("type".to_owned(), Value::String("command".to_owned()));
        handler.insert("command".to_owned(), Value::String(command_text));
        if let Some(timeout) = hook.timeout {
            handler.insert("timeout".to_owned(), Value::from(timeout));
        }

        let mut hook_spec = Map::new();
        match hook.event {
            HookEvent::SessionStart => {
                hook_spec.insert(
                    "SessionStart".to_owned(),
                    Value::Array(vec![Value::Object(handler)]),
                );
            }
            HookEvent::SessionEnd => {
                hook_spec.insert(
                    "Stop".to_owned(),
                    Value::Array(vec![Value::Object(handler)]),
                );
            }
            HookEvent::PreToolUse => {
                hook_spec.insert(
                    "PreToolUse".to_owned(),
                    Value::Array(vec![grouped_agy_hook(agy_matcher, handler)]),
                );
            }
            HookEvent::PostToolUse => {
                hook_spec.insert(
                    "PostToolUse".to_owned(),
                    Value::Array(vec![grouped_agy_hook(agy_matcher, handler)]),
                );
            }
        }

        hooks_root.insert(hook.name.clone(), Value::Object(hook_spec));
    }

    let target = hooks_path(ctx.home_dir);
    if !hooks_root.is_empty() {
        let contents = serialize_json_pretty(&target, &Value::Object(hooks_root))?;
        files.push(PlannedFile {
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
        errored_targets.insert(target.clone());
    }

    if !failed_hooks.is_empty() {
        standalone_carryovers.push(StandaloneJsonCarryover {
            target_path: target,
            harness: Harness::Agy,
            container_key: None,
            failed_entries: failed_hooks,
        });
    }

    Ok(())
}

fn grouped_agy_hook(matcher: String, handler: Map<String, Value>) -> Value {
    let mut group = Map::new();
    group.insert("matcher".to_owned(), Value::String(matcher));
    group.insert(
        "hooks".to_owned(),
        Value::Array(vec![Value::Object(handler)]),
    );
    Value::Object(group)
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
        Some(HookMatcher::Raw(raw)) => {
            if raw.is_empty() {
                Some("*".to_owned())
            } else {
                let expanded = expand_collecting(
                    raw,
                    secrets,
                    ExpansionMode::Substitute,
                    missing,
                    substituted,
                );
                Some(if expanded.is_empty() {
                    "*".to_owned()
                } else {
                    expanded
                })
            }
        }
    }
}

fn plan_config_json(
    ctx: &GenerationContext<'_>,
    json_patches: &mut Vec<PlannedJsonPatch>,
    entry_errors: &mut Vec<EntryGenerationError>,
    errored_json_sections: &mut BTreeMap<PathBuf, BTreeSet<String>>,
) {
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
                entry_errors.push(EntryGenerationError {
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
        errored_json_sections.insert(target.clone(), errored_keys);
    }

    if !sections.is_empty() {
        json_patches.push(PlannedJsonPatch {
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

fn synthesize_model_decision_description(rule_name: &str, body: &str, globs: &[String]) -> String {
    let heading = extract_first_h1(body).unwrap_or_else(|| rule_name.to_owned());
    let clean_heading = heading.trim().trim_end_matches('.');
    format!(
        "{clean_heading}. Read this rule before you read or edit files that match {}",
        globs.join(", ")
    )
}
