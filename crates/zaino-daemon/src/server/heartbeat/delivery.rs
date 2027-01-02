use super::Target;
use crate::session::{Run, SessionError, SessionManager};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use zaino_protocol::{DenialReason, RunOutcome, ScheduleResult};

#[derive(Clone, Debug)]
pub(super) struct Delivery {
    pub(super) outcome: RunOutcome,
    pub(super) reason: Option<DenialReason>,
    pub(super) failure_reason: Option<String>,
    pub(super) schedule: Option<ScheduleResult>,
    /// True only when this delivery stopped because its cancellation token fired.
    pub(super) cancelled: bool,
}

impl Delivery {
    pub(super) fn plain(outcome: RunOutcome) -> Self {
        Self {
            outcome,
            reason: None,
            failure_reason: None,
            schedule: None,
            cancelled: false,
        }
    }

    pub(super) fn cancelled() -> Self {
        Self {
            outcome: RunOutcome::Failed,
            reason: None,
            failure_reason: None,
            schedule: None,
            cancelled: true,
        }
    }
}

pub(super) async fn deliver(
    sessions: Arc<SessionManager>,
    config: Target,
    run: Run,
    cancel: CancellationToken,
) -> Delivery {
    let (session_id, prompt) = match config {
        Target::Watch { config, prompt, .. } => (config.session_id, prompt),
        Target::Session(config) => (config.session_id, config.prompt),
        Target::Schedule(config) => {
            let result = sessions.run_schedule(config, run, cancel).await;
            return Delivery {
                outcome: result.outcome,
                reason: result.reason,
                failure_reason: result.failure_reason,
                schedule: result.schedule,
                cancelled: result.cancelled,
            };
        }
    };
    match sessions
        .wake_tracked(&session_id, prompt, run, cancel)
        .await
    {
        Ok(true) | Err(SessionError::StartCancelled) => Delivery::cancelled(),
        Ok(false) => Delivery::plain(RunOutcome::Submitted),
        Err(SessionError::UnattendedRefused(denial)) => Delivery {
            outcome: RunOutcome::Refused,
            reason: Some(denial),
            failure_reason: None,
            schedule: None,
            cancelled: false,
        },
        Err(SessionError::Busy { .. }) => Delivery::plain(RunOutcome::SkippedBusy),
        Err(SessionError::NotFound { .. }) => Delivery::plain(RunOutcome::Missing),
        Err(SessionError::Archived { .. }) => Delivery::plain(RunOutcome::Archived),
        Err(_) => Delivery::plain(RunOutcome::Failed),
    }
}
