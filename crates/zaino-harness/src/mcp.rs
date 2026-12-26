//! Shared MCP server `${VAR}` scanning and expansion helpers.

use std::collections::BTreeMap;

use serde_json::{Map, Value};
use zaino_config::{
    ExpansionMode, McpServerConfig, McpServerEntry, SecretError, SecretMap, expand_str,
    push_unique_var_names, scan_var_names,
};

use crate::{EntryGenerationError, Harness};

pub(crate) enum ExpandedMcp {
    Stdio {
        command: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
    },
    Http {
        url: String,
        headers: BTreeMap<String, String>,
    },
    Sse {
        url: String,
        headers: BTreeMap<String, String>,
    },
}

#[derive(Clone, Copy)]
pub(crate) enum McpJsonFormat {
    WithRemoteTransportType,
    WithoutRemoteTransportType,
}

/// Store MCP definition for approval, before any Machine-local expansion.
pub fn mcp_approval_template(config: &McpServerConfig) -> Value {
    use serde_json::json;

    match config {
        McpServerConfig::Stdio { command, args, env } => {
            json!({"command": command, "args": args, "env": env})
        }
        McpServerConfig::Http { url, headers } => {
            json!({"type": "http", "url": url, "headers": headers})
        }
        McpServerConfig::Sse { url, headers } => {
            json!({"type": "sse", "url": url, "headers": headers})
        }
    }
}

pub(crate) fn mcp_to_json(expanded: ExpandedMcp, format: McpJsonFormat) -> Value {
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
                obj.insert("env".to_owned(), string_map_to_json(env));
            }
        }
        ExpandedMcp::Http { url, headers } => {
            insert_remote_fields(&mut obj, "http", url, headers, format);
        }
        ExpandedMcp::Sse { url, headers } => {
            insert_remote_fields(&mut obj, "sse", url, headers, format);
        }
    }
    Value::Object(obj)
}

fn insert_remote_fields(
    obj: &mut Map<String, Value>,
    transport_type: &str,
    url: String,
    headers: BTreeMap<String, String>,
    format: McpJsonFormat,
) {
    if matches!(format, McpJsonFormat::WithRemoteTransportType) {
        obj.insert("type".to_owned(), Value::String(transport_type.to_owned()));
    }
    obj.insert("url".to_owned(), Value::String(url));
    if !headers.is_empty() {
        obj.insert("headers".to_owned(), string_map_to_json(headers));
    }
}

fn string_map_to_json(src: BTreeMap<String, String>) -> Value {
    Value::Object(
        src.into_iter()
            .map(|(k, v)| (k, Value::String(v)))
            .collect(),
    )
}

pub(crate) fn expand_mcp_entry(
    entry: &McpServerEntry,
    secrets: &SecretMap,
    mode: ExpansionMode,
    harness: Harness,
) -> Result<(ExpandedMcp, bool), EntryGenerationError> {
    let mut missing = Vec::new();
    let mut substituted = false;

    let expanded = match &entry.config {
        McpServerConfig::Stdio { command, args, env } => {
            let cmd = expand_collecting(command, secrets, mode, &mut missing, &mut substituted);
            let exp_args = args
                .iter()
                .map(|arg| expand_collecting(arg, secrets, mode, &mut missing, &mut substituted))
                .collect();
            let exp_env = env
                .iter()
                .map(|(k, v)| {
                    let val = expand_collecting(v, secrets, mode, &mut missing, &mut substituted);
                    (k.clone(), val)
                })
                .collect();
            ExpandedMcp::Stdio {
                command: cmd,
                args: exp_args,
                env: exp_env,
            }
        }
        McpServerConfig::Http { url, headers } => {
            let exp_url = expand_collecting(url, secrets, mode, &mut missing, &mut substituted);
            let exp_headers =
                expand_string_map(headers, secrets, mode, &mut missing, &mut substituted);
            ExpandedMcp::Http {
                url: exp_url,
                headers: exp_headers,
            }
        }
        McpServerConfig::Sse { url, headers } => {
            let exp_url = expand_collecting(url, secrets, mode, &mut missing, &mut substituted);
            let exp_headers =
                expand_string_map(headers, secrets, mode, &mut missing, &mut substituted);
            ExpandedMcp::Sse {
                url: exp_url,
                headers: exp_headers,
            }
        }
    };

    if missing.is_empty() {
        Ok((expanded, substituted))
    } else {
        Err(EntryGenerationError {
            harness,
            store_path: entry.store_path.clone(),
            entry: format!("mcpServers.{}", entry.name),
            source: SecretError::MissingVars { names: missing },
        })
    }
}

pub(crate) fn collect_mcp_dotenv_only_vars(
    entry: &McpServerEntry,
    secrets: &SecretMap,
) -> Vec<String> {
    let mut vars = Vec::new();
    let collect_from = |input: &str, vars: &mut Vec<String>| {
        let dotenv_vars = scan_var_names(input)
            .into_iter()
            .filter(|name| secrets.is_dotenv_only(name));
        push_unique_var_names(vars, dotenv_vars);
    };

    match &entry.config {
        McpServerConfig::Stdio { command, args, env } => {
            collect_from(command, &mut vars);
            for arg in args {
                collect_from(arg, &mut vars);
            }
            for val in env.values() {
                collect_from(val, &mut vars);
            }
        }
        McpServerConfig::Http { url, headers } | McpServerConfig::Sse { url, headers } => {
            collect_from(url, &mut vars);
            for val in headers.values() {
                collect_from(val, &mut vars);
            }
        }
    }
    vars
}

pub(crate) fn expand_collecting(
    input: &str,
    secrets: &SecretMap,
    mode: ExpansionMode,
    missing: &mut Vec<String>,
    substituted: &mut bool,
) -> String {
    match expand_str(input, secrets, mode) {
        Ok(expanded) => {
            *substituted |= expanded.substituted;
            expanded.text
        }
        Err(SecretError::MissingVars { names }) => {
            push_unique_var_names(missing, names);
            input.to_owned()
        }
    }
}

fn expand_string_map(
    src: &BTreeMap<String, String>,
    secrets: &SecretMap,
    mode: ExpansionMode,
    missing: &mut Vec<String>,
    substituted: &mut bool,
) -> BTreeMap<String, String> {
    src.iter()
        .map(|(k, v)| {
            let expanded = expand_collecting(v, secrets, mode, missing, substituted);
            (k.clone(), expanded)
        })
        .collect()
}

pub(crate) type ParseMcp =
    fn(&[u8], &str) -> Result<serde_json::Map<String, Value>, serde_json::Error>;

pub(crate) fn parse_json_servers(
    bytes: &[u8],
    section: &str,
) -> Result<serde_json::Map<String, Value>, serde_json::Error> {
    let mut document: serde_json::Map<String, Value> = serde_json::from_slice(bytes)?;
    match document.remove(section) {
        None | Some(Value::Null) => Ok(serde_json::Map::new()),
        Some(value) => serde_json::from_value(value),
    }
}

impl crate::Harness {
    /// Section recorded in the ownership manifest for MCP entries.
    pub const fn mcp_section(self) -> &'static str {
        self.adapter().mcp_section
    }

    /// Returns only server definitions, keyed by native name.
    pub fn parse_native_mcp(
        self,
        bytes: &[u8],
    ) -> Result<serde_json::Map<String, Value>, serde_json::Error> {
        (self.adapter().parse_mcp)(bytes, self.mcp_section())
    }
}
