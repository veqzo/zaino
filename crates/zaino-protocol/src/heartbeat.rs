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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeTrigger {
    /// Five fields, evaluated in the configured time zone.
    Cron(String),
    /// Absolute one-shot time.
    At(i64),
    /// Wake when the Session Harness recovers from an exhausted Usage window.
    OnUsageLimitReset,
}

/// Validate a user-supplied trigger mode before saving it.
pub fn validate_trigger_mode(mode: Option<&str>) -> Result<(), &'static str> {
    if mode.is_some_and(|id| {
        id.trim().is_empty() || id.len() > 256 || id.chars().any(char::is_control)
    }) {
        return Err("Enter a nonblank mode ID of at most 256 bytes without control characters.");
    }
    Ok(())
}

/// Parameters for heartbeat.create.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeartbeatCreate {
    /// IANA time zone for cron. Defaults to Daemon local time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    /// Harness mode ID for the trigger Session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Existing Session to wake.
    pub session_id: String,
    /// Saved text sent on each run.
    pub prompt: String,
    /// Wake-up rule.
    pub trigger: TimeTrigger,
    /// Maximum number of submitted prompts.
    pub max_runs: u32,
}

/// Replace a trigger configuration, preserving its identity and history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TriggerUpdate<T> {
    /// Daemon-assigned identifier.
    pub id: String,
    /// Complete replacement configuration.
    pub config: T,
}

/// Replace a Heartbeat configuration.
pub const METHOD_HEARTBEAT_UPDATE: &str = "heartbeat.update";
/// Replace a Schedule configuration.
pub const METHOD_SCHEDULE_UPDATE: &str = "schedule.update";
/// Replace a PR Watch configuration.
pub const METHOD_PR_WATCH_UPDATE: &str = "pr_watch.update";

/// Parameters for pause, resume, delete and history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeartbeatId {
    /// Daemon-assigned identifier.
    pub id: String,
}

/// Usage event that a trigger is waiting for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum UsageWait {
    /// No Usage limit has been observed yet.
    Limit {
        /// Harness monitored by the trigger.
        harness: String,
    },
    /// An exhausted Harness must regain capacity.
    Reset {
        /// Harness that reported the limit.
        harness: String,
        /// Latest reported reset, or null when unknown.
        resets_at_epoch_seconds: Option<u64>,
    },
}

/// Create, pause, resume and delete return one item. List returns an array.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Heartbeat<T = HeartbeatCreate> {
    /// Daemon-assigned identifier.
    pub id: String,
    /// Saved configuration.
    pub config: T,
    /// Next tick, absent for a spent one-shot or while waiting for a reset.
    pub next_run: Option<i64>,
    /// Submitted prompts including unresolved attempts after a crash.
    pub runs: u32,
    /// A reason disables delivery until resumed.
    pub pause_reason: Option<String>,
    /// Current wait, computed for list responses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_wait: Option<UsageWait>,
    /// Name of the client that created this trigger, when recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    /// Pull request title for PR Watches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Pull request state for PR Watches (`open`, `merged`, `closed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_state: Option<PrState>,
    /// Most recent sanitized `gh` error for PR Watches, cleared on success.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<PrWatchError>,
    /// Newest history entry, set for list responses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run: Option<HeartbeatRun>,
}

/// Notification broadcast when a Heartbeat, Schedule, or PR Watch is created.
pub const NOTIFY_TRIGGER_CREATED: &str = "trigger.created";

/// Trigger updated. Carries the same fields as `trigger.created`.
pub const NOTIFY_TRIGGER_UPDATED: &str = "trigger.updated";
/// Trigger paused. Carries the same fields as `trigger.created`.
pub const NOTIFY_TRIGGER_PAUSED: &str = "trigger.paused";
/// Trigger resumed. Carries the same fields as `trigger.created`.
pub const NOTIFY_TRIGGER_RESUMED: &str = "trigger.resumed";
/// Trigger deleted. Carries the same fields as `trigger.created`.
pub const NOTIFY_TRIGGER_DELETED: &str = "trigger.deleted";
/// Trigger run started. Carries the same fields as `trigger.created`.
pub const NOTIFY_TRIGGER_RUN_STARTED: &str = "trigger.run_started";
/// Trigger run ended. Carries the same fields as `trigger.created`.
pub const NOTIFY_TRIGGER_RUN_ENDED: &str = "trigger.run_ended";

/// Identity shared by trigger lifecycle notifications.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriggerCreatedNotification {
    /// Trigger kind: `"heartbeat"`, `"schedule"`, `"pr_watch"`, or `"schedule_request"`.
    pub kind: String,
    /// Daemon-assigned identifier.
    pub id: String,
    /// Name of the client that created this trigger, when recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
}

/// One entry in the history array.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeartbeatRun {
    /// Scheduled time of this attempt.
    pub scheduled_at: i64,
    /// Result of prompt admission.
    pub outcome: RunOutcome,
    /// Workspace and Session created for a Schedule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<ScheduleResult>,
    /// Why an unattended action could not proceed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<DenialReason>,
    /// Cancellation reason when a run was stopped before completion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancelled_reason: Option<String>,
    /// Failure reason when a Schedule run did not start or complete.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<String>,
}

/// Fail-closed unattended permission decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DenialReason {
    /// The Harness did not offer, accept or keep the required mode.
    #[serde(alias = "unsafe_harness", alias = "asking_mode_unavailable")]
    ModeUnavailable,
    /// A tool requested interactive approval.
    InteractivePermissionRequired,
}

/// Delivery status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    /// One-shot elapsed while the Daemon was offline.
    Missed,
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

/// Create operation for Schedules.
pub const METHOD_SCHEDULE_CREATE: &str = "schedule.create";
/// List operation for Schedules.
pub const METHOD_SCHEDULE_LIST: &str = "schedule.list";
/// Pause operation for Schedules.
pub const METHOD_SCHEDULE_PAUSE: &str = "schedule.pause";
/// Resume operation for Schedules.
pub const METHOD_SCHEDULE_RESUME: &str = "schedule.resume";
/// Delete operation for Schedules.
pub const METHOD_SCHEDULE_DELETE: &str = "schedule.delete";
/// History operation for Schedules.
pub const METHOD_SCHEDULE_HISTORY: &str = "schedule.history";
/// List pending Schedule requests waiting for approval.
pub const METHOD_SCHEDULE_REQUEST_LIST: &str = "schedule.request.list";
/// Approve a pending Schedule request.
pub const METHOD_SCHEDULE_REQUEST_APPROVE: &str = "schedule.request.approve";
/// Deny a pending Schedule request.
pub const METHOD_SCHEDULE_REQUEST_DENY: &str = "schedule.request.deny";
/// State string returned while a Schedule request waits for user approval.
pub const SCHEDULE_REQUEST_WAITING: &str = "waiting_for_approval";

/// Stored inactive Schedule request waiting for user approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleRequest {
    /// Daemon-assigned request identifier.
    pub id: String,
    /// Exact Schedule configuration proposed by the Session.
    pub config: ScheduleCreate,
    /// Repository path resolved from the caller's Workspace.
    pub repo: String,
    /// Session ID that submitted the request.
    pub requested_by: String,
    /// Unix timestamp when the request was stored.
    pub requested_at: i64,
    /// SHA-256 hash of the exact content shown to the user.
    pub content_hash: String,
    /// Approval state (`"waiting_for_approval"`).
    pub state: String,
    /// The active Schedule cap, set by `schedule.request.list` while it blocks an approval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cap_reached: Option<u32>,
}

/// Parameters for `schedule.request.approve`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleRequestApprove {
    /// Daemon-assigned request identifier.
    pub id: String,
    /// SHA-256 hash of the request content the user read and approved.
    pub content_hash: String,
}

/// Configuration for schedule.create.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleCreate {
    /// IANA time zone for cron. Defaults to Daemon local time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    /// Harness mode ID for the trigger Session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Source Git Workspace.
    pub workspace_id: String,
    /// Role assigned by the active Lineup.
    pub role: String,
    /// First prompt.
    pub prompt: String,
    /// Launch rule.
    pub trigger: TimeTrigger,
    /// Archive clean, merged runs by default.
    #[serde(default = "archive_by_default")]
    pub auto_archive: bool,
    /// Optional maximum number of runs before the Schedule completes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runs: Option<u32>,
}
fn archive_by_default() -> bool {
    true
}

/// Saved Schedule and trigger state.
pub type Schedule = Heartbeat<ScheduleCreate>;

/// Resources and cleanup decision for one run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleResult {
    /// Managed checkout.
    pub workspace_id: String,
    /// Absent if startup failed.
    pub session_id: Option<String>,
    /// Archive result or reason the checkout remains.
    pub archive: String,
}

/// Create operation for PR Watches.
pub const METHOD_PR_WATCH_CREATE: &str = "pr_watch.create";

/// List operation for PR Watches.
pub const METHOD_PR_WATCH_LIST: &str = "pr_watch.list";

/// Pause operation for PR Watches.
pub const METHOD_PR_WATCH_PAUSE: &str = "pr_watch.pause";

/// Resume operation for PR Watches.
pub const METHOD_PR_WATCH_RESUME: &str = "pr_watch.resume";

/// Delete operation for PR Watches.
pub const METHOD_PR_WATCH_DELETE: &str = "pr_watch.delete";

/// History operation for PR Watches.
pub const METHOD_PR_WATCH_HISTORY: &str = "pr_watch.history";

/// Configuration for `pr_watch.create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrWatchCreate {
    /// Harness mode ID for the trigger Session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Existing Session to wake.
    pub session_id: String,
    /// GitHub owner/repository.
    pub repo: String,
    /// Pull request number.
    pub number: u64,
    /// Maximum number of wake-ups.
    pub max_runs: u32,
}
/// Saved PR Watch and trigger state.
pub type PrWatch = Heartbeat<PrWatchCreate>;

/// State of a watched pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrState {
    /// Pull request is open and being watched.
    Open,
    /// Pull request was merged; the watch has ended.
    Merged,
    /// Pull request was closed without merging; the watch has ended.
    Closed,
}

/// Classification of the most recent `gh` error on a PR Watch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrWatchErrorKind {
    /// The `gh` executable could not be found on `PATH`.
    MissingGh,
    /// GitHub authentication is missing or expired.
    AuthRequired,
    /// GitHub rate-limited the request.
    RateLimited,
    /// Network or DNS failure reaching GitHub.
    Network,
    /// The `gh` reply exceeded the size or item limit.
    TooLarge,
    /// The `gh` command timed out.
    Timeout,
    /// Any other `gh` failure or invalid response.
    Other,
}

/// Structured error visible on a PR Watch in `pr_watch.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrWatchError {
    /// Error class.
    pub kind: PrWatchErrorKind,
    /// Sanitized human-readable summary without tokens.
    pub message: String,
    /// Unix timestamp of the poll that failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<i64>,
}
