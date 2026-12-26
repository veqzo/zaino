//! MCP server config import and collision-safe TOML writing.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use zaino_harness::{FilePermissions, Harness, ImportLayout};

use super::super::markdown::read_optional_utf8;
use super::super::{
    ImportError, ImportReport, ImportSource, OverwriteMode, SecretPrompter, write_store_file,
};

use super::sanitize_filename_stem;
use super::secrets::{resolve_secret_string, resolve_secret_string_map};

#[derive(Debug, Clone)]
struct ImportedMcp {
    harnesses: Option<Vec<String>>,
    enabled: bool,
    transport: &'static str,
    command: Option<String>,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    url: Option<String>,
    headers: BTreeMap<String, String>,
}

impl ImportedMcp {
    fn into_toml_doc(self) -> McpTomlFile {
        McpTomlFile {
            harnesses: self.harnesses,
            enabled: self.enabled,
            transport: self.transport.to_owned(),
            command: self.command,
            args: self.args,
            url: self.url,
            env: self.env,
            headers: self.headers,
        }
    }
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

pub(super) fn import_all_mcp(
    imports: &[(Harness, ImportLayout)],
    store_root: &Path,
    overwrite: OverwriteMode,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let mut groups = Vec::new();
    for (harness, layout) in imports {
        let path = &layout.mcp_config;
        let entries = match read_optional_utf8(path)? {
            Some(raw) => parse_mcp_servers(path, &raw, *harness, prompter, report)?,
            None => BTreeMap::new(),
        };
        groups.push((*harness, entries));
    }
    let mut used_stems = HashSet::new();
    while let Some((harness, entries)) = groups.pop() {
        for (name, entry) in entries {
            let mut matches = Vec::new();
            for (other_harness, servers) in &mut groups {
                if let Some(other) = servers.remove(&name) {
                    matches.push((*other_harness, other));
                }
            }
            matches.push((harness, entry));
            if matches.len() > 1
                && matches
                    .iter()
                    .all(|(_, entry)| mcp_configs_equal(&matches[0].1, entry))
            {
                let (_, mut shared) = matches.remove(0);
                shared.harnesses = None;
                write_mcp_toml(
                    store_root,
                    &name,
                    shared,
                    &mut used_stems,
                    overwrite,
                    report,
                )?;
                continue;
            }
            let variants = matches.len() > 1;
            for (harness, mut entry) in matches {
                entry.harnesses = Some(vec![harness.as_str().to_owned()]);
                let stem = if variants {
                    format!("{name}-{harness}")
                } else {
                    name.clone()
                };
                write_mcp_toml(store_root, &stem, entry, &mut used_stems, overwrite, report)?;
            }
        }
    }
    Ok(())
}

pub(in crate::import) fn import_mcp_file(
    source: ImportSource<'_>,
    store_root: &Path,
    harness: Harness,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let raw = source.text()?;
    let servers = parse_mcp_servers(source.path, raw, harness, prompter, report)?;
    let mut used_stems = HashSet::new();
    for (name, mcp) in servers {
        write_single_mcp_toml(store_root, &name, mcp, harness, &mut used_stems, report)?;
    }
    Ok(())
}

fn mcp_configs_equal(left: &ImportedMcp, right: &ImportedMcp) -> bool {
    left.enabled == right.enabled
        && left.transport == right.transport
        && left.command == right.command
        && left.args == right.args
        && left.env == right.env
        && left.url == right.url
        && left.headers == right.headers
}

fn mcp_toml_configs_equal(left: &McpTomlFile, right: &McpTomlFile) -> bool {
    left.enabled == right.enabled
        && left.transport == right.transport
        && left.command == right.command
        && left.args == right.args
        && left.env == right.env
        && left.url == right.url
        && left.headers == right.headers
}

fn parse_mcp_servers(
    source_path: &Path,
    raw: &str,
    harness: Harness,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<BTreeMap<String, ImportedMcp>, ImportError> {
    if raw.trim().is_empty() {
        return Ok(BTreeMap::new());
    }
    let servers_obj =
        harness
            .parse_native_mcp(raw.as_bytes())
            .map_err(|source| ImportError::ParseJson {
                path: source_path.to_path_buf(),
                source,
            })?;

    let mut out = BTreeMap::new();
    for (name, entry_val) in &servers_obj {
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
    let section = harness.mcp_section();
    let explicit_type = obj.get("type").and_then(Value::as_str);
    let enabled = obj.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    if let Some(raw_cmd) = obj.get("command").and_then(Value::as_str) {
        let Some(command) = resolve_secret_string(
            source_path,
            &format!("{section}.{name}.command"),
            name,
            Some("COMMAND"),
            raw_cmd,
            prompter,
            report,
        )?
        else {
            return Ok(None);
        };

        let Some(args) = resolve_command_args(source_path, name, section, obj, prompter, report)?
        else {
            return Ok(None);
        };

        let env = resolve_secret_string_map(
            source_path,
            &format!("{section}.{name}.env"),
            name,
            obj.get("env").and_then(Value::as_object),
            prompter,
            report,
        )?;

        warn_unsupported_mcp_fields(
            report,
            name,
            obj,
            &["type", "command", "args", "env", "enabled"],
        );

        return Ok(Some(ImportedMcp {
            harnesses: Some(vec![harness.as_str().to_owned()]),
            enabled,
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
            &format!("{section}.{name}.url"),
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
            &format!("{section}.{name}.headers"),
            name,
            obj.get("headers").and_then(Value::as_object),
            prompter,
            report,
        )?;

        warn_unsupported_mcp_fields(report, name, obj, &["type", "url", "headers", "enabled"]);

        let transport = if explicit_type == Some("sse") {
            "sse"
        } else {
            "http"
        };

        return Ok(Some(ImportedMcp {
            harnesses: Some(vec![harness.as_str().to_owned()]),
            enabled,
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

fn warn_unsupported_mcp_fields(
    report: &mut ImportReport,
    name: &str,
    obj: &Map<String, Value>,
    supported: &[&str],
) {
    let unsupported: Vec<&str> = obj
        .keys()
        .map(String::as_str)
        .filter(|key| !supported.contains(key))
        .collect();
    if !unsupported.is_empty() {
        report.warnings.push(format!(
            "MCP server `{name}` has fields unsupported by the Store that were skipped: {}",
            unsupported.join(", ")
        ));
    }
}

fn write_mcp_toml(
    store_root: &Path,
    name: &str,
    mcp: ImportedMcp,
    used_stems: &mut HashSet<String>,
    overwrite: OverwriteMode,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let stem = allocate_unique_stem(&sanitize_filename_stem(name), used_stems);
    write_mcp_doc_to_stem(store_root, &stem, &mcp.into_toml_doc(), overwrite, report)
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
        return write_mcp_doc_to_stem(
            store_root,
            &stem,
            &mcp.into_toml_doc(),
            OverwriteMode::Overwrite,
            report,
        );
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
            return write_mcp_doc_to_stem(
                store_root,
                &base_stem,
                &new_doc,
                OverwriteMode::Overwrite,
                report,
            );
        }

        if mcp_toml_configs_equal(&existing, &new_doc) {
            existing.harnesses = None;
            used_stems.insert(base_stem.clone());
            return write_mcp_doc_to_stem(
                store_root,
                &base_stem,
                &existing,
                OverwriteMode::Overwrite,
                report,
            );
        }

        if let Some(other_tag) = existing
            .harnesses
            .as_deref()
            .and_then(|h| (h.len() == 1).then(|| h[0].clone()))
        {
            let other_stem = allocate_unique_stem(&format!("{base_stem}-{other_tag}"), used_stems);
            write_mcp_doc_to_stem(
                store_root,
                &other_stem,
                &existing,
                OverwriteMode::Overwrite,
                report,
            )?;
            fs::remove_file(&existing_path).map_err(|source| ImportError::WriteFile {
                path: existing_path.clone(),
                source,
            })?;
            report.removed_files.push(existing_path.clone());
        }
        let new_stem = allocate_unique_stem(&format!("{base_stem}-{harness_tag}"), used_stems);
        return write_mcp_doc_to_stem(
            store_root,
            &new_stem,
            &new_doc,
            OverwriteMode::Overwrite,
            report,
        );
    }

    used_stems.insert(base_stem.clone());
    write_mcp_doc_to_stem(
        store_root,
        &base_stem,
        &mcp.into_toml_doc(),
        OverwriteMode::Overwrite,
        report,
    )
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
    overwrite: OverwriteMode,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let target = store_root.join("mcp").join(format!("{stem}.toml"));
    let rendered = toml::to_string_pretty(doc).map_err(|source| ImportError::SerializeToml {
        path: target.clone(),
        source,
    })?;
    write_store_file(
        store_root,
        &target,
        rendered.as_bytes(),
        FilePermissions::UserOnly,
        overwrite,
        report,
    )
}

fn is_secret_cli_flag(flag: &str) -> bool {
    flag.strip_prefix("--")
        .is_some_and(zaino_config::is_secret_key_name)
}

fn flag_secret_key_hint(flag: &str) -> &str {
    flag.trim_start_matches('-')
}

fn resolve_command_args(
    source_path: &Path,
    name: &str,
    section: &str,
    obj: &Map<String, Value>,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<Option<Vec<String>>, ImportError> {
    let mut args = Vec::new();
    if let Some(raw_args) = obj.get("args").and_then(Value::as_array) {
        let mut prev_secret_flag: Option<&str> = None;
        for (idx, item) in raw_args.iter().enumerate() {
            let Some(arg_str) = item.as_str() else {
                continue;
            };
            let field_path = format!("{section}.{name}.args[{idx}]");
            if let Some((flag, value)) = arg_str.split_once('=')
                && is_secret_cli_flag(flag)
            {
                prev_secret_flag = None;
                let key_hint = flag_secret_key_hint(flag);
                let Some(resolved_val) = resolve_secret_string(
                    source_path,
                    &field_path,
                    name,
                    Some(key_hint),
                    value,
                    prompter,
                    report,
                )?
                else {
                    return Ok(None);
                };
                args.push(format!("{flag}={resolved_val}"));
                continue;
            }

            let key_hint = if let Some(prev_flag) = prev_secret_flag.take()
                && !arg_str.starts_with('-')
            {
                flag_secret_key_hint(prev_flag).to_owned()
            } else {
                format!("ARG_{idx}")
            };

            if !arg_str.contains('=') && is_secret_cli_flag(arg_str) {
                prev_secret_flag = Some(arg_str);
            }

            let Some(resolved) = resolve_secret_string(
                source_path,
                &field_path,
                name,
                Some(&key_hint),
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
    Ok(Some(args))
}
