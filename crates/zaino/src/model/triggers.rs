//! View model for the Triggers page (`#519`: Heartbeats, Schedules, and PR Watches).

use std::collections::BTreeMap;

use zaino_protocol::{
    DenialReason, Heartbeat, HeartbeatCreate, HeartbeatRun, PrWatch, PrWatchCreate, RunOutcome,
    Schedule, ScheduleCreate, TimeTrigger,
};

use crate::daemon_client::{DaemonClient, DaemonClientError, TriggerKind};

/// Snapshot of all three trigger lists fetched from the Daemon.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TriggersSnapshot {
    pub(crate) heartbeats: Vec<Heartbeat>,
    pub(crate) schedules: Vec<Schedule>,
    pub(crate) pr_watches: Vec<PrWatch>,
}

/// Identifies one trigger across all three kinds.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct TriggerKey {
    pub(crate) kind: TriggerKind,
    pub(crate) id: String,
}

impl TriggerKey {
    pub(crate) fn new(kind: TriggerKind, id: impl Into<String>) -> Self {
        Self {
            kind,
            id: id.into(),
        }
    }
}

/// Pending delete confirmation target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingDelete {
    pub(crate) kind: TriggerKind,
    pub(crate) id: String,
    pub(crate) label: String,
}

/// Trigger rule mode in the create form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TriggerRuleMode {
    Cron,
    At,
    OnUsageLimitReset,
}

impl TriggerRuleMode {
    pub(crate) const ALL: [Self; 3] = [Self::Cron, Self::At, Self::OnUsageLimitReset];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Cron => "Cron",
            Self::At => "One-shot",
            Self::OnUsageLimitReset => "Limit reset",
        }
    }
}

/// Validated create request ready to send to `DaemonClient`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CreateTriggerRequest {
    Heartbeat(HeartbeatCreate),
    Schedule(ScheduleCreate),
    PrWatch(PrWatchCreate),
}

/// State of the create trigger dialog/form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CreateTriggerForm {
    pub(crate) kind: TriggerKind,
    pub(crate) mode: String,
    pub(crate) target_id: String,
    pub(crate) role: String,
    pub(crate) repo: String,
    pub(crate) pr_number: String,
    pub(crate) prompt: String,
    pub(crate) rule_mode: TriggerRuleMode,
    pub(crate) rule_value: String,
    pub(crate) max_runs: String,
    pub(crate) auto_archive: bool,
    pub(crate) error: Option<String>,
    pub(crate) submitting: bool,
}

impl CreateTriggerForm {
    pub(crate) fn new(kind: TriggerKind) -> Self {
        Self {
            kind,
            mode: String::new(),
            target_id: String::new(),
            role: "implementer".to_owned(),
            repo: String::new(),
            pr_number: String::new(),
            prompt: String::new(),
            rule_mode: TriggerRuleMode::Cron,
            rule_value: "0 * * * *".to_owned(),
            max_runs: "10".to_owned(),
            auto_archive: true,
            error: None,
            submitting: false,
        }
    }

    pub(crate) fn build_request(&self) -> Result<CreateTriggerRequest, String> {
        let target = self.target_id.trim();
        let mode = (!self.mode.is_empty()).then(|| self.mode.clone());
        zaino_protocol::heartbeat::validate_trigger_mode(mode.as_deref())?;
        match self.kind {
            TriggerKind::Heartbeat => {
                if target.is_empty() {
                    return Err("Enter a Session ID.".to_owned());
                }
                let prompt = self.prompt.trim();
                if prompt.is_empty() {
                    return Err("Enter a prompt.".to_owned());
                }
                let max_runs = parse_positive_u32(&self.max_runs, "max runs")?;
                let trigger = self.parse_time_trigger()?;
                Ok(CreateTriggerRequest::Heartbeat(HeartbeatCreate {
                    timezone: None,
                    mode,
                    session_id: target.to_owned(),
                    prompt: prompt.to_owned(),
                    trigger,
                    max_runs,
                }))
            }
            TriggerKind::Schedule => {
                if target.is_empty() {
                    return Err("Enter a Workspace ID.".to_owned());
                }
                let role = self.role.trim();
                if role.is_empty() {
                    return Err("Enter a Role name.".to_owned());
                }
                let prompt = self.prompt.trim();
                if prompt.is_empty() {
                    return Err("Enter a prompt.".to_owned());
                }
                let trigger = self.parse_time_trigger()?;
                Ok(CreateTriggerRequest::Schedule(ScheduleCreate {
                    timezone: None,
                    mode,
                    workspace_id: target.to_owned(),
                    role: role.to_owned(),
                    prompt: prompt.to_owned(),
                    trigger,
                    auto_archive: self.auto_archive,
                    max_runs: None,
                }))
            }
            TriggerKind::PrWatch => {
                if target.is_empty() {
                    return Err("Enter a Session ID.".to_owned());
                }
                let repo = self.repo.trim();
                if !repo.contains('/') || repo.starts_with('/') || repo.ends_with('/') {
                    return Err("Enter repository as owner/repo.".to_owned());
                }
                let number = self
                    .pr_number
                    .trim()
                    .parse::<u64>()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| "Enter a valid PR number.".to_owned())?;
                let max_runs = parse_positive_u32(&self.max_runs, "max runs")?;
                Ok(CreateTriggerRequest::PrWatch(PrWatchCreate {
                    mode,
                    session_id: target.to_owned(),
                    repo: repo.to_owned(),
                    number,
                    max_runs,
                }))
            }
        }
    }

    fn parse_time_trigger(&self) -> Result<TimeTrigger, String> {
        match self.rule_mode {
            TriggerRuleMode::Cron => {
                let expr = self.rule_value.trim();
                if expr.split_whitespace().count() != 5 {
                    return Err("Cron expression must have 5 fields.".to_owned());
                }
                Ok(TimeTrigger::Cron(expr.to_owned()))
            }
            TriggerRuleMode::At => {
                let ts = self
                    .rule_value
                    .trim()
                    .parse::<i64>()
                    .ok()
                    .filter(|v| *v > 0)
                    .ok_or_else(|| "Enter a Unix timestamp in seconds.".to_owned())?;
                Ok(TimeTrigger::At(ts))
            }
            TriggerRuleMode::OnUsageLimitReset => Ok(TimeTrigger::OnUsageLimitReset),
        }
    }
}

fn parse_positive_u32(raw: &str, label: &str) -> Result<u32, String> {
    raw.trim()
        .parse::<u32>()
        .ok()
        .filter(|v| *v > 0)
        .ok_or_else(|| format!("Enter a positive number for {label}."))
}

/// View model owned by [`crate::ui::shell::triggers::TriggersPage`].
#[derive(Debug, Clone, Default)]
pub(crate) struct TriggersViewModel {
    pub(crate) session_modes: BTreeMap<String, Vec<zaino_protocol::SessionSelectionOption>>,
    pub(crate) snapshot: TriggersSnapshot,
    pub(crate) loading: bool,
    pub(crate) load_error: Option<String>,
    pub(crate) action_error: Option<String>,
    pub(crate) busy: Option<TriggerKey>,
    pub(crate) expanded: Option<TriggerKey>,
    pub(crate) histories: BTreeMap<TriggerKey, Vec<HeartbeatRun>>,
    pub(crate) history_loading: Option<TriggerKey>,
    pub(crate) history_error: Option<(TriggerKey, String)>,
    pub(crate) create_form: Option<CreateTriggerForm>,
    pub(crate) confirm_delete: Option<PendingDelete>,
    load_generation: u64,
}

impl TriggersViewModel {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn begin_load(&mut self) -> u64 {
        self.load_generation += 1;
        self.loading = true;
        self.load_error = None;
        self.load_generation
    }

    pub(crate) fn apply_load_result(
        &mut self,
        generation: u64,
        result: Result<TriggersSnapshot, String>,
    ) {
        if generation != self.load_generation {
            return;
        }
        self.loading = false;
        match result {
            Ok(snapshot) => {
                self.snapshot = snapshot;
                self.load_error = None;
            }
            Err(error) => {
                self.load_error = Some(error);
            }
        }
    }

    pub(crate) fn fail_load(&mut self, generation: u64) {
        if generation != self.load_generation {
            return;
        }
        self.loading = false;
        self.load_error = Some("Trigger refresh was cancelled.".to_owned());
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.snapshot.heartbeats.is_empty()
            && self.snapshot.schedules.is_empty()
            && self.snapshot.pr_watches.is_empty()
    }

    pub(crate) fn latest_refusal(&self, key: &TriggerKey) -> Option<DenialReason> {
        self.histories.get(key)?.last().and_then(|run| run.reason)
    }

    pub(crate) async fn fetch_all(
        client: &dyn DaemonClient,
    ) -> Result<TriggersSnapshot, DaemonClientError> {
        let (heartbeats, schedules, pr_watches) = tokio::try_join!(
            client.heartbeat_list(),
            client.schedule_list(),
            client.pr_watch_list(),
        )?;
        Ok(TriggersSnapshot {
            heartbeats,
            schedules,
            pr_watches,
        })
    }
}

/// Exact Daemon refusal text for a [`DenialReason`] (`unattended.rs`).
pub(crate) const fn denial_reason_text(reason: DenialReason) -> &'static str {
    match reason {
        DenialReason::ModeUnavailable => "Harness did not offer, accept or keep the required mode",
        DenialReason::InteractivePermissionRequired => {
            "Unattended turn denied interactive permission"
        }
    }
}

/// Human-readable label for a [`RunOutcome`].
pub(crate) const fn outcome_label(outcome: RunOutcome) -> &'static str {
    match outcome {
        RunOutcome::Missed => "Missed",
        RunOutcome::Pending => "Pending",
        RunOutcome::Submitted => "Submitted",
        RunOutcome::Refused => "Refused",
        RunOutcome::SkippedBusy => "Skipped (busy)",
        RunOutcome::Missing => "Missing Session",
        RunOutcome::Archived => "Archived Session",
        RunOutcome::Failed => "Failed",
    }
}

/// Formats a [`TimeTrigger`] for display in trigger rows.
pub(crate) fn format_time_trigger(trigger: &TimeTrigger) -> String {
    match trigger {
        TimeTrigger::Cron(expr) => format!("cron {expr}"),
        TimeTrigger::At(ts) => format!("at {}", format_unix_seconds(*ts)),
        TimeTrigger::OnUsageLimitReset => "on usage limit reset".to_owned(),
    }
}

/// Formats a Unix timestamp in seconds as `YYYY-MM-DD HH:MM UTC`.
pub(crate) fn format_unix_seconds(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400);
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02} UTC")
}

// Howard Hinnant's civil_from_days algorithm (public domain).
const fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_unix_timestamps_and_triggers() {
        assert_eq!(format_unix_seconds(0), "1970-01-01 00:00 UTC");
        assert_eq!(format_unix_seconds(1_800_000_000), "2027-01-15 08:00 UTC");
        assert_eq!(
            format_time_trigger(&TimeTrigger::Cron("0 9 * * 1-5".into())),
            "cron 0 9 * * 1-5"
        );
        assert_eq!(
            format_time_trigger(&TimeTrigger::OnUsageLimitReset),
            "on usage limit reset"
        );
    }

    #[test]
    fn validates_create_forms_for_all_three_kinds() {
        let mut hb = CreateTriggerForm::new(TriggerKind::Heartbeat);
        assert!(hb.build_request().is_err());
        hb.target_id = "sess-1".into();
        hb.mode = "plan".into();
        hb.prompt = "Check CI".into();
        hb.rule_value = "*/5 * * * *".into();
        hb.max_runs = "5".into();
        assert_eq!(
            hb.build_request(),
            Ok(CreateTriggerRequest::Heartbeat(HeartbeatCreate {
                timezone: None,
                mode: Some("plan".into()),
                session_id: "sess-1".into(),
                prompt: "Check CI".into(),
                trigger: TimeTrigger::Cron("*/5 * * * *".into()),
                max_runs: 5,
            }))
        );

        let mut sched = CreateTriggerForm::new(TriggerKind::Schedule);
        sched.target_id = "ws-1".into();
        sched.role = "reviewer".into();
        sched.prompt = "Nightly triage".into();
        sched.rule_mode = TriggerRuleMode::OnUsageLimitReset;
        assert_eq!(
            sched.build_request(),
            Ok(CreateTriggerRequest::Schedule(ScheduleCreate {
                timezone: None,
                mode: None,
                workspace_id: "ws-1".into(),
                role: "reviewer".into(),
                prompt: "Nightly triage".into(),
                trigger: TimeTrigger::OnUsageLimitReset,
                auto_archive: true,
                max_runs: None,
            }))
        );

        let mut watch = CreateTriggerForm::new(TriggerKind::PrWatch);
        watch.target_id = "sess-2".into();
        watch.repo = "veqzo/zaino".into();
        watch.pr_number = "519".into();
        watch.max_runs = "10".into();
        assert_eq!(
            watch.build_request(),
            Ok(CreateTriggerRequest::PrWatch(PrWatchCreate {
                mode: None,
                session_id: "sess-2".into(),
                repo: "veqzo/zaino".into(),
                number: 519,
                max_runs: 10,
            }))
        );

        watch.repo = "not-a-repo".into();
        assert!(watch.build_request().is_err());
    }

    #[test]
    fn maps_denial_reasons_to_daemon_text() {
        assert_eq!(
            denial_reason_text(DenialReason::ModeUnavailable),
            "Harness did not offer, accept or keep the required mode"
        );
        assert_eq!(
            denial_reason_text(DenialReason::InteractivePermissionRequired),
            "Unattended turn denied interactive permission"
        );
    }
}
