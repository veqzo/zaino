//! Role definitions (`~/.zaino/roles/*.toml`) and pure Role item selection.

use serde::{Deserialize, Serialize};

use crate::frontmatter::RoutingFilter;
use crate::{HookEntry, MachineName, McpServerEntry, RuleEntry, SkillEntry};

use super::{StructuredStoreError, validate_non_empty_items};

/// Skill inclusion mode for a [`RoleEntry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillsMode {
    /// Include all skills matching `harnesses`, `machines`, and `roles` unless excluded.
    #[default]
    All,
    /// Only include skills explicitly listed in `include_skills` (and not excluded).
    Explicit,
}

/// Parsed Role definition from `~/.zaino/roles/<name>.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleEntry {
    /// File name including `.toml` extension.
    pub file_name: String,
    /// Role identifier derived from filename stem.
    pub id: String,
    /// Store-relative POSIX path (`"roles/<name>.toml"`).
    pub store_path: String,
    /// Human-readable display name.
    pub name: String,
    /// Optional Role description.
    pub description: String,
    /// Optional permission policy identifier overriding `default_policy`.
    pub policy: Option<String>,
    /// Optional Role-specific instructions counted in `Effective config` preview.
    pub instructions: Option<String>,
    /// Skill inclusion mode (`all` or `explicit`).
    pub skills_mode: SkillsMode,
    /// Rule names or Store paths force-included for this Role.
    pub include_rules: Vec<String>,
    /// Rule names or Store paths force-excluded for this Role (wins over `include_rules`).
    pub exclude_rules: Vec<String>,
    /// Skill names or Store paths force-included for this Role.
    pub include_skills: Vec<String>,
    /// Skill names or Store paths force-excluded for this Role (wins over `include_skills`).
    pub exclude_skills: Vec<String>,
    /// MCP server names or Store paths force-included for this Role.
    pub include_mcp: Vec<String>,
    /// MCP server names or Store paths force-excluded for this Role (wins over `include_mcp`).
    pub exclude_mcp: Vec<String>,
}

impl RoleEntry {
    /// The Daemon's built-in server requires explicit Role selection.
    pub fn includes_orchestration(&self) -> bool {
        let names = ["orchestration", "mcp/orchestration.toml"];
        matches_any(&self.include_mcp, &names) && !matches_any(&self.exclude_mcp, &names)
    }

    /// Evaluates whether a rule is selected for this Role on `harness` and `machine`.
    pub fn selects_rule(&self, rule: &RuleEntry, harness: &str, machine: &MachineName) -> bool {
        self.selects_with_lists(
            &rule.doc.routing,
            harness,
            machine,
            &self.include_rules,
            &self.exclude_rules,
            false,
            &[&rule.name, &rule.file_name, &rule.store_path],
        )
    }

    /// Evaluates whether a skill is selected for this Role on `harness` and `machine`.
    pub fn selects_skill(&self, skill: &SkillEntry, harness: &str, machine: &MachineName) -> bool {
        self.selects_with_lists(
            &skill.doc.routing,
            harness,
            machine,
            &self.include_skills,
            &self.exclude_skills,
            self.skills_mode == SkillsMode::Explicit,
            &[&skill.name, &skill.store_path],
        )
    }

    /// Evaluates whether an MCP server is selected for this Role on `harness` and `machine`.
    pub fn selects_mcp(&self, mcp: &McpServerEntry, harness: &str, machine: &MachineName) -> bool {
        if !mcp.enabled {
            return false;
        }
        self.selects_with_lists(
            &mcp.routing,
            harness,
            machine,
            &self.include_mcp,
            &self.exclude_mcp,
            false,
            &[&mcp.name, &mcp.store_path],
        )
    }

    /// Evaluates whether a hook is selected for this Role on `harness` and `machine`.
    pub fn selects_hook(&self, hook: &HookEntry, harness: &str, machine: &MachineName) -> bool {
        if !hook.enabled {
            return false;
        }
        self.selects_with_lists(
            &hook.routing,
            harness,
            machine,
            &[],
            &[],
            false,
            &[&hook.name, &hook.store_path],
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "pure selection predicate parameterized by item lists and candidates"
    )]
    fn selects_with_lists(
        &self,
        routing: &RoutingFilter,
        harness: &str,
        machine: &MachineName,
        include_list: &[String],
        exclude_list: &[String],
        explicit_mode: bool,
        candidates: &[&str],
    ) -> bool {
        if !routing.matches_harness(harness) || !routing.matches_machine(machine) {
            return false;
        }
        if matches_any(exclude_list, candidates) {
            return false;
        }
        if matches_any(include_list, candidates) {
            return true;
        }
        if explicit_mode {
            return false;
        }
        match routing.roles.as_deref() {
            None => true,
            Some(roles) => roles.iter().any(|role| role == &self.id),
        }
    }
}

fn matches_any(list: &[String], candidates: &[&str]) -> bool {
    list.iter().any(|item| candidates.contains(&item.as_str()))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRole {
    name: Option<String>,
    #[serde(default)]
    description: String,
    policy: Option<String>,
    instructions: Option<String>,
    #[serde(default)]
    skills_mode: SkillsMode,
    #[serde(default)]
    include_rules: Vec<String>,
    #[serde(default)]
    exclude_rules: Vec<String>,
    #[serde(default)]
    include_skills: Vec<String>,
    #[serde(default)]
    exclude_skills: Vec<String>,
    #[serde(default)]
    include_mcp: Vec<String>,
    #[serde(default)]
    exclude_mcp: Vec<String>,
}

pub(super) fn parse_role_entry(
    file_name: &str,
    id: &str,
    store_path: &str,
    raw: &str,
) -> Result<RoleEntry, StructuredStoreError> {
    let parsed: RawRole = toml::from_str(raw)?;
    let name = parsed
        .name
        .as_deref()
        .map(str::trim)
        .filter(|val| !val.is_empty())
        .unwrap_or(id)
        .to_owned();

    let policy = match parsed.policy {
        Some(raw_policy) => {
            let trimmed = raw_policy.trim();
            if trimmed.is_empty() {
                return Err(StructuredStoreError::EmptyRolePolicy);
            }
            Some(trimmed.to_owned())
        }
        None => None,
    };

    let instructions = parsed.instructions.filter(|text| !text.trim().is_empty());

    Ok(RoleEntry {
        file_name: file_name.to_owned(),
        id: id.to_owned(),
        store_path: store_path.to_owned(),
        name,
        description: parsed.description,
        policy,
        instructions,
        skills_mode: parsed.skills_mode,
        include_rules: validate_non_empty_items(parsed.include_rules, "include_rules")?,
        exclude_rules: validate_non_empty_items(parsed.exclude_rules, "exclude_rules")?,
        include_skills: validate_non_empty_items(parsed.include_skills, "include_skills")?,
        exclude_skills: validate_non_empty_items(parsed.exclude_skills, "exclude_skills")?,
        include_mcp: validate_non_empty_items(parsed.include_mcp, "include_mcp")?,
        exclude_mcp: validate_non_empty_items(parsed.exclude_mcp, "exclude_mcp")?,
    })
}
