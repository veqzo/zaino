//! MCP server entries (`~/.zaino/mcp/*.toml`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::frontmatter::RoutingFilter;

use super::{StructuredStoreError, validate_routing};

/// Transport protocol for an MCP server entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum McpTransport {
    /// Local command spawned over stdio.
    Stdio,
    /// Remote Streamable HTTP endpoint.
    Http,
    /// Legacy HTTP+SSE endpoint.
    Sse,
}

/// Transport-specific configuration for a Store MCP server (`mcp/<name>.toml`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpServerConfig {
    /// Local stdio subprocess MCP server.
    Stdio {
        /// Executable or launcher command.
        command: String,
        /// Positional CLI arguments.
        args: Vec<String>,
        /// Environment variables passed to the MCP process.
        env: BTreeMap<String, String>,
    },
    /// Streamable HTTP remote MCP server.
    Http {
        /// Endpoint URL.
        url: String,
        /// Optional HTTP request headers.
        headers: BTreeMap<String, String>,
    },
    /// Legacy SSE remote MCP server.
    Sse {
        /// Endpoint URL.
        url: String,
        /// Optional HTTP request headers.
        headers: BTreeMap<String, String>,
    },
}

/// Parsed MCP server entry from `~/.zaino/mcp/<name>.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerEntry {
    /// File name including `.toml` extension.
    pub file_name: String,
    /// Server key derived from filename stem.
    pub name: String,
    /// Store-relative POSIX path (`"mcp/<name>.toml"`).
    pub store_path: String,
    /// Routing filters (`harnesses`, `roles`, `machines`).
    pub routing: RoutingFilter,
    /// Whether this MCP server is enabled (`true` by default).
    pub enabled: bool,
    /// Validated transport configuration.
    pub config: McpServerConfig,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMcpServer {
    harnesses: Option<Vec<String>>,
    roles: Option<Vec<String>>,
    machines: Option<Vec<String>>,
    enabled: Option<bool>,
    transport: Option<McpTransport>,
    command: Option<String>,
    args: Option<Vec<String>>,
    env: Option<BTreeMap<String, String>>,
    url: Option<String>,
    headers: Option<BTreeMap<String, String>>,
}

pub(super) fn parse_mcp_entry(
    file_name: &str,
    name: &str,
    store_path: &str,
    raw: &str,
) -> Result<McpServerEntry, StructuredStoreError> {
    let parsed: RawMcpServer = toml::from_str(raw)?;
    let routing = validate_routing(parsed.harnesses, parsed.roles, parsed.machines)?;
    let enabled = parsed.enabled.unwrap_or(true);

    let transport = match parsed.transport {
        Some(explicit) => explicit,
        None => match (parsed.command.is_some(), parsed.url.is_some()) {
            (true, false) => McpTransport::Stdio,
            (false, true) => McpTransport::Http,
            (true, true) => return Err(StructuredStoreError::AmbiguousMcpTransport),
            (false, false) => return Err(StructuredStoreError::MissingMcpTransport),
        },
    };

    let config = match transport {
        McpTransport::Stdio => {
            if parsed.url.is_some() || parsed.headers.is_some() {
                return Err(StructuredStoreError::InvalidMcpConfig {
                    transport: "stdio",
                    detail: "cannot set `url` or `headers`",
                });
            }
            let command = parsed
                .command
                .as_deref()
                .map(str::trim)
                .filter(|val| !val.is_empty())
                .ok_or(StructuredStoreError::InvalidMcpConfig {
                    transport: "stdio",
                    detail: "requires a non-empty `command`",
                })?
                .to_owned();
            McpServerConfig::Stdio {
                command,
                args: parsed.args.unwrap_or_default(),
                env: parsed.env.unwrap_or_default(),
            }
        }
        McpTransport::Http | McpTransport::Sse => {
            let transport_name = match transport {
                McpTransport::Http => "http",
                McpTransport::Sse => "sse",
                McpTransport::Stdio => unreachable!(),
            };
            if parsed.command.is_some() || parsed.args.is_some() || parsed.env.is_some() {
                return Err(StructuredStoreError::InvalidMcpConfig {
                    transport: transport_name,
                    detail: "cannot set `command`, `args`, or `env`",
                });
            }
            let url = parsed
                .url
                .as_deref()
                .map(str::trim)
                .filter(|val| !val.is_empty())
                .ok_or(StructuredStoreError::InvalidMcpConfig {
                    transport: transport_name,
                    detail: "requires a non-empty `url`",
                })?
                .to_owned();
            let headers = parsed.headers.unwrap_or_default();
            match transport {
                McpTransport::Http => McpServerConfig::Http { url, headers },
                McpTransport::Sse => McpServerConfig::Sse { url, headers },
                McpTransport::Stdio => unreachable!(),
            }
        }
    };

    Ok(McpServerEntry {
        file_name: file_name.to_owned(),
        name: name.to_owned(),
        store_path: store_path.to_owned(),
        routing,
        enabled,
        config,
    })
}
