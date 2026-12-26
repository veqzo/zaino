use std::collections::HashSet;

use serde_json::Value;

use crate::usage::{
    AccountReader, HttpUsageReader, LimitSignal, UsageWindow, reset_timestamp, unix_epoch_ms,
};

const WINDOWS: [(&str, &str, u32); 2] = [
    ("five_hour", "5-hour", 5 * 3600),
    ("seven_day", "Weekly", 7 * 86400),
];

const WEEKLY_SECONDS: u32 = 7 * 86400;

pub(super) const READER: HttpUsageReader = HttpUsageReader {
    base_url: "https://api.anthropic.com",
    path: "api/oauth/usage",
    token_var: super::session::LOGIN_VAR,
    headers: &[("anthropic-beta", "oauth-2025-04-20")],
    interval_seconds: 300,
    default_thresholds: &[("five_hour", 80)],
    refusal_limit: 2,
    parse,
};

pub(super) const ACCOUNT_READER: AccountReader = AccountReader {
    base_url: READER.base_url,
    path: "api/oauth/profile",
    token_var: READER.token_var,
    headers: READER.headers,
    parse: parse_account,
};

fn parse_account(body: &Value) -> Option<String> {
    body["account"]["email"]
        .as_str()
        .map(str::trim)
        .filter(|email| !email.is_empty())
        .map(ToOwned::to_owned)
}

fn parse(body: &Value) -> Vec<UsageWindow> {
    let mut windows: Vec<UsageWindow> = WINDOWS
        .into_iter()
        .filter_map(|(id, label, duration)| window_from_value(&body[id], id, label, Some(duration)))
        .collect();
    if let Some(object) = body.as_object() {
        for (id, value) in object {
            let Some(model) = id
                .strip_prefix("seven_day_")
                .filter(|model| !model.is_empty())
            else {
                continue;
            };
            let label = format!("Weekly \u{b7} {}", capitalize(model));
            if let Some(window) = window_from_value(value, id, &label, Some(WEEKLY_SECONDS)) {
                windows.push(window);
            }
        }
    }
    let mut taken: HashSet<String> = windows.iter().map(|window| window.id.clone()).collect();
    if let Some(limits) = body["limits"].as_array() {
        for entry in limits {
            if let Some(window) = scoped_window(entry, &mut taken) {
                windows.push(window);
            }
        }
    }
    windows
}

/// Keep a finite non-negative share and cap values above 100 at 100.
fn clamped_percent(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .filter(|pct| pct.is_finite() && *pct >= 0.0)
        .map(|pct| pct.min(100.0))
}

fn window_from_value(
    value: &Value,
    id: &str,
    label: &str,
    duration_seconds: Option<u32>,
) -> Option<UsageWindow> {
    Some(UsageWindow {
        id: id.into(),
        label: label.into(),
        duration_seconds,
        used_percent: Some(clamped_percent(&value["utilization"])?),
        resets_at_epoch_seconds: reset_timestamp(&value["resets_at"]),
    })
}

fn scoped_window(entry: &Value, taken: &mut HashSet<String>) -> Option<UsageWindow> {
    let kind = entry["kind"].as_str()?.trim();
    if kind.is_empty() {
        return None;
    }
    let model = &entry["scope"]["model"];
    let model_id = model["id"]
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let display_name = model["display_name"]
        .as_str()
        .map(str::trim)
        .filter(|name| !name.is_empty());
    let model_name = display_name.or(model_id)?.to_owned();
    let used = clamped_percent(&entry["percent"])?;
    let (label, duration_seconds) = match kind {
        "weekly" | "weekly_scoped" => (format!("Weekly \u{b7} {model_name}"), Some(WEEKLY_SECONDS)),
        _ => (model_name.clone(), None),
    };
    let id = scoped_window_id(kind, model_id, &model_name, taken);
    taken.insert(id.clone());
    Some(UsageWindow {
        id,
        label,
        duration_seconds,
        used_percent: Some(used),
        resets_at_epoch_seconds: reset_timestamp(&entry["resets_at"]),
    })
}

fn scoped_window_id(
    kind: &str,
    model_id: Option<&str>,
    model_name: &str,
    taken: &HashSet<String>,
) -> String {
    let suffix = model_id.map_or_else(|| normalize_name(model_name), ToOwned::to_owned);
    let base = format!("{kind}_model_{suffix}");
    let mut candidate = base.clone();
    let mut count = 2;
    while taken.contains(&candidate) {
        candidate = format!("{base}_{count}");
        count += 1;
    }
    candidate
}

fn normalize_name(name: &str) -> String {
    name.split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .join("_")
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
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
        observed_at_epoch_ms: unix_epoch_ms(),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::Harness;

    #[test]
    fn claude_account_reader_parses_profile_email_and_agy_has_none() {
        assert!(Harness::Agy.account_reader().is_none());

        let reader = Harness::Claude
            .account_reader()
            .expect("claude should supply an account reader");
        assert_eq!(reader.base_url, "https://api.anthropic.com");
        assert_eq!(reader.path, "api/oauth/profile");
        assert_eq!(reader.token_var, "CLAUDE_CODE_OAUTH_TOKEN");
        assert_eq!(reader.headers, &[("anthropic-beta", "oauth-2025-04-20")]);

        assert_eq!(
            (reader.parse)(&json!({
                "account": {
                    "email": "user@example.com",
                }
            }))
            .as_deref(),
            Some("user@example.com")
        );
        assert_eq!((reader.parse)(&json!({})), None);
        assert_eq!(
            (reader.parse)(&json!({
                "account": {
                    "email": "   ",
                }
            })),
            None
        );
    }

    #[test]
    fn claude_usage_clamps_high_percent_and_drops_invalid_windows() {
        assert_eq!(super::READER.default_thresholds, &[("five_hour", 80)]);

        let windows = super::parse(&json!({
            "five_hour": {"utilization": 105, "resets_at": "2030-01-02T03:04:05Z"},
            "seven_day": {"utilization": -1},
            "seven_day_opus": {"utilization": "not-a-number"},
            "limits": [
                {"kind": "weekly_scoped", "percent": 150, "scope": {"model": {"display_name": "Opus"}}},
                {"kind": "weekly_scoped", "percent": -5, "scope": {"model": {"display_name": "Broken"}}},
            ],
        }));

        assert_eq!(windows.len(), 2);
        let five_hour = windows
            .iter()
            .find(|window| window.id == "five_hour")
            .expect("five_hour window");
        assert_eq!(five_hour.used_percent, Some(100.0));
        assert_eq!(five_hour.duration_seconds, Some(5 * 3600));
        let scoped = windows
            .iter()
            .find(|window| window.label.contains("Opus"))
            .expect("scoped weekly window");
        assert_eq!(scoped.used_percent, Some(100.0));
        assert_eq!(scoped.duration_seconds, Some(7 * 86400));
    }

    #[test]
    fn claude_usage_parses_model_windows_and_per_entry_limits() {
        let windows = super::parse(&json!({
            "seven_day_opus": {
                "utilization": 42.0,
                "resets_at": "2030-01-02T03:04:05Z",
            },
            "limits": [
                {
                    "kind": "weekly_scoped",
                    "percent": 73.0,
                    "resets_at": "2030-01-02T03:04:05Z",
                    "scope": {"model": {"id": "opus-4", "display_name": "Opus 4"}},
                },
                {"kind": "weekly_scoped", "percent": 10.0, "scope": {"model": {}}},
                "not-an-object",
                {
                    "kind": "unknown_window",
                    "percent": 25.0,
                    "scope": {"model": {"id": "fable", "display_name": "Fable"}},
                },
            ],
        }));

        assert_eq!(windows.len(), 3);
        let legacy = windows
            .iter()
            .find(|window| window.id == "seven_day_opus")
            .expect("legacy opus window");
        assert_eq!(legacy.label, "Weekly \u{b7} Opus");
        assert_eq!(legacy.used_percent, Some(42.0));
        assert_eq!(legacy.duration_seconds, Some(7 * 86400));

        let weekly = windows
            .iter()
            .find(|window| window.label.contains("Opus 4"))
            .expect("scoped opus window");
        assert_eq!(weekly.used_percent, Some(73.0));
        assert_eq!(weekly.duration_seconds, Some(7 * 86400));

        let unknown = windows
            .iter()
            .find(|window| window.label == "Fable")
            .expect("unknown kind window");
        assert_eq!(unknown.used_percent, Some(25.0));
        assert_eq!(unknown.duration_seconds, None);
    }
}
