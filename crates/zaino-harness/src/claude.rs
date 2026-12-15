//! Pure native Agent config planning for Claude Code (`~/.claude` and `~/.claude.json`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use zaino_config::{
    ConditionContext, ExpansionMode, HookEvent, HookMatcher, HookTool, ManifestSubEntry,
    PolicyMode, SecretError, SecretMap, canonical_json_hash, expand_json_value, sha256_hex,
};

use crate::hooks::{
    ExpandedHookCommand, expand_hook_command, expand_raw_matcher, is_legacy_sync_hook,
    push_inline_hook_warnings, record_missing_hook_vars,
};
use crate::json_merge::{JsonMergeError, hash_value};
use crate::markdown::{
    evaluate_body, plan_root_rules, plan_skills, render_with_frontmatter, rule_native_frontmatter,
};
use crate::mcp::{
    McpJsonFormat, collect_mcp_dotenv_only_vars, expand_collecting, expand_mcp_entry, mcp_to_json,
};
use crate::plan::{selects_hook, selects_mcp, selects_routing, selects_rule, selects_skill};
use crate::{
    EntryGenerationError, FilePermissions, GenerationContext, GenerationPlan, GenerationWarning,
    Harness, HarnessGenerationError, PatchCarryover, PlannedJsonPatch, SectionCarryover,
};

/// Environment variable overriding the native config directory.
pub const ENV_NATIVE_CONFIG_DIR: &str = "CLAUDE_CONFIG_DIR";

/// Resolved native filesystem paths for Claude Code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudePaths {
    /// Claude Code config root (`$CLAUDE_CONFIG_DIR` or `~/.claude`).
    pub root_dir: PathBuf,
    /// Claude Code user JSON config (`$CLAUDE_CONFIG_DIR/.claude.json` or `~/.claude.json`).
    pub mcp_config_path: PathBuf,
}

impl ClaudePaths {
    /// Builds Claude Code paths from an explicit config root and user JSON path.
    pub fn new(root_dir: impl Into<PathBuf>, mcp_config_path: impl Into<PathBuf>) -> Self {
        Self {
            root_dir: root_dir.into(),
            mcp_config_path: mcp_config_path.into(),
        }
    }

    /// Builds default Claude Code paths relative to `home_dir`.
    pub fn from_home(home_dir: &Path) -> Self {
        Self {
            root_dir: home_dir.join(".claude"),
            mcp_config_path: home_dir.join(".claude.json"),
        }
    }

    /// Builds both native paths under an explicit config directory.
    pub fn from_override(dir: &Path) -> Self {
        Self::new(dir, dir.join(".claude.json"))
    }

    /// Returns `<root_dir>/settings.json`.
    pub fn settings_path(&self) -> PathBuf {
        self.root_dir.join("settings.json")
    }
}

pub(crate) fn cleanup_boundaries(claude: &ClaudePaths) -> Vec<PathBuf> {
    let root = &claude.root_dir;
    vec![
        root.clone(),
        root.join("rules"),
        root.join("skills"),
        root.join("commands"),
        root.join("agents"),
    ]
}

pub(crate) fn plan(
    ctx: &GenerationContext<'_>,
    plan: &mut GenerationPlan,
) -> Result<(), HarnessGenerationError> {
    let root = &ctx.native_paths.root_dir;
    let md_store = &ctx.store.markdown;
    let cond_ctx = ConditionContext {
        harness: Some(Harness::Claude.as_str()),
        role: ctx.role.map(|role| role.id.as_str()),
        machine: Some(ctx.machine.as_str()),
    };

    if let Some(root_file) = plan_root_rules(
        Harness::Claude,
        &md_store.rules,
        &cond_ctx,
        root.join(ROOT_INSTRUCTION_NAME),
        |rule| selects_rule(ctx, Harness::Claude, rule),
    )? {
        plan.files.push(root_file);
    }

    let rules_dir = root.join("rules");
    for rule in &md_store.rules {
        if rule.is_root || !selects_rule(ctx, Harness::Claude, rule) {
            continue;
        }
        let body = evaluate_body(&rule.store_path, &rule.doc.body, &cond_ctx)?;
        let frontmatter = rule_native_frontmatter(
            Harness::Claude,
            &rule.doc.frontmatter,
            rule.paths.as_deref(),
            rule.description.as_deref(),
            rule.native_stem(),
            &body,
        );
        plan.files.push(render_with_frontmatter(
            Harness::Claude,
            &rule.store_path,
            rules_dir.join(rule.native_file_name()),
            vec![rule.store_path.clone()],
            &frontmatter,
            &body,
        )?);
    }

    plan.files.extend(plan_skills(
        Harness::Claude,
        &md_store.skills,
        &cond_ctx,
        &root.join("skills"),
        |skill| selects_skill(ctx, Harness::Claude, skill),
    )?);

    let commands_dir = root.join("commands");
    for command in &md_store.commands {
        if !selects_routing(ctx, Harness::Claude, &command.doc.routing) {
            continue;
        }
        let body = evaluate_body(&command.store_path, &command.doc.body, &cond_ctx)?;
        let frontmatter = command.doc.frontmatter.without_routing_keys();
        plan.files.push(render_with_frontmatter(
            Harness::Claude,
            &command.store_path,
            commands_dir.join(&command.file_name),
            vec![command.store_path.clone()],
            &frontmatter,
            &body,
        )?);
    }

    let agents_dir = root.join("agents");
    for agent in &md_store.agents {
        if !selects_routing(ctx, Harness::Claude, &agent.doc.routing) {
            continue;
        }
        let body = evaluate_body(&agent.store_path, &agent.doc.body, &cond_ctx)?;
        let frontmatter = agent.doc.frontmatter.without_routing_keys();
        plan.files.push(render_with_frontmatter(
            Harness::Claude,
            &agent.store_path,
            agents_dir.join(&agent.file_name),
            vec![agent.store_path.clone()],
            &frontmatter,
            &body,
        )?);
    }

    plan_mcp(ctx, plan);
    plan_settings_json(ctx, plan)?;

    Ok(())
}

fn plan_mcp(ctx: &GenerationContext<'_>, plan: &mut GenerationPlan) {
    let mut servers = Map::new();
    let mut sources = Vec::new();
    let mut failed_servers = BTreeMap::new();

    for server in &ctx.store.structured.mcp_servers {
        if !selects_mcp(ctx, Harness::Claude, server) {
            continue;
        }
        match expand_mcp_entry(
            server,
            ctx.secrets,
            ExpansionMode::PassThrough,
            Harness::Claude,
        ) {
            Ok((expanded, _)) => {
                for var_name in collect_mcp_dotenv_only_vars(server, ctx.secrets) {
                    plan.warnings.push(GenerationWarning::McpDotenvOnlyVar {
                        harness: Harness::Claude,
                        store_path: server.store_path.clone(),
                        server_name: server.name.clone(),
                        var_name,
                    });
                }
                servers.insert(
                    server.name.clone(),
                    mcp_to_json(expanded, McpJsonFormat::WithRemoteTransportType),
                );
                sources.push(server.store_path.clone());
            }
            Err(err) => {
                failed_servers.insert(server.name.clone(), server.store_path.clone());
                plan.entry_errors.push(err);
            }
        }
    }

    let target = ctx.native_paths.mcp_config_path.clone();
    if !servers.is_empty() || !failed_servers.is_empty() {
        let mut sections = BTreeMap::new();
        if !servers.is_empty() {
            sections.insert("mcpServers".to_owned(), Value::Object(servers));
        }
        let mut carryover = PatchCarryover::default();
        if !failed_servers.is_empty() {
            carryover.sections.insert(
                "mcpServers".to_owned(),
                SectionCarryover::MapKeys {
                    entries: failed_servers,
                    requires_user_only: false,
                },
            );
        }
        plan.json_patches.push(PlannedJsonPatch {
            target_path: target,
            harness: Harness::Claude,
            sources,
            sections,
            permissions: FilePermissions::Default,
            carryover,
        });
    }
}

struct ClaudeSettingsBuilder {
    target_path: PathBuf,
    sections: BTreeMap<String, Value>,
    sources: BTreeSet<String>,
    errored_keys: BTreeSet<String>,
    any_substituted: bool,
    carryover: PatchCarryover,
}

fn plan_settings_json(
    ctx: &GenerationContext<'_>,
    plan: &mut GenerationPlan,
) -> Result<(), HarnessGenerationError> {
    let target = ctx.native_paths.settings_path();
    let resolved_settings = ctx
        .store
        .structured
        .settings
        .as_ref()
        .map(|s| s.resolve_for_machine(ctx.machine));

    let mut settings = ClaudeSettingsBuilder {
        target_path: target,
        sections: BTreeMap::new(),
        sources: BTreeSet::new(),
        errored_keys: BTreeSet::new(),
        any_substituted: false,
        carryover: PatchCarryover {
            errored_section_requires_user_only: true,
            ..PatchCarryover::default()
        },
    };

    let policy_selection = ctx
        .role
        .and_then(|role| {
            role.policy
                .as_ref()
                .map(|policy| (policy, role.store_path.clone()))
        })
        .or_else(|| {
            resolved_settings
                .as_ref()
                .and_then(|s| s.default_policy.as_ref())
                .map(|policy| (policy, "settings.toml".to_owned()))
        });
    if let Some((policy_id, source_store_path)) = policy_selection {
        let policy = ctx
            .store
            .structured
            .resolve_policy(policy_id)
            .ok_or_else(|| HarnessGenerationError::UnknownDefaultPolicy {
                policy: policy_id.clone(),
                store_path: source_store_path.clone(),
            })?;
        let mut policy_sources = vec![source_store_path];
        if let Some(path) = &policy.store_path {
            policy_sources.push(path.clone());
        }
        match build_claude_permissions(&policy, ctx) {
            Ok((perm_val, sub)) => {
                settings.any_substituted |= sub;
                settings.sources.extend(policy_sources);
                settings.sections.insert("permissions".to_owned(), perm_val);
            }
            Err(err) => {
                plan.entry_errors.push(err);
                settings.errored_keys.insert("permissions".to_owned());
                settings
                    .carryover
                    .errored_section_sources
                    .insert("permissions".to_owned(), policy_sources);
            }
        }
    }

    plan_claude_hooks(ctx, &mut settings, plan)?;

    if let Some(resolved) = resolved_settings {
        for (key, val) in resolved.settings_with_guards {
            if key == "env" {
                if let Some(env_obj) = val.as_object() {
                    let mut valid_env = Map::new();
                    let mut failed_env = BTreeMap::new();
                    for (env_k, env_v) in env_obj {
                        match expand_json_value(env_v, ctx.secrets, ExpansionMode::Substitute) {
                            Ok((expanded, sub)) => {
                                settings.any_substituted |= sub;
                                valid_env.insert(env_k.clone(), expanded);
                            }
                            Err(source) => {
                                failed_env.insert(env_k.clone(), "settings.toml".to_owned());
                                plan.entry_errors.push(EntryGenerationError {
                                    harness: Harness::Claude,
                                    store_path: "settings.toml".to_owned(),
                                    entry: format!("claude.env.{env_k}"),
                                    source,
                                });
                            }
                        }
                    }
                    if !valid_env.is_empty() {
                        settings.sources.insert("settings.toml".to_owned());
                        settings
                            .sections
                            .insert("env".to_owned(), Value::Object(valid_env));
                    }
                    if !failed_env.is_empty() {
                        settings.carryover.sections.insert(
                            "env".to_owned(),
                            SectionCarryover::MapKeys {
                                entries: failed_env,
                                requires_user_only: true,
                            },
                        );
                    }
                }
            } else {
                match expand_json_value(&val, ctx.secrets, ExpansionMode::Substitute) {
                    Ok((expanded, sub)) => {
                        settings.any_substituted |= sub;
                        settings.sources.insert("settings.toml".to_owned());
                        settings.sections.insert(key, expanded);
                    }
                    Err(source) => {
                        plan.entry_errors.push(EntryGenerationError {
                            harness: Harness::Claude,
                            store_path: "settings.toml".to_owned(),
                            entry: format!("claude.{key}"),
                            source,
                        });
                        settings
                            .carryover
                            .errored_section_sources
                            .insert(key.clone(), vec!["settings.toml".to_owned()]);
                        settings.errored_keys.insert(key);
                    }
                }
            }
        }
    }

    if !settings.errored_keys.is_empty() {
        plan.errored_json_sections
            .entry(settings.target_path.clone())
            .or_default()
            .extend(settings.errored_keys);
    }

    if !settings.sections.is_empty() || !settings.carryover.sections.is_empty() {
        let permissions = if settings.any_substituted {
            FilePermissions::UserOnly
        } else {
            FilePermissions::Default
        };
        plan.json_patches.push(PlannedJsonPatch {
            target_path: settings.target_path,
            harness: Harness::Claude,
            sources: settings.sources.into_iter().collect(),
            sections: settings.sections,
            permissions,
            carryover: settings.carryover,
        });
    }

    Ok(())
}

fn build_claude_permissions(
    policy: &zaino_config::ResolvedPolicy,
    ctx: &GenerationContext<'_>,
) -> Result<(Value, bool), EntryGenerationError> {
    let mut missing = Vec::new();
    let mut substituted = false;

    let expand_list =
        |items: &[String], missing: &mut Vec<String>, substituted: &mut bool| -> Vec<Value> {
            items
                .iter()
                .map(|item| {
                    Value::String(expand_collecting(
                        item,
                        ctx.secrets,
                        ExpansionMode::Substitute,
                        missing,
                        substituted,
                    ))
                })
                .collect()
        };

    let allow = expand_list(&policy.allow, &mut missing, &mut substituted);
    let ask = expand_list(&policy.ask, &mut missing, &mut substituted);
    let deny = expand_list(&policy.deny, &mut missing, &mut substituted);

    if !missing.is_empty() {
        return Err(EntryGenerationError {
            harness: Harness::Claude,
            store_path: policy
                .store_path
                .clone()
                .unwrap_or_else(|| "settings.toml".to_owned()),
            entry: "permissions".to_owned(),
            source: SecretError::MissingVars { names: missing },
        });
    }

    let mut obj = Map::new();
    obj.insert(
        "defaultMode".to_owned(),
        Value::String(claude_policy_mode(policy.mode).to_owned()),
    );
    if !allow.is_empty() {
        obj.insert("allow".to_owned(), Value::Array(allow));
    }
    if !ask.is_empty() {
        obj.insert("ask".to_owned(), Value::Array(ask));
    }
    if !deny.is_empty() {
        obj.insert("deny".to_owned(), Value::Array(deny));
    }

    Ok((Value::Object(obj), substituted))
}

const fn claude_policy_mode(mode: PolicyMode) -> &'static str {
    match mode {
        PolicyMode::Default => "default",
        PolicyMode::AcceptEdits => "acceptEdits",
        PolicyMode::Auto => "auto",
        PolicyMode::Plan => "plan",
    }
}

struct ClaudeHookGroup {
    matcher: Option<String>,
    handlers: Vec<Value>,
}

fn plan_claude_hooks(
    ctx: &GenerationContext<'_>,
    settings: &mut ClaudeSettingsBuilder,
    plan: &mut GenerationPlan,
) -> Result<(), HarnessGenerationError> {
    let mut by_event: BTreeMap<HookEvent, Vec<ClaudeHookGroup>> = BTreeMap::new();
    let mut failed_hooks = BTreeMap::new();

    for hook in &ctx.store.structured.hooks {
        if !selects_hook(ctx, Harness::Claude, hook) {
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
        let matcher = translate_claude_matcher(
            hook.event,
            hook.matcher.as_ref(),
            ctx.secrets,
            &mut missing,
            &mut hook_sub,
        );

        let expanded_res =
            expand_hook_command(hook, Harness::Claude, ctx, &mut missing, &mut hook_sub)?;

        if record_missing_hook_vars(plan, &mut failed_hooks, Harness::Claude, hook, missing) {
            continue;
        }

        push_inline_hook_warnings(
            &mut plan.warnings,
            Harness::Claude,
            hook,
            expanded_res.inline_substituted_vars,
        );
        settings.any_substituted |= hook_sub;
        settings.sources.insert(hook.store_path.clone());

        let mut handler = Map::new();
        handler.insert("type".to_owned(), Value::String("command".to_owned()));
        match expanded_res.command {
            ExpandedHookCommand::Inline(cmd) => {
                handler.insert("command".to_owned(), Value::String(cmd));
            }
            ExpandedHookCommand::Script { command, args } => {
                handler.insert("command".to_owned(), Value::String(command));
                handler.insert(
                    "args".to_owned(),
                    Value::Array(args.into_iter().map(Value::String).collect()),
                );
            }
        }
        if let Some(timeout) = hook.timeout {
            handler.insert("timeout".to_owned(), Value::from(timeout));
        }

        let event_name = claude_hook_event_name(hook.event);
        let matcher_hash = matcher.as_deref().map(|m| sha256_hex(m.as_bytes()));
        let handler_val = Value::Object(handler);
        let handler_hash = canonical_json_hash(&handler_val).map_err(|source| {
            HarnessGenerationError::ManifestHash {
                target_path: settings.target_path.clone(),
                source,
            }
        })?;
        settings
            .carryover
            .owned_sub_entries
            .entry("hooks".to_owned())
            .or_default()
            .insert(
                hook.name.clone(),
                encode_hook_sub_entry(
                    event_name,
                    matcher_hash,
                    handler_hash,
                    hook.store_path.clone(),
                ),
            );

        let groups = by_event.entry(hook.event).or_default();
        if let Some(existing) = groups.iter_mut().find(|g| g.matcher == matcher) {
            existing.handlers.push(handler_val);
        } else {
            groups.push(ClaudeHookGroup {
                matcher,
                handlers: vec![handler_val],
            });
        }
    }

    if !by_event.is_empty() {
        let mut hooks_obj = Map::new();
        for (event, groups) in by_event {
            let event_name = claude_hook_event_name(event);
            let rendered_groups = groups
                .into_iter()
                .map(|g| {
                    let mut group = Map::new();
                    if let Some(m) = g.matcher {
                        group.insert("matcher".to_owned(), Value::String(m));
                    }
                    group.insert("hooks".to_owned(), Value::Array(g.handlers));
                    Value::Object(group)
                })
                .collect();
            hooks_obj.insert(event_name.to_owned(), Value::Array(rendered_groups));
        }
        settings
            .sections
            .insert("hooks".to_owned(), Value::Object(hooks_obj));
    }
    if !failed_hooks.is_empty() {
        settings.carryover.sections.insert(
            "hooks".to_owned(),
            SectionCarryover::HarnessSubEntries {
                entries: failed_hooks,
            },
        );
    }

    Ok(())
}

const fn claude_hook_event_name(event: HookEvent) -> &'static str {
    match event {
        HookEvent::SessionStart => "SessionStart",
        HookEvent::SessionEnd => "SessionEnd",
        HookEvent::PreToolUse => "PreToolUse",
        HookEvent::PostToolUse => "PostToolUse",
    }
}

fn translate_claude_matcher(
    event: HookEvent,
    matcher: Option<&HookMatcher>,
    secrets: &SecretMap,
    missing: &mut Vec<String>,
    substituted: &mut bool,
) -> Option<String> {
    if matches!(event, HookEvent::SessionStart | HookEvent::SessionEnd) {
        return None;
    }
    match matcher {
        None => None,
        Some(HookMatcher::Tool(tool)) => Some(hook_matcher(*tool).to_owned()),
        Some(HookMatcher::Raw(raw)) => expand_raw_matcher(raw, secrets, missing, substituted),
    }
}

fn encode_hook_sub_entry(
    event: &str,
    matcher_hash: Option<String>,
    content_hash: String,
    store_path: String,
) -> ManifestSubEntry {
    let mut locator = Vec::with_capacity(1 + usize::from(matcher_hash.is_some()));
    locator.push(event.to_owned());
    if let Some(hash) = matcher_hash {
        locator.push(hash);
    }
    ManifestSubEntry {
        locator,
        content_hash,
        store_path,
    }
}

pub(crate) fn carry_over_hooks(
    target_path: &Path,
    existing_root: &Map<String, Value>,
    previous_sub_entries: Option<&BTreeMap<String, ManifestSubEntry>>,
    entries: &BTreeMap<String, String>,
    resolved_sections: &mut BTreeMap<String, Value>,
    effective_sub_entries: &mut BTreeMap<String, BTreeMap<String, ManifestSubEntry>>,
    effective_sources: &mut BTreeSet<String>,
) -> Result<bool, JsonMergeError> {
    let Some(prev_hooks) = previous_sub_entries else {
        return Ok(false);
    };
    let Some(existing_hooks_obj) = existing_root.get("hooks").and_then(Value::as_object) else {
        return Ok(false);
    };
    let mut any_carried = false;
    for (hook_name, source_path) in entries {
        let Some(sub_entry) = prev_hooks.get(hook_name) else {
            continue;
        };
        let Some(event) = sub_entry.locator.first().map(String::as_str) else {
            continue;
        };
        let expected_matcher_hash = sub_entry.locator.get(1).map(String::as_str);
        let Some((matcher, handler)) = find_existing_claude_hook(
            target_path,
            existing_hooks_obj,
            event,
            expected_matcher_hash,
            &sub_entry.content_hash,
        )?
        else {
            continue;
        };
        let target_val = resolved_sections
            .entry("hooks".to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        let Value::Object(hooks_obj) = target_val else {
            return Err(JsonMergeError::MalformedSection {
                path: target_path.to_path_buf(),
                section: "hooks".to_owned(),
                expected: "object",
            });
        };
        insert_claude_hook(target_path, hooks_obj, event, matcher.as_deref(), handler)?;
        effective_sub_entries
            .entry("hooks".to_owned())
            .or_default()
            .insert(hook_name.clone(), sub_entry.clone());
        effective_sources.insert(source_path.clone());
        any_carried = true;
    }
    Ok(any_carried)
}

fn find_existing_claude_hook(
    path: &Path,
    existing_hooks: &Map<String, Value>,
    event: &str,
    expected_matcher_hash: Option<&str>,
    expected_handler_hash: &str,
) -> Result<Option<(Option<String>, Value)>, JsonMergeError> {
    let Some(groups) = existing_hooks.get(event).and_then(Value::as_array) else {
        return Ok(None);
    };
    for group in groups {
        let Some(group_obj) = group.as_object() else {
            continue;
        };
        let matcher = group_obj
            .get("matcher")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let matcher_hash = matcher.as_deref().map(|m| sha256_hex(m.as_bytes()));
        if matcher_hash.as_deref() != expected_matcher_hash {
            continue;
        }
        let Some(handlers) = group_obj.get("hooks").and_then(Value::as_array) else {
            continue;
        };
        for handler in handlers {
            if hash_value(path, handler)? == expected_handler_hash {
                return Ok(Some((matcher, handler.clone())));
            }
        }
    }
    Ok(None)
}

fn insert_claude_hook(
    path: &Path,
    hooks_obj: &mut Map<String, Value>,
    event: &str,
    matcher: Option<&str>,
    handler: Value,
) -> Result<(), JsonMergeError> {
    let groups_val = hooks_obj
        .entry(event.to_owned())
        .or_insert_with(|| Value::Array(Vec::new()));
    let Value::Array(groups) = groups_val else {
        return Err(JsonMergeError::MalformedSection {
            path: path.to_path_buf(),
            section: format!("hooks.{event}"),
            expected: "array",
        });
    };
    for group in groups.iter_mut() {
        let Some(group_obj) = group.as_object_mut() else {
            continue;
        };
        let existing_matcher = group_obj.get("matcher").and_then(Value::as_str);
        if existing_matcher == matcher
            && let Some(Value::Array(handlers)) = group_obj.get_mut("hooks")
        {
            handlers.push(handler);
            return Ok(());
        }
    }
    let mut new_group = Map::new();
    if let Some(m) = matcher {
        new_group.insert("matcher".to_owned(), Value::String(m.to_owned()));
    }
    new_group.insert("hooks".to_owned(), Value::Array(vec![handler]));
    groups.push(Value::Object(new_group));
    Ok(())
}

use crate::NativeTargetKind;
use crate::harness::{Adapter, Phase2Slots};
use crate::import::{PathClassification, canonical_or_raw, single_md_filename, skill_rel_parts};
const ROOT_INSTRUCTION_NAME: &str = "CLAUDE.md";
const ROOT_STORE_NAME: &str = "claude.md";

fn classify_relative(rel: &Path) -> Option<NativeTargetKind> {
    let mut comps = rel.components();
    let first = comps.next()?.as_os_str().to_str()?;
    match first {
        "CLAUDE.md" if comps.next().is_none() => Some(NativeTargetKind::RootRule {
            store_name: ROOT_STORE_NAME,
        }),
        "settings.json" if comps.next().is_none() => Some(NativeTargetKind::SettingsWithGuards),
        "rules" => single_md_filename(comps).map(|file_name| NativeTargetKind::TopicRule {
            file_name,
            allows_alias: false,
        }),
        "commands" => single_md_filename(comps).map(|file_name| NativeTargetKind::RoutedMarkdown {
            store_dir: "commands",
            file_name,
        }),
        "agents" => single_md_filename(comps).map(|file_name| NativeTargetKind::RoutedMarkdown {
            store_dir: "agents",
            file_name,
        }),
        "skills" => skill_rel_parts(comps).map(|(skill_name, rel_path)| NativeTargetKind::Skill {
            skill_name,
            rel_path,
        }),
        _ => None,
    }
}

fn classify(_: &Path, paths: &ClaudePaths, path: &Path) -> PathClassification {
    if path == canonical_or_raw(&paths.mcp_config_path) {
        return PathClassification::InsideRoot(Some(NativeTargetKind::SharedMcpConfig));
    }
    let root = canonical_or_raw(&paths.root_dir);
    path.strip_prefix(root)
        .map_or(PathClassification::OutsideRoot, |relative| {
            PathClassification::InsideRoot(classify_relative(relative))
        })
}

fn scan_files(_: &Path, paths: &ClaudePaths) -> Vec<PathBuf> {
    vec![
        paths.mcp_config_path.clone(),
        paths.root_dir.join(ROOT_INSTRUCTION_NAME),
        paths.settings_path(),
    ]
}

fn scan_dirs(_: &Path, paths: &ClaudePaths) -> Vec<PathBuf> {
    ["rules", "commands", "agents", "skills"]
        .map(|dir| paths.root_dir.join(dir))
        .to_vec()
}

fn partial_json_targets(_: &Path, paths: &ClaudePaths) -> Vec<PathBuf> {
    vec![paths.mcp_config_path.clone(), paths.settings_path()]
}

fn native_rule_frontmatter(
    frontmatter: &zaino_config::Frontmatter,
    _: Option<&[String]>,
    _: Option<&str>,
    _: &str,
    _: &str,
) -> zaino_config::Frontmatter {
    frontmatter.without_keys(&["harnesses", "roles", "machines", "root", "native_name"])
}

fn hook_matcher(tool: HookTool) -> &'static str {
    match tool {
        HookTool::Shell => "Bash|PowerShell",
        HookTool::Edit => "Edit|Write",
        HookTool::Subagent => "Agent|Task",
    }
}
/// Maps a native Claude `permissions.defaultMode` string to Zaino's [`PolicyMode`].
pub fn parse_claude_policy_mode(raw: &str) -> PolicyMode {
    match raw {
        "default" => PolicyMode::Default,
        "acceptEdits" => PolicyMode::AcceptEdits,
        "plan" => PolicyMode::Plan,
        _ => PolicyMode::Auto,
    }
}

pub(crate) const ADAPTER: Adapter = Adapter {
    plan,
    classify,
    scan_files,
    scan_dirs,
    partial_json_targets,
    rule_frontmatter: native_rule_frontmatter,
    hook_matcher: |tool| Some(hook_matcher(tool)),
    phase2: Phase2Slots::NOT_SUPPORTED_YET,
    cleanup_boundaries: |_, paths| cleanup_boundaries(paths),
    project_layout: crate::ProjectLayout::Ancestors(crate::AncestorProjectLayout {
        instructions: &["CLAUDE.md", "CLAUDE.local.md"],
        config_dir: ".claude",
        nested_instruction: "CLAUDE.md",
        settings: &["settings.json", "settings.local.json"],
        mcp_config: ".mcp.json",
        leak_reason: "Claude Code loads `~/.claude/` as a parent directory when running under `$HOME`.",
    }),
    rule_is_on_demand: |frontmatter| {
        frontmatter
            .get_string_or_list("paths")
            .ok()
            .flatten()
            .is_some_and(|paths| !paths.is_empty())
    },
    import_policy_mode: Some(parse_claude_policy_mode),
    import_hook_event: crate::import::standard_hook_event,
    root_instruction_name: ROOT_INSTRUCTION_NAME,
    import_layout,
    supports_mcp: |_| true,
    supports_skill: |_| true,
    import_frontmatter: |frontmatter, _| frontmatter,
    carry_over_hooks: Some(carry_over_hooks),
};
impl NativeTargetKind {
    /// Compatibility pattern used by the shared MCP import regression tests.
    #[doc(hidden)]
    #[expect(
        non_upper_case_globals,
        reason = "preserve existing integration assertions"
    )]
    pub const ClaudeMcpConfig: crate::import::NativeTarget = crate::import::NativeTarget {
        harness: Harness::Claude,
        kind: Self::SharedMcpConfig,
    };
}

fn import_layout(_: &Path, paths: &ClaudePaths) -> crate::import::ImportLayout {
    let root = &paths.root_dir;
    crate::import::ImportLayout {
        root_rule: root.join(ROOT_INSTRUCTION_NAME),
        root_store_name: ROOT_STORE_NAME,
        rules_dir: root.join("rules"),
        skills_dir: root.join("skills"),
        routed_markdown: ["commands", "agents"]
            .map(|dir| (dir, root.join(dir)))
            .to_vec(),
        mcp_config: paths.mcp_config_path.clone(),
        settings: (paths.settings_path(), NativeTargetKind::SettingsWithGuards),
        hooks: None,
    }
}
