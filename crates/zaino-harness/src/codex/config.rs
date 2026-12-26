//! Codex `config.toml` planning, TOML parsing, and approval gates.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{Map, Value};
use zaino_config::{
    ExpansionMode, HookEvent, HookMatcher, HookTool, McpTransport, SecretMap, expand_json_value,
};

use crate::hooks::{
    ExpandedHookCommand, expand_hook_command, expand_raw_matcher, is_legacy_sync_hook,
    push_inline_hook_warnings, record_missing_hook_vars, render_posix_shell_call,
    render_powershell_call, retain_approved_script, wrap_powershell_encoded_command,
};
use crate::mcp::{McpJsonFormat, expand_mcp_entry, mcp_approval_template, mcp_to_json};
use crate::plan::{CommandFilter, CommandKind, PlannedCommand};
use crate::{
    EntryGenerationError, FilePermissions, GenerationContext, GenerationPlan, GenerationWarning,
    Harness, HarnessGenerationError, PatchCarryover, PlannedJsonPatch, SectionCarryover,
    TargetPlatform,
};

use super::{CONFIG_FILE_NAME, hook_matcher, is_shared_routing, supports_mcp};

/// Plans partial-ownership updates to shared `$CODEX_HOME/config.toml`.
pub(super) fn plan_config_toml(
    ctx: &GenerationContext<'_>,
    root: &Path,
    plan: &mut GenerationPlan,
    allow: &mut CommandFilter<'_>,
) -> Result<(), HarnessGenerationError> {
    let target = root.join(CONFIG_FILE_NAME);
    let mut sections = BTreeMap::new();
    let mut sources = BTreeSet::new();
    let mut errored_keys = BTreeSet::new();
    let mut any_substituted = false;
    let mut carryover = PatchCarryover {
        errored_section_requires_user_only: true,
        ..PatchCarryover::default()
    };

    plan_mcp_section(
        ctx,
        &mut sections,
        &mut sources,
        &mut errored_keys,
        &mut any_substituted,
        &mut carryover,
        plan,
        allow,
    );

    plan_hooks_section(
        ctx,
        &mut sections,
        &mut sources,
        &mut errored_keys,
        &mut any_substituted,
        plan,
        allow,
    )?;

    plan_settings_sections(
        ctx,
        &mut sections,
        &mut sources,
        &mut errored_keys,
        &mut any_substituted,
        &mut carryover,
        plan,
        allow,
    );

    if !errored_keys.is_empty() {
        plan.errored_json_sections
            .entry(target.clone())
            .or_default()
            .extend(errored_keys);
    }

    if !sections.is_empty() || !carryover.sections.is_empty() {
        plan.json_patches.push(PlannedJsonPatch {
            target_path: target,
            harness: Harness::Codex,
            sources: sources.into_iter().collect(),
            sections,
            permissions: if any_substituted {
                FilePermissions::UserOnly
            } else {
                FilePermissions::Default
            },
            carryover,
        });
    }

    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "shares builder state across config.toml sections"
)]
fn plan_mcp_section(
    ctx: &GenerationContext<'_>,
    sections: &mut BTreeMap<String, Value>,
    sources: &mut BTreeSet<String>,
    _errored_keys: &mut BTreeSet<String>,
    any_substituted: &mut bool,
    carryover: &mut PatchCarryover,
    plan: &mut GenerationPlan,
    allow: &mut CommandFilter<'_>,
) {
    let mut servers = Map::new();
    let mut failed_servers = BTreeMap::new();

    for server in &ctx.store.structured.mcp_servers {
        if !server.enabled || !is_shared_routing(ctx, &server.routing) {
            continue;
        }
        if !supports_mcp(&server.config) {
            let transport = match server.config {
                McpServerConfig::Sse { .. } => McpTransport::Sse,
                McpServerConfig::Http { .. } => McpTransport::Http,
                McpServerConfig::Stdio { .. } => McpTransport::Stdio,
            };
            plan.warnings
                .push(GenerationWarning::UnsupportedMcpTransport {
                    harness: Harness::Codex,
                    store_path: server.store_path.clone(),
                    server_name: server.name.clone(),
                    transport,
                });
            continue;
        }

        match expand_mcp_entry(server, ctx.secrets, ExpansionMode::Substitute, Harness::Codex) {
            Ok((expanded, sub)) => {
                if !allow(PlannedCommand {
                    harness: Harness::Codex,
                    store_path: &server.store_path,
                    name: &server.name,
                    kind: CommandKind::McpServer,
                    value: &mcp_approval_template(&server.config),
                }) {
                    failed_servers.insert(server.name.clone(), server.store_path.clone());
                    continue;
                }
                *any_substituted |= sub;
                let rendered = mcp_to_json(expanded, McpJsonFormat::WithoutRemoteTransportType);
                servers.insert(server.name.clone(), rendered);
                sources.insert(server.store_path.clone());
            }
            Err(err) => {
                failed_servers.insert(server.name.clone(), server.store_path.clone());
                plan.entry_errors.push(err);
            }
        }
    }

    if !servers.is_empty() {
        sections.insert("mcp_servers".to_owned(), Value::Object(servers));
    }
    if !failed_servers.is_empty() {
        carryover.sections.insert(
            "mcp_servers".to_owned(),
            SectionCarryover::MapKeys {
                entries: failed_servers,
                requires_user_only: true,
            },
        );
    }
}

use zaino_config::McpServerConfig;

fn codex_hook_event_name(event: HookEvent) -> Option<&'static str> {
    match event {
        HookEvent::SessionStart => Some("SessionStart"),
        HookEvent::PreToolUse => Some("PreToolUse"),
        HookEvent::PostToolUse => Some("PostToolUse"),
        HookEvent::SessionEnd => Some("Stop"),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "shares builder state across config.toml sections"
)]
fn plan_hooks_section(
    ctx: &GenerationContext<'_>,
    sections: &mut BTreeMap<String, Value>,
    sources: &mut BTreeSet<String>,
    errored_keys: &mut BTreeSet<String>,
    any_substituted: &mut bool,
    plan: &mut GenerationPlan,
    allow: &mut CommandFilter<'_>,
) -> Result<(), HarnessGenerationError> {
    let mut event_groups: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut failed_hooks = BTreeMap::new();

    for hook in &ctx.store.structured.hooks {
        if !hook.enabled || !is_shared_routing(ctx, &hook.routing) {
            continue;
        }
        if is_legacy_sync_hook(hook) {
            plan.warnings
                .push(GenerationWarning::SkippedLegacySyncHook {
                    store_path: hook.store_path.clone(),
                });
            continue;
        }
        let Some(event_name) = codex_hook_event_name(hook.event) else {
            plan.warnings.push(GenerationWarning::UnsupportedHookEvent {
                harness: Harness::Codex,
                store_path: hook.store_path.clone(),
                hook_name: hook.name.clone(),
                event: format!("{:?}", hook.event),
            });
            continue;
        };

        let mut missing = Vec::new();
        let mut hook_sub = false;
        let Some(matcher) =
            translate_codex_matcher(hook.event, hook.matcher.as_ref(), ctx.secrets, &mut missing, &mut hook_sub)
        else {
            if hook
                .routing
                .explicitly_includes_harness(Harness::Codex.as_str())
            {
                plan.warnings.push(GenerationWarning::UnsupportedHookTool {
                    harness: Harness::Codex,
                    store_path: hook.store_path.clone(),
                    hook_name: hook.name.clone(),
                    tool: HookTool::Subagent,
                });
            }
            continue;
        };

        let expanded_res =
            expand_hook_command(hook, Harness::Codex, ctx, plan, &mut missing, &mut hook_sub)?;

        if record_missing_hook_vars(plan, &mut failed_hooks, Harness::Codex, hook, missing) {
            errored_keys.insert("hooks".to_owned());
            continue;
        }

        push_inline_hook_warnings(
            &mut plan.warnings,
            Harness::Codex,
            hook,
            expanded_res.inline_substituted_vars,
        );

        let approval_matcher = if matcher.is_empty() {
            None
        } else {
            Some(matcher.as_str())
        };
        let template_handler = codex_hook_handler(expanded_res.template, ctx.platform, hook.timeout);
        if !allow(PlannedCommand {
            harness: Harness::Codex,
            store_path: &hook.store_path,
            name: &hook.name,
            kind: CommandKind::Hook {
                event: event_name,
                matcher: approval_matcher,
                script_hash: expanded_res.script_hash.as_deref(),
            },
            value: &template_handler,
        }) {
            failed_hooks.insert(hook.name.clone(), hook.store_path.clone());
            errored_keys.insert("hooks".to_owned());
            continue;
        }

        retain_approved_script(plan, expanded_res.script_hash.as_deref());
        let handler = codex_hook_handler(expanded_res.command, ctx.platform, hook.timeout);
        *any_substituted |= hook_sub;
        sources.insert(hook.store_path.clone());

        let mut group = Map::new();
        if !matcher.is_empty() {
            group.insert("matcher".to_owned(), Value::String(matcher));
        }
        group.insert("hooks".to_owned(), Value::Array(vec![handler]));
        event_groups
            .entry(event_name.to_owned())
            .or_default()
            .push(Value::Object(group));
    }

    if !event_groups.is_empty() {
        let obj: Map<String, Value> = event_groups
            .into_iter()
            .map(|(k, v)| (k, Value::Array(v)))
            .collect();
        sections.insert("hooks".to_owned(), Value::Object(obj));
    }

    Ok(())
}

fn translate_codex_matcher(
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
        None => Some(String::new()),
        Some(HookMatcher::Tool(tool)) => hook_matcher(*tool).map(str::to_owned),
        Some(HookMatcher::Raw(raw)) => Some(
            expand_raw_matcher(raw, secrets, missing, substituted)
                .unwrap_or_default(),
        ),
    }
}

fn codex_hook_handler(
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

#[expect(
    clippy::too_many_arguments,
    reason = "shares builder state across config.toml sections"
)]
fn plan_settings_sections(
    ctx: &GenerationContext<'_>,
    sections: &mut BTreeMap<String, Value>,
    sources: &mut BTreeSet<String>,
    errored_keys: &mut BTreeSet<String>,
    any_substituted: &mut bool,
    carryover: &mut PatchCarryover,
    plan: &mut GenerationPlan,
    allow: &mut CommandFilter<'_>,
) {
    let Some(settings) = &ctx.store.structured.settings else {
        return;
    };
    let mut resolved = settings.resolve_for_machine(ctx.machine);
    let Some(section) = resolved.harnesses.remove(Harness::Codex.as_str()) else {
        return;
    };

    for (key, val) in section {
        match expand_json_value(&val, ctx.secrets, ExpansionMode::Substitute) {
            Ok((expanded, sub)) => {
                if codex_setting_requires_approval(&key)
                    && !allow(PlannedCommand {
                        harness: Harness::Codex,
                        store_path: "settings.toml",
                        name: &key,
                        kind: CommandKind::GuardedSetting,
                        value: &val,
                    })
                {
                    carryover
                        .errored_section_sources
                        .insert(key.clone(), vec!["settings.toml".to_owned()]);
                    errored_keys.insert(key);
                    continue;
                }
                *any_substituted |= sub;
                sources.insert("settings.toml".to_owned());
                sections.insert(key, expanded);
            }
            Err(source) => {
                plan.entry_errors.push(EntryGenerationError {
                    harness: Harness::Codex,
                    store_path: "settings.toml".to_owned(),
                    entry: format!("codex.{key}"),
                    source,
                });
                carryover
                    .errored_section_sources
                    .insert(key.clone(), vec!["settings.toml".to_owned()]);
                errored_keys.insert(key);
            }
        }
    }
}

/// Every `[codex]` settings key requires approval (including all keys from #408 and unknown keys).
pub(super) fn codex_setting_requires_approval(_key: &str) -> bool {
    true
}

/// Parses a Codex `config.toml` file into a JSON object map.
///
/// Blank files produce an empty map; invalid UTF-8 or TOML returns an error so callers
/// block the approval scan rather than ignoring unread commands.
pub(super) fn parse_toml_object(bytes: &[u8]) -> Result<Map<String, Value>, serde_json::Error> {
    crate::toml_merge::parse_toml_as_json_object(bytes).map_err(serde::de::Error::custom)
}

pub(super) fn parse_native_mcp(
    bytes: &[u8],
    section: &str,
) -> Result<Map<String, Value>, serde_json::Error> {
    let mut doc = parse_toml_object(bytes)?;
    match doc.remove(section) {
        None | Some(Value::Null) => Ok(Map::new()),
        Some(value) => serde_json::from_value(value),
    }
}

pub(super) fn parse_guards(bytes: &[u8]) -> Result<Value, serde_json::Error> {
    parse_toml_object(bytes).map(Value::Object)
}

pub(super) fn visit_native_guards<'a>(
    kind: &crate::NativeTargetKind,
    value: &'a Value,
    visit: &mut dyn FnMut(PlannedCommand<'a>),
) {
    if *kind != crate::NativeTargetKind::SettingsWithGuards {
        return;
    }
    for (name, server) in crate::plan::json_entries(&value["mcp_servers"]) {
        visit(PlannedCommand {
            harness: Harness::Codex,
            store_path: "",
            name,
            kind: CommandKind::McpServer,
            value: server,
        });
    }
    for hook in super::native_hooks(&value["hooks"]) {
        visit(PlannedCommand {
            harness: Harness::Codex,
            store_path: "",
            name: "",
            kind: CommandKind::Hook {
                event: hook.event,
                matcher: hook.matcher,
                script_hash: None,
            },
            value: hook.handler,
        });
    }
    for (key, setting) in crate::plan::json_entries(value) {
        if !matches!(key, "mcp_servers" | "hooks") && codex_setting_requires_approval(key) {
            visit(PlannedCommand {
                harness: Harness::Codex,
                store_path: "",
                name: key,
                kind: CommandKind::GuardedSetting,
                value: setting,
            });
        }
    }
}
