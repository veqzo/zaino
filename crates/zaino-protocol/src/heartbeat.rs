//! Machine-local Heartbeats. All times are Unix seconds.
use serde::{Deserialize, Serialize};

/// Create operation for Heartbeats.
pub const METHOD_HEARTBEAT_CREATE: &str = "heartbeat.create";
/// List operation for Heartbeats.
pub const METHOD_HEARTBEAT_LIST: &str = "heartbeat.list";
/// Pause operation for Heartbeats.
pub const METHOD_HEARTBEAT_PAUSE: &str = "heartbeat.pause";
/// Resume operation for Heartbeats.
pub const METHOD_HEARTBEAT_RESUME: &str = "heartbeat.resume";
/// Delete operation for Heartbeats.
pub const METHOD_HEARTBEAT_DELETE: &str = "heartbeat.delete";
/// History operation for Heartbeats.
pub const METHOD_HEARTBEAT_HISTORY: &str = "heartbeat.history";

/// Rule for a wake-up.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeTrigger {
    /// Five fields, evaluated in Daemon local time.
    Cron(String),
    /// Absolute one-shot time.
    At(i64),
    /// Wake when the Session Harness recovers from an exhausted Usage window.
    OnUsageLimitReset,
}

/// Parameters for heartbeat.create.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeartbeatCreate {
    /// Existing Session to wake.
    pub session_id: String,
    /// Saved text sent on each run.
    pub prompt: String,
    /// Wake-up rule.
    pub trigger: TimeTrigger,
    /// Maximum number of submitted prompts.
    pub max_runs: u32,
}

/// Parameters for pause, resume, delete and history.
#[derive(Serialize, Deserialize)]
pub struct HeartbeatId {
    /// Daemon-assigned identifier.
    pub id: String,
}

/// Create, pause, resume and delete return one item. List returns an array.
#[derive(Clone, Serialize, Deserialize)]
pub struct Heartbeat {
    /// Daemon-assigned identifier.
    pub id: String,
    /// Saved configuration.
    pub config: HeartbeatCreate,
    /// Next tick, absent for a spent one-shot or while waiting for a reset.
    pub next_run: Option<i64>,
    /// Submitted prompts including unresolved attempts after a crash.
    pub runs: u32,
    /// A reason disables delivery until resumed.
    pub pause_reason: Option<String>,
}

/// One entry in the history array.
#[derive(Clone, Serialize, Deserialize)]
pub struct HeartbeatRun {
    /// Scheduled time of this attempt.
    pub scheduled_at: i64,
    /// Result of prompt admission.
    pub outcome: RunOutcome,
    /// Why an unattended action could not proceed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<DenialReason>,
}

/// Fail-closed unattended permission decisions.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DenialReason {
    /// Native approvals can bypass the Daemon.
    UnsafeHarness,
    /// The Harness did not accept asking mode.
    AskingModeUnavailable,
    /// A tool requested interactive approval.
    InteractivePermissionRequired,
}

/// Delivery status.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    /// Reserved before delivery. A crash can leave delivery uncertain.
    Pending,
    /// Accepted by the Session.
    Submitted,
    /// A turn or an action required an unavailable approval.
    Refused,
    /// Session was busy.
    SkippedBusy,
    /// Session no longer exists.
    Missing,
    /// Session was archived.
    Archived,
    /// Prompt admission failed.
    Failed,
}
