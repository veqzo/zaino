//! Generic stdio JSON-RPC 2.0 client for ACP (Agent Client Protocol) subprocesses.

use std::collections::HashMap;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use serde_json::{Value, json};
use thiserror::Error;
use tokio::io::{AsyncWriteExt as _, BufReader};
use tokio::sync::{mpsc, oneshot};
use zaino_harness::{AcpLaunchSpec, Harness, LimitSignal};
use zaino_protocol::{ACP_HANDSHAKE_TIMEOUT, SessionDto, SessionSelection, SessionSelectionOption};

mod lines;
mod process;
mod protocol;
mod stderr;

use super::program::resolve_program_in_env;

/// Maximum characters kept from an ACP error's `data` or `data.details` text.
const MAX_ERROR_DETAIL_CHARS: usize = 200;
const SECRET_ERROR_MESSAGE: &str = "ACP error contained a local configuration value";
/// Time to wait for the Harness to exit after its stdout closes.
const STDOUT_CLOSE_GRACE: Duration = Duration::from_secs(1);

/// Open requests sent to the ACP agent, or `Closed` after its reader ends.
///
/// A closed map refuses an insert, so a request cannot wait for a reply that
/// will never arrive.
enum PendingResponses {
    Open(HashMap<i64, PendingResponse>),
    Closed,
}

impl PendingResponses {
    fn any_method(&self, method: &str) -> bool {
        match self {
            Self::Open(requests) => requests.values().any(|request| request.method == method),
            Self::Closed => false,
        }
    }
}

type SharedPendingResponses = Arc<StdMutex<PendingResponses>>;

struct PendingResponse {
    method: &'static str,
    reply: oneshot::Sender<Result<Value, RejectedRequest>>,
    selection: Option<SelectionChange>,
}

struct RejectedRequest {
    code: i64,
    message: String,
    limit: Option<Box<LimitSignal>>,
}

#[derive(Debug)]
pub(crate) struct SelectionChange {
    pub(crate) update: SelectionUpdate,
    pub(crate) applied: oneshot::Sender<SessionDto>,
}

#[derive(Debug)]
pub(crate) enum SelectionUpdate {
    Current {
        kind: SelectionKind,
        requested: String,
        reported_before: u64,
    },
    ConfigOptions(Value),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum SelectionKind {
    Model,
    Mode,
}

impl SelectionKind {
    pub(crate) const ALL: [Self; 2] = [Self::Model, Self::Mode];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Mode => "mode",
        }
    }

    fn advertised_keys(self) -> (&'static str, &'static str, &'static str, &'static str) {
        match self {
            Self::Model => ("models", "currentModelId", "availableModels", "modelId"),
            Self::Mode => ("modes", "currentModeId", "availableModes", "id"),
        }
    }

    pub(crate) fn config_option(self, options: &Value) -> Option<(String, SessionSelection)> {
        let option = options
            .as_array()?
            .iter()
            .find(|option| option["category"] == self.name() && option["type"] == "select")?;
        let id = option["id"].as_str()?.to_owned();
        let selection = Self::parse_selection(option, "currentValue", "options", "value")?;
        Some((id, selection))
    }

    pub(crate) fn advertised(self, result: &Value) -> Option<SessionSelection> {
        let (section, current_key, available_key, id_key) = self.advertised_keys();
        Self::parse_selection(result.get(section)?, current_key, available_key, id_key)
    }

    fn parse_selection(
        selection: &Value,
        current_key: &str,
        available_key: &str,
        id_key: &str,
    ) -> Option<SessionSelection> {
        let current_id = selection.get(current_key)?.as_str()?.to_owned();
        if current_id.len() > crate::session::MAX_HARNESS_ID_BYTES {
            tracing::warn!(
                bytes = current_id.len(),
                limit = crate::session::MAX_HARNESS_ID_BYTES,
                "ignoring selection with oversized current_id from Harness"
            );
            return None;
        }
        let available: Vec<SessionSelectionOption> = selection
            .get(available_key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .flat_map(
                |entry| match entry.get("options").and_then(Value::as_array) {
                    Some(group) => group.as_slice(),
                    None => std::slice::from_ref(entry),
                },
            )
            .filter_map(|entry| {
                let id = entry.get(id_key)?.as_str()?;
                if id.len() > crate::session::MAX_HARNESS_ID_BYTES {
                    tracing::warn!(
                        bytes = id.len(),
                        limit = crate::session::MAX_HARNESS_ID_BYTES,
                        "ignoring selection option with oversized id from Harness"
                    );
                    return None;
                }
                Some(SessionSelectionOption {
                    id: id.to_owned(),
                    name: entry.get("name")?.as_str()?.to_owned(),
                    description: entry
                        .get("description")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                })
            })
            .collect();
        let current_name = available
            .iter()
            .find(|option| option.id == current_id)
            .map(|option| option.name.clone());
        Some(SessionSelection {
            current_id,
            current_name,
            available,
        })
    }

    fn request(
        self,
        session_id: &str,
        choice: String,
        config_id: Option<&str>,
        reported_before: u64,
    ) -> (&'static str, Value, SelectionUpdate) {
        if let Some(config_id) = config_id {
            return (
                "session/set_config_option",
                json!({
                    "sessionId": session_id, "configId": config_id, "value": choice,
                }),
                SelectionUpdate::ConfigOptions(Value::Null),
            );
        }
        let (method, key) = match self {
            Self::Model => ("session/set_model", "modelId"),
            Self::Mode => ("session/set_mode", "modeId"),
        };
        (
            method,
            json!({"sessionId": session_id, key: choice}),
            SelectionUpdate::Current {
                kind: self,
                requested: choice,
                reported_before,
            },
        )
    }

    pub(crate) fn from_update(params: &Value) -> Option<(Self, &str)> {
        let update = params.get("update")?;
        match update.get("sessionUpdate")?.as_str()? {
            "current_model_update" => Some((Self::Model, update.get("currentModelId")?.as_str()?)),
            "current_mode_update" => Some((Self::Mode, update.get("currentModeId")?.as_str()?)),
            _ => None,
        }
    }
}

fn unavailable_warning(kind: SelectionKind, stored: &str, current: &str) -> String {
    let label = match kind {
        SelectionKind::Model => "Model",
        SelectionKind::Mode => "Mode",
    };
    format!("{label} `{stored}` is not available from the Harness; using `{current}`.")
}

/// One decoded JSON-RPC 2.0 frame from an ACP agent.
enum AcpFrame {
    Request(AcpRequest),
    Notification(AcpNotification),
    Response(AcpResponse),
}

struct AcpRequest {
    method: String,
    params: Value,
    reply: AcpReply,
}

struct AcpNotification {
    method: String,
    params: Value,
}

struct AcpResponse {
    id: Option<i64>,
    payload: Value,
}

/// Reply handle for a request sent by the ACP agent.
///
/// Every request owns one handle. Rejecting it or forwarding it to the Session
/// consumes the handle, so each reply is sent at most once.
#[derive(Debug)]
#[must_use = "consume the reply handle with answer, cancel or error"]
pub(crate) struct AcpReply {
    input_limit: Option<usize>,
    id: Value,
    outbound: mpsc::UnboundedSender<String>,
}

impl AcpReply {
    #[cfg(test)]
    pub(crate) fn test_reply(id: i64, outbound: mpsc::UnboundedSender<String>) -> Self {
        Self {
            input_limit: None,
            id: json!(id),
            outbound,
        }
    }

    fn send(self, payload: &Value) -> Result<(), AcpError> {
        let text =
            serde_json::to_string(payload).map_err(|err| AcpError::Write(err.to_string()))?;
        check_input_line(&text, self.input_limit)?;
        self.outbound
            .send(text)
            .map_err(|_| AcpError::Write("ACP stdin channel closed".to_owned()))
    }

    fn error(self, code: i64, message: &str) -> Result<(), AcpError> {
        let id = self.id.clone();
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": code, "message": message},
        }))
    }

    /// Sends the Client's chosen option for `session/request_permission`.
    pub(crate) fn answer(self, option_id: &str) -> Result<(), AcpError> {
        self.outcome(&json!({"outcome": "selected", "optionId": option_id}))
    }

    /// Sends the `cancelled` outcome for `session/request_permission`.
    pub(crate) fn cancel(self) -> Result<(), AcpError> {
        self.outcome(&json!({"outcome": "cancelled"}))
    }

    fn outcome(self, outcome: &Value) -> Result<(), AcpError> {
        let id = self.id.clone();
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {"outcome": outcome},
        }))
    }
}

/// Returns whether text has a secret key name, credential form, or auth scheme word.
///
/// Stderr lines and ACP error details share this check, so values outside a local
/// secret map are still refused.
fn is_secret_text(text: &str) -> bool {
    zaino_config::is_secret_key_name(text)
        || zaino_config::is_secret_value_pattern(text)
        || text
            .split_ascii_whitespace()
            .any(|word| word.eq_ignore_ascii_case("bearer") || word.eq_ignore_ascii_case("basic"))
}

/// Builds the public text for a JSON-RPC error from its message and data.
///
/// Text `data`, or text `data.details`, follows the message after `": "`. Control characters
/// are removed and the detail is limited to [`MAX_ERROR_DETAIL_CHARS`] characters. The secret
/// check runs on the raw message and the raw detail before cleaning or truncation, and on the
/// final text, so a local configuration value in any part replaces the whole message. A raw
/// detail that matches [`is_secret_text`] is dropped, so the general message stays.
fn public_error_message(
    message: &str,
    data: &Value,
    secrets: Option<&zaino_config::SecretMap>,
    launch: &zaino_config::SecretMap,
) -> String {
    let contains_secret = |text: &str| {
        secrets.is_some_and(|vars| vars.contains_value_line_in(text))
            || launch.contains_value_line_in(text)
    };
    let detail = error_detail(data);
    if contains_secret(message) || detail.is_some_and(contains_secret) {
        return SECRET_ERROR_MESSAGE.to_owned();
    }
    let mut text = message.to_owned();
    if let Some(detail) = detail
        .filter(|detail| !is_secret_text(detail))
        .and_then(format_error_detail)
    {
        text.push_str(": ");
        text.push_str(&detail);
    }
    if contains_secret(&text) {
        return SECRET_ERROR_MESSAGE.to_owned();
    }
    text
}

fn error_detail(data: &Value) -> Option<&str> {
    match data {
        Value::String(text) => Some(text.as_str()),
        Value::Object(object) => object.get("details")?.as_str(),
        _ => None,
    }
}

fn format_error_detail(raw: &str) -> Option<String> {
    let detail: String = raw
        .chars()
        .filter(|ch| !ch.is_control())
        .take(MAX_ERROR_DETAIL_CHARS)
        .collect();
    let detail = detail.trim();
    if detail.is_empty() {
        None
    } else {
        Some(detail.to_owned())
    }
}

fn check_input_line(text: &str, limit: Option<usize>) -> Result<(), AcpError> {
    // The stdin pump adds one newline.
    if let Some(max) = limit
        && text.len() >= max
    {
        return Err(AcpError::Write(format!(
            "Encoded ACP input exceeds {} MiB including newline",
            max / (1024 * 1024)
        )));
    }
    Ok(())
}

fn parse_frame(
    msg: Value,
    input_limit: Option<usize>,
    outbound: &mpsc::UnboundedSender<String>,
) -> Option<AcpFrame> {
    let object = msg.as_object()?;
    if let Some(method) = object.get("method").and_then(Value::as_str) {
        let method = method.to_owned();
        let params = object.get("params").cloned().unwrap_or(Value::Null);
        return Some(match object.get("id").cloned() {
            Some(id) => AcpFrame::Request(AcpRequest {
                method,
                params,
                reply: AcpReply {
                    id,
                    input_limit,
                    outbound: outbound.clone(),
                },
            }),
            None => AcpFrame::Notification(AcpNotification { method, params }),
        });
    }
    let id = object.get("id").and_then(Value::as_i64);
    Some(AcpFrame::Response(AcpResponse { id, payload: msg }))
}

/// Settles a peer whose request or response was dropped for exceeding the line limit.
///
/// Returns true when the connection is too ambiguous to keep reading.
fn settle_oversized_line(
    frame: lines::OversizedFrame,
    bytes: usize,
    pending: &SharedPendingResponses,
    outbound: &mpsc::UnboundedSender<String>,
) -> bool {
    let limit = lines::MAX_LINE_BYTES;
    match frame {
        lines::OversizedFrame::Request { id } => {
            tracing::warn!(
                kind = "request",
                bytes,
                limit,
                "dropped ACP line above line limit"
            );
            let payload = json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {
                    "code": -32600,
                    "message": format!("ACP request exceeds {limit} byte limit"),
                },
            });
            if let Ok(text) = serde_json::to_string(&payload)
                && outbound.send(text).is_err()
            {
                tracing::debug!("failed to answer oversized ACP request");
            }
            false
        }
        lines::OversizedFrame::Response { id } => {
            tracing::warn!(
                kind = "response",
                bytes,
                limit,
                "dropped ACP line above line limit"
            );
            if let Ok(mut guard) = pending.lock()
                && let PendingResponses::Open(requests) = &mut *guard
                && let Some(PendingResponse { reply, .. }) = requests.remove(&id)
            {
                drop(reply.send(Err(RejectedRequest {
                    code: -32603,
                    message: format!("ACP response exceeds {limit} byte limit"),
                    limit: None,
                })));
            }
            false
        }
        lines::OversizedFrame::Notification => {
            tracing::warn!(
                kind = "notification",
                bytes,
                limit,
                "dropped ACP line above line limit"
            );
            false
        }
        lines::OversizedFrame::ResponseUnknown => {
            tracing::warn!(
                kind = "response-unknown",
                bytes,
                limit,
                "dropped ACP line above line limit"
            );
            if let Ok(mut guard) = pending.lock()
                && let PendingResponses::Open(requests) = &mut *guard
            {
                requests.clear();
            }
            true
        }
        lines::OversizedFrame::Unknown => {
            tracing::warn!(
                kind = "unknown",
                bytes,
                limit,
                "dropped ACP line above line limit"
            );
            false
        }
    }
}

fn validate_permission_request(params: &Value) -> Result<(), &'static str> {
    let Some(object) = params.as_object() else {
        return Err("`params` must be an object");
    };
    if !object.get("sessionId").is_some_and(Value::is_string) {
        return Err("`params.sessionId` must be a string");
    }
    let Some(options) = object.get("options").and_then(Value::as_array) else {
        return Err("`params.options` must be an array");
    };
    if options.is_empty() {
        return Err("`params.options` must not be empty");
    }
    let valid_options = options.iter().all(|option| {
        option
            .as_object()
            .is_some_and(|option| option.get("optionId").is_some_and(Value::is_string))
    });
    if !valid_options {
        return Err("each option needs a string `optionId`");
    }
    if let Some(tool_call) = object.get("toolCall") {
        let Some(tool_call) = tool_call.as_object() else {
            return Err("`params.toolCall` must be an object");
        };
        if !tool_call.get("toolCallId").is_some_and(Value::is_string) {
            return Err("`params.toolCall.toolCallId` must be a string");
        }
    }
    Ok(())
}

/// Incoming asynchronous messages from an ACP subprocess.
#[derive(Debug)]
pub(crate) enum AcpIncoming {
    /// Agent emitted `session/update`.
    Update(Value),
    /// All ACP updates preceding a prompt response have reached the Session.
    Flush(oneshot::Sender<Option<zaino_harness::TurnFailure>>),
    /// Agent sent `session/request_permission`.
    PermissionRequest {
        in_turn: bool,
        /// Reply handle to answer the permission request.
        reply: AcpReply,
        /// Raw JSON-RPC params object.
        params: Value,
    },
    /// Agent acknowledged a selection request, ordered with other ACP messages.
    SelectionChanged(SelectionChange),
    /// Agent stdout closed (process exited or crashed).
    Exited,
}

/// Errors produced by the ACP stdio transport.
#[derive(Debug, Error)]
pub(crate) enum AcpError {
    #[cfg(any(test, windows))]
    #[error("Windows {launcher} command line exceeds {limit} UTF-16 code units")]
    CommandTooLong {
        launcher: &'static str,
        limit: usize,
    },
    /// Failed to spawn the ACP subprocess.
    #[error("failed to spawn ACP agent `{program}`: {source}")]
    Spawn {
        /// Program path.
        program: String,
        /// Underlying OS error.
        #[source]
        source: std::io::Error,
    },
    /// Subprocess stdio pipe was unavailable.
    #[error("ACP agent stdio pipe unavailable")]
    MissingPipe,
    /// Writing to ACP agent stdin failed.
    #[error("failed to write to ACP agent: {0}")]
    Write(String),
    /// ACP RPC timed out.
    #[error("ACP `{method}` timed out after {secs}s")]
    Timeout {
        /// ACP method name.
        method: &'static str,
        /// Timeout duration in seconds.
        secs: u64,
    },
    /// ACP agent closed its connection before replying.
    #[error("ACP agent closed before responding to `{method}`")]
    Closed {
        /// ACP method name.
        method: &'static str,
    },
    /// ACP agent returned a JSON-RPC error.
    #[error("ACP `{method}` failed ({code}): {message}")]
    Rpc {
        /// ACP method name.
        method: &'static str,
        /// JSON-RPC error code.
        code: i64,
        /// JSON-RPC error message.
        message: String,
        /// Normalized account Usage limit information from the Harness, if present.
        limit: Option<Box<LimitSignal>>,
    },
    /// A native failure notice preceded a normal `end_turn`.
    #[error("{0}")]
    Turn(Box<zaino_harness::TurnFailure>),
    /// ACP agent returned an unexpected payload.
    #[error("invalid ACP `{method}` response: {detail}")]
    InvalidResponse {
        /// ACP method name.
        method: &'static str,
        /// Reason the payload was rejected.
        detail: String,
    },
}

struct AcpProcessState {
    child: Option<Child>,
    /// True after the leader is reaped, so its PID may be reused.
    #[cfg(unix)]
    reaped: bool,
}

/// Tracks the ACP leader child and its Unix process-group PID.
///
/// The process group may be signalled while the leader is alive or unreaped,
/// including while `wait_exit` has taken the child and waits in a blocking task.
/// Once the leader is reaped its PID may be reused, so signals are refused. The
/// reap, the reaped flag and the signal share the state lock.
struct AcpProcess {
    state: Arc<StdMutex<AcpProcessState>>,
    #[cfg(unix)]
    pid: u32,
}

/// Running ACP agent subprocess and JSON-RPC 2.0 stdio transport.
pub(crate) struct AcpClient {
    input_limit: Option<usize>,
    next_id: AtomicI64,
    outbound: mpsc::UnboundedSender<String>,
    pending: SharedPendingResponses,
    incoming: mpsc::UnboundedSender<AcpIncoming>,
    process: AcpProcess,
    stderr: stderr::Tail,
    /// Kill-on-close Job Object containing the ACP process and all its descendants.
    #[cfg(windows)]
    job: StdMutex<Option<win32job::Job>>,
}

#[cfg(any(test, windows))]
fn check_windows_command(program: &Path, args: &[String]) -> Result<(), AcpError> {
    let batch = program
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"));
    // Rust wraps a quoted script and its arguments in another pair of quotes.
    // CreateProcessW includes the terminating NUL, cmd.exe counts the command text.
    let (launcher, limit, overhead) = if batch {
        ("cmd.exe", 8191, "cmd.exe /e:ON /v:OFF /d /c ".len() + 4)
    } else {
        ("CreateProcessW", 32767, 3)
    };
    #[cfg(not(windows))]
    let mut length = program.to_string_lossy().encode_utf16().count() + overhead;
    #[cfg(windows)]
    let mut length = {
        use std::os::windows::ffi::OsStrExt as _;
        program.as_os_str().encode_wide().count() + overhead
    };
    for arg in args {
        let quoted = arg.is_empty()
            || if batch {
                arg.ends_with('\\')
                    || arg.chars().any(|c| {
                        c.is_control()
                            || (c.is_ascii()
                                && !c.is_ascii_alphanumeric()
                                && !r"#$*+-./:?@\_".contains(c))
                    })
            } else {
                arg.contains([' ', '\t'])
            };
        length += 1 + arg.encode_utf16().count() + 2 * usize::from(quoted);
        let mut slashes = 0;
        for byte in arg.bytes() {
            if byte == b'\\' {
                slashes += 1;
                continue;
            }
            if byte == b'"' {
                length += slashes + 1;
            } else if batch && byte == b'%' {
                // Rust inserts a no-op expansion to prevent variable substitution.
                length += "%%cd:~,".len();
            }
            slashes = 0;
        }
        if quoted {
            length += slashes;
        }
    }
    if length > limit {
        return Err(AcpError::CommandTooLong { launcher, limit });
    }
    Ok(())
}

#[test]
fn windows_command_boundaries() {
    // One space and a trailing backslash force quoting and a doubled final slash.
    for (name, limit, overhead) in [
        ("x.exe", 32767, 14),
        ("x.CmD", 8191, 42),
        ("x.BAT", 8191, 42),
    ] {
        let program = Path::new(name);
        let argument = |size| format!("{} \\", "a".repeat(size));
        let capacity = limit - overhead;
        check_windows_command(program, &[argument(capacity)]).expect("exact boundary");
        let error = check_windows_command(program, &[argument(capacity + 1)])
            .expect_err("one over the limit");
        assert!(error.to_string().contains(&limit.to_string()));
    }
}

#[cfg(all(test, unix))]
mod tests;
