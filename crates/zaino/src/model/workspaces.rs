//! Workspace navigation and Client-local tab sets.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast::{self, error::RecvError};
use zaino_protocol::{SessionDto, SessionListParams, WorkspaceDto};

use super::settings::{ClientSettingsError, load_client_json, save_client_json};
use crate::daemon_client::{DaemonClient, DaemonClientError, DaemonNotification};

/// Orders Sessions by the number in their ID before falling back to text order.
fn compare_session_ids(a: &str, b: &str) -> std::cmp::Ordering {
    session_id_number(a)
        .cmp(&session_id_number(b))
        .then_with(|| a.cmp(b))
}

/// Returns the trailing decimal number of a Session ID, if it has one.
fn session_id_number(id: &str) -> Option<u64> {
    let start = id
        .rfind(|ch: char| !ch.is_ascii_digit())
        .map_or(0, |i| i + 1);
    if start == id.len() {
        return None;
    }
    id[start..].parse().ok()
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct SessionKey(String);

impl SessionKey {
    fn new(id: &str) -> Self {
        Self(id.to_owned())
    }
}

impl Ord for SessionKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        compare_session_ids(&self.0, &other.0)
    }
}

impl PartialOrd for SessionKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DaemonId(pub(crate) Option<String>);

impl DaemonId {
    pub(crate) fn tabs_file(&self) -> String {
        use sha2::{Digest as _, Sha256};
        match &self.0 {
            None => "workspace-tabs.json".into(),
            Some(destination) => format!(
                "workspace-tabs-{:x}.json",
                Sha256::digest(destination.as_bytes())
            ),
        }
    }
}

/// Wire IDs are unique only within their originating Daemon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OwnedByDaemon<T> {
    pub(crate) daemon: DaemonId,
    value: T,
}
impl<T> std::ops::Deref for OwnedByDaemon<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.value
    }
}

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub(crate) enum Tab {
    Session(String),
    Diff {
        session: String,
        path: String,
    },
    View {
        session: String,
        seq: u64,
        #[serde(default)]
        title: String,
    },
    NewSession,
}

impl Tab {
    pub(crate) fn session_id(&self) -> Option<&str> {
        match self {
            Self::Session(id) | Self::Diff { session: id, .. } | Self::View { session: id, .. } => {
                Some(id)
            }
            Self::NewSession => None,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
struct TabSet {
    tabs: Vec<Tab>,
    active: Option<Tab>,
}

impl TabSet {
    fn close_sessions(&mut self, should_close: impl Fn(&str) -> bool) {
        // Drop the active tab last so fallback only considers tabs that will survive.
        let mut closed: Vec<_> = self
            .tabs
            .iter()
            .filter(|tab| tab.session_id().is_some_and(&should_close))
            .cloned()
            .collect();
        closed.sort_by_key(|tab| Some(tab) == self.active.as_ref());
        for tab in closed {
            self.close(&tab);
        }
    }

    fn close(&mut self, tab: &Tab) -> bool {
        let Some(index) = self.tabs.iter().position(|item| item == tab) else {
            return false;
        };
        self.tabs.remove(index);
        if self.active.as_ref() == Some(tab) {
            let session = match tab {
                Tab::Diff { session, .. } | Tab::View { session, .. } => self
                    .tabs
                    .iter()
                    .find(|item| matches!(item, Tab::Session(id) if id == session)),
                _ => None,
            };
            self.active = session
                .or_else(|| self.tabs.get(index.saturating_sub(1)))
                .cloned();
        }
        true
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub(crate) struct TabLayout {
    current: Option<String>,
    sets: BTreeMap<String, TabSet>,
}

impl TabLayout {
    pub(crate) fn load(path: &Path) -> Result<Self, ClientSettingsError> {
        load_client_json(path)
    }

    pub(crate) fn save(&self, path: &Path) -> Result<(), ClientSettingsError> {
        save_client_json(self, path)
    }
}

#[derive(Clone, Default, Eq, PartialEq)]
pub(crate) struct WorkspaceSnapshot {
    model_catalogs: BTreeMap<String, Vec<String>>,
    workspaces: Vec<OwnedByDaemon<WorkspaceDto>>,
    sessions: BTreeMap<SessionKey, OwnedByDaemon<SessionDto>>,
}

impl WorkspaceSnapshot {
    pub(crate) async fn fetch(
        client: &dyn DaemonClient,
        daemon: &DaemonId,
    ) -> Result<Self, DaemonClientError> {
        let (workspaces, sessions) = tokio::try_join!(
            client.workspace_list(),
            client.session_list(SessionListParams::all()),
        )?;
        let model_catalogs = sessions.model_catalogs;
        let sessions = sessions
            .sessions
            .into_iter()
            .filter(|session| {
                workspaces
                    .workspaces
                    .iter()
                    .any(|ws| ws.id == session.workspace_id)
            })
            .map(|session| {
                let key = SessionKey::new(&session.id);
                (
                    key,
                    OwnedByDaemon {
                        daemon: daemon.clone(),
                        value: session,
                    },
                )
            })
            .collect();
        Ok(Self {
            model_catalogs,
            workspaces: workspaces
                .workspaces
                .into_iter()
                .map(|value| OwnedByDaemon {
                    daemon: daemon.clone(),
                    value,
                })
                .collect(),
            sessions,
        })
    }
}

/// Tells when to read the lists of one Daemon again.
pub(crate) struct ListFeed {
    /// `None` for an older Daemon, which does not announce changes.
    announced: Option<broadcast::Receiver<DaemonNotification>>,
}

impl ListFeed {
    /// Create it before the first read, so no change gets lost.
    pub(crate) fn new(client: &dyn DaemonClient, announces: bool) -> Self {
        Self {
            announced: announces.then(|| client.subscribe_notifications()),
        }
    }

    pub(crate) fn announces(&self) -> bool {
        self.announced.is_some()
    }

    /// Call it before each read. The read covers all earlier announcements.
    pub(crate) fn start_read(&mut self) {
        if let Some(announced) = &mut self.announced {
            *announced = announced.resubscribe();
        }
    }

    /// Completes when the lists can be old: after an announcement, or after the
    /// Client missed notifications. It never completes for an older Daemon.
    pub(crate) async fn changed(&mut self) {
        if let Some(announced) = &mut self.announced {
            loop {
                match announced.recv().await {
                    Ok(DaemonNotification::ListsChanged) | Err(RecvError::Lagged(_)) => return,
                    Ok(_) => {}
                    Err(RecvError::Closed) => break,
                }
            }
        }
        std::future::pending::<()>().await;
    }
}

#[derive(Clone, Default, PartialEq)]
pub(crate) struct Workspaces {
    pub(crate) layout: TabLayout,
    snapshot: std::sync::Arc<WorkspaceSnapshot>,
    loaded: bool,
    /// Sessions that had a tab since this Client started. It is not saved.
    opened: BTreeSet<String>,
    /// Next `apply` replaces every Session even if its `latest_seq` is lower.
    replace_on_next_apply: bool,
}

// Archive is terminal on one Daemon connection and need not advance the event sequence.
fn supersedes(next: &SessionDto, current: &SessionDto) -> bool {
    if next.archived != current.archived {
        return next.archived;
    }
    next.latest_seq >= current.latest_seq
}

impl Workspaces {
    pub(crate) fn with_layout(layout: TabLayout) -> Self {
        let opened = layout
            .sets
            .values()
            .flat_map(|set| &set.tabs)
            .filter_map(Tab::session_id)
            .map(str::to_owned)
            .collect();
        Self {
            layout,
            opened,
            ..Self::default()
        }
    }

    /// Both Daemon lists have been applied to this model.
    pub(crate) fn lists_loaded(&self) -> bool {
        self.loaded
    }

    /// Marks the start of a new Daemon connection so the next list wins.
    pub(crate) fn mark_reconnected(&mut self) {
        self.replace_on_next_apply = true;
    }

    /// Reconcile persisted tabs only after both Daemon lists succeed.
    pub(crate) fn apply(&mut self, mut snapshot: WorkspaceSnapshot) -> bool {
        if self.loaded && !self.replace_on_next_apply {
            for (key, next) in &mut snapshot.sessions {
                if let Some(current) = self.snapshot.sessions.get(key)
                    && current.daemon == next.daemon
                    && !supersedes(next, current)
                {
                    *next = current.clone();
                }
            }
        }
        self.replace_on_next_apply = false;
        if self.loaded && *self.snapshot == snapshot {
            return false;
        }
        self.loaded = true;
        for set in self.layout.sets.values_mut() {
            set.close_sessions(|id| {
                let key = SessionKey::new(id);
                self.snapshot
                    .sessions
                    .get(&key)
                    .is_none_or(|old| !old.archived)
                    && snapshot.sessions.get(&key).is_some_and(|new| new.archived)
            });
        }
        self.snapshot = snapshot.into();
        self.reconcile_layout();
        true
    }

    fn reconcile_layout(&mut self) {
        let workspaces = &self.snapshot.workspaces;
        let sessions = &self.snapshot.sessions;
        self.layout.sets.retain(|id, set| {
            if !workspaces.iter().any(|ws| &ws.id == id) {
                return false;
            }
            set.close_sessions(|id| !sessions.contains_key(&SessionKey::new(id)));
            if !set
                .active
                .as_ref()
                .is_some_and(|tab| set.tabs.contains(tab))
            {
                set.active = set.tabs.first().cloned();
            }
            true
        });
        if !self
            .layout
            .current
            .as_ref()
            .is_some_and(|id| workspaces.iter().any(|ws| &ws.id == id))
        {
            self.layout.current = workspaces.first().map(|ws| ws.id.clone());
        }
    }

    /// Removes an archived Workspace, its Sessions and their tabs from every set.
    pub(crate) fn remove_workspace(&mut self, id: &str) -> bool {
        let snapshot = std::sync::Arc::make_mut(&mut self.snapshot);
        let before = snapshot.workspaces.len();
        snapshot.workspaces.retain(|workspace| workspace.id != id);
        if snapshot.workspaces.len() == before {
            return false;
        }
        snapshot
            .sessions
            .retain(|_, session| session.workspace_id != id);
        self.reconcile_layout();
        true
    }

    pub(crate) fn workspaces(&self) -> &[OwnedByDaemon<WorkspaceDto>] {
        &self.snapshot.workspaces
    }

    pub(crate) fn workspace(&self, id: &str) -> Option<&OwnedByDaemon<WorkspaceDto>> {
        self.workspaces().iter().find(|ws| ws.id == id)
    }

    pub(crate) fn active_session_count(&self) -> usize {
        use zaino_protocol::SessionStateKind::{NeedsYou, Running, WaitingForReply};
        self.snapshot
            .sessions
            .values()
            .filter(|session| {
                !session.archived && matches!(session.state, Running | WaitingForReply | NeedsYou)
            })
            .count()
    }

    pub(crate) fn sessions_in<'a>(
        &'a self,
        workspace: &'a str,
    ) -> impl Iterator<Item = &'a OwnedByDaemon<SessionDto>> {
        self.all_sessions_in(workspace)
            .filter(|session| !session.archived)
    }

    pub(crate) fn all_sessions_in<'a>(
        &'a self,
        workspace: &'a str,
    ) -> impl Iterator<Item = &'a OwnedByDaemon<SessionDto>> {
        self.snapshot
            .sessions
            .values()
            .filter(move |session| session.workspace_id == workspace)
    }

    pub(crate) fn models_for(&self, harness: zaino_protocol::HarnessKind) -> &[String] {
        self.snapshot
            .model_catalogs
            .get(harness.as_str())
            .map_or(&[], Vec::as_slice)
    }

    pub(crate) fn model_catalogs(&self) -> &BTreeMap<String, Vec<String>> {
        &self.snapshot.model_catalogs
    }

    pub(crate) fn session_modes(
        &self,
    ) -> std::collections::BTreeMap<String, Vec<zaino_protocol::SessionSelectionOption>> {
        self.snapshot
            .sessions
            .values()
            .filter_map(|session| {
                let mode = session.mode.as_ref()?;
                (!session.archived && !mode.available.is_empty())
                    .then(|| (session.id.clone(), mode.available.clone()))
            })
            .collect()
    }

    /// Available modes per Harness, preferring live Sessions over archived ones.
    pub(crate) fn harness_modes(
        &self,
    ) -> BTreeMap<String, Vec<zaino_protocol::SessionSelectionOption>> {
        let mut modes = BTreeMap::new();
        for archived in [false, true] {
            for session in self.snapshot.sessions.values() {
                if session.archived != archived || modes.contains_key(&session.harness) {
                    continue;
                }
                if let Some(mode) = session.mode.as_ref()
                    && !mode.available.is_empty()
                {
                    modes.insert(session.harness.clone(), mode.available.clone());
                }
            }
        }
        modes
    }

    pub(crate) fn session(&self, id: &str) -> Option<&OwnedByDaemon<SessionDto>> {
        self.session_record(id).filter(|session| !session.archived)
    }

    /// Includes archived Sessions for search and history display.
    pub(crate) fn session_record(&self, id: &str) -> Option<&OwnedByDaemon<SessionDto>> {
        self.snapshot.sessions.get(&SessionKey::new(id))
    }

    pub(crate) fn refresh_session(&mut self, session: SessionDto) {
        let key = SessionKey::new(&session.id);
        if let Some(current) = std::sync::Arc::make_mut(&mut self.snapshot)
            .sessions
            .get_mut(&key)
            && supersedes(&session, current)
        {
            current.value = session;
        }
    }

    pub(crate) fn archive_session(&mut self, session: SessionDto) {
        for set in self.layout.sets.values_mut() {
            set.close_sessions(|id| id == session.id);
        }
        self.refresh_session(session);
    }

    pub(crate) fn current(&self) -> Option<&str> {
        self.layout.current.as_deref()
    }

    pub(crate) fn select_workspace(&mut self, id: &str) -> bool {
        if self.workspace(id).is_none() {
            return false;
        }
        self.layout.current = Some(id.to_owned());
        true
    }

    fn set(&self) -> Option<&TabSet> {
        self.layout.sets.get(self.current()?)
    }

    pub(crate) fn has_session_tab(&self, id: &str) -> bool {
        self.layout
            .sets
            .values()
            .any(|set| set.tabs.iter().any(|tab| tab.session_id() == Some(id)))
    }

    /// Whether the Session has a tab now or had one earlier in this run.
    pub(crate) fn opened_session(&self, id: &str) -> bool {
        self.opened.contains(id)
    }

    pub(crate) fn tabs(&self) -> &[Tab] {
        self.set().map_or(&[], |set| set.tabs.as_slice())
    }

    pub(crate) fn active(&self) -> Option<&Tab> {
        self.set()?.active.as_ref()
    }

    pub(crate) fn open_session(&mut self, id: &str, in_current_set: bool) -> bool {
        let Some(session) = self.session_record(id) else {
            return false;
        };
        if !in_current_set {
            self.layout.current = Some(session.workspace_id.clone());
        }
        self.open(Tab::Session(id.to_owned()))
    }

    pub(crate) fn open(&mut self, tab: Tab) -> bool {
        let Some(workspace) = self.current() else {
            return false;
        };
        // Saved tabs are clickable before the first Session list arrives.
        let restored = !self.loaded && self.tabs().contains(&tab);
        if !restored
            && tab
                .session_id()
                .is_some_and(|id| self.session_record(id).is_none())
        {
            return false;
        }
        let set = self.layout.sets.entry(workspace.to_owned()).or_default();
        if let Some(id) = tab.session_id() {
            self.opened.insert(id.to_owned());
        }
        if !set.tabs.contains(&tab) {
            set.tabs.push(tab.clone());
        }
        set.active = Some(tab);
        true
    }

    pub(crate) fn close(&mut self, tab: &Tab) -> bool {
        self.layout
            .current
            .as_ref()
            .and_then(|id| self.layout.sets.get_mut(id))
            .is_some_and(|set| set.close(tab))
    }
}
