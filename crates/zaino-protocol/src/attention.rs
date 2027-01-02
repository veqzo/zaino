//! Session attention notification types shared between Daemon and Clients.

use serde::{Deserialize, Serialize};

/// Session transition that needs user attention.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionKind {
    /// A permission decision is pending.
    NeedsYou,
    /// The turn finished.
    Completed,
    /// The Session failed.
    Error,
}

/// Identity and cause of a live Session notice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionAttention {
    /// Session on the sending Daemon.
    pub session_id: String,
    /// Sequence of the associated state change.
    pub seq: u64,
    /// Reason to notify.
    pub kind: AttentionKind,
    /// Set when a Schedule request of this Session waits for the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule_request: Option<String>,
}
