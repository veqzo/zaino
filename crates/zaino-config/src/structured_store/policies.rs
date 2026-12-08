//! Permission policies (`~/.zaino/policies/*.toml` and built-in defaults).

use serde::{Deserialize, Serialize};

use super::{StructuredStoreError, validate_non_empty_items};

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

pub(super) fn parse_policy_entry(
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
