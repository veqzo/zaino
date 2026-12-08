//! Shared MCP server `${VAR}` scanning and expansion helpers.

use std::collections::BTreeMap;

use zaino_config::{
    ExpansionMode, McpServerConfig, McpServerEntry, SecretError, SecretMap, expand_str,
    push_unique_var_names,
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
