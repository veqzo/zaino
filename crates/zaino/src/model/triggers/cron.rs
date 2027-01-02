//! Date/time parsing, repeat rules, and 5-field cron next-occurrence calculation (`DESIGN.md` §18.7).

use chrono::{Datelike as _, NaiveDateTime, TimeZone as _, Timelike as _, Utc};
use chrono_tz::Tz;

/// Structured Repeat selection for the trigger dialog (§18.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RepeatKind {
    EveryMinutes,
    EveryHours,
    Daily,
    Weekdays,
    Weekly,
    Cron,
}

impl RepeatKind {
    pub(crate) const ALL: [Self; 6] = [
        Self::EveryMinutes,
        Self::EveryHours,
        Self::Daily,
        Self::Weekdays,
        Self::Weekly,
        Self::Cron,
    ];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::EveryMinutes => "Every N minutes",
            Self::EveryHours => "Every N hours",
            Self::Daily => "Daily",
            Self::Weekdays => "Weekdays",
            Self::Weekly => "Weekly",
            Self::Cron => "Cron…",
        }
    }

    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::EveryMinutes => "every_minutes",
            Self::EveryHours => "every_hours",
            Self::Daily => "daily",
            Self::Weekdays => "weekdays",
            Self::Weekly => "weekly",
            Self::Cron => "cron",
        }
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.key() == key)
    }
}

/// Weekday names indexed by cron day-of-week (`0` = Sunday .. `6` = Saturday).
pub(crate) const WEEKDAYS: [(u8, &str); 7] = [
    (0, "Sunday"),
    (1, "Monday"),
    (2, "Tuesday"),
    (3, "Wednesday"),
    (4, "Thursday"),
    (5, "Friday"),
    (6, "Saturday"),
];

/// Builds a 5-field cron string for a structured Repeat choice.
pub(crate) fn build_repeat_cron(
    kind: RepeatKind,
    interval: &str,
    time: &str,
    weekday: u8,
    raw_cron: &str,
) -> Option<String> {
    match kind {
        RepeatKind::EveryMinutes => {
            let n = interval.trim().parse::<u32>().ok()?;
            (1..=59).contains(&n).then(|| format!("*/{n} * * * *"))
        }
        RepeatKind::EveryHours => {
            let n = interval.trim().parse::<u32>().ok()?;
            (1..=23).contains(&n).then(|| format!("0 */{n} * * *"))
        }
        RepeatKind::Daily => {
            let (h, m) = parse_hh_mm(time)?;
            Some(format!("{m} {h} * * *"))
        }
        RepeatKind::Weekdays => {
            let (h, m) = parse_hh_mm(time)?;
            Some(format!("{m} {h} * * 1-5"))
        }
        RepeatKind::Weekly => {
            let (h, m) = parse_hh_mm(time)?;
            let d = weekday % 7;
            Some(format!("{m} {h} * * {d}"))
        }
        RepeatKind::Cron => {
            let expr = raw_cron.trim();
            (expr.split_whitespace().count() == 5).then(|| expr.to_owned())
        }
    }
}

/// Infers structured Repeat fields from an existing 5-field cron expression.
pub(crate) fn infer_repeat_from_cron(expr: &str) -> (RepeatKind, String, String, u8) {
    let parts: Vec<&str> = expr.split_whitespace().collect();
    if parts.len() != 5 {
        return (RepeatKind::Cron, "15".into(), "09:00".into(), 1);
    }
    let (min, hour, dom, mon, dow) = (parts[0], parts[1], parts[2], parts[3], parts[4]);
    if dom == "*" && mon == "*" && dow == "*" {
        if let Some(n) = min.strip_prefix("*/").and_then(|s| s.parse::<u32>().ok())
            && hour == "*"
            && (1..=59).contains(&n)
        {
            return (RepeatKind::EveryMinutes, n.to_string(), "09:00".into(), 1);
        }
        if let Some(n) = hour.strip_prefix("*/").and_then(|s| s.parse::<u32>().ok())
            && min == "0"
            && (1..=23).contains(&n)
        {
            return (RepeatKind::EveryHours, n.to_string(), "09:00".into(), 1);
        }
        if let (Ok(m), Ok(h)) = (min.parse::<u32>(), hour.parse::<u32>())
            && m < 60
            && h < 24
        {
            return (RepeatKind::Daily, "15".into(), format!("{h:02}:{m:02}"), 1);
        }
    }
    if dom == "*"
        && mon == "*"
        && dow == "1-5"
        && let (Ok(m), Ok(h)) = (min.parse::<u32>(), hour.parse::<u32>())
        && m < 60
        && h < 24
    {
        return (
            RepeatKind::Weekdays,
            "15".into(),
            format!("{h:02}:{m:02}"),
            1,
        );
    }
    if dom == "*"
        && mon == "*"
        && let (Ok(m), Ok(h), Ok(d)) = (min.parse::<u32>(), hour.parse::<u32>(), dow.parse::<u8>())
        && m < 60
        && h < 24
        && d <= 7
    {
        return (
            RepeatKind::Weekly,
            "15".into(),
            format!("{h:02}:{m:02}"),
            d % 7,
        );
    }
    (RepeatKind::Cron, "15".into(), "09:00".into(), 1)
}

fn parse_hh_mm(raw: &str) -> Option<(u32, u32)> {
    let (h_str, m_str) = raw.trim().split_once(':')?;
    let h = h_str.trim().parse::<u32>().ok()?;
    let m = m_str.trim().parse::<u32>().ok()?;
    (h < 24 && m < 60).then_some((h, m))
}

/// Parses `YYYY-MM-DD HH:MM` (or `YYYY-MM-DDTHH:MM`) in `tz` into Unix epoch seconds.
pub(crate) fn parse_local_datetime(raw: &str, tz: Tz) -> Option<i64> {
    let trimmed = raw.trim();
    let naive = NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%d %H:%M")
        .or_else(|_| NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M"))
        .ok()?;
    tz.from_local_datetime(&naive)
        .earliest()
        .or_else(|| tz.from_local_datetime(&naive).latest())
        .map(|dt| dt.timestamp())
}

/// Formats Unix epoch seconds as `YYYY-MM-DD HH:MM` in `tz`.
pub(crate) fn format_local_datetime(secs: i64, tz: Tz) -> String {
    let Some(dt) = Utc.timestamp_opt(secs, 0).single() else {
        return String::new();
    };
    dt.with_timezone(&tz).format("%Y-%m-%d %H:%M").to_string()
}

/// Finds the next Unix epoch second strictly after `now_secs` matching a 5-field cron expression.
pub(crate) fn next_cron_occurrence(expr: &str, tz: Tz, now_secs: i64) -> Option<i64> {
    let parts: Vec<&str> = expr.split_whitespace().collect();
    if parts.len() != 5 {
        return None;
    }
    let minutes = parse_field(parts[0], 0, 59, false)?;
    let hours = parse_field(parts[1], 0, 23, false)?;
    let month_days = parse_field(parts[2], 1, 31, false)?;
    let months = parse_field(parts[3], 1, 12, false)?;
    let week_days = parse_field(parts[4], 0, 7, true)?;
    let month_day_any = parts[2] == "*";
    let week_day_any = parts[4] == "*";

    // Start at the next whole minute strictly after `now_secs`.
    let start_secs = now_secs - now_secs.rem_euclid(60) + 60;
    let mut dt = Utc
        .timestamp_opt(start_secs, 0)
        .single()?
        .with_timezone(&tz);
    let end_year = dt.year() + 4;

    while dt.year() <= end_year {
        if !months.contains(dt.month()) {
            let (ny, nm) = if dt.month() == 12 {
                (dt.year() + 1, 1)
            } else {
                (dt.year(), dt.month() + 1)
            };
            dt = tz.with_ymd_and_hms(ny, nm, 1, 0, 0, 0).earliest()?;
            continue;
        }
        let month_day_match = month_days.contains(dt.day());
        let week_day_match = week_days.contains(dt.weekday().num_days_from_sunday());
        let day_ok = match (month_day_any, week_day_any) {
            (true, true) => true,
            (true, false) => week_day_match,
            (false, true) => month_day_match,
            (false, false) => month_day_match || week_day_match,
        };
        if !day_ok {
            dt = (dt + chrono::Duration::days(1))
                .date_naive()
                .and_hms_opt(0, 0, 0)
                .and_then(|n| tz.from_local_datetime(&n).earliest())?;
            continue;
        }
        if !hours.contains(dt.hour()) {
            let next_hour = dt.hour() + 1;
            if next_hour < 24 {
                dt = dt
                    .date_naive()
                    .and_hms_opt(next_hour, 0, 0)
                    .and_then(|n| tz.from_local_datetime(&n).earliest())
                    .unwrap_or_else(|| dt + chrono::Duration::hours(1));
            } else {
                dt = (dt + chrono::Duration::days(1))
                    .date_naive()
                    .and_hms_opt(0, 0, 0)
                    .and_then(|n| tz.from_local_datetime(&n).earliest())?;
            }
            continue;
        }
        if !minutes.contains(dt.minute()) {
            dt += chrono::Duration::minutes(1);
            continue;
        }
        return Some(dt.timestamp());
    }
    None
}

struct CronSet(u64);

impl CronSet {
    fn contains(&self, val: u32) -> bool {
        val < 64 && (self.0 & (1u64 << val)) != 0
    }
}

fn parse_field(raw: &str, min: u32, max: u32, is_dow: bool) -> Option<CronSet> {
    let mut bits = 0u64;
    for part in raw.split(',') {
        let (range_part, step) = match part.split_once('/') {
            Some((r, s)) => {
                let step = s.parse::<u32>().ok()?;
                if step == 0 {
                    return None;
                }
                (r, step)
            }
            None => (part, 1),
        };
        let (lo, hi) = if range_part == "*" {
            (min, max)
        } else if let Some((a, b)) = range_part.split_once('-') {
            (a.parse::<u32>().ok()?, b.parse::<u32>().ok()?)
        } else {
            let v = range_part.parse::<u32>().ok()?;
            (v, if step == 1 { v } else { max })
        };
        if lo < min || hi > max || lo > hi {
            return None;
        }
        let mut v = lo;
        while v <= hi {
            let mapped = if is_dow && v == 7 { 0 } else { v };
            bits |= 1u64 << mapped;
            v = v.saturating_add(step);
        }
    }
    (bits != 0).then_some(CronSet(bits))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_and_infers_structured_repeat_rules() {
        assert_eq!(
            build_repeat_cron(RepeatKind::EveryMinutes, "15", "09:00", 1, ""),
            Some("*/15 * * * *".into())
        );
        assert_eq!(
            build_repeat_cron(RepeatKind::EveryHours, "3", "09:00", 1, ""),
            Some("0 */3 * * *".into())
        );
        assert_eq!(
            build_repeat_cron(RepeatKind::Daily, "1", "02:30", 1, ""),
            Some("30 2 * * *".into())
        );
        assert_eq!(
            build_repeat_cron(RepeatKind::Weekdays, "1", "08:00", 1, ""),
            Some("0 8 * * 1-5".into())
        );
        assert_eq!(
            build_repeat_cron(RepeatKind::Weekly, "1", "09:15", 1, ""),
            Some("15 9 * * 1".into())
        );
        assert_eq!(
            infer_repeat_from_cron("*/15 * * * *"),
            (RepeatKind::EveryMinutes, "15".into(), "09:00".into(), 1)
        );
        assert_eq!(
            infer_repeat_from_cron("0 2 * * 1-5"),
            (RepeatKind::Weekdays, "15".into(), "02:00".into(), 1)
        );
    }

    #[test]
    fn parses_and_formats_local_datetime_in_timezone() {
        let berlin: Tz = "Europe/Berlin".parse().expect("tz");
        let ts = parse_local_datetime("2027-01-15 02:00", berlin).expect("parse");
        // Berlin is CET (+01:00) in January -> 01:00 UTC.
        assert_eq!(format_local_datetime(ts, Tz::UTC), "2027-01-15 01:00");
        assert_eq!(format_local_datetime(ts, berlin), "2027-01-15 02:00");
    }

    #[test]
    fn computes_next_cron_occurrence_in_timezone() {
        let berlin: Tz = "Europe/Berlin".parse().expect("tz");
        // 2027-01-14 23:30 UTC == 2027-01-15 00:30 CET
        let now = parse_local_datetime("2027-01-14 23:30", Tz::UTC).expect("now");
        let next = next_cron_occurrence("0 2 * * *", berlin, now).expect("next");
        assert_eq!(format_local_datetime(next, berlin), "2027-01-15 02:00");
    }
}
