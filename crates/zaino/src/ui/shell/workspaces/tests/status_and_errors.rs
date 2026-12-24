use super::*;
use crate::daemon_client::DaemonClientError;
use gpui::{Bounds, Modifiers, Pixels, VisualTestContext};
use std::io::{Read, Seek};
use std::sync::Arc;
use std::time::{Duration, Instant};
use zaino_protocol::HarnessKind;

const PRIMARY: HarnessKind = HarnessKind::ALL[0];

fn model_selector(harness: HarnessKind, model: &str) -> &'static str {
    format!("new-model-{}-{model}", harness.as_str()).leak()
}

struct Fixture {
    runtime: Arc<tokio::runtime::Runtime>,
    client: Arc<MockDaemonClient>,
    root_shell: gpui::Entity<ZainoShell>,
    view: VisualTestContext,
}

impl Fixture {
    async fn new(app: &mut TestAppContext) -> anyhow::Result<Self> {
        let runtime = Arc::new(Builder::new_current_thread().enable_all().build()?);
        let client = Arc::new(MockDaemonClient::new());
        let workspace = client
            .workspace_add(WorkspaceAddParams {
                path: "/work/project".into(),
                confirmed_common_dir: None,
            })
            .await?
            .workspace;
        client
            .session_create(SessionCreateParams {
                workspace_id: workspace.id,
                title: Some("Review changes".into()),
                harness: HarnessKind::DEFAULT.as_str().into(),
                role: None,
                model: None,
            })
            .await?;
        let init = client.initialize().await?;
        let (root_shell, view) = app.add_window_view(|_, cx| {
            let fonts = FontFamilies {
                ui: ".SystemUIFont".into(),
                mono: ".SystemUIFont".into(),
            };
            ZainoShell::new_with_client(runtime.clone(), fonts, client.clone(), init, cx)
        });
        Ok(Self {
            runtime,
            client,
            root_shell,
            view,
        })
    }

    async fn new_session(app: &mut TestAppContext) -> anyhow::Result<Self> {
        let mut fixture = Self::new(app).await?;
        fixture.client.set_lineups(
            serde_json::from_value(serde_json::json!({
                "active_id":"one", "lineups":[
                    {"id":"one","name":"One","description":"","roles":{
                        "planner":{"harness":PRIMARY.as_str(),"model":"large"},
                        "reviewer":{"harness":HarnessKind::ALL[1].as_str(),"model":"fast"}
                    }},
                    {"id":"two","name":"Two","description":"","roles":{
                        "reviewer":{"harness":PRIMARY.as_str(),"model":"small"}
                    }}
                ]
            }))?,
            None,
        );
        fixture.wait("session-sess-1");
        fixture.click("new-session-tab");
        fixture.wait(model_selector(PRIMARY, "large"));
        Ok(fixture)
    }

    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    fn wait(&mut self, selector: &'static str) -> Bounds<Pixels> {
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

    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    fn wait_until(&mut self, label: &str, mut condition: impl FnMut(&mut Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            self.view.run_until_parked_with_frame();
            if condition(self) {
                return;
            }
            assert!(Instant::now() < deadline, "Timed out waiting for {label}");
            self.runtime
                .block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
        }
    }

    fn click(&mut self, selector: &'static str) {
        let bounds = self.wait(selector);
        self.view
            .simulate_click(bounds.center(), Modifiers::default());
    }
}

#[gpui::test]
async fn session_started_status_goes_on_reopen_and_edit(app: &mut TestAppContext) {
    let mut fixture = Fixture::new_session(app).await.unwrap();
    fixture.click("new-prompt");
    fixture.view.simulate_input("First task");
    fixture.click("start-session");
    fixture.wait("session-started");

    fixture.click("session-sess-1");
    fixture.wait("session-composer");
    fixture.click("new-session-tab");
    fixture.wait("new-session-column");
    fixture.wait(model_selector(PRIMARY, "large"));
    assert!(
        fixture.view.drawn_bounds("session-started").is_none(),
        "Session started stayed after reopening the page"
    );
    fixture.wait_until("Lineup refresh", |fixture| {
        fixture
            .root_shell
            .read_with(&fixture.view, |shell, _| !shell.lineups.busy())
    });

    fixture.click("new-prompt");
    fixture.view.simulate_input("Second task");
    fixture.click("start-session");
    fixture.wait("session-started");
    fixture.click("role-reviewer");
    fixture.wait("new-session-column");
    assert!(
        fixture.view.drawn_bounds("session-started").is_none(),
        "Session started stayed after editing the form"
    );
}

#[gpui::test]
async fn added_workspace_notice_goes_on_leave_and_next_action_but_errors_stay(
    app: &mut TestAppContext,
) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.click("nav-settings");
    fixture.wait("settings-panel");
    fixture.wait("settings-new-workspace");

    fixture.click("settings-new-workspace");
    fixture.view.simulate_input("/work/second");
    fixture.click("settings-add-workspace");
    let first_notice = "settings-notice-Added workspace second";
    fixture.wait(first_notice);

    fixture.click("nav-lineups");
    fixture.wait_until("Settings closed", |fixture| {
        fixture.view.drawn_bounds("settings-panel").is_none()
    });
    fixture.click("nav-settings");
    fixture.wait("settings-panel");
    fixture.wait_until("notice gone after leaving Settings", |fixture| {
        fixture.view.drawn_bounds(first_notice).is_none()
    });

    fixture.click("settings-new-workspace");
    fixture.view.simulate_input("/work/third");
    fixture.click("settings-add-workspace");
    let second_notice = "settings-notice-Added workspace third";
    fixture.wait(second_notice);
    fixture.click("settings-new-workspace");
    fixture.view.simulate_input("/draft");
    fixture.wait_until("notice gone after next action", |fixture| {
        fixture.view.drawn_bounds(second_notice).is_none()
    });

    let select_all = if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    };
    let cut = if cfg!(target_os = "macos") {
        "cmd-x"
    } else {
        "ctrl-x"
    };
    fixture.click("settings-new-workspace");
    fixture.view.simulate_keystrokes(select_all);
    fixture.view.simulate_keystrokes(cut);
    fixture.view.simulate_input("/work/fail");
    let held = fixture.client.hold_workspace_add();
    fixture.click("settings-add-workspace");
    let message = "The Workspace path is not a Git repository.";
    assert!(
        held.send(Err(DaemonClientError::Rpc {
            code: zaino_protocol::DOMAIN_ERROR,
            message: message.to_owned(),
            data: None,
        }))
        .is_ok()
    );
    let error_selector = format!(
        "settings-error-Daemon RPC error ({}): {message}",
        zaino_protocol::DOMAIN_ERROR
    )
    .leak();
    fixture.wait(error_selector);

    fixture.click("nav-lineups");
    fixture.wait_until("Settings closed", |fixture| {
        fixture.view.drawn_bounds("settings-panel").is_none()
    });
    fixture.click("nav-settings");
    fixture.wait("settings-panel");
    fixture.wait(error_selector);
    fixture.click("settings-new-workspace");
    fixture.view.simulate_input("/work/next");
    fixture.wait_until("error gone after next action", |fixture| {
        fixture.view.drawn_bounds(error_selector).is_none()
    });
}

#[gpui::test]
async fn unavailable_model_names_model_and_next_step_and_logs_raw_error(app: &mut TestAppContext) {
    let mut fixture = Fixture::new_session(app).await.unwrap();
    let capture = tempfile::tempfile().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(std::sync::Mutex::new(capture.try_clone().unwrap()))
        .finish();
    let _capture_guard = tracing::subscriber::set_default(subscriber);

    fixture.click(model_selector(PRIMARY, "large"));
    fixture.click("model-override");
    fixture.view.simulate_input("missing");
    fixture.wait(model_selector(PRIMARY, "missing"));
    fixture.click("new-prompt");
    fixture.view.simulate_input("Build with secret-token");
    let raw = "invalid ACP `session/new` response: Harness did not advertise model `missing`";
    fixture.client.set_session_create_error(raw);
    fixture.click("start-session");
    let expected = "Model `missing` is not available. Choose another model, or clear the model field to use the Lineup default.";
    let expected_selector = format!("new-session-error-{expected}").leak();
    fixture.wait(expected_selector);
    let raw_selector = format!("new-session-error-{raw}").leak();
    assert!(
        fixture.view.drawn_bounds(raw_selector).is_none(),
        "raw RPC text was shown instead of the explanation"
    );

    fixture.click("session-sess-1");
    fixture.wait("session-composer");
    fixture.click("new-session-tab");
    fixture.wait("new-session-column");
    fixture.wait(expected_selector);

    fixture.click("new-prompt");
    fixture.view.simulate_input("!");
    fixture.wait_until("error gone after editing", |fixture| {
        fixture.view.drawn_bounds(expected_selector).is_none()
    });

    let mut capture = capture;
    capture.rewind().unwrap();
    let mut log = String::new();
    capture.read_to_string(&mut log).unwrap();
    assert!(log.contains(raw), "raw error missing from log: {log}");
    assert!(
        !log.contains("secret-token"),
        "prompt leaked into log: {log}"
    );
}
