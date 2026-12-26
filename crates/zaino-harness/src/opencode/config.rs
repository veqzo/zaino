//! `OpenCode` `opencode.json` planning, parsing, and approval gates.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{Map, Value};
use zaino_config::{ExpansionMode, McpServerConfig, McpTransport, expand_json_value};

use crate::mcp::{ExpandedMcp, expand_mcp_entry, mcp_approval_template};
use crate::plan::{CommandFilter, CommandKind, PlannedCommand};
use crate::{
    EntryGenerationError, FilePermissions, GenerationContext, GenerationPlan, GenerationWarning,
    Harness, HarnessGenerationError, PatchCarryover, PlannedJsonPatch, SectionCarryover,
};

use super::rules::plan_permissions;
use super::{CONFIG_FILE_NAME, CONFIG_JSONC_FILE_NAME, is_shared_routing, supports_mcp};

pub(super) const RESERVED_KEYS: &[&str] = &["mcp", "permissions", "policies", "agents"];

/// Plans partial-ownership updates to shared `opencode.json`.
///
/// When only `opencode.jsonc` exists, refuses the config patch with a warning so comments
/// in `opencode.jsonc` are preserved and no competing `opencode.json` is created.
pub(super) fn plan_opencode_json(
    ctx: &GenerationContext<'_>,
    root: &Path,
    plan: &mut GenerationPlan,
    allow: &mut CommandFilter<'_>,
) -> Result<(), HarnessGenerationError> {
    let target = root.join(CONFIG_FILE_NAME);
    let jsonc = root.join(CONFIG_JSONC_FILE_NAME);
    if !target.exists() && jsonc.exists() {
        plan.warnings
            .push(GenerationWarning::UnsupportedExistingConfig {
                harness: Harness::OpenCode,
                native_file: CONFIG_JSONC_FILE_NAME,
                reason: "Zaino will not create a second opencode.json or remove comments from opencode.jsonc",
            });
        return Ok(());
    }
    if target.exists() && jsonc.exists() {
        plan.warnings
            .push(GenerationWarning::UnsupportedExistingConfig {
                harness: Harness::OpenCode,
                native_file: CONFIG_JSONC_FILE_NAME,
                reason: "opencode.jsonc loads after opencode.json and can override generated Guards",
            });
    }

    let mut sections = BTreeMap::new();
    let mut sources = BTreeSet::new();
    let mut errored_keys = BTreeSet::new();
    let mut any_substituted = false;
    let mut carryover = PatchCarryover {
        errored_section_requires_user_only: true,
        preserve_siblings: BTreeMap::from([("mcp".to_owned(), vec!["timeout".to_owned()])]),
        ..PatchCarryover::default()
    };

    plan_mcp_section(
        ctx,
        &mut sections,
        &mut sources,
        &mut any_substituted,
        &mut carryover,
        plan,
        allow,
    );

    let errors_before_perms = plan.entry_errors.len();
    match plan_permissions(ctx, plan)? {
        Some(planned) => {
            any_substituted |= planned.substituted;
            sources.extend(planned.sources);
            sections.insert("permissions".to_owned(), planned.rules);
        }
        None if plan.entry_errors.len() > errors_before_perms => {
            errored_keys.insert("permissions".to_owned());
        }
        None => {}
    }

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

    // Standalone stale cleanup has no patch metadata. Keep it on the patch
    // path only if a sibling needs protection, leaving blank files untouched.
    if !sections.is_empty() || !carryover.sections.is_empty() || needs_sibling_cleanup(&target) {
        plan.json_patches.push(PlannedJsonPatch {
            target_path: target,
            harness: Harness::OpenCode,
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

fn needs_sibling_cleanup(target: &Path) -> bool {
    match std::fs::read(target) {
        Ok(bytes) => serde_json::from_slice::<Value>(&bytes)
            .is_ok_and(|doc| doc["mcp"].get("timeout").is_some()),
        // Let the normal merge report read errors.
        Err(err) => err.kind() != std::io::ErrorKind::NotFound,
    }
}

fn plan_mcp_section(
    ctx: &GenerationContext<'_>,
    sections: &mut BTreeMap<String, Value>,
    sources: &mut BTreeSet<String>,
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
                    harness: Harness::OpenCode,
                    store_path: server.store_path.clone(),
                    server_name: server.name.clone(),
                    transport,
                });
            continue;
        }

        match expand_mcp_entry(
            server,
            ctx.secrets,
            ExpansionMode::Substitute,
            Harness::OpenCode,
        ) {
            Ok((expanded, sub)) => {
                if !allow(PlannedCommand {
                    harness: Harness::OpenCode,
                    store_path: &server.store_path,
                    name: &server.name,
                    kind: CommandKind::McpServer,
                    value: &mcp_approval_template(&server.config),
                }) {
                    failed_servers.insert(server.name.clone(), server.store_path.clone());
                    continue;
                }
                let Some(rendered) = render_opencode_mcp(expanded) else {
                    plan.warnings
                        .push(GenerationWarning::UnsupportedMcpTransport {
                            harness: Harness::OpenCode,
                            store_path: server.store_path.clone(),
                            server_name: server.name.clone(),
                            transport: McpTransport::Sse,
                        });
                    continue;
                };
                *any_substituted |= sub;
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
        let mut mcp_obj = Map::new();
        mcp_obj.insert("servers".to_owned(), Value::Object(servers));
        sections.insert("mcp".to_owned(), Value::Object(mcp_obj));
    }
    if !failed_servers.is_empty() {
        carryover.sections.insert(
            "mcp".to_owned(),
            SectionCarryover::NestedMapKeys {
                child_key: "servers".to_owned(),
                entries: failed_servers,
                requires_user_only: true,
            },
        );
    }
}

pub(super) fn render_opencode_mcp(expanded: ExpandedMcp) -> Option<Value> {
    let mut obj = Map::new();
    match expanded {
        ExpandedMcp::Stdio { command, args, env } => {
            obj.insert("type".to_owned(), Value::String("local".to_owned()));
            let mut cmd_list = Vec::with_capacity(1 + args.len());
            cmd_list.push(Value::String(command));
            cmd_list.extend(args.into_iter().map(Value::String));
            obj.insert("command".to_owned(), Value::Array(cmd_list));
            if !env.is_empty() {
                let env_obj: Map<String, Value> = env
                    .into_iter()
                    .map(|(k, v)| (k, Value::String(v)))
                    .collect();
                obj.insert("environment".to_owned(), Value::Object(env_obj));
            }
            Some(Value::Object(obj))
        }
        ExpandedMcp::Http { url, headers } => {
            obj.insert("type".to_owned(), Value::String("remote".to_owned()));
            obj.insert("url".to_owned(), Value::String(url));
            if !headers.is_empty() {
                let headers_obj: Map<String, Value> = headers
                    .into_iter()
                    .map(|(k, v)| (k, Value::String(v)))
                    .collect();
                obj.insert("headers".to_owned(), Value::Object(headers_obj));
            }
            Some(Value::Object(obj))
        }
        ExpandedMcp::Sse { .. } => None,
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "shares builder state across opencode.json sections"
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
    let Some(section) = resolved.harnesses.remove(Harness::OpenCode.as_str()) else {
        return;
    };

    for (key, val) in section {
        if RESERVED_KEYS.contains(&key.as_str()) {
            plan.warnings.push(GenerationWarning::ReservedSettingsKey {
                harness: Harness::OpenCode,
                store_path: "settings.toml".to_owned(),
                key,
            });
            continue;
        }
        match expand_json_value(&val, ctx.secrets, ExpansionMode::Substitute) {
            Ok((expanded, sub)) => {
                if opencode_setting_requires_approval(&key)
                    && !allow(PlannedCommand {
                        harness: Harness::OpenCode,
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
                    harness: Harness::OpenCode,
                    store_path: "settings.toml".to_owned(),
                    entry: format!("opencode.{key}"),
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

/// Every `[opencode]` settings key requires approval (including unknown keys).
pub(super) fn opencode_setting_requires_approval(_key: &str) -> bool {
    true
}

fn normalize_mcp_servers(servers: &mut Map<String, Value>) {
    for entry in servers.values_mut() {
        let Some(obj) = entry.as_object_mut() else {
            continue;
        };
        if let Some(cmd_arr) = obj.get("command").and_then(Value::as_array).cloned()
            && let Some(first) = cmd_arr.first().and_then(Value::as_str)
        {
            obj.insert("command".to_owned(), Value::String(first.to_owned()));
            let rest: Vec<Value> = cmd_arr.into_iter().skip(1).collect();
            if !rest.is_empty() && !obj.contains_key("args") {
                obj.insert("args".to_owned(), Value::Array(rest));
            }
        }
        if !obj.contains_key("env")
            && let Some(environment) = obj.remove("environment")
        {
            obj.insert("env".to_owned(), environment);
        }
        if let Some(disabled) = obj.get("disabled").and_then(Value::as_bool) {
            obj.remove("disabled");
            if !obj.contains_key("enabled") {
                obj.insert("enabled".to_owned(), Value::Bool(!disabled));
            }
        }
        match obj.get("type").and_then(Value::as_str) {
            Some("local") => {
                obj.remove("type");
            }
            Some("remote") => {
                obj.insert("type".to_owned(), Value::String("http".to_owned()));
            }
            _ => {}
        }
    }
}

/// Parses `OpenCode`'s `mcp.servers` map into the normalized Store-import shape.
pub(super) fn parse_native_mcp(
    bytes: &[u8],
    section: &str,
) -> Result<Map<String, Value>, serde_json::Error> {
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(Map::new());
    }
    let doc: Map<String, Value> = serde_json::from_slice(bytes)?;
    let Some(mcp_val) = doc.get(section) else {
        return Ok(Map::new());
    };
    let Some(servers_val) = mcp_val.get("servers") else {
        return Ok(Map::new());
    };
    let mut servers: Map<String, Value> = serde_json::from_value(servers_val.clone())?;
    normalize_mcp_servers(&mut servers);
    Ok(servers)
}

pub(super) fn parse_guards(
    _kind: &crate::NativeTargetKind,
    bytes: &[u8],
) -> Result<Value, serde_json::Error> {
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(Value::Object(Map::new()));
    }
    let mut obj: Map<String, Value> = serde_json::from_slice(bytes)?;
    if let Some(mcp_val) = obj.get_mut("mcp") {
        if let Some(mcp_obj) = mcp_val.as_object_mut() {
            if let Some(servers_val) = mcp_obj.get_mut("servers") {
                if let Some(servers_obj) = servers_val.as_object_mut() {
                    normalize_mcp_servers(servers_obj);
                } else if !servers_val.is_null() {
                    return Err(serde::de::Error::custom("mcp.servers must be an object"));
                }
            }
        } else if !mcp_val.is_null() {
            return Err(serde::de::Error::custom("mcp must be an object"));
        }
    }
    Ok(Value::Object(obj))
}

pub(super) fn visit_native_guards<'a>(
    kind: &crate::NativeTargetKind,
    value: &'a Value,
    visit: &mut dyn FnMut(PlannedCommand<'a>),
) {
    if !matches!(kind, crate::NativeTargetKind::SettingsWithGuards) {
        return;
    }
    for (name, server) in crate::plan::json_entries(&value["mcp"]["servers"]) {
        visit(PlannedCommand {
            harness: Harness::OpenCode,
            store_path: "",
            name,
            kind: CommandKind::McpServer,
            value: server,
        });
    }
    for (key, setting) in crate::plan::json_entries(value) {
        if !RESERVED_KEYS.contains(&key) && opencode_setting_requires_approval(key) {
            visit(PlannedCommand {
                harness: Harness::OpenCode,
                store_path: "",
                name: key,
                kind: CommandKind::GuardedSetting,
                value: setting,
            });
        }
    }
}
