use serde_json::Value;

use crate::usage::{CommandUsageReader, UsageWindow, reset_timestamp};

pub(super) const READER: CommandUsageReader = CommandUsageReader {
    program: "agy",
    args: &["-p", "/usage", "--output-format", "json"],
    refusal_limit: 2,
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
            // agy 1.6.4 can report 1.0077 remaining.
            .filter(|pct| (0.0..=1.01).contains(pct))?
            .min(1.0);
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

#[cfg(test)]
mod tests {
    #[test]
    fn usage_reset_tolerates_small_surplus_only() {
        for (fraction, expected) in [(-0.01, None), (1.1, None), (2.0, None), (1.0077, Some(0.0))] {
            let bucket = serde_json::json!({"id":"a","window":"5h","remaining_fraction":fraction});
            let used = super::window("models", &bucket).and_then(|window| window.used_percent);
            assert_eq!(used, expected);
        }
    }
}
