//! Structured TOML Store entries (`mcp/`, `policies/`, `hooks/`, `settings.toml`).

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io::ErrorKind;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};
use thiserror::Error;

use crate::frontmatter::RoutingFilter;
use crate::markdown_store::{
    MarkdownStore, StoreLoadError, dir_exists_or_missing, ensure_store_root_exists,
    load_markdown_store, metadata_no_symlink, os_name_to_utf8, path_to_posix,
};
use crate::{MachineName, MachineNameError, StoreRoot};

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

/// Permission policy mode stored in `policies/<name>.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyMode {
    /// Default prompt-on-edit permission mode.
    Default,
    /// Auto-accept file edits while prompting on commands.
    AcceptEdits,
    /// Routine development commands allowed automatically.
    Auto,
    /// Read-only planning / audit mode.
    Plan,
}

impl PolicyMode {
    /// Returns the Claude Code native `defaultMode` string for `settings.json`.
    pub const fn as_claude_mode(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::AcceptEdits => "acceptEdits",
            Self::Auto => "auto",
            Self::Plan => "plan",
        }
    }
}

/// Parsed permission policy entry from `~/.zaino/policies/<name>.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyEntry {
    /// File name including `.toml` extension.
    pub file_name: String,
    /// Policy identifier derived from filename stem.
    pub id: String,
    /// Store-relative POSIX path (`"policies/<name>.toml"`).
    pub store_path: String,
    /// Human-readable display name.
    pub name: String,
    /// Optional policy description.
    pub description: String,
    /// Base permission mode.
    pub mode: PolicyMode,
    /// Native allow rule patterns.
    pub allow: Vec<String>,
    /// Native ask rule patterns.
    pub ask: Vec<String>,
    /// Native deny rule patterns.
    pub deny: Vec<String>,
}

/// Effective permission policy resolved from either the Store or built-in defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPolicy {
    /// Policy identifier (`"standard-dev"`, `"readonly-audit"`, or custom stem).
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Policy description.
    pub description: String,
    /// Base permission mode.
    pub mode: PolicyMode,
    /// Native allow rule patterns.
    pub allow: Vec<String>,
    /// Native ask rule patterns.
    pub ask: Vec<String>,
    /// Native deny rule patterns.
    pub deny: Vec<String>,
    /// Store-relative path when defined in `policies/`, or `None` for built-in defaults.
    pub store_path: Option<String>,
}

/// Returns the built-in Phase 1 permission policies (`standard-dev` and `readonly-audit`).
pub fn builtin_policies() -> Vec<ResolvedPolicy> {
    vec![
        ResolvedPolicy {
            id: "standard-dev".to_owned(),
            name: "Standard Dev".to_owned(),
            description: "Default development policy in auto permission mode.".to_owned(),
            mode: PolicyMode::Auto,
            allow: Vec::new(),
            ask: Vec::new(),
            deny: Vec::new(),
            store_path: None,
        },
        ResolvedPolicy {
            id: "readonly-audit".to_owned(),
            name: "Read-Only Audit".to_owned(),
            description: "Read-only audit policy in plan permission mode.".to_owned(),
            mode: PolicyMode::Plan,
            allow: Vec::new(),
            ask: Vec::new(),
            deny: Vec::new(),
            store_path: None,
        },
    ]
}

/// Lifecycle event supported by Store hooks (`hooks/<name>.toml`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum HookEvent {
    /// Fires when a session starts.
    SessionStart,
    /// Fires when a session ends (`Stop` in `agy`).
    SessionEnd,
    /// Fires before a tool call runs.
    PreToolUse,
    /// Fires after a tool call completes.
    PostToolUse,
}

/// Abstract cross-Harness tool category translated per Harness by `zaino-harness`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HookTool {
    /// Shell execution tools (`Bash|PowerShell` for Claude, `run_command` for `agy`).
    Shell,
    /// File editing tools (`Edit|Write` for Claude, write/replace tools for `agy`).
    Edit,
    /// Sub-agent invocation tools (`Agent|Task` for Claude only).
    Subagent,
}

/// Tool matcher configured on a Store hook entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookMatcher {
    /// Abstract tool class translated per Harness.
    Tool(HookTool),
    /// Raw native matcher pattern passed through verbatim.
    Raw(String),
}

/// Script-backed hook command pointing into `~/.zaino/hooks/scripts/`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptHookCommand {
    /// Relative path inside `~/.zaino/hooks/scripts/` (using `/` separators).
    pub script: String,
    /// Optional runtime executable (for example `"node"` or `"python3"`).
    #[serde(default)]
    pub runtime: Option<String>,
    /// Arguments passed to the script (`{harness}` replaced per Harness).
    #[serde(default)]
    pub args: Vec<String>,
}

/// Hook command specification from `hooks/<name>.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum HookCommand {
    /// Direct command string.
    Inline(String),
    /// Script command resolved relative to `~/.zaino/hooks/scripts/`.
    Script(ScriptHookCommand),
}

/// Parsed hook entry from `~/.zaino/hooks/<name>.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookEntry {
    /// File name including `.toml` extension.
    pub file_name: String,
    /// Hook identifier derived from filename stem.
    pub name: String,
    /// Store-relative POSIX path (`"hooks/<name>.toml"`).
    pub store_path: String,
    /// Routing filters (`harnesses`, `roles`, `machines`).
    pub routing: RoutingFilter,
    /// Whether this hook is enabled (`true` by default).
    pub enabled: bool,
    /// Lifecycle event trigger.
    pub event: HookEvent,
    /// Optional abstract tool class or raw matcher.
    pub matcher: Option<HookMatcher>,
    /// Optional execution timeout in seconds.
    pub timeout: Option<u64>,
    /// Command definition.
    pub command: HookCommand,
}

/// Machine-specific overrides under `[machines.<name>]` in `settings.toml`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MachineSettingsOverride {
    /// Optional Machine-specific override for `default_policy`.
    pub default_policy: Option<String>,
    /// Machine-specific overrides merged into `[claude]`.
    pub claude: BTreeMap<String, Value>,
    /// Machine-specific overrides merged into `[agy]`.
    pub agy: BTreeMap<String, Value>,
}

/// Parsed `~/.zaino/settings.toml` configuration.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StoreSettings {
    /// Active `default_policy` name (for example `"standard-dev"`).
    pub default_policy: Option<String>,
    /// Explicit Claude Code `settings.json` keys (plus optional `"env"` object).
    pub claude: BTreeMap<String, Value>,
    /// Explicit `agy` `config.json` keys.
    pub agy: BTreeMap<String, Value>,
    /// Per-Machine overrides keyed by validated Machine name string.
    pub machines: BTreeMap<String, MachineSettingsOverride>,
}

/// Settings resolved for a specific [`MachineName`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResolvedSettings {
    /// Resolved `default_policy` identifier, if configured.
    pub default_policy: Option<String>,
    /// Deep-merged Claude Code `settings.json` top-level keys (excluding `permissions`/`hooks`).
    pub claude: BTreeMap<String, Value>,
    /// Deep-merged `agy` `config.json` top-level keys.
    pub agy: BTreeMap<String, Value>,
}

impl StoreSettings {
    /// Resolves base settings combined with `[machines.<machine>.*]` overrides.
    pub fn resolve_for_machine(&self, machine: &MachineName) -> ResolvedSettings {
        let machine_override = self.machines.get(machine.as_str());
        let default_policy = machine_override
            .and_then(|ov| ov.default_policy.as_ref())
            .or(self.default_policy.as_ref())
            .cloned();

        let mut claude = self.claude.clone();
        let mut agy = self.agy.clone();
        if let Some(ov) = machine_override {
            merge_top_level(&mut claude, &ov.claude);
            merge_top_level(&mut agy, &ov.agy);
        }

        ResolvedSettings {
            default_policy,
            claude,
            agy,
        }
    }
}

/// Complete sorted snapshot of structured TOML Store entries and hook scripts.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StructuredStore {
    /// MCP server entries from `mcp/*.toml` in sorted filename order.
    pub mcp_servers: Vec<McpServerEntry>,
    /// Custom permission policies from `policies/*.toml` in sorted filename order.
    pub policies: Vec<PolicyEntry>,
    /// Hook definitions from `hooks/*.toml` in sorted filename order.
    pub hooks: Vec<HookEntry>,
    /// Relative POSIX paths of all files present under `hooks/scripts/`.
    pub hook_scripts: BTreeSet<String>,
    /// Parsed `settings.toml`, or `None` if absent from the Store.
    pub settings: Option<StoreSettings>,
}

impl StructuredStore {
    /// Resolves `id` from `policies/<id>.toml` first, falling back to built-in policies.
    pub fn resolve_policy(&self, id: &str) -> Option<ResolvedPolicy> {
        if let Some(entry) = self.policies.iter().find(|policy| policy.id == id) {
            return Some(ResolvedPolicy {
                id: entry.id.clone(),
                name: entry.name.clone(),
                description: entry.description.clone(),
                mode: entry.mode,
                allow: entry.allow.clone(),
                ask: entry.ask.clone(),
                deny: entry.deny.clone(),
                store_path: Some(entry.store_path.clone()),
            });
        }
        builtin_policies()
            .into_iter()
            .find(|policy| policy.id == id)
    }
}

/// Combined Markdown and structured TOML Store snapshot loaded from `~/.zaino`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StoreSnapshot {
    /// Markdown Store entries (`rules/`, `skills/`, `commands/`, `agents/`).
    pub markdown: MarkdownStore,
    /// Structured TOML Store entries (`mcp/`, `policies/`, `hooks/`, `settings.toml`).
    pub structured: StructuredStore,
}

/// Errors produced when parsing or validating TOML Store files.
#[derive(Debug, Error)]
pub enum StructuredStoreError {
    /// Invalid TOML syntax or unexpected field/type.
    #[error("invalid TOML: {0}")]
    Toml(#[from] toml::de::Error),
    /// A list field (`harnesses`, `roles`, `machines`, `allow`, `ask`, `deny`) contained an empty string.
    #[error("field `{field}` cannot contain empty string items")]
    EmptyListItem {
        /// TOML field name.
        field: &'static str,
    },
    /// MCP server lacked `transport` and neither `command` nor `url` was set.
    #[error("MCP server must declare `transport` or provide either `command` or `url`")]
    MissingMcpTransport,
    /// MCP server omitted `transport` while setting both `command` and `url`.
    #[error(
        "MCP server sets both `command` and `url` without `transport`; specify `transport` explicitly"
    )]
    AmbiguousMcpTransport,
    /// MCP server fields conflicted with its selected transport.
    #[error("MCP server with transport `{transport}` {detail}")]
    InvalidMcpConfig {
        /// Selected or inferred transport name.
        transport: &'static str,
        /// Explanation of the missing or disallowed fields.
        detail: &'static str,
    },
    /// Hook declared both abstract `tool` and raw `matcher`.
    #[error("hook cannot set both `tool` and `matcher`")]
    ConflictingHookMatcher,
    /// Hook timeout must be positive when specified.
    #[error("hook `timeout` must be greater than zero")]
    InvalidHookTimeout,
    /// Hook `command` string or `[command]` fields were empty or unsafe.
    #[error("invalid hook command: {reason}")]
    InvalidHookCommand {
        /// Explanation of the command validation failure.
        reason: &'static str,
    },
    /// `settings.toml` set `default_policy` to an empty string.
    #[error("`default_policy` in `settings.toml` cannot be empty")]
    EmptyDefaultPolicy,
    /// `settings.toml` declared a key owned by `policies/` or `hooks/` inside `[claude]`.
    #[error(
        "`{section}.{key}` cannot be declared in `settings.toml` because Zaino owns `{key}` via policies/hooks"
    )]
    ReservedClaudeSettingKey {
        /// Settings section path (`"claude"` or `"machines.<name>.claude"`).
        section: String,
        /// Reserved key (`"permissions"` or `"hooks"`).
        key: String,
    },
    /// `[claude.env]` or `[machines.<name>.claude.env]` was not a table of string values.
    #[error("`{section}.env` must be a table mapping variable names to strings")]
    InvalidClaudeEnv {
        /// Settings section path (`"claude"` or `"machines.<name>.claude"`).
        section: String,
    },
    /// A TOML floating-point value in `settings.toml` was `NaN` or infinite and cannot convert to JSON.
    #[error("setting `{key}` contains non-finite floating-point value")]
    NonFiniteFloat {
        /// Setting key name.
        key: String,
    },
    /// A `[machines.<name>]` key in `settings.toml` was not a valid Machine name.
    #[error("invalid machine key `{machine}` in `settings.toml`: {source}")]
    InvalidMachineKey {
        /// Offending `[machines.<name>]` key.
        machine: String,
        /// Underlying Machine name validation error.
        #[source]
        source: MachineNameError,
    },
}

/// Loads both Markdown and structured TOML entries from `root`.
pub fn load_store(root: &StoreRoot) -> Result<StoreSnapshot, StoreLoadError> {
    let markdown = load_markdown_store(root)?;
    let structured = load_structured_store(root)?;
    Ok(StoreSnapshot {
        markdown,
        structured,
    })
}

/// Loads and validates `mcp/*.toml`, `policies/*.toml`, `hooks/*.toml`, `hooks/scripts/`, and `settings.toml`.
pub fn load_structured_store(root: &StoreRoot) -> Result<StructuredStore, StoreLoadError> {
    let root_path = root.as_path();
    ensure_store_root_exists(root_path)?;

    let mcp_servers = load_toml_dir(root_path, "mcp", parse_mcp_entry)?;
    let policies = load_toml_dir(root_path, "policies", parse_policy_entry)?;
    let hooks = load_toml_dir(root_path, "hooks", parse_hook_entry)?;
    let hook_scripts = load_hook_scripts(&root_path.join("hooks").join("scripts"))?;
    let settings = load_settings_file(&root_path.join("settings.toml"))?;

    Ok(StructuredStore {
        mcp_servers,
        policies,
        hooks,
        hook_scripts,
        settings,
    })
}

fn load_toml_dir<T, F>(root: &Path, subdir: &str, parser: F) -> Result<Vec<T>, StoreLoadError>
where
    F: Fn(&str, &str, &str, &str) -> Result<T, StructuredStoreError>,
{
    let dir = root.join(subdir);
    if !dir_exists_or_missing(&dir)? {
        return Ok(Vec::new());
    }

    let read_dir = std::fs::read_dir(&dir).map_err(|source| StoreLoadError::ReadDir {
        path: dir.clone(),
        source,
    })?;

    let mut files = Vec::new();
    for item in read_dir {
        let item = item.map_err(|source| StoreLoadError::ReadDir {
            path: dir.clone(),
            source,
        })?;
        let path = item.path();
        let meta = metadata_no_symlink(&path)?;
        if !meta.is_file() || path.extension().and_then(OsStr::to_str) != Some("toml") {
            continue;
        }
        let file_name = os_name_to_utf8(&path, item.file_name())?;
        files.push((file_name, path));
    }

    files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut entries = Vec::with_capacity(files.len());
    for (file_name, path) in files {
        let name = file_name
            .strip_suffix(".toml")
            .unwrap_or(&file_name)
            .to_owned();
        let store_path = format!("{subdir}/{file_name}");
        let raw = std::fs::read_to_string(&path)
            .map_err(|source| StoreLoadError::ReadFile { path, source })?;
        let entry = parser(&file_name, &name, &store_path, &raw)
            .map_err(|source| StoreLoadError::Structured { store_path, source })?;
        entries.push(entry);
    }

    Ok(entries)
}

fn load_hook_scripts(scripts_dir: &Path) -> Result<BTreeSet<String>, StoreLoadError> {
    if !dir_exists_or_missing(scripts_dir)? {
        return Ok(BTreeSet::new());
    }
    let mut out = BTreeSet::new();
    collect_script_paths(scripts_dir, scripts_dir, &mut out)?;
    Ok(out)
}

fn collect_script_paths(
    root: &Path,
    current: &Path,
    out: &mut BTreeSet<String>,
) -> Result<(), StoreLoadError> {
    let read_dir = std::fs::read_dir(current).map_err(|source| StoreLoadError::ReadDir {
        path: current.to_path_buf(),
        source,
    })?;

    for item in read_dir {
        let item = item.map_err(|source| StoreLoadError::ReadDir {
            path: current.to_path_buf(),
            source,
        })?;
        let path = item.path();
        let meta = metadata_no_symlink(&path)?;
        if meta.is_dir() {
            collect_script_paths(root, &path, out)?;
        } else if meta.is_file() {
            let rel = path.strip_prefix(root).unwrap_or(&path);
            let rel_posix = path_to_posix(rel)?;
            out.insert(rel_posix);
        }
    }

    Ok(())
}

fn load_settings_file(path: &Path) -> Result<Option<StoreSettings>, StoreLoadError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(StoreLoadError::SymlinkNotAllowed {
                path: path.to_path_buf(),
            });
        }
        Ok(_) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(StoreLoadError::ReadFile {
                path: path.to_path_buf(),
                source,
            });
        }
    }

    let raw = std::fs::read_to_string(path).map_err(|source| StoreLoadError::ReadFile {
        path: path.to_path_buf(),
        source,
    })?;

    parse_settings_toml(&raw)
        .map(Some)
        .map_err(|source| StoreLoadError::Structured {
            store_path: "settings.toml".to_owned(),
            source,
        })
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

fn parse_mcp_entry(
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

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPolicy {
    name: Option<String>,
    #[serde(default)]
    description: String,
    mode: PolicyMode,
    #[serde(default)]
    allow: Vec<String>,
    #[serde(default)]
    ask: Vec<String>,
    #[serde(default)]
    deny: Vec<String>,
}

fn parse_policy_entry(
    file_name: &str,
    id: &str,
    store_path: &str,
    raw: &str,
) -> Result<PolicyEntry, StructuredStoreError> {
    let parsed: RawPolicy = toml::from_str(raw)?;
    let name = parsed
        .name
        .as_deref()
        .map(str::trim)
        .filter(|val| !val.is_empty())
        .unwrap_or(id)
        .to_owned();

    Ok(PolicyEntry {
        file_name: file_name.to_owned(),
        id: id.to_owned(),
        store_path: store_path.to_owned(),
        name,
        description: parsed.description,
        mode: parsed.mode,
        allow: validate_non_empty_items(parsed.allow, "allow")?,
        ask: validate_non_empty_items(parsed.ask, "ask")?,
        deny: validate_non_empty_items(parsed.deny, "deny")?,
    })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHook {
    harnesses: Option<Vec<String>>,
    roles: Option<Vec<String>>,
    machines: Option<Vec<String>>,
    enabled: Option<bool>,
    event: HookEvent,
    tool: Option<HookTool>,
    matcher: Option<String>,
    timeout: Option<u64>,
    command: HookCommand,
}

fn parse_hook_entry(
    file_name: &str,
    name: &str,
    store_path: &str,
    raw: &str,
) -> Result<HookEntry, StructuredStoreError> {
    let parsed: RawHook = toml::from_str(raw)?;
    let routing = validate_routing(parsed.harnesses, parsed.roles, parsed.machines)?;
    let enabled = parsed.enabled.unwrap_or(true);

    if parsed.tool.is_some() && parsed.matcher.is_some() {
        return Err(StructuredStoreError::ConflictingHookMatcher);
    }
    let matcher = match (parsed.tool, parsed.matcher) {
        (Some(tool), None) => Some(HookMatcher::Tool(tool)),
        (None, Some(raw_matcher)) => Some(HookMatcher::Raw(raw_matcher)),
        (None, None) => None,
        (Some(_), Some(_)) => return Err(StructuredStoreError::ConflictingHookMatcher),
    };

    if parsed.timeout == Some(0) {
        return Err(StructuredStoreError::InvalidHookTimeout);
    }

    let command = validate_hook_command(parsed.command)?;

    Ok(HookEntry {
        file_name: file_name.to_owned(),
        name: name.to_owned(),
        store_path: store_path.to_owned(),
        routing,
        enabled,
        event: parsed.event,
        matcher,
        timeout: parsed.timeout,
        command,
    })
}

fn validate_hook_command(cmd: HookCommand) -> Result<HookCommand, StructuredStoreError> {
    match cmd {
        HookCommand::Inline(text) => {
            if text.trim().is_empty() {
                return Err(StructuredStoreError::InvalidHookCommand {
                    reason: "inline `command` string cannot be empty",
                });
            }
            Ok(HookCommand::Inline(text))
        }
        HookCommand::Script(mut spec) => {
            spec.script = normalize_relative_script_path(&spec.script)?;
            if let Some(runtime) = &spec.runtime
                && runtime.trim().is_empty()
            {
                return Err(StructuredStoreError::InvalidHookCommand {
                    reason: "`command.runtime` cannot be empty when specified",
                });
            }
            Ok(HookCommand::Script(spec))
        }
    }
}

fn normalize_relative_script_path(raw: &str) -> Result<String, StructuredStoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(StructuredStoreError::InvalidHookCommand {
            reason: "`command.script` cannot be empty",
        });
    }
    if trimmed.starts_with(['/', '\\']) || has_windows_drive_prefix(trimmed) {
        return Err(StructuredStoreError::InvalidHookCommand {
            reason: "`command.script` must be relative to `hooks/scripts/`",
        });
    }
    let normalized = trimmed.replace('\\', "/");
    let mut parts = Vec::new();
    for part in normalized.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err(StructuredStoreError::InvalidHookCommand {
                reason: "`command.script` contains invalid relative path segments",
            });
        }
        parts.push(part);
    }
    Ok(parts.join("/"))
}

fn has_windows_drive_prefix(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStoreSettings {
    default_policy: Option<String>,
    #[serde(default)]
    claude: toml::map::Map<String, toml::Value>,
    #[serde(default)]
    agy: toml::map::Map<String, toml::Value>,
    #[serde(default)]
    machines: BTreeMap<String, RawMachineSettingsOverride>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMachineSettingsOverride {
    default_policy: Option<String>,
    #[serde(default)]
    claude: toml::map::Map<String, toml::Value>,
    #[serde(default)]
    agy: toml::map::Map<String, toml::Value>,
}

fn parse_settings_toml(raw: &str) -> Result<StoreSettings, StructuredStoreError> {
    let parsed: RawStoreSettings = toml::from_str(raw)?;
    let default_policy = normalize_optional_policy(parsed.default_policy)?;
    let claude = convert_claude_section("claude", parsed.claude)?;
    let agy = convert_toml_table(parsed.agy)?;

    let mut machines = BTreeMap::new();
    for (machine_key, ov) in parsed.machines {
        let validated = MachineName::new(&machine_key).map_err(|source| {
            StructuredStoreError::InvalidMachineKey {
                machine: machine_key.clone(),
                source,
            }
        })?;
        let machine_policy = normalize_optional_policy(ov.default_policy)?;
        let claude_section = format!("machines.{}.claude", validated.as_str());
        let claude_ov = convert_claude_section(&claude_section, ov.claude)?;
        let agy_ov = convert_toml_table(ov.agy)?;
        machines.insert(
            validated.as_str().to_owned(),
            MachineSettingsOverride {
                default_policy: machine_policy,
                claude: claude_ov,
                agy: agy_ov,
            },
        );
    }

    Ok(StoreSettings {
        default_policy,
        claude,
        agy,
        machines,
    })
}

fn normalize_optional_policy(raw: Option<String>) -> Result<Option<String>, StructuredStoreError> {
    let Some(policy) = raw else {
        return Ok(None);
    };
    let trimmed = policy.trim();
    if trimmed.is_empty() {
        return Err(StructuredStoreError::EmptyDefaultPolicy);
    }
    Ok(Some(trimmed.to_owned()))
}

fn convert_claude_section(
    section: &str,
    table: toml::map::Map<String, toml::Value>,
) -> Result<BTreeMap<String, Value>, StructuredStoreError> {
    let converted = convert_toml_table(table)?;
    for reserved in ["permissions", "hooks"] {
        if converted.contains_key(reserved) {
            return Err(StructuredStoreError::ReservedClaudeSettingKey {
                section: section.to_owned(),
                key: reserved.to_owned(),
            });
        }
    }
    if let Some(env_val) = converted.get("env") {
        let Some(env_obj) = env_val.as_object() else {
            return Err(StructuredStoreError::InvalidClaudeEnv {
                section: section.to_owned(),
            });
        };
        if !env_obj.values().all(Value::is_string) {
            return Err(StructuredStoreError::InvalidClaudeEnv {
                section: section.to_owned(),
            });
        }
    }
    Ok(converted)
}

fn convert_toml_table(
    table: toml::map::Map<String, toml::Value>,
) -> Result<BTreeMap<String, Value>, StructuredStoreError> {
    let mut out = BTreeMap::new();
    for (k, v) in table {
        let converted = toml_to_json(&k, v)?;
        out.insert(k, converted);
    }
    Ok(out)
}

fn toml_to_json(key: &str, value: toml::Value) -> Result<Value, StructuredStoreError> {
    match value {
        toml::Value::String(text) => Ok(Value::String(text)),
        toml::Value::Integer(num) => Ok(Value::Number(Number::from(num))),
        toml::Value::Float(num) => {
            let Some(json_num) = Number::from_f64(num) else {
                return Err(StructuredStoreError::NonFiniteFloat {
                    key: key.to_owned(),
                });
            };
            Ok(Value::Number(json_num))
        }
        toml::Value::Boolean(flag) => Ok(Value::Bool(flag)),
        toml::Value::Datetime(dt) => Ok(Value::String(dt.to_string())),
        toml::Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(toml_to_json(key, item)?);
            }
            Ok(Value::Array(out))
        }
        toml::Value::Table(table) => {
            let mut out = Map::with_capacity(table.len());
            for (k, v) in table {
                let converted = toml_to_json(&k, v)?;
                out.insert(k, converted);
            }
            Ok(Value::Object(out))
        }
    }
}

fn merge_top_level(dst: &mut BTreeMap<String, Value>, src: &BTreeMap<String, Value>) {
    for (key, val) in src {
        match (dst.get_mut(key), val) {
            (Some(Value::Object(dst_obj)), Value::Object(src_obj)) => {
                merge_json_objects(dst_obj, src_obj);
            }
            _ => {
                dst.insert(key.clone(), val.clone());
            }
        }
    }
}

fn merge_json_objects(dst: &mut Map<String, Value>, src: &Map<String, Value>) {
    for (key, val) in src {
        match (dst.get_mut(key), val) {
            (Some(Value::Object(dst_obj)), Value::Object(src_obj)) => {
                merge_json_objects(dst_obj, src_obj);
            }
            _ => {
                dst.insert(key.clone(), val.clone());
            }
        }
    }
}

fn validate_routing(
    harnesses: Option<Vec<String>>,
    roles: Option<Vec<String>>,
    machines: Option<Vec<String>>,
) -> Result<RoutingFilter, StructuredStoreError> {
    Ok(RoutingFilter {
        harnesses: harnesses
            .map(|list| validate_non_empty_items(list, "harnesses"))
            .transpose()?,
        roles: roles
            .map(|list| validate_non_empty_items(list, "roles"))
            .transpose()?,
        machines: machines
            .map(|list| validate_non_empty_items(list, "machines"))
            .transpose()?,
    })
}

fn validate_non_empty_items(
    items: Vec<String>,
    field: &'static str,
) -> Result<Vec<String>, StructuredStoreError> {
    let mut cleaned = Vec::with_capacity(items.len());
    for item in items {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            return Err(StructuredStoreError::EmptyListItem { field });
        }
        cleaned.push(trimmed.to_owned());
    }
    Ok(cleaned)
}
