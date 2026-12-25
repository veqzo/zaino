//! When the Client asks for the Workspace and Session lists.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{TestAppContext, TestBackgroundExecutorExt as _, VisualTestContext};
use tokio::runtime::{Builder, Runtime};
use zaino_protocol::{SessionCreateParams, WorkspaceAddParams};

use super::*;
use crate::assets::FontFamilies;
use crate::daemon_client::{DaemonNotification, MockDaemonClient};
use crate::ui::test_frames::DrawnBounds as _;

struct Fixture {
    runtime: Arc<Runtime>,
    client: Arc<MockDaemonClient>,
    view: VisualTestContext,
    workspace_id: String,
}

impl Fixture {
    async fn new(app: &mut TestAppContext, announces: bool) -> anyhow::Result<Self> {
        let runtime = Arc::new(Builder::new_current_thread().enable_all().build()?);
        let client = Arc::new(MockDaemonClient::new());
        if announces {
            client.announce_list_changes();
        }
        let workspace_id = client
            .workspace_add(WorkspaceAddParams {
                path: "/work/project".into(),
                confirmed_common_dir: None,
            })
            .await?
            .workspace
            .id;
        let init = client.initialize().await?;
        let (_, view) = app.add_window_view(|_, cx| {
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
            view,
            workspace_id,
        };
        // The shell reads both lists, and Settings reads the Workspaces.
        fixture.wait_calls(3);
        Ok(fixture)
    }

    /// Runs the Client for some seconds of the test clock.
    fn run(&mut self, seconds: u32) {
        for _ in 0..seconds {
            self.view
                .background_executor()
                .advance_clock(Duration::from_secs(1));
            self.settle();
        }
    }

    fn settle(&mut self) {
        for _ in 0..3 {
            self.runtime
                .block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
            self.view.run_until_parked_with_frame();
        }
    }

    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    fn wait_calls(&mut self, calls: usize) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.client.list_calls() < calls {
            assert!(Instant::now() < deadline, "the lists were not read");
            self.settle();
        }
        self.settle();
    }

    /// Creates a Session behind the back of the shell.
    async fn create_elsewhere(&self) -> anyhow::Result<&'static str> {
        let session = self
            .client
            .session_create(SessionCreateParams {
                workspace_id: self.workspace_id.clone(),
                title: Some("From another Client".into()),
                harness: zaino_protocol::HarnessKind::DEFAULT.as_str().to_owned(),
                role: None,
                model: None,
            })
            .await?
            .session;
        Ok(format!("session-{}", session.id).leak())
    }
}

#[gpui::test]
async fn a_current_daemon_is_asked_only_after_a_change(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app, true).await.unwrap();
    fixture.run(10);
    assert_eq!(fixture.client.list_calls(), 3, "nothing changed");

    let row = fixture.create_elsewhere().await.unwrap();
    fixture
        .client
        .emit_notification(DaemonNotification::ListsChanged);
    fixture.wait_calls(5);
    assert!(fixture.view.drawn_bounds(row).is_some());
    fixture.run(10);
    assert_eq!(fixture.client.list_calls(), 5);
}

#[gpui::test]
async fn a_client_that_missed_notifications_asks_once(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app, true).await.unwrap();
    // More than the channel of the mock holds.
    for _ in 0..100 {
        fixture
            .client
            .emit_notification(DaemonNotification::UsageChanged);
    }
    fixture.wait_calls(5);
    fixture.run(10);
    assert_eq!(fixture.client.list_calls(), 5, "one more read of both");
}

#[gpui::test]
async fn an_older_daemon_is_asked_every_two_seconds(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app, false).await.unwrap();
    let row = fixture.create_elsewhere().await.unwrap();
    fixture.run(10);
    assert!(fixture.client.list_calls() >= 10);
    assert!(fixture.view.drawn_bounds(row).is_some());
}

#[gpui::test]
async fn an_announced_change_reaches_an_open_palette(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app, true).await.unwrap();
    fixture
        .view
        .simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-k"
        } else {
            "ctrl-k"
        });
    fixture.settle();
    fixture.view.simulate_input("From another");
    // The open motion draws the palette on each frame. Let it end.
    fixture.run(2);
    assert!(fixture.view.drawn_bounds("palette-item-0").is_none());

    fixture.create_elsewhere().await.unwrap();
    fixture
        .client
        .emit_notification(DaemonNotification::ListsChanged);
    fixture.wait_calls(5);
    assert!(fixture.view.drawn_bounds("palette-item-0").is_some());
}

#[gpui::test]
async fn a_missing_folder_marks_the_workspace_row(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app, true).await.unwrap();
    let id = fixture.workspace_id.clone();
    let note: &'static str = format!("workspace-missing-{id}").leak();
    let row: &'static str = format!("workspace-{id}").leak();
    fixture.settle();
    assert!(fixture.view.drawn_bounds(note).is_none());

    fixture.client.set_workspace_missing(&id, true);
    fixture
        .client
        .emit_notification(DaemonNotification::ListsChanged);
    fixture.settle();
    assert!(fixture.view.drawn_bounds(note).is_some(), "no note");

    let center = fixture.view.drawn_bounds(row).unwrap().center();
    fixture
        .view
        .simulate_mouse_move(center, None, gpui::Modifiers::default());
    fixture.run(1);
    assert!(
        fixture.view.drawn_bounds("tooltip-/work/project").is_some(),
        "no tooltip with the full path"
    );

    fixture.client.set_workspace_missing(&id, false);
    fixture
        .client
        .emit_notification(DaemonNotification::ListsChanged);
    fixture.settle();
    assert!(fixture.view.drawn_bounds(note).is_none(), "the note stays");
}
