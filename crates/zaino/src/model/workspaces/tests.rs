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
            attachments: Vec::new(),
            mode: zaino_protocol::PromptMode::Immediate,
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
fn view_tabs_focus_existing_tab_close_to_session_and_survive_save() {
    let daemon = DaemonId::default();
    let mut model = Workspaces::default();
    model.apply(test_snapshot(
        &daemon,
        vec![test_session("sess-1", 1, SessionStateKind::Idle)],
    ));
    assert!(model.open_session("sess-1", false));
    let view = Tab::View {
        session: "sess-1".into(),
        seq: 7,
        title: "Path of a prompt".into(),
    };
    assert!(model.open(view.clone()));
    assert!(model.open(view.clone()));
    assert_eq!(model.tabs(), &[Tab::Session("sess-1".into()), view.clone()]);
    assert_eq!(model.active(), Some(&view));
    assert_eq!(view.session_id(), Some("sess-1"));

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workspace-tabs.json");
    model.layout.save(&path).unwrap();
    let mut restored = Workspaces::with_layout(TabLayout::load(&path).unwrap());
    restored.apply(test_snapshot(
        &daemon,
        vec![test_session("sess-1", 1, SessionStateKind::Idle)],
    ));
    assert_eq!(restored.active(), Some(&view));

    assert!(restored.close(&view));
    assert_eq!(restored.active(), Some(&Tab::Session("sess-1".into())));
}

#[test]
fn saved_tab_files_of_older_client_versions_load() {
    let layout: TabLayout = serde_json::from_str(
        r#"{
            "current": "a",
            "sets": {
                "a": {
                    "tabs": [
                        {"kind": "session", "value": "sess-1"},
                        {"kind": "diff", "value": {"session": "sess-1", "path": "src/lib.rs"}},
                        {"kind": "new_session"}
                    ],
                    "active": {"kind": "diff", "value": {"session": "sess-1", "path": "src/lib.rs"}}
                }
            }
        }"#,
    )
    .unwrap();
    let daemon = DaemonId::default();
    let mut model = Workspaces::with_layout(layout);
    model.apply(test_snapshot(
        &daemon,
        vec![test_session("sess-1", 1, SessionStateKind::Idle)],
    ));
    assert_eq!(model.tabs().len(), 3);
    assert!(matches!(model.active(), Some(Tab::Diff { .. })));
}

#[tokio::test]
async fn archiving_a_session_removes_its_view_tabs() {
    let daemon = MockDaemonClient::new();
    let workspace = daemon
        .workspace_add(WorkspaceAddParams {
            path: "/work/views".into(),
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
            title: Some("Views".into()),
        })
        .await
        .unwrap()
        .session;
    let mut model = Workspaces::default();
    model.apply(
        WorkspaceSnapshot::fetch(&daemon, &DaemonId::default())
            .await
            .unwrap(),
    );
    assert!(model.open_session(&session.id, false));
    assert!(model.open(Tab::View {
        session: session.id.clone(),
        seq: 2,
        title: "Report".into(),
    }));
    daemon
        .session_archive(SessionArchiveParams {
            session_id: session.id.clone(),
        })
        .await
        .unwrap();
    model.apply(
        WorkspaceSnapshot::fetch(&daemon, &DaemonId::default())
            .await
            .unwrap(),
    );
    assert_eq!(model.tabs(), []);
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

fn test_session(id: &str, latest_seq: u64, state: SessionStateKind) -> SessionDto {
    SessionDto {
        branch: None,
        project: None,
        supports_steer: false,
        progress: None,
        id: id.into(),
        workspace_id: "a".into(),
        harness: "fake".into(),
        lineup_id: None,
        role: None,
        title: None,
        model: None,
        mode: None,
        state,
        error: None,
        read_only: false,
        read_only_reason: None,
        archived: false,
        latest_seq,
        created_at_ms: 0,
        updated_at_ms: 0,
        policy_rules_unenforced: false,
    }
}

fn test_snapshot(daemon: &DaemonId, sessions: Vec<SessionDto>) -> WorkspaceSnapshot {
    let workspaces = vec![OwnedByDaemon {
        daemon: daemon.clone(),
        value: WorkspaceDto {
            id: "a".into(),
            path: "/a".into(),
            name: "a".into(),
            branch: None,
            created_at_ms: 0,
            managed_worktree: false,
            missing: false,
        },
    }];
    let sessions = sessions
        .into_iter()
        .map(|value| {
            (
                SessionKey::new(&value.id),
                OwnedByDaemon {
                    daemon: daemon.clone(),
                    value,
                },
            )
        })
        .collect();
    WorkspaceSnapshot {
        model_catalogs: BTreeMap::new(),
        workspaces,
        sessions,
    }
}

#[test]
fn apply_keeps_newer_session_for_same_daemon_and_accepts_after_reconnect() {
    let local = DaemonId::default();
    let remote = DaemonId(Some("alice@dev".into()));
    let mut model = Workspaces::default();

    model.apply(test_snapshot(
        &local,
        vec![
            test_session("sess-1", 7, SessionStateKind::NeedsYou),
            test_session("sess-2", 3, SessionStateKind::Idle),
        ],
    ));

    // Same Daemon: older sess-1 is kept, missing sess-2 is removed, new sess-3 is added.
    model.apply(test_snapshot(
        &local,
        vec![
            test_session("sess-1", 5, SessionStateKind::Idle),
            test_session("sess-3", 1, SessionStateKind::Idle),
        ],
    ));
    let s1 = model.session("sess-1").unwrap();
    assert_eq!(s1.latest_seq, 7);
    assert_eq!(s1.state, SessionStateKind::NeedsYou);
    assert!(model.session("sess-2").is_none());
    assert!(model.session("sess-3").is_some());

    // After a reconnect to the same Daemon, a lower latest_seq is accepted.
    model.mark_reconnected();
    model.apply(test_snapshot(
        &local,
        vec![test_session("sess-1", 2, SessionStateKind::Idle)],
    ));
    let s1 = model.session("sess-1").unwrap();
    assert_eq!(s1.latest_seq, 2);
    assert_eq!(s1.state, SessionStateKind::Idle);

    // The reconnect override only applies to the next snapshot.
    model.apply(test_snapshot(
        &local,
        vec![test_session("sess-1", 1, SessionStateKind::Error)],
    ));
    let s1 = model.session("sess-1").unwrap();
    assert_eq!(s1.latest_seq, 2);
    assert_eq!(s1.state, SessionStateKind::Idle);

    // A different Daemon wins even with a lower latest_seq.
    model.apply(test_snapshot(
        &remote,
        vec![test_session("sess-1", 1, SessionStateKind::Running)],
    ));
    let s1 = model.session("sess-1").unwrap();
    assert_eq!(s1.latest_seq, 1);
    assert_eq!(s1.state, SessionStateKind::Running);
}
