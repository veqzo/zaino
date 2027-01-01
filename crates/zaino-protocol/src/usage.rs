//! Wire types for Daemon-local, account-level Usage limits.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Returns the latest Usage limit snapshot for each Harness.
pub const METHOD_USAGE_GET: &str = "usage.get";
/// Reads the requested Harness's Usage limits on demand.
pub const METHOD_USAGE_REFRESH: &str = "usage.refresh";
/// A Usage observation changed on this Daemon.
pub const NOTIFY_USAGE_CHANGED: &str = "usage.changed";

/// Parameters for a manual Usage refresh.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsageRefreshParams {
    /// Harness to read.
    pub harness: crate::HarnessKind,
}

/// One account Usage limit window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageWindowDto {
    /// Stable window identifier within this Harness.
    pub id: String,
    /// Display name.
    pub label: String,
    /// Window length, when known.
    pub duration_seconds: Option<u32>,
    /// Consumed share in percent, when known.
    pub used_percent: Option<f64>,
    /// Reset time as Unix seconds, when supplied.
    pub resets_at_epoch_seconds: Option<u64>,
}

/// Availability of the account Usage limit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageStatus {
    /// No observation yet, or the last read failed with no prior windows.
    #[default]
    Unknown,
    /// The reader returned account Usage limit windows.
    Available,
    /// A running Session reported a Usage limit hit.
    Limited,
    /// The current Machine login does not support Usage limit reads.
    Unsupported,
}

/// Latest observation for one Harness.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageSnapshot {
    /// The Harness supports a manual read.
    #[serde(default)]
    pub manual_refresh: bool,
    /// Default warning thresholds by window ID.
    #[serde(default)]
    pub default_thresholds: BTreeMap<String, u8>,
    /// Availability of Usage limit data.
    pub status: UsageStatus,
    /// True when the last read failed and any displayed windows are from an earlier observation.
    #[serde(default)]
    pub stale: bool,
    /// Automatic reads stopped after repeated authentication refusals.
    #[serde(default)]
    pub refresh_after_sign_in: bool,
    /// Account label reported by the Harness, when available.
    #[serde(default)]
    pub account: Option<String>,
    /// Time of the last read as Unix milliseconds, absent before the first read.
    pub observed_at_epoch_ms: Option<u64>,
    /// Reset time reported by a Session limit hit, when known.
    pub resets_at_epoch_seconds: Option<u64>,
    /// Windows supplied by the last successful observation.
    pub windows: Vec<UsageWindowDto>,
}

/// Snapshot for each Harness on the Daemon, keyed by stable Harness identifier.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageGetResult {
    /// Account observations by Harness.
    pub harnesses: BTreeMap<String, UsageSnapshot>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_snapshot_account_is_additive() {
        let legacy: UsageSnapshot = serde_json::from_str(
            r#"{"status":"unknown","observed_at_epoch_ms":null,"resets_at_epoch_seconds":null,"windows":[]}"#,
        )
        .expect("deserialize without account");
        assert_eq!(legacy.account, None);

        let with_account: UsageSnapshot = serde_json::from_str(
            r#"{"status":"available","account":"user@example.com","observed_at_epoch_ms":null,"resets_at_epoch_seconds":null,"windows":[]}"#,
        )
        .expect("deserialize with account");
        assert_eq!(with_account.account.as_deref(), Some("user@example.com"));
    }

    #[test]
    fn usage_status_unsupported_and_stale_round_trip() {
        let snapshot = UsageSnapshot {
            status: UsageStatus::Unsupported,
            stale: true,
            ..UsageSnapshot::default()
        };
        let encoded = serde_json::to_string(&snapshot).expect("serialize");
        assert!(encoded.contains(r#""status":"unsupported""#));
        assert!(encoded.contains(r#""stale":true"#));
        let decoded: UsageSnapshot = serde_json::from_str(&encoded).expect("deserialize");
        assert_eq!(decoded, snapshot);
    }
}
