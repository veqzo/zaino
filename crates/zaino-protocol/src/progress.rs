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
    /// Last GitHub read for the binding.
    #[serde(flatten)]
    pub github: TicketSnapshot,
    /// Absent when the plan has no current entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<SessionStep>,
}

/// Data from the most recent refresh of a bound Ticket.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TicketSnapshot {
    /// Last known Ticket, cleared when GitHub reports not found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket: Option<TicketData>,
    /// A failed refresh left last-known data in use.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
    /// Time of the last successful read, in Unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_updated_ms: Option<u64>,
    /// Recovery reason for the last failed refresh.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_reason: Option<TicketError>,
}

/// Read-only Ticket fields used by Session Progress.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TicketData {
    /// Bound issue title.
    pub title: String,
    /// Bound issue state.
    pub state: TicketState,
    /// Parent Spec when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spec: Option<ParentSpec>,
    /// Child count when the bound issue itself has children.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub counts: Option<SpecCounts>,
}

/// GitHub issue state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TicketState {
    /// Open issue.
    Open,
    /// Closed issue.
    Closed,
}

/// Parent Spec in the issue hierarchy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParentSpec {
    /// Issue number.
    pub number: u64,
    /// Issue title.
    pub title: String,
    /// Child progress.
    #[serde(flatten)]
    pub counts: SpecCounts,
}

/// Spec child completion totals.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecCounts {
    /// Closed children.
    pub closed: u64,
    /// All children.
    pub total: u64,
}

/// Credential and service failures safe to send to a Client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketError {
    /// GitHub CLI executable was absent.
    GhMissing,
    /// No usable credential for the host.
    GhNotSignedIn,
    /// GitHub rejected the reread credential.
    CredentialRejected,
    /// Ticket is unavailable to this account.
    NotFound,
    /// GitHub limited requests.
    RateLimited,
    /// Service or transport failure.
    Network,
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

/// Refresh the bound Ticket and return the current Session Progress.
pub const METHOD_SESSION_PROGRESS_REFRESH: &str = "session.progress.refresh";
/// Replace the reporting connection's sidebar Session list.
pub const METHOD_SESSION_PROGRESS_SHOWN: &str = "session.progress.shown";

/// Sessions currently listed by this Client.
#[derive(Debug, Serialize, Deserialize)]
pub struct ShownSessionsParams {
    /// Complete replacement list of Session identifiers.
    pub session_ids: Vec<String>,
}

/// Progress after a manual refresh.
#[derive(Debug, Serialize, Deserialize)]
pub struct RefreshProgressResult {
    /// Current progress, absent when the Session has no signals.
    pub progress: Option<SessionProgress>,
}

/// Set a manual Ticket binding.
pub const METHOD_SESSION_PROGRESS_PIN: &str = "session.progress.pin";
/// Restore the observed Ticket binding.
pub const METHOD_SESSION_PROGRESS_UNPIN: &str = "session.progress.unpin";
/// GitHub could not find the requested Ticket.
pub const UNKNOWN_TICKET: i32 = -32006;

/// A manual binding request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PinProgressParams {
    /// Session to update.
    pub session_id: String,
    /// Explicit null suppresses all observed bindings.
    #[serde(deserialize_with = "Option::deserialize")]
    pub ticket: Option<String>,
}

/// Parse a complete Ticket reference. Bare numbers need a Workspace repository.
pub fn parse_ticket_reference(input: &str) -> Option<(Option<&str>, u64)> {
    let (repo, number) = if let Some(path) = input.strip_prefix("https://github.com/") {
        let (repo, n) = path.split_once("/issues/")?;
        (Some(repo), n.strip_suffix('/').unwrap_or(n))
    } else if let Some(n) = input.strip_prefix('#') {
        (None, n)
    } else {
        let (repo, n) = input.split_once('#')?;
        (Some(repo), n)
    };
    if let Some(repo) = repo {
        let (owner, name) = repo.split_once('/')?;
        if owner.is_empty()
            || owner.len() > 39
            || owner.starts_with('-')
            || owner.ends_with('-')
            || owner.contains("--")
            || !owner
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || matches!(name, "" | "." | "..")
            || name.len() > 100
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        {
            return None;
        }
    }
    if !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((repo, number.parse().ok().filter(|n| *n > 0)?))
}

#[test]
fn rejects_malformed_references() {
    for input in [
        "#0",
        "a/b/c#1",
        "a/..#1",
        "-a/b#1",
        "a//b#1",
        "https://github.com.evil/a/b/issues/1",
        "https://github.com/a/b/issues/1/foo",
        "https://github.com/a/b/pull/1",
    ] {
        assert!(parse_ticket_reference(input).is_none(), "{input}");
    }
}
