//! View model for the Triggers page (`DESIGN.md` §18: Heartbeats, Schedules, and PR Watches).

pub(crate) mod format;

use std::collections::{BTreeMap, BTreeSet};

use zaino_protocol::{
    Heartbeat, HeartbeatCreate, HeartbeatRun, LineupAssignmentDto, PrWatch, PrWatchCreate,
    Schedule, ScheduleCreate, ScheduleRequest, TimeTrigger,
};

use crate::daemon_client::{DaemonClient, DaemonClientError, TriggerKind};

pub(crate) use self::format::{
    COMMON_TIMEZONES, RunTone, TriggerDot, TriggerSortBucket, TriggerStateView,
    detect_client_timezone, format_request_time, format_run, format_trigger_time, heartbeat_state,
    pr_watch_state, pr_watch_time_text, schedule_state, trigger_time_tooltip, visible_prompt,
};

/// Snapshot of all three trigger lists and pending Schedule requests from the Daemon.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TriggersSnapshot {
    pub(crate) heartbeats: Vec<Heartbeat>,
    pub(crate) schedules: Vec<Schedule>,
    pub(crate) pr_watches: Vec<PrWatch>,
    pub(crate) schedule_requests: Vec<ScheduleRequest>,
    /// Role assignments of the active Lineup.
    pub(crate) assignments: BTreeMap<String, LineupAssignmentDto>,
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

/// Pending inline delete confirmation target (§18.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingDelete {
    pub(crate) kind: TriggerKind,
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) running: bool,
}

/// Trigger rule mode in the create/edit dialog (§18.7: Once, Repeat, After limit reset).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TriggerRuleMode {
    At,
    Cron,
    OnUsageLimitReset,
}

impl TriggerRuleMode {
    pub(crate) const ALL: [Self; 3] = [Self::At, Self::Cron, Self::OnUsageLimitReset];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::At => "Once",
            Self::Cron => "Repeat",
            Self::OnUsageLimitReset => "After limit reset",
        }
    }
}

/// Validated create or update request ready to send to `DaemonClient`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CreateTriggerRequest {
    Heartbeat(HeartbeatCreate),
    Schedule(ScheduleCreate),
    PrWatch(PrWatchCreate),
}

/// Which closed dropdown picker is currently open in the trigger dialog (§18.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TriggerPicker {
    Session,
    Workspace,
    Role,
    Repeat,
}

/// Built-in Role options for the Schedule Role picker (§18.7, §4.6).
pub(crate) const ROLE_PRESETS: [&str; 4] = ["planner", "implementer", "explorer", "reviewer"];

/// Repeat preset `(label, cron)` entries for the trigger dialog (§18.7).
pub(crate) const REPEAT_PRESETS: [(&str, &str); 5] = [
    ("Every 15 min", "*/15 * * * *"),
    ("Every hour", "0 * * * *"),
    ("Daily at 02:00", "0 2 * * *"),
    ("Weekdays at 02:00", "0 2 * * 1-5"),
    ("Weekly (Mon 02:00)", "0 2 * * 1"),
];

/// State of the create / edit trigger dialog (§18.7).
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "Independent UI toggles for the trigger dialog form"
)]
pub(crate) struct CreateTriggerForm {
    pub(crate) kind: TriggerKind,
    /// When `Some`, submitting updates the existing trigger instead of creating a new one.
    pub(crate) editing_id: Option<String>,
    pub(crate) mode: String,
    pub(crate) target_id: String,
    pub(crate) role: String,
    pub(crate) repo: String,
    pub(crate) pr_number: String,
    pub(crate) pr_input: String,
    pub(crate) prompt: String,
    pub(crate) rule_mode: TriggerRuleMode,
    pub(crate) rule_value: String,
    pub(crate) timezone: String,
    pub(crate) zone_picker_open: bool,
    pub(crate) open_picker: Option<TriggerPicker>,
    pub(crate) custom_cron: bool,
    pub(crate) more_options_open: bool,
    pub(crate) max_runs: String,
    pub(crate) auto_archive: bool,
    pub(crate) error: Option<String>,
    pub(crate) submitting: bool,
}

impl CreateTriggerForm {
    pub(crate) fn new_with_timezone(kind: TriggerKind, timezone: String) -> Self {
        Self {
            kind,
            editing_id: None,
            mode: String::new(),
            target_id: String::new(),
            role: "implementer".to_owned(),
            repo: String::new(),
            pr_number: String::new(),
            pr_input: String::new(),
            prompt: String::new(),
            rule_mode: TriggerRuleMode::Cron,
            rule_value: "0 * * * *".to_owned(),
            timezone,
            zone_picker_open: false,
            open_picker: None,
            custom_cron: false,
            more_options_open: false,
            max_runs: match kind {
                TriggerKind::Schedule => String::new(),
                TriggerKind::Heartbeat | TriggerKind::PrWatch => "10".to_owned(),
            },
            auto_archive: true,
            error: None,
            submitting: false,
        }
    }

    pub(crate) fn from_heartbeat(item: &Heartbeat, client_tz: &str) -> Self {
        let (rule_mode, rule_value) = split_time_trigger(&item.config.trigger);
        let custom_cron = rule_mode == TriggerRuleMode::Cron
            && !REPEAT_PRESETS.iter().any(|(_, cron)| *cron == rule_value);
        Self {
            kind: TriggerKind::Heartbeat,
            editing_id: Some(item.id.clone()),
            mode: item.config.mode.clone().unwrap_or_default(),
            target_id: item.config.session_id.clone(),
            role: "implementer".to_owned(),
            repo: String::new(),
            pr_number: String::new(),
            pr_input: String::new(),
            prompt: item.config.prompt.clone(),
            rule_mode,
            rule_value,
            timezone: item
                .config
                .timezone
                .clone()
                .filter(|z| !z.trim().is_empty())
                .unwrap_or_else(|| client_tz.to_owned()),
            zone_picker_open: false,
            open_picker: None,
            custom_cron,
            more_options_open: false,
            max_runs: item.config.max_runs.to_string(),
            auto_archive: true,
            error: None,
            submitting: false,
        }
    }

    pub(crate) fn from_schedule(item: &Schedule, client_tz: &str) -> Self {
        let (rule_mode, rule_value) = split_time_trigger(&item.config.trigger);
        let custom_cron = rule_mode == TriggerRuleMode::Cron
            && !REPEAT_PRESETS.iter().any(|(_, cron)| *cron == rule_value);
        Self {
            kind: TriggerKind::Schedule,
            editing_id: Some(item.id.clone()),
            mode: item.config.mode.clone().unwrap_or_default(),
            target_id: item.config.workspace_id.clone(),
            role: item.config.role.clone(),
            repo: String::new(),
            pr_number: String::new(),
            pr_input: String::new(),
            prompt: item.config.prompt.clone(),
            rule_mode,
            rule_value,
            timezone: item
                .config
                .timezone
                .clone()
                .filter(|z| !z.trim().is_empty())
                .unwrap_or_else(|| client_tz.to_owned()),
            zone_picker_open: false,
            open_picker: None,
            custom_cron,
            more_options_open: false,
            max_runs: item
                .config
                .max_runs
                .map_or_else(String::new, |n| n.to_string()),
            auto_archive: item.config.auto_archive,
            error: None,
            submitting: false,
        }
    }

    pub(crate) fn from_pr_watch(item: &PrWatch, client_tz: &str) -> Self {
        Self {
            kind: TriggerKind::PrWatch,
            editing_id: Some(item.id.clone()),
            mode: item.config.mode.clone().unwrap_or_default(),
            target_id: item.config.session_id.clone(),
            role: "implementer".to_owned(),
            repo: item.config.repo.clone(),
            pr_number: item.config.number.to_string(),
            pr_input: format!("{}#{}", item.config.repo, item.config.number),
            prompt: String::new(),
            rule_mode: TriggerRuleMode::Cron,
            rule_value: String::new(),
            timezone: client_tz.to_owned(),
            zone_picker_open: false,
            open_picker: None,
            custom_cron: false,
            more_options_open: false,
            max_runs: item.config.max_runs.to_string(),
            auto_archive: true,
            error: None,
            submitting: false,
        }
    }

    /// Formats the dialog's `"Next:"` preview directly from the trigger rule (§18.7).
    pub(crate) fn preview_when(&self, client_tz: &str) -> String {
        match self.parse_time_trigger() {
            Ok(trigger) => format_trigger_time(&trigger, Some(&self.timezone), client_tz, None).0,
            Err(_) => "—".to_owned(),
        }
    }

    pub(crate) fn build_request(&self) -> Result<CreateTriggerRequest, String> {
        let target = self.target_id.trim();
        let mode = (!self.mode.trim().is_empty()).then(|| self.mode.trim().to_owned());
        zaino_protocol::heartbeat::validate_trigger_mode(mode.as_deref())?;
        let tz = (!self.timezone.trim().is_empty()).then(|| self.timezone.trim().to_owned());
        match self.kind {
            TriggerKind::Heartbeat => {
                if target.is_empty() {
                    return Err("Pick a Session.".to_owned());
                }
                let prompt = self.prompt.trim();
                if prompt.is_empty() {
                    return Err("Enter a prompt.".to_owned());
                }
                let max_runs = parse_positive_u32(&self.max_runs, "maximum runs")?;
                let trigger = self.parse_time_trigger()?;
                let timezone = if matches!(trigger, TimeTrigger::OnUsageLimitReset) {
                    None
                } else {
                    tz
                };
                Ok(CreateTriggerRequest::Heartbeat(HeartbeatCreate {
                    timezone,
                    mode,
                    session_id: target.to_owned(),
                    prompt: prompt.to_owned(),
                    trigger,
                    max_runs,
                }))
            }
            TriggerKind::Schedule => {
                if target.is_empty() {
                    return Err("Pick a Workspace.".to_owned());
                }
                let role = self.role.trim();
                if role.is_empty() {
                    return Err("Pick a Role.".to_owned());
                }
                let prompt = self.prompt.trim();
                if prompt.is_empty() {
                    return Err("Enter a prompt.".to_owned());
                }
                let max_runs = if self.max_runs.trim().is_empty() {
                    None
                } else {
                    Some(parse_positive_u32(&self.max_runs, "maximum runs")?)
                };
                let trigger = self.parse_time_trigger()?;
                let timezone = if matches!(trigger, TimeTrigger::OnUsageLimitReset) {
                    None
                } else {
                    tz
                };
                Ok(CreateTriggerRequest::Schedule(ScheduleCreate {
                    timezone,
                    mode,
                    workspace_id: target.to_owned(),
                    role: role.to_owned(),
                    prompt: prompt.to_owned(),
                    trigger,
                    auto_archive: self.auto_archive,
                    max_runs,
                }))
            }
            TriggerKind::PrWatch => {
                if target.is_empty() {
                    return Err("Pick a Session.".to_owned());
                }
                let (repo, number) = self.resolve_pr_reference()?;
                let max_runs = parse_positive_u32(&self.max_runs, "maximum runs")?;
                Ok(CreateTriggerRequest::PrWatch(PrWatchCreate {
                    mode,
                    session_id: target.to_owned(),
                    repo,
                    number,
                    max_runs,
                }))
            }
        }
    }

    fn resolve_pr_reference(&self) -> Result<(String, u64), String> {
        let combined = self.pr_input.trim();
        if !combined.is_empty()
            && let Some((repo, num)) = parse_pr_reference(combined, self.repo.trim())
        {
            return Ok((repo, num));
        }
        let repo = self.repo.trim();
        if !is_valid_repo(repo) {
            return Err("Enter a pull request as owner/repo#123 or a GitHub URL.".to_owned());
        }
        let number = self
            .pr_number
            .trim()
            .trim_start_matches('#')
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| "Enter a valid pull request number.".to_owned())?;
        Ok((repo.to_owned(), number))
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
                    .ok_or_else(|| "Enter a valid Unix timestamp in seconds.".to_owned())?;
                Ok(TimeTrigger::At(ts))
            }
            TriggerRuleMode::OnUsageLimitReset => Ok(TimeTrigger::OnUsageLimitReset),
        }
    }
}

fn split_time_trigger(trigger: &TimeTrigger) -> (TriggerRuleMode, String) {
    match trigger {
        TimeTrigger::Cron(expr) => (TriggerRuleMode::Cron, expr.clone()),
        TimeTrigger::At(ts) => (TriggerRuleMode::At, ts.to_string()),
        TimeTrigger::OnUsageLimitReset => (TriggerRuleMode::OnUsageLimitReset, String::new()),
    }
}

/// Parses `#535`, `owner/repo#535`, or `https://github.com/owner/repo/pull/535`.
pub(crate) fn parse_pr_reference(raw: &str, default_repo: &str) -> Option<(String, u64)> {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix('#') {
        let num = rest.parse::<u64>().ok().filter(|n| *n > 0)?;
        if is_valid_repo(default_repo) {
            return Some((default_repo.to_owned(), num));
        }
        return None;
    }
    if let Some((repo, num_str)) = trimmed.split_once('#')
        && is_valid_repo(repo)
    {
        let num = num_str.trim().parse::<u64>().ok().filter(|n| *n > 0)?;
        return Some((repo.trim().to_owned(), num));
    }
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))?;
    let parts: Vec<&str> = without_scheme.split('/').collect();
    if parts.len() >= 5 && parts[3] == "pull" {
        let repo = format!("{}/{}", parts[1], parts[2]);
        let num = parts[4].parse::<u64>().ok().filter(|n| *n > 0)?;
        if is_valid_repo(&repo) {
            return Some((repo, num));
        }
    }
    None
}

fn is_valid_repo(repo: &str) -> bool {
    let Some((owner, name)) = repo.split_once('/') else {
        return false;
    };
    !owner.is_empty() && !name.is_empty() && !name.contains('/')
}

fn parse_positive_u32(raw: &str, label: &str) -> Result<u32, String> {
    raw.trim()
        .parse::<u32>()
        .ok()
        .filter(|v| *v > 0)
        .ok_or_else(|| format!("Enter a positive number for {label}."))
}

/// View model owned by [`crate::ui::shell::triggers::TriggersPage`].
#[derive(Debug, Clone)]
pub(crate) struct TriggersViewModel {
    pub(crate) session_modes: BTreeMap<String, Vec<zaino_protocol::SessionSelectionOption>>,
    pub(crate) session_titles: BTreeMap<String, String>,
    pub(crate) workspace_names: BTreeMap<String, String>,
    pub(crate) client_timezone: String,
    pub(crate) daemon_tag: Option<String>,
    pub(crate) disconnected_daemon: Option<String>,
    pub(crate) snapshot: TriggersSnapshot,
    pub(crate) loading: bool,
    pub(crate) load_error: Option<String>,
    pub(crate) action_error: Option<String>,
    pub(crate) row_error: Option<(TriggerKey, String)>,
    pub(crate) request_error: Option<(String, String)>,
    pub(crate) busy: Option<TriggerKey>,
    pub(crate) busy_request: Option<String>,
    pub(crate) expanded: Option<TriggerKey>,
    pub(crate) prompt_expanded: BTreeSet<TriggerKey>,
    pub(crate) history_expanded_all: BTreeSet<TriggerKey>,
    pub(crate) histories: BTreeMap<TriggerKey, Vec<HeartbeatRun>>,
    pub(crate) history_loading: Option<TriggerKey>,
    pub(crate) history_error: Option<(TriggerKey, String)>,
    pub(crate) create_form: Option<CreateTriggerForm>,
    pub(crate) new_menu_open: bool,
    pub(crate) row_menu: Option<TriggerKey>,
    pub(crate) confirm_delete: Option<PendingDelete>,
    load_generation: u64,
}

impl Default for TriggersViewModel {
    fn default() -> Self {
        Self::new()
    }
}

impl TriggersViewModel {
    pub(crate) fn new() -> Self {
        Self {
            session_modes: BTreeMap::new(),
            session_titles: BTreeMap::new(),
            workspace_names: BTreeMap::new(),
            client_timezone: detect_client_timezone(),
            daemon_tag: None,
            disconnected_daemon: None,
            snapshot: TriggersSnapshot::default(),
            loading: false,
            load_error: None,
            action_error: None,
            row_error: None,
            request_error: None,
            busy: None,
            busy_request: None,
            expanded: None,
            prompt_expanded: BTreeSet::new(),
            history_expanded_all: BTreeSet::new(),
            histories: BTreeMap::new(),
            history_loading: None,
            history_error: None,
            create_form: None,
            new_menu_open: false,
            row_menu: None,
            confirm_delete: None,
            load_generation: 0,
        }
    }

    /// Drops the view state of the lost connection and keeps what the rows show.
    pub(crate) fn disconnected(self, daemon: String) -> Self {
        Self {
            snapshot: self.snapshot,
            session_titles: self.session_titles,
            workspace_names: self.workspace_names,
            histories: self.histories,
            daemon_tag: self.daemon_tag,
            disconnected_daemon: Some(daemon),
            load_generation: self.load_generation,
            ..Self::new()
        }
    }

    /// Everything besides time and prompt that approving `request` covers (§18.5).
    pub(crate) fn request_summary(&self, request: &ScheduleRequest) -> String {
        let (workspace, _) = self.workspace_name(&request.config.workspace_id);
        let assignment = self
            .snapshot
            .assignments
            .get(&request.config.role)
            .map_or_else(
                || "no Lineup assignment".to_owned(),
                |assignment| {
                    let harness = format::harness_display_name(&assignment.harness);
                    match &assignment.model {
                        Some(model) => format!("{harness} {model}"),
                        None => harness.to_owned(),
                    }
                },
            );
        let runs = match request.config.max_runs {
            Some(1) => "1 run".to_owned(),
            Some(max) => format!("up to {max} runs"),
            None => "no run limit".to_owned(),
        };
        let archive = if request.config.auto_archive {
            "archives when done"
        } else {
            "keeps the Workspace"
        };
        format!(
            "{workspace} · {} · {assignment} · {runs} · {archive}",
            request.config.role
        )
    }

    pub(crate) fn begin_load(&mut self) -> u64 {
        self.load_generation += 1;
        self.loading = true;
        self.load_error = None;
        self.load_generation
    }

    /// Returns whether a new snapshot is on screen. A late or failed reply shows nothing new.
    pub(crate) fn apply_load_result(
        &mut self,
        generation: u64,
        result: Result<TriggersSnapshot, String>,
    ) -> bool {
        if generation != self.load_generation {
            return false;
        }
        self.loading = false;
        match result {
            Ok(snapshot) => {
                self.snapshot = snapshot;
                self.load_error = None;
                true
            }
            Err(error) => {
                self.load_error = Some(error);
                false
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
            && self.snapshot.schedule_requests.is_empty()
    }

    pub(crate) fn session_title(&self, session_id: &str) -> (&str, bool) {
        match self.session_titles.get(session_id) {
            Some(title) if !title.trim().is_empty() => (title.as_str(), true),
            _ => ("Session not found", false),
        }
    }

    /// The title of the Session that created a trigger, when a Session did.
    pub(crate) fn creator_title(&self, created_by: &str) -> Option<&str> {
        let session_id = created_by.strip_prefix("mcp:").unwrap_or(created_by);
        let (title, found) = self.session_title(session_id);
        found.then_some(title)
    }

    pub(crate) fn workspace_name(&self, workspace_id: &str) -> (&str, bool) {
        match self.workspace_names.get(workspace_id) {
            Some(name) if !name.trim().is_empty() => (name.as_str(), true),
            _ => ("Workspace not found", false),
        }
    }

    pub(crate) fn latest_run(&self, key: &TriggerKey) -> Option<&HeartbeatRun> {
        let lists = &self.snapshot;
        match key.kind {
            TriggerKind::Heartbeat => find(&lists.heartbeats, &key.id)?.last_run.as_ref(),
            TriggerKind::Schedule => find(&lists.schedules, &key.id)?.last_run.as_ref(),
            TriggerKind::PrWatch => find(&lists.pr_watches, &key.id)?.last_run.as_ref(),
        }
    }

    pub(crate) async fn fetch_all(
        client: &dyn DaemonClient,
    ) -> Result<TriggersSnapshot, DaemonClientError> {
        let (lists, assignments) = tokio::join!(
            async {
                tokio::try_join!(
                    client.heartbeat_list(),
                    client.schedule_list(),
                    client.pr_watch_list(),
                    client.schedule_request_list(),
                )
            },
            active_assignments(client),
        );
        let (heartbeats, schedules, pr_watches, schedule_requests) = lists?;
        Ok(TriggersSnapshot {
            heartbeats,
            schedules,
            pr_watches,
            schedule_requests,
            assignments,
        })
    }
}

/// A Daemon that cannot list Lineups still lists its triggers.
async fn active_assignments(client: &dyn DaemonClient) -> BTreeMap<String, LineupAssignmentDto> {
    let Ok(mut result) = client.lineup_list().await else {
        return BTreeMap::new();
    };
    let active = result.active_id.take();
    result
        .lineups
        .into_iter()
        .find(|lineup| Some(&lineup.id) == active.as_ref())
        .map(|lineup| lineup.roles)
        .unwrap_or_default()
}

fn find<'a, T>(items: &'a [Heartbeat<T>], id: &str) -> Option<&'a Heartbeat<T>> {
    items.iter().find(|item| item.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_create_forms_and_sends_timezone_for_time_triggers() {
        let mut hb = CreateTriggerForm::new_with_timezone(
            TriggerKind::Heartbeat,
            "Europe/Berlin".to_owned(),
        );
        assert!(hb.build_request().is_err());
        hb.target_id = "sess-1".into();
        hb.mode = "plan".into();
        hb.prompt = "Check CI".into();
        hb.rule_value = "*/5 * * * *".into();
        hb.max_runs = "5".into();
        assert_eq!(
            hb.build_request(),
            Ok(CreateTriggerRequest::Heartbeat(HeartbeatCreate {
                timezone: Some("Europe/Berlin".into()),
                mode: Some("plan".into()),
                session_id: "sess-1".into(),
                prompt: "Check CI".into(),
                trigger: TimeTrigger::Cron("*/5 * * * *".into()),
                max_runs: 5,
            }))
        );

        let mut sched =
            CreateTriggerForm::new_with_timezone(TriggerKind::Schedule, "Asia/Tokyo".to_owned());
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

        let mut watch = CreateTriggerForm::new_with_timezone(TriggerKind::PrWatch, "UTC".into());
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
    fn parses_pr_references() {
        assert_eq!(
            parse_pr_reference("#535", "veqzo/zaino"),
            Some(("veqzo/zaino".into(), 535))
        );
        assert_eq!(
            parse_pr_reference("owner/repo#42", ""),
            Some(("owner/repo".into(), 42))
        );
        assert_eq!(
            parse_pr_reference("https://github.com/veqzo/zaino/pull/529", ""),
            Some(("veqzo/zaino".into(), 529))
        );
        assert_eq!(parse_pr_reference("#535", ""), None);
    }

    #[test]
    fn edit_forms_preserve_id_and_timezone() {
        let hb = Heartbeat {
            id: "hb-7".into(),
            config: HeartbeatCreate {
                timezone: Some("Asia/Tokyo".into()),
                mode: Some("plan".into()),
                session_id: "sess-1".into(),
                prompt: "Check".into(),
                trigger: TimeTrigger::Cron("0 9 * * *".into()),
                max_runs: 4,
            },
            next_run: None,
            runs: 1,
            pause_reason: None,
            usage_wait: None,
            created_by: None,
            title: None,
            pr_state: None,
            last_error: None,
            last_run: None,
        };
        let form = CreateTriggerForm::from_heartbeat(&hb, "Europe/Berlin");
        assert_eq!(form.editing_id.as_deref(), Some("hb-7"));
        assert_eq!(form.timezone, "Asia/Tokyo");
        assert_eq!(form.rule_value, "0 9 * * *");
    }

    #[test]
    fn maps_denial_reasons_to_daemon_text() {
        assert_eq!(
            format::denial_reason_text(zaino_protocol::DenialReason::ModeUnavailable),
            "Harness did not offer, accept or keep the required mode"
        );
        assert_eq!(
            format::denial_reason_text(zaino_protocol::DenialReason::InteractivePermissionRequired),
            "Unattended turn denied interactive permission"
        );
    }


    #[test]
    fn a_session_that_asked_for_a_schedule_is_named_as_its_creator() {
        let mut model = TriggersViewModel::new();
        model
            .session_titles
            .insert("sess-1".into(), "Night planner".into());
        assert_eq!(model.creator_title("mcp:sess-1"), Some("Night planner"));
        assert_eq!(model.creator_title("zaino-cli"), None);
    }
}
