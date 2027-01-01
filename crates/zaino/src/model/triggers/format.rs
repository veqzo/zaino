//! Pure formatting, ordering, and state classification for Triggers (`DESIGN.md` §18.2–§18.4).

use chrono::{TimeZone as _, Timelike as _, Utc};
use chrono_tz::Tz;
use zaino_protocol::{
    DenialReason, Heartbeat, HeartbeatRun, PrState, PrWatch, PrWatchError, PrWatchErrorKind,
    RunOutcome, Schedule, TimeTrigger, UsageWait,
};

/// Visual tone for a trigger status dot or run result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TriggerDot {
    None,
    Muted,
    Success,
    /// Active run: `success` dot with pulse ring.
    SuccessPulse,
    Warning,
    Danger,
}

/// Sort bucket inside each Triggers group (§18.2: failed, active by next run, paused, complete).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum TriggerSortBucket {
    Failed = 0,
    Active = 1,
    Paused = 2,
    Complete = 3,
}

/// Computed state display for one trigger row (§18.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TriggerStateView {
    pub(crate) dot: TriggerDot,
    pub(crate) text: String,
    pub(crate) secondary: Option<String>,
    pub(crate) bucket: TriggerSortBucket,
    pub(crate) full_reason: Option<String>,
    pub(crate) recovery: Option<&'static str>,
}

/// Visual tone for a run row result (§18.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunTone {
    Normal,
    Muted,
    Danger,
}

/// Computed display for one run history entry (§18.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RunView {
    pub(crate) time_text: String,
    pub(crate) label: &'static str,
    pub(crate) tone: RunTone,
    pub(crate) reason: Option<String>,
    pub(crate) session_id: Option<String>,
}

/// Common IANA time zones offered by the dialog picker, with the client zone inserted first.
pub(crate) const COMMON_TIMEZONES: &[&str] = &[
    "UTC",
    "Europe/Berlin",
    "Europe/London",
    "Europe/Paris",
    "Europe/Zurich",
    "America/New_York",
    "America/Chicago",
    "America/Denver",
    "America/Los_Angeles",
    "Asia/Tokyo",
    "Asia/Singapore",
    "Asia/Shanghai",
    "Australia/Sydney",
];

/// Returns the Client's local IANA time zone name, falling back to `"UTC"`.
pub(crate) fn detect_client_timezone() -> String {
    if let Ok(tz) = std::env::var("TZ") {
        let trimmed = tz.trim().trim_start_matches(':');
        if !trimmed.is_empty() && trimmed.parse::<Tz>().is_ok() {
            return trimmed.to_owned();
        }
    }
    iana_time_zone::get_timezone()
        .ok()
        .filter(|name| name.parse::<Tz>().is_ok())
        .unwrap_or_else(|| "UTC".to_owned())
}

/// Returns the short display city/label for an IANA time zone (e.g. `Asia/Tokyo` -> `Tokyo`).
pub(crate) fn short_zone_name(zone: &str) -> String {
    let tail = zone.rsplit('/').next().unwrap_or(zone);
    tail.replace('_', " ")
}

/// Parses an IANA zone string, defaulting to UTC if missing or invalid.
fn parse_tz(zone: Option<&str>, fallback: &str) -> Tz {
    zone.and_then(|z| z.parse::<Tz>().ok())
        .or_else(|| fallback.parse::<Tz>().ok())
        .unwrap_or(Tz::UTC)
}

/// Returns the effective zone name for a trigger (trigger's own zone or client zone).
pub(crate) fn effective_zone<'a>(trigger_tz: Option<&'a str>, client_tz: &'a str) -> &'a str {
    trigger_tz
        .filter(|z| !z.trim().is_empty())
        .unwrap_or(client_tz)
}

/// Formats a Unix timestamp in seconds as `HH:MM` in the given time zone.
pub(crate) fn format_hh_mm(secs: i64, tz: Tz) -> String {
    let Some(dt) = Utc.timestamp_opt(secs, 0).single() else {
        return "—".to_owned();
    };
    let local = dt.with_timezone(&tz);
    format!("{:02}:{:02}", local.hour(), local.minute())
}

/// Formats a Unix timestamp in seconds as `Jan 15` in the given time zone.
pub(crate) fn format_month_day(secs: i64, tz: Tz) -> String {
    let Some(dt) = Utc.timestamp_opt(secs, 0).single() else {
        return "—".to_owned();
    };
    dt.with_timezone(&tz).format("%b %-d").to_string()
}

/// Formats a Unix timestamp in seconds as `Jan 15, 08:00` in the given time zone.
pub(crate) fn format_month_day_time(secs: i64, tz: Tz) -> String {
    let Some(dt) = Utc.timestamp_opt(secs, 0).single() else {
        return "—".to_owned();
    };
    dt.with_timezone(&tz).format("%b %-d, %H:%M").to_string()
}

/// Formats a [`TimeTrigger`] according to `DESIGN.md` §18.3.
///
/// Returns `(display_text, is_mono_cron)`.
pub(crate) fn format_trigger_time(
    trigger: &TimeTrigger,
    trigger_tz: Option<&str>,
    client_tz: &str,
    harness_name: Option<&str>,
) -> (String, bool) {
    let eff_zone = effective_zone(trigger_tz, client_tz);
    let zone_suffix = if trigger_tz.is_some_and(|z| !z.is_empty() && z != client_tz) {
        format!(" {}", short_zone_name(eff_zone))
    } else {
        String::new()
    };
    match trigger {
        TimeTrigger::Cron(expr) => {
            let (text, is_cron) = format_cron_human(expr);
            (format!("{text}{zone_suffix}"), is_cron)
        }
        TimeTrigger::At(ts) => {
            let tz = parse_tz(trigger_tz, client_tz);
            (
                format!("once, {}{zone_suffix}", format_month_day_time(*ts, tz)),
                false,
            )
        }
        TimeTrigger::OnUsageLimitReset => {
            let label = match harness_name {
                Some(name) if !name.trim().is_empty() => format!("when {name} resets"),
                _ => "when limit resets".to_owned(),
            };
            (label, false)
        }
    }
}

/// Formats a PR Watch trigger time line (§18.3).
pub(crate) fn pr_watch_time_text() -> &'static str {
    "follows reviews and checks"
}

/// Resolves a Harness display name from an optional [`UsageWait`] payload (§18.3).
pub(crate) fn usage_wait_harness_name(wait: Option<&UsageWait>) -> Option<String> {
    let UsageWait::Reset { harness, .. } = wait? else {
        return None;
    };
    let trimmed = harness.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(harness_display_name(trimmed).to_owned())
}

/// The product name of a Harness ID, or the ID for one this Client does not know.
pub(crate) fn harness_display_name(id: &str) -> &str {
    zaino_protocol::HarnessKind::ALL
        .iter()
        .find(|kind| kind.as_str() == id)
        .map_or(id, |kind| kind.display_name())
}

/// Formats a Schedule request header time with the zone it is shown in (§18.5).
///
/// A cron rule without a zone runs in the local time of the Daemon.
pub(crate) fn format_request_time(
    trigger: &TimeTrigger,
    trigger_tz: Option<&str>,
    client_tz: &str,
) -> String {
    let own_zone = trigger_tz.filter(|zone| !zone.trim().is_empty());
    let shown_zone = own_zone.unwrap_or(client_tz);
    let (base, _) = format_trigger_time(trigger, Some(shown_zone), shown_zone, None);
    let label = match (own_zone, trigger) {
        (None, TimeTrigger::Cron(_)) => "Daemon local time",
        _ => shown_zone,
    };
    let capitalized = capitalize_first(&insert_at_before_time(&base));
    format!("{capitalized} ({label})")
}

fn insert_at_before_time(label: &str) -> String {
    if let Some((prefix, rest)) = label.split_once(' ')
        && rest.len() == 5
        && rest.as_bytes()[2] == b':'
        && !prefix.eq_ignore_ascii_case("every")
    {
        return format!("{prefix} at {rest}");
    }
    label.to_owned()
}

/// Formats a tooltip showing the full zone and raw cron text when present (§18.3).
pub(crate) fn trigger_time_tooltip(
    trigger: &TimeTrigger,
    trigger_tz: Option<&str>,
    client_tz: &str,
) -> String {
    let eff_zone = effective_zone(trigger_tz, client_tz);
    match trigger {
        TimeTrigger::Cron(expr) => format!("{expr} · {eff_zone}"),
        TimeTrigger::At(ts) => {
            let tz = parse_tz(trigger_tz, client_tz);
            format!("{} · {eff_zone}", format_month_day_time(*ts, tz))
        }
        TimeTrigger::OnUsageLimitReset => "Runs when the Harness usage limit resets".to_owned(),
    }
}

fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// Maps common 5-field cron expressions to the §18.3 human labels.
///
/// Returns `(label, is_raw_cron)`.
fn format_cron_human(expr: &str) -> (String, bool) {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() != 5 {
        return (expr.trim().to_owned(), true);
    }
    let (min, hour, dom, mon, dow) = (fields[0], fields[1], fields[2], fields[3], fields[4]);
    if dom == "*" && mon == "*" && dow == "*" {
        if let Some(step) = min.strip_prefix("*/")
            && hour == "*"
            && let Ok(n) = step.parse::<u32>()
            && n > 0
        {
            return (format!("every {n} min"), false);
        }
        if min == "0"
            && let Some(step) = hour.strip_prefix("*/")
            && let Ok(n) = step.parse::<u32>()
            && n > 0
        {
            let unit = if n == 1 { "hour" } else { "hours" };
            return (format!("every {n} {unit}"), false);
        }
        if let (Ok(m), Ok(h)) = (min.parse::<u32>(), hour.parse::<u32>())
            && m < 60
            && h < 24
        {
            return (format!("daily {h:02}:{m:02}"), false);
        }
    }
    if dom == "*"
        && mon == "*"
        && matches!(dow, "1-5" | "MON-FRI" | "mon-fri")
        && let (Ok(m), Ok(h)) = (min.parse::<u32>(), hour.parse::<u32>())
        && m < 60
        && h < 24
    {
        return (format!("weekdays {h:02}:{m:02}"), false);
    }
    if dom == "*"
        && mon == "*"
        && let Some(day_name) = parse_weekday(dow)
        && let (Ok(m), Ok(h)) = (min.parse::<u32>(), hour.parse::<u32>())
        && m < 60
        && h < 24
    {
        return (format!("{day_name} {h:02}:{m:02}"), false);
    }
    (expr.trim().to_owned(), true)
}

fn parse_weekday(dow: &str) -> Option<&'static str> {
    match dow.to_ascii_lowercase().as_str() {
        "0" | "7" | "sun" => Some("Sun"),
        "1" | "mon" => Some("Mon"),
        "2" | "tue" => Some("Tue"),
        "3" | "wed" => Some("Wed"),
        "4" | "thu" => Some("Thu"),
        "5" | "fri" => Some("Fri"),
        "6" | "sat" => Some("Sat"),
        _ => None,
    }
}

/// Formats the relative next-run text (§18.4: `in 6 min`, or `Jan 15` when > 1 day away).
pub(crate) fn format_next_run(next_run: i64, now_secs: i64, tz: Tz) -> String {
    let diff = next_run - now_secs;
    if diff <= 0 {
        return "now".to_owned();
    }
    if diff < 60 {
        return "in <1 min".to_owned();
    }
    if diff < 3_600 {
        let mins = diff / 60;
        return format!("in {mins} min");
    }
    if diff < 86_400 {
        let hours = diff / 3_600;
        return format!("in {hours} h");
    }
    format_month_day(next_run, tz)
}

/// Short error label and recovery guidance for a [`PrWatchErrorKind`] (§18.4).
pub(crate) fn pr_watch_error_copy(error: &PrWatchError) -> (&'static str, &'static str) {
    match error.kind {
        PrWatchErrorKind::MissingGh => (
            "gh not installed",
            "Install gh on the Daemon host, then resume.",
        ),
        PrWatchErrorKind::AuthRequired => (
            "gh not signed in",
            "Sign in to gh on the Daemon host, then resume.",
        ),
        PrWatchErrorKind::RateLimited => (
            "GitHub rate limit",
            "Wait for the GitHub rate limit to reset, then resume.",
        ),
        PrWatchErrorKind::Network => (
            "Network error",
            "Check network access to GitHub, then resume.",
        ),
        PrWatchErrorKind::TooLarge => (
            "PR reply too large",
            "The pull request reply exceeded the limit. Resume to retry.",
        ),
        PrWatchErrorKind::Timeout => (
            "gh timed out",
            "Check network access to GitHub, then resume.",
        ),
        PrWatchErrorKind::Other => (
            "PR Watch error",
            "Check the pull request and gh on the Daemon host, then resume.",
        ),
    }
}

/// Computes the §18.4 state view for a Heartbeat.
pub(crate) fn heartbeat_state(
    item: &Heartbeat,
    latest_run: Option<&HeartbeatRun>,
    now_secs: i64,
    client_tz: &str,
) -> TriggerStateView {
    let tz = parse_tz(item.config.timezone.as_deref(), client_tz);
    let complete = item.runs >= item.config.max_runs && item.next_run.is_none();
    compute_state_view(
        item.next_run,
        item.pause_reason.as_deref(),
        item.usage_wait.as_ref(),
        None,
        None,
        complete,
        latest_run,
        now_secs,
        tz,
    )
}

/// Computes the §18.4 state view for a Schedule.
pub(crate) fn schedule_state(
    item: &Schedule,
    latest_run: Option<&HeartbeatRun>,
    now_secs: i64,
    client_tz: &str,
) -> TriggerStateView {
    let tz = parse_tz(item.config.timezone.as_deref(), client_tz);
    let complete = item
        .config
        .max_runs
        .is_some_and(|max| item.runs >= max && item.next_run.is_none());
    compute_state_view(
        item.next_run,
        item.pause_reason.as_deref(),
        item.usage_wait.as_ref(),
        None,
        None,
        complete,
        latest_run,
        now_secs,
        tz,
    )
}

/// Computes the §18.4 state view for a PR Watch.
pub(crate) fn pr_watch_state(
    item: &PrWatch,
    latest_run: Option<&HeartbeatRun>,
    now_secs: i64,
    client_tz: &str,
) -> TriggerStateView {
    let tz = parse_tz(None, client_tz);
    let complete = matches!(item.pr_state, Some(PrState::Merged | PrState::Closed))
        || (item.runs >= item.config.max_runs && item.next_run.is_none());
    compute_state_view(
        item.next_run,
        item.pause_reason.as_deref(),
        item.usage_wait.as_ref(),
        item.pr_state,
        item.last_error.as_ref(),
        complete,
        latest_run,
        now_secs,
        tz,
    )
}

/// The Daemon pauses a trigger with one of these reasons when it finishes normally.
pub(crate) fn is_completion_reason(reason: &str) -> bool {
    matches!(
        reason,
        "one-shot elapsed" | "run cap reached" | "PR merged" | "PR closed"
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "Shared state classifier for all three trigger DTOs"
)]
fn compute_state_view(
    next_run: Option<i64>,
    pause_reason: Option<&str>,
    usage_wait: Option<&UsageWait>,
    pr_state: Option<PrState>,
    last_error: Option<&PrWatchError>,
    complete: bool,
    latest_run: Option<&HeartbeatRun>,
    now_secs: i64,
    tz: Tz,
) -> TriggerStateView {
    if pause_reason.map_or(complete, is_completion_reason) {
        let text = match pr_state {
            Some(PrState::Merged) => "Merged",
            Some(PrState::Closed) => "Closed",
            _ => "Done",
        };
        return TriggerStateView {
            dot: TriggerDot::None,
            text: text.to_owned(),
            secondary: None,
            bucket: TriggerSortBucket::Complete,
            full_reason: None,
            recovery: None,
        };
    }

    if let Some(reason) = pause_reason {
        return paused_state_view(reason, usage_wait, last_error, tz);
    }

    if matches!(latest_run.map(|r| r.outcome), Some(RunOutcome::Pending)) {
        return TriggerStateView {
            dot: TriggerDot::SuccessPulse,
            text: "Running".to_owned(),
            secondary: None,
            bucket: TriggerSortBucket::Active,
            full_reason: None,
            recovery: None,
        };
    }

    if let Some(err) = last_error {
        let (short, recovery) = pr_watch_error_copy(err);
        return TriggerStateView {
            dot: TriggerDot::Danger,
            text: short.to_owned(),
            secondary: next_run.map(|ts| format_next_run(ts, now_secs, tz)),
            bucket: TriggerSortBucket::Failed,
            full_reason: Some(err.message.clone()),
            recovery: Some(recovery),
        };
    }

    if let Some(wait) = usage_wait {
        let text = match wait {
            UsageWait::Reset {
                resets_at_epoch_seconds: Some(ts),
                ..
            } => {
                let secs = i64::try_from(*ts).unwrap_or(i64::MAX);
                format!("resets {}", format_hh_mm(secs, tz))
            }
            UsageWait::Reset {
                resets_at_epoch_seconds: None,
                ..
            }
            | UsageWait::Limit { .. } => "waits for reset".to_owned(),
        };
        return TriggerStateView {
            dot: TriggerDot::Muted,
            text,
            secondary: None,
            bucket: TriggerSortBucket::Active,
            full_reason: None,
            recovery: None,
        };
    }

    if let Some(run) = latest_run {
        match run.outcome {
            RunOutcome::Failed | RunOutcome::Missing => {
                let full_reason = run.failure_reason.clone().or_else(|| {
                    (run.outcome == RunOutcome::Missing).then(|| "Session not found.".to_owned())
                });
                return TriggerStateView {
                    dot: TriggerDot::Danger,
                    text: "Failed".to_owned(),
                    secondary: next_run.map(|ts| format_next_run(ts, now_secs, tz)),
                    bucket: TriggerSortBucket::Failed,
                    full_reason,
                    recovery: None,
                };
            }
            RunOutcome::Refused => {
                let full_reason = run.reason.map(|r| denial_reason_text(r).to_owned());
                return TriggerStateView {
                    dot: TriggerDot::Danger,
                    text: "Refused".to_owned(),
                    secondary: next_run.map(|ts| format_next_run(ts, now_secs, tz)),
                    bucket: TriggerSortBucket::Failed,
                    full_reason,
                    recovery: None,
                };
            }
            _ => {}
        }
    }

    let text = next_run.map_or_else(
        || "Active".to_owned(),
        |ts| format_next_run(ts, now_secs, tz),
    );
    TriggerStateView {
        dot: TriggerDot::Success,
        text,
        secondary: None,
        bucket: TriggerSortBucket::Active,
        full_reason: None,
        recovery: None,
    }
}

pub(crate) fn is_usage_limit_pause(reason: &str) -> bool {
    let lower = reason.to_ascii_lowercase();
    lower.contains("usage limit") || lower.contains("usage_limit")
}

fn paused_state_view(
    reason: &str,
    usage_wait: Option<&UsageWait>,
    last_error: Option<&PrWatchError>,
    tz: Tz,
) -> TriggerStateView {
    if reason == "manual" {
        return TriggerStateView {
            dot: TriggerDot::Muted,
            text: "Paused".to_owned(),
            secondary: None,
            bucket: TriggerSortBucket::Paused,
            full_reason: None,
            recovery: None,
        };
    }
    if is_usage_limit_pause(reason) {
        let text = match usage_wait {
            Some(UsageWait::Reset {
                resets_at_epoch_seconds: Some(ts),
                ..
            }) => {
                let secs = i64::try_from(*ts).unwrap_or(i64::MAX);
                format!("Usage limit · {}", format_hh_mm(secs, tz))
            }
            _ => "Usage limit".to_owned(),
        };
        return TriggerStateView {
            dot: TriggerDot::Warning,
            text,
            secondary: None,
            bucket: TriggerSortBucket::Paused,
            full_reason: Some(reason.to_owned()),
            recovery: Some("Wait for the usage limit to reset, or resume manually."),
        };
    }
    if let Some(err) = last_error {
        let (short, recovery) = pr_watch_error_copy(err);
        return TriggerStateView {
            dot: TriggerDot::Danger,
            text: short.to_owned(),
            secondary: None,
            bucket: TriggerSortBucket::Failed,
            full_reason: Some(err.message.clone()),
            recovery: Some(recovery),
        };
    }
    TriggerStateView {
        dot: TriggerDot::Danger,
        text: short_pause_reason(reason),
        secondary: None,
        bucket: TriggerSortBucket::Failed,
        full_reason: Some(reason.to_owned()),
        recovery: None,
    }
}

fn short_pause_reason(reason: &str) -> String {
    let first = reason.lines().next().unwrap_or(reason).trim();
    if first.chars().count() <= 28 {
        first.to_owned()
    } else {
        let mut s: String = first.chars().take(27).collect();
        s.push('…');
        s
    }
}

/// Formats one [`HeartbeatRun`] for the details history list (§18.4).
pub(crate) fn format_run(
    run: &HeartbeatRun,
    client_tz: &str,
    session_id: Option<String>,
) -> RunView {
    let tz = parse_tz(None, client_tz);
    let time_text = format_month_day_time(run.scheduled_at, tz);
    let (label, tone, mut reason) = if let Some(cancelled) = &run.cancelled_reason {
        ("Cancelled", RunTone::Muted, Some(cancelled.clone()))
    } else {
        match run.outcome {
            RunOutcome::Pending => ("Running", RunTone::Normal, None),
            RunOutcome::Submitted => ("Done", RunTone::Normal, None),
            RunOutcome::SkippedBusy => (
                "Skipped",
                RunTone::Muted,
                Some("The Session was busy.".to_owned()),
            ),
            RunOutcome::Missed => (
                "Missed",
                RunTone::Muted,
                Some("The Daemon was off.".to_owned()),
            ),
            RunOutcome::Archived => (
                "Skipped",
                RunTone::Muted,
                Some("The Session was archived.".to_owned()),
            ),
            RunOutcome::Missing => (
                "Failed",
                RunTone::Danger,
                Some("Session not found.".to_owned()),
            ),
            RunOutcome::Refused => (
                "Refused",
                RunTone::Danger,
                run.reason.map(short_denial_reason),
            ),
            RunOutcome::Failed => ("Failed", RunTone::Danger, run.failure_reason.clone()),
        }
    };
    if let Some(schedule) = &run.schedule
        && !schedule.archive.trim().is_empty()
        && schedule.archive != "archived"
    {
        let kept = format!("Workspace kept: {}", schedule.archive);
        reason = Some(reason.map_or_else(|| kept.clone(), |why| format!("{why} {kept}")));
    }
    let resolved_session = run
        .schedule
        .as_ref()
        .and_then(|s| s.session_id.clone())
        .or(session_id);
    RunView {
        time_text,
        label,
        tone,
        reason,
        session_id: resolved_session,
    }
}

fn short_denial_reason(reason: DenialReason) -> String {
    match reason {
        DenialReason::InteractivePermissionRequired => {
            "A permission request was denied.".to_owned()
        }
        DenialReason::ModeUnavailable => "The required Harness mode was unavailable.".to_owned(),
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

/// Makes a prompt safe to approve: hidden characters show as escapes and padding cannot move
/// text out of view (§18.5 / §4.13).
pub(crate) fn visible_prompt(prompt: &str) -> String {
    zaino_protocol::permission_text(prompt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zaino_protocol::{HeartbeatCreate, PrWatchCreate, ScheduleCreate};

    fn sample_hb(trigger: TimeTrigger, tz: Option<&str>) -> Heartbeat {
        Heartbeat {
            id: "1".into(),
            config: HeartbeatCreate {
                timezone: tz.map(str::to_owned),
                mode: None,
                session_id: "sess-1".into(),
                prompt: "Check CI".into(),
                trigger,
                max_runs: 10,
            },
            next_run: Some(1_800_000_000),
            runs: 0,
            pause_reason: None,
            usage_wait: None,
            created_by: None,
            title: None,
            pr_state: None,
            last_error: None,
            last_run: None,
        }
    }

    #[test]
    fn trigger_time_table_rows_match_spec_18_3() {
        let (text, mono) = format_trigger_time(
            &TimeTrigger::Cron("*/15 * * * *".into()),
            Some("Europe/Berlin"),
            "Europe/Berlin",
            None,
        );
        assert_eq!(text, "every 15 min");
        assert!(!mono);

        let (text, mono) = format_trigger_time(
            &TimeTrigger::Cron("0 */2 * * *".into()),
            Some("Europe/Berlin"),
            "Europe/Berlin",
            None,
        );
        assert_eq!(text, "every 2 hours");
        assert!(!mono);

        let (text, mono) = format_trigger_time(
            &TimeTrigger::Cron("0 2 * * *".into()),
            Some("Europe/Berlin"),
            "Europe/Berlin",
            None,
        );
        assert_eq!(text, "daily 02:00");
        assert!(!mono);

        let (text, mono) = format_trigger_time(
            &TimeTrigger::Cron("0 2 * * 1-5".into()),
            Some("Europe/Berlin"),
            "Europe/Berlin",
            None,
        );
        assert_eq!(text, "weekdays 02:00");
        assert!(!mono);

        let (text, mono) = format_trigger_time(
            &TimeTrigger::Cron("0 2 * * 1".into()),
            Some("Europe/Berlin"),
            "Europe/Berlin",
            None,
        );
        assert_eq!(text, "Mon 02:00");
        assert!(!mono);

        let (text, mono) = format_trigger_time(
            &TimeTrigger::Cron("5 4 * 1 *".into()),
            Some("Europe/Berlin"),
            "Europe/Berlin",
            None,
        );
        assert_eq!(text, "5 4 * 1 *");
        assert!(mono);

        // One-shot in UTC: 1_800_000_000 is 2027-01-15 08:00 UTC.
        let (text, mono) =
            format_trigger_time(&TimeTrigger::At(1_800_000_000), Some("UTC"), "UTC", None);
        assert_eq!(text, "once, Jan 15, 08:00");
        assert!(!mono);

        // Usage limit reset.
        let (text, mono) = format_trigger_time(
            &TimeTrigger::OnUsageLimitReset,
            None,
            "UTC",
            Some("Alpha Harness"),
        );
        assert_eq!(text, "when Alpha Harness resets");
        assert!(!mono);

        // Different zone appends short city name.
        let (text, _) = format_trigger_time(
            &TimeTrigger::Cron("0 2 * * *".into()),
            Some("Asia/Tokyo"),
            "Europe/Berlin",
            None,
        );
        assert_eq!(text, "daily 02:00 Tokyo");

        assert_eq!(pr_watch_time_text(), "follows reviews and checks");
    }

    #[test]
    fn state_table_rows_match_spec_18_4() {
        let now = 1_800_000_000 - 360; // 6 min before next_run

        // Active (in 6 min)
        let hb = sample_hb(TimeTrigger::Cron("*/15 * * * *".into()), Some("UTC"));
        let st = heartbeat_state(&hb, None, now, "UTC");
        assert_eq!(st.dot, TriggerDot::Success);
        assert_eq!(st.text, "in 6 min");
        assert_eq!(st.bucket, TriggerSortBucket::Active);

        // Active (> 1 day away -> Jan 15)
        let st = heartbeat_state(&hb, None, 1_800_000_000 - 200_000, "UTC");
        assert_eq!(st.dot, TriggerDot::Success);
        assert_eq!(st.text, "Jan 15");

        // Running
        let pending = HeartbeatRun {
            scheduled_at: now,
            outcome: RunOutcome::Pending,
            schedule: None,
            reason: None,
            cancelled_reason: None,
            failure_reason: None,
        };
        let st = heartbeat_state(&hb, Some(&pending), now, "UTC");
        assert_eq!(st.dot, TriggerDot::SuccessPulse);
        assert_eq!(st.text, "Running");

        // Waits for a reset, time known
        let mut waiting = hb.clone();
        waiting.next_run = None;
        waiting.usage_wait = Some(UsageWait::Reset {
            harness: "alpha".into(),
            resets_at_epoch_seconds: Some(1_800_023_400), // 14:30 UTC
        });
        let st = heartbeat_state(&waiting, None, now, "UTC");
        assert_eq!(st.dot, TriggerDot::Muted);
        assert_eq!(st.text, "resets 14:30");

        // Waits for a reset, time unknown
        waiting.usage_wait = Some(UsageWait::Reset {
            harness: "alpha".into(),
            resets_at_epoch_seconds: None,
        });
        let st = heartbeat_state(&waiting, None, now, "UTC");
        assert_eq!(st.dot, TriggerDot::Muted);
        assert_eq!(st.text, "waits for reset");

        // Paused by the user
        let mut paused = hb.clone();
        paused.pause_reason = Some("manual".into());
        let st = heartbeat_state(&paused, None, now, "UTC");
        assert_eq!(st.dot, TriggerDot::Muted);
        assert_eq!(st.text, "Paused");
        assert_eq!(st.bucket, TriggerSortBucket::Paused);

        // Paused by a Usage limit (with time and without)
        paused.pause_reason = Some("usage limit reached".into());
        paused.usage_wait = Some(UsageWait::Reset {
            harness: "alpha".into(),
            resets_at_epoch_seconds: Some(1_800_023_400),
        });
        let st = heartbeat_state(&paused, None, now, "UTC");
        assert_eq!(st.dot, TriggerDot::Warning);
        assert_eq!(st.text, "Usage limit · 14:30");

        paused.usage_wait = None;
        let st = heartbeat_state(&paused, None, now, "UTC");
        assert_eq!(st.dot, TriggerDot::Warning);
        assert_eq!(st.text, "Usage limit");
    }

    #[test]
    fn state_table_error_and_complete_rows_match_spec_18_4() {
        let now = 1_800_000_000 - 360;
        let hb = sample_hb(TimeTrigger::Cron("*/15 * * * *".into()), Some("UTC"));

        // Paused by PR Watch error
        let watch = PrWatch {
            id: "w1".into(),
            config: PrWatchCreate {
                mode: None,
                session_id: "sess-1".into(),
                repo: "veqzo/zaino".into(),
                number: 535,
                max_runs: 10,
            },
            next_run: None,
            runs: 0,
            pause_reason: Some("gh auth failed".into()),
            usage_wait: None,
            created_by: None,
            title: Some("Triggers UI".into()),
            pr_state: Some(PrState::Open),
            last_error: Some(PrWatchError {
                kind: PrWatchErrorKind::AuthRequired,
                message: "gh auth status failed".into(),
                at: Some(now),
            }),
            last_run: None,
        };
        let st = pr_watch_state(&watch, None, now, "UTC");
        assert_eq!(st.dot, TriggerDot::Danger);
        assert_eq!(st.text, "gh not signed in");
        assert_eq!(st.bucket, TriggerSortBucket::Failed);
        assert!(st.recovery.is_some());

        // Last run failed / refused, still active
        let failed = HeartbeatRun {
            scheduled_at: now,
            outcome: RunOutcome::Failed,
            schedule: None,
            reason: None,
            cancelled_reason: None,
            failure_reason: Some("boom".into()),
        };
        let st = heartbeat_state(&hb, Some(&failed), now, "UTC");
        assert_eq!(st.dot, TriggerDot::Danger);
        assert_eq!(st.text, "Failed");
        assert_eq!(st.secondary.as_deref(), Some("in 6 min"));

        let refused = HeartbeatRun {
            scheduled_at: now,
            outcome: RunOutcome::Refused,
            schedule: None,
            reason: Some(DenialReason::InteractivePermissionRequired),
            cancelled_reason: None,
            failure_reason: None,
        };
        let st = heartbeat_state(&hb, Some(&refused), now, "UTC");
        assert_eq!(st.dot, TriggerDot::Danger);
        assert_eq!(st.text, "Refused");
        assert_eq!(st.secondary.as_deref(), Some("in 6 min"));

        // Complete: Done / Merged / Closed
        let mut done = hb.clone();
        done.runs = 10;
        done.next_run = None;
        let st = heartbeat_state(&done, None, now, "UTC");
        assert_eq!(st.dot, TriggerDot::None);
        assert_eq!(st.text, "Done");
        assert_eq!(st.bucket, TriggerSortBucket::Complete);

        let mut merged = watch.clone();
        merged.pause_reason = None;
        merged.last_error = None;
        merged.pr_state = Some(PrState::Merged);
        assert_eq!(pr_watch_state(&merged, None, now, "UTC").text, "Merged");

        merged.pr_state = Some(PrState::Closed);
        assert_eq!(pr_watch_state(&merged, None, now, "UTC").text, "Closed");

        // Schedule max_runs complete check.
        let sched = Schedule {
            id: "s1".into(),
            config: ScheduleCreate {
                timezone: Some("UTC".into()),
                mode: None,
                workspace_id: "ws-1".into(),
                role: "reviewer".into(),
                prompt: "Audit".into(),
                trigger: TimeTrigger::At(1_800_000_000),
                auto_archive: true,
                max_runs: Some(1),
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
        assert_eq!(schedule_state(&sched, None, now, "UTC").text, "Done");
    }

    #[test]
    fn formats_run_outcomes_and_escapes_hidden_chars() {
        let run = HeartbeatRun {
            scheduled_at: 1_800_000_000,
            outcome: RunOutcome::SkippedBusy,
            schedule: None,
            reason: None,
            cancelled_reason: None,
            failure_reason: None,
        };
        let view = format_run(&run, "UTC", Some("sess-1".into()));
        assert_eq!(view.label, "Skipped");
        assert_eq!(view.tone, RunTone::Muted);
        assert_eq!(view.reason.as_deref(), Some("The Session was busy."));
        assert_eq!(view.session_id.as_deref(), Some("sess-1"));

        assert_eq!(visible_prompt("hi\u{202E}there"), "hi\\u{202e}there");
        assert_eq!(visible_prompt("line1\nline2"), "line1\nline2");
    }

    #[test]
    fn request_time_title_matches_spec_18_5() {
        assert_eq!(
            format_request_time(
                &TimeTrigger::Cron("0 2 * * *".into()),
                Some("Europe/Berlin"),
                "UTC"
            ),
            "Daily at 02:00 (Europe/Berlin)"
        );
        assert_eq!(
            format_request_time(
                &TimeTrigger::Cron("0 2 * * 1-5".into()),
                Some("Europe/Berlin"),
                "UTC"
            ),
            "Weekdays at 02:00 (Europe/Berlin)"
        );
        assert_eq!(
            format_request_time(
                &TimeTrigger::Cron("0 2 * * 1".into()),
                Some("Europe/Berlin"),
                "UTC"
            ),
            "Mon at 02:00 (Europe/Berlin)"
        );
    }

    #[test]
    fn resolves_harness_display_name_for_usage_wait() {
        let first = zaino_protocol::HarnessKind::ALL[0];
        let wait = UsageWait::Reset {
            harness: first.as_str().into(),
            resets_at_epoch_seconds: None,
        };
        assert_eq!(
            usage_wait_harness_name(Some(&wait)).as_deref(),
            Some(first.display_name())
        );
        assert_eq!(usage_wait_harness_name(None), None);
    }

    #[test]
    fn a_trigger_the_daemon_finished_is_complete_and_not_failed() {
        for (reason, pr_state, text) in [
            ("one-shot elapsed", None, "Done"),
            ("run cap reached", None, "Done"),
            ("PR merged", Some(PrState::Merged), "Merged"),
            ("PR closed", Some(PrState::Closed), "Closed"),
        ] {
            let mut item = sample_hb(TimeTrigger::At(1_800_000_000), None);
            item.next_run = None;
            item.pause_reason = Some(reason.into());
            item.pr_state = pr_state;
            let state = compute_state_view(
                None,
                item.pause_reason.as_deref(),
                None,
                item.pr_state,
                None,
                false,
                None,
                1_800_000_000,
                Tz::UTC,
            );
            assert_eq!(
                (state.text.as_str(), state.bucket, state.dot),
                (text, TriggerSortBucket::Complete, TriggerDot::None),
                "{reason}"
            );
        }
    }

    #[test]
    fn a_request_time_names_the_zone_it_is_shown_in() {
        // 2027-01-15 08:00 UTC.
        let once = TimeTrigger::At(1_800_000_000);
        assert_eq!(
            format_request_time(&once, Some("Asia/Tokyo"), "UTC"),
            "Once, Jan 15, 17:00 (Asia/Tokyo)"
        );
        assert_eq!(
            format_request_time(&once, None, "Europe/Berlin"),
            "Once, Jan 15, 09:00 (Europe/Berlin)"
        );
        assert_eq!(
            format_request_time(
                &TimeTrigger::Cron("0 2 * * *".into()),
                None,
                "Europe/Berlin"
            ),
            "Daily at 02:00 (Daemon local time)"
        );
    }

    #[test]
    fn a_request_prompt_cannot_push_text_out_of_view() {
        let padded = format!("ls{}rm{}-rf", "\n".repeat(200), " ".repeat(200));
        assert_eq!(visible_prompt(&padded), "ls\n\\n{199}\nrm\\x20{200}-rf");
    }

    #[test]
    fn a_kept_workspace_does_not_replace_the_failure_reason() {
        let mut run = HeartbeatRun {
            scheduled_at: 1_800_000_000,
            outcome: RunOutcome::Failed,
            schedule: Some(zaino_protocol::ScheduleResult {
                workspace_id: "ws-1".into(),
                session_id: None,
                archive: "uncommitted changes".into(),
            }),
            reason: None,
            cancelled_reason: None,
            failure_reason: Some("The setup script needs approval.".into()),
        };
        assert_eq!(
            format_run(&run, "UTC", None).reason.as_deref(),
            Some("The setup script needs approval. Workspace kept: uncommitted changes")
        );
        run.failure_reason = None;
        run.outcome = RunOutcome::Submitted;
        assert_eq!(
            format_run(&run, "UTC", None).reason.as_deref(),
            Some("Workspace kept: uncommitted changes")
        );
    }
}
