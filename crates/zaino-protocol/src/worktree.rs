use serde::{Deserialize, Serialize};

use crate::WorkspaceDto;

/// Create a managed worktree and run its setup script, if declared.
pub const METHOD_WORKSPACE_CREATE_WORKTREE: &str = "workspace.create_worktree";
/// Archive a managed worktree and its Sessions.
pub const METHOD_WORKSPACE_ARCHIVE: &str = "workspace.archive";
/// Run the repository's check script.
pub const METHOD_WORKSPACE_RUN_SCRIPT: &str = "workspace.run_script";
/// Cancel an accepted Workspace operation.
pub const METHOD_WORKSPACE_CANCEL_OPERATION: &str = "workspace.cancel_operation";
/// A Workspace was created or archived, or creation failed.
pub const NOTIFY_WORKSPACE_CHANGED: &str = "workspace.changed";
/// The result of `workspace.list` or `session.list` changed. No parameters.
/// A change of only `latest_seq` or `updated_at_ms` is not announced.
pub const NOTIFY_LISTS_CHANGED: &str = "lists.changed";
/// An output chunk or the terminal result of a Workspace script.
pub const NOTIFY_SCRIPT_OUTPUT: &str = "script.output";

/// Parameters for worktree creation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceCreateWorktreeParams {
    /// Source Workspace identifier.
    pub workspace_id: String,
    /// Local branch name.
    pub branch: String,
    /// Create the branch at the source's HEAD. Otherwise use an existing local branch.
    #[serde(default)]
    pub new_branch: bool,
}

/// Parameters for archiving a worktree Workspace.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceArchiveParams {
    /// Managed Workspace identifier.
    pub workspace_id: String,
    /// The caller confirmed removal of uncommitted changes.
    #[serde(default)]
    pub force: bool,
    /// Worktree revision returned by the Daemon when it requested confirmation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation: Option<String>,
}

/// Parameters for running a Workspace's check script.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceRunScriptParams {
    /// Workspace identifier.
    pub workspace_id: String,
}

/// Receipt for a background Workspace operation, also used to cancel it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceOperation {
    /// Identifier echoed by notifications for this operation.
    pub operation_id: String,
}

/// Lifecycle notification for a Workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceChangedNotification {
    /// Creation operation, when applicable.
    pub operation_id: Option<String>,
    /// Workspace identifier (the source if creation failed).
    pub workspace_id: String,
    /// Created Workspace, or the archived Workspace's former metadata.
    pub workspace: Option<WorkspaceDto>,
    /// Whether this notification confirms archival.
    pub archived: bool,
    /// Reason creation failed, if applicable.
    pub error: Option<String>,
}

/// Repository script selected by the Daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceScript {
    /// Automatically run after creation.
    Setup,
    /// Run on request.
    Check,
}

/// Stream or outcome of a Workspace script.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScriptOutputEvent {
    /// The script process started. Sent before any output, so that a silent
    /// script can be shown and cancelled. Older Daemons do not send it.
    Started,
    /// Standard output chunk.
    Stdout {
        /// UTF-8 output, with replacement characters for invalid bytes.
        text: String,
    },
    /// Standard error chunk.
    Stderr {
        /// UTF-8 output, with replacement characters for invalid bytes.
        text: String,
    },
    /// Terminal outcome, sent once per script run.
    Finished {
        /// Process exit code when available.
        exit_code: Option<i32>,
        /// Failure reason if execution did not complete normally.
        error: Option<String>,
    },
}

/// Notification carrying a Workspace script event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptOutputNotification {
    /// Background operation that owns this script.
    pub operation_id: String,
    /// Workspace where the script ran.
    pub workspace_id: String,
    /// Script selected for execution.
    pub script: WorkspaceScript,
    /// Output chunk or terminal outcome.
    #[serde(flatten)]
    pub event: ScriptOutputEvent,
}
