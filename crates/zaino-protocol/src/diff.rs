use serde::{Deserialize, Serialize};

/// List changes from the Workspace merge base.
pub const METHOD_WORKSPACE_DIFF: &str = "workspace.diff";
/// Load one unified patch.
pub const METHOD_WORKSPACE_FILE_DIFF: &str = "workspace.file_diff";

/// Workspace whose changes to list.
#[derive(Debug, Serialize, Deserialize)]
pub struct WorkspaceDiffParams {
    /// Registered Workspace identifier.
    pub workspace_id: String,
}

/// Request one entry from the Workspace diff.
#[derive(Debug, Serialize, Deserialize)]
pub struct FileDiffParams {
    /// Registered Workspace identifier.
    pub workspace_id: String,
    /// Exact repository-relative destination path from the list.
    pub path: String,
}

/// Change since the merge base.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffStatus {
    /// New file.
    Added,
    /// Content or mode changed.
    Modified,
    /// File removed.
    Deleted,
    /// Moved, possibly with edits.
    Renamed,
}

/// File summary. Binary files have no line counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffFile {
    /// Repository-relative path.
    pub path: String,
    /// Source path for a rename.
    pub old_path: Option<String>,
    /// Change kind.
    pub status: DiffStatus,
    /// Inserted lines.
    pub added: Option<u64>,
    /// Deleted lines.
    pub removed: Option<u64>,
    /// Opaque identifier for reusing a patch across refreshes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    /// Reason counts and the patch are unavailable for this entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<String>,
}

/// Read-only patch and current summary.
#[derive(Debug, Serialize, Deserialize)]
pub struct FileDiff {
    /// Entry as of the patch request.
    pub file: DiffFile,
    /// Git unified patch.
    pub patch: String,
    /// Binary sizes in bytes, before and after.
    pub sizes: Option<[u64; 2]>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn renamed_file_keeps_both_paths() -> serde_json::Result<()> {
        let wire =
            json!({"path":"after","old_path":"before","status":"renamed","added":1,"removed":2});
        let file: DiffFile = serde_json::from_value(wire.clone())?;
        assert_eq!(file.status, DiffStatus::Renamed);
        assert_eq!(serde_json::to_value(file)?, wire);
        Ok(())
    }
}
