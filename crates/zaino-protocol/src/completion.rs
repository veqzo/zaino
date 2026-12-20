use serde::{Deserialize, Serialize};

/// Search a registered Workspace for composer suggestions.
pub const METHOD_COMPLETE_PATHS: &str = "complete.paths";
/// Completion watch switched to degraded mode (partial watch or watch limit).
pub const NOTIFY_COMPLETE_PATHS_DEGRADED: &str = "complete.paths.degraded";

/// Payload for [`NOTIFY_COMPLETE_PATHS_DEGRADED`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletePathsDegradedNotification {
    /// Registered Workspace ID whose completion index is degraded.
    pub workspace_id: String,
}

/// Only the fragment after the at sign leaves the Client.
#[derive(Debug, Serialize, Deserialize)]
pub struct CompletePathsParams {
    /// Registered Workspace ID.
    pub workspace_id: String,
    /// Empty lists the first entries. Null releases this socket's Workspace index.
    pub query: Option<String>,
}

/// A bounded set of Workspace entries.
#[derive(Debug, Serialize, Deserialize)]
pub struct CompletePathsResult {
    /// At most 50 entries, ordered by relative path.
    pub paths: Vec<PathCompletion>,
}

/// One selectable Workspace entry.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PathCompletion {
    /// Relative path with forward slashes.
    pub path: String,
    /// Entry kind.
    pub kind: PathKind,
}

/// Kind of Workspace entry.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PathKind {
    /// File in the checkout.
    File,
    /// Directory containing indexed files.
    Directory,
}

/// A selected path in a prompt, sorted by position with no overlaps.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptPath {
    /// UTF-8 byte offset within the prompt.
    pub start: usize,
    /// Exact relative path inserted at that offset.
    pub path: String,
}
