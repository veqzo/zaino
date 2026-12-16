use serde_json::Value;

use crate::usage::{AccountReader, HttpUsageReader, LimitSignal, UsageWindow, reset_timestamp};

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

pub(super) const ACCOUNT_READER: AccountReader = AccountReader {
    program: "claude",
    args: &["auth", "status", "--json"],
    parse: parse_account,
};

fn parse_account(body: &Value) -> Option<String> {
    if body["loggedIn"].as_bool() != Some(true) {
        return None;
    }
    body["email"]
        .as_str()
        .map(str::trim)
        .filter(|email| !email.is_empty())
        .map(ToOwned::to_owned)
}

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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::Harness;

    #[test]
    fn claude_account_reader_parses_logged_in_email_and_agy_has_none() {
        assert!(Harness::Agy.account_reader().is_none());

        let reader = Harness::Claude
            .account_reader()
            .expect("claude should supply an account reader");
        assert_eq!(reader.program, "claude");
        assert_eq!(reader.args, ["auth", "status", "--json"]);

        assert_eq!(
            (reader.parse)(&json!({
                "loggedIn": true,
                "authMethod": "claude.ai",
                "email": "user@example.com",
            }))
            .as_deref(),
            Some("user@example.com")
        );
        assert_eq!(
            (reader.parse)(&json!({
                "loggedIn": false,
                "email": "user@example.com",
            })),
            None
        );
        assert_eq!(
            (reader.parse)(&json!({
                "loggedIn": true,
                "authMethod": "api_key",
            })),
            None
        );
        assert_eq!(
            (reader.parse)(&json!({
                "loggedIn": true,
                "email": "   ",
            })),
            None
        );
    }
}
