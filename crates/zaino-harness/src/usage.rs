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
#[derive(Clone, Copy)]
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
    /// Consecutive 401 or 403 refusals for one login that stop automatic reads.
    pub refusal_limit: u32,
    /// Translates service JSON to normalized windows.
    pub parse: fn(&serde_json::Value) -> Vec<UsageWindow>,
}

/// Sessionless command run only on a manual refresh.
#[derive(Clone, Copy)]
pub struct CommandUsageReader {
    /// External program name.
    pub program: &'static str,
    /// Fixed arguments placed after any Daemon override arguments.
    pub args: &'static [&'static str],
    /// Consecutive 401 or 403 refusals for one login that stop automatic reads.
    pub refusal_limit: u32,
    /// Translates command JSON to normalized windows.
    pub parse: fn(&serde_json::Value) -> Vec<UsageWindow>,
}

/// Classification of a JSON-RPC error returned by an app-server Usage reader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageErrorKind {
    /// Authentication or authorization refusal counted against `refusal_limit`.
    Refused,
    /// Temporary rate limit response.
    RateLimited,
    /// Any other failure (including unknown method or transport error).
    Failed,
}

/// A checked home binding or the static name of the setting that prevents startup.
pub type CheckedHome = Result<(&'static str, std::path::PathBuf), &'static str>;

/// Persistent app-server Usage reader supplied as pure adapter data.
#[derive(Clone, Copy)]
pub struct AppServerUsageReader {
    /// External program name.
    pub program: &'static str,
    /// Fixed arguments placed after any Daemon override arguments.
    pub args: &'static [&'static str],
    /// Returns the checked native home binding, or refuses startup if config is unsafe.
    pub checked_home: fn(&std::path::Path) -> CheckedHome,
    /// JSON-RPC method used to read current rate limits.
    pub read_method: &'static str,
    /// Builds the JSON-RPC parameters sent with each `read_method` request.
    pub read_params: fn() -> serde_json::Value,
    /// JSON-RPC notification method carrying updated rate limits.
    pub update_method: &'static str,
    /// Merges a partial `update_method` notification into the last full reply.
    pub merge: fn(&mut serde_json::Value, &serde_json::Value),
    /// Translates a full or merged payload to normalized windows.
    pub parse: fn(&serde_json::Value) -> Vec<UsageWindow>,
    /// Classifies a JSON-RPC `error` object returned for a read or handshake request.
    pub classify_error: fn(&serde_json::Value) -> UsageErrorKind,
    /// Returns the native login file path whose metadata identifies login changes.
    ///
    /// Callers must only inspect file metadata (identity and timestamps), never read contents.
    pub login_path: fn(&std::path::Path) -> Option<std::path::PathBuf>,
    /// Consecutive refusals for one login that stop automatic reads.
    pub refusal_limit: u32,
}

/// Why the current Machine login exposes no sessionless Usage reader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsupportedReason {
    /// The Harness adapter has no sessionless Usage source.
    NoSource,
    /// The selected login mode does not expose Usage limits.
    LoginMode,
    /// A required credential is not configured on this Machine.
    MissingCredential,
}

/// Sessionless HTTP account read using the Harness's bearer credential.
#[derive(Clone, Copy)]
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

/// The transport and refresh rule supplied by a Harness adapter for a resolved login.
#[derive(Clone, Copy)]
pub enum UsageSource {
    /// Read on a timer over HTTP.
    Http(HttpUsageReader),
    /// Read only on user request via a short-lived command.
    Command(CommandUsageReader),
    /// Read via a persistent JSON-RPC app-server process.
    AppServer(AppServerUsageReader),
    /// The current Machine login does not support Usage limit reads.
    Unsupported(UnsupportedReason),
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
