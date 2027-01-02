//! Daemon calls behind the dialog, request cards and rows.

use gpui::Context;

use crate::daemon_client::{TriggerAction, TriggerKind};
use crate::model::triggers::{CreateTriggerRequest, FormErrorField, PendingDelete, TriggerKey};

use super::{TriggersEvent, TriggersPage, requests};

impl TriggersPage {
    pub(crate) fn submit_create(&mut self, cx: &mut Context<Self>) {
        let default_repo = self
            .model
            .create_form
            .as_ref()
            .and_then(|form| self.model.session_repo(form.target_id.trim()))
            .unwrap_or("")
            .to_owned();
        let Some(form) = self.model.create_form.as_mut() else {
            return;
        };
        if form.submitting {
            return;
        }
        let request = match form.build_request_with_repo(&default_repo) {
            Ok(request) => request,
            Err((field, message)) => {
                form.error_field = Some(field);
                form.error = Some(message);
                cx.notify();
                return;
            }
        };
        let Some(client) = self.client.clone() else {
            form.error_field = Some(FormErrorField::General);
            form.error = Some("Not connected to a Daemon.".to_owned());
            cx.notify();
            return;
        };
        let kind = form.kind;
        let editing_id = form.editing_id.clone();
        let is_edit = editing_id.is_some();
        form.submitting = true;
        form.error = None;
        form.error_field = None;
        cx.notify();
        let future = async move {
            match (request, editing_id) {
                (CreateTriggerRequest::Heartbeat(config), Some(id)) => client
                    .heartbeat_update(zaino_protocol::TriggerUpdate { id, config })
                    .await
                    .map(|_| ())
                    .map_err(|err| err.to_string()),
                (CreateTriggerRequest::Schedule(config), Some(id)) => client
                    .schedule_update(zaino_protocol::TriggerUpdate { id, config })
                    .await
                    .map(|_| ())
                    .map_err(|err| err.to_string()),
                (CreateTriggerRequest::PrWatch(config), Some(id)) => client
                    .pr_watch_update(zaino_protocol::TriggerUpdate { id, config })
                    .await
                    .map(|_| ())
                    .map_err(|err| err.to_string()),
                (CreateTriggerRequest::Heartbeat(params), None) => client
                    .heartbeat_create(params)
                    .await
                    .map(|_| ())
                    .map_err(|err| err.to_string()),
                (CreateTriggerRequest::Schedule(params), None) => client
                    .schedule_create(params)
                    .await
                    .map(|_| ())
                    .map_err(|err| err.to_string()),
                (CreateTriggerRequest::PrWatch(params), None) => client
                    .pr_watch_create(params)
                    .await
                    .map(|_| ())
                    .map_err(|err| err.to_string()),
            }
        };
        self.spawn_op(
            cx,
            future,
            move |page, result, cx| match result {
                Ok(()) => {
                    page.model.create_form = None;
                    page.model.action_error = None;
                    let verb = if is_edit { "updated" } else { "created" };
                    cx.emit(TriggersEvent::Toast {
                        text: format!("{} {verb}.", kind.label()),
                        is_error: false,
                    });
                    page.reload(cx);
                }
                Err(message) => {
                    if let Some(form) = &mut page.model.create_form {
                        form.submitting = false;
                        form.error_field = Some(FormErrorField::General);
                        form.error = Some(message.clone());
                    }
                    cx.emit(TriggersEvent::Toast {
                        text: message,
                        is_error: true,
                    });
                }
            },
            |page| {
                if let Some(form) = &mut page.model.create_form {
                    form.submitting = false;
                    form.error_field = Some(FormErrorField::General);
                    form.error = Some("Request was cancelled.".to_owned());
                }
            },
        );
    }

    pub(crate) fn approve_request(
        &mut self,
        id: String,
        content_hash: String,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let ready = self.request_shown_at.get(&id).is_some_and(|(hash, seen)| {
            hash == &content_hash
                && cx.background_executor().now().duration_since(*seen) >= requests::APPROVE_GUARD
        });
        let capped = self
            .model
            .snapshot
            .schedule_requests
            .iter()
            .any(|request| request.id == id && request.cap_reached.is_some());
        if !ready || capped {
            return;
        }
        self.model.busy_request = Some(id.clone());
        self.model.request_error = None;
        self.changed_request_notice = None;
        cx.notify();
        let req_id = id.clone();
        let future = async move {
            client
                .schedule_request_approve(zaino_protocol::ScheduleRequestApprove {
                    id: req_id,
                    content_hash,
                })
                .await
                .map(|_| ())
                .map_err(|err| err.to_string())
        };
        self.spawn_op(
            cx,
            future,
            move |page, result, cx| {
                if page.model.busy_request.as_deref() == Some(id.as_str()) {
                    page.model.busy_request = None;
                }
                match result {
                    Ok(()) => {
                        cx.emit(TriggersEvent::Toast {
                            text: "Schedule approved.".to_owned(),
                            is_error: false,
                        });
                        page.reload(cx);
                    }
                    Err(message) => {
                        if message.to_ascii_lowercase().contains("changed") {
                            page.changed_request_notice = Some(id);
                            page.reload(cx);
                        } else {
                            page.model.request_error = Some((id, message));
                        }
                    }
                }
            },
            move |page| {
                page.model.busy_request = None;
            },
        );
    }

    pub(crate) fn deny_request(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.model.busy_request = Some(id.clone());
        self.model.request_error = None;
        cx.notify();
        let req_id = id.clone();
        let future = async move {
            client
                .schedule_request_deny(req_id)
                .await
                .map_err(|err| err.to_string())
        };
        self.spawn_op(
            cx,
            future,
            move |page, result, cx| {
                if page.model.busy_request.as_deref() == Some(id.as_str()) {
                    page.model.busy_request = None;
                }
                match result {
                    Ok(()) => {
                        cx.emit(TriggersEvent::Toast {
                            text: "Schedule request denied.".to_owned(),
                            is_error: false,
                        });
                        page.reload(cx);
                    }
                    Err(message) => {
                        page.model.request_error = Some((id, message));
                    }
                }
            },
            move |page| {
                page.model.busy_request = None;
            },
        );
    }

    pub(crate) fn run_action(
        &mut self,
        kind: TriggerKind,
        id: String,
        action: TriggerAction,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let key = TriggerKey::new(kind, id.clone());
        self.model.busy = Some(key.clone());
        self.model.action_error = None;
        self.model.row_error = None;
        if action == TriggerAction::Delete {
            self.model.confirm_delete = None;
        }
        cx.notify();
        let future = async move {
            client
                .trigger_action(kind, id, action)
                .await
                .map_err(|err| err.to_string())
        };
        let apply_key = key.clone();
        self.spawn_op(
            cx,
            future,
            move |page, result, cx| {
                if page.model.busy.as_ref() == Some(&apply_key) {
                    page.model.busy = None;
                }
                match result {
                    Ok(()) => {
                        if action == TriggerAction::Delete {
                            page.model.histories.remove(&apply_key);
                            if page.model.expanded.as_ref() == Some(&apply_key) {
                                page.model.expanded = None;
                            }
                        }
                        let verb = match action {
                            TriggerAction::Pause => "paused",
                            TriggerAction::Resume => "resumed",
                            TriggerAction::Delete => "deleted",
                        };
                        cx.emit(TriggersEvent::Toast {
                            text: format!("{} {verb}.", kind.label()),
                            is_error: false,
                        });
                        page.reload(cx);
                    }
                    Err(message) => {
                        page.model.row_error = Some((apply_key, message.clone()));
                        cx.emit(TriggersEvent::Toast {
                            text: message,
                            is_error: true,
                        });
                    }
                }
            },
            move |page| {
                if page.model.busy.as_ref() == Some(&key) {
                    page.model.busy = None;
                }
                page.model.row_error = Some((key, "Trigger action was cancelled.".to_owned()));
            },
        );
    }

    pub(crate) fn request_delete(
        &mut self,
        kind: TriggerKind,
        id: String,
        label: String,
        running: bool,
        cx: &mut Context<Self>,
    ) {
        self.model.confirm_delete = Some(PendingDelete {
            kind,
            id,
            label,
            running,
        });
        self.model.row_error = None;
        cx.notify();
    }

    pub(crate) fn cancel_delete(&mut self, cx: &mut Context<Self>) {
        self.model.confirm_delete = None;
        cx.notify();
    }
}
