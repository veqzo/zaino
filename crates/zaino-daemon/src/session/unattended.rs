use super::acp::SelectionKind;
use super::prompts::PromptSource;
use super::{SessionError, SessionManager, SessionRecord, warn_session};
use crate::notify::Notifier;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use zaino_protocol::{
    AttentionKind, DenialReason, JsonRpcNotification, NOTIFY_SESSION_ATTENTION, SessionAttention,
    SessionDto,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Run {
    pub(crate) heartbeat: String,
    pub(crate) scheduled_at: i64,
}

// Keep reading pre-automation delivery receipts as bare sequence numbers.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum PendingResult {
    Interactive(u64),
    Unattended { seq: u64, run: Run },
}

pub(super) struct Unattended {
    pub(super) run: Run,
    pub(super) restore: Option<String>,
    pub(super) asking: Option<&'static str>,
    pub(super) denied: bool,
    pub(super) limited: bool,
}

impl Unattended {
    pub(super) fn new(run: Run) -> Self {
        Self {
            run,
            restore: None,
            asking: None,
            denied: false,
            limited: false,
        }
    }
}

impl SessionRecord {
    pub(super) fn limit_origin(&mut self, notifications: &Notifier) -> Option<Run> {
        self.active_turn.as_ref()?;
        let context = self.unattended.as_mut()?;
        if std::mem::replace(&mut context.limited, true) {
            return None;
        }
        let run = context.run.clone();
        notify(self, notifications, "Unattended turn reached a Usage limit");
        Some(run)
    }
}

impl SessionManager {
    pub(crate) async fn wake(
        self: &Arc<Self>,
        session_id: &str,
        text: String,
        run: Run,
    ) -> Result<SessionDto, SessionError> {
        self.submit(session_id, text, PromptSource::Wake(run)).await
    }

    pub(crate) async fn wake_tracked(
        self: &Arc<Self>,
        session_id: &str,
        text: String,
        run: Run,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<bool, SessionError> {
        let (_, task) = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(SessionError::StartCancelled),
            result = self.submit_inner(session_id, text, PromptSource::Wake(run), Some(cancel.clone())) => result?,
        };
        let Some(task) = task else {
            return Ok(false);
        };
        task.await.map_err(|_| SessionError::NotRunning {
            id: session_id.to_owned(),
        })
    }

    pub(crate) async fn agent_prompt(
        self: &Arc<Self>,
        session_id: &str,
        text: String,
        run: Option<Run>,
    ) -> Result<SessionDto, SessionError> {
        self.submit(session_id, text, PromptSource::Parent(run))
            .await
    }

    pub(super) fn admit_permissions(
        &self,
        guard: &mut SessionRecord,
        run: Option<&Run>,
    ) -> Result<Option<&'static str>, SessionError> {
        if run.is_some() && !guard.queue.is_empty() {
            return Err(SessionError::Busy {
                id: guard.dto.id.clone(),
                state: guard.dto.state,
            });
        }
        let mode = if let Some(run) = run {
            let Some(mode) = self
                .harnesses
                .resolve(&guard.dto.harness)
                .and_then(|a| a.unattended_mode())
            else {
                self.report_denial(guard, run, zaino_protocol::DenialReason::UnsafeHarness);
                return Err(SessionError::UnattendedRefused(
                    zaino_protocol::DenialReason::UnsafeHarness,
                ));
            };
            Some(mode)
        } else {
            None
        };
        // Keep the origin until the next admission. ACP can send a permission
        // request just after the prompt response, when active_turn is gone.
        if let Some(run) = run {
            let mut context = Unattended::new(run.clone());
            context.asking = mode;
            context.restore = guard
                .unattended
                .as_ref()
                .and_then(|c| c.restore.clone())
                .or_else(|| {
                    guard
                        .dto
                        .mode
                        .as_ref()
                        .filter(|m| Some(m.current_id.as_str()) != mode)
                        .map(|m| m.current_id.clone())
                });
            guard.unattended = Some(context);
        }

        Ok(mode)
    }

    pub(super) async fn force_asking_mode(
        &self,
        entry: &super::SessionEntry,
        acp: &super::AcpClient,
        agent_session_id: &str,
        mode: Option<&str>,
    ) -> Result<(), SessionError> {
        let kind = SelectionKind::Mode;
        let (target, reports, config) = {
            let record = entry.record.lock().await;
            let target = mode
                .map(str::to_owned)
                .or_else(|| record.unattended.as_ref()?.restore.clone());
            (
                target,
                record.selection_reports.get(&kind).copied().unwrap_or(0),
                record.config_options.get(&kind).cloned(),
            )
        };
        let Some(target) = target else { return Ok(()) };
        let selected = acp
            .switch_selection(agent_session_id, kind, target.clone(), config, reports)
            .await;
        if mode.is_none() {
            if let Some(reported) = selected?.mode
                && reported.current_id != target
            {
                return Err(SessionError::SelectionMismatch {
                    kind: kind.name(),
                    requested: target,
                    reported: reported.current_id,
                });
            }
        } else if selected.is_err() {
            let mut record = entry.record.lock().await;
            self.deny(
                &mut record,
                zaino_protocol::DenialReason::AskingModeUnavailable,
            );
            return Err(SessionError::UnattendedRefused(
                zaino_protocol::DenialReason::AskingModeUnavailable,
            ));
        }

        Ok(())
    }

    pub(super) fn verify_prompt_mode(
        &self,
        record: &mut SessionRecord,
        asking: Option<&str>,
    ) -> Result<(), SessionError> {
        let Some(asking) = asking else {
            record.unattended = None;
            return Ok(());
        };
        if record
            .dto
            .mode
            .as_ref()
            .is_none_or(|m| m.current_id != asking)
        {
            let reason = DenialReason::AskingModeUnavailable;
            self.deny(record, reason);
            return Err(SessionError::UnattendedRefused(reason));
        }
        Ok(())
    }

    pub(crate) async fn deny_tool(&self, id: &str, run: &Run) {
        if let Ok(entry) = self.lookup(id).await {
            let mut record = entry.record.lock().await;
            let reason = DenialReason::InteractivePermissionRequired;
            if record.unattended.as_ref().is_some_and(|c| {
                c.run.heartbeat == run.heartbeat && c.run.scheduled_at == run.scheduled_at
            }) {
                self.deny(&mut record, reason);
            } else {
                self.report_denial(&mut record, run, reason);
            }
        }
    }

    pub(super) fn deny(&self, record: &mut SessionRecord, reason: DenialReason) {
        let Some(context) = &mut record.unattended else {
            return;
        };
        if std::mem::replace(&mut context.denied, true) {
            return;
        }
        let run = context.run.clone();
        self.report_denial(record, &run, reason);
    }

    pub(super) async fn check_child_permissions(
        &self,
        parent: Option<&str>,
        run: Option<&Run>,
        adapter: &dyn super::SessionHarnessAdapter,
    ) -> Result<(), super::SessionError> {
        if let (Some(run), Some(parent)) = (run, parent)
            && adapter.unattended_mode().is_none()
        {
            let entry = self.lookup(parent).await?;
            let mut record = entry.record.lock().await;
            self.report_denial(&mut record, run, DenialReason::UnsafeHarness);
            return Err(super::SessionError::UnattendedRefused(
                DenialReason::UnsafeHarness,
            ));
        }
        Ok(())
    }

    pub(super) fn report_denial(
        &self,
        record: &mut SessionRecord,
        run: &Run,
        reason: DenialReason,
    ) {
        if let Some(tx) = self.denials.get()
            && tx.send((run.clone(), reason)).is_err()
        {
            tracing::error!("Heartbeat engine unavailable for denial");
        }
        notify(
            record,
            &self.notifications,
            match reason {
                DenialReason::UnsafeHarness => "Harness cannot guarantee unattended approvals",
                DenialReason::AskingModeUnavailable => "Harness refused asking mode",
                DenialReason::InteractivePermissionRequired => {
                    "Unattended turn denied interactive permission"
                }
            },
        );
    }
}

fn notify(record: &mut SessionRecord, notifications: &Notifier, message: &str) {
    let notice = SessionAttention {
        session_id: record.dto.id.clone(),
        seq: record.dto.latest_seq + 1,
        kind: AttentionKind::Error,
    };
    record.writes.outbox.push(JsonRpcNotification::new(
        NOTIFY_SESSION_ATTENTION,
        serde_json::json!(notice),
    ));
    warn_session(record, notifications, message);
}
