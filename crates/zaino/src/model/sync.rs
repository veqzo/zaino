//! Sidebar Sync row state machine (`DESIGN.md` §15.3).
//!
//! The model is headless: it maps `sync.status` / `sync.status_changed` payloads and
//! structured `sync.run` errors to one of the Sync row states. The GPUI layer only renders.

use std::time::{Duration, Instant};

use zaino_protocol::{
    SYNC_CONFLICT, SYNC_REMOTE_UNREACHABLE, SyncConflictErrorData, SyncRemoteUnreachableErrorData,
    SyncRunResult, SyncStatusResult,
};

use crate::daemon_client::{DaemonClientError, DaemonNotification};
use crate::model::SyncBadge;

/// Maximum visible age of a fresh "Synced …" label before it falls back to "Synced".
const CLEAN_LABEL_MAX_AGE: Duration = Duration::from_hours(24);

/// User action produced by clicking the Sync row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SyncAction {
    /// Run `sync.run`.
    RunSync,
    /// Open the Settings page because sync is not configured.
    OpenSettings,
    /// Toggle the conflict popover.
    OpenConflictPopover,
    /// The row ignores clicks while a sync is running.
    Ignore,
}

/// Result toast text shown after a sync finishes (`DESIGN.md` §4.14, §15.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SyncToast {
    /// Toast text.
    pub text: String,
    /// Whether the toast reports a failed operation.
    pub is_error: bool,
}

/// Explicit sync failure state kept until the next sync or an explicit resolve.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SyncFailure {
    /// Git rebase stopped on conflicting Store files.
    Conflict { files: Vec<String> },
    /// The configured git remote could not be reached.
    RemoteUnreachable { reason: String },
    /// Any other sync error.
    Other { message: String },
}

/// Pure view model behind the sidebar Sync row.
#[derive(Debug, Clone, Default)]
pub(crate) struct SyncViewModel {
    status: Option<SyncStatusResult>,
    running: bool,
    failure: Option<SyncFailure>,
    last_synced: Option<Instant>,
    toast: Option<SyncToast>,
    popover_open: bool,
}

impl SyncViewModel {
    /// Creates an empty model that renders the "Sync not set up" state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the last known `sync.status` payload.
    ///
    /// A previous conflict or remote failure stays visible until the next sync or an
    /// explicit resolve (`DESIGN.md` §15.3).
    pub fn apply_status(&mut self, status: SyncStatusResult) {
        self.status = Some(status);
    }

    /// Applies a `sync.status_changed` notification.
    pub fn apply_notification(&mut self, notification: &DaemonNotification) {
        if let DaemonNotification::SyncStatusChanged(changed) = notification {
            self.apply_status(changed.status.clone());
        }
    }

    pub(crate) fn next_change(&self, now: Instant) -> Option<Instant> {
        let last = self.last_synced?;
        let age = now.saturating_duration_since(last);
        if age >= CLEAN_LABEL_MAX_AGE || !matches!(self.badge_at(now), SyncBadge::Clean { .. }) {
            return None;
        }
        let unit = if age.as_secs() < 3600 { 60 } else { 3600 };
        Some(last + Duration::from_secs((age.as_secs() / unit + 1) * unit))
    }

    pub(crate) fn last_sync_label(&self, now: Instant) -> String {
        self.last_synced
            .map_or_else(|| "Unknown".into(), |last| clean_label(Some(last), now))
    }

    /// Returns the badge at a fixed instant for deterministic tests and label ageing.
    pub fn badge_at(&self, now: Instant) -> SyncBadge {
        if self.running {
            return SyncBadge::Syncing;
        }
        match &self.failure {
            Some(SyncFailure::Conflict { files }) => {
                return SyncBadge::Conflict {
                    label: conflict_label(files.len()),
                };
            }
            Some(SyncFailure::RemoteUnreachable { reason }) => {
                return SyncBadge::RemoteUnreachable {
                    reason: reason.clone(),
                };
            }
            Some(SyncFailure::Other { message }) => {
                return SyncBadge::Error {
                    message: message.clone(),
                };
            }
            None => {}
        }
        match &self.status {
            Some(status) if status.initialized && status.remote.is_some() => {
                if status.dirty {
                    return SyncBadge::LocalChanges {
                        label: "Changes to sync".to_owned(),
                    };
                }
                match remote_relation(status) {
                    RemoteRelation::Equal => SyncBadge::Clean {
                        label: clean_label(self.last_synced, now),
                    },
                    RemoteRelation::Ahead(count) => SyncBadge::Ahead {
                        label: ahead_label(count),
                    },
                    RemoteRelation::Behind(count) => SyncBadge::Behind {
                        label: behind_label(count),
                    },
                    RemoteRelation::Diverged => SyncBadge::Diverged {
                        label: "Diverged from remote".to_owned(),
                    },
                    RemoteRelation::Unknown => SyncBadge::Unknown {
                        label: "Not compared yet".to_owned(),
                    },
                }
            }
            _ => SyncBadge::NotSetUp,
        }
    }

    /// Returns the action for a click on the Sync row.
    pub fn action(&self, now: Instant) -> SyncAction {
        match self.badge_at(now) {
            SyncBadge::Syncing => SyncAction::Ignore,
            SyncBadge::Conflict { .. } => SyncAction::OpenConflictPopover,
            SyncBadge::NotSetUp => SyncAction::OpenSettings,
            SyncBadge::Clean { .. }
            | SyncBadge::LocalChanges { .. }
            | SyncBadge::Ahead { .. }
            | SyncBadge::Behind { .. }
            | SyncBadge::Diverged { .. }
            | SyncBadge::Unknown { .. }
            | SyncBadge::RemoteUnreachable { .. }
            | SyncBadge::Error { .. } => SyncAction::RunSync,
        }
    }

    /// Marks a sync as running and clears a previous failure. Returns `true` when the sync
    /// may start.
    pub fn begin_sync(&mut self, now: Instant) -> bool {
        if !matches!(self.action(now), SyncAction::RunSync) {
            return false;
        }
        self.running = true;
        self.failure = None;
        self.popover_open = false;
        true
    }

    /// Records a structured error outside `sync.run`, such as a failed status refresh.
    pub fn record_failure(&mut self, error: &DaemonClientError) {
        self.running = false;
        self.failure = Some(classify_failure(error));
        self.popover_open = matches!(self.failure, Some(SyncFailure::Conflict { .. }));
        self.push_toast(failure_toast(self.failure.as_ref()));
    }

    /// Records the result of `sync.run` and produces the result toast.
    pub fn finish_sync(&mut self, now: Instant, result: Result<SyncRunResult, DaemonClientError>) {
        self.running = false;
        match result {
            Ok(run) => {
                self.failure = None;
                self.popover_open = false;
                self.last_synced = Some(now);
                self.push_toast(SyncToast {
                    text: clean_toast(&run),
                    is_error: false,
                });
            }
            Err(err) => {
                self.failure = Some(classify_failure(&err));
                self.popover_open = matches!(self.failure, Some(SyncFailure::Conflict { .. }));
                self.push_toast(failure_toast(self.failure.as_ref()));
            }
        }
    }

    /// Opens or closes the conflict popover.
    pub fn toggle_conflict_popover(&mut self) {
        if matches!(self.failure, Some(SyncFailure::Conflict { .. })) {
            self.popover_open = !self.popover_open;
        } else {
            self.popover_open = false;
        }
    }

    /// Closes the conflict popover without clearing the conflict.
    pub fn close_conflict_popover(&mut self) {
        self.popover_open = false;
    }

    /// Explicitly clears a conflict or error so the row follows `sync.status` again.
    pub fn resolve_failure(&mut self) {
        self.failure = None;
        self.popover_open = false;
    }

    /// Returns the conflicting Store-relative paths.
    pub fn conflict_files(&self) -> &[String] {
        match &self.failure {
            Some(SyncFailure::Conflict { files }) => files,
            _ => &[],
        }
    }

    /// Returns whether the conflict popover is open.
    pub const fn is_popover_open(&self) -> bool {
        self.popover_open
    }

    /// Returns the current toast.
    pub fn toast(&self) -> Option<&SyncToast> {
        self.toast.as_ref()
    }

    /// Clears the current toast after the auto-hide timer.
    pub fn clear_toast(&mut self) {
        self.toast = None;
    }

    fn push_toast(&mut self, toast: SyncToast) {
        self.toast = Some(toast);
    }
}

/// How the Store relates to the remote state known to the Daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemoteRelation {
    /// Local and known remote state have no commits on either side.
    Equal,
    /// Local branch has this many commits the remote state lacks.
    Ahead(u32),
    /// Local branch lacks this many commits from the remote state.
    Behind(u32),
    /// Local and remote state each have commits the other lacks.
    Diverged,
    /// The status does not report a recognized comparison.
    Unknown,
}

fn remote_relation(status: &SyncStatusResult) -> RemoteRelation {
    let (ahead, behind) = (status.ahead, status.behind);
    if ahead > 0 && behind > 0 {
        return RemoteRelation::Diverged;
    }
    if ahead > 0 {
        return RemoteRelation::Ahead(ahead);
    }
    if behind > 0 {
        return RemoteRelation::Behind(behind);
    }
    match status.state.as_str() {
        "idle" => RemoteRelation::Equal,
        _ => RemoteRelation::Unknown,
    }
}

fn ahead_label(count: u32) -> String {
    commit_count_label("Ahead by", count)
}

fn behind_label(count: u32) -> String {
    commit_count_label("Behind by", count)
}

fn commit_count_label(prefix: &str, count: u32) -> String {
    if count == 1 {
        format!("{prefix} 1 commit")
    } else {
        format!("{prefix} {count} commits")
    }
}

fn clean_label(last: Option<Instant>, now: Instant) -> String {
    let Some(last) = last else {
        return "Synced".to_owned();
    };
    let elapsed = now.saturating_duration_since(last);
    if elapsed >= CLEAN_LABEL_MAX_AGE {
        return "Synced".to_owned();
    }
    if elapsed.as_secs() < 60 {
        return "Synced just now".to_owned();
    }
    let minutes = elapsed.as_secs() / 60;
    if minutes < 60 {
        return format!("Synced {minutes} min ago");
    }
    format!("Synced {} h ago", minutes / 60)
}

fn clean_toast(run: &SyncRunResult) -> String {
    if run.message.trim().is_empty() {
        "Synced".to_owned()
    } else {
        format!("Synced · {}", run.message)
    }
}

fn conflict_label(count: usize) -> String {
    match count {
        0 => "Sync stopped · conflict".to_owned(),
        1 => "Sync stopped · 1 conflict".to_owned(),
        n => format!("Sync stopped · {n} conflicts"),
    }
}

fn failure_toast(failure: Option<&SyncFailure>) -> SyncToast {
    match failure {
        Some(SyncFailure::Conflict { files }) => SyncToast {
            text: conflict_label(files.len()),
            is_error: true,
        },
        Some(SyncFailure::RemoteUnreachable { reason }) => SyncToast {
            text: format!("Remote not reachable · {reason}"),
            is_error: true,
        },
        Some(SyncFailure::Other { message }) => SyncToast {
            text: format!("Sync failed · {message}"),
            is_error: true,
        },
        None => SyncToast {
            text: "Sync failed".to_owned(),
            is_error: true,
        },
    }
}

fn classify_failure(error: &DaemonClientError) -> SyncFailure {
    let DaemonClientError::Rpc {
        code,
        message,
        data,
        ..
    } = error
    else {
        return SyncFailure::Other {
            message: error.to_string(),
        };
    };

    if *code == SYNC_CONFLICT {
        let files = match data
            .as_ref()
            .map(|data| serde_json::from_value::<SyncConflictErrorData>(data.clone()))
        {
            Some(Ok(parsed)) => parsed.files,
            Some(Err(err)) => {
                tracing::warn!(error = %err, "malformed sync conflict error data");
                Vec::new()
            }
            None => Vec::new(),
        };
        return SyncFailure::Conflict { files };
    }

    if *code == SYNC_REMOTE_UNREACHABLE {
        let reason = match data
            .as_ref()
            .map(|data| serde_json::from_value::<SyncRemoteUnreachableErrorData>(data.clone()))
        {
            Some(Ok(parsed)) => parsed.detail,
            Some(Err(err)) => {
                tracing::warn!(error = %err, "malformed sync remote-unreachable error data");
                message.clone()
            }
            None => message.clone(),
        };
        return SyncFailure::RemoteUnreachable { reason };
    }

    SyncFailure::Other {
        message: message.clone(),
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use zaino_protocol::{SyncRunResult, SyncStatusChangedNotification, SyncStatusResult};

    use super::{SyncAction, SyncViewModel};
    use crate::daemon_client::{
        DaemonClient, DaemonClientError, DaemonNotification, MockDaemonClient,
    };
    use crate::model::SyncBadge;

    fn status(initialized: bool, remote: Option<&str>, dirty: bool) -> SyncStatusResult {
        SyncStatusResult {
            initialized,
            remote: remote.map(str::to_owned),
            branch: remote.map(|_| "main".to_owned()),
            dirty,
            ahead: 0,
            behind: 0,
            state: if dirty { "dirty" } else { "idle" }.to_owned(),
        }
    }

    fn remote_status(ahead: u32, behind: u32, state: &str) -> SyncStatusResult {
        SyncStatusResult {
            ahead,
            behind,
            state: state.to_owned(),
            ..status(true, Some("remote"), false)
        }
    }

    fn run_result() -> SyncRunResult {
        SyncRunResult {
            committed: false,
            rebased: false,
            pushed: false,
            generated_files: 0,
            pending_approvals: Vec::new(),
            message: "2 drifted files skipped".to_owned(),
        }
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
    fn sync_row_maps_all_six_states_and_generic_errors() {
        let now = Instant::now();
        let mut model = SyncViewModel::new();
        assert_eq!(model.badge_at(now), SyncBadge::NotSetUp);
        assert_eq!(model.action(now), SyncAction::OpenSettings);

        model.apply_status(status(true, None, false));
        assert_eq!(model.badge_at(now), SyncBadge::NotSetUp);

        model.apply_status(status(true, Some("git@example.com:zaino.git"), false));
        assert!(matches!(model.badge_at(now), SyncBadge::Clean { .. }));
        assert_eq!(model.action(now), SyncAction::RunSync);

        model.apply_status(status(true, Some("git@example.com:zaino.git"), true));
        assert!(matches!(
            model.badge_at(now),
            SyncBadge::LocalChanges { .. }
        ));

        assert!(model.begin_sync(now));
        assert_eq!(model.badge_at(now), SyncBadge::Syncing);
        assert_eq!(model.action(now), SyncAction::Ignore);

        model.finish_sync(
            now,
            Err(DaemonClientError::Rpc {
                code: zaino_protocol::SYNC_CONFLICT,
                message: "sync aborted due to rebase conflict".to_owned(),
                data: Some(serde_json::json!({
                    "files": ["rules/a.md", "rules/b.md"]
                })),
            }),
        );
        assert_eq!(
            model.badge_at(now),
            SyncBadge::Conflict {
                label: "Sync stopped · 2 conflicts".to_owned()
            }
        );
        assert_eq!(model.action(now), SyncAction::OpenConflictPopover);
        assert_eq!(model.conflict_files(), ["rules/a.md", "rules/b.md"]);
        assert!(model.is_popover_open());

        model.resolve_failure();
        model.finish_sync(
            now,
            Err(DaemonClientError::Rpc {
                code: zaino_protocol::SYNC_REMOTE_UNREACHABLE,
                message: "git remote is unreachable".to_owned(),
                data: Some(serde_json::json!({
                    "remote": "git@example.com:zaino.git",
                    "detail": "ssh: connect to host example.com port 22: Connection refused"
                })),
            }),
        );
        assert_eq!(
            model.badge_at(now),
            SyncBadge::RemoteUnreachable {
                reason: "ssh: connect to host example.com port 22: Connection refused".to_owned()
            }
        );
        assert_eq!(model.action(now), SyncAction::RunSync);

        model.finish_sync(
            now,
            Err(DaemonClientError::Rpc {
                code: zaino_protocol::DOMAIN_ERROR,
                message: "store is not a git repository".to_owned(),
                data: None,
            }),
        );
        assert_eq!(
            model.badge_at(now),
            SyncBadge::Error {
                message: "store is not a git repository".to_owned()
            }
        );
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
    fn failures_survive_status_notifications_until_an_explicit_resolve() {
        let now = Instant::now();
        let mut model = SyncViewModel::new();
        model.finish_sync(
            now,
            Err(DaemonClientError::Rpc {
                code: zaino_protocol::SYNC_REMOTE_UNREACHABLE,
                message: "git remote is unreachable".to_owned(),
                data: Some(serde_json::json!({ "remote": "remote", "detail": "boom" })),
            }),
        );

        model.apply_notification(&DaemonNotification::SyncStatusChanged(
            SyncStatusChangedNotification {
                status: status(true, Some("remote"), false),
            },
        ));
        assert!(matches!(
            model.badge_at(now),
            SyncBadge::RemoteUnreachable { .. }
        ));

        model.resolve_failure();
        assert!(matches!(model.badge_at(now), SyncBadge::Clean { .. }));
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
    fn clean_label_ages_from_just_now_to_hours() {
        let now = Instant::now();
        let mut model = SyncViewModel::new();
        model.apply_status(status(true, Some("remote"), false));
        model.last_synced = Some(now.checked_sub(Duration::from_secs(10)).expect("sub"));
        assert_eq!(model.next_change(now), Some(now + Duration::from_secs(50)));
        assert!(
            matches!(model.badge_at(now), SyncBadge::Clean { label } if label == "Synced just now")
        );

        model.last_synced = Some(now.checked_sub(Duration::from_mins(4)).expect("sub"));
        assert!(
            matches!(model.badge_at(now), SyncBadge::Clean { label } if label == "Synced 4 min ago")
        );

        model.last_synced = Some(now.checked_sub(Duration::from_hours(3)).expect("sub"));
        assert_eq!(model.next_change(now), Some(now + Duration::from_hours(1)));
        assert_eq!(model.next_change(now + Duration::from_hours(21)), None);
        assert!(
            matches!(model.badge_at(now), SyncBadge::Clean { label } if label == "Synced 3 h ago")
        );

        model.last_synced = None;
        assert!(matches!(model.badge_at(now), SyncBadge::Clean { label } if label == "Synced"));
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
    fn badge_uses_remote_relation_for_equal_ahead_behind_diverged_and_unknown() {
        let now = Instant::now();
        let mut model = SyncViewModel::new();
        model.apply_status(remote_status(0, 0, "idle"));
        assert_eq!(
            model.badge_at(now),
            SyncBadge::Clean {
                label: "Synced".to_owned()
            }
        );
        assert_eq!(model.action(now), SyncAction::RunSync);

        model.apply_status(remote_status(0, 0, "unknown"));
        assert_eq!(
            model.badge_at(now),
            SyncBadge::Unknown {
                label: "Not compared yet".to_owned()
            }
        );
        assert_eq!(model.action(now), SyncAction::RunSync);

        model.apply_status(remote_status(1, 0, "ahead"));
        assert_eq!(
            model.badge_at(now),
            SyncBadge::Ahead {
                label: "Ahead by 1 commit".to_owned()
            }
        );
        assert_eq!(model.action(now), SyncAction::RunSync);

        model.apply_status(remote_status(0, 3, "behind"));
        assert_eq!(
            model.badge_at(now),
            SyncBadge::Behind {
                label: "Behind by 3 commits".to_owned()
            }
        );
        assert_eq!(model.action(now), SyncAction::RunSync);

        model.apply_status(remote_status(2, 1, "diverged"));
        assert_eq!(
            model.badge_at(now),
            SyncBadge::Diverged {
                label: "Diverged from remote".to_owned()
            }
        );
        assert_eq!(model.action(now), SyncAction::RunSync);

        model.apply_status(remote_status(0, 0, "mystery"));
        assert_eq!(
            model.badge_at(now),
            SyncBadge::Unknown {
                label: "Not compared yet".to_owned()
            }
        );
        assert_eq!(model.action(now), SyncAction::RunSync);

        model.apply_status(status(true, Some("remote"), true));
        assert_eq!(
            model.badge_at(now),
            SyncBadge::LocalChanges {
                label: "Changes to sync".to_owned()
            }
        );
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
    fn notification_updates_the_state_machine() {
        let now = Instant::now();
        let mut model = SyncViewModel::new();
        model.apply_notification(&DaemonNotification::SyncStatusChanged(
            SyncStatusChangedNotification {
                status: status(true, Some("remote"), true),
            },
        ));
        assert!(matches!(
            model.badge_at(now),
            SyncBadge::LocalChanges { .. }
        ));
    }

    #[tokio::test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
    async fn sync_run_against_mock_sets_toast_and_clears_syncing() {
        let now = Instant::now();
        let mock = MockDaemonClient::new();
        mock.set_sync_status(status(true, Some("remote"), true));
        mock.set_sync_run_ok(run_result());

        let mut model = SyncViewModel::new();
        model.apply_status(status(true, Some("remote"), true));
        assert!(matches!(
            model.badge_at(now),
            SyncBadge::LocalChanges { .. }
        ));

        assert!(model.begin_sync(now));
        let result = mock.sync_run().await.expect("mock sync");
        model.finish_sync(now, Ok(result));
        assert!(!model.running);
        assert_eq!(mock.sync_run_count(), 1);
        let toast = model.toast().expect("toast");
        assert!(!toast.is_error);
        assert_eq!(toast.text, "Synced · 2 drifted files skipped");

        model.clear_toast();
        assert!(model.toast().is_none());
    }

    #[tokio::test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
    async fn conflict_error_from_mock_opens_the_popover() {
        let now = Instant::now();
        let mock = MockDaemonClient::new();
        mock.set_sync_status(status(true, Some("remote"), true));
        mock.fail_sync_run_conflict(&["skills/a/SKILL.md"]);

        let mut model = SyncViewModel::new();
        model.apply_status(status(true, Some("remote"), true));
        assert!(model.begin_sync(now));
        let error = mock.sync_run().await.expect_err("conflict");
        model.finish_sync(now, Err(error));

        assert!(model.is_popover_open());
        assert_eq!(model.conflict_files(), ["skills/a/SKILL.md"]);
        assert_eq!(
            model.badge_at(now),
            SyncBadge::Conflict {
                label: "Sync stopped · 1 conflict".to_owned()
            }
        );
    }

    #[tokio::test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
    async fn refresh_against_mock_reads_sync_status() {
        let now = Instant::now();
        let mock = MockDaemonClient::new();
        mock.set_sync_status(status(true, Some("remote"), false));

        let mut model = SyncViewModel::new();
        let status = mock.sync_status().await.expect("sync status");
        model.apply_status(status);
        assert_eq!(mock.sync_status_count(), 1);
        assert!(matches!(model.badge_at(now), SyncBadge::Clean { .. }));
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
    fn malformed_conflict_data_still_opens_the_popover_and_allows_a_retry() {
        let now = Instant::now();
        let mut model = SyncViewModel::new();
        model.finish_sync(
            now,
            Err(DaemonClientError::Rpc {
                code: zaino_protocol::SYNC_CONFLICT,
                message: "sync aborted due to rebase conflict".to_owned(),
                data: Some(serde_json::json!({ "files": "not-a-list" })),
            }),
        );

        assert_eq!(
            model.badge_at(now),
            SyncBadge::Conflict {
                label: "Sync stopped · conflict".to_owned()
            }
        );
        assert!(model.is_popover_open());
        model.toggle_conflict_popover();
        assert!(!model.is_popover_open());
        model.toggle_conflict_popover();
        assert!(model.is_popover_open(), "variant keeps the popover open");

        model.resolve_failure();
        model.apply_status(status(true, Some("remote"), true));
        assert!(model.begin_sync(now));
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
    fn transport_failure_is_surfaced_instead_of_swallowed() {
        let now = Instant::now();
        let mut model = SyncViewModel::new();
        model.record_failure(&DaemonClientError::Transport {
            detail: "connection refused".to_owned(),
        });
        assert!(matches!(model.badge_at(now), SyncBadge::Error { .. }));
        assert!(model.toast().is_some());
    }
}
