use super::*;
use crate::assets::FontFamilies;
use crate::daemon_client::{DaemonNotification, MockDaemonClient};
use crate::model::NavRoute;
use crate::ui::test_frames::DrawnBounds as _;
use gpui::TestBackgroundExecutorExt as _;
use gpui::{Entity, Modifiers, MouseButton, TestAppContext, VisualTestContext, Window};
use std::sync::Arc;
use std::time::{Duration, Instant};
use zaino_protocol::{
    HarnessKind, ScriptOutputEvent, ScriptOutputNotification, SessionCreateParams,
    WorkspaceAddParams, WorkspaceScript,
};

struct Fixture {
    runtime: Arc<tokio::runtime::Runtime>,
    client: Arc<MockDaemonClient>,
    shell: Entity<ZainoShell>,
    view: VisualTestContext,
}

impl Fixture {
    async fn new(app: &mut TestAppContext) -> anyhow::Result<Self> {
        let runtime = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?,
        );
        let client = Arc::new(MockDaemonClient::new());
        let init = client.initialize().await?;
        let (shell, view) = app.add_window_view(|_, cx| {
            let fonts = FontFamilies {
                ui: ".SystemUIFont".into(),
                mono: ".SystemUIFont".into(),
            };
            ZainoShell::new_with_client(runtime.clone(), fonts, client.clone(), init, cx)
        });
        let view = view.clone();
        let mut fixture = Self {
            runtime,
            client,
            shell,
            view,
        };
        fixture.wait("nav-settings");
        Ok(fixture)
    }

    fn pump(&mut self) {
        self.runtime
            .block_on(async { tokio::task::yield_now().await });
        self.view.run_until_parked_with_frame();
    }

    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    fn wait(&mut self, selector: &'static str) -> gpui::Bounds<gpui::Pixels> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            self.view.run_until_parked_with_frame();
            if let Some(bounds) = self.view.drawn_bounds(selector) {
                return bounds;
            }
            assert!(Instant::now() < deadline, "Missing {selector}");
            self.runtime
                .block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
        }
    }

    fn click(&mut self, selector: &'static str) {
        let bounds = self.wait(selector);
        self.view
            .simulate_click(bounds.center(), Modifiers::default());
        self.view.run_until_parked_with_frame();
    }

    fn open_settings(&mut self) {
        self.click("nav-settings");
        self.wait("settings-panel");
        self.click("Workspaces");
    }

    fn frame(&mut self) {
        self.view.update(Window::run_next_frame_callbacks);
        self.view.run_until_parked_with_frame();
    }
}

#[gpui::test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
async fn archive_worktree_refuses_then_confirms_with_second_hold_and_updates_sidebar(
    app: &mut TestAppContext,
) {
    let mut fixture = Fixture::new(app).await.unwrap();
    let normal = fixture
        .client
        .workspace_add(WorkspaceAddParams {
            path: "/work/normal".into(),
            confirmed_common_dir: None,
        })
        .await
        .unwrap()
        .workspace;
    let managed = fixture
        .client
        .add_managed_worktree("/work/root/wt-demo", "wt-demo", "feat/demo");
    fixture.client.require_workspace_archive_confirmation(
        &managed.id,
        "worktree has uncommitted changes; confirmation required",
    );
    let session = fixture
        .client
        .session_create(SessionCreateParams {
            workspace_id: managed.id.clone(),
            title: Some("Worktree work".into()),
            harness: HarnessKind::DEFAULT.as_str().to_owned(),
            role: None,
            model: None,
        })
        .await
        .unwrap()
        .session;
    let workspace_row: &'static str = format!("workspace-{}", managed.id).leak();
    let session_row: &'static str = format!("session-{}", session.id).leak();
    fixture.wait(workspace_row);
    fixture.wait(session_row);
    // Reload the workspace list after adding fixtures behind the running shell.
    let client = fixture.client.clone();
    fixture.shell.update(&mut fixture.view, |shell, cx| {
        shell.workspace_shell.watch = None;
        shell.watch_workspaces(client, cx);
    });
    fixture.wait(workspace_row);
    fixture.click(session_row);
    fixture.wait("tab-label-0");
    fixture.open_settings();

    let archive_button: &'static str = format!("settings-archive-{}", managed.id).leak();
    fixture.wait(archive_button);
    assert!(
        fixture
            .view
            .drawn_bounds(format!("settings-archive-{}", normal.id).leak())
            .is_none()
    );
    fixture.click(archive_button);
    fixture.wait("hold-delete-dialog");

    let hold = |fixture: &mut Fixture| {
        let button = fixture.wait("hold-delete-button");
        fixture
            .view
            .simulate_mouse_down(button.center(), MouseButton::Left, Modifiers::default());
        fixture.view.run_until_parked();
    };
    let advance_until = |fixture: &mut Fixture, calls: usize| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while fixture.client.workspace_archive_calls().len() < calls {
            fixture
                .view
                .background_executor()
                .advance_clock(Duration::from_millis(100));
            fixture
                .view
                .update(|window, _| crate::ui::full_redraw(window));
            fixture.view.run_until_parked();
            fixture.frame();
            fixture.pump();
            assert!(Instant::now() < deadline, "archive call did not start");
        }
    };

    hold(&mut fixture);
    advance_until(&mut fixture, 1);
    fixture.pump();
    fixture.wait("hold-delete-dialog");
    let calls = fixture.client.workspace_archive_calls();
    assert_eq!(calls.len(), 1);
    assert!(!calls[0].force);
    fixture.shell.read_with(&fixture.view, |shell, _| {
        assert!(shell.hold_delete_dialog.is_some());
    });

    // The refusal replaces the dialog with the Daemon's reason before the next hold.
    let deadline = Instant::now() + Duration::from_secs(5);
    while fixture.client.workspace_archive_calls().len() == 1 {
        fixture.pump();
        let ready = fixture.shell.read_with(&fixture.view, |shell, cx| {
            shell.settings_page.read(cx).archive_confirmation_pending()
        });
        if ready {
            break;
        }
        assert!(Instant::now() < deadline, "confirmation did not appear");
        fixture.runtime.block_on(async {
            tokio::time::sleep(Duration::from_millis(2)).await;
        });
    }
    fixture.wait("hold-delete-dialog");
    // Release the old mouse input before the second dialog.
    if let Some(button) = fixture.view.drawn_bounds("hold-delete-button") {
        fixture
            .view
            .simulate_mouse_up(button.center(), MouseButton::Left, Modifiers::default());
        fixture.view.run_until_parked();
    }
    hold(&mut fixture);
    advance_until(&mut fixture, 2);
    let deadline = Instant::now() + Duration::from_secs(5);
    while fixture.view.drawn_bounds(workspace_row).is_some() {
        fixture.pump();
        assert!(
            Instant::now() < deadline,
            "archived workspace stayed in sidebar"
        );
        fixture.runtime.block_on(async {
            tokio::time::sleep(Duration::from_millis(2)).await;
        });
    }
    let calls = fixture.client.workspace_archive_calls();
    assert_eq!(calls.len(), 2);
    assert!(calls[1].force);
    fixture.shell.read_with(&fixture.view, |shell, cx| {
        assert!(
            !shell
                .workspace_shell
                .model
                .workspaces()
                .iter()
                .any(|workspace| workspace.id == managed.id)
        );
        assert_eq!(shell.workspace_shell.model.tabs().len(), 0);
        assert_eq!(shell.state.route, NavRoute::Settings);
        assert_eq!(
            shell.toast_view.read(cx).text(),
            Some("Worktree wt-demo archived")
        );
    });
}

#[gpui::test]
async fn archived_worktree_toast_escapes_control_characters_in_name(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    let managed =
        fixture
            .client
            .add_managed_worktree("/work/root/wt-demo", "wt-\u{1b}[31mdemo", "feat/demo");
    let client = fixture.client.clone();
    fixture.shell.update(&mut fixture.view, |shell, cx| {
        shell.workspace_shell.watch = None;
        shell.watch_workspaces(client, cx);
    });
    let row: &'static str = format!("workspace-{}", managed.id).leak();
    fixture.wait(row);
    fixture.shell.update(&mut fixture.view, |shell, cx| {
        assert!(shell.workspace_archived(&managed.id, "wt-\u{1b}[31mdemo", cx));
    });
    fixture.shell.read_with(&fixture.view, |shell, cx| {
        assert_eq!(
            shell.toast_view.read(cx).text(),
            Some("Worktree wt-\\u{1b}[31mdemo archived")
        );
    });
}

#[gpui::test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
async fn script_output_notification_shows_output_exit_code_and_cancel_in_settings(
    app: &mut TestAppContext,
) {
    let mut fixture = Fixture::new(app).await.unwrap();
    let workspace = fixture
        .client
        .workspace_add(WorkspaceAddParams {
            path: "/work/repo".into(),
            confirmed_common_dir: None,
        })
        .await
        .unwrap()
        .workspace;
    fixture.open_settings();
    fixture
        .client
        .emit_notification(DaemonNotification::ScriptOutput(ScriptOutputNotification {
            operation_id: "workspace-op-1".into(),
            workspace_id: workspace.id.clone(),
            script: WorkspaceScript::Check,
            event: ScriptOutputEvent::Stdout {
                text: "check-started\n".into(),
            },
        }));
    fixture.wait("settings-script-card");
    fixture.wait("settings-script-output");
    fixture.wait("settings-script-status");
    assert!(
        fixture
            .view
            .drawn_bounds("settings-script-cancel")
            .is_some()
    );
    fixture.shell.update(&mut fixture.view, |shell, cx| {
        shell.settings_page.update(cx, |page, cx| {
            page.cancel_script("workspace-op-1", cx);
        });
    });
    fixture.pump();
    let deadline = Instant::now() + Duration::from_secs(5);
    while fixture.client.workspace_cancel_calls().is_empty() {
        fixture.pump();
        assert!(Instant::now() < deadline, "cancel did not run");
        fixture.runtime.block_on(async {
            tokio::time::sleep(Duration::from_millis(2)).await;
        });
    }
    assert_eq!(
        fixture.client.workspace_cancel_calls()[0].operation_id,
        "workspace-op-1"
    );
    fixture
        .client
        .emit_notification(DaemonNotification::ScriptOutput(ScriptOutputNotification {
            operation_id: "workspace-op-1".into(),
            workspace_id: workspace.id,
            script: WorkspaceScript::Check,
            event: ScriptOutputEvent::Finished {
                exit_code: Some(7),
                error: None,
            },
        }));
    fixture.wait("settings-script-status");
    fixture.pump();
    fixture.shell.read_with(&fixture.view, |shell, cx| {
        assert_eq!(
            shell.settings_page.read(cx).script_finished_exit_code(),
            Some(7)
        );
    });
}

#[gpui::test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
async fn delete_dialog_closes_on_escape_and_scrim_and_drops_the_pending_archive(
    app: &mut TestAppContext,
) {
    let mut fixture = Fixture::new(app).await.unwrap();
    let managed = fixture
        .client
        .add_managed_worktree("/work/root/wt-demo", "wt-demo", "feat/demo");
    fixture.client.require_workspace_archive_confirmation(
        &managed.id,
        "worktree has uncommitted changes; confirmation required",
    );
    let client = fixture.client.clone();
    fixture.shell.update(&mut fixture.view, |shell, cx| {
        shell.workspace_shell.watch = None;
        shell.watch_workspaces(client, cx);
    });
    fixture.open_settings();
    let archive_button: &'static str = format!("settings-archive-{}", managed.id).leak();
    let closed = |fixture: &mut Fixture| {
        fixture
            .view
            .update(|window, _| crate::ui::full_redraw(window));
        fixture.view.run_until_parked();
        assert!(fixture.view.drawn_bounds("hold-delete-dialog").is_none());
        fixture.shell.read_with(&fixture.view, |shell, _| {
            assert!(shell.hold_delete_dialog.is_none());
        });
    };

    fixture.click(archive_button);
    fixture.wait("hold-delete-dialog");
    fixture.view.simulate_keystrokes("escape");
    closed(&mut fixture);

    // A press inside the card keeps the dialog; a press on the scrim closes it.
    fixture.click(archive_button);
    fixture.click("hold-delete-item");
    fixture.wait("hold-delete-dialog");
    fixture.view.simulate_click(
        gpui::point(gpui::px(4.0), gpui::px(4.0)),
        Modifiers::default(),
    );
    closed(&mut fixture);

    // The second, forced confirmation closes too and forgets the force flag.
    fixture.click(archive_button);
    fixture.wait("hold-delete-dialog");
    fixture.shell.update(&mut fixture.view, |shell, cx| {
        shell.settings_page.update(
            cx,
            crate::ui::views::settings::SettingsPage::archive_hold_completed,
        );
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while !fixture.shell.read_with(&fixture.view, |shell, cx| {
        shell.settings_page.read(cx).archive_confirmation_pending()
    }) {
        fixture.pump();
        assert!(Instant::now() < deadline, "confirmation did not appear");
    }
    fixture.wait("hold-delete-dialog");
    fixture.view.simulate_keystrokes("escape");
    closed(&mut fixture);
    fixture.shell.read_with(&fixture.view, |shell, cx| {
        assert!(!shell.settings_page.read(cx).archive_confirmation_pending());
    });
    assert_eq!(fixture.client.workspace_archive_calls().len(), 1);
}

#[gpui::test]
async fn archive_rechecks_confirmed_changes_ui(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    let managed = f
        .client
        .add_managed_worktree("/work/root/wt-demo", "wt-demo", "feat/demo");
    let client = f.client.clone();
    f.shell.update(&mut f.view, |shell, cx| {
        shell.workspace_shell.watch = None;
        shell.watch_workspaces(client, cx);
    });
    f.open_settings();
    f.click(format!("settings-archive-{}", managed.id).leak());
    for revision in ["first", "later"] {
        let response = f.client.hold_workspace_archive();
        response
            .send(Err(crate::daemon_client::DaemonClientError::Rpc {
                code: zaino_protocol::DOMAIN_ERROR,
                message: "worktree has uncommitted changes; confirmation required".into(),
                data: Some(serde_json::json!({"confirmation": revision})),
            }))
            .unwrap();
        f.shell.update(&mut f.view, |shell, cx| {
            shell.settings_page.update(
                cx,
                crate::ui::views::settings::SettingsPage::archive_hold_completed,
            );
        });
        for _ in 0..5 {
            f.pump();
        }
        f.shell.read_with(&f.view, |shell, cx| {
            assert!(shell.settings_page.read(cx).archive_confirmation_pending());
        });
        f.wait("hold-delete-dialog");
    }
    let calls = f.client.workspace_archive_calls();
    assert_eq!(calls[1].confirmation.as_deref(), Some("first"));
}
