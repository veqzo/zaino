//! Structured config import (MCP servers, permission policies, hooks, and settings) with secret prompting.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use zaino_config::{
    HookEvent, HookTool, PolicyMode, detect_secret_value, is_valid_var_name,
    replace_secret_with_var,
};
use zaino_harness::{
    Harness, is_legacy_sync_command_text, parse_claude_policy_mode, reverse_map_hook_tool,
};

use super::markdown::read_optional_utf8;
use super::{
    ImportError, ImportReport, ReplacedSecret, SecretCandidate, SecretDecision, SecretPrompter,
    SkippedSecret, write_store_file,
};

#[derive(Debug, Clone)]
struct ImportedMcp {
    harnesses: Option<Vec<String>>,
    transport: &'static str,
    command: Option<String>,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    url: Option<String>,
    headers: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct McpTomlFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    harnesses: Option<Vec<String>>,
    #[serde(default = "default_true")]
    enabled: bool,
    transport: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    headers: BTreeMap<String, String>,
}

fn default_true() -> bool {
    true
}

#[derive(Serialize)]
struct PolicyTomlFile {
    name: String,
    description: String,
    mode: PolicyMode,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    allow: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    ask: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    deny: Vec<String>,
}

#[derive(Serialize)]
struct HookTomlFile {
    #[serde(skip_serializing_if = "Option::is_none")]
    harnesses: Option<Vec<String>>,
    enabled: bool,
    event: HookEvent,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool: Option<HookTool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    matcher: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    timeout: Option<u64>,
    command: String,
}

#[derive(Default, Serialize, Deserialize)]
struct SettingsTomlFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_policy: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    claude: BTreeMap<String, toml::Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    agy: BTreeMap<String, toml::Value>,
}

pub(super) fn import_all_structured(
    home_dir: &Path,
    store_root: &Path,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    import_all_mcp(home_dir, store_root, prompter, report)?;

    let mut settings_file = SettingsTomlFile::default();
    let claude_settings_path = home_dir.join(".claude").join("settings.json");
    if let Some(raw) = read_optional_utf8(&claude_settings_path)? {
        import_claude_settings_value(
            &claude_settings_path,
            &raw,
            store_root,
            &mut settings_file,
            prompter,
            report,
        )?;
    }

    let agy_hooks_path = home_dir.join(".gemini").join("config").join("hooks.json");
    if let Some(raw) = read_optional_utf8(&agy_hooks_path)? {
        import_agy_hooks_str(&agy_hooks_path, &raw, store_root, prompter, report)?;
    }

    let agy_config_path = home_dir.join(".gemini").join("config").join("config.json");
    if let Some(raw) = read_optional_utf8(&agy_config_path)? {
        import_agy_settings_str(&agy_config_path, &raw, &mut settings_file, prompter, report)?;
    }

    write_settings_if_nonempty(store_root, &settings_file, report)?;
    Ok(())
}

pub(super) fn import_claude_mcp_file(
    source_path: &Path,
    store_root: &Path,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let Some(raw) = read_optional_utf8(source_path)? else {
        return Ok(());
    };
    let servers = parse_mcp_servers_json(source_path, &raw, Harness::Claude, prompter, report)?;
    let mut used_stems = HashSet::new();
    for (name, mcp) in servers {
        write_single_mcp_toml(store_root, &name, mcp, Harness::Claude, &mut used_stems, report)?;
    }
    Ok(())
}

pub(super) fn import_agy_mcp_file(
    source_path: &Path,
    store_root: &Path,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let Some(raw) = read_optional_utf8(source_path)? else {
        return Ok(());
    };
    let servers = parse_mcp_servers_json(source_path, &raw, Harness::Agy, prompter, report)?;
    let mut used_stems = HashSet::new();
    for (name, mcp) in servers {
        write_single_mcp_toml(store_root, &name, mcp, Harness::Agy, &mut used_stems, report)?;
    }
    Ok(())
}

pub(super) fn import_claude_settings_file(
    source_path: &Path,
    store_root: &Path,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let Some(raw) = read_optional_utf8(source_path)? else {
        return Ok(());
    };
    let mut settings_file = load_existing_settings(store_root)?;
    settings_file.claude.clear();
    import_claude_settings_value(
        source_path,
        &raw,
        store_root,
        &mut settings_file,
        prompter,
        report,
    )?;
    write_settings_if_nonempty(store_root, &settings_file, report)?;
    Ok(())
}

pub(super) fn import_agy_hooks_file(
    source_path: &Path,
    store_root: &Path,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let Some(raw) = read_optional_utf8(source_path)? else {
        return Ok(());
    };
    import_agy_hooks_str(source_path, &raw, store_root, prompter, report)
}

pub(super) fn import_agy_settings_file(
    source_path: &Path,
    store_root: &Path,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let Some(raw) = read_optional_utf8(source_path)? else {
        return Ok(());
    };
    let mut settings_file = load_existing_settings(store_root)?;
    settings_file.agy.clear();
    import_agy_settings_str(source_path, &raw, &mut settings_file, prompter, report)?;
    write_settings_if_nonempty(store_root, &settings_file, report)?;
    Ok(())
}

fn import_all_mcp(
    home_dir: &Path,
    store_root: &Path,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let claude_path = home_dir.join(".claude.json");
    let agy_path = home_dir
        .join(".gemini")
        .join("config")
        .join("mcp_config.json");

    let mut claude_servers = match read_optional_utf8(&claude_path)? {
        Some(raw) => parse_mcp_servers_json(&claude_path, &raw, Harness::Claude, prompter, report)?,
        None => BTreeMap::new(),
    };
    let agy_servers = match read_optional_utf8(&agy_path)? {
        Some(raw) => parse_mcp_servers_json(&agy_path, &raw, Harness::Agy, prompter, report)?,
        None => BTreeMap::new(),
    };

    let mut used_stems = HashSet::new();

    for (name, mut a_mcp) in agy_servers {
        if let Some(mut c_mcp) = claude_servers.remove(&name) {
            if mcp_configs_equal(&c_mcp, &a_mcp) {
                c_mcp.harnesses = None;
                write_mcp_toml(store_root, &name, c_mcp, &mut used_stems, report)?;
            } else {
                c_mcp.harnesses = Some(vec![Harness::Claude.as_str().to_owned()]);
                a_mcp.harnesses = Some(vec![Harness::Agy.as_str().to_owned()]);
                write_mcp_toml(
                    store_root,
                    &format!("{name}-claude"),
                    c_mcp,
                    &mut used_stems,
                    report,
                )?;
                write_mcp_toml(
                    store_root,
                    &format!("{name}-agy"),
                    a_mcp,
                    &mut used_stems,
                    report,
                )?;
            }
        } else {
            a_mcp.harnesses = Some(vec![Harness::Agy.as_str().to_owned()]);
            write_mcp_toml(store_root, &name, a_mcp, &mut used_stems, report)?;
        }
    }

    for (name, mut c_mcp) in claude_servers {
        c_mcp.harnesses = Some(vec![Harness::Claude.as_str().to_owned()]);
        write_mcp_toml(store_root, &name, c_mcp, &mut used_stems, report)?;
    }

    Ok(())
}

fn mcp_configs_equal(left: &ImportedMcp, right: &ImportedMcp) -> bool {
    left.transport == right.transport
        && left.command == right.command
        && left.args == right.args
        && left.env == right.env
        && left.url == right.url
        && left.headers == right.headers
}

fn parse_mcp_servers_json(
    source_path: &Path,
    raw: &str,
    harness: Harness,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<BTreeMap<String, ImportedMcp>, ImportError> {
    let parsed: Value = serde_json::from_str(raw).map_err(|source| ImportError::ParseJson {
        path: source_path.to_path_buf(),
        source,
    })?;
    let Some(servers_obj) = parsed.get("mcpServers").and_then(Value::as_object) else {
        return Ok(BTreeMap::new());
    };

    let mut out = BTreeMap::new();
    for (name, entry_val) in servers_obj {
        let Some(obj) = entry_val.as_object() else {
            continue;
        };
        if let Some(mcp) = parse_single_mcp(source_path, name, obj, harness, prompter, report)? {
            out.insert(name.clone(), mcp);
        }
    }
    Ok(out)
}

fn parse_single_mcp(
    source_path: &Path,
    name: &str,
    obj: &Map<String, Value>,
    harness: Harness,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<Option<ImportedMcp>, ImportError> {
    let explicit_type = obj.get("type").and_then(Value::as_str);
    if let Some(raw_cmd) = obj.get("command").and_then(Value::as_str) {
        let Some(command) = resolve_secret_string(
            source_path,
            &format!("mcpServers.{name}.command"),
            name,
            Some("COMMAND"),
            raw_cmd,
            prompter,
            report,
        )?
        else {
            return Ok(None);
        };

        let mut args = Vec::new();
        if let Some(raw_args) = obj.get("args").and_then(Value::as_array) {
            for (idx, item) in raw_args.iter().enumerate() {
                if let Some(arg_str) = item.as_str() {
                    let Some(resolved) = resolve_secret_string(
                        source_path,
                        &format!("mcpServers.{name}.args[{idx}]"),
                        name,
                        Some(&format!("ARG_{idx}")),
                        arg_str,
                        prompter,
                        report,
                    )?
                    else {
                        return Ok(None);
                    };
                    args.push(resolved);
                }
            }
        }

        let env = resolve_secret_string_map(
            source_path,
            &format!("mcpServers.{name}.env"),
            name,
            obj.get("env").and_then(Value::as_object),
            prompter,
            report,
        )?;

        return Ok(Some(ImportedMcp {
            harnesses: Some(vec![harness.as_str().to_owned()]),
            transport: "stdio",
            command: Some(command),
            args,
            env,
            url: None,
            headers: BTreeMap::new(),
        }));
    }

    if let Some(raw_url) = obj.get("url").and_then(Value::as_str) {
        let Some(url) = resolve_secret_string(
            source_path,
            &format!("mcpServers.{name}.url"),
            name,
            Some("URL"),
            raw_url,
            prompter,
            report,
        )?
        else {
            return Ok(None);
        };

        let headers = resolve_secret_string_map(
            source_path,
            &format!("mcpServers.{name}.headers"),
            name,
            obj.get("headers").and_then(Value::as_object),
            prompter,
            report,
        )?;

        let transport = if explicit_type == Some("sse") {
            "sse"
        } else {
            "http"
        };

        return Ok(Some(ImportedMcp {
            harnesses: Some(vec![harness.as_str().to_owned()]),
            transport,
            command: None,
            args: Vec::new(),
            env: BTreeMap::new(),
            url: Some(url),
            headers,
        }));
    }

    Ok(None)
}

fn write_mcp_toml(
    store_root: &Path,
    name: &str,
    mcp: ImportedMcp,
    used_stems: &mut HashSet<String>,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let stem = allocate_unique_stem(&sanitize_filename_stem(name), used_stems);
    write_mcp_doc_to_stem(store_root, &stem, &mcp.into_toml_doc(), report)
}

fn write_single_mcp_toml(
    store_root: &Path,
    name: &str,
    mcp: ImportedMcp,
    harness: Harness,
    used_stems: &mut HashSet<String>,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let base_stem = sanitize_filename_stem(name);
    if used_stems.contains(&base_stem) {
        let stem = allocate_unique_stem(&base_stem, used_stems);
        return write_mcp_doc_to_stem(store_root, &stem, &mcp.into_toml_doc(), report);
    }

    let existing_path = store_root.join("mcp").join(format!("{base_stem}.toml"));
    if let Some(raw_existing) = read_optional_utf8(&existing_path)? {
        let mut existing: McpTomlFile =
            toml::from_str(&raw_existing).map_err(|source| ImportError::ParseToml {
                path: existing_path.clone(),
                source,
            })?;
        let new_doc = mcp.into_toml_doc();
        let harness_tag = harness.as_str();
        let same_harness = existing.harnesses.as_deref() == Some(&[harness_tag.to_owned()][..]);

        if same_harness {
            used_stems.insert(base_stem.clone());
            return write_mcp_doc_to_stem(store_root, &base_stem, &new_doc, report);
        }

        if mcp_toml_configs_equal(&existing, &new_doc) {
            existing.harnesses = None;
            used_stems.insert(base_stem.clone());
            return write_mcp_doc_to_stem(store_root, &base_stem, &existing, report);
        }

        if let Some(other_tag) = existing
            .harnesses
            .as_deref()
            .and_then(|h| (h.len() == 1).then(|| h[0].clone()))
        {
            let other_stem = allocate_unique_stem(&format!("{base_stem}-{other_tag}"), used_stems);
            write_mcp_doc_to_stem(store_root, &other_stem, &existing, report)?;
            fs::remove_file(&existing_path).map_err(|source| ImportError::WriteFile {
                path: existing_path.clone(),
                source,
            })?;
        }
        let new_stem = allocate_unique_stem(&format!("{base_stem}-{harness_tag}"), used_stems);
        return write_mcp_doc_to_stem(store_root, &new_stem, &new_doc, report);
    }

    used_stems.insert(base_stem.clone());
    write_mcp_doc_to_stem(store_root, &base_stem, &mcp.into_toml_doc(), report)
}

impl ImportedMcp {
    fn into_toml_doc(self) -> McpTomlFile {
        McpTomlFile {
            harnesses: self.harnesses,
            enabled: true,
            transport: self.transport.to_owned(),
            command: self.command,
            args: self.args,
            url: self.url,
            env: self.env,
            headers: self.headers,
        }
    }
}

fn mcp_toml_configs_equal(left: &McpTomlFile, right: &McpTomlFile) -> bool {
    left.transport == right.transport
        && left.command == right.command
        && left.args == right.args
        && left.env == right.env
        && left.url == right.url
        && left.headers == right.headers
}

fn allocate_unique_stem(base: &str, used_stems: &mut HashSet<String>) -> String {
    if used_stems.insert(base.to_owned()) {
        return base.to_owned();
    }
    let mut suffix = 2usize;
    loop {
        let candidate = format!("{base}-{suffix}");
        if used_stems.insert(candidate.clone()) {
            return candidate;
        }
        suffix += 1;
    }
}

fn write_mcp_doc_to_stem(
    store_root: &Path,
    stem: &str,
    doc: &McpTomlFile,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let target = store_root.join("mcp").join(format!("{stem}.toml"));
    let rendered = toml::to_string_pretty(&doc).map_err(|source| ImportError::SerializeToml {
        path: target.clone(),
        source,
    })?;
    write_store_file(&target, rendered.as_bytes(), report)
}

fn import_claude_settings_value(
    source_path: &Path,
    raw: &str,
    store_root: &Path,
    settings_file: &mut SettingsTomlFile,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let parsed: Value = serde_json::from_str(raw).map_err(|source| ImportError::ParseJson {
        path: source_path.to_path_buf(),
        source,
    })?;
    let Some(root_obj) = parsed.as_object() else {
        return Ok(());
    };

    if let Some(perm_obj) = root_obj.get("permissions").and_then(Value::as_object) {
        import_claude_permissions(
            source_path,
            perm_obj,
            store_root,
            settings_file,
            prompter,
            report,
        )?;
    }

    if let Some(hooks_obj) = root_obj.get("hooks").and_then(Value::as_object) {
        import_claude_hooks(source_path, hooks_obj, store_root, prompter, report)?;
    }

    for (key, val) in root_obj {
        if key == "permissions" || key == "hooks" {
            continue;
        }
        if key == "env" {
            if let Some(env_obj) = val.as_object() {
                let resolved_env = resolve_secret_string_map(
                    source_path,
                    "claude.env",
                    "CLAUDE",
                    Some(env_obj),
                    prompter,
                    report,
                )?;
                if !resolved_env.is_empty() {
                    let mut tbl = toml::map::Map::new();
                    for (ek, ev) in resolved_env {
                        tbl.insert(ek, toml::Value::String(ev));
                    }
                    settings_file
                        .claude
                        .insert("env".to_owned(), toml::Value::Table(tbl));
                }
            }
            continue;
        }

        if let Some(toml_val) = sanitize_json_to_toml(
            source_path,
            &format!("claude.{key}"),
            "CLAUDE",
            Some(key),
            val,
            prompter,
            report,
        )? {
            settings_file.claude.insert(key.clone(), toml_val);
        }
    }

    Ok(())
}

fn import_claude_permissions(
    source_path: &Path,
    perm_obj: &Map<String, Value>,
    store_root: &Path,
    settings_file: &mut SettingsTomlFile,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let mode = perm_obj
        .get("defaultMode")
        .and_then(Value::as_str)
        .map_or(PolicyMode::Auto, parse_claude_policy_mode);

    let allow = resolve_string_list(
        source_path,
        "permissions.allow",
        perm_obj.get("allow"),
        prompter,
        report,
    )?;
    let ask = resolve_string_list(
        source_path,
        "permissions.ask",
        perm_obj.get("ask"),
        prompter,
        report,
    )?;
    let deny = resolve_string_list(
        source_path,
        "permissions.deny",
        perm_obj.get("deny"),
        prompter,
        report,
    )?;

    let policy_doc = PolicyTomlFile {
        name: "Imported Policy".to_owned(),
        description: "Imported from Claude Code native permissions.".to_owned(),
        mode,
        allow,
        ask,
        deny,
    };
    let target = store_root.join("policies").join("imported.toml");
    let rendered =
        toml::to_string_pretty(&policy_doc).map_err(|source| ImportError::SerializeToml {
            path: target.clone(),
            source,
        })?;
    write_store_file(&target, rendered.as_bytes(), report)?;
    if settings_file.default_policy.is_none() {
        settings_file.default_policy = Some("imported".to_owned());
    }
    Ok(())
}

fn import_claude_hooks(
    source_path: &Path,
    hooks_obj: &Map<String, Value>,
    store_root: &Path,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let mut counter = 0usize;
    for (event_key, groups_val) in hooks_obj {
        let Some(event) = parse_claude_hook_event(event_key) else {
            report.warnings.push(format!(
                "skipped unsupported Claude hook event `{event_key}` in {}",
                source_path.display()
            ));
            continue;
        };
        let Some(groups) = groups_val.as_array() else {
            continue;
        };

        for group_val in groups {
            let Some(group_obj) = group_val.as_object() else {
                continue;
            };
            let raw_matcher = group_obj
                .get("matcher")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|m| !m.is_empty() && *m != "*");

            let Some(handlers) = group_obj.get("hooks").and_then(Value::as_array) else {
                continue;
            };
            for handler_val in handlers {
                let Some(handler_obj) = handler_val.as_object() else {
                    continue;
                };
                let Some(cmd_raw) = handler_obj.get("command").and_then(Value::as_str) else {
                    continue;
                };
                let full_cmd = format_claude_hook_command(cmd_raw, handler_obj.get("args"));
                if is_legacy_sync_command_text(&full_cmd) {
                    report.skipped_legacy_hooks.push(full_cmd);
                    continue;
                }

                counter += 1;
                let hook_name = format!("claude-{}-{}", event_key.to_ascii_lowercase(), counter);
                let Some(command) = resolve_secret_string(
                    source_path,
                    &format!("hooks.{event_key}[{counter}].command"),
                    &hook_name,
                    Some("COMMAND"),
                    &full_cmd,
                    prompter,
                    report,
                )?
                else {
                    continue;
                };

                let (tool, matcher) = classify_imported_matcher(Harness::Claude, raw_matcher);
                let timeout = handler_obj
                    .get("timeout")
                    .and_then(Value::as_u64)
                    .filter(|&t| t > 0);
                let doc = HookTomlFile {
                    harnesses: Some(vec![Harness::Claude.as_str().to_owned()]),
                    enabled: true,
                    event,
                    tool,
                    matcher,
                    timeout,
                    command,
                };
                let target = store_root.join("hooks").join(format!("{hook_name}.toml"));
                let rendered =
                    toml::to_string_pretty(&doc).map_err(|source| ImportError::SerializeToml {
                        path: target.clone(),
                        source,
                    })?;
                write_store_file(&target, rendered.as_bytes(), report)?;
            }
        }
    }
    Ok(())
}

fn import_agy_hooks_str(
    source_path: &Path,
    raw: &str,
    store_root: &Path,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let parsed: Value = serde_json::from_str(raw).map_err(|source| ImportError::ParseJson {
        path: source_path.to_path_buf(),
        source,
    })?;
    let Some(root_obj) = parsed.as_object() else {
        return Ok(());
    };

    for (hook_name, spec_val) in root_obj {
        let Some(spec_obj) = spec_val.as_object() else {
            continue;
        };
        for (event_key, entries_val) in spec_obj {
            let Some(event) = parse_agy_hook_event(event_key) else {
                continue;
            };
            let Some(entries) = entries_val.as_array() else {
                continue;
            };
            for (idx, item) in entries.iter().enumerate() {
                let Some(item_obj) = item.as_object() else {
                    continue;
                };
                let event_stem = sanitize_filename_stem(&event_key.to_ascii_lowercase());
                if let Some(nested_hooks) = item_obj.get("hooks").and_then(Value::as_array) {
                    let raw_matcher = item_obj
                        .get("matcher")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|m| !m.is_empty() && *m != "*");
                    for (h_idx, h_val) in nested_hooks.iter().enumerate() {
                        let stem = if entries.len() == 1 && nested_hooks.len() == 1 {
                            format!("{}-{event_stem}", sanitize_filename_stem(hook_name))
                        } else {
                            format!(
                                "{}-{event_stem}-{}-{}",
                                sanitize_filename_stem(hook_name),
                                idx + 1,
                                h_idx + 1
                            )
                        };
                        write_agy_hook_handler(
                            source_path,
                            store_root,
                            &stem,
                            event,
                            raw_matcher,
                            h_val,
                            prompter,
                            report,
                        )?;
                    }
                } else {
                    let stem = if entries.len() == 1 {
                        format!("{}-{event_stem}", sanitize_filename_stem(hook_name))
                    } else {
                        format!(
                            "{}-{event_stem}-{}",
                            sanitize_filename_stem(hook_name),
                            idx + 1
                        )
                    };
                    write_agy_hook_handler(
                        source_path,
                        store_root,
                        &stem,
                        event,
                        None,
                        item,
                        prompter,
                        report,
                    )?;
                }
            }
        }
    }

    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal helper passing parsed hook handler fields"
)]
fn write_agy_hook_handler(
    source_path: &Path,
    store_root: &Path,
    stem: &str,
    event: HookEvent,
    raw_matcher: Option<&str>,
    handler_val: &Value,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let Some(handler_obj) = handler_val.as_object() else {
        return Ok(());
    };
    let Some(cmd_raw) = handler_obj.get("command").and_then(Value::as_str) else {
        return Ok(());
    };
    if is_legacy_sync_command_text(cmd_raw) {
        report.skipped_legacy_hooks.push(cmd_raw.to_owned());
        return Ok(());
    }
    let Some(command) = resolve_secret_string(
        source_path,
        &format!("hooks.{stem}.command"),
        stem,
        Some("COMMAND"),
        cmd_raw,
        prompter,
        report,
    )?
    else {
        return Ok(());
    };
    let (tool, matcher) = classify_imported_matcher(Harness::Agy, raw_matcher);
    let timeout = handler_obj
        .get("timeout")
        .and_then(Value::as_u64)
        .filter(|&t| t > 0);
    let doc = HookTomlFile {
        harnesses: Some(vec![Harness::Agy.as_str().to_owned()]),
        enabled: true,
        event,
        tool,
        matcher,
        timeout,
        command,
    };
    let target = store_root.join("hooks").join(format!("{stem}.toml"));
    let rendered = toml::to_string_pretty(&doc).map_err(|source| ImportError::SerializeToml {
        path: target.clone(),
        source,
    })?;
    write_store_file(&target, rendered.as_bytes(), report)
}

fn import_agy_settings_str(
    source_path: &Path,
    raw: &str,
    settings_file: &mut SettingsTomlFile,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let parsed: Value = serde_json::from_str(raw).map_err(|source| ImportError::ParseJson {
        path: source_path.to_path_buf(),
        source,
    })?;
    let Some(root_obj) = parsed.as_object() else {
        return Ok(());
    };
    for (key, val) in root_obj {
        if let Some(toml_val) = sanitize_json_to_toml(
            source_path,
            &format!("agy.{key}"),
            "AGY",
            Some(key),
            val,
            prompter,
            report,
        )? {
            settings_file.agy.insert(key.clone(), toml_val);
        }
    }
    Ok(())
}

fn load_existing_settings(store_root: &Path) -> Result<SettingsTomlFile, ImportError> {
    let target = store_root.join("settings.toml");
    let Some(raw) = read_optional_utf8(&target)? else {
        return Ok(SettingsTomlFile::default());
    };
    toml::from_str(&raw).map_err(|source| ImportError::ParseToml {
        path: target,
        source,
    })
}

fn write_settings_if_nonempty(
    store_root: &Path,
    settings_file: &SettingsTomlFile,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    if settings_file.default_policy.is_none()
        && settings_file.claude.is_empty()
        && settings_file.agy.is_empty()
    {
        return Ok(());
    }
    let target = store_root.join("settings.toml");
    let rendered =
        toml::to_string_pretty(settings_file).map_err(|source| ImportError::SerializeToml {
            path: target.clone(),
            source,
        })?;
    write_store_file(&target, rendered.as_bytes(), report)
}

fn resolve_secret_string_map(
    source_path: &Path,
    field_prefix: &str,
    context_prefix: &str,
    obj: Option<&Map<String, Value>>,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<BTreeMap<String, String>, ImportError> {
    let mut out = BTreeMap::new();
    let Some(map) = obj else {
        return Ok(out);
    };
    for (k, v) in map {
        if let Some(val_str) = v.as_str()
            && let Some(resolved) = resolve_secret_string(
                source_path,
                &format!("{field_prefix}.{k}"),
                context_prefix,
                Some(k),
                val_str,
                prompter,
                report,
            )?
        {
            out.insert(k.clone(), resolved);
        }
    }
    Ok(out)
}

fn resolve_string_list(
    source_path: &Path,
    field_prefix: &str,
    val: Option<&Value>,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<Vec<String>, ImportError> {
    let mut out = Vec::new();
    let Some(arr) = val.and_then(Value::as_array) else {
        return Ok(out);
    };
    for (idx, item) in arr.iter().enumerate() {
        if let Some(text) = item.as_str()
            && !text.trim().is_empty()
            && let Some(resolved) = resolve_secret_string(
                source_path,
                &format!("{field_prefix}[{idx}]"),
                "POLICY",
                Some(&format!("RULE_{idx}")),
                text,
                prompter,
                report,
            )?
        {
            out.push(resolved);
        }
    }
    Ok(out)
}

fn sanitize_json_to_toml(
    source_path: &Path,
    field_path: &str,
    context_prefix: &str,
    key_hint: Option<&str>,
    val: &Value,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<Option<toml::Value>, ImportError> {
    match val {
        Value::Null => Ok(None),
        Value::Bool(b) => Ok(Some(toml::Value::Boolean(*b))),
        Value::Number(num) => {
            if let Some(i) = num.as_i64() {
                Ok(Some(toml::Value::Integer(i)))
            } else if let Some(f) = num.as_f64() {
                Ok(Some(toml::Value::Float(f)))
            } else {
                Ok(None)
            }
        }
        Value::String(s) => Ok(resolve_secret_string(
            source_path,
            field_path,
            context_prefix,
            key_hint,
            s,
            prompter,
            report,
        )?
        .map(toml::Value::String)),
        Value::Array(items) => {
            let mut out = Vec::new();
            for (idx, item) in items.iter().enumerate() {
                if let Some(converted) = sanitize_json_to_toml(
                    source_path,
                    &format!("{field_path}[{idx}]"),
                    context_prefix,
                    key_hint,
                    item,
                    prompter,
                    report,
                )? {
                    out.push(converted);
                }
            }
            Ok(Some(toml::Value::Array(out)))
        }
        Value::Object(map) => {
            let mut tbl = toml::map::Map::new();
            for (k, v) in map {
                if let Some(converted) = sanitize_json_to_toml(
                    source_path,
                    &format!("{field_path}.{k}"),
                    context_prefix,
                    Some(k),
                    v,
                    prompter,
                    report,
                )? {
                    tbl.insert(k.clone(), converted);
                }
            }
            Ok(Some(toml::Value::Table(tbl)))
        }
    }
}

fn resolve_secret_string(
    source_path: &Path,
    field_path: &str,
    context_prefix: &str,
    key: Option<&str>,
    raw_value: &str,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<Option<String>, ImportError> {
    let Some(detected) = detect_secret_value(context_prefix, key, raw_value) else {
        return Ok(Some(raw_value.to_owned()));
    };

    let candidate = SecretCandidate {
        source_path: source_path.to_path_buf(),
        field_path: field_path.to_owned(),
        suggested_var: detected.suggested_var,
        redacted_preview: detected.redacted_preview,
    };

    match prompter.confirm_secret(&candidate)? {
        SecretDecision::ReplaceWithVar(var_name) => {
            if !is_valid_var_name(&var_name) {
                return Err(ImportError::InvalidVarName { name: var_name });
            }
            let replaced = replace_secret_with_var(raw_value, &var_name);
            report.replaced_secrets.push(ReplacedSecret {
                field_path: field_path.to_owned(),
                var_name,
            });
            Ok(Some(replaced))
        }
        SecretDecision::Skip => {
            report.skipped_secrets.push(SkippedSecret {
                source_path: source_path.to_path_buf(),
                field_path: field_path.to_owned(),
            });
            Ok(None)
        }
    }
}

fn parse_claude_hook_event(raw: &str) -> Option<HookEvent> {
    match raw {
        "SessionStart" => Some(HookEvent::SessionStart),
        "SessionEnd" => Some(HookEvent::SessionEnd),
        "PreToolUse" => Some(HookEvent::PreToolUse),
        "PostToolUse" => Some(HookEvent::PostToolUse),
        _ => None,
    }
}

fn parse_agy_hook_event(raw: &str) -> Option<HookEvent> {
    match raw {
        "SessionStart" => Some(HookEvent::SessionStart),
        "Stop" | "SessionEnd" => Some(HookEvent::SessionEnd),
        "PreToolUse" => Some(HookEvent::PreToolUse),
        "PostToolUse" => Some(HookEvent::PostToolUse),
        _ => None,
    }
}

fn classify_imported_matcher(
    harness: Harness,
    raw_matcher: Option<&str>,
) -> (Option<HookTool>, Option<String>) {
    let Some(raw) = raw_matcher else {
        return (None, None);
    };
    if let Some(tool) = reverse_map_hook_tool(harness, raw) {
        (Some(tool), None)
    } else {
        (None, Some(raw.to_owned()))
    }
}

fn format_claude_hook_command(cmd: &str, args: Option<&Value>) -> String {
    let Some(arr) = args.and_then(Value::as_array) else {
        return cmd.to_owned();
    };
    let mut parts = vec![cmd.to_owned()];
    for item in arr {
        if let Some(s) = item.as_str() {
            if s.contains(' ') || s.contains('\t') {
                parts.push(format!("\"{s}\""));
            } else {
                parts.push(s.to_owned());
            }
        }
    }
    parts.join(" ")
}

fn sanitize_filename_stem(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "imported".to_owned()
    } else {
        trimmed.to_owned()
    }
}
