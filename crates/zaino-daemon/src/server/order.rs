//! Order of the requests of one connection (ARCHITECTURE.md, "Request order").

#![deny(clippy::wildcard_enum_match_arm)]

use std::collections::HashMap;

use serde_json::Value;
use tokio_util::sync::{CancellationToken, DropGuard};
use zaino_protocol::Method;

/// A thing that requests change. Changes to the same thing keep their arrival order.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Lane {
    Store,
    Workspaces,
    Rtk,
    Shown,
    Heartbeats,
    Session(String),
}

/// What one request waits for, and what later requests wait for because of it.
#[derive(Default)]
struct Rule {
    follows: Vec<Lane>,
    follows_sessions: bool,
    changes: Option<Lane>,
}

fn rule(method: Method, params: Option<&Value>) -> Rule {
    let session = || {
        params
            .and_then(|params| params.get("session_id"))
            .and_then(Value::as_str)
            .map(|id| Lane::Session(id.to_owned()))
    };
    let changes = |lane| Rule {
        changes: Some(lane),
        ..Rule::default()
    };
    let follows = |follows| Rule {
        follows,
        ..Rule::default()
    };
    match method {
        Method::ConfigAdopt
        | Method::ConfigAdoptIntoSource
        | Method::ConfigRegenerate
        | Method::ConfigApprove
        | Method::ConfigImportFile
        | Method::RelayManage
        | Method::SettingsUpdate
        | Method::LineupActivate
        | Method::LineupUpdate
        | Method::PackagesAdd
        | Method::PackagesDiscover
        | Method::PackagesCheckUpdates
        | Method::PackagesUpdate
        | Method::PackagesRemove
        | Method::SyncRun => changes(Lane::Store),
        Method::ConfigList
        | Method::ConfigRead
        | Method::SettingsGet
        | Method::PackagesList
        | Method::SyncStatus
        | Method::LineupList => follows(vec![Lane::Store]),
        Method::WorkspaceAdd
        | Method::WorkspaceCreateWorktree
        | Method::WorkspaceArchive
        | Method::WorkspaceRunScript => changes(Lane::Workspaces),
        Method::WorkspaceList
        | Method::WorkspaceDiff
        | Method::WorkspaceFileDiff
        | Method::DirectoriesSuggest
        | Method::CompletePaths => follows(vec![Lane::Workspaces]),
        // A start reads the Store and the Workspaces. Nothing waits for it.
        Method::SessionCreate | Method::EffectiveCompute => {
            follows(vec![Lane::Store, Lane::Workspaces])
        }
        Method::ScheduleCreate | Method::ScheduleUpdate | Method::ScheduleRequestApprove => Rule {
            follows: vec![Lane::Store, Lane::Workspaces],
            changes: Some(Lane::Heartbeats),
            ..Rule::default()
        },
        Method::SchedulePause
        | Method::ScheduleResume
        | Method::ScheduleDelete
        | Method::ScheduleRequestDeny
        | Method::PrWatchCreate
        | Method::HeartbeatCreate
        | Method::HeartbeatUpdate
        | Method::PrWatchUpdate
        | Method::PrWatchPause
        | Method::HeartbeatPause
        | Method::PrWatchResume
        | Method::HeartbeatResume
        | Method::PrWatchDelete
        | Method::HeartbeatDelete => changes(Lane::Heartbeats),
        Method::ScheduleList
        | Method::ScheduleHistory
        | Method::ScheduleRequestList
        | Method::PrWatchList
        | Method::HeartbeatList
        | Method::PrWatchHistory
        | Method::HeartbeatHistory => follows(vec![Lane::Heartbeats]),
        Method::RtkInstall => changes(Lane::Rtk),
        Method::RtkWire => Rule {
            follows: vec![Lane::Rtk],
            changes: Some(Lane::Store),
            ..Rule::default()
        },
        Method::RtkStatus => follows(vec![Lane::Rtk, Lane::Store]),
        Method::SessionPrompt
        | Method::SessionCancel
        | Method::SessionUpload
        | Method::SessionSetModel
        | Method::SessionSetMode
        | Method::SessionPermission
        | Method::SessionArchive
        | Method::SessionProgressPin
        | Method::SessionProgressUnpin
        | Method::SessionProgressRefresh => Rule {
            changes: session(),
            ..Rule::default()
        },
        Method::SessionGet | Method::SessionSubscribe | Method::SessionImageRead => {
            follows(session().into_iter().collect())
        }
        Method::SessionProgressShown => changes(Lane::Shown),
        Method::DaemonShutdown | Method::DaemonRestart => Rule {
            follows: vec![Lane::Store, Lane::Workspaces, Lane::Rtk, Lane::Heartbeats],
            follows_sessions: true,
            ..Rule::default()
        },
        // `workspace.cancel_operation` must pass the operations it stops.
        Method::Initialize
        | Method::ClientFocus
        | Method::DaemonStatus
        | Method::SessionList
        | Method::UsageGet
        | Method::UsageRefresh
        | Method::WorkspaceCancelOperation
        | Method::RequestCancel => Rule::default(),
    }
}

/// The last change of each thing. A token is cancelled when its request ends.
#[derive(Default)]
pub(super) struct Order(HashMap<Lane, CancellationToken>);

/// The place of one request in the order.
pub(super) struct Turn {
    after: Vec<CancellationToken>,
    /// True when later requests wait for this one.
    pub(super) holds_order: bool,
    _done: DropGuard,
}

impl Order {
    /// Call this in arrival order.
    pub(super) fn enter(&mut self, method: Option<Method>, params: Option<&Value>) -> Turn {
        let rule = method.map_or_else(Rule::default, |method| rule(method, params));
        let done = CancellationToken::new();
        let after = self
            .0
            .iter()
            .filter(|(lane, _)| {
                rule.follows.contains(lane)
                    || rule.changes.as_ref() == Some(lane)
                    || (rule.follows_sessions && matches!(lane, Lane::Session(_)))
            })
            .map(|(_, previous)| previous.clone())
            .collect();
        let holds_order = rule.changes.is_some();
        if let Some(lane) = rule.changes {
            self.0.insert(lane, done.clone());
        }
        self.0.retain(|_, token| !token.is_cancelled());
        Turn {
            after,
            holds_order,
            _done: done.drop_guard(),
        }
    }
}

impl Turn {
    /// Waits for the earlier changes. The request ends when the Turn is dropped.
    pub(super) async fn wait(&self) {
        for previous in &self.after {
            previous.cancelled().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_requests_have_no_ordering_constraints() {
        for method in [
            Method::Initialize,
            Method::DaemonStatus,
            Method::SessionList,
            Method::UsageGet,
            Method::UsageRefresh,
            Method::WorkspaceCancelOperation,
        ] {
            let rule = rule(method, None);
            assert!(rule.follows.is_empty());
            assert!(!rule.follows_sessions);
            assert!(rule.changes.is_none());
        }
    }

    async fn ready(turn: &Turn) -> bool {
        tokio::time::timeout(std::time::Duration::from_millis(20), turn.wait())
            .await
            .is_ok()
    }

    #[tokio::test]
    async fn requests_of_one_session_keep_their_order() {
        let mut order = Order::default();
        let one = serde_json::json!({"session_id": "sess-1"});
        let two = serde_json::json!({"session_id": "sess-2"});
        let prompt = order.enter(Some(Method::SessionPrompt), Some(&one));
        let permission = order.enter(Some(Method::SessionPermission), Some(&one));
        let get = order.enter(Some(Method::SessionGet), Some(&one));
        let other = order.enter(Some(Method::SessionPrompt), Some(&two));
        let shutdown = order.enter(Some(Method::DaemonShutdown), None);

        assert!(ready(&prompt).await && ready(&other).await);
        assert!(!ready(&permission).await && !ready(&get).await);
        drop(prompt);
        assert!(ready(&permission).await && !ready(&get).await);
        drop(permission);
        assert!(ready(&get).await && !ready(&shutdown).await);
        drop(other);
        assert!(ready(&shutdown).await);
    }

    #[tokio::test]
    async fn a_start_follows_changes_and_blocks_nothing() {
        let mut order = Order::default();
        let settings = order.enter(Some(Method::SettingsUpdate), None);
        let create = order.enter(Some(Method::SessionCreate), None);
        let diff = order.enter(Some(Method::WorkspaceDiff), None);
        let list = order.enter(Some(Method::SessionList), None);
        assert!(!ready(&create).await);
        assert!(ready(&diff).await && ready(&list).await);
        drop(settings);
        assert!(ready(&create).await);
        let next = order.enter(Some(Method::SettingsUpdate), None);
        assert!(ready(&next).await);
    }
}
