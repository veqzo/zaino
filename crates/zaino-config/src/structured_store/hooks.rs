//! Hook definitions (`~/.zaino/hooks/*.toml`) and relative script validation.

use serde::{Deserialize, Serialize};

use crate::frontmatter::RoutingFilter;

use super::{StructuredStoreError, validate_routing};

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

pub(super) fn parse_hook_entry(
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
