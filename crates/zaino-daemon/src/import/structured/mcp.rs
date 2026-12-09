//! MCP server config import and collision-safe TOML writing.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use zaino_harness::{FilePermissions, Harness};

use super::super::markdown::read_optional_utf8;
use super::super::{ImportError, ImportReport, OverwriteMode, SecretPrompter, write_store_file};
use super::sanitize_filename_stem;
use super::secrets::{resolve_secret_string, resolve_secret_string_map};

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
    home_dir: &Path,
    store_root: &Path,
    overwrite: OverwriteMode,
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
                write_mcp_toml(
                    store_root,
                    &name,
                    c_mcp,
                    &mut used_stems,
                    overwrite,
                    report,
                )?;
            } else {
                c_mcp.harnesses = Some(vec![Harness::Claude.as_str().to_owned()]);
                a_mcp.harnesses = Some(vec![Harness::Agy.as_str().to_owned()]);
                write_mcp_toml(
                    store_root,
                    &format!("{name}-claude"),
                    c_mcp,
                    &mut used_stems,
                    overwrite,
                    report,
                )?;
                write_mcp_toml(
                    store_root,
                    &format!("{name}-agy"),
                    a_mcp,
                    &mut used_stems,
                    overwrite,
                    report,
                )?;
            }
        } else {
            a_mcp.harnesses = Some(vec![Harness::Agy.as_str().to_owned()]);
            write_mcp_toml(
                store_root,
                &name,
                a_mcp,
                &mut used_stems,
                overwrite,
                report,
            )?;
        }
    }

    for (name, mut c_mcp) in claude_servers {
        c_mcp.harnesses = Some(vec![Harness::Claude.as_str().to_owned()]);
        write_mcp_toml(
            store_root,
            &name,
            c_mcp,
            &mut used_stems,
            overwrite,
            report,
        )?;
    }

    Ok(())
}

pub(super) fn import_mcp_file(
    source_path: &Path,
    store_root: &Path,
    harness: Harness,
    prompter: &mut dyn SecretPrompter,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let Some(raw) = read_optional_utf8(source_path)? else {
        return Ok(());
    };
    let servers = parse_mcp_servers_json(source_path, &raw, harness, prompter, report)?;
    let mut used_stems = HashSet::new();
    for (name, mcp) in servers {
        write_single_mcp_toml(store_root, &name, mcp, harness, &mut used_stems, report)?;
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

fn mcp_toml_configs_equal(left: &McpTomlFile, right: &McpTomlFile) -> bool {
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
            let mut prev_secret_flag: Option<&str> = None;
            for (idx, item) in raw_args.iter().enumerate() {
                if let Some(arg_str) = item.as_str() {
                    let field_path = format!("mcpServers.{name}.args[{idx}]");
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
    if flag == "-p" {
        return true;
    }
    if !flag.starts_with('-') {
        return false;
    }
    let lower = flag.to_ascii_lowercase();
    ["key", "token", "secret", "password", "pass", "auth"]
        .iter()
        .any(|needle| lower.contains(needle))
}

fn flag_secret_key_hint(flag: &str) -> &str {
    if flag == "-p" {
        return "PASSWORD";
    }
    let trimmed = flag.trim_start_matches('-');
    if zaino_config::is_secret_key_name(trimmed) {
        trimmed
    } else {
        "SECRET"
    }
}
