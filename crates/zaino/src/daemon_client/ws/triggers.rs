//! Trigger RPC helpers for [`WsDaemonClient`].

use zaino_protocol::{
    Heartbeat, HeartbeatCreate, HeartbeatId, HeartbeatRun, METHOD_HEARTBEAT_CREATE,
    METHOD_HEARTBEAT_DELETE, METHOD_HEARTBEAT_HISTORY, METHOD_HEARTBEAT_LIST,
    METHOD_HEARTBEAT_PAUSE, METHOD_HEARTBEAT_RESUME, METHOD_HEARTBEAT_UPDATE,
    METHOD_PR_WATCH_CREATE, METHOD_PR_WATCH_DELETE, METHOD_PR_WATCH_HISTORY, METHOD_PR_WATCH_LIST,
    METHOD_PR_WATCH_PAUSE, METHOD_PR_WATCH_RESUME, METHOD_PR_WATCH_UPDATE, METHOD_SCHEDULE_CREATE,
    METHOD_SCHEDULE_DELETE, METHOD_SCHEDULE_HISTORY, METHOD_SCHEDULE_LIST, METHOD_SCHEDULE_PAUSE,
    METHOD_SCHEDULE_REQUEST_APPROVE, METHOD_SCHEDULE_REQUEST_DENY, METHOD_SCHEDULE_REQUEST_LIST,
    METHOD_SCHEDULE_RESUME, METHOD_SCHEDULE_UPDATE, PrWatch, PrWatchCreate, Schedule,
    ScheduleCreate, ScheduleRequest, ScheduleRequestApprove, TriggerUpdate,
};

use super::WsDaemonClient;
use crate::daemon_client::{ClientFuture, TriggerAction, TriggerKind};

impl WsDaemonClient {
    pub(super) fn call_heartbeat_list(&self) -> ClientFuture<'_, Vec<Heartbeat>> {
        Box::pin(async move { self.call::<(), _>(METHOD_HEARTBEAT_LIST, None).await })
    }

    pub(super) fn call_heartbeat_create(
        &self,
        params: HeartbeatCreate,
    ) -> ClientFuture<'_, Heartbeat> {
        Box::pin(async move { self.call(METHOD_HEARTBEAT_CREATE, Some(&params)).await })
    }

    pub(super) fn call_heartbeat_update(
        &self,
        params: TriggerUpdate<HeartbeatCreate>,
    ) -> ClientFuture<'_, Heartbeat> {
        Box::pin(async move { self.call(METHOD_HEARTBEAT_UPDATE, Some(&params)).await })
    }

    pub(super) fn call_schedule_list(&self) -> ClientFuture<'_, Vec<Schedule>> {
        Box::pin(async move { self.call::<(), _>(METHOD_SCHEDULE_LIST, None).await })
    }

    pub(super) fn call_schedule_create(
        &self,
        params: ScheduleCreate,
    ) -> ClientFuture<'_, Schedule> {
        Box::pin(async move { self.call(METHOD_SCHEDULE_CREATE, Some(&params)).await })
    }

    pub(super) fn call_schedule_update(
        &self,
        params: TriggerUpdate<ScheduleCreate>,
    ) -> ClientFuture<'_, Schedule> {
        Box::pin(async move { self.call(METHOD_SCHEDULE_UPDATE, Some(&params)).await })
    }

    pub(super) fn call_schedule_request_list(&self) -> ClientFuture<'_, Vec<ScheduleRequest>> {
        Box::pin(async move { self.call::<(), _>(METHOD_SCHEDULE_REQUEST_LIST, None).await })
    }

    pub(super) fn call_schedule_request_approve(
        &self,
        params: ScheduleRequestApprove,
    ) -> ClientFuture<'_, Schedule> {
        Box::pin(async move {
            self.call(METHOD_SCHEDULE_REQUEST_APPROVE, Some(&params))
                .await
        })
    }

    pub(super) fn call_schedule_request_deny(&self, id: String) -> ClientFuture<'_, ()> {
        let params = HeartbeatId { id };
        Box::pin(async move {
            let _: serde_json::Value = self
                .call(METHOD_SCHEDULE_REQUEST_DENY, Some(&params))
                .await?;
            Ok(())
        })
    }

    pub(super) fn call_pr_watch_list(&self) -> ClientFuture<'_, Vec<PrWatch>> {
        Box::pin(async move { self.call::<(), _>(METHOD_PR_WATCH_LIST, None).await })
    }

    pub(super) fn call_pr_watch_create(&self, params: PrWatchCreate) -> ClientFuture<'_, PrWatch> {
        Box::pin(async move { self.call(METHOD_PR_WATCH_CREATE, Some(&params)).await })
    }

    pub(super) fn call_pr_watch_update(
        &self,
        params: TriggerUpdate<PrWatchCreate>,
    ) -> ClientFuture<'_, PrWatch> {
        Box::pin(async move { self.call(METHOD_PR_WATCH_UPDATE, Some(&params)).await })
    }

    pub(super) fn call_trigger_action(
        &self,
        kind: TriggerKind,
        id: String,
        action: TriggerAction,
    ) -> ClientFuture<'_, ()> {
        let method = match (kind, action) {
            (TriggerKind::Heartbeat, TriggerAction::Pause) => METHOD_HEARTBEAT_PAUSE,
            (TriggerKind::Heartbeat, TriggerAction::Resume) => METHOD_HEARTBEAT_RESUME,
            (TriggerKind::Heartbeat, TriggerAction::Delete) => METHOD_HEARTBEAT_DELETE,
            (TriggerKind::Schedule, TriggerAction::Pause) => METHOD_SCHEDULE_PAUSE,
            (TriggerKind::Schedule, TriggerAction::Resume) => METHOD_SCHEDULE_RESUME,
            (TriggerKind::Schedule, TriggerAction::Delete) => METHOD_SCHEDULE_DELETE,
            (TriggerKind::PrWatch, TriggerAction::Pause) => METHOD_PR_WATCH_PAUSE,
            (TriggerKind::PrWatch, TriggerAction::Resume) => METHOD_PR_WATCH_RESUME,
            (TriggerKind::PrWatch, TriggerAction::Delete) => METHOD_PR_WATCH_DELETE,
        };
        let params = HeartbeatId { id };
        Box::pin(async move {
            let _: serde_json::Value = self.call(method, Some(&params)).await?;
            Ok(())
        })
    }

    pub(super) fn call_trigger_history(
        &self,
        kind: TriggerKind,
        id: String,
    ) -> ClientFuture<'_, Vec<HeartbeatRun>> {
        let method = match kind {
            TriggerKind::Heartbeat => METHOD_HEARTBEAT_HISTORY,
            TriggerKind::Schedule => METHOD_SCHEDULE_HISTORY,
            TriggerKind::PrWatch => METHOD_PR_WATCH_HISTORY,
        };
        let params = HeartbeatId { id };
        Box::pin(async move { self.call(method, Some(&params)).await })
    }
}
