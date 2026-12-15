use super::*;
use crate::daemon_client::MockDaemonClient;
use zaino_protocol::{
    SessionArchiveParams, SessionCreateParams, SessionPromptParams, SessionStateKind,
    WorkspaceAddParams,
};

#[tokio::test]
async fn workspace_tabs_remember_selection_and_archive_removes_foreign_tabs() {
    let daemon = MockDaemonClient::new();
    let mut ids = Vec::new();
    for path in ["/work/alpha", "/work/beta"] {
        let workspace = daemon
            .workspace_add(WorkspaceAddParams { path: path.into() })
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
    shell.apply(WorkspaceSnapshot::fetch(&daemon).await.unwrap());
    assert_eq!(
        shell.sessions_in(alpha).next().unwrap().state,
        SessionStateKind::Idle
    );
    assert_eq!(shell.tabs(), []);
    daemon
        .session_prompt(SessionPromptParams {
            session_id: first.clone(),
            text: "Review changes".into(),
        })
        .await
        .unwrap();
    shell.apply(WorkspaceSnapshot::fetch(&daemon).await.unwrap());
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
    shell.apply(WorkspaceSnapshot::fetch(&daemon).await.unwrap());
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
    shell.apply(WorkspaceSnapshot::fetch(&daemon).await.unwrap());
    assert_eq!(shell.tabs(), &[Tab::Session(first.clone())]);
    assert!(shell.select_workspace(beta));
    assert_eq!(shell.tabs(), []);
}
