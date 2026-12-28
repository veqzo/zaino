use super::SessionDto;
use serde::{Deserialize, Serialize};

/// Parameters for `session.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionListParams {
    /// Optional Workspace filter.
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Whether to include archived Sessions.
    #[serde(default)]
    pub include_archived: bool,
}

impl SessionListParams {
    /// All Sessions for the Client's Workspace model and palette.
    pub fn all() -> Self {
        Self {
            workspace_id: None,
            include_archived: true,
        }
    }
}

/// Result returned by `session.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionListResult {
    /// Last nonempty ACP model choices per Harness, independent of list filters.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub model_catalogs: std::collections::BTreeMap<String, Vec<String>>,
    /// Matching Sessions.
    pub sessions: Vec<SessionDto>,
}
