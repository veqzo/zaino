use super::*;
use crate::daemon_client::MockDaemonClient;
use zaino_protocol::{
    SessionArchiveParams, SessionCreateParams, SessionPromptParams, SessionStateKind,
    WorkspaceAddParams,
};

#[tokio::test]
async fn a_change_during_a_read_is_not_lost() {
    use std::time::Duration;
    use tokio::time::timeout;

    let daemon = MockDaemonClient::new();
    let mut lists = ListFeed::new(&daemon, true);
    let wait = Duration::from_millis(20);

    // The next read covers an announcement that is already here.
    daemon.emit_notification(DaemonNotification::ListsChanged);
    lists.start_read();
    assert!(timeout(wait, lists.changed()).await.is_err());

    lists.start_read();
    daemon.emit_notification(DaemonNotification::ListsChanged);
    timeout(wait, lists.changed()).await.unwrap();

    let mut older = ListFeed::new(&daemon, false);
    daemon.emit_notification(DaemonNotification::ListsChanged);
    assert!(timeout(wait, older.changed()).await.is_err());
}

#[test]
fn daemon_scope_keeps_local_tabs_and_separates_remote_files() {
    let local = DaemonId::default().tabs_file();
    let first = DaemonId(Some("a@host".into())).tabs_file();
    let second = DaemonId(Some("b@host".into())).tabs_file();
    assert_eq!(local, "workspace-tabs.json");
    assert_ne!(first, local);
    assert_ne!(first, second);
    assert!(!first.contains("a@host"));
}

#[tokio::test]
async fn daemon_scope_survives_workspace_and_session_lookup() {
    let daemon = MockDaemonClient::new();
    let workspace = daemon
        .workspace_add(WorkspaceAddParams {
            path: "/project".into(),
            confirmed_common_dir: None,
        })
        .await
        .unwrap()
        .workspace;
    let session = daemon
        .session_create(SessionCreateParams {
            workspace_id: workspace.id.clone(),
            harness: zaino_protocol::HarnessKind::DEFAULT.as_str().into(),
            role: None,
            model: None,
            title: None,
        })
        .await
        .unwrap()
        .session;
    for id in [DaemonId::default(), DaemonId(Some("alice@dev".into()))] {
        let mut model = Workspaces::default();
        model.apply(WorkspaceSnapshot::fetch(&daemon, &id).await.unwrap());
        assert_eq!(model.workspace(&workspace.id).unwrap().daemon, id);
        assert_eq!(model.session(&session.id).unwrap().daemon, id);
    }
}

#[tokio::test]
async fn workspace_tabs_remember_selection_and_archive_removes_foreign_tabs() {
    let daemon = MockDaemonClient::new();
    let mut ids = Vec::new();
    for path in ["/work/alpha", "/work/beta"] {
        let workspace = daemon
            .workspace_add(WorkspaceAddParams {
                path: path.into(),
                confirmed_common_dir: None,
            })
            .await
            .unwrap()
            .workspace;
        let session = daemon
            .session_create(SessionCreateParams {
                workspace_id: workspace.id.clone(),
                harness: zaino_protocol::HarnessKind::DEFAULT.as_str().to_owned(),
                role: None,
                model: None,
                title: Some(workspace.name),
            })
            .await
            .unwrap()
            .session;
        ids.push((workspace.id, session.id));
    }
    let (alpha, first) = &ids[0];
    let (beta, second) = &ids[1];
    let mut shell = Workspaces::default();
    shell.apply(
        WorkspaceSnapshot::fetch(&daemon, &DaemonId::default())
            .await
            .unwrap(),
    );
    assert_eq!(
        shell.sessions_in(alpha).next().unwrap().state,
        SessionStateKind::Idle
    );
    assert_eq!(shell.tabs(), []);
    daemon
        .session_prompt(SessionPromptParams {
            session_id: first.clone(),
            text: "Review changes".into(),
            paths: Vec::new(),
            prompt_id: None,
        })
        .await
        .unwrap();
    shell.apply(
        WorkspaceSnapshot::fetch(&daemon, &DaemonId::default())
            .await
            .unwrap(),
    );
    assert_eq!(
        shell.session(first).unwrap().state,
        SessionStateKind::WaitingForReply
    );
    assert_eq!(shell.tabs(), []);

    assert!(shell.open_session(first, false));
    assert_eq!(shell.current(), Some(alpha.as_str()));
    assert!(shell.open_session(second, true));
    assert_eq!(shell.current(), Some(alpha.as_str()));
    assert!(shell.open(Tab::NewSession));
    let file = Tab::Diff {
        session: second.clone(),
        path: "src/lib.rs".into(),
    };
    assert!(shell.open(file.clone()));
    assert!(shell.open(file.clone()));
    assert_eq!(shell.tabs().len(), 4);
    assert_eq!(shell.active(), Some(&file));
    shell.close(&file);
    assert_eq!(shell.active(), Some(&Tab::Session(second.clone())));
    assert!(shell.open(Tab::NewSession));
    assert!(shell.close(&Tab::NewSession));
    assert_eq!(shell.active(), Some(&Tab::Session(second.clone())));
    assert!(shell.open(file));
    assert!(shell.open_session(second, false));
    assert_eq!(shell.current(), Some(beta.as_str()));
    assert_eq!(shell.tabs(), &[Tab::Session(second.clone())]);

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workspace-tabs.json");
    shell.layout.save(&path).unwrap();
    let mut shell = Workspaces::with_layout(TabLayout::load(&path).unwrap());
    shell.apply(
        WorkspaceSnapshot::fetch(&daemon, &DaemonId::default())
            .await
            .unwrap(),
    );
    assert_eq!(shell.active(), Some(&Tab::Session(second.clone())));
    assert!(shell.select_workspace(alpha));
    assert_eq!(shell.tabs().len(), 3);
    assert!(matches!(shell.active(), Some(Tab::Diff { .. })));

    daemon
        .session_archive(SessionArchiveParams {
            session_id: second.clone(),
        })
        .await
        .unwrap();
    shell.apply(
        WorkspaceSnapshot::fetch(&daemon, &DaemonId::default())
            .await
            .unwrap(),
    );
    assert_eq!(shell.tabs(), &[Tab::Session(first.clone())]);
    assert!(shell.select_workspace(beta));
    assert_eq!(shell.tabs(), []);
}

#[test]
fn session_ids_compare_by_number_with_stable_non_numeric_order() {
    let mut ids = ["sess-10", "zeta", "sess-2", "alpha", "sess-1"];
    ids.sort_by(|a, b| compare_session_ids(a, b));
    assert_eq!(ids, ["alpha", "zeta", "sess-1", "sess-2", "sess-10"]);
}

#[tokio::test]
async fn sessions_in_orders_daemon_sessions_by_id_number() {
    let daemon = MockDaemonClient::new();
    let workspace = daemon
        .workspace_add(WorkspaceAddParams {
            path: "/work/numbered".into(),
            confirmed_common_dir: None,
        })
        .await
        .unwrap()
        .workspace;
    for _ in 0..10 {
        daemon
            .session_create(SessionCreateParams {
                workspace_id: workspace.id.clone(),
                harness: zaino_protocol::HarnessKind::DEFAULT.as_str().to_owned(),
                role: None,
                model: None,
                title: None,
            })
            .await
            .unwrap();
    }
    let mut model = Workspaces::default();
    model.apply(
        WorkspaceSnapshot::fetch(&daemon, &DaemonId::default())
            .await
            .unwrap(),
    );
    let ids: Vec<_> = model
        .sessions_in(&workspace.id)
        .map(|session| session.id.clone())
        .collect();
    let expected: Vec<_> = (1..=10).map(|n| format!("sess-{n}")).collect();
    assert_eq!(ids, expected);
}

#[gpui::test]
fn workspace_notifications(app: &mut gpui::TestAppContext) {
    let mut changed = Workspaces::default();
    let mut snapshot = WorkspaceSnapshot::default();
    snapshot.workspaces.push(OwnedByDaemon {
        daemon: DaemonId::default(),
        value: WorkspaceDto {
            id: "a".into(),
            path: "/a".into(),
            name: "a".into(),
            branch: None,
            created_at_ms: 0,
            managed_worktree: false,
            missing: false,
        },
    });
    assert!(changed.apply(snapshot));
    crate::model::shared::assert_notifications(app, &changed);
}
