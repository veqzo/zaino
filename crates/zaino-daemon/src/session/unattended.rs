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
    #[serde(default)]
    pub(crate) root: Option<String>,
    #[serde(default)]
    pub(crate) mode: Option<String>,
    #[serde(default)]
    pub(crate) started_at: Option<i64>,
    pub(crate) scheduled_at: i64,
}

impl Run {
    pub(super) fn wake_session(mut self, session_id: &str) -> PromptSource {
        self.root = Some(session_id.to_owned());
        PromptSource::Wake(self)
    }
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
    pub(super) required: Option<String>,
    pub(super) denied: bool,
    pub(super) limited: bool,
}

impl Unattended {
    pub(super) fn new(run: Run) -> Self {
        Self {
            run,
            required: None,
            denied: false,
            limited: false,
        }
    }
}

impl SessionRecord {
    pub(super) fn has_mode(&self, required: &str) -> bool {
        self.dto.mode.as_ref().is_some_and(|mode| {
            mode.current_id == required && mode.available.iter().any(|option| option.id == required)
        })
    }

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

/// A pending restore means that the Harness can differ from the shown mode.
fn keeps_current_mode(is_target: bool, forced: bool, restore_pending: bool) -> bool {
    is_target && !forced && !restore_pending
}

pub(super) type Denials = tokio::sync::mpsc::UnboundedSender<(Run, DenialReason)>;

impl SessionManager {
    pub(super) async fn end_triggers(&self, session_id: &str) -> anyhow::Result<()> {
        if let Some(triggers) = self.triggers.get() {
            triggers.archive(session_id).await?;
        }
        Ok(())
    }

    pub(super) async fn submit_wake(
        self: &Arc<Self>,
        session_id: &str,
        text: String,
        source: PromptSource,
        cancel: Arc<tokio_util::sync::CancellationToken>,
    ) -> Result<(SessionDto, Option<tokio::task::JoinHandle<bool>>), SessionError> {
        let run = source.run().cloned();
        tokio::select! {
            biased;
            () = cancel.cancelled() => {},
            result = self.submit_inner(session_id, text, source, Some(cancel.clone())) => return result,
        }
        let entry = self.lookup(session_id).await?;
        let _lifecycle = entry.lifecycle.lock().await;
        let record = entry.record.lock().await;
        if record.active_turn.is_none()
            && record.unattended.as_ref().is_some_and(|context| {
                run.as_ref().is_some_and(|run| {
                    context.run.heartbeat == run.heartbeat
                        && context.run.scheduled_at == run.scheduled_at
                })
            })
        {
            drop(record);
            Self::restore_mode(&entry, None, &self.notifications).await;
        }
        Err(SessionError::StartCancelled)
    }

    pub(crate) async fn wake_tracked(
        self: &Arc<Self>,
        session_id: &str,
        text: String,
        run: Run,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<bool, SessionError> {
        let (_, task) = self
            .submit_wake(
                session_id,
                text,
                run.wake_session(session_id),
                Arc::new(cancel),
            )
            .await?;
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
        guard: &mut SessionRecord,
        run: Option<&Run>,
    ) -> Result<(), SessionError> {
        if let Some(run) = run {
            if !guard.queue.is_empty() {
                return Err(SessionError::Busy {
                    id: guard.dto.id.clone(),
                    state: guard.dto.state,
                });
            }
            // A cold session/load can replace the stored choice with the Harness default.
            if guard.acp.is_none() && guard.restore_mode.is_none() {
                guard.restore_mode = guard.dto.mode.as_ref().map(|mode| mode.current_id.clone());
            }
            // Keep the origin until interactive admission, including late ACP permissions.
            guard.unattended = Some(Unattended::new(run.clone()));
        }
        Ok(())
    }

    fn mode_error(
        &self,
        record: &mut SessionRecord,
        unattended: bool,
        error: SessionError,
    ) -> SessionError {
        if !unattended {
            return error;
        }
        self.deny(record, DenialReason::ModeUnavailable);
        SessionError::UnattendedRefused(DenialReason::ModeUnavailable)
    }

    // The caller holds the lifecycle lock through publication of Idle or Error.
    pub(super) async fn restore_mode(
        entry: &super::SessionEntry,
        turn_id: Option<u64>,
        notifications: &Notifier,
    ) {
        let kind = SelectionKind::Mode;
        let (acp, session, target, config, reports) = {
            let mut record = entry.record.lock().await;
            let (Some(target), Some(acp), Some(session)) = (
                record.restore_mode.clone(),
                record.acp.clone(),
                record.agent_session_id.clone(),
            ) else {
                return;
            };
            if record.unattended.is_none() || (turn_id.is_some() && record.has_mode(&target)) {
                return;
            }
            match (&mut record.active_turn, turn_id) {
                (Some(turn), Some(id)) if turn.id == id => turn.restoring_mode = true,
                (None, None) => {}
                _ => return,
            }
            (
                acp,
                session,
                target,
                record.config_options.get(&kind).cloned(),
                record.selection_reports.get(&kind).copied().unwrap_or(0),
            )
        };
        // Keep the durable choice until interactive admission, even across a process exit.
        if acp
            .switch_selection(&session, kind, target.clone(), config, reports)
            .await
            .is_err()
            || !entry.record.lock().await.has_mode(&target)
        {
            warn_session(
                &mut *entry.record.lock().await,
                notifications,
                "Could not restore the Session mode. Will retry before the next prompt",
            );
        }
    }

    pub(super) async fn prepare_mode(
        &self,
        entry: &super::SessionEntry,
        acp: &super::AcpClient,
        agent_session_id: &str,
        run: Option<&Run>,
    ) -> Result<Option<String>, SessionError> {
        let kind = SelectionKind::Mode;
        let (target, reports, config) = {
            let mut record = entry.record.lock().await;
            let restore_pending = record.restore_mode.is_some();
            let user = record
                .restore_mode
                .clone()
                .or_else(|| record.dto.mode.as_ref().map(|m| m.current_id.clone()));
            let forced = run.and_then(|run| {
                run.mode
                    .as_deref()
                    .filter(|_| run.root.as_ref() == Some(&record.dto.id))
                    .or_else(|| self.harnesses.resolve(&record.dto.harness)?.asking_mode())
            });
            let target = if run.is_some() {
                forced.map(str::to_owned).or_else(|| user.clone())
            } else {
                record.restore_mode.clone()
            };
            let Some(target) = target else {
                return Ok(None);
            };
            let Some(mode) = record
                .dto
                .mode
                .as_ref()
                .filter(|m| m.available.iter().any(|o| o.id == target))
            else {
                return Err(self.mode_error(
                    &mut record,
                    run.is_some(),
                    SessionError::SelectionNotAdvertised(kind.name()),
                ));
            };
            let keep_current = run.is_some()
                && keeps_current_mode(mode.current_id == target, forced.is_some(), restore_pending);
            if run.is_some() {
                if let Some(context) = &mut record.unattended {
                    context.required = Some(target.clone());
                }
                // A crash after the ACP switch must never turn this mode into the user's choice.
                record.restore_mode = user;
                record
                    .store
                    .save_meta(&record.metadata())
                    .map_err(|e| SessionError::Config(e.into()))?;
            }
            if keep_current {
                return Ok(Some(target));
            }
            (
                target,
                record.selection_reports.get(&kind).copied().unwrap_or(0),
                record.config_options.get(&kind).cloned(),
            )
        };
        if let Err(error) = acp
            .switch_selection(agent_session_id, kind, target.clone(), config, reports)
            .await
        {
            let mut record = entry.record.lock().await;
            return Err(self.mode_error(&mut record, run.is_some(), error.into()));
        }
        Ok(Some(target))
    }

    pub(super) fn verify_prompt_mode(
        &self,
        record: &mut SessionRecord,
        target: Option<String>,
        unattended: bool,
    ) -> Result<(), SessionError> {
        if let Some(requested) = target {
            let reported = record
                .dto
                .mode
                .as_ref()
                .map_or_default(|m| m.current_id.clone());
            if !record.has_mode(&requested) {
                return Err(self.mode_error(
                    record,
                    unattended,
                    SessionError::SelectionMismatch {
                        kind: SelectionKind::Mode.name(),
                        requested,
                        reported,
                    },
                ));
            }
        }
        if !unattended {
            record.unattended = None;
            if record.restore_mode.take().is_some() {
                record.save_meta("failed to clear restored mode");
            }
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
                DenialReason::ModeUnavailable => {
                    "Harness did not offer, accept or keep the required mode"
                }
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
        schedule_request: None,
    };
    record.writes.outbox.push(JsonRpcNotification::new(
        NOTIFY_SESSION_ATTENTION,
        serde_json::json!(notice),
    ));
    warn_session(record, notifications, message);
}

#[cfg(test)]
mod tests {
    use super::keeps_current_mode;

    #[test]
    fn a_pending_restore_forces_the_mode_switch() {
        assert!(keeps_current_mode(true, false, false));
        assert!(!keeps_current_mode(true, false, true));
        assert!(!keeps_current_mode(true, true, false));
        assert!(!keeps_current_mode(false, false, false));
    }
}
