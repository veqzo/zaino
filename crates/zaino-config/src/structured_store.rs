//! Structured TOML Store entries (`mcp/`, `roles/`, `lineups/`, `policies/`, `hooks/`, `settings.toml`).

mod hooks;
mod lineups;
mod mcp;
mod policies;
mod roles;
mod settings;

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::Path;

use thiserror::Error;

use crate::frontmatter::RoutingFilter;
use crate::markdown_store::{
    MarkdownStore, StoreLoadError, dir_exists_or_missing, ensure_store_root_exists,
    load_markdown_store, metadata_no_symlink, optional_metadata_no_symlink, os_name_to_utf8,
    path_to_posix,
};
use crate::{MachineNameError, StoreRoot};

pub use hooks::{HookCommand, HookEntry, HookEvent, HookMatcher, HookTool, ScriptHookCommand};
pub use lineups::{LineupEntry, LineupRoleAssignment};
pub use mcp::{McpServerConfig, McpServerEntry, McpTransport};
pub use policies::{PolicyEntry, PolicyMode, ResolvedPolicy, builtin_policies};
pub use roles::{RoleEntry, SkillsMode};
pub use settings::{MachineSettingsOverride, ResolvedSettings, StoreSettings};

/// Complete sorted snapshot of structured TOML Store entries and hook scripts.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StructuredStore {
    /// MCP server entries from `mcp/*.toml` in sorted filename order.
    pub mcp_servers: Vec<McpServerEntry>,
    /// Role definitions from `roles/*.toml` in sorted filename order.
    pub roles: Vec<RoleEntry>,
    /// Lineup definitions from `lineups/*.toml` in sorted filename order.
    pub lineups: Vec<LineupEntry>,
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
    /// Resolves `id` from `roles/<id>.toml`.
    pub fn resolve_role(&self, id: &str) -> Option<&RoleEntry> {
        self.roles.iter().find(|role| role.id == id)
    }

    /// Resolves `id` from `lineups/<id>.toml`.
    pub fn resolve_lineup(&self, id: &str) -> Option<&LineupEntry> {
        self.lineups.iter().find(|lineup| lineup.id == id)
    }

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
    /// Settings table names must match a registered Harness.
    #[error("unknown settings section `{0}`")]
    UnknownSettingsSection(String),
    /// `settings.toml` declared a key owned by `policies/` or `hooks/`.
    #[error(
        "`{section}.{key}` cannot be declared in `settings.toml` because Zaino owns `{key}` via policies/hooks"
    )]
    ReservedSettingKey {
        /// Settings section path.
        section: String,
        /// Reserved key (`"permissions"` or `"hooks"`).
        key: String,
    },
    /// The settings environment was not a table of string values.
    #[error("`{section}.env` must be a table mapping variable names to strings")]
    InvalidSettingsEnv {
        /// Settings section path.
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
    /// A Role definition set `policy` to an empty string.
    #[error("`policy` in role definition cannot be empty")]
    EmptyRolePolicy,
    /// A Lineup definition contained an empty required field.
    #[error("field `{field}` in lineup definition cannot be empty")]
    EmptyLineupField {
        /// TOML field path.
        field: &'static str,
    },
    /// A Usage warning threshold exceeded the maximum percentage.
    #[error("Usage thresholds must be integers from 0 through 100")]
    InvalidUsageThreshold,
    /// A fallback must identify another Lineup in the same Store.
    #[error("Lineup `{lineup}` has invalid fallback {fallback:?}: expected another Lineup ID")]
    InvalidFallback {
        /// Source Lineup ID.
        lineup: String,
        /// Invalid target ID.
        fallback: String,
    },
}

/// Loads both Markdown and structured TOML entries from `root`.
pub fn load_store(root: &StoreRoot, harness_ids: &[&str]) -> Result<StoreSnapshot, StoreLoadError> {
    let markdown = load_markdown_store(root)?;
    let structured = load_structured_store(root, harness_ids)?;
    Ok(StoreSnapshot {
        markdown,
        structured,
    })
}

/// Loads one command-bearing Store file (`hooks/<name>.toml`, `mcp/<name>.toml` or
/// `settings.toml`) on its own, so a broken neighbor cannot hide it. A hook also gets the
/// names of the Store hook scripts. Any other path yields an empty store.
pub fn load_command_file(
    root: &StoreRoot,
    store_path: &str,
    harness_ids: &[&str],
) -> Result<StructuredStore, StoreLoadError> {
    let root_path = root.as_path();
    let mut store = StructuredStore::default();
    match store_path.split_once('/') {
        Some(("hooks", file_name)) => {
            store.hooks = vec![load_toml_file(
                root_path,
                "hooks",
                file_name,
                hooks::parse_hook_entry,
            )?];
            store.hook_scripts = load_hook_scripts(&root_path.join("hooks").join("scripts"))?;
        }
        Some(("mcp", file_name)) => {
            store.mcp_servers = vec![load_toml_file(
                root_path,
                "mcp",
                file_name,
                mcp::parse_mcp_entry,
            )?];
        }
        None if store_path == "settings.toml" => {
            store.settings = load_settings_file(&root_path.join(store_path), harness_ids)?;
        }
        _ => {}
    }
    Ok(store)
}

fn load_toml_file<T, F>(
    root: &Path,
    subdir: &str,
    file_name: &str,
    parser: F,
) -> Result<T, StoreLoadError>
where
    F: Fn(&str, &str, &str, &str) -> Result<T, StructuredStoreError>,
{
    let path = root.join(subdir).join(file_name);
    metadata_no_symlink(&path)?;
    let name = file_name.strip_suffix(".toml").unwrap_or(file_name);
    let store_path = format!("{subdir}/{file_name}");
    let raw = std::fs::read_to_string(&path)
        .map_err(|source| StoreLoadError::ReadFile { path, source })?;
    parser(file_name, name, &store_path, &raw)
        .map_err(|source| StoreLoadError::Structured { store_path, source })
}

/// Loads only the Store Lineup definitions, in filename order.
pub fn load_lineups(root: &StoreRoot) -> Result<Vec<LineupEntry>, StoreLoadError> {
    let root = root.as_path();
    ensure_store_root_exists(root)?;
    let entries = load_toml_dir(root, "lineups", lineups::parse_lineup_entry)?;
    let ids: BTreeSet<_> = entries.iter().map(|entry| entry.id.as_str()).collect();
    for entry in &entries {
        if let Some(fallback) = &entry.fallback
            && (fallback.is_empty() || fallback == &entry.id || !ids.contains(fallback.as_str()))
        {
            return Err(StoreLoadError::Structured {
                store_path: entry.store_path.clone(),
                source: StructuredStoreError::InvalidFallback {
                    lineup: entry.id.clone(),
                    fallback: fallback.clone(),
                },
            });
        }
    }
    Ok(entries)
}

/// Loads and validates `mcp/*.toml`, `policies/*.toml`, `hooks/*.toml`, `hooks/scripts/`, and `settings.toml`.
pub fn load_structured_store(
    root: &StoreRoot,
    harness_ids: &[&str],
) -> Result<StructuredStore, StoreLoadError> {
    let root_path = root.as_path();
    ensure_store_root_exists(root_path)?;

    let mcp_servers = load_toml_dir(root_path, "mcp", mcp::parse_mcp_entry)?;
    let roles = load_toml_dir(root_path, "roles", roles::parse_role_entry)?;
    let lineups = load_lineups(root)?;
    let policies = load_toml_dir(root_path, "policies", policies::parse_policy_entry)?;
    let hooks = load_toml_dir(root_path, "hooks", hooks::parse_hook_entry)?;
    let hook_scripts = load_hook_scripts(&root_path.join("hooks").join("scripts"))?;
    let settings = load_settings_file(&root_path.join("settings.toml"), harness_ids)?;

    Ok(StructuredStore {
        mcp_servers,
        roles,
        lineups,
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

fn load_settings_file(
    path: &Path,
    harness_ids: &[&str],
) -> Result<Option<StoreSettings>, StoreLoadError> {
    if optional_metadata_no_symlink(path)?.is_none() {
        return Ok(None);
    }

    let raw = std::fs::read_to_string(path).map_err(|source| StoreLoadError::ReadFile {
        path: path.to_path_buf(),
        source,
    })?;

    settings::parse_settings_toml(&raw, harness_ids)
        .map(Some)
        .map_err(|source| StoreLoadError::Structured {
            store_path: "settings.toml".to_owned(),
            source,
        })
}

pub(super) fn validate_routing(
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

pub(super) fn validate_non_empty_items(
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
