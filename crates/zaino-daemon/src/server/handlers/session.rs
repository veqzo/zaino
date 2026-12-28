//! Session RPC handlers (`session.*`).

use serde_json::Value;
use zaino_protocol::{
    JsonRpcError, SessionArchiveParams, SessionArchiveResult, SessionCancelParams,
    SessionCancelResult, SessionCreateParams, SessionCreateResult, SessionGetParams,
    SessionGetResult, SessionListParams, SessionListResult, SessionPermissionParams,
    SessionPermissionResult, SessionPromptParams, SessionPromptResult, SessionSetModeParams,
    SessionSetModeResult, SessionSetModelParams, SessionSetModelResult, SessionSubscribeParams,
};

use crate::session::acp::SelectionKind;
use crate::session::{
    SESSION_WIRE_BUDGET, SessionError, StartSignals, bound_session_for_wire,
    bound_sessions_for_wire,
};

use super::{ServerState, parse_params, parse_required_params, to_json};

const MAX_PROMPT_ID_BYTES: usize = 128;

pub(super) async fn handle_session_create(
    state: &ServerState,
    params: Option<Value>,
    cancellation: tokio_util::sync::CancellationToken,
    publishing: &tokio_util::sync::CancellationToken,
) -> Result<Value, JsonRpcError> {
    let parsed: SessionCreateParams = parse_required_params(params)?;
    let limit = zaino_protocol::daemon_timeout(zaino_protocol::METHOD_SESSION_CREATE)
        .ok_or_else(|| JsonRpcError::domain_error("session.create has no Daemon time limit"))?;
    let stop = cancellation.child_token();
    let create = state.sessions.create(
        parsed,
        StartSignals {
            stop: stop.clone(),
            publishing: publishing.clone(),
        },
    );
    tokio::pin!(create);
    let mut session = tokio::select! {
        result = &mut create => result,
        () = tokio::time::sleep(limit) => {
            // Wait for the start to stop its Harness and remove its files.
            stop.cancel();
            create.await.map_err(|error| match error {
                SessionError::StartCancelled => SessionError::StartTimeout,
                other => other,
            })
        }
    }
    .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
    bound_session_for_wire(&mut session, SESSION_WIRE_BUDGET);
    to_json(&SessionCreateResult { session })
}

pub(super) async fn handle_session_list(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: SessionListParams = parse_params(params)?;
    let mut sessions = state
        .sessions
        .list(parsed)
        .await
        .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
    let model_catalogs = state.sessions.model_catalogs().await;
    let bytes = serde_json::to_vec(&model_catalogs).map_or(0, |json| json.len());
    bound_sessions_for_wire(&mut sessions, SESSION_WIRE_BUDGET.saturating_sub(bytes));
    to_json(&SessionListResult {
        sessions,
        model_catalogs,
    })
}

pub(super) async fn handle_session_get(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: SessionGetParams = parse_required_params(params)?;
    let mut session = state
        .sessions
        .get(&parsed.session_id)
        .await
        .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
    bound_session_for_wire(&mut session, SESSION_WIRE_BUDGET);
    to_json(&SessionGetResult { session })
}

pub(super) async fn handle_session_prompt(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: SessionPromptParams = parse_required_params(params)?;
    if parsed
        .prompt_id
        .as_ref()
        .is_some_and(|id| id.as_str().trim().is_empty())
    {
        return Err(JsonRpcError::invalid_params("prompt_id must not be empty"));
    }
    if parsed
        .prompt_id
        .as_ref()
        .is_some_and(|id| id.as_str().len() > MAX_PROMPT_ID_BYTES)
    {
        return Err(JsonRpcError::invalid_params(
            "prompt_id must be at most 128 bytes",
        ));
    }
    let mut end = 0;
    for selected in &parsed.paths {
        if selected.start < end
            || !parsed
                .text
                .get(selected.start..)
                .is_some_and(|tail| tail.starts_with(&selected.path))
            || selected.path.contains(['\\', '\0', ':'])
            || selected.path.split('/').any(|part| {
                matches!(part, "" | "." | "..") || crate::workspace::is_git_component(part)
            })
        {
            return Err(JsonRpcError::invalid_params(
                "invalid Workspace path reference",
            ));
        }
        end = selected.start + selected.path.len();
    }
    let resources = if parsed.paths.is_empty() {
        Vec::new()
    } else {
        let session = state
            .sessions
            .get(&parsed.session_id)
            .await
            .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        let workspace = state
            .workspaces
            .get(&session.workspace_id)
            .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
        // A completion can be stale or supplied by another Client. Resolve
        // again before recording the turn and pass only checked URIs to ACP.
        super::run_blocking(move || {
            let invalid = || JsonRpcError::invalid_params("invalid Workspace path reference");
            let root = crate::workspace::reference_root(&workspace.path).map_err(|_| invalid())?;
            parsed
                .paths
                .into_iter()
                .map(|selected| {
                    let (path, _) = crate::workspace::resolve_reference(&root, &selected.path)
                        .map_err(|_| invalid())?
                        .ok_or_else(invalid)?;
                    let uri = reqwest::Url::from_file_path(path).map_err(|()| invalid())?;
                    Ok(crate::session::PromptResource { selected, uri })
                })
                .collect()
        })
        .await?
    };
    let mut session = state
        .sessions
        .prompt(
            &parsed.session_id,
            parsed.text,
            resources,
            parsed.prompt_id,
            parsed.mode,
        )
        .await
        .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
    bound_session_for_wire(&mut session, SESSION_WIRE_BUDGET);
    to_json(&SessionPromptResult { session })
}

pub(super) async fn handle_session_cancel(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: SessionCancelParams = parse_required_params(params)?;
    let mut session = state
        .sessions
        .cancel(&parsed.session_id)
        .await
        .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
    bound_session_for_wire(&mut session, SESSION_WIRE_BUDGET);
    to_json(&SessionCancelResult { session })
}

pub(super) async fn handle_session_set_model(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: SessionSetModelParams = parse_required_params(params)?;
    let mut session = state
        .sessions
        .switch_selection(&parsed.session_id, SelectionKind::Model, parsed.model_id)
        .await
        .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
    bound_session_for_wire(&mut session, SESSION_WIRE_BUDGET);
    to_json(&SessionSetModelResult { session })
}

pub(super) async fn handle_session_set_mode(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: SessionSetModeParams = parse_required_params(params)?;
    let mut session = state
        .sessions
        .switch_selection(&parsed.session_id, SelectionKind::Mode, parsed.mode_id)
        .await
        .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
    bound_session_for_wire(&mut session, SESSION_WIRE_BUDGET);
    to_json(&SessionSetModeResult { session })
}

pub(super) async fn handle_session_permission(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: SessionPermissionParams = parse_required_params(params)?;
    let mut session = state
        .sessions
        .respond_permission(parsed)
        .await
        .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
    bound_session_for_wire(&mut session, SESSION_WIRE_BUDGET);
    to_json(&SessionPermissionResult { session })
}

pub(super) async fn handle_session_archive(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: SessionArchiveParams = parse_required_params(params)?;
    let sessions = state.sessions.clone();
    // Archive owns the stopped process and config cleanup once the request starts.
    let mut session = tokio::spawn(async move { sessions.archive(&parsed.session_id).await })
        .await
        .map_err(|err| JsonRpcError::domain_error(err.to_string()))?
        .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
    bound_session_for_wire(&mut session, SESSION_WIRE_BUDGET);
    to_json(&SessionArchiveResult { session })
}

pub(super) async fn handle_session_image_read(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let parsed: zaino_protocol::SessionImageReadParams = parse_required_params(params)?;
    let result = state
        .sessions
        .read_image(&parsed)
        .await
        .map_err(JsonRpcError::domain_error)?;
    to_json(&result)
}

pub(super) async fn handle_session_subscribe(
    state: &ServerState,
    visibility: &crate::session::ticket_cache::Visibility,
    params: Option<Value>,
    client: Option<&zaino_protocol::ClientCapabilities>,
) -> Result<Value, JsonRpcError> {
    let parsed: SessionSubscribeParams = parse_required_params(params)?;
    let result = state
        .sessions
        .subscribe(&parsed.session_id, parsed.after_seq)
        .await
        .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
    visibility.send_modify(|v| {
        v.subscribed.insert(parsed.session_id);
    });
    state.sessions.visibility_changed();
    let mut wire = to_json(&result)?;

    if let Some(events) = wire["events"].as_array_mut() {
        for event in events {
            adapt_session_event(client, event);
        }
    }
    Ok(wire)
}

/// Older Clients require contiguous sequence numbers and decode a closed event enum.
/// Keep each envelope and use their generic ACP event for the new event kind.
pub(in crate::server) fn adapt_legacy_event(envelope: &mut Value) {
    let event = &mut envelope["event"];
    if event["kind"] == "progress_changed" {
        *event = serde_json::json!({"kind":"agent_update","update":{"sessionUpdate":"progress_changed"}});
    } else if event["kind"] == "agent_update"
        && event["update"]["sessionUpdate"] != "plan"
        && let Some(entries) = zaino_protocol::main_plan_entries(&event["update"])
    {
        event["update"] = serde_json::json!({"sessionUpdate":"plan","entries":entries});
    }
}

/// Adapts `agent_image_attached` to a plain-text `agent_message_chunk` for Clients
/// that do not advertise `agent_images`.
pub(in crate::server) fn adapt_legacy_image_event(envelope: &mut Value) {
    let event = &mut envelope["event"];
    if event["kind"] == "agent_image_attached" {
        let name = event["name"].as_str().unwrap_or("image");
        let caption = event["caption"].as_str();
        let width = event["width"]
            .as_u64()
            .and_then(|value| u32::try_from(value).ok())
            .unwrap_or(0);
        let height = event["height"]
            .as_u64()
            .and_then(|value| u32::try_from(value).ok())
            .unwrap_or(0);
        let text = zaino_protocol::image_fallback_text(name, caption, width, height);
        *event = serde_json::json!({"kind":"agent_message_chunk","text":text});
    }
}

pub(super) async fn refresh(
    state: &ServerState,
    params: Option<Value>,
    stop: tokio_util::sync::CancellationToken,
) -> Result<Value, JsonRpcError> {
    let params: SessionGetParams = parse_required_params(params)?;
    let progress = state
        .sessions
        .manual_refresh(&params.session_id, stop)
        .await
        .map_err(|err| JsonRpcError::domain_error(err.to_string()))?;
    to_json(&zaino_protocol::RefreshProgressResult { progress })
}

pub(super) fn shown(
    state: &ServerState,
    visibility: &crate::session::ticket_cache::Visibility,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let params: zaino_protocol::ShownSessionsParams = parse_required_params(params)?;
    visibility.send_modify(|v| v.sidebar = params.session_ids.into_iter().collect());
    state.sessions.visibility_changed();
    Ok(serde_json::json!({}))
}

pub(super) async fn pin(
    state: &ServerState,
    params: Option<Value>,
    stop: tokio_util::sync::CancellationToken,
) -> Result<Value, JsonRpcError> {
    let progress = state
        .sessions
        .pin(parse_required_params(params)?, stop)
        .await?;
    to_json(&zaino_protocol::RefreshProgressResult { progress })
}
pub(super) async fn unpin(
    state: &ServerState,
    params: Option<Value>,
) -> Result<Value, JsonRpcError> {
    let params: SessionGetParams = parse_required_params(params)?;
    let progress = state
        .sessions
        .set_pin(
            &params.session_id,
            false,
            None,
            zaino_protocol::TicketSnapshot::default(),
        )
        .await?;
    to_json(&zaino_protocol::RefreshProgressResult { progress })
}

pub(in crate::server) fn adapt_session_event(
    client: Option<&zaino_protocol::ClientCapabilities>,
    envelope: &mut Value,
) {
    if !client.is_some_and(|c| c.session_progress) {
        adapt_legacy_event(envelope);
    }
    if !client.is_some_and(|c| c.agent_images) {
        adapt_legacy_image_event(envelope);
    }
    if !client.is_some_and(|c| c.rich_views) && envelope["event"]["kind"] == "agent_view" {
        let text = zaino_protocol::rich_view::parse_view(&envelope["event"]["view"]).map_or_else(
            |reason| format!("Invalid view: {reason}"),
            |view| view.text(),
        );
        let fence = "~".repeat(
            text.lines()
                .map(|line| line.trim_start().chars().take_while(|c| *c == '~').count())
                .max()
                .unwrap_or_default()
                .max(2)
                + 1,
        );
        envelope["event"] = serde_json::json!({"kind":"agent_message_chunk","text":format!("\n\n{fence}text\n{text}\n{fence}\n\n")});
    }
}
