//! Stateless MCP over loopback HTTP. Each POST authenticates one live Session.
use std::convert::Infallible;
use std::net::SocketAddr;
use std::time::Duration;

use http::{Method, Request, Response, StatusCode, header};
use http_body_util::{BodyExt as _, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::task::JoinSet;

use super::handlers::ServerState;

#[tokio::test]
async fn retries_failed_accept() {
    let mut attempts = 0;
    let accepted = accept_with_retry(|| {
        attempts += 1;
        std::future::ready(if attempts == 1 {
            Err(std::io::ErrorKind::ConnectionAborted.into())
        } else {
            Ok(42)
        })
    })
    .await;
    assert_eq!(accepted, 42);
}

async fn accept_with_retry<T, F: Future<Output = std::io::Result<T>>>(
    mut accept: impl FnMut() -> F,
) -> T {
    loop {
        match accept().await {
            Ok(connection) => return connection,
            Err(err) => {
                tracing::warn!(%err, "MCP accept failed");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

pub(super) async fn serve(listener: TcpListener, endpoint: SocketAddr, state: ServerState) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            () = state.shutdown.cancelled() => break,
            Some(result) = connections.join_next(), if !connections.is_empty() => {
                if let Err(err) = result { tracing::warn!(%err,"MCP task failed"); }
            }
            (stream, _) = accept_with_retry(|| listener.accept()), if connections.len() < 32 => {
                let state = state.clone();
                connections.spawn(async move {
                    let service = service_fn(|request| async {
                        Ok::<_,Infallible>(handle(&state, endpoint, request).await)
                    });
                    if let Err(err) = http1::Builder::new().timer(TokioTimer::new())
                        .header_read_timeout(Duration::from_secs(5)).keep_alive(false)
                        .serve_connection(TokioIo::new(stream),service).await {
                        tracing::debug!(%err,"MCP connection closed");
                    }
                });
            }
        }
    }
    connections.shutdown().await;
}

#[derive(Default)]
pub(super) struct Tools {
    // A refused setup must be retried in exactly the checkout shown for review.
    pending: tokio::sync::Mutex<std::collections::BTreeMap<(String, String), String>>,
}

const SETUP_APPROVAL: &str = "Workspace registered. Approve the setup script in the Client, then retry with the same branch.";

type Reply = Response<Full<Bytes>>;

fn empty(status: StatusCode) -> Reply {
    let mut response = Response::new(Full::default());
    *response.status_mut() = status;
    response
}

async fn handle(state: &ServerState, endpoint: SocketAddr, request: Request<Incoming>) -> Reply {
    let headers = request.headers();
    if headers.contains_key(header::ORIGIN)
        || headers.get(header::HOST).and_then(|v| v.to_str().ok())
            != Some(endpoint.to_string().as_str())
    {
        return empty(StatusCode::FORBIDDEN);
    }
    if request.uri().path() != "/mcp" {
        return empty(StatusCode::NOT_FOUND);
    }
    if request.method() != Method::POST {
        return empty(StatusCode::METHOD_NOT_ALLOWED);
    }
    let Some(auth) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    else {
        return empty(StatusCode::UNAUTHORIZED);
    };
    let Some(caller) = state.sessions.caller(auth).await else {
        return empty(StatusCode::UNAUTHORIZED);
    };
    let Ok(Ok(body)) = tokio::time::timeout(
        Duration::from_secs(5),
        Limited::new(request.into_body(), 1024 * 1024).collect(),
    )
    .await
    else {
        return empty(StatusCode::BAD_REQUEST);
    };
    let Ok(input) = serde_json::from_slice::<Value>(&body.to_bytes()) else {
        return empty(StatusCode::BAD_REQUEST);
    };
    if input["jsonrpc"] != "2.0" {
        return empty(StatusCode::BAD_REQUEST);
    }
    let id = &input["id"];
    let result = match input["method"].as_str() {
        Some("initialize") => {
            json!({"protocolVersion":"2025-03-26","capabilities":{"tools":{}},"serverInfo":{"name":"zaino","version":env!("CARGO_PKG_VERSION")}})
        }
        Some("tools/list") => json!({"tools": [
            tool("create_session","Start a Session with an active Lineup Role and prompt. Defaults to your Workspace.",&["role","prompt"],&["workspace_id"]),
            tool("get_session","Read Session state and last completed result.",&["session_id"],&[]),
            tool("send_prompt","Send another prompt to a child Session.",&["session_id","prompt"],&[]),
            tool("archive_session","Archive a child Session, keeping its history.",&["session_id"],&[]),
            tool("run_check","Run check in a Workspace. Defaults to your own.",&[], &["workspace_id"]),
            tool("create_workspace","Create a worktree on a new branch from your Workspace and run setup.",&["branch"], &[]),
        ]}),
        Some("tools/call") if id.is_string() || id.is_number() => {
            match execute(state, &caller, &input["params"]).await {
                Ok(value) => {
                    json!({"isError":false,"content":[{"type":"text","text":value.to_string()}]})
                }
                Err(message) => json!({"isError":true,"content":[{"type":"text","text":message}]}),
            }
        }
        Some("ping") => json!({}),
        Some(method) if method.starts_with("notifications/") => return empty(StatusCode::ACCEPTED),
        _ => {
            return rpc(
                &json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Unknown method"}}),
            );
        }
    };
    rpc(&json!({"jsonrpc":"2.0","id":id,"result":result}))
}

fn rpc(body: &Value) -> Reply {
    let mut response = Response::new(Full::new(Bytes::from(body.to_string())));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        http::HeaderValue::from_static("application/json"),
    );
    response
}

fn tool(name: &str, description: &str, required: &[&str], optional: &[&str]) -> Value {
    let properties: serde_json::Map<String, Value> = required
        .iter()
        .chain(optional)
        .map(|key| ((*key).to_owned(), json!({"type":"string","minLength":1})))
        .collect();
    json!({"name":name,"description":description,"inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false}})
}

async fn scoped_workspace(
    state: &ServerState,
    caller: &zaino_protocol::SessionDto,
    args: &Value,
) -> Result<zaino_protocol::WorkspaceDto, &'static str> {
    let source = caller.workspace_id.clone();
    let target = args["workspace_id"].as_str().unwrap_or(&source).to_owned();
    let paths = state.paths.clone();
    let workspaces = state.workspaces.clone();
    tokio::task::spawn_blocking(move || {
        workspaces.scoped_workspace(paths.programs(), &source, &target)
    })
    .await
    .map_err(|_| "Unknown Workspace")?
    .map_err(|_| "Unknown Workspace")
}

async fn execute(
    state: &ServerState,
    caller: &zaino_protocol::SessionDto,
    params: &Value,
) -> Result<Value, &'static str> {
    let args = &params["arguments"];
    if let Some(id) = args["session_id"].as_str()
        && !state.sessions.owns_child(&caller.id, id).await
    {
        return Err("Unknown child Session");
    }
    match params["name"].as_str() {
        Some("create_session") => {
            let text = args["prompt"]
                .as_str()
                .filter(|v| !v.trim().is_empty())
                .ok_or("Missing prompt")?;
            let role = args["role"]
                .as_str()
                .filter(|v| !v.trim().is_empty())
                .ok_or("Missing Role")?;
            let _guard = state.workspaces.lifecycle.read().await;
            let workspace = scoped_workspace(state, caller, args).await?;
            let created = state
                .sessions
                .create_with_parent(
                    zaino_protocol::SessionCreateParams {
                        workspace_id: workspace.id,
                        harness: String::new(),
                        model: None,
                        role: Some(role.to_owned()),
                        title: None,
                    },
                    Some(caller.id.clone()),
                )
                .await
                .map_err(
                    |_| "Cannot start Session. Check the active Lineup, Role and Workspace.",
                )?;
            let session = state
                .sessions
                .agent_prompt(&created.id, text.to_owned())
                .await
                .map_err(|_| "Session created but prompt failed")?;
            Ok(json!(session))
        }
        Some("get_session") => {
            let id = args["session_id"].as_str().ok_or("Missing Session ID")?;
            state
                .sessions
                .snapshot(id)
                .await
                .map_err(|_| "Unknown Session")
        }
        Some("send_prompt") => {
            let id = args["session_id"].as_str().ok_or("Missing Session ID")?;
            let text = args["prompt"]
                .as_str()
                .filter(|v| !v.trim().is_empty())
                .ok_or("Missing prompt")?;
            state
                .sessions
                .agent_prompt(id, text.to_owned())
                .await
                .map(|dto| json!(dto))
                .map_err(|_| "Cannot prompt Session")
        }
        Some("archive_session") => {
            let id = args["session_id"].as_str().ok_or("Missing Session ID")?;
            state
                .sessions
                .archive(id)
                .await
                .map(|dto| json!(dto))
                .map_err(|_| "Cannot archive Session")
        }
        Some("create_workspace") => {
            use zaino_protocol::{
                JsonRpcNotification, NOTIFY_WORKSPACE_CHANGED, WorkspaceChangedNotification,
            };
            let source = caller.workspace_id.clone();
            let branch = args["branch"].as_str().ok_or("Missing branch")?.to_owned();
            let paths = state.paths.clone();
            let workspaces = state.workspaces.clone();
            let cancel = state.shutdown.child_token();
            let _stop = cancel.clone().drop_guard();
            let _guard = workspaces.lifecycle.clone().read_owned().await;
            let key = (caller.id.clone(), branch.clone());
            let retry = state.orchestration.pending.lock().await.remove(&key);
            let workspace = if let Some(id) = retry {
                workspaces.get(&id).map_err(|_| "Unknown Workspace")?
            } else {
                tokio::task::spawn_blocking(move || {
                    workspaces.create_worktree(
                        paths.workspace_root()?,
                        paths.programs(),
                        &source,
                        &branch,
                        true,
                        &cancel,
                    )
                })
                .await
                .map_err(|_| "Workspace task failed")?
                .map_err(|_| "Cannot create worktree")?
            };
            let changed = WorkspaceChangedNotification {
                operation_id: None,
                workspace_id: workspace.id.clone(),
                workspace: Some(workspace.clone()),
                archived: false,
                error: None,
            };
            drop(state.notifications.send(JsonRpcNotification::new(
                NOTIFY_WORKSPACE_CHANGED,
                json!(changed),
            )));
            let setup = script(
                state,
                workspace.clone(),
                zaino_protocol::WorkspaceScript::Setup,
            )
            .await;
            if matches!(setup, Err(SETUP_APPROVAL)) {
                state
                    .orchestration
                    .pending
                    .lock()
                    .await
                    .insert(key, workspace.id);
                return Err(SETUP_APPROVAL);
            }
            let setup = setup.unwrap_or_else(|message| json!({"error":message}));
            Ok(json!({"workspace":workspace,"setup":setup}))
        }
        Some("run_check") => {
            let _guard = state.workspaces.lifecycle.read().await;
            let workspace = scoped_workspace(state, caller, args).await?;
            script(state, workspace, zaino_protocol::WorkspaceScript::Check).await
        }
        _ => Err("Unknown tool"),
    }
}

async fn script(
    state: &ServerState,
    workspace: zaino_protocol::WorkspaceDto,
    kind: zaino_protocol::WorkspaceScript,
) -> Result<Value, &'static str> {
    use zaino_protocol::{
        JsonRpcNotification, NOTIFY_SCRIPT_OUTPUT, ScriptOutputEvent, ScriptOutputNotification,
    };
    let cancel = state.shutdown.child_token();
    let _stop = cancel.clone().drop_guard();
    let paths = state.paths.clone();
    let notifications = state.notifications.clone();
    let operation_id = format!(
        "mcp-{}",
        getrandom::u64().map_err(|_| "Cannot start script")?
    );
    tokio::task::spawn_blocking(move || {
        let output = std::cell::RefCell::new(String::new());
        let send = |event| {
            let payload = ScriptOutputNotification {
                operation_id: operation_id.clone(),
                workspace_id: workspace.id.clone(),
                script: kind,
                event,
            };
            drop(notifications.send(JsonRpcNotification::new(
                NOTIFY_SCRIPT_OUTPUT,
                json!(payload),
            )));
        };
        let result = crate::workspace::script::run_script(
            Some(&paths),
            std::path::Path::new(&workspace.path),
            kind,
            &cancel,
            |event| {
                if let ScriptOutputEvent::Stdout { text } | ScriptOutputEvent::Stderr { text } =
                    &event
                {
                    let mut out = output.borrow_mut();
                    let remaining = 65536usize.saturating_sub(out.len());
                    out.push_str(&text[..text.floor_char_boundary(remaining.min(text.len()))]);
                }
                send(event);
            },
        );
        if !matches!(result, Ok(None)) {
            send(ScriptOutputEvent::Finished {
                exit_code: result.as_ref().ok().copied().flatten(),
                error: result
                    .as_ref()
                    .err()
                    .map(|_| "Workspace script failed".to_owned()),
            });
        }
        result
            .map(|code| json!({"exit_code":code,"output":output.into_inner()}))
            .map_err(|error| {
                if error.is::<crate::workspace::script::ApprovalRequired>() {
                    match kind {
                        zaino_protocol::WorkspaceScript::Setup => SETUP_APPROVAL,
                        zaino_protocol::WorkspaceScript::Check => {
                            "Approve the check script in the Client before running it."
                        }
                    }
                } else {
                    "Workspace script failed"
                }
            })
    })
    .await
    .map_err(|_| "Script task failed")?
}
