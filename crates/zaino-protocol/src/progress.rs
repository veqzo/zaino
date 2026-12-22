//! Session Progress reported by the Daemon.

use serde::{Deserialize, Serialize};

/// Current main-plan Step and Ticket binding for a Session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionProgress {
    /// Ticket observed for this Session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<TicketBinding>,
    /// Whether a manual pin controls the binding.
    #[serde(default)]
    pub pinned: bool,
    /// Absent when the plan has no current entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<SessionStep>,
}

/// Ticket observed for a Session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TicketBinding {
    /// Repository in owner/name form.
    pub repo: String,
    /// Issue number in the repository.
    pub number: u64,
    /// Origin of the binding.
    pub source: BindingSource,
}

/// Origin of a Ticket binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BindingSource {
    /// Workspace branch.
    Branch,
    /// Ticket recorded on the Workspace.
    WorkspaceMetadata,
    /// First accepted prompt.
    FirstPrompt,
    /// Assignee added with gh.
    GhClaim,
    /// Comment posted with gh.
    GhComment,
    /// Issue closed with gh.
    GhClose,
    /// Manual Ticket selection.
    Pin,
}

/// First in-progress entry and its position in the complete plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionStep {
    /// One-based position in plan order.
    pub position: usize,
    /// Number of entries in the plan.
    pub count: usize,
    /// Text of the current entry.
    pub text: String,
    /// All entries in Harness order.
    pub entries: Vec<StepEntry>,
}

/// One entry in a Session plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepEntry {
    /// Harness-supplied entry text.
    pub text: String,
    /// Progress of this entry.
    pub status: StepStatus,
}

/// Entry status used by Clients for plan segments.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    /// Completed entry.
    Done,
    /// In-progress entry.
    Current,
    /// Pending entry.
    Rest,
}

/// Returns the replacement checklist from a main ACP plan update.
/// Removal replaces the checklist with an empty list. Other plan IDs belong
/// to separate checklists and must leave the Session's main plan intact.
pub fn main_plan_entries(update: &serde_json::Value) -> Option<&[serde_json::Value]> {
    let entries = match update["sessionUpdate"].as_str()? {
        "plan" => &update["entries"],
        "plan_update"
            if update["plan"]["type"] == "items" && update["plan"]["planId"] == "plan" =>
        {
            &update["plan"]["entries"]
        }
        "plan_removed" if update["planId"] == "plan" => return Some(&[]),
        _ => return None,
    };
    entries.as_array().map(Vec::as_slice)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ticket_sources_round_trip_in_progress() -> serde_json::Result<()> {
        for source in [
            "branch",
            "workspace_metadata",
            "first_prompt",
            "gh_claim",
            "gh_comment",
            "gh_close",
            "pin",
        ] {
            let json = json!({"binding":{"repo":"octo/project","number":42,"source":source},"pinned":source == "pin"});
            let progress: SessionProgress = serde_json::from_value(json.clone())?;
            assert_eq!(serde_json::to_value(progress)?, json);
        }
        Ok(())
    }
}
