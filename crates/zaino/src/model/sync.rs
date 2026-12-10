//! Sidebar Sync row state machine (`DESIGN.md` §15.3).
//!
//! The model is headless: it maps `sync.status` / `sync.status_changed` payloads and
//! `sync.run` outcomes to one of the six Sync row states. The GPUI layer only renders.

use std::time::{Duration, Instant};

use zaino_protocol::{SyncRunResult, SyncStatusResult};

use crate::daemon_client::{DaemonClient, DaemonClientError, DaemonNotification};
use crate::model::SyncBadge;

/// Maximum visible age of a fresh "Synced …" label before it falls back to "Synced".
const CLEAN_LABEL_MAX_AGE: Duration = Duration::from_hours(24);

/// User action produced by clicking the Sync row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncAction {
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
pub struct SyncToast {
    /// Toast text.
    pub text: String,
    /// Whether the toast reports a failed sync.
    pub is_error: bool,
}

/// Pure view model behind the sidebar Sync row.
#[derive(Debug, Clone, Default)]
pub struct SyncViewModel {
    status: Option<SyncStatusResult>,
    running: bool,
    conflicts: Vec<String>,
    remote_error: Option<String>,
    last_synced: Option<Instant>,
    toast: Option<SyncToast>,
    toast_seq: u64,
    popover_open: bool,
}

impl SyncViewModel {
    /// Creates an empty model that renders the "Sync not set up" state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the last known `sync.status` payload.
    ///
    /// A status that arrives during a running sync is kept but does not hide the pulse ring
    /// until [`Self::finish_sync`] runs.
    pub fn apply_status(&mut self, status: SyncStatusResult) {
        self.status = Some(status);
        if !self.running {
            self.conflicts.clear();
            self.remote_error = None;
            self.popover_open = false;
        }
    }

    /// Applies a `sync.status_changed` notification.
    pub fn apply_notification(&mut self, notification: &DaemonNotification) {
        if let DaemonNotification::SyncStatusChanged(changed) = notification {
            self.apply_status(changed.status.clone());
        }
    }

    /// Returns the badge rendered in the sidebar.
    pub fn badge(&self) -> SyncBadge {
        self.badge_at(Instant::now())
    }

    /// Returns the badge at a fixed instant for deterministic tests and label ageing.
    pub fn badge_at(&self, now: Instant) -> SyncBadge {
        if self.running {
            return SyncBadge::Syncing;
        }
        if !self.conflicts.is_empty() {
            return SyncBadge::Conflict {
                label: conflict_label(self.conflicts.len()),
            };
        }
        if let Some(reason) = &self.remote_error {
            return SyncBadge::RemoteUnreachable {
                reason: reason.clone(),
            };
        }
        match &self.status {
            Some(status) if status.initialized && status.remote.is_some() => {
                if status.dirty {
                    SyncBadge::LocalChanges {
                        label: "Changes to sync".to_owned(),
                    }
                } else {
                    SyncBadge::Clean {
                        label: clean_label(self.last_synced, now),
                    }
                }
            }
            _ => SyncBadge::NotSetUp,
        }
    }

    /// Returns the action for a click on the Sync row.
    pub fn action(&self) -> SyncAction {
        match self.badge() {
            SyncBadge::Syncing => SyncAction::Ignore,
            SyncBadge::Conflict { .. } => SyncAction::OpenConflictPopover,
            SyncBadge::NotSetUp => SyncAction::OpenSettings,
            SyncBadge::Clean { .. }
            | SyncBadge::LocalChanges { .. }
            | SyncBadge::RemoteUnreachable { .. } => SyncAction::RunSync,
        }
    }

    /// Marks a sync as running and clears a previous error. Returns `true` when the sync
    /// may start.
    pub fn begin_sync(&mut self) -> bool {
        if !matches!(self.action(), SyncAction::RunSync) {
            return false;
        }
        self.running = true;
        self.conflicts.clear();
        self.remote_error = None;
        self.popover_open = false;
        true
    }

    /// Records the result of `sync.run` and produces the result toast.
    pub fn finish_sync(&mut self, result: Result<SyncRunResult, DaemonClientError>) {
        self.running = false;
        self.toast_seq = self.toast_seq.wrapping_add(1);
        match result {
            Ok(run) => {
                self.conflicts.clear();
                self.remote_error = None;
                self.popover_open = false;
                self.last_synced = Some(Instant::now());
                self.toast = Some(SyncToast {
                    text: clean_toast(&run),
                    is_error: false,
                });
            }
            Err(err) => {
                if let Some(files) = conflict_files(&err) {
                    self.conflicts = files;
                    self.popover_open = true;
                    self.toast = Some(SyncToast {
                        text: conflict_label(self.conflicts.len()),
                        is_error: true,
                    });
                } else {
                    let message = error_detail(&err);
                    self.conflicts.clear();
                    self.popover_open = false;
                    self.remote_error = Some(message.clone());
                    self.toast = Some(SyncToast {
                        text: format!("Sync failed · {message}"),
                        is_error: true,
                    });
                }
            }
        }
    }

    /// Refreshes the row from `sync.status`.
    pub async fn refresh(&mut self, client: &dyn DaemonClient) {
        let result = client.sync_status().await;
        if let Ok(status) = result {
            self.apply_status(status);
        }
    }

    /// Runs `sync.run` and records its result. Does nothing when the row is not runnable.
    pub async fn run(&mut self, client: &dyn DaemonClient) {
        if !self.begin_sync() {
            return;
        }
        let result = client.sync_run().await;
        self.finish_sync(result);
    }

    /// Opens or closes the conflict popover.
    pub fn toggle_conflict_popover(&mut self) {
        if self.conflicts.is_empty() {
            self.popover_open = false;
        } else {
            self.popover_open = !self.popover_open;
        }
    }

    /// Closes the conflict popover.
    pub fn close_conflict_popover(&mut self) {
        self.popover_open = false;
    }

    /// Returns the conflicting Store-relative paths.
    pub fn conflict_files(&self) -> &[String] {
        &self.conflicts
    }

    /// Returns whether the conflict popover is open.
    pub const fn is_popover_open(&self) -> bool {
        self.popover_open
    }

    /// Returns whether a sync is running.
    pub const fn is_running(&self) -> bool {
        self.running
    }

    /// Returns the current toast text.
    pub fn toast(&self) -> Option<&SyncToast> {
        self.toast.as_ref()
    }

    /// Returns a sequence number that changes each time a toast is produced.
    pub const fn toast_id(&self) -> u64 {
        self.toast_seq
    }

    /// Clears the current toast after the auto-hide timer.
    pub fn clear_toast(&mut self) {
        self.toast = None;
    }

    /// Returns the last known status payload.
    pub const fn status(&self) -> Option<&SyncStatusResult> {
        self.status.as_ref()
    }

    /// Returns the short git error shown as the remote tooltip.
    pub fn remote_error(&self) -> Option<&str> {
        self.remote_error.as_deref()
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

/// Extracts conflicting Store paths from the Daemon's rebase-conflict error message.
fn conflict_files(error: &DaemonClientError) -> Option<Vec<String>> {
    let message = rpc_message(error)?;
    if !message.contains("conflict") {
        return None;
    }
    let mut files = Vec::new();
    let mut in_list = false;
    for line in message.lines() {
        let line = line.trim();
        if line.starts_with("Conflicting files:") {
            in_list = true;
            continue;
        }
        if in_list {
            if let Some(path) = line.strip_prefix("- ") {
                files.push(path.trim().to_owned());
            } else if !line.is_empty() {
                break;
            }
        }
    }
    Some(files)
}

fn rpc_message(error: &DaemonClientError) -> Option<&str> {
    match error {
        DaemonClientError::Rpc { message, .. } => Some(message),
        _ => None,
    }
}

fn error_detail(error: &DaemonClientError) -> String {
    rpc_message(error).map_or_else(|| error.to_string(), str::to_owned)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use zaino_protocol::{SyncRunResult, SyncStatusChangedNotification, SyncStatusResult};

    use super::{SyncAction, SyncViewModel};
    use crate::daemon_client::{DaemonClientError, DaemonNotification, MockDaemonClient};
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

    fn run_result() -> SyncRunResult {
        SyncRunResult {
            committed: false,
            rebased: false,
            pushed: false,
            generated_files: 0,
            message: "2 drifted files skipped".to_owned(),
        }
    }

    #[test]
    fn sync_row_maps_all_six_states() {
        let mut model = SyncViewModel::new();
        assert_eq!(model.badge(), SyncBadge::NotSetUp);
        assert_eq!(model.action(), SyncAction::OpenSettings);

        model.apply_status(status(true, None, false));
        assert_eq!(model.badge(), SyncBadge::NotSetUp);

        model.apply_status(status(true, Some("git@example.com:zaino.git"), false));
        assert!(matches!(model.badge(), SyncBadge::Clean { .. }));
        assert_eq!(model.action(), SyncAction::RunSync);

        model.apply_status(status(true, Some("git@example.com:zaino.git"), true));
        assert!(matches!(model.badge(), SyncBadge::LocalChanges { .. }));

        assert!(model.begin_sync());
        assert_eq!(model.badge(), SyncBadge::Syncing);
        assert_eq!(model.action(), SyncAction::Ignore);

        model.finish_sync(Err(DaemonClientError::Rpc {
            code: -32000,
            message: "sync aborted due to rebase conflict\nConflicting files:\n  - rules/a.md\n  - rules/b.md".to_owned(),
        }));
        assert_eq!(
            model.badge(),
            SyncBadge::Conflict {
                label: "Sync stopped · 2 conflicts".to_owned()
            }
        );
        assert_eq!(model.action(), SyncAction::OpenConflictPopover);
        assert_eq!(model.conflict_files(), ["rules/a.md", "rules/b.md"]);
        assert!(model.is_popover_open());

        model.toggle_conflict_popover();
        model.finish_sync(Err(DaemonClientError::Transport {
            detail: "connection refused".to_owned(),
        }));
        assert_eq!(
            model.badge(),
            SyncBadge::RemoteUnreachable {
                reason: "Daemon WebSocket transport error: connection refused".to_owned()
            }
        );
        assert_eq!(model.action(), SyncAction::RunSync);
    }

    #[test]
    fn clean_label_ages_from_just_now_to_hours() {
        let now = Instant::now();
        let mut model = SyncViewModel::new();
        model.apply_status(status(true, Some("remote"), false));
        model.last_synced = Some(now.checked_sub(Duration::from_secs(10)).expect("sub"));
        assert!(
            matches!(model.badge_at(now), SyncBadge::Clean { label } if label == "Synced just now")
        );

        model.last_synced = Some(now.checked_sub(Duration::from_mins(4)).expect("sub"));
        assert!(
            matches!(model.badge_at(now), SyncBadge::Clean { label } if label == "Synced 4 min ago")
        );

        model.last_synced = Some(now.checked_sub(Duration::from_hours(3)).expect("sub"));
        assert!(
            matches!(model.badge_at(now), SyncBadge::Clean { label } if label == "Synced 3 h ago")
        );

        model.last_synced = None;
        assert!(matches!(model.badge_at(now), SyncBadge::Clean { label } if label == "Synced"));
    }

    #[test]
    fn notification_updates_the_state_machine() {
        let mut model = SyncViewModel::new();
        model.apply_notification(&DaemonNotification::SyncStatusChanged(
            SyncStatusChangedNotification {
                status: status(true, Some("remote"), true),
            },
        ));
        assert!(matches!(model.badge(), SyncBadge::LocalChanges { .. }));
    }

    #[tokio::test]
    async fn sync_run_against_mock_sets_toast_and_clears_syncing() {
        let mock = MockDaemonClient::new();
        mock.set_sync_status(status(true, Some("remote"), true));
        mock.set_sync_run_ok(run_result());

        let mut model = SyncViewModel::new();
        model.refresh(&mock).await;
        assert!(matches!(model.badge(), SyncBadge::LocalChanges { .. }));

        model.run(&mock).await;
        assert!(!model.is_running());
        assert_eq!(mock.sync_run_count(), 1);
        let toast = model.toast().expect("toast");
        assert!(!toast.is_error);
        assert_eq!(toast.text, "Synced · 2 drifted files skipped");

        model.clear_toast();
        assert!(model.toast().is_none());
    }

    #[tokio::test]
    async fn conflict_error_from_mock_opens_the_popover() {
        let mock = MockDaemonClient::new();
        mock.set_sync_status(status(true, Some("remote"), true));
        mock.fail_sync_run(
            -32000,
            "sync aborted due to rebase conflict\nConflicting files:\n  - skills/a/SKILL.md",
        );

        let mut model = SyncViewModel::new();
        model.refresh(&mock).await;
        model.run(&mock).await;

        assert!(model.is_popover_open());
        assert_eq!(model.conflict_files(), ["skills/a/SKILL.md"]);
        assert_eq!(
            model.badge(),
            SyncBadge::Conflict {
                label: "Sync stopped · 1 conflict".to_owned()
            }
        );
    }

    #[tokio::test]
    async fn refresh_against_mock_reads_sync_status() {
        let mock = MockDaemonClient::new();
        mock.set_sync_status(status(true, Some("remote"), false));

        let mut model = SyncViewModel::new();
        model.refresh(&mock).await;
        assert_eq!(mock.sync_status_count(), 1);
        assert!(matches!(model.badge(), SyncBadge::Clean { .. }));
    }
}
