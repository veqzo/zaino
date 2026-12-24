//! Order of the requests of one connection (ARCHITECTURE.md, "Request order").

use std::collections::HashMap;

use serde_json::Value;
use tokio_util::sync::{CancellationToken, DropGuard};
use zaino_protocol as rpc;

/// A thing that requests change. Changes to the same thing keep their arrival order.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Lane {
    Store,
    Workspaces,
    Rtk,
    Shown,
    Session(String),
}

/// What one request waits for, and what later requests wait for because of it.
#[derive(Default)]
struct Rule {
    follows: Vec<Lane>,
    follows_sessions: bool,
    changes: Option<Lane>,
}

fn rule(method: &str, params: Option<&Value>) -> Rule {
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
        rpc::METHOD_CONFIG_ADOPT
        | rpc::METHOD_CONFIG_ADOPT_INTO_SOURCE
        | rpc::METHOD_CONFIG_REGENERATE
        | rpc::METHOD_CONFIG_APPROVE
        | rpc::METHOD_CONFIG_IMPORT_FILE
        | rpc::METHOD_SETTINGS_UPDATE
        | rpc::METHOD_LINEUP_ACTIVATE
        | rpc::METHOD_PACKAGES_ADD
        | rpc::METHOD_PACKAGES_DISCOVER
        | rpc::METHOD_PACKAGES_CHECK_UPDATES
        | rpc::METHOD_PACKAGES_UPDATE
        | rpc::METHOD_PACKAGES_REMOVE
        | rpc::METHOD_SYNC_RUN => changes(Lane::Store),
        rpc::METHOD_CONFIG_LIST
        | rpc::METHOD_CONFIG_READ
        | rpc::METHOD_SETTINGS_GET
        | rpc::METHOD_PACKAGES_LIST
        | rpc::METHOD_SYNC_STATUS
        | rpc::METHOD_LINEUP_LIST => follows(vec![Lane::Store]),
        rpc::METHOD_WORKSPACE_ADD
        | rpc::METHOD_WORKSPACE_CREATE_WORKTREE
        | rpc::METHOD_WORKSPACE_ARCHIVE
        | rpc::METHOD_WORKSPACE_RUN_SCRIPT => changes(Lane::Workspaces),
        rpc::METHOD_WORKSPACE_LIST
        | rpc::METHOD_WORKSPACE_DIFF
        | rpc::METHOD_WORKSPACE_FILE_DIFF
        | rpc::METHOD_DIRECTORIES_SUGGEST
        | rpc::METHOD_COMPLETE_PATHS => follows(vec![Lane::Workspaces]),
        // A start reads the Store and the Workspaces. Nothing waits for it.
        rpc::METHOD_SESSION_CREATE | rpc::METHOD_EFFECTIVE_COMPUTE => {
            follows(vec![Lane::Store, Lane::Workspaces])
        }
        rpc::METHOD_RTK_INSTALL => changes(Lane::Rtk),
        rpc::METHOD_RTK_WIRE => Rule {
            follows: vec![Lane::Rtk],
            changes: Some(Lane::Store),
            ..Rule::default()
        },
        rpc::METHOD_RTK_STATUS => follows(vec![Lane::Rtk, Lane::Store]),
        rpc::METHOD_SESSION_PROMPT
        | rpc::METHOD_SESSION_CANCEL
        | rpc::METHOD_SESSION_SET_MODEL
        | rpc::METHOD_SESSION_SET_MODE
        | rpc::METHOD_SESSION_PERMISSION
        | rpc::METHOD_SESSION_ARCHIVE
        | rpc::METHOD_SESSION_PROGRESS_PIN
        | rpc::METHOD_SESSION_PROGRESS_UNPIN
        | rpc::METHOD_SESSION_PROGRESS_REFRESH => Rule {
            changes: session(),
            ..Rule::default()
        },
        rpc::METHOD_SESSION_GET | rpc::METHOD_SESSION_SUBSCRIBE => {
            follows(session().into_iter().collect())
        }
        rpc::METHOD_SESSION_PROGRESS_SHOWN => changes(Lane::Shown),
        rpc::METHOD_DAEMON_SHUTDOWN | rpc::METHOD_DAEMON_RESTART => Rule {
            follows: vec![Lane::Store, Lane::Workspaces, Lane::Rtk],
            follows_sessions: true,
            ..Rule::default()
        },
        // `workspace.cancel_operation` must pass the operations it stops.
        _ => Rule::default(),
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
    pub(super) fn enter(&mut self, method: &str, params: Option<&Value>) -> Turn {
        let rule = rule(method, params);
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
        let prompt = order.enter(rpc::METHOD_SESSION_PROMPT, Some(&one));
        let permission = order.enter(rpc::METHOD_SESSION_PERMISSION, Some(&one));
        let get = order.enter(rpc::METHOD_SESSION_GET, Some(&one));
        let other = order.enter(rpc::METHOD_SESSION_PROMPT, Some(&two));
        let shutdown = order.enter(rpc::METHOD_DAEMON_SHUTDOWN, None);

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
        let settings = order.enter(rpc::METHOD_SETTINGS_UPDATE, None);
        let create = order.enter(rpc::METHOD_SESSION_CREATE, None);
        let diff = order.enter(rpc::METHOD_WORKSPACE_DIFF, None);
        let list = order.enter(rpc::METHOD_SESSION_LIST, None);
        assert!(!ready(&create).await);
        assert!(ready(&diff).await && ready(&list).await);
        drop(settings);
        assert!(ready(&create).await);
        let next = order.enter(rpc::METHOD_SETTINGS_UPDATE, None);
        assert!(ready(&next).await);
    }
}
