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

use super::accept_with_retry;
use super::handlers::ServerState;

pub(super) async fn serve(listener: TcpListener, endpoint: SocketAddr, state: ServerState) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            () = state.shutdown.cancelled() => break,
            Some(result) = connections.join_next(), if !connections.is_empty() => {
                if let Err(err) = result { tracing::warn!(%err,"MCP task failed"); }
            }
            accepted = accept_with_retry(&listener, &state.shutdown), if connections.len() < 32 => {
                let Some((stream, _)) = accepted else { break; };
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

const MAX_SCRIPTS: usize = 4;
const MAX_MCP_WORKSPACES: usize = 16;
impl Default for Tools {
    fn default() -> Self {
        Self {
            scripts: tokio::sync::Semaphore::new(MAX_SCRIPTS),
            pending: tokio::sync::Mutex::default(),
            reserved_workspaces: std::sync::Arc::default(),
        }
    }
}

pub(super) struct Tools {
    scripts: tokio::sync::Semaphore,
    // A refused setup must be retried in exactly the checkout shown for review.
    pending: tokio::sync::Mutex<std::collections::BTreeMap<(String, String), String>>,
    reserved_workspaces: std::sync::Arc<std::sync::Mutex<usize>>,
}

struct WorkspaceSlotGuard {
    reserved: std::sync::Arc<std::sync::Mutex<usize>>,
}

impl Drop for WorkspaceSlotGuard {
    fn drop(&mut self) {
        let mut count = self
            .reserved
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *count = count.saturating_sub(1);
    }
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
    let is_display = match request.uri().path() {
        "/mcp" => false,
        "/display" => true,
        _ => return empty(StatusCode::NOT_FOUND),
    };
    if request.method() != Method::POST {
        return empty(StatusCode::METHOD_NOT_ALLOWED);
    }
    let Some(auth) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    else {
        return empty(StatusCode::UNAUTHORIZED);
    };
    let auth = auth.to_owned();
    let startup = state.sessions.discovery.lookup(&auth);
    let has_orchestration = state.sessions.caller_has_orchestration(&auth).await;
    if has_orchestration.is_none() && startup.is_none() {
        return empty(StatusCode::UNAUTHORIZED);
    }
    // A Session without the orchestration Role must never access `/mcp`, during startup or when live.
    let allowed_mcp = has_orchestration
        .unwrap_or_else(|| startup.as_ref().is_some_and(|entry| entry.orchestration));
    if !is_display && !allowed_mcp {
        return empty(StatusCode::FORBIDDEN);
    }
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
            let server_name = if is_display { "zaino-display" } else { "zaino" };
            json!({"protocolVersion":"2025-03-26","capabilities":{"tools":{}},"serverInfo":{"name":server_name,"version":env!("CARGO_PKG_VERSION")}})
        }
        Some("tools/list") if is_display => {
            json!({"tools": super::display::tool_definitions()})
        }
        Some("tools/list") => json!({"tools": [
            heartbeat_tool(state.paths.programs().triggers.self_runs()),
            tool("delete_heartbeat","Delete this Session's self-Heartbeat.",&["id"],&[]),
            tool("create_schedule","Request one-time user approval for a Schedule in this Workspace.",&["role","prompt","trigger"],&["auto_archive"]),
            tool("create_session","Start a Session with an active Lineup Role and prompt. Defaults to your Workspace.",&["role","prompt"],&["workspace_id"]),
            tool("get_session","Read Session state and last completed result.",&["session_id"],&[]),
            tool("send_prompt","Send another prompt to a child Session.",&["session_id","prompt"],&[]),
            tool("archive_session","Archive a child Session, keeping its history. Set archive_workspace to also remove its managed worktree. Archiving the worktree permanently deletes ignored files (for example .env, local databases, build output), also without force.",&["session_id"],&["archive_workspace","force"]),
            tool("run_check","Run check in a Workspace. Defaults to your own.",&[], &["workspace_id"]),
            tool("archive_workspace","Remove your managed child worktree. Force allows dirty or unpushed work. Archiving the worktree permanently deletes ignored files (for example .env, local databases, build output), also without force.",&["workspace_id"],&["force"]),
            tool("create_workspace","Create a worktree on a new branch from your Workspace and run setup.",&["branch"], &[]),
        ]}),
        Some("tools/call") if is_display && (id.is_string() || id.is_number()) => {
            let Some((caller, _, _calls, _session_cancel)) = state.sessions.caller(&auth).await
            else {
                return empty(StatusCode::UNAUTHORIZED);
            };
            match super::display::execute(state, &caller, &input["params"], &auth).await {
                Ok(value) => {
                    json!({"isError":false,"content":[{"type":"text","text":value.to_string()}]})
                }
                Err(message) => json!({"isError":true,"content":[{"type":"text","text":message}]}),
            }
        }
        Some("tools/call") if id.is_string() || id.is_number() => {
            let Some((caller, run, calls, session_cancel)) = state.sessions.caller(&auth).await
            else {
                return empty(StatusCode::UNAUTHORIZED);
            };
            match execute(
                state,
                &caller,
                &input["params"],
                &auth,
                run,
                &calls,
                &session_cancel,
            )
            .await
            {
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
    let reply = rpc(&json!({"jsonrpc":"2.0","id":id,"result":result}));
    if !is_display
        && input["method"] == "tools/list"
        && let Some(entry) = startup
    {
        entry.ready.notify_one();
    }
    reply
}

fn rpc(body: &Value) -> Reply {
    let mut response = Response::new(Full::new(Bytes::from(body.to_string())));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        http::HeaderValue::from_static("application/json"),
    );
    response
}

fn heartbeat_tool(limit: u32) -> Value {
    let mut definition = tool(
        "create_heartbeat",
        "Wake this Session. The first max_runs sets the Session tree budget across replacements.",
        &["prompt", "trigger"],
        &["max_runs"],
    );
    definition["inputSchema"]["properties"]["max_runs"] =
        json!({"type":"integer","minimum":1,"maximum":limit,"default":limit.min(10)});
    definition
}

fn tool(name: &str, description: &str, required: &[&str], optional: &[&str]) -> Value {
    let properties: serde_json::Map<String, Value> = required
        .iter()
        .chain(optional)
        .map(|key| {
            (
                (*key).to_owned(),
                if *key == "trigger" {
                    json!({"oneOf":[{"const":"on_usage_limit_reset"},{"type":"object","properties":{"at":{"type":"integer","description":"Unix seconds"}},"required":["at"],"additionalProperties":false},{"type":"object","properties":{"cron":{"type":"string","description":"Five fields in Daemon local time"}},"required":["cron"],"additionalProperties":false}]})
                } else if matches!(*key, "force" | "archive_workspace" | "auto_archive") {
                    json!({"type":"boolean"})
                } else {
                    json!({"type":"string","minLength":1})
                },
            )
        })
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

impl Tools {
    fn admit<'a>(
        &'a self,
        calls: &'a tokio::sync::Semaphore,
        name: Option<&str>,
    ) -> Result<
        (
            tokio::sync::SemaphorePermit<'a>,
            Option<tokio::sync::SemaphorePermit<'a>>,
        ),
        &'static str,
    > {
        let call = calls
            .try_acquire()
            .map_err(|_| "Session tool call limit reached")?;
        let script = if matches!(name, Some("run_check" | "create_workspace")) {
            Some(
                self.scripts
                    .try_acquire()
                    .map_err(|_| "Script limit reached")?,
            )
        } else {
            None
        };

        Ok((call, script))
    }
}

#[test]
fn orchestration_permits_are_scoped_and_released() {
    let tools = Tools::default();
    let sessions: Vec<_> = (0..=MAX_SCRIPTS)
        .map(|_| tokio::sync::Semaphore::new(crate::session::MAX_CALLS))
        .collect();
    let first = tools.admit(&sessions[0], Some("get_session"));
    let second = tools.admit(&sessions[0], Some("get_session"));
    assert!(first.is_ok() && second.is_ok());
    assert!(tools.admit(&sessions[0], Some("get_session")).is_err());
    let held: Result<Vec<_>, _> = sessions[1..]
        .iter()
        .map(|s| tools.admit(s, Some("create_workspace")))
        .collect();
    assert!(held.is_ok());
    assert!(tools.admit(&sessions[1], Some("run_check")).is_err());
    assert!(tools.admit(&sessions[1], Some("get_session")).is_ok());
    drop(held);
    assert!(tools.admit(&sessions[1], Some("run_check")).is_ok());
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn linked_cancellation(
    shutdown: &tokio_util::sync::CancellationToken,
    session_cancel: &tokio_util::sync::CancellationToken,
) -> (tokio_util::sync::CancellationToken, AbortOnDrop) {
    let cancel = shutdown.child_token();
    if session_cancel.is_cancelled() {
        cancel.cancel();
    }
    let watched = cancel.clone();
    let session = session_cancel.clone();
    let link = AbortOnDrop(tokio::spawn(async move {
        tokio::select! {
            () = watched.cancelled() => {}
            () = session.cancelled() => watched.cancel(),
        }
    }));
    (cancel, link)
}

#[tokio::test]
async fn linked_cancellation_prevents_script_start_when_session_cancelled() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("zaino.toml"),
        "[scripts]\ncheck = 'echo ok > marker'\n",
    )
    .expect("write zaino.toml");

    let shutdown = tokio_util::sync::CancellationToken::new();
    let session = tokio_util::sync::CancellationToken::new();
    session.cancel();
    let (cancel, _link) = linked_cancellation(&shutdown, &session);
    assert!(cancel.is_cancelled());

    let result = crate::workspace::script::run_script(
        None,
        dir.path(),
        zaino_protocol::WorkspaceScript::Check,
        &cancel,
        |_| {},
    );
    assert!(result.is_err());
    assert!(!dir.path().join("marker").exists());
}

const UNATTENDED_DENIAL: &str = "Unattended turn denied interactive permission";

async fn check_tool_access(
    state: &ServerState,
    caller: &zaino_protocol::SessionDto,
    params: &Value,
    run: Option<&crate::session::Run>,
) -> Result<(), String> {
    let args = &params["arguments"];
    if let Some(origin) = run
        && (params["name"] == "create_schedule"
            || (args["force"] == true
                && matches!(
                    params["name"].as_str(),
                    Some("archive_workspace" | "archive_session")
                )))
    {
        state.sessions.deny_tool(&caller.id, origin).await;
        return Err(UNATTENDED_DENIAL.into());
    }
    if let Some(id) = args["session_id"].as_str()
        && !state.sessions.owns_child(&caller.id, id).await
    {
        return Err("Unknown child Session".into());
    }
    Ok(())
}

async fn trigger_tool(
    state: &ServerState,
    caller: &zaino_protocol::SessionDto,
    name: &str,
    args: &Value,
    auth: &str,
) -> Result<Value, String> {
    if matches!(name, "create_heartbeat" | "create_schedule") && args.get("mode").is_some() {
        return Err("Only users can set the trigger mode".into());
    }
    let result = match name {
        "create_heartbeat" => {
            state
                .heartbeats
                .create_self(
                    state.paths.programs().triggers.self_runs(),
                    &state.sessions,
                    caller,
                    args.clone(),
                )
                .await
        }
        "delete_heartbeat" => state.heartbeats.delete_self(&caller.id, args).await,
        "create_schedule" => {
            let approved = state
                .heartbeats
                .request_schedule(&state.sessions, caller, args.clone())
                .await?;
            state
                .sessions
                .caller(auth)
                .await
                .ok_or("Session is no longer live")?;
            state
                .heartbeats
                .schedule(
                    &state.sessions,
                    Some(approved),
                    Some(format!("mcp:{}", caller.id)),
                )
                .await
        }
        _ => return Err("Unknown trigger tool".into()),
    };
    result.map_err(|e| e.message)
}

async fn execute(
    state: &ServerState,
    caller: &zaino_protocol::SessionDto,
    params: &Value,
    auth: &str,
    run: Option<crate::session::Run>,
    calls: &tokio::sync::Semaphore,
    session_cancel: &tokio_util::sync::CancellationToken,
) -> Result<Value, String> {
    let _permits = state.orchestration.admit(calls, params["name"].as_str())?;
    let live = async || {
        state
            .sessions
            .caller(auth)
            .await
            .ok_or("Session is no longer live")
            .map(drop)
    };
    live().await?;
    let args = &params["arguments"];
    check_tool_access(state, caller, params, run.as_ref()).await?;
    Ok(match params["name"].as_str() {
        Some(name @ ("create_heartbeat" | "delete_heartbeat" | "create_schedule")) => {
            return trigger_tool(state, caller, name, args, auth).await;
        }
        Some("archive_workspace") => {
            let parsed = serde_json::from_value(args.clone())
                .map_err(|_| "Invalid Workspace archive arguments")?;
            return super::handlers::workspace::archive_workspace(
                state,
                parsed,
                session_cancel.clone(),
                Some((caller.clone(), None)),
            )
            .await
            .map_err(|error| error.message);
        }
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
            let slot = state.sessions.reserve_child_slot(&caller.id).await?;
            live().await?;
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
                    Some(slot),
                    run.clone(),
                    // An MCP call has no cancel. The ACP limits bound the start.
                    &crate::session::StartSignals::default(),
                )
                .await
                .map_err(
                    |_| "Cannot start Session. Check the active Lineup, Role and Workspace.",
                )?;
            let session = state
                .sessions
                .agent_prompt(&created.id, text.to_owned(), run)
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
                .agent_prompt(id, text.to_owned(), run)
                .await
                .map(|dto| json!(dto))
                .map_err(|_| "Cannot prompt Session")
        }
        Some("archive_session") => {
            let id = args["session_id"].as_str().ok_or("Missing Session ID")?;
            let cleanup = args
                .get("archive_workspace")
                .map_or(Some(false), Value::as_bool)
                .ok_or("Expected boolean archive_workspace")?;
            if cleanup {
                let target = state
                    .sessions
                    .get(id)
                    .await
                    .map_err(|_| "Unknown child Session")?;
                let force = args
                    .get("force")
                    .map_or(Some(false), Value::as_bool)
                    .ok_or("Expected boolean force")?;
                let parsed = zaino_protocol::WorkspaceArchiveParams {
                    workspace_id: target.workspace_id,
                    confirmation: None,
                    force,
                };
                return super::handlers::workspace::archive_workspace(
                    state,
                    parsed,
                    session_cancel.clone(),
                    Some((caller.clone(), Some(id.to_owned()))),
                )
                .await
                .map_err(|error| error.message);
            }
            state
                .sessions
                .archive(id)
                .await
                .map(|dto| json!(dto))
                .map_err(|_| "Cannot archive Session")
        }
        Some("create_workspace") => {
            create_workspace(state, caller, args, auth, session_cancel, run.as_ref()).await
        }
        Some("run_check") => {
            let _guard = state.workspaces.lifecycle.read().await;
            let workspace = scoped_workspace(state, caller, args).await?;
            live().await?;
            script(
                state,
                workspace,
                zaino_protocol::WorkspaceScript::Check,
                session_cancel,
                run.as_ref().map(|r| (caller.id.as_str(), r)),
            )
            .await
        }
        _ => Err("Unknown tool"),
    }?)
}

async fn create_workspace(
    state: &ServerState,
    caller: &zaino_protocol::SessionDto,
    args: &Value,
    auth: &str,
    session_cancel: &tokio_util::sync::CancellationToken,
    run: Option<&crate::session::Run>,
) -> Result<Value, &'static str> {
    use zaino_protocol::{
        JsonRpcNotification, NOTIFY_WORKSPACE_CHANGED, WorkspaceChangedNotification,
    };
    let live = async || {
        state
            .sessions
            .caller(auth)
            .await
            .ok_or("Session is no longer live")
            .map(drop)
    };
    let creator = caller.id.clone();
    let source = caller.workspace_id.clone();
    let branch = args["branch"].as_str().ok_or("Missing branch")?.to_owned();
    let paths = state.paths.clone();
    let workspaces = state.workspaces.clone();
    let (cancel, _link) = linked_cancellation(&state.shutdown, session_cancel);
    let _stop = cancel.clone().drop_guard();
    let _guard = workspaces.lifecycle.clone().read_owned().await;
    let key = (caller.id.clone(), branch.clone());
    live().await?;
    let retry = if run.is_none() {
        state.orchestration.pending.lock().await.remove(&key)
    } else {
        None
    };
    let workspace = if let Some(id) = retry {
        workspaces.get(&id).map_err(|_| "Unknown Workspace")?
    } else {
        let slot = {
            let mut reserved = state
                .orchestration
                .reserved_workspaces
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let current = workspaces
                .managed_count()
                .map_err(|_| "Cannot create worktree")?;
            if current + *reserved >= MAX_MCP_WORKSPACES {
                return Err("Managed Workspace limit reached. Archive a worktree first.");
            }
            *reserved += 1;
            WorkspaceSlotGuard {
                reserved: std::sync::Arc::clone(&state.orchestration.reserved_workspaces),
            }
        };
        tokio::task::spawn_blocking(move || {
            let _slot = slot;
            workspaces.create_for_session(
                paths.workspace_root()?,
                paths.programs(),
                (&source, Some(&creator)),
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
    live().await?;
    let setup = script(
        state,
        workspace.clone(),
        zaino_protocol::WorkspaceScript::Setup,
        session_cancel,
        run.map(|r| (caller.id.as_str(), r)),
    )
    .await;
    if matches!(setup, Err(UNATTENDED_DENIAL)) {
        return Err(UNATTENDED_DENIAL);
    }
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

async fn script(
    state: &ServerState,
    workspace: zaino_protocol::WorkspaceDto,
    kind: zaino_protocol::WorkspaceScript,
    session_cancel: &tokio_util::sync::CancellationToken,
    origin: Option<(&str, &crate::session::Run)>,
) -> Result<Value, &'static str> {
    use zaino_protocol::{
        JsonRpcNotification, NOTIFY_SCRIPT_OUTPUT, ScriptOutputEvent, ScriptOutputNotification,
    };
    let (cancel, _link) = linked_cancellation(&state.shutdown, session_cancel);
    let _stop = cancel.clone().drop_guard();
    let paths = state.paths.clone();
    let notifications = state.notifications.clone();
    let operation_id = format!(
        "mcp-{}",
        getrandom::u64().map_err(|_| "Cannot start script")?
    );
    let _registration = state
        .workspace_jobs
        .register_token(operation_id.clone(), cancel.clone());
    let unattended = origin.is_some();
    let outcome = tokio::task::spawn_blocking(move || {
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
            Some((&paths, unattended)),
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
                    if unattended {
                        return UNATTENDED_DENIAL;
                    }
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
    .await;
    let result = outcome.map_err(|_| "Script task failed")?;
    if let (Err(UNATTENDED_DENIAL), Some((id, run))) = (&result, origin) {
        state.sessions.deny_tool(id, run).await;
    }
    result
}
