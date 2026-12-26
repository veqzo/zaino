//! Pure native Agent config planning for `agy` (`~/.gemini/config`).

mod failures;
mod usage;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use zaino_config::{
    ConditionContext, ExpansionMode, Frontmatter, HookEvent, HookMatcher, HookTool,
    McpServerConfig, McpTransport, PolicyMode, SecretMap, expand_json_value, extract_first_h1,
};

use crate::hooks::{
    ExpandedHookCommand, expand_hook_command, expand_raw_matcher, is_legacy_sync_hook,
    push_inline_hook_warnings, record_missing_hook_vars, render_posix_shell_call,
    render_powershell_call, retain_approved_script, wrap_powershell_encoded_command,
};
use crate::markdown::{evaluate_body, plan_root_rules, plan_skills, render_with_frontmatter};
use crate::mcp::{McpJsonFormat, expand_mcp_entry, mcp_approval_template, mcp_to_json};
use crate::plan::{
    CommandFilter, CommandKind, PlannedCommand, selects_hook, selects_mcp, selects_rule,
    selects_skill, serialize_json_pretty,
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

const LEGACY_EDIT_MATCHER: &str = "write_to_file|replace_file_content|multi_replace_file_content";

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
    plan_at(ctx, &root_dir(ctx.home_dir), false, plan, allow)
}

fn plan_at(
    ctx: &GenerationContext<'_>,
    root: &Path,
    session: bool,
    plan: &mut GenerationPlan,
    allow: &mut CommandFilter<'_>,
) -> Result<(), HarnessGenerationError> {
    let md_store = &ctx.store.markdown;
    let cond_ctx = ConditionContext {
        harness: Some(Harness::Agy.as_str()),
        role: ctx.role.map(|role| role.id.as_str()),
        machine: Some(ctx.machine.as_str()),
    };

    let mut always_on_tokens = 0usize;

    let root_target = root.join(ROOT_INSTRUCTION_NAME);
    let mut root_file = plan_root_rules(
        Harness::Agy,
        &md_store.rules,
        &cond_ctx,
        root_target.clone(),
        |rule| selects_rule(ctx, Harness::Agy, rule),
    )?;
    if let Some(role) = ctx.role.filter(|_| session)
        && let Some(instructions) = &role.instructions
    {
        let body = evaluate_body(&role.store_path, instructions, &cond_ctx)?;
        if !body.trim().is_empty() {
            let file = root_file.get_or_insert_with(|| PlannedFile {
                target_path: root_target,
                harness: Harness::Agy,
                sources: Vec::new(),
                contents: Vec::new(),
                approx_tokens: None,
                permissions: FilePermissions::Default,
            });
            if !file.contents.is_empty() {
                file.contents.push(b'\n');
            }
            file.contents.extend_from_slice(body.trim_end().as_bytes());
            file.contents.push(b'\n');
            file.sources.push(role.store_path.clone());
            file.approx_tokens =
                Some(file.approx_tokens.unwrap_or_default() + zaino_config::estimate_tokens(&body));
        }
    }
    if let Some(root_file) = root_file {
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
        plan.warnings.push(GenerationWarning::AlwaysOnBudget {
            harness: Harness::Agy,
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
        |skill| selects_skill(ctx, Harness::Agy, skill) && Harness::Agy.supports_skill(skill),
    )?);

    // Phase 1 `agy` skips Store `commands/`, `agents/`, and global `policies/` without error.

    plan_mcp(ctx, root, plan, allow)?;
    plan_hooks(ctx, root, session, plan, allow)?;
    plan_config_json(ctx, root, plan);

    Ok(())
}

fn supports_mcp(config: &McpServerConfig) -> bool {
    !matches!(config, McpServerConfig::Sse { .. })
}

fn plan_mcp(
    ctx: &GenerationContext<'_>,
    root: &Path,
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
        if !supports_mcp(&server.config) {
            plan.warnings
                .push(GenerationWarning::UnsupportedMcpTransport {
                    harness: Harness::Agy,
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
                    kind: CommandKind::McpServer,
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

    let target = root.join("mcp_config.json");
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
    root: &Path,
    session: bool,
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
            session,
            ctx.secrets,
            &mut missing,
            &mut hook_sub,
        ) else {
            if hook
                .routing
                .explicitly_includes_harness(Harness::Agy.as_str())
            {
                plan.warnings.push(GenerationWarning::UnsupportedHookTool {
                    harness: Harness::Agy,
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

        let event_name = agy_hook_event_name(hook.event);
        let approval_matcher = match (&hook.matcher, hook.event) {
            (_, HookEvent::SessionStart | HookEvent::SessionEnd) => None,
            // The Session matcher adds only the ACP names of the same edit tools,
            // so one approval covers both generate and agy Sessions.
            (Some(HookMatcher::Tool(tool)), HookEvent::PreToolUse | HookEvent::PostToolUse) => {
                hook_matcher(*tool)
            }
            (Some(HookMatcher::Raw(raw)), HookEvent::PreToolUse | HookEvent::PostToolUse)
                if !raw.is_empty() =>
            {
                Some(raw.as_str())
            }
            _ => Some(agy_matcher.as_str()),
        };

        if !allow(PlannedCommand {
            harness: Harness::Agy,
            store_path: &hook.store_path,
            name: &hook.name,
            kind: CommandKind::Hook {
                event: event_name,
                matcher: approval_matcher,
                script_hash: expanded_res.script_hash.as_deref(),
            },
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

    let target = root.join("hooks.json");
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

fn agy_hook_event_name(event: HookEvent) -> &'static str {
    match event {
        HookEvent::SessionStart => "SessionStart",
        HookEvent::SessionEnd => "Stop",
        HookEvent::PreToolUse => "PreToolUse",
        HookEvent::PostToolUse => "PostToolUse",
    }
}

fn translate_agy_matcher(
    event: HookEvent,
    matcher: Option<&HookMatcher>,
    session: bool,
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
        // The Session matcher also covers the current ACP file tools.
        Some(HookMatcher::Tool(HookTool::Edit)) if session => {
            Some(format!("{LEGACY_EDIT_MATCHER}|write_file|edit_file"))
        }
        Some(HookMatcher::Tool(tool)) => hook_matcher(*tool).map(str::to_owned),
        Some(HookMatcher::Raw(raw)) => Some(
            expand_raw_matcher(raw, secrets, missing, substituted)
                .unwrap_or_else(|| "*".to_owned()),
        ),
    }
}

fn plan_config_json(ctx: &GenerationContext<'_>, root: &Path, plan: &mut GenerationPlan) {
    let Some(settings) = &ctx.store.structured.settings else {
        return;
    };
    let mut resolved = settings.resolve_for_machine(ctx.machine);
    let Some(section) = resolved.harnesses.remove(Harness::Agy.as_str()) else {
        return;
    };
    if section.is_empty() {
        return;
    }

    let target = root.join("config.json");
    let mut sections = BTreeMap::new();
    let mut errored_keys = BTreeSet::new();
    let mut any_substituted = false;
    let mut carryover = PatchCarryover {
        errored_section_requires_user_only: true,
        ..PatchCarryover::default()
    };

    for (key, val) in section {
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
        return Err(HarnessGenerationError::RuleTooLarge {
            harness: Harness::Agy,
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

pub(crate) fn acp_launch_spec() -> crate::AcpLaunchSpec {
    crate::AcpLaunchSpec {
        program: PathBuf::from("agy"),
        args: vec!["acp".to_owned()],
        env: BTreeMap::new(),
        remove_env: Vec::new(),
    }
}

/// Maps agy's `update_steps` tool call to the same main ACP plan update as Claude Code.
///
/// The closed agent names `update_steps` and sends a full checklist in `rawInput.steps`.
/// Unknown shapes stay unchanged so the shared Session path reports no plan and the
/// Client falls back to the Session state.
fn normalize_acp_update(update: &mut Value) {
    if !matches!(
        update["sessionUpdate"].as_str(),
        Some("tool_call" | "tool_call_update")
    ) || update["name"].as_str() != Some("update_steps")
    {
        return;
    }
    let Some(steps) = update["rawInput"]["steps"].as_array() else {
        return;
    };
    let Some(entries) = steps.iter().map(normalize_step).collect::<Option<Vec<_>>>() else {
        return;
    };
    *update = serde_json::json!({
        "sessionUpdate": "plan_update",
        "plan": {
            "type": "items",
            "planId": "plan",
            "entries": entries
        }
    });
}

fn normalize_step(step: &Value) -> Option<Value> {
    let content = step["title"].as_str()?;
    let status = match step["status"].as_str()? {
        "pending" => "pending",
        "in_progress" => "in_progress",
        "done" => "completed",
        _ => return None,
    };
    Some(serde_json::json!({
        "content": content,
        "priority": "medium",
        "status": status
    }))
}

fn session_launch(
    input: &crate::SessionInputs<'_>,
    login: &crate::ResolvedLogin<'_>,
) -> Result<crate::SessionPlan, crate::SessionConfigError> {
    let dir = input.root;
    let path = dir.to_str().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Session path must be UTF-8",
        )
    })?;
    let mut launch = acp_launch_spec();
    launch
        .args
        .extend(["--gemini-dir".to_owned(), path.to_owned()]);
    Ok(crate::SessionPlan::private(
        dir,
        login,
        launch,
        Value::Null,
        crate::JsonMcp {
            servers: "mcpServers",
            mcp_path: "config/mcp_config.json",
            http_server: |url, auth| serde_json::json!({"url":url,"headers":{"Authorization":auth}}),
        },
    ))
}

fn session_login_file(home: &Path) -> Option<PathBuf> {
    cfg!(target_os = "linux").then(|| home.join(".gemini").join(SESSION_LOGIN_FILE))
}

const SESSION_LOGIN_FILE: &str = "antigravity-cli/antigravity-oauth-token";

/// Linux uses a file login. Windows and macOS use the native keyring, which all
/// Session dirs share, so they need no link.
///
/// agy 1.6.1 saves a refreshed login by replacing the file path, not by writing
/// through it (#172). The Daemon relays that private copy back to the shared file.
fn session_credential_links(home: &Path, dir: &Path) -> Vec<crate::CredentialLink> {
    session_login_file(home)
        .map(|source| crate::CredentialLink {
            source,
            destination: dir.join(SESSION_LOGIN_FILE),
            accepts: is_login_document,
        })
        .into_iter()
        .collect()
}

/// agy stores its file login as one JSON object.
fn is_login_document(bytes: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Map<String, Value>>(bytes).is_ok()
}

fn session_plan(
    ctx: &GenerationContext<'_>,
    dir: &Path,
    allow: &mut CommandFilter<'_>,
) -> Result<crate::SessionConfigFiles, crate::SessionConfigError> {
    let mut generation = GenerationPlan::default();
    let mut pending = BTreeSet::new();
    plan_at(
        ctx,
        &dir.join("config"),
        true,
        &mut generation,
        &mut |command| {
            let path =
                crate::visible_approval_spaces(&command.store_path.escape_debug().to_string());
            if allow(command) {
                true
            } else {
                pending.insert(path);
                false
            }
        },
    )?;
    if !pending.is_empty() {
        return Err(crate::SessionConfigError::Unapproved(
            pending.into_iter().collect::<Vec<_>>().join(", "),
        ));
    }
    if let Some(error) = generation.entry_errors.into_iter().next() {
        return Err(error.into());
    }
    let mut files: Vec<_> = generation
        .files
        .into_iter()
        .map(|file| crate::SessionConfigFile {
            path: file.target_path,
            contents: file.contents,
        })
        .collect();
    let (settings, policy_file, policy_rules_unenforced) = session_settings(ctx)?;
    files.push(crate::SessionConfigFile {
        path: dir.join("antigravity-cli/settings.json"),
        contents: settings.to_string().into_bytes(),
    });
    for patch in generation.json_patches {
        let merged = crate::apply_json_patch(None, &patch, None, &BTreeSet::new())?;
        files.push(crate::SessionConfigFile {
            path: patch.target_path,
            contents: merged.bytes,
        });
    }

    Ok(crate::SessionConfigFiles {
        files,
        hook_scripts: generation.hook_scripts,
        applied_policies: policy_file.into_iter().collect(),
        policy_rules_unenforced,
    })
}

fn mcp_rule(rule: &str) -> Option<String> {
    if rule.contains("___") {
        return None;
    }
    let (server, tool) = rule.strip_prefix("mcp__")?.split_once("__")?;
    let literal = |name: &str| {
        !name.is_empty()
            && !name.contains("__")
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    };
    (literal(server) && (tool == "*" || literal(tool))).then(|| format!("mcp({server}/{tool})"))
}

fn restriction(rule: &str) -> Option<String> {
    if matches!(rule, "Bash" | "Bash(*)") {
        return Some("command(*)".to_owned());
    }
    if let Some(prefix) = rule
        .strip_prefix("Bash(")
        .and_then(|s| s.strip_suffix(" *)"))
    {
        // agy matches whole tokens. Never reinterpret shell syntax or character globs.
        if prefix.split(' ').all(|word| {
            !word.is_empty()
                && word
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        }) {
            return Some(format!("command({prefix})"));
        }
    }
    mcp_rule(rule)
}

fn session_permissions(policy: &zaino_config::ResolvedPolicy) -> Value {
    let deny: Vec<_> = policy.deny.iter().filter_map(|s| restriction(s)).collect();
    let ask: Vec<_> = policy.ask.iter().filter_map(|s| restriction(s)).collect();
    let mut permissions = serde_json::json!({});
    // A missing restriction could turn an overlapping grant into an approval.
    if deny.len() == policy.deny.len() && ask.len() == policy.ask.len() {
        let allow: Vec<_> = policy
            .allow
            .iter()
            .filter(|s| !s.contains('*'))
            .filter_map(|s| mcp_rule(s))
            .collect();
        if !allow.is_empty() {
            permissions["allow"] = Value::from(allow);
        }
    }
    if !ask.is_empty() {
        permissions["ask"] = Value::from(ask);
    }
    if !deny.is_empty() {
        permissions["deny"] = Value::from(deny);
    }
    permissions
}

fn session_settings(
    ctx: &GenerationContext<'_>,
) -> Result<(Value, Option<String>, bool), HarnessGenerationError> {
    let settings = ctx
        .store
        .structured
        .settings
        .as_ref()
        .map(|settings| settings.resolve_for_machine(ctx.machine));
    let (policy, store_path) = ctx
        .role
        .and_then(|role| {
            role.policy
                .as_deref()
                .map(|id| (id, role.store_path.as_str()))
        })
        .or_else(|| {
            settings
                .as_ref()
                .and_then(|settings| settings.default_policy.as_deref())
                .map(|id| (id, "settings.toml"))
        })
        .unwrap_or(("standard-dev", "settings.toml"));
    let policy = ctx.store.structured.resolve_policy(policy).ok_or_else(|| {
        HarnessGenerationError::UnknownDefaultPolicy {
            policy: policy.to_owned(),
            store_path: store_path.to_owned(),
        }
    })?;
    // The ACP subcommand does not accept the interactive CLI's --mode flag.
    let mode = match policy.mode {
        PolicyMode::Default => "",
        PolicyMode::AcceptEdits => "accept-edits",
        PolicyMode::Auto => "auto",
        PolicyMode::Plan => "plan",
    };
    let mut native = serde_json::json!({"agentMode":mode});
    // Session settings take precedence over config/config.json, even over native denies.
    if !settings
        .as_ref()
        .and_then(|s| s.harnesses.get(Harness::Agy.as_str()))
        .is_some_and(|section| section.contains_key("permissions"))
    {
        let permissions = session_permissions(&policy);
        if permissions.as_object().is_some_and(|p| !p.is_empty()) {
            native["permissions"] = permissions;
        }
    }
    // The planner cannot verify the executable version. ACP before 1.5.30 ignores these rules.
    let has_unenforced_rules =
        !policy.allow.is_empty() || !policy.ask.is_empty() || !policy.deny.is_empty();
    Ok((
        native,
        crate::plan::policy_file_name(&policy),
        has_unenforced_rules,
    ))
}

use crate::NativeTargetKind;
use crate::harness::Adapter;
use crate::import::{PathClassification, canonical_or_raw, single_md_filename, skill_rel_parts};
const ROOT_INSTRUCTION_NAME: &str = "AGENTS.md";
const ROOT_STORE_NAME: &str = "agents.md";

fn classify_relative(rel: &Path) -> Option<NativeTargetKind> {
    let mut comps = rel.components();
    let first = comps.next()?.as_os_str().to_str()?;
    match first {
        "AGENTS.md" if comps.next().is_none() => Some(NativeTargetKind::RootRule {
            store_name: ROOT_STORE_NAME,
        }),
        "mcp_config.json" if comps.next().is_none() => Some(NativeTargetKind::McpConfig),
        "hooks.json" if comps.next().is_none() => Some(NativeTargetKind::Hooks),
        "config.json" if comps.next().is_none() => Some(NativeTargetKind::Settings),
        "rules" => single_md_filename(comps).map(|file_name| NativeTargetKind::TopicRule {
            file_name,
            allows_alias: true,
        }),
        "skills" => skill_rel_parts(comps).map(|(skill_name, rel_path)| NativeTargetKind::Skill {
            skill_name,
            rel_path,
        }),
        _ => None,
    }
}

fn classify(home: &Path, _: &crate::NativeOverridePaths, path: &Path) -> PathClassification {
    path.strip_prefix(canonical_or_raw(&root_dir(home)))
        .map_or(PathClassification::OutsideRoot, |relative| {
            PathClassification::InsideRoot(classify_relative(relative))
        })
}

fn scan_files(home: &Path, _: &crate::NativeOverridePaths) -> Vec<PathBuf> {
    vec![
        root_dir(home).join(ROOT_INSTRUCTION_NAME),
        mcp_config_path(home),
        hooks_path(home),
        config_path(home),
    ]
}

fn scan_dirs(home: &Path, _: &crate::NativeOverridePaths) -> Vec<PathBuf> {
    let root = root_dir(home);
    vec![root.join("rules"), root.join("skills")]
}

fn partial_json_targets(home: &Path, _: &crate::NativeOverridePaths) -> Vec<PathBuf> {
    vec![config_path(home)]
}

fn native_rule_frontmatter(
    frontmatter: &Frontmatter,
    paths: Option<&[String]>,
    description: Option<&str>,
    name: &str,
    body: &str,
) -> Frontmatter {
    rule_native_frontmatter(frontmatter, paths, description, name, body)
}

fn hook_matcher(tool: HookTool) -> Option<&'static str> {
    match tool {
        HookTool::Shell => Some("run_command"),
        HookTool::Edit => Some(LEGACY_EDIT_MATCHER),
        HookTool::Subagent => None,
    }
}

pub(crate) const ADAPTER: Adapter = Adapter {
    rtk_processor: Some("antigravity"),
    plan,
    classify,
    scan_files,
    scan_dirs,
    partial_json_targets,
    mcp_section: "mcpServers",
    parse_mcp: crate::mcp::parse_json_servers,
    hook_section: None,
    parse_guards: crate::import::parse_json_guards,
    visit_guards: visit_native_guards,
    native_hooks,
    passthrough_targets: |_| Vec::new(),
    rule_frontmatter: native_rule_frontmatter,
    hook_matcher,
    usage_source: |_| crate::UsageSource::Command(usage::READER),
    usage_program: Some(usage::READER.program),
    default_login_mode: crate::LoginMode::Private,
    secret_env_vars: &[],
    account_reader: None,
    acp_input_limit: None,
    limit_signal: failures::limit_signal,
    auth_error_message: |_, _| None,
    turn_failure: failures::turn_failure,
    normalize_acp_update,
    cleanup_boundaries: |home, _| cleanup_boundaries(home),
    project_layout: crate::ProjectLayout::Repository {
        instructions: &["AGENTS.md", "GEMINI.md"],
        local_instructions: &["CLAUDE.md"],
        rules: &[".gemini/rules"],
        skills: &[".agents/skills"],
    },
    rule_is_on_demand: |frontmatter| {
        let trigger = frontmatter
            .get_string("trigger")
            .ok()
            .flatten()
            .unwrap_or_default();
        let has_paths = ["paths", "globs"].into_iter().any(|key| {
            frontmatter
                .get_string_or_list(key)
                .ok()
                .flatten()
                .is_some_and(|paths| !paths.is_empty())
        });
        trigger == "model_decision" || (trigger.is_empty() && has_paths)
    },
    import_policy_mode: None,
    import_hook_event: |event| {
        if event == "Stop" {
            Some(HookEvent::SessionEnd)
        } else {
            crate::import::standard_hook_event(event)
        }
    },
    root_instruction_name: ROOT_INSTRUCTION_NAME,
    import_layout,
    supports_mcp,
    native_skills: zaino_config::NativeSkills::ImplicitOnly,
    import_frontmatter: |frontmatter, is_root| {
        if is_root {
            frontmatter
        } else {
            frontmatter.without_keys(&["trigger"])
        }
    },
    carry_over_hooks: None,
    native_program: "agy",
    acp_launch_spec,
    session_login_requires_program: true,
    session_config: Some(crate::harness::SessionConfigSlot {
        login: |input| match input.mode {
            crate::LoginMode::Private => Ok(crate::LoginBinding::LinkedFiles(
                session_credential_links(input.home, input.root),
            )),
            crate::LoginMode::Shared => Err(crate::LoginError::Unsupported),
        },
        launch: session_launch,
        plan: session_plan,
        credential_links: session_credential_links,
    }),
};

fn import_layout(home: &Path, _: &crate::NativeOverridePaths) -> crate::import::ImportLayout {
    let root = root_dir(home);
    crate::import::ImportLayout {
        root_rule: root.join(ROOT_INSTRUCTION_NAME),
        root_store_name: ROOT_STORE_NAME,
        rules_dir: root.join("rules"),
        skills_dir: root.join("skills"),
        routed_markdown: Vec::new(),
        mcp_config: mcp_config_path(home),
        settings: (config_path(home), NativeTargetKind::Settings),
        hooks: Some(hooks_path(home)),
    }
}

pub(crate) fn decode_hook_preview(command: &str) -> Option<String> {
    use base64::Engine as _;

    let encoded =
        command.strip_prefix("powershell.exe -NoProfile -NonInteractive -EncodedCommand ")?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    let (chunks, remainder) = bytes.as_chunks::<2>();
    if !remainder.is_empty() {
        return None;
    }
    let units: Vec<_> = chunks.iter().copied().map(u16::from_le_bytes).collect();
    String::from_utf16(&units).ok()
}

pub(crate) fn visit_native_guards<'a>(
    kind: &NativeTargetKind,
    value: &'a Value,
    visit: &mut dyn FnMut(PlannedCommand<'a>),
) {
    if *kind != NativeTargetKind::Hooks {
        return;
    }
    for (name, spec) in crate::plan::json_entries(value) {
        for (event, groups) in crate::plan::json_entries(spec) {
            for group in groups.as_array().into_iter().flatten() {
                for handler in
                    std::iter::once(group).chain(group["hooks"].as_array().into_iter().flatten())
                {
                    visit(PlannedCommand {
                        harness: Harness::Agy,
                        store_path: "",
                        name,
                        kind: CommandKind::Hook {
                            event,
                            matcher: group["matcher"].as_str(),
                            script_hash: None,
                        },
                        value: handler,
                    });
                }
            }
        }
    }
}

fn native_hooks(section: &Value) -> Vec<crate::NativeHook<'_>> {
    let mut hooks = Vec::new();
    for (name, spec) in crate::plan::json_entries(section) {
        for (event, groups) in crate::plan::json_entries(spec) {
            let Some(entries) = groups.as_array() else {
                continue;
            };
            for (index, group) in entries.iter().enumerate() {
                if let Some(handlers) = group["hooks"].as_array() {
                    for (position, handler) in handlers.iter().enumerate() {
                        let suffix = if entries.len() == 1 && handlers.len() == 1 {
                            String::new()
                        } else {
                            format!("-{}-{}", index + 1, position + 1)
                        };
                        hooks.push(crate::NativeHook {
                            name: Some((name, suffix)),
                            event,
                            matcher: group["matcher"].as_str(),
                            handler,
                        });
                    }
                } else {
                    let suffix = if entries.len() == 1 {
                        String::new()
                    } else {
                        format!("-{}", index + 1)
                    };
                    hooks.push(crate::NativeHook {
                        name: Some((name, suffix)),
                        event,
                        matcher: None,
                        handler: group,
                    });
                }
            }
        }
    }
    hooks
}
