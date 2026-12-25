//! Claude Code hook planning and `settings.json` hook tree encoding.

use std::collections::BTreeMap;

use serde_json::{Map, Value};
use zaino_config::{
    HookEvent, HookMatcher, HookTool, ManifestSubEntry, SecretMap, canonical_json_hash, sha256_hex,
};

use crate::hooks::{
    ExpandedHookCommand, expand_hook_command, expand_raw_matcher, is_legacy_sync_hook,
    push_inline_hook_warnings, record_missing_hook_vars, retain_approved_script,
};
use crate::plan::{CommandFilter, CommandKind, PlannedCommand, selects_hook};
use crate::{
    GenerationContext, GenerationPlan, GenerationWarning, Harness, HarnessGenerationError,
    SectionCarryover,
};

use super::settings::ClaudeSettingsBuilder;

struct ClaudeHookGroup {
    matcher: Option<String>,
    handlers: Vec<Value>,
}

pub(super) fn plan_claude_hooks(
    ctx: &GenerationContext<'_>,
    settings: &mut ClaudeSettingsBuilder,
    plan: &mut GenerationPlan,
    allow: &mut CommandFilter<'_>,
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

        let expanded_res = expand_hook_command(
            hook,
            Harness::Claude,
            ctx,
            plan,
            &mut missing,
            &mut hook_sub,
        )?;

        if record_missing_hook_vars(plan, &mut failed_hooks, Harness::Claude, hook, missing) {
            continue;
        }

        push_inline_hook_warnings(
            &mut plan.warnings,
            Harness::Claude,
            hook,
            expanded_res.inline_substituted_vars,
        );
        let event_name = claude_hook_event_name(hook.event);
        let matcher_hash = matcher.as_deref().map(|m| sha256_hex(m.as_bytes()));
        let approval_matcher = match (&hook.matcher, hook.event) {
            (Some(HookMatcher::Raw(raw)), HookEvent::PreToolUse | HookEvent::PostToolUse) => {
                (!raw.is_empty()).then_some(raw.as_str())
            }
            _ => matcher.as_deref(),
        };
        if !allow(PlannedCommand {
            harness: Harness::Claude,
            store_path: &hook.store_path,
            name: &hook.name,
            kind: CommandKind::Hook {
                event: event_name,
                matcher: approval_matcher,
                display_event: None,
                display_matcher: None,
                script_hash: expanded_res.script_hash.as_deref(),
            },
            value: &claude_hook_handler(expanded_res.template, hook.timeout),
        }) {
            failed_hooks.insert(hook.name.clone(), hook.store_path.clone());
            settings.carryover.protect_unmapped_hooks = true;
            continue;
        }
        retain_approved_script(plan, expanded_res.script_hash.as_deref());
        let handler_val = claude_hook_handler(expanded_res.command, hook.timeout);
        settings.any_substituted |= hook_sub;
        settings.sources.insert(hook.store_path.clone());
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

fn claude_hook_handler(command: ExpandedHookCommand, timeout: Option<u64>) -> Value {
    let mut handler = Map::new();
    handler.insert("type".to_owned(), Value::String("command".to_owned()));
    match command {
        ExpandedHookCommand::Inline(command) => {
            handler.insert("command".to_owned(), Value::String(command));
        }
        ExpandedHookCommand::Script { command, args } => {
            handler.insert("command".to_owned(), Value::String(command));
            handler.insert("args".to_owned(), serde_json::json!(args));
        }
    }
    if let Some(timeout) = timeout {
        handler.insert("timeout".to_owned(), Value::from(timeout));
    }
    Value::Object(handler)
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
        Some(HookMatcher::Tool(tool)) => Some(
            match tool {
                HookTool::Shell => "Bash|PowerShell",
                HookTool::Edit => "Edit|Write",
                HookTool::Subagent => "Agent|Task",
            }
            .to_owned(),
        ),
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
