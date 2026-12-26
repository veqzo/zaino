//! Pure plans and normalized observations for Harness Usage limit readers.

/// One account Usage limit window.
#[derive(Debug)]
pub struct UsageWindow {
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

pub(crate) fn reset_timestamp(value: &serde_json::Value) -> Option<u64> {
    let timestamp = value.as_str()?.parse::<jiff::Timestamp>().ok()?;
    u64::try_from(timestamp.as_second()).ok().filter(|n| *n > 0)
}

/// Sessionless HTTP usage read with a recurring refresh.
pub struct HttpUsageReader {
    /// Default service origin.
    pub base_url: &'static str,
    /// Path relative to the service base URL.
    pub path: &'static str,
    /// Daemon secret variable to use as the bearer credential.
    pub token_var: &'static str,
    /// Additional HTTP headers required by the endpoint.
    pub headers: &'static [(&'static str, &'static str)],
    /// Default interval between reads in seconds.
    pub interval_seconds: u64,
    /// Thresholds for the Client to use when the active Lineup supplies no override.
    pub default_thresholds: &'static [(&'static str, u8)],
    /// Translates service JSON to normalized windows.
    pub parse: fn(&serde_json::Value) -> Vec<UsageWindow>,
}

/// Sessionless command run only on a manual refresh.
pub struct CommandUsageReader {
    /// External program name.
    pub program: &'static str,
    /// Fixed arguments placed after any Daemon override arguments.
    pub args: &'static [&'static str],
    /// Translates command JSON to normalized windows.
    pub parse: fn(&serde_json::Value) -> Vec<UsageWindow>,
}

/// Sessionless HTTP account read using the Harness's bearer credential.
pub struct AccountReader {
    /// Default service origin.
    pub base_url: &'static str,
    /// Path relative to the service base URL.
    pub path: &'static str,
    /// Daemon secret variable to use as the bearer credential.
    pub token_var: &'static str,
    /// Additional HTTP headers required by the endpoint.
    pub headers: &'static [(&'static str, &'static str)],
    /// Translates service JSON to an account label, when present.
    pub parse: fn(&serde_json::Value) -> Option<String>,
}

/// The transport and refresh rule supplied by a Harness adapter.
pub enum UsageReader {
    /// Read on a timer.
    Http(HttpUsageReader),
    /// Read only on user request.
    Command(CommandUsageReader),
    /// No sessionless Usage reader is available yet.
    Unsupported,
}

/// A Harness can report a failed turn as an ordinary ACP message before `end_turn`.
#[derive(Debug, thiserror::Error)]
pub enum TurnFailure {
    /// The Harness failed to start or run its executor.
    #[error("Agent executor failed")]
    Executor,
    /// The Harness reported a Usage limit.
    #[error("Usage limit reached")]
    Limited(LimitSignal),
}

/// A structured ACP turn failure that identifies a Usage limit hit.
#[derive(Debug)]
pub struct LimitSignal {
    /// Window identified by the Harness, when known.
    pub window: Option<UsageWindow>,
    /// Reset time, even if the Harness did not identify a window.
    pub resets_at_epoch_seconds: Option<u64>,
    /// Time the limit event was observed as Unix milliseconds, when available.
    pub observed_at_epoch_ms: Option<u64>,
}

/// Returns the current Unix time in milliseconds.
pub(crate) fn unix_epoch_ms() -> Option<u64> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
}

pub(crate) type ParseLimitSignal = fn(i64, &serde_json::Value) -> Option<LimitSignal>;
