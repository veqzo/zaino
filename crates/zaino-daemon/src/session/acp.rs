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

impl AcpProcess {
    fn new(child: Child) -> Self {
        #[cfg(unix)]
        let pid = child.id();
        Self {
            state: Arc::new(StdMutex::new(AcpProcessState {
                child: Some(child),
                #[cfg(unix)]
                reaped: false,
            })),
            #[cfg(unix)]
            pid,
        }
    }

    fn take_child(&self) -> Option<Child> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .child
            .take()
    }

    /// Waits for the leader and reaps it.
    async fn wait_leader(&self) -> Option<ExitStatus> {
        let child = self.take_child()?;
        let state = Arc::clone(&self.state);
        #[cfg(any(
            windows,
            target_os = "linux",
            target_os = "android",
            target_os = "freebsd"
        ))]
        let waiter = tokio::task::spawn_blocking(move || {
            let mut child = child;
            reap(&mut child, &state)
        });
        // A task, so a dropped caller does not lose the unreaped child.
        #[cfg(all(
            unix,
            not(any(target_os = "linux", target_os = "android", target_os = "freebsd"))
        ))]
        let waiter = tokio::spawn(reap_on_sigchld(child, state));
        match waiter.await {
            Ok(Ok(status)) => Some(status),
            Ok(Err(err)) => {
                tracing::debug!(error = %err, "failed to wait on ACP child");
                None
            }
            Err(err) => {
                tracing::debug!(error = %err, "ACP wait task failed");
                None
            }
        }
    }

    #[cfg(unix)]
    fn kill_process_group(&self) {
        let Ok(raw_pid) = i32::try_from(self.pid) else {
            return;
        };
        if raw_pid <= 0 {
            return;
        }
        // Hold the state lock across the check and signal so a concurrent reap
        // cannot free the PID between them.
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.reaped {
            return;
        }
        if let Err(err) = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(-raw_pid),
            nix::sys::signal::Signal::SIGKILL,
        ) {
            tracing::debug!(?err, "failed to kill ACP process group");
        }
    }
}

/// Waits for the leader. It reaps and sets the reaped flag under one lock, so no
/// group signal can reach a reused PID.
///
/// Without `waitid` (macOS) the lock is held while the leader still runs, so call
/// this there only for a killed leader.
#[cfg(unix)]
fn reap(child: &mut Child, state: &StdMutex<AcpProcessState>) -> std::io::Result<ExitStatus> {
    #[cfg(any(target_os = "linux", target_os = "android", target_os = "freebsd"))]
    wait_without_reaping(child);
    let mut state = state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let result = child.wait();
    // After an error the PID can be gone, so signals stop too.
    state.reaped = true;
    result
}

/// Blocks until the leader exits and keeps its PID taken.
#[cfg(any(target_os = "linux", target_os = "android", target_os = "freebsd"))]
fn wait_without_reaping(child: &Child) {
    use nix::sys::wait::{Id, WaitPidFlag, waitid};
    let Ok(pid) = i32::try_from(child.id()) else {
        return;
    };
    let pid = nix::unistd::Pid::from_raw(pid);
    let flags = WaitPidFlag::WEXITED | WaitPidFlag::WNOWAIT;
    // Other errors mean there is nothing to wait for. The reap reports them.
    while waitid(Id::Pid(pid), flags) == Err(nix::errno::Errno::EINTR) {}
}

/// Reaps the leader after a `SIGCHLD`, for systems without `waitid`.
#[cfg(all(
    unix,
    any(
        test,
        not(any(target_os = "linux", target_os = "android", target_os = "freebsd"))
    )
))]
async fn reap_on_sigchld(
    mut child: Child,
    state: Arc<StdMutex<AcpProcessState>>,
) -> std::io::Result<ExitStatus> {
    use tokio::signal::unix::{SignalKind, signal};
    // Listen before the first check, so no exit is missed.
    let mut exits = signal(SignalKind::child())?;
    loop {
        {
            let mut state = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let result = child.try_wait();
            state.reaped = !matches!(result, Ok(None));
            if let Some(status) = result? {
                return Ok(status);
            }
        }
        if exits.recv().await.is_none() {
            return Err(std::io::Error::other("SIGCHLD stream closed"));
        }
    }
}

/// Windows stops the process tree with the Job Object, not with a PID.
#[cfg(not(unix))]
fn reap(child: &mut Child, _state: &StdMutex<AcpProcessState>) -> std::io::Result<ExitStatus> {
    child.wait()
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

impl AcpClient {
    /// Spawns the ACP subprocess described by `spec` in `cwd` and starts its stdio pumps.
    pub(crate) fn spawn(
        spec: &AcpLaunchSpec,
        cwd: &Path,
        secrets: Option<zaino_config::SecretMap>,
        harness: Option<Harness>,
    ) -> Result<(Self, mpsc::UnboundedReceiver<AcpIncoming>), AcpError> {
        // Resolve command scripts ourselves: Windows lookup uses PATHEXT, and `Command`
        // runs a resolved `.cmd`/`.bat` through `cmd.exe` with its batch-safe quoting.
        // Arguments stay in `Command::args`; never assemble a shell command line here.
        let program = resolve_program_in_env(&spec.program, &spec.env);
        let executable = program.as_deref().unwrap_or(spec.program.as_path());
        #[cfg(windows)]
        check_windows_command(executable, &spec.args)?;
        let mut cmd = Command::new(executable);
        cmd.args(&spec.args)
            .current_dir(cwd)
            .envs(&spec.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for var in &spec.remove_env {
            cmd.env_remove(var);
        }
        crate::arena::restore(&mut cmd);

        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            cmd.process_group(0);
        }

        // On Windows the Harness process joins a kill-on-close Job Object before it can
        // run, so Archive and Daemon death stop every descendant process it starts.
        #[cfg(windows)]
        let (mut child, job) = {
            use std::os::windows::io::AsRawHandle as _;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            let program = spec.program.display().to_string();
            let job =
                crate::windows_job::create_kill_on_close().map_err(|source| AcpError::Spawn {
                    program: program.clone(),
                    source,
                })?;
            crate::windows_job::spawn_with_flags(
                &mut cmd,
                job,
                CREATE_NEW_PROCESS_GROUP,
                |job, child| job.assign_process(child.as_raw_handle() as isize),
            )
            .map_err(|source| AcpError::Spawn { program, source })?
        };
        #[cfg(not(windows))]
        let mut child = cmd.spawn().map_err(|source| AcpError::Spawn {
            program: spec.program.display().to_string(),
            source,
        })?;

        let stdin = child.stdin.take().ok_or(AcpError::MissingPipe)?;
        let stdout = child.stdout.take().ok_or(AcpError::MissingPipe)?;
        let stdin =
            tokio::process::ChildStdin::from_std(stdin).map_err(|source| AcpError::Spawn {
                program: spec.program.display().to_string(),
                source,
            })?;
        let stdout =
            tokio::process::ChildStdout::from_std(stdout).map_err(|source| AcpError::Spawn {
                program: spec.program.display().to_string(),
                source,
            })?;
        let stderr = child.stderr.take().ok_or(AcpError::MissingPipe)?;
        let process = AcpProcess::new(child);
        let stderr = stderr::Tail::start(stderr, secrets.clone(), &spec.env);

        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
        tokio::spawn(async move {
            let mut stdin = stdin;
            while let Some(line) = out_rx.recv().await {
                if stdin.write_all(line.as_bytes()).await.is_err()
                    || stdin.write_all(b"\n").await.is_err()
                    || stdin.flush().await.is_err()
                {
                    break;
                }
            }
        });

        let pending: SharedPendingResponses =
            Arc::new(StdMutex::new(PendingResponses::Open(HashMap::new())));
        let (in_tx, in_rx) = mpsc::unbounded_channel::<AcpIncoming>();
        let incoming = in_tx.clone();
        let reader_pending = Arc::clone(&pending);
        let launch = zaino_config::SecretMap::from_map(spec.env.clone());

        let input_limit = harness.and_then(Harness::acp_input_limit);
        let reply_outbound = out_tx.clone();
        tokio::spawn(async move {
            let mut lines = lines::Lines::new(BufReader::new(stdout));
            while let Ok(Some(event)) = lines.next_event().await {
                let line = match event {
                    lines::Line::Text(line) => line,
                    lines::Line::InvalidUtf8 { bytes } => {
                        tracing::warn!(bytes, "skipping invalid UTF-8 line from ACP agent");
                        continue;
                    }
                    lines::Line::TooLong { frame, bytes } => {
                        if settle_oversized_line(frame, bytes, &reader_pending, &reply_outbound) {
                            break;
                        }
                        continue;
                    }
                };
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                    tracing::debug!("ignoring non-JSON line from ACP agent");
                    continue;
                };
                let Some(frame) = parse_frame(msg, input_limit, &reply_outbound) else {
                    tracing::debug!("ignoring non-object JSON-RPC message from ACP agent");
                    continue;
                };

                match frame {
                    AcpFrame::Request(request) => {
                        let AcpRequest {
                            method,
                            params,
                            reply,
                        } = request;
                        if method == "session/request_permission" {
                            if let Err(detail) = validate_permission_request(&params) {
                                tracing::debug!(
                                    method = %method,
                                    detail,
                                    "rejecting invalid ACP request"
                                );
                                if let Err(err) = reply.error(-32602, "Invalid params") {
                                    tracing::debug!(?err, "failed to reject invalid ACP request");
                                }
                            } else {
                                let in_turn = reader_pending
                                    .lock()
                                    .is_ok_and(|pending| pending.any_method("session/prompt"));
                                let message = AcpIncoming::PermissionRequest {
                                    reply,
                                    params,
                                    in_turn,
                                };
                                if let Err(err) = in_tx.send(message)
                                    && let AcpIncoming::PermissionRequest { reply, .. } = err.0
                                    && let Err(err) = reply.error(-32603, "Internal error")
                                {
                                    tracing::debug!(
                                        ?err,
                                        "failed to answer undelivered ACP request"
                                    );
                                }
                            }
                        } else {
                            tracing::debug!(method = %method, "rejecting unknown ACP request");
                            if let Err(err) = reply.error(-32601, "Method not found") {
                                tracing::debug!(?err, "failed to reject unknown ACP request");
                            }
                        }
                    }
                    AcpFrame::Notification(notification) => {
                        let AcpNotification { method, mut params } = notification;
                        if method == "session/update" {
                            // The Daemon already replays history from its event log. Bound
                            // ACP replay by the response on this same ordered stdout stream.
                            if matches!(
                                params["update"]["sessionUpdate"].as_str(),
                                Some(
                                    "user_message_chunk"
                                        | "agent_message_chunk"
                                        | "agent_thought_chunk"
                                        | "tool_call"
                                        | "tool_call_update"
                                        | "plan"
                                )
                            ) && reader_pending
                                .lock()
                                .is_ok_and(|pending| pending.any_method("session/load"))
                            {
                                continue;
                            }
                            if let Some(harness) = harness
                                && let Some(update) = params.get_mut("update")
                            {
                                harness.normalize_acp_update(update);
                            }
                            drop(in_tx.send(AcpIncoming::Update(params)));
                        } else {
                            tracing::debug!(method = %method, "ignoring unknown ACP notification");
                        }
                    }
                    AcpFrame::Response(response) => {
                        let AcpResponse { id, payload } = response;
                        if let Some(resp_id) = id
                            && let Ok(mut guard) = reader_pending.lock()
                            && let PendingResponses::Open(requests) = &mut *guard
                            && let Some(PendingResponse {
                                reply, selection, ..
                            }) = requests.remove(&resp_id)
                        {
                            if let Some(err_obj) = payload.get("error") {
                                let code = err_obj
                                    .get("code")
                                    .and_then(Value::as_i64)
                                    .unwrap_or(-32603);
                                let message = public_error_message(
                                    err_obj
                                        .get("message")
                                        .and_then(Value::as_str)
                                        .unwrap_or("ACP error"),
                                    &err_obj["data"],
                                    secrets.as_ref(),
                                    &launch,
                                );
                                let message = harness
                                    .and_then(|harness| harness.auth_error_message(code, &message))
                                    .map_or(message, str::to_owned);
                                let limit = harness
                                    .and_then(|harness| {
                                        harness.limit_signal(code, &err_obj["data"])
                                    })
                                    .map(Box::new);
                                drop(reply.send(Err(RejectedRequest {
                                    code,
                                    message,
                                    limit,
                                })));
                            } else {
                                let result = payload.get("result").cloned().unwrap_or(Value::Null);
                                if let Some(mut selection) = selection {
                                    if let SelectionUpdate::ConfigOptions(options) =
                                        &mut selection.update
                                    {
                                        *options = result["configOptions"].clone();
                                        if !options.is_array() {
                                            drop(reply.send(Err(RejectedRequest {
                                                code: -32603,
                                                message: "missing ACP configOptions".into(),
                                                limit: None,
                                            })));
                                            continue;
                                        }
                                    }
                                    drop(in_tx.send(AcpIncoming::SelectionChanged(selection)));
                                }
                                drop(reply.send(Ok(result)));
                            }
                        }
                    }
                }
            }

            {
                let mut guard = reader_pending
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                *guard = PendingResponses::Closed;
            }
            drop(in_tx.send(AcpIncoming::Exited));
        });

        Ok((
            Self {
                next_id: AtomicI64::new(1),
                input_limit,
                outbound: out_tx,
                pending,
                incoming,
                process,
                stderr,
                #[cfg(windows)]
                job: StdMutex::new(Some(job)),
            },
            in_rx,
        ))
    }

    async fn request(
        &self,
        method: &'static str,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, AcpError> {
        self.request_with_selection(method, params, timeout, None)
            .await
    }

    fn remove_pending(&self, id: i64) {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let PendingResponses::Open(requests) = &mut *pending {
            requests.remove(&id);
        }
    }

    async fn request_with_selection(
        &self,
        method: &'static str,
        params: Value,
        timeout: Option<Duration>,
        selection: Option<SelectionChange>,
    ) -> Result<Value, AcpError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self
                .pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let PendingResponses::Open(requests) = &mut *pending else {
                return Err(AcpError::Closed { method });
            };
            requests.insert(
                id,
                PendingResponse {
                    method,
                    reply: tx,
                    selection,
                },
            );
        }

        let payload = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .map_err(|err| AcpError::Write(err.to_string()))?;

        if let Err(error) = check_input_line(&payload, self.input_limit) {
            self.remove_pending(id);
            return Err(error);
        }
        if self.outbound.send(payload).is_err() {
            self.remove_pending(id);
            return Err(AcpError::Closed { method });
        }

        let response = match timeout {
            Some(dur) => {
                if let Ok(res) = tokio::time::timeout(dur, rx).await {
                    res
                } else {
                    self.remove_pending(id);
                    return Err(AcpError::Timeout {
                        method,
                        secs: dur.as_secs(),
                    });
                }
            }
            None => rx.await,
        };

        match response {
            Ok(Ok(val)) => Ok(val),
            Ok(Err(RejectedRequest {
                code,
                message,
                limit,
            })) => Err(AcpError::Rpc {
                method,
                code,
                message,
                limit,
            }),
            Err(_) => Err(AcpError::Closed { method }),
        }
    }

    fn notify(&self, method: &str, params: &Value) -> Result<(), AcpError> {
        let payload = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }))
        .map_err(|err| AcpError::Write(err.to_string()))?;
        check_input_line(&payload, self.input_limit)?;
        self.outbound
            .send(payload)
            .map_err(|_| AcpError::Write("ACP stdin channel closed".to_owned()))
    }

    /// Runs ACP `initialize` and returns whether `agentCapabilities.loadSession` is advertised.
    pub(crate) async fn initialize(&self) -> Result<bool, AcpError> {
        let result = self
            .request(
                "initialize",
                json!({
                    "protocolVersion": 1,
                    "clientCapabilities": {"plan": {}},
                    "clientInfo": {
                        "name": "zaino-daemon",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }),
                Some(ACP_HANDSHAKE_TIMEOUT),
            )
            .await?;
        let supports_load = result
            .get("agentCapabilities")
            .and_then(|caps| caps.get("loadSession"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        Ok(supports_load)
    }

    /// Creates an ACP Session and returns its ID and advertised selections.
    /// The caller translates the ACP payload into Session metadata.
    pub(crate) async fn new_session(
        &self,
        cwd: &Path,
        metadata: &Value,
        system_prompt: Option<&str>,
        mcp_servers: &[Value],
        model: Option<&str>,
    ) -> Result<(String, Value), AcpError> {
        let mut params = json!({"cwd": cwd.display().to_string(), "mcpServers": mcp_servers});
        if !metadata.is_null() {
            params["_meta"] = metadata.clone();
        }
        if let Some(text) = system_prompt.filter(|text| !text.is_empty()) {
            params["systemPrompt"] = json!({
                "mode": "append",
                "content": [{ "type": "text", "text": text }]
            });
        }
        let mut result = self
            .request("session/new", params, Some(ACP_HANDSHAKE_TIMEOUT))
            .await?;
        let id = result
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| AcpError::InvalidResponse {
                method: "session/new",
                detail: "missing `sessionId` string".to_owned(),
            })?;
        if let Some(model) = model {
            self.select_initial_model(&id, &mut result, model).await?;
        }
        Ok((id, result))
    }

    /// Reapplies selections stored on a resumed Session after `session/load` advertised defaults.
    /// Returns warnings for selections the Harness no longer offers; those keep the advertised default.
    pub(crate) async fn restore_selections(
        &self,
        agent_session_id: &str,
        stored: &[(SelectionKind, String)],
        advertised: &mut Value,
    ) -> Result<Vec<String>, AcpError> {
        let mut warnings = Vec::new();
        for (kind, stored) in stored {
            if let Some(warning) = self
                .restore_selection(agent_session_id, *kind, stored, advertised)
                .await?
            {
                warnings.push(warning);
            }
        }
        Ok(warnings)
    }

    async fn restore_selection(
        &self,
        agent_session_id: &str,
        kind: SelectionKind,
        stored: &str,
        advertised: &mut Value,
    ) -> Result<Option<String>, AcpError> {
        let parsed = if advertised["configOptions"].is_array() {
            kind.config_option(&advertised["configOptions"])
                .map(|(id, selection)| (Some(id), selection))
        } else {
            kind.advertised(advertised)
                .map(|selection| (None, selection))
        };
        let Some((config_id, selection)) = parsed else {
            return Ok(None);
        };
        if selection.current_id == stored || selection.available.is_empty() {
            return Ok(None);
        }
        if !selection.available.iter().any(|option| option.id == stored) {
            return Ok(Some(unavailable_warning(
                kind,
                stored,
                &selection.current_id,
            )));
        }
        let (method, params, update) =
            kind.request(agent_session_id, stored.to_owned(), config_id.as_deref(), 0);
        let (applied, _) = oneshot::channel();
        let reply = match self
            .request_with_selection(
                method,
                params,
                Some(ACP_HANDSHAKE_TIMEOUT),
                Some(SelectionChange { update, applied }),
            )
            .await
        {
            Ok(reply) => reply,
            Err(AcpError::Rpc { .. }) => {
                return Ok(Some(unavailable_warning(
                    kind,
                    stored,
                    &selection.current_id,
                )));
            }
            Err(err) => return Err(err),
        };
        if config_id.is_some() {
            let options = reply["configOptions"].clone();
            if kind
                .config_option(&options)
                .is_none_or(|(_, selected)| selected.current_id != stored)
            {
                return Ok(Some(unavailable_warning(
                    kind,
                    stored,
                    &selection.current_id,
                )));
            }
            advertised["configOptions"] = options;
        } else {
            let (section, current_key, _, _) = kind.advertised_keys();
            let Some(advertised_section) =
                advertised.get_mut(section).and_then(Value::as_object_mut)
            else {
                return Err(AcpError::InvalidResponse {
                    method: "session/load",
                    detail: format!("missing advertised {} section", kind.name()),
                });
            };
            advertised_section.insert(current_key.to_owned(), json!(stored));
        }
        Ok(None)
    }

    async fn select_initial_model(
        &self,
        id: &str,
        setup: &mut Value,
        model: &str,
    ) -> Result<(), AcpError> {
        let kind = SelectionKind::Model;
        let (config_id, selection) = if setup["configOptions"].is_array() {
            kind.config_option(&setup["configOptions"])
                .map(|(id, selection)| (Some(id), selection))
        } else {
            kind.advertised(setup).map(|selection| (None, selection))
        }
        .ok_or_else(|| AcpError::InvalidResponse {
            method: "session/new",
            detail: format!("Harness did not advertise model `{model}`"),
        })?;
        if selection.current_id == model {
            return Ok(());
        }
        if !selection.available.iter().any(|option| option.id == model) {
            return Err(AcpError::InvalidResponse {
                method: "session/new",
                detail: format!("Harness did not advertise model `{model}`"),
            });
        }
        // Keep the acknowledgement ordered after earlier startup updates.
        // The Session pump will apply it once the record is published.
        let (method, params, update) = kind.request(id, model.to_owned(), config_id.as_deref(), 0);
        let (applied, _) = oneshot::channel();
        let mut reply = self
            .request_with_selection(
                method,
                params,
                Some(ACP_HANDSHAKE_TIMEOUT),
                Some(SelectionChange { update, applied }),
            )
            .await?;
        if config_id.is_some() {
            let options = reply["configOptions"].take();
            if kind
                .config_option(&options)
                .is_none_or(|(_, selected)| selected.current_id != model)
            {
                return Err(AcpError::InvalidResponse {
                    method,
                    detail: format!("Harness did not select model `{model}`"),
                });
            }
            setup["configOptions"] = options;
        } else {
            setup["models"]["currentModelId"] = json!(model);
        }
        Ok(())
    }

    /// Resumes an existing ACP session via `session/load`.
    pub(crate) async fn load_session(
        &self,
        agent_session_id: &str,
        cwd: &Path,
        metadata: &Value,
        system_prompt: Option<&str>,
        mcp_servers: &[Value],
    ) -> Result<Value, AcpError> {
        let mut params = json!({
            "sessionId": agent_session_id,
            "cwd": cwd.display().to_string(),
            "mcpServers": mcp_servers
        });
        if !metadata.is_null() {
            params["_meta"] = metadata.clone();
        }
        if let Some(text) = system_prompt.filter(|text| !text.is_empty()) {
            params["systemPrompt"] = json!({
                "mode": "append",
                "content": [{ "type": "text", "text": text }]
            });
        }
        self.request("session/load", params, Some(ACP_HANDSHAKE_TIMEOUT))
            .await
    }

    pub(crate) async fn switch_selection(
        &self,
        agent_session_id: &str,
        kind: SelectionKind,
        id: String,
        config_id: Option<String>,
        reported_before: u64,
    ) -> Result<SessionDto, AcpError> {
        let (method, params, update) =
            kind.request(agent_session_id, id, config_id.as_deref(), reported_before);
        let (applied, committed) = oneshot::channel();
        self.request_with_selection(
            method,
            params,
            Some(ACP_HANDSHAKE_TIMEOUT),
            Some(SelectionChange { update, applied }),
        )
        .await?;
        committed.await.map_err(|_| AcpError::Closed { method })
    }

    /// Sends `session/prompt` and returns the ACP `stopReason`.
    pub(crate) async fn prompt(
        &self,
        agent_session_id: &str,
        text: &str,
        paths: &[super::PromptResource],
    ) -> Result<String, AcpError> {
        let send = |blocks: Vec<Value>| {
            self.request(
                "session/prompt",
                json!({
                    "sessionId":agent_session_id, "prompt":blocks
                }),
                None,
            )
        };
        let mut blocks = Vec::new();
        let mut offset = 0;
        for super::PromptResource { selected, uri } in paths {
            if offset < selected.start {
                blocks.push(json!({"type":"text","text":&text[offset..selected.start]}));
            }
            blocks.push(json!({"type":"resource_link","name":selected.path,"uri":uri.as_str()}));
            offset = selected.start + selected.path.len();
        }
        if offset < text.len() || blocks.is_empty() {
            blocks.push(json!({"type":"text","text":&text[offset..]}));
        }
        // Retry only on explicit invalid params. Transport errors leave the
        // outcome of a turn unknown.
        let result = match send(blocks).await {
            Err(AcpError::Rpc { code: -32602, .. }) if offset > 0 => {
                send(vec![json!({"type":"text","text":text})]).await
            }
            other => other,
        };
        // The reader queues updates before resolving the response. Drain those
        // updates before recording TurnCompleted, even on a multithreaded runtime.
        let (done, flushed) = oneshot::channel();
        if self.incoming.send(AcpIncoming::Flush(done)).is_ok() {
            let notice = flushed.await.map_err(|_| AcpError::Closed {
                method: "session/prompt",
            })?;
            if let Some(failure) = notice
                && result
                    .as_ref()
                    .is_ok_and(|value| value["stopReason"] == "end_turn")
            {
                return Err(AcpError::Turn(Box::new(failure)));
            }
        }
        Ok(result?
            .get("stopReason")
            .and_then(Value::as_str)
            .unwrap_or("end_turn")
            .to_owned())
    }

    /// Sends `session/cancel` notification for an active turn.
    pub(crate) fn cancel(&self, agent_session_id: &str) -> Result<(), AcpError> {
        self.notify(
            "session/cancel",
            &json!({
                "sessionId": agent_session_id
            }),
        )
    }

    /// Closes the Windows Job Object, terminating every process the Session started.
    #[cfg(windows)]
    fn close_job(&self) {
        let job = self
            .job
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        drop(job);
    }

    /// Waits for the child process to exit (reaping it).
    ///
    /// On Unix a Harness that exits by itself leaves its background process
    /// group alive, as before. Only [`Self::kill_and_reap`] (Archive, Daemon
    /// shutdown or failed start) or dropping an unreaped client signals it. On
    /// Windows closing the Job Object after the leader exits also stops leftover
    /// descendants.
    pub(crate) async fn wait_exit(&self) -> (Option<ExitStatus>, String) {
        let wait = self.process.wait_leader();
        tokio::pin!(wait);
        let deadline = tokio::time::sleep(STDOUT_CLOSE_GRACE);
        tokio::pin!(deadline);
        let status = tokio::select! {
            status = wait.as_mut() => status,
            () = deadline.as_mut() => {
                tracing::warn!(
                    grace_ms = STDOUT_CLOSE_GRACE.as_millis(),
                    "ACP stdout closed while the process kept running; stopping it"
                );
                #[cfg(unix)]
                self.process.kill_process_group();
                #[cfg(windows)]
                self.close_job();
                wait.await
            }
        };
        #[cfg(windows)]
        self.close_job();
        let tail = if status.is_some_and(|s| !s.success()) {
            self.stderr.finish().await
        } else {
            String::new()
        };
        (status, tail)
    }

    /// Kills and reaps the ACP subprocess and its process tree.
    pub(crate) async fn kill_and_reap(&self) -> Option<ExitStatus> {
        // Closing the job first terminates every descendant the Session started,
        // including when the direct child was already reaped.
        #[cfg(windows)]
        self.close_job();
        #[cfg(unix)]
        self.process.kill_process_group();
        let mut child = self.process.take_child()?;
        let state = Arc::clone(&self.process.state);
        tokio::task::spawn_blocking(move || {
            if let Err(err) = child.kill() {
                tracing::debug!(?err, "failed to kill ACP child");
            }
            match reap(&mut child, &state) {
                Ok(status) => Some(status),
                Err(err) => {
                    tracing::debug!(error = %err, "failed to wait on ACP child");
                    None
                }
            }
        })
        .await
        .unwrap_or_else(|err| {
            tracing::debug!(error = %err, "ACP kill task failed");
            None
        })
    }
}

impl Drop for AcpClient {
    fn drop(&mut self) {
        #[cfg(windows)]
        self.close_job();
        #[cfg(unix)]
        self.process.kill_process_group();
        let Some(mut child) = self.process.take_child() else {
            return;
        };
        if let Err(err) = child.kill() {
            tracing::debug!(?err, "failed to kill ACP child on drop");
        }
        if let Err(err) = reap(&mut child, &self.process.state) {
            tracing::debug!(?err, "failed to reap ACP child on drop");
        }
    }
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
mod tests {
    use super::*;
    use anyhow::Context as _;
    use std::io::{BufRead as _, BufReader};
    use std::os::unix::process::CommandExt as _;
    use std::time::Duration;

    #[test]
    fn error_text_data_follows_the_general_message() {
        let launch = zaino_config::SecretMap::new();
        assert_eq!(
            public_error_message(
                "Internal error",
                &json!("Mode plan is not allowed"),
                None,
                &launch,
            ),
            "Internal error: Mode plan is not allowed"
        );
    }

    #[test]
    fn error_detail_with_secret_pattern_is_dropped() {
        let launch = zaino_config::SecretMap::new();
        let bearer = "Authorization: Bearer synthetic-bearer-value-1234567890";
        let long = format!("{} {bearer}", "a".repeat(MAX_ERROR_DETAIL_CHARS));
        for detail in [bearer.to_owned(), long] {
            for data in [json!(detail), json!({"details": detail})] {
                assert_eq!(
                    public_error_message("Internal error", &data, None, &launch),
                    "Internal error",
                    "{data}"
                );
            }
        }
    }

    #[test]
    fn error_details_text_follows_the_general_message() {
        let launch = zaino_config::SecretMap::new();
        assert_eq!(
            public_error_message(
                "Internal error",
                &json!({"details": "Mode plan is not allowed", "hidden": "not shown"}),
                None,
                &launch,
            ),
            "Internal error: Mode plan is not allowed"
        );
    }

    #[test]
    fn error_data_without_text_is_not_shown() {
        let launch = zaino_config::SecretMap::new();
        for data in [
            json!({"details": {"text": "nested"}}),
            json!({"details": 42}),
            json!({"message": "wrong field"}),
            json!({"details": "   "}),
            json!("\u{1b}"),
            json!(["details"]),
            Value::Null,
        ] {
            assert_eq!(
                public_error_message("Internal error", &data, None, &launch),
                "Internal error",
                "{data}"
            );
        }
    }

    #[test]
    fn error_details_secret_replaces_the_full_message() {
        let mut secrets = zaino_config::SecretMap::new();
        secrets.insert_env(
            "SYNTHETIC_TOKEN".to_owned(),
            "synthetic-secret-value".to_owned(),
        );
        let launch = zaino_config::SecretMap::new();
        for (message, data) in [
            (
                "Internal error",
                json!({"details": "denied for synthetic-secret-value"}),
            ),
            ("failed with synthetic-secret-value", Value::Null),
        ] {
            assert_eq!(
                public_error_message(message, &data, Some(&secrets), &launch),
                "ACP error contained a local configuration value"
            );
        }
    }

    #[test]
    fn error_detail_secret_near_the_limit_replaces_the_full_message() {
        let mut secrets = zaino_config::SecretMap::new();
        secrets.insert_env(
            "SYNTHETIC_TOKEN".to_owned(),
            "synthetic-secret-value".to_owned(),
        );
        let launch = zaino_config::SecretMap::new();
        let detail = format!("{}synthetic-secret-value", "a".repeat(190));
        let text = public_error_message(
            "Internal error",
            &json!({"details": detail}),
            Some(&secrets),
            &launch,
        );
        assert_eq!(text, "ACP error contained a local configuration value");
    }

    #[test]
    fn error_details_are_bounded_and_remove_control_characters() {
        let launch = zaino_config::SecretMap::new();
        let long = format!("start\u{1b}[2J\n{}", "é".repeat(300));
        let expected_detail: String = format!("start[2J{}", "é".repeat(300))
            .chars()
            .take(MAX_ERROR_DETAIL_CHARS)
            .collect();
        let text = public_error_message("Internal error", &json!(long), None, &launch);
        assert_eq!(text, format!("Internal error: {expected_detail}"));
        assert!(!text.contains(char::is_control), "{text}");
        assert_eq!(
            text.strip_prefix("Internal error: ")
                .map(|detail| detail.chars().count()),
            Some(MAX_ERROR_DETAIL_CHARS)
        );
    }

    fn spawn_group_leader(script: &str) -> std::io::Result<Child> {
        Command::new("sh")
            .args(["-c", script])
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
    }

    fn alive(pid: i32) -> bool {
        !matches!(
            nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None),
            Err(nix::errno::Errno::ESRCH)
        )
    }

    fn kill_process(pid: i32) {
        let _kill_result = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(pid),
            nix::sys::signal::Signal::SIGKILL,
        );
    }

    #[test]
    fn oversized_response_unknown_rejects_pending_and_closes() {
        let (reply, mut response) = oneshot::channel();
        let pending: SharedPendingResponses =
            Arc::new(StdMutex::new(PendingResponses::Open(HashMap::from([(
                7,
                PendingResponse {
                    method: "session/prompt",
                    reply,
                    selection: None,
                },
            )]))));
        let (outbound, _outbound_rx) = mpsc::unbounded_channel();
        let prefix =
            br#"{"jsonrpc":"2.0","id":"unknown-7","result":{"stopReason":"end_turn","padding":""#;
        assert!(settle_oversized_line(
            lines::classify_json_rpc_prefix(prefix),
            lines::MAX_LINE_BYTES + 1,
            &pending,
            &outbound,
        ));
        assert!(
            matches!(
                &*pending.lock().unwrap(),
                PendingResponses::Open(requests) if requests.is_empty()
            ),
            "pending request remained after an unknown oversized response"
        );
        assert!(
            matches!(
                response.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Closed)
            ),
            "waiting request was not rejected"
        );
    }

    #[tokio::test]
    async fn checks_encoded_line_before_sending() -> anyhow::Result<()> {
        let spec = AcpLaunchSpec {
            program: "sh".into(),
            args: vec!["-c".into(), "cat >/dev/null".into()],
            env: std::collections::BTreeMap::new(),
            remove_env: Vec::new(),
        };
        let (client, _incoming) = AcpClient::spawn(
            &spec,
            Path::new("."),
            None,
            zaino_harness::Harness::ALL
                .into_iter()
                .find(|h| h.acp_input_limit().is_some()),
        )?;
        let err = client
            .request(
                "session/prompt",
                serde_json::json!({"text":"\n".repeat(16*1024*1024)}),
                Some(Duration::from_secs(2)),
            )
            .await
            .err()
            .context("expected refusal")?;
        assert!(err.to_string().contains("31 MiB"), "{err}");
        Ok(())
    }

    /// A request after the reader ends must return `Closed` without waiting for a reply.
    #[tokio::test]
    async fn request_after_reader_end_returns_closed() -> anyhow::Result<()> {
        let spec = AcpLaunchSpec {
            program: "sh".into(),
            args: vec!["-c".to_owned(), "exit 0".to_owned()],
            env: std::collections::BTreeMap::new(),
            remove_env: Vec::new(),
        };
        let (client, mut incoming) = AcpClient::spawn(&spec, Path::new("."), None, None)?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let msg = tokio::time::timeout_at(deadline, incoming.recv())
                .await
                .context("reader did not end")?
                .context("ACP incoming channel closed")?;
            if matches!(msg, AcpIncoming::Exited) {
                break;
            }
        }
        let result = tokio::time::timeout(
            Duration::from_millis(500),
            client.request("session/prompt", json!({}), None),
        )
        .await
        .context("request waited after the reader ended")?;
        assert!(matches!(
            result,
            Err(AcpError::Closed {
                method: "session/prompt"
            })
        ));
        Ok(())
    }

    /// A reaped leader's PID may already belong to another process group.
    #[tokio::test]
    async fn reaped_leader_is_not_signalled_with_its_process_group() -> anyhow::Result<()> {
        let mut leader = spawn_group_leader("trap '' HUP; sleep 60 >/dev/null 2>&1 & echo $!")?;
        let Some(stdout) = leader.stdout.take() else {
            anyhow::bail!("missing leader stdout");
        };
        let mut line = String::new();
        BufReader::new(stdout).read_line(&mut line)?;
        let background_pid: i32 = line.trim().parse()?;

        let process = AcpProcess::new(leader);
        assert!(process.wait_leader().await.is_some());
        process.kill_process_group();
        // Give a wrong killpg time to terminate the background sleep.
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            alive(background_pid),
            "signalled the process group of a reaped leader"
        );
        kill_process(background_pid);
        Ok(())
    }

    /// The wait must not keep the state lock, or the group could not be stopped.
    #[tokio::test]
    async fn waited_leader_group_is_signalled() -> anyhow::Result<()> {
        let process = Arc::new(AcpProcess::new(spawn_group_leader("sleep 60")?));
        let waiting = Arc::clone(&process);
        let waiter = tokio::spawn(async move { waiting.wait_leader().await });
        tokio::time::sleep(Duration::from_millis(100)).await;

        process.kill_process_group();
        let status = tokio::time::timeout(Duration::from_secs(5), waiter).await??;
        assert!(status.is_some_and(|status| !status.success()));
        assert!(
            process
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .reaped
        );
        Ok(())
    }

    /// The path for macOS, which also runs here.
    #[tokio::test]
    async fn sigchld_wait_reaps_a_killed_leader() -> anyhow::Result<()> {
        let process = AcpProcess::new(spawn_group_leader("sleep 60")?);
        let child = process
            .take_child()
            .ok_or_else(|| anyhow::anyhow!("missing leader child"))?;
        let waiter = tokio::spawn(reap_on_sigchld(child, Arc::clone(&process.state)));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!waiter.is_finished());

        process.kill_process_group();
        let status = tokio::time::timeout(Duration::from_secs(5), waiter).await???;
        assert!(!status.success());
        assert!(
            process
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .reaped
        );
        Ok(())
    }

    /// A taken child that is still being waited on keeps its group signallable.
    #[tokio::test]
    async fn taken_unreaped_leader_group_is_signalled() -> anyhow::Result<()> {
        let leader = spawn_group_leader("sleep 60")?;
        let process = AcpProcess::new(leader);
        let mut child = process
            .take_child()
            .ok_or_else(|| anyhow::anyhow!("missing leader child"))?;

        process.kill_process_group();
        let waiter = tokio::task::spawn_blocking(move || child.wait());
        let status = tokio::time::timeout(Duration::from_secs(5), waiter).await???;
        assert!(!status.success(), "leader survived its process-group kill");
        Ok(())
    }

    #[tokio::test]
    async fn stdout_close_stops_live_process() -> anyhow::Result<()> {
        let spec = AcpLaunchSpec {
            program: std::path::PathBuf::from("sh"),
            args: vec!["-c".to_owned(), "exec 1>&-; exec sleep 60".to_owned()],
            env: std::collections::BTreeMap::new(),
            remove_env: Vec::new(),
        };
        let (client, mut incoming) = AcpClient::spawn(&spec, Path::new("."), None, None)?;
        let exited = tokio::time::timeout(Duration::from_secs(5), incoming.recv())
            .await?
            .ok_or_else(|| anyhow::anyhow!("missing incoming message"))?;
        assert!(matches!(exited, AcpIncoming::Exited));
        let pid = i32::try_from(client.process.pid)?;
        let (status, _) = tokio::time::timeout(Duration::from_secs(5), client.wait_exit()).await?;
        assert!(status.is_some_and(|status| !status.success()), "{status:?}");
        assert!(!alive(pid), "process survived stdout close");
        Ok(())
    }
}
