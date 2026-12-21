use serde_json::Value;

use crate::usage::{CommandUsageReader, LimitSignal, UsageWindow, reset_timestamp};

pub(super) const READER: CommandUsageReader = CommandUsageReader {
    program: "agy",
    args: &["-p", "/usage", "--output-format", "json"],
    parse,
};

fn parse(body: &Value) -> Vec<UsageWindow> {
    let command = &body["command"];
    if body["status"] != "SUCCESS" || command["name"] != "usage" {
        return Vec::new();
    }
    let Some(groups) = command["data"]["groups"].as_array() else {
        return Vec::new();
    };
    groups
        .iter()
        .filter_map(|group| Some((group["name"].as_str()?, group["buckets"].as_array()?)))
        .flat_map(|(group, buckets)| {
            buckets
                .iter()
                .filter_map(move |bucket| window(group, bucket))
        })
        .collect()
}

fn window(group: &str, bucket: &Value) -> Option<UsageWindow> {
    let id = bucket["id"].as_str().filter(|id| !id.is_empty())?;
    // Enterprise reports individual models without a time window. For timed
    // buckets the native name describes remaining quota, but we display usage.
    let (label, duration_seconds) = match bucket.get("window") {
        None => (bucket["name"].as_str()?.trim(), None),
        Some(value) => {
            let period = value.as_str()?.trim();
            match period.to_ascii_lowercase().as_str() {
                "5h" => ("5h", Some(5 * 3600)),
                "weekly" => ("Week", Some(7 * 86400)),
                _ => (period, None),
            }
        }
    };
    if label.is_empty() {
        return None;
    }
    let disabled = bucket["disabled"].as_bool().unwrap_or(false);
    let (used_percent, reset) = if disabled {
        (None, None)
    } else {
        let remaining = bucket["remaining_fraction"]
            .as_f64()
            .filter(|pct| (0.0..=1.0).contains(pct))?;
        (
            Some((1.0 - remaining) * 100.0),
            reset_timestamp(&bucket["reset_time"]),
        )
    };
    Some(UsageWindow {
        id: id.into(),
        label: format!("{group} · {label} used"),
        duration_seconds,
        used_percent,
        resets_at_epoch_seconds: reset,
    })
}

pub(super) fn limit_signal(code: i64, _: &Value) -> Option<LimitSignal> {
    (code == 429).then_some(LimitSignal {
        window: None,
        resets_at_epoch_seconds: None,
    })
}
