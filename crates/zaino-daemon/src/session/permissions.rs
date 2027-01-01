use super::MAX_HARNESS_ID_BYTES;
use super::acp::{AcpError, AcpReply};

use super::{SessionError, SessionManager, SessionRecord, record_and_emit, set_state};
use crate::notify::Notifier;
use serde_json::Value;
use std::collections::HashMap;
use zaino_protocol::{
    PermissionDecision, PermissionOptionDto, SessionDto, SessionEventKind, SessionPermissionParams,
    SessionStateKind,
};

pub(super) struct PermissionRequest {
    pub(super) request_id: String,
    pub(super) reply: AcpReply,
    pub(super) params: Value,
}

impl PermissionRequest {
    pub(super) fn cancel(self) -> Result<(), AcpError> {
        self.reply.cancel()
    }
}

#[must_use = "answer or cancel the pending permission request"]
pub(super) struct PendingPermission {
    pub(super) reply: PermissionReply,
    pub(super) options: Vec<PermissionOptionDto>,
}

pub(super) enum PermissionReply {
    Harness(AcpReply),
    Schedule(tokio::sync::oneshot::Sender<bool>),
}

impl PendingPermission {
    fn answer(self, option_id: &str, decision: PermissionDecision) -> Result<(), AcpError> {
        match self.reply {
            PermissionReply::Harness(reply) => reply.answer(option_id),
            PermissionReply::Schedule(reply) => {
                if reply
                    .send(
                        matches!(decision, PermissionDecision::Allow) && option_id == "allow_once",
                    )
                    .is_err()
                {
                    tracing::debug!("Schedule caller disconnected");
                }
                Ok(())
            }
        }
    }

    fn cancel(self) -> Result<(), AcpError> {
        match self.reply {
            PermissionReply::Harness(reply) => reply.cancel(),
            PermissionReply::Schedule(_) => Ok(()),
        }
    }
}

/// Pending permission requests keyed by request ID.
///
/// It has no `clear`: every entry is answered with `cancel` or consumed by
/// `respond_permission`, so an open request never loses its reply handle.
#[derive(Default)]
pub(super) struct PendingPermissions(HashMap<String, PendingPermission>);

impl PendingPermissions {
    pub(super) fn insert(&mut self, request_id: String, pending: PendingPermission) {
        self.0.insert(request_id, pending);
    }

    fn get(&self, request_id: &str) -> Option<&PendingPermission> {
        self.0.get(request_id)
    }

    fn remove(&mut self, request_id: &str) -> Option<PendingPermission> {
        self.0.remove(request_id)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn cancel_all(&mut self) {
        for (_, pending) in self.0.drain() {
            if let Err(err) = pending.cancel() {
                tracing::debug!(?err, "failed to cancel pending permission");
            }
        }
    }
}

pub(super) fn parse_acp_update(params: &Value) -> SessionEventKind {
    let update = params
        .get("update")
        .cloned()
        .unwrap_or_else(|| params.clone());
    if update.get("sessionUpdate").and_then(Value::as_str) == Some("agent_message_chunk")
        && let Some(text) = update
            .get("content")
            .and_then(|c| c.get("text"))
            .and_then(Value::as_str)
    {
        return SessionEventKind::AgentMessageChunk {
            text: text.to_owned(),
        };
    }
    SessionEventKind::AgentUpdate { update }
}

pub(super) fn request_permission(
    guard: &mut SessionRecord,
    notifications: &Notifier,
    request: PermissionRequest,
) {
    let PermissionRequest {
        request_id,
        reply,
        params,
    } = request;
    let had_options = params
        .get("options")
        .and_then(Value::as_array)
        .is_some_and(|arr| !arr.is_empty());
    let (tool_call_id, title, options) = parse_permission_request(&params);
    if request_id.len() > MAX_HARNESS_ID_BYTES
        || tool_call_id
            .as_deref()
            .is_some_and(|id| id.len() > MAX_HARNESS_ID_BYTES)
        || (had_options && options.is_empty())
    {
        tracing::warn!(
            session_id = %guard.dto.id,
            request_id_bytes = request_id.len(),
            tool_call_id_bytes = tool_call_id.as_deref().map_or(0, str::len),
            had_options,
            remaining_options = options.len(),
            limit = MAX_HARNESS_ID_BYTES,
            "cancelling permission request with oversized identifier from Harness"
        );
        if let Err(err) = reply.cancel() {
            tracing::warn!(
                session_id = %guard.dto.id,
                %err,
                "failed to cancel permission request with oversized identifier"
            );
        }
        return;
    }
    publish_permission(
        guard,
        notifications,
        request_id,
        tool_call_id,
        title,
        options,
        PermissionReply::Harness(reply),
    );
}

fn publish_permission(
    guard: &mut SessionRecord,
    notifications: &Notifier,
    request_id: String,
    tool_call_id: Option<String>,
    title: String,
    options: Vec<PermissionOptionDto>,
    reply: PermissionReply,
) {
    guard.pending_permissions.insert(
        request_id.clone(),
        PendingPermission {
            reply,
            options: options.clone(),
        },
    );
    let policy_files = guard.applied_policies.clone();
    record_and_emit(
        guard,
        notifications,
        SessionEventKind::PermissionRequested {
            request_id,
            tool_call_id,
            title,
            policy_files,
            options,
        },
    );
    set_state(
        guard,
        notifications,
        SessionStateKind::NeedsYou,
        Some("permission_requested".to_owned()),
        None,
    );
}

pub(super) fn parse_permission_request(
    params: &Value,
) -> (Option<String>, String, Vec<PermissionOptionDto>) {
    let tool_call = params.get("toolCall");
    let tool_call_id = tool_call
        .and_then(|tc| tc.get("toolCallId"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let title = tool_call
        .and_then(|tc| tc.get("title"))
        .and_then(Value::as_str)
        .unwrap_or("Permission requested")
        .to_owned();

    let options = params
        .get("options")
        .and_then(Value::as_array)
        .map_or_default(|arr| {
            arr.iter()
                .filter_map(|opt| {
                    let option_id = opt.get("optionId").and_then(Value::as_str)?;
                    if option_id.len() > MAX_HARNESS_ID_BYTES {
                        tracing::warn!(
                            bytes = option_id.len(),
                            limit = MAX_HARNESS_ID_BYTES,
                            "ignoring permission option with oversized optionId from Harness"
                        );
                        return None;
                    }
                    let option_id = option_id.to_owned();
                    let name = opt
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or(&option_id)
                        .to_owned();
                    let kind = opt
                        .get("kind")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    Some(PermissionOptionDto {
                        option_id,
                        name,
                        kind,
                    })
                })
                .collect()
        });

    (tool_call_id, title, options)
}

pub(super) fn deny_unattended(reply: AcpReply, params: &Value) {
    let (_, _, options) = parse_permission_request(params);
    let denial = options
        .iter()
        .find(|option| option.kind == "reject_once")
        .or_else(|| options.iter().find(|option| option.kind == "reject_always"));
    let result = match denial {
        Some(option) => reply.answer(&option.option_id),
        None => reply.cancel(),
    };
    if let Err(error) = result {
        tracing::warn!(%error, "failed to deny unattended permission");
    }
}

fn pick_permission_option(
    options: &[PermissionOptionDto],
    decision: PermissionDecision,
) -> Option<String> {
    let prefix = match decision {
        PermissionDecision::Allow => "allow",
        PermissionDecision::Deny => "reject",
    };
    options
        .iter()
        .find(|opt| opt.kind.starts_with(prefix) || opt.option_id.starts_with(prefix))
        .map(|opt| opt.option_id.clone())
}

impl SessionManager {
    pub(crate) async fn approve_schedule(
        self: &std::sync::Arc<Self>,
        id: &str,
        title: String,
    ) -> Result<(), String> {
        let entry = self.lookup(id).await.map_err(|_| "Unknown Session")?;
        let mut record = entry.record.lock().await;
        if record.unattended.is_some() {
            self.deny(
                &mut record,
                zaino_protocol::DenialReason::InteractivePermissionRequired,
            );
            return Err("Unattended turn denied interactive permission".into());
        }
        if record.dto.archived || record.archiving || record.acp.is_none() {
            return Err("Session is no longer live".into());
        }
        let mut nonce = [0_u8; 16];
        getrandom::fill(&mut nonce).map_err(|_| "Cannot request approval")?;
        let request_id = format!("schedule-{:032x}", u128::from_be_bytes(nonce));
        let options = [("allow_once", "Create Schedule"), ("reject_once", "Deny")]
            .into_iter()
            .map(|(kind, name)| PermissionOptionDto {
                option_id: kind.into(),
                name: name.into(),
                kind: kind.into(),
            })
            .collect();
        let (reply, result) = tokio::sync::oneshot::channel();
        publish_permission(
            &mut record,
            &self.notifications,
            request_id.clone(),
            None,
            title,
            options,
            PermissionReply::Schedule(reply),
        );
        drop(record);
        let cleanup = SessionPermissionParams {
            session_id: id.into(),
            request_id,
            decision: PermissionDecision::Deny,
            option_id: None,
        };
        let sessions = self.clone();
        let cancel = tokio_util::sync::CancellationToken::new();
        let _on_disconnect = cancel.clone().drop_guard();
        tokio::spawn(async move {
            tokio::select! {
                () = cancel.cancelled() => (),
                () = tokio::time::sleep(std::time::Duration::from_secs(120)) => (),
            }
            drop(sessions.respond_permission(cleanup).await);
        });
        if matches!(result.await, Ok(true)) {
            Ok(())
        } else {
            Err("Schedule approval denied or cancelled".into())
        }
    }

    /// Answers a pending `session/request_permission` request.
    pub(crate) async fn respond_permission(
        &self,
        params: SessionPermissionParams,
    ) -> Result<SessionDto, SessionError> {
        let entry = self.lookup(&params.session_id).await?;
        let mut guard = entry.record.lock().await;
        if guard.dto.archived {
            return Err(SessionError::Archived {
                id: params.session_id,
            });
        }
        let chosen_option_id = {
            let Some(pending) = guard.pending_permissions.get(&params.request_id) else {
                return Err(SessionError::PermissionNotFound {
                    session_id: params.session_id,
                    request_id: params.request_id,
                });
            };
            match params.option_id {
                Some(explicit) => pending
                    .options
                    .iter()
                    .any(|option| option.option_id == explicit)
                    .then_some(explicit),
                None => pick_permission_option(&pending.options, params.decision),
            }
        };
        let Some(option_id) = chosen_option_id else {
            return Err(SessionError::NoMatchingPermissionOption {
                decision: params.decision,
            });
        };

        if guard.acp.is_none() {
            return Err(SessionError::ReadOnly {
                id: params.session_id,
                reason: "no live agent process".to_owned(),
            });
        }

        let Some(pending) = guard.pending_permissions.remove(&params.request_id) else {
            return Err(SessionError::PermissionNotFound {
                session_id: params.session_id,
                request_id: params.request_id,
            });
        };
        pending.answer(&option_id, params.decision)?;

        record_and_emit(
            &mut guard,
            &self.notifications,
            SessionEventKind::PermissionResolved {
                request_id: params.request_id,
                decision: params.decision,
            },
        );
        if guard.pending_permissions.is_empty() && guard.dto.state == SessionStateKind::NeedsYou {
            let state = if guard.active_turn.is_some() {
                SessionStateKind::Running
            } else {
                SessionStateKind::Idle
            };
            set_state(
                &mut guard,
                &self.notifications,
                state,
                Some("permission_resolved".to_owned()),
                None,
            );
        }

        Ok(guard.dto.clone())
    }
}
