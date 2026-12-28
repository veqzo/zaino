//! JSON-RPC 2.0 envelope types and standard error codes.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Wire protocol version constant required on every JSON-RPC 2.0 message.
pub const JSONRPC_VERSION: &str = "2.0";

/// Maximum WebSocket message / frame size accepted by the Daemon (1 MiB).
pub const MAX_FRAME_SIZE_BYTES: usize = 1024 * 1024;

/// WebSocket size limits that every receiver applies in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReceiverLimits {
    /// Largest WebSocket message a receiver accepts.
    pub max_message_size: usize,
    /// Largest WebSocket frame a receiver accepts.
    pub max_frame_size: usize,
}

impl ReceiverLimits {
    /// Returns true when a receiver with these limits accepts `bytes` bytes.
    #[must_use]
    pub const fn accepts(self, bytes: usize) -> bool {
        bytes <= self.max_message_size && bytes <= self.max_frame_size
    }
}

/// Returns the WebSocket message and frame limits shared by every receiver.
#[must_use]
pub const fn receiver_limits() -> ReceiverLimits {
    ReceiverLimits {
        max_message_size: MAX_FRAME_SIZE_BYTES,
        max_frame_size: MAX_FRAME_SIZE_BYTES,
    }
}

/// An encoded JSON-RPC message larger than [`MAX_FRAME_SIZE_BYTES`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameTooLarge {
    /// JSON-RPC method name or response label.
    pub method: String,
    /// Encoded JSON size in bytes.
    pub bytes: usize,
    /// Maximum frame size in bytes.
    pub limit: usize,
}

impl fmt::Display for FrameTooLarge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "frame for `{}` is too large: {} bytes exceeds the {} byte limit",
            self.method, self.bytes, self.limit
        )
    }
}

impl std::error::Error for FrameTooLarge {}

/// A JSON-RPC message that fits within [`MAX_FRAME_SIZE_BYTES`].
///
/// Only [`Frame::encode`] constructs a value, so every `Frame` passed to a
/// WebSocket sender has passed the size check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame(String);

impl Frame {
    /// Encodes `message` as compact JSON and checks it against
    /// [`MAX_FRAME_SIZE_BYTES`].
    ///
    /// `method` names the JSON-RPC method or response in [`FrameTooLarge`].
    pub fn encode<M: Serialize + ?Sized>(message: &M, method: &str) -> Result<Self, FrameTooLarge> {
        // Only JSON-RPC messages are valid input. Refuse a value that cannot
        // encode instead of letting an unchecked frame reach a socket.
        let Ok(encoded) = serde_json::to_string(message) else {
            return Err(FrameTooLarge {
                method: method.to_owned(),
                bytes: usize::MAX,
                limit: MAX_FRAME_SIZE_BYTES,
            });
        };
        if encoded.len() > MAX_FRAME_SIZE_BYTES {
            return Err(FrameTooLarge {
                method: method.to_owned(),
                bytes: encoded.len(),
                limit: MAX_FRAME_SIZE_BYTES,
            });
        }
        Ok(Self(encoded))
    }

    /// Returns the encoded JSON text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns the encoded JSON bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }

    /// Returns the encoded JSON size in bytes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Returns true when the encoded JSON text is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Consumes the frame and returns the encoded JSON text.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }

    /// Consumes the frame and returns the encoded JSON bytes.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.0.into_bytes()
    }
}

impl AsRef<str> for Frame {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl AsRef<[u8]> for Frame {
    fn as_ref(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

/// JSON-RPC 2.0 Parse error (`-32700`).
pub const PARSE_ERROR: i32 = -32700;
/// JSON-RPC 2.0 Invalid Request (`-32600`).
pub const INVALID_REQUEST: i32 = -32600;
/// JSON-RPC 2.0 Method not found (`-32601`).
pub const METHOD_NOT_FOUND: i32 = -32601;
/// JSON-RPC 2.0 Invalid params (`-32602`).
pub const INVALID_PARAMS: i32 = -32602;
/// JSON-RPC 2.0 Internal error (`-32603`).
pub const INTERNAL_ERROR: i32 = -32603;

/// Application error: client called an RPC method before `initialize`.
pub const NOT_INITIALIZED: i32 = -32001;
/// Application error: client protocol version is incompatible with the Daemon.
pub const INCOMPATIBLE_VERSION: i32 = -32002;
/// Application error: Daemon domain operation failed.
pub const DOMAIN_ERROR: i32 = -32003;
/// Application error: Store sync stopped on a git rebase conflict.
pub const SYNC_CONFLICT: i32 = -32004;
/// Application error: the Store git remote could not be reached.
pub const SYNC_REMOTE_UNREACHABLE: i32 = -32005;

/// Structured data stored in a [`SYNC_CONFLICT`] JSON-RPC error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncConflictErrorData {
    /// Store-relative paths that conflicted during the rebase.
    pub files: Vec<String>,
}

/// Structured data stored in a [`SYNC_REMOTE_UNREACHABLE`] JSON-RPC error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncRemoteUnreachableErrorData {
    /// Remote URL with embedded credentials redacted.
    pub remote: String,
    /// Trimmed git stderr detail.
    pub detail: String,
}

/// Structured error data returned by `config.import_file`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ImportFileErrorData {
    /// One or more Store destinations already exist with different content.
    DestinationExists {
        /// Store-relative paths that would change.
        store_paths: Vec<String>,
        /// Identifies the proposed Store changes.
        preview: String,
    },
    /// The overwrite confirmation does not cover every Store path that would change.
    UnconfirmedChanges {
        /// Store-relative paths that would change.
        store_paths: Vec<String>,
        /// Identifies the current proposed Store changes.
        preview: String,
    },
}

/// Registered Workspace whose pinned `--git-common-dir` matches a linked worktree being added.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchingWorkspaceRef {
    /// Registered Workspace ID.
    pub id: String,
    /// Registered Workspace path.
    pub path: String,
}

/// Structured error data returned by `workspace.add`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkspaceAddErrorData {
    /// Adding a linked worktree requires confirming its resolved Git common directory.
    ConfirmCommonDir {
        /// Canonical `--git-common-dir` resolved for the linked worktree.
        common_dir: String,
        /// Canonical `--git-dir` resolved for the linked worktree.
        git_dir: String,
        /// Canonical workspace checkout path.
        path: String,
        /// Human-readable reason confirmation is required.
        reason: String,
        /// Registered Workspace whose pinned common directory matches, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        matches_workspace: Option<MatchingWorkspaceRef>,
    },
}

/// JSON-RPC 2.0 request identifier (string or integer).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RequestId {
    /// String identifier.
    String(String),
    /// Integer identifier.
    Number(i64),
}

/// Incoming JSON-RPC 2.0 request envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcRequest {
    /// Must equal `"2.0"`.
    pub jsonrpc: String,
    /// Request identifier (`None` only for notifications).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<RequestId>,
    /// RPC method name.
    pub method: String,
    /// Optional structured parameters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

/// Outgoing JSON-RPC 2.0 response envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcResponse {
    /// Always `"2.0"`.
    pub jsonrpc: String,
    /// Matching request identifier, or `None` when parsing the request failed.
    pub id: Option<RequestId>,
    /// Successful result payload.
    #[serde(
        default,
        deserialize_with = "present_result",
        skip_serializing_if = "Option::is_none"
    )]
    pub result: Option<Value>,
    /// Error payload on failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

fn present_result<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

impl JsonRpcResponse {
    /// Builds a successful JSON-RPC 2.0 response.
    pub fn ok(id: RequestId, result: Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: Some(id),
            result: Some(result),
            error: None,
        }
    }

    /// Builds a JSON-RPC 2.0 error response.
    pub fn err(id: Option<RequestId>, error: JsonRpcError) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id,
            result: None,
            error: Some(error),
        }
    }
}

/// JSON-RPC 2.0 error object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcError {
    /// Numeric error code.
    pub code: i32,
    /// Short human-readable error message.
    pub message: String,
    /// Optional structured error details.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl JsonRpcError {
    /// Creates a new JSON-RPC error without extra data.
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    /// Creates a `-32700` Parse error.
    pub fn parse_error(message: impl Into<String>) -> Self {
        Self::new(PARSE_ERROR, message)
    }

    /// Creates a `-32600` Invalid Request error.
    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(INVALID_REQUEST, message)
    }

    /// Creates a `-32601` Method not found error.
    pub fn method_not_found(method: &str) -> Self {
        Self::new(METHOD_NOT_FOUND, format!("method `{method}` not found"))
    }

    /// Creates a `-32602` Invalid params error.
    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(INVALID_PARAMS, message)
    }

    /// Creates a `-32603` Internal error.
    pub fn internal_error(message: impl Into<String>) -> Self {
        Self::new(INTERNAL_ERROR, message)
    }

    /// Creates a `-32001` Not initialized error.
    pub fn not_initialized() -> Self {
        Self::new(
            NOT_INITIALIZED,
            "connection must call `initialize` before invoking other methods",
        )
    }

    /// Creates a `-32002` Incompatible version error.
    pub fn incompatible_version(client: u32, daemon: u32) -> Self {
        Self::new(
            INCOMPATIBLE_VERSION,
            format!("incompatible protocol version: client={client}, daemon={daemon}"),
        )
    }

    /// Creates a `-32003` Domain error.
    pub fn domain_error(message: impl Into<String>) -> Self {
        Self::new(DOMAIN_ERROR, message)
    }

    /// Creates a `-32004` sync rebase-conflict error with structured file data.
    #[expect(
        clippy::expect_used,
        reason = "serializing a plain tuple struct cannot fail"
    )]
    pub fn sync_conflict(files: &[String]) -> Self {
        let data = serde_json::to_value(SyncConflictErrorData {
            files: files.to_vec(),
        })
        .expect("sync conflict error data: plain struct serialization cannot fail");
        Self {
            code: SYNC_CONFLICT,
            message: "sync aborted due to rebase conflict".to_owned(),
            data: Some(data),
        }
    }

    /// Creates a `-32005` sync remote-unreachable error with structured detail.
    #[expect(
        clippy::expect_used,
        reason = "serializing a plain tuple struct cannot fail"
    )]
    pub fn sync_remote_unreachable(remote: impl Into<String>, detail: impl Into<String>) -> Self {
        let data = serde_json::to_value(SyncRemoteUnreachableErrorData {
            remote: remote.into(),
            detail: detail.into(),
        })
        .expect("sync remote error data: plain struct serialization cannot fail");
        Self {
            code: SYNC_REMOTE_UNREACHABLE,
            message: "git remote is unreachable".to_owned(),
            data: Some(data),
        }
    }

    /// Creates an `INVALID_PARAMS` error for an import destination that already exists.
    #[expect(clippy::expect_used, reason = "serializing a plain enum cannot fail")]
    pub fn import_destination_exists(store_paths: &[String], preview: String) -> Self {
        let data = serde_json::to_value(ImportFileErrorData::DestinationExists {
            store_paths: store_paths.to_vec(),
            preview,
        })
        .expect("import error data: plain enum serialization cannot fail");
        Self {
            code: INVALID_PARAMS,
            message: "Store destination already exists".to_owned(),
            data: Some(data),
        }
    }

    /// Creates an `INVALID_PARAMS` error when the Client confirmation is missing or stale.
    #[expect(clippy::expect_used, reason = "serializing a plain enum cannot fail")]
    pub fn import_unconfirmed_changes(store_paths: &[String], preview: String) -> Self {
        let data = serde_json::to_value(ImportFileErrorData::UnconfirmedChanges {
            store_paths: store_paths.to_vec(),
            preview,
        })
        .expect("import error data: plain enum serialization cannot fail");
        Self {
            code: INVALID_PARAMS,
            message: "Import changes need confirmation".to_owned(),
            data: Some(data),
        }
    }

    /// Creates a `DOMAIN_ERROR` when `workspace.add` requires confirmation of
    /// the resolved Git common directory for a linked worktree.
    #[expect(clippy::expect_used, reason = "serializing a plain enum cannot fail")]
    pub fn workspace_confirm_common_dir(
        common_dir: String,
        git_dir: String,
        path: String,
        reason: String,
        matches_workspace: Option<MatchingWorkspaceRef>,
    ) -> Self {
        let data = serde_json::to_value(WorkspaceAddErrorData::ConfirmCommonDir {
            common_dir,
            git_dir,
            path,
            reason: reason.clone(),
            matches_workspace,
        })
        .expect("workspace add error data: plain enum serialization cannot fail");
        Self {
            code: DOMAIN_ERROR,
            message: reason,
            data: Some(data),
        }
    }
}

/// Client notification that stops one of its open requests. `session.create` then
/// leaves no Session. A Daemon that does not know it ignores it.
pub const METHOD_REQUEST_CANCEL: &str = "request.cancel";

/// Parameters of [`METHOD_REQUEST_CANCEL`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CancelRequestParams {
    /// ID of the request to stop.
    pub id: RequestId,
}

/// Longest time the Daemon spends on one `session.create`. A Client waits longer.
pub const SESSION_START_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Longest time the Daemon spends on one ACP handshake request (`initialize`,
/// `session/new`, `session/load`, or restoring a stored selection).
pub const ACP_HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Worst-case ACP handshake time for a full Session resume (`initialize`,
/// `session/load`, and restoring both model and mode). A Client waiting on
/// `session.prompt` adds headroom above this limit.
pub const SESSION_RESUME_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(ACP_HANDSHAKE_TIMEOUT.as_secs() * 4);

/// Interval between Daemon WebSocket heartbeat pings.
pub const WS_PING_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

/// Longest time a WebSocket peer may stay quiet before it is closed.
pub const WS_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

// A quiet peer must receive at least one ping before the read limit can close it.
const _: () = assert!(WS_READ_TIMEOUT.as_secs() >= 2 * WS_PING_INTERVAL.as_secs());

/// Outgoing server-push JSON-RPC 2.0 notification envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcNotification {
    /// Always `"2.0"`.
    pub jsonrpc: String,
    /// Notification method name.
    pub method: String,
    /// Optional structured notification payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

impl JsonRpcNotification {
    /// Builds a JSON-RPC 2.0 notification with the given method and payload.
    pub fn new(method: impl Into<String>, params: Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            method: method.into(),
            params: Some(params),
        }
    }
}

#[cfg(test)]
mod frame_tests {
    use super::{
        Frame, FrameTooLarge, JsonRpcResponse, MAX_FRAME_SIZE_BYTES, ReceiverLimits, RequestId,
        receiver_limits,
    };

    fn response_of_size(bytes: usize) -> JsonRpcResponse {
        let empty = JsonRpcResponse::ok(RequestId::Number(1), serde_json::json!({"blob": ""}));
        let base = serde_json::to_string(&empty)
            .expect("encode empty response")
            .len();
        assert!(bytes >= base, "target size smaller than the envelope");
        JsonRpcResponse::ok(
            RequestId::Number(1),
            serde_json::json!({"blob": "a".repeat(bytes - base)}),
        )
    }

    #[test]
    fn frame_encode_accepts_the_limit_and_reports_one_byte_more() {
        let response = response_of_size(MAX_FRAME_SIZE_BYTES);
        let frame = Frame::encode(&response, "session.prompt").expect("frame at the limit");
        assert_eq!(frame.len(), MAX_FRAME_SIZE_BYTES);

        let oversized = response_of_size(MAX_FRAME_SIZE_BYTES + 1);
        assert_eq!(
            Frame::encode(&oversized, "session.prompt"),
            Err(FrameTooLarge {
                method: "session.prompt".to_owned(),
                bytes: MAX_FRAME_SIZE_BYTES + 1,
                limit: MAX_FRAME_SIZE_BYTES,
            })
        );
    }

    #[test]
    fn receiver_limits_match_the_shared_frame_limit() {
        let limits = receiver_limits();
        assert_eq!(
            limits,
            ReceiverLimits {
                max_message_size: MAX_FRAME_SIZE_BYTES,
                max_frame_size: MAX_FRAME_SIZE_BYTES,
            }
        );
        assert!(limits.accepts(MAX_FRAME_SIZE_BYTES));
        assert!(!limits.accepts(MAX_FRAME_SIZE_BYTES + 1));
    }
}

#[cfg(test)]
mod tests {
    use super::{
        INVALID_PARAMS, ImportFileErrorData, JsonRpcError, SYNC_CONFLICT, SYNC_REMOTE_UNREACHABLE,
        SyncConflictErrorData, SyncRemoteUnreachableErrorData,
    };

    #[test]
    fn sync_error_helpers_carry_structured_data() {
        let conflict = JsonRpcError::sync_conflict(&["rules/a.md".to_owned()]);
        assert_eq!(conflict.code, SYNC_CONFLICT);
        let data: SyncConflictErrorData =
            serde_json::from_value(conflict.data.expect("data")).expect("conflict data");
        assert_eq!(data.files, ["rules/a.md"]);

        let remote = JsonRpcError::sync_remote_unreachable("git@example.com:zaino.git", "boom");
        assert_eq!(remote.code, SYNC_REMOTE_UNREACHABLE);
        let data: SyncRemoteUnreachableErrorData =
            serde_json::from_value(remote.data.expect("data")).expect("remote data");
        assert_eq!(data.detail, "boom");
    }

    #[test]
    fn import_destination_exists_carries_structured_paths() {
        let error = JsonRpcError::import_destination_exists(
            &["settings.toml".to_owned()],
            "preview-id".to_owned(),
        );
        assert_eq!(error.code, INVALID_PARAMS);
        let data: ImportFileErrorData =
            serde_json::from_value(error.data.expect("data")).expect("import error data");
        assert_eq!(
            data,
            ImportFileErrorData::DestinationExists {
                store_paths: vec!["settings.toml".to_owned()],
                preview: "preview-id".to_owned(),
            }
        );
    }

    #[test]
    fn import_unconfirmed_changes_carries_structured_paths() {
        let error = JsonRpcError::import_unconfirmed_changes(
            &["mcp/second.toml".to_owned()],
            "preview-id".to_owned(),
        );
        assert_eq!(error.code, INVALID_PARAMS);
        let data: ImportFileErrorData =
            serde_json::from_value(error.data.expect("data")).expect("import error data");
        assert_eq!(
            data,
            ImportFileErrorData::UnconfirmedChanges {
                store_paths: vec!["mcp/second.toml".to_owned()],
                preview: "preview-id".to_owned(),
            }
        );
    }
}
