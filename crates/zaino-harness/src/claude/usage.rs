use serde_json::Value;

use crate::usage::{HttpUsageReader, LimitSignal, UsageWindow, reset_timestamp};

const WINDOWS: [(&str, &str, u32); 2] = [
    ("five_hour", "5-hour", 5 * 3600),
    ("seven_day", "Weekly", 7 * 86400),
];

pub(super) const READER: HttpUsageReader = HttpUsageReader {
    base_url: "https://api.anthropic.com",
    path: "api/oauth/usage",
    token_var: super::session::LOGIN_VAR,
    headers: &[("anthropic-beta", "oauth-2025-04-20")],
    interval_seconds: 300,
    default_thresholds: &[("five_hour", 80)],
    parse,
};

fn parse(body: &Value) -> Vec<UsageWindow> {
    WINDOWS
        .into_iter()
        .filter_map(|(id, label, duration)| {
            let value = &body[id];
            let used = value["utilization"]
                .as_f64()
                .filter(|pct| (0.0..=100.0).contains(pct))?;
            Some(UsageWindow {
                id: id.into(),
                label: label.into(),
                duration_seconds: Some(duration),
                used_percent: Some(used),
                resets_at_epoch_seconds: reset_timestamp(&value["resets_at"]),
            })
        })
        .collect()
}

pub(super) fn limit_signal(_: i64, data: &Value) -> Option<LimitSignal> {
    if data["errorKind"] != "rate_limit" {
        return None;
    }
    let limit = &data["rateLimit"];
    let reset = limit["resetsAt"].as_u64().filter(|n| *n > 0);
    let window = WINDOWS
        .into_iter()
        .find(|(id, _, _)| limit["rateLimitType"] == *id)
        .map(|(id, label, duration)| UsageWindow {
            id: id.into(),
            label: label.into(),
            duration_seconds: Some(duration),
            used_percent: Some(100.0),
            resets_at_epoch_seconds: reset,
        });
    Some(LimitSignal {
        window,
        resets_at_epoch_seconds: reset,
    })
}
