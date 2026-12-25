//! Claude Code `settings.json` planning and the settings approval gate.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde_json::{Map, Value};
use zaino_config::{ExpansionMode, expand_json_value};

use crate::plan::{CommandFilter, CommandKind, PlannedCommand};
use crate::{
    EntryGenerationError, FilePermissions, GenerationContext, GenerationPlan, Harness,
    HarnessGenerationError, PatchCarryover, PlannedJsonPatch, SectionCarryover,
};

use super::hooks::plan_claude_hooks;
use super::permissions::build_claude_permissions;

pub(super) struct ClaudeSettingsBuilder {
    pub(super) target_path: PathBuf,
    pub(super) sections: BTreeMap<String, Value>,
    pub(super) sources: BTreeSet<String>,
    pub(super) errored_keys: BTreeSet<String>,
    pub(super) any_substituted: bool,
    pub(super) carryover: PatchCarryover,
}

pub(super) fn plan_settings_json(
    ctx: &GenerationContext<'_>,
    plan: &mut GenerationPlan,
    allow: &mut CommandFilter<'_>,
    fallback_policy: Option<&str>,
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
                .as_deref()
                .map(|policy| (policy, role.store_path.clone()))
        })
        .or_else(|| {
            resolved_settings
                .as_ref()
                .and_then(|s| s.default_policy.as_deref())
                .map(|policy| (policy, "settings.toml".to_owned()))
        })
        .or_else(|| fallback_policy.map(|policy| (policy, "settings.toml".to_owned())));
    if let Some((policy_id, source_store_path)) = policy_selection {
        let policy = ctx
            .store
            .structured
            .resolve_policy(policy_id)
            .ok_or_else(|| HarnessGenerationError::UnknownDefaultPolicy {
                policy: policy_id.to_owned(),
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
                if let Some(file_name) = crate::plan::policy_file_name(&policy) {
                    plan.applied_policies.push(file_name);
                }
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

    plan_claude_hooks(ctx, &mut settings, plan, allow)?;

    if let Some(resolved) = resolved_settings {
        for (key, val) in resolved.settings_with_guards {
            if key == "env" {
                if let Some(env_obj) = val.as_object() {
                    let mut valid_env = Map::new();
                    let mut failed_env = BTreeMap::new();
                    let mut env_substituted = false;
                    for (env_k, env_v) in env_obj {
                        match expand_json_value(env_v, ctx.secrets, ExpansionMode::Substitute) {
                            Ok((expanded, sub)) => {
                                env_substituted |= sub;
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
                    if !approve_claude_setting(&key, &val, &mut settings, allow) {
                        continue;
                    }
                    settings.any_substituted |= env_substituted;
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
                        if !approve_claude_setting(&key, &val, &mut settings, allow) {
                            continue;
                        }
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

fn approve_claude_setting(
    key: &str,
    value: &Value,
    settings: &mut ClaudeSettingsBuilder,
    allow: &mut CommandFilter<'_>,
) -> bool {
    if !claude_setting_requires_approval(key, value)
        || allow(PlannedCommand {
            harness: Harness::Claude,
            store_path: "settings.toml",
            name: key,
            kind: CommandKind::GuardedSetting,
            value,
        })
    {
        return true;
    }
    settings
        .carryover
        .errored_section_sources
        .insert(key.to_owned(), vec!["settings.toml".to_owned()]);
    settings.errored_keys.insert(key.to_owned());
    false
}

/// Requires approval unless the setting is a documented display-only toggle.
pub fn claude_setting_requires_approval(key: &str, value: &Value) -> bool {
    !(key == "spinnerTipsEnabled" && value.is_boolean())
}

pub(crate) fn visit_native_guards<'a>(
    kind: &crate::NativeTargetKind,
    value: &'a Value,
    visit: &mut dyn FnMut(PlannedCommand<'a>),
) {
    if *kind != crate::NativeTargetKind::SettingsWithGuards {
        return;
    }
    for (event, groups) in crate::plan::json_entries(&value["hooks"]) {
        for group in groups.as_array().into_iter().flatten() {
            for handler in group["hooks"].as_array().into_iter().flatten() {
                visit(PlannedCommand {
                    harness: Harness::Claude,
                    store_path: "",
                    name: "",
                    kind: CommandKind::Hook {
                        event,
                        matcher: group["matcher"].as_str(),
                        display_event: None,
                        display_matcher: None,
                        script_hash: None,
                    },
                    value: handler,
                });
            }
        }
    }
    for (key, setting) in crate::plan::json_entries(value) {
        if !matches!(key, "permissions" | "hooks") && claude_setting_requires_approval(key, setting)
        {
            visit(PlannedCommand {
                harness: Harness::Claude,
                store_path: "",
                name: key,
                kind: CommandKind::GuardedSetting,
                value: setting,
            });
        }
    }
}
