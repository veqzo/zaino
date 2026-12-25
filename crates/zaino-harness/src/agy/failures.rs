use serde_json::Value;

use crate::usage::unix_epoch_ms;
use crate::{LimitSignal, TurnFailure};

pub(super) fn limit_signal(code: i64, data: &Value) -> Option<LimitSignal> {
    match code {
        429 => Some(limit("")),
        -32603 => {
            let details = data["details"].as_str()?;
            let payload = details.strip_prefix("Cloud Code Assist API error (429): ")?;
            let parsed: Value = serde_json::from_str(payload).ok()?;
            let error = &parsed["error"];
            (error["code"] == 429 && error["status"] == "RESOURCE_EXHAUSTED")
                .then(|| limit(error["message"].as_str().unwrap_or_default()))
        }
        _ => None,
    }
}

pub(super) fn turn_failure(text: &str) -> Option<TurnFailure> {
    // Match a whole native warning chunk. Explanations quoting the warning are chat.
    let line = text.trim().strip_prefix("⚠ ")?;
    if line.contains(['\n', '\r']) {
        return None;
    }
    if line.starts_with("Individual quota reached.")
        || line.starts_with("You have exhausted your quota on this model.")
        || line.starts_with("You have exhausted your capacity on this model.")
        || (line.starts_with("agent executor error: ")
            && line.contains("Error 429,")
            && line.contains("Status: RESOURCE_EXHAUSTED"))
    {
        return Some(TurnFailure::Limited(limit(line)));
    }
    (line.starts_with("agent executor error: ")
        || line.starts_with("failed to construct executor: "))
    .then_some(TurnFailure::Executor)
}

fn limit(message: &str) -> LimitSignal {
    let observed_at_epoch_ms = unix_epoch_ms();
    LimitSignal {
        window: None,
        resets_at_epoch_seconds: reset_after(message).and_then(|seconds| {
            let now = observed_at_epoch_ms? / 1000;
            now.checked_add(seconds)
        }),
        observed_at_epoch_ms,
    }
}

fn reset_after(message: &str) -> Option<u64> {
    let (_, delay) = message
        .split_once("Resets in ")
        .or_else(|| message.split_once("Please retry in "))?;
    let delay = delay.split(".,").next()?.trim_end_matches('.');
    let duration = delay.parse::<jiff::SignedDuration>().ok()?;
    let seconds = duration
        .as_secs()
        .checked_add(i64::from(duration.subsec_nanos() > 0))?;
    u64::try_from(seconds).ok().filter(|n| *n > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_native_warnings_change_the_turn() {
        for text in [
            "I investigated:\n⚠ agent executor error: failed\nRoot cause is fixed.",
            "> ⚠ agent executor error: failed",
            "Individual quota reached. Resets in 2h.",
            "⚠ Your app got RESOURCE_EXHAUSTED; retry in 1m.",
        ] {
            assert!(turn_failure(text).is_none());
        }
        for text in [
            "⚠ failed to construct executor: plan model not specified",
            "⚠ agent executor error: disc quota exceeded, Status: INTERNAL",
        ] {
            assert!(matches!(turn_failure(text), Some(TurnFailure::Executor)));
        }
        assert!(matches!(
            turn_failure("⚠ You have exhausted your quota on this model."),
            Some(TurnFailure::Limited(LimitSignal {
                resets_at_epoch_seconds: None,
                ..
            }))
        ));
    }

    #[test]
    fn observed_reset_delays_round_up_to_seconds() {
        assert_eq!(reset_after("Resets in 2h30m0s."), Some(9000));
        assert_eq!(reset_after("Resets in 4 hours, 5 minutes."), Some(14700));
        assert_eq!(
            reset_after("Please retry in 56.5s., Status: RESOURCE_EXHAUSTED"),
            Some(57)
        );
        assert_eq!(reset_after("Resets in a while."), None);
    }
}
