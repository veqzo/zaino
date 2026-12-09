//! JSON-RPC 2.0 envelope types and standard error codes.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Wire protocol version constant required on every JSON-RPC 2.0 message.
pub const JSONRPC_VERSION: &str = "2.0";

/// Maximum WebSocket message / frame size accepted by the Daemon (1 MiB).
pub const MAX_FRAME_SIZE_BYTES: usize = 1024 * 1024;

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    /// Error payload on failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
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
}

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
