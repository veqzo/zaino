//! Lineup definitions (`~/.zaino/lineups/*.toml`) mapping Roles to Harnesses and models.

use std::collections::BTreeMap;

use serde::Deserialize;

use super::StructuredStoreError;

/// One Role assignment inside a [`LineupEntry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineupRoleAssignment {
    /// Target Harness identifier.
    pub harness: String,
    /// Optional model identifier for this Role in the Lineup.
    pub model: Option<String>,
}

/// Parsed Lineup definition from `~/.zaino/lineups/<name>.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineupEntry {
    /// File name including `.toml` extension.
    pub file_name: String,
    /// Lineup identifier derived from filename stem.
    pub id: String,
    /// Store-relative POSIX path (`"lineups/<name>.toml"`).
    pub store_path: String,
    /// Human-readable display name.
    pub name: String,
    /// Optional Lineup description.
    pub description: String,
    /// Optional fallback Lineup ID used in Usage limit suggestions.
    pub fallback: Option<String>,
    /// Usage warning thresholds by Harness and window ID.
    pub thresholds: BTreeMap<String, BTreeMap<String, u8>>,
    /// Per-Role Harness and model assignments keyed by Role identifier.
    pub roles: BTreeMap<String, LineupRoleAssignment>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLineup {
    name: Option<String>,
    #[serde(default)]
    description: String,
    fallback: Option<String>,
    #[serde(default)]
    thresholds: BTreeMap<String, BTreeMap<String, u8>>,
    #[serde(default)]
    roles: BTreeMap<String, RawLineupRoleAssignment>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLineupRoleAssignment {
    harness: String,
    model: Option<String>,
}

pub(super) fn parse_lineup_entry(
    file_name: &str,
    id: &str,
    store_path: &str,
    raw: &str,
) -> Result<LineupEntry, StructuredStoreError> {
    let parsed: RawLineup = toml::from_str(raw)?;
    if parsed
        .thresholds
        .values()
        .flatten()
        .any(|(_, &percent)| percent > 100)
    {
        return Err(StructuredStoreError::InvalidUsageThreshold);
    }
    let fallback = parsed.fallback.as_deref().map(str::trim).map(str::to_owned);
    if fallback.as_deref() == Some("") {
        return Err(StructuredStoreError::EmptyLineupField { field: "fallback" });
    }
    let name = parsed
        .name
        .as_deref()
        .map(str::trim)
        .filter(|val| !val.is_empty())
        .unwrap_or(id)
        .to_owned();

    let mut roles = BTreeMap::new();
    for (role_id, assignment) in parsed.roles {
        let trimmed_role = role_id.trim();
        if trimmed_role.is_empty() {
            return Err(StructuredStoreError::EmptyLineupField { field: "roles" });
        }
        let harness = assignment.harness.trim();
        if harness.is_empty() {
            return Err(StructuredStoreError::EmptyLineupField {
                field: "roles.harness",
            });
        }
        let model = match assignment.model {
            Some(raw_model) => {
                let trimmed_model = raw_model.trim();
                if trimmed_model.is_empty() {
                    return Err(StructuredStoreError::EmptyLineupField {
                        field: "roles.model",
                    });
                }
                Some(trimmed_model.to_owned())
            }
            None => None,
        };
        roles.insert(
            trimmed_role.to_owned(),
            LineupRoleAssignment {
                harness: harness.to_owned(),
                model,
            },
        );
    }

    Ok(LineupEntry {
        file_name: file_name.to_owned(),
        id: id.to_owned(),
        store_path: store_path.to_owned(),
        name,
        description: parsed.description,
        fallback,
        thresholds: parsed.thresholds,
        roles,
    })
}
