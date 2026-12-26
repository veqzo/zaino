use super::*;
use crate::daemon_client::DaemonClientError;
use gpui::{Bounds, Modifiers, Pixels, TestBackgroundExecutorExt as _, VisualTestContext};
use std::io::{Read, Seek};
use std::sync::Arc;
use std::time::{Duration, Instant};
use zaino_protocol::{HarnessKind, LineupListResult};

const PRIMARY: HarnessKind = HarnessKind::ALL[0];

const MODEL_ERROR: &str =
    "Model `large` is not available. Choose another model or update the active Lineup.";

fn model_selector(harness: HarnessKind, model: &str) -> &'static str {
    format!("new-model-{}-{model}", harness.as_str()).leak()
}

fn error_selector(message: &str) -> &'static str {
    format!("new-session-error-{message}").leak()
}

fn lineups(
    active: &str,
    machine: Option<&str>,
    planner_harness: HarnessKind,
    planner_model: &str,
) -> Result<LineupListResult, serde_json::Error> {
    let mut value = serde_json::json!({
        "active_id": active,
        "lineups": [
            {"id":"one","name":"One","description":"","roles":{
                "planner":{"harness":planner_harness.as_str(),"model":planner_model},
                "reviewer":{"harness":HarnessKind::ALL[1].as_str(),"model":"fast"}
            }},
            {"id":"two","name":"Two","description":"","roles":{
                "reviewer":{"harness":HarnessKind::ALL[0].as_str(),"model":"small"}
            }}
        ]
    });
    if let Some(machine) = machine {
        value["machine"] = serde_json::json!(machine);
    }
    serde_json::from_value(value)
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

    fn start_error(&mut self) -> &'static str {
        self.client.set_session_create_error(
            "invalid ACP `session/new` response: Harness did not advertise model `large`",
        );
        self.click("new-prompt");
        self.view.simulate_input("Plan changes");
        self.click("start-session");
        let selector = error_selector(MODEL_ERROR);
        self.wait(selector);
        selector
    }

    fn wait_for_error_gone(&mut self, selector: &'static str, reason: &str) {
        self.wait_until(reason, |fixture| {
            fixture.view.drawn_bounds(selector).is_none()
        });
    }

    fn wait_for_lineups_idle(&mut self) {
        self.wait_until("Lineup refresh", |fixture| {
            fixture
                .root_shell
                .read_with(&fixture.view, |shell, _| !shell.lineups.busy())
        });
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
    fixture.click("Workspaces");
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
    tracing::subscriber::set_global_default(subscriber).expect("test tracing subscriber");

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
    fixture.view.run_until_parked_with_frame();
    assert!(
        fixture.view.drawn_bounds(expected_selector).is_some(),
        "typing in the prompt cleared the start error"
    );
    fixture.click("role-reviewer");
    fixture.wait_until("error gone after changing the Role", |fixture| {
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

#[gpui::test]
async fn lineup_and_role_changes_clear_the_start_error(app: &mut TestAppContext) {
    let mut fixture = Fixture::new_session(app).await.unwrap();
    let error = fixture.start_error();
    fixture.click("role-reviewer");
    fixture.wait(model_selector(HarnessKind::ALL[1], "fast"));
    fixture.wait_for_error_gone(error, "error gone after the Role change");

    let error = fixture.start_error();
    fixture.click("new-lineup");
    fixture.click("activate-two");
    fixture.wait(model_selector(PRIMARY, "small"));
    fixture.wait_for_error_gone(error, "error gone after the Lineup change");
}

#[gpui::test]
async fn model_change_clears_the_start_error(app: &mut TestAppContext) {
    let mut fixture = Fixture::new_session(app).await.unwrap();
    let error = fixture.start_error();
    fixture.click(model_selector(PRIMARY, "large"));
    fixture.click("model-override");
    fixture.view.simulate_input("missing");
    fixture.wait(model_selector(PRIMARY, "missing"));
    fixture.wait_for_error_gone(error, "error gone after the model change");
}

#[gpui::test]
async fn harness_change_clears_the_start_error(app: &mut TestAppContext) {
    let mut fixture = Fixture::new_session(app).await.unwrap();
    fixture.wait_for_lineups_idle();
    let error = fixture.start_error();
    fixture.client.set_lineups(
        lineups("one", None, HarnessKind::ALL[1], "large").unwrap(),
        None,
    );
    fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        shell.update_lineups(None, cx);
    });
    fixture.wait(model_selector(HarnessKind::ALL[1], "large"));
    fixture.wait_for_error_gone(error, "error gone after the Harness change");
}

#[gpui::test]
async fn workspace_change_clears_the_start_error(app: &mut TestAppContext) {
    let mut fixture = Fixture::new_session(app).await.unwrap();
    fixture
        .client
        .workspace_add(WorkspaceAddParams {
            path: "/work/other".into(),
            confirmed_common_dir: None,
        })
        .await
        .unwrap();
    app.executor().advance_clock(Duration::from_secs(3));
    let error = fixture.start_error();
    fixture.click("new-workspace");
    fixture.click("choose-ws-2");
    fixture.wait_for_error_gone(error, "error gone after the Workspace picker change");

    let error = fixture.start_error();
    fixture.click("workspace-ws-1");
    fixture.wait_for_error_gone(error, "error gone after the sidebar Workspace change");
}

#[gpui::test]
async fn daemon_change_clears_the_start_error(app: &mut TestAppContext) {
    let mut fixture = Fixture::new_session(app).await.unwrap();
    fixture.wait_for_lineups_idle();
    let error = fixture.start_error();
    fixture.client.set_lineups(
        lineups("one", Some("other-machine"), PRIMARY, "large").unwrap(),
        None,
    );
    fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        shell.update_lineups(None, cx);
    });
    fixture.wait_for_lineups_idle();
    fixture.wait_for_error_gone(error, "error gone after the Daemon change");
}

#[gpui::test]
async fn typing_in_the_prompt_keeps_the_start_error(app: &mut TestAppContext) {
    let mut fixture = Fixture::new_session(app).await.unwrap();
    let error = fixture.start_error();
    fixture.click("new-prompt");
    fixture.view.simulate_input("!");
    fixture.view.run_until_parked_with_frame();
    assert!(
        fixture.view.drawn_bounds(error).is_some(),
        "typing cleared the start error"
    );
    fixture.click("reference-file");
    fixture.view.run_until_parked_with_frame();
    assert!(
        fixture.view.drawn_bounds(error).is_some(),
        "editing the prompt kept clearing the start error"
    );

    fixture.client.clear_session_create_error();
    fixture.click("start-session");
    fixture.wait("session-started");
    fixture.click("new-prompt");
    fixture.view.simulate_input("more");
    fixture.wait_until("Session started gone after editing the prompt", |fixture| {
        fixture.view.drawn_bounds("session-started").is_none()
    });
}

#[gpui::test]
async fn late_start_error_shows_only_for_the_same_inputs(app: &mut TestAppContext) {
    let mut fixture = Fixture::new_session(app).await.unwrap();
    let release = fixture.client.hold_session_create();
    fixture.click("new-prompt");
    fixture.view.simulate_input("Plan changes");
    fixture.click("start-session");
    fixture.wait("session-starting");
    fixture.click("role-reviewer");
    fixture.wait(model_selector(HarnessKind::ALL[1], "fast"));
    release
        .send(Err(DaemonClientError::Transport {
            detail: "synthetic start failure".to_owned(),
        }))
        .unwrap();
    fixture.wait_until("stale start finished", |fixture| {
        fixture.view.drawn_bounds("session-starting").is_none()
    });
    fixture.view.run_until_parked_with_frame();
    assert!(
        fixture.view.drawn_bounds("session-start-failed").is_none(),
        "the old error appeared after an input change"
    );

    let release = fixture.client.hold_session_create();
    fixture.click("start-session");
    fixture.wait("session-starting");
    release
        .send(Err(DaemonClientError::Transport {
            detail: "synthetic start failure".to_owned(),
        }))
        .unwrap();
    let shown = error_selector("Daemon WebSocket transport error: synthetic start failure");
    fixture.wait(shown);
}

#[gpui::test]
async fn late_start_success_is_handled_after_an_input_change(app: &mut TestAppContext) {
    let mut fixture = Fixture::new_session(app).await.unwrap();
    let session = fixture
        .client
        .session_get(zaino_protocol::SessionGetParams {
            session_id: "sess-1".into(),
        })
        .await
        .unwrap()
        .session;
    let release = fixture.client.hold_session_create();
    fixture.click("new-prompt");
    fixture.view.simulate_input("Late task");
    fixture.click("start-session");
    fixture.wait("session-starting");
    fixture.click("role-reviewer");
    fixture.wait(model_selector(HarnessKind::ALL[1], "fast"));
    release
        .send(Ok(zaino_protocol::SessionCreateResult { session }))
        .unwrap();
    fixture.wait("session-started");
    let session = fixture
        .client
        .session_get(zaino_protocol::SessionGetParams {
            session_id: "sess-1".into(),
        })
        .await
        .unwrap()
        .session;
    assert_eq!(
        session.state,
        zaino_protocol::SessionStateKind::WaitingForReply
    );
}

#[gpui::test]
async fn two_drafts_keep_their_own_start_errors(app: &mut TestAppContext) {
    use crate::model::workspaces::DaemonId;
    use crate::ui::views::SettingsPage;

    let mut fixture = Fixture::new_session(app).await.unwrap();
    let local_error = fixture.start_error();

    let remote = Arc::new(MockDaemonClient::new());
    remote
        .workspace_add(WorkspaceAddParams {
            path: "/work/remote".into(),
            confirmed_common_dir: None,
        })
        .await
        .unwrap();
    remote.set_lineups(
        serde_json::from_value(serde_json::json!({
            "active_id":"one", "lineups":[
                {"id":"one","name":"One","description":"","roles":{
                    "planner":{"harness":HarnessKind::ALL[1].as_str(),"model":"remote-large"}
                }}
            ]
        }))
        .unwrap(),
        None,
    );
    let remote_init = remote.initialize().await.unwrap();
    let runtime = fixture.runtime.clone();
    let fonts = fixture
        .root_shell
        .read_with(&fixture.view, |shell, _| shell.fonts.clone());
    let remote_client = remote.clone();
    let peer = fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        let rt = runtime.clone();
        let fonts = fonts.clone();
        let remote_client = remote_client.clone();
        let peer = cx.new(move |cx| {
            let page = cx.new(|cx| SettingsPage::new(rt.clone(), None, cx));
            let mut peer = ZainoShell::build(rt.clone(), fonts, page, cx);
            peer.daemon = DaemonId(Some("build".into()));
            peer.state.navigate(NavRoute::Workspace);
            peer.attach_daemon(remote_client, remote_init, None, cx);
            peer
        });
        shell.set_remotes(vec![("Build".into(), peer.clone())], cx);
        peer
    });
    fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        shell.selected_remote = Some(peer.clone());
        cx.notify();
    });
    fixture.wait_until("remote Workspace loaded", |fixture| {
        peer.read_with(&fixture.view, |peer, _| {
            peer.workspace_shell.model.current().is_some()
        })
    });
    peer.update(&mut fixture.view, ZainoShell::open_new_session_tab);
    let remote_model = model_selector(HarnessKind::ALL[1], "remote-large");
    fixture.wait(remote_model);

    remote.set_session_create_error(
        "invalid ACP `session/new` response: Harness did not advertise model `remote-large`",
    );
    fixture.click("new-prompt");
    fixture.view.simulate_input("Remote task");
    fixture.click("start-session");
    let remote_error = error_selector(
        "Model `remote-large` is not available. Choose another model or update the active Lineup.",
    );
    fixture.wait(remote_error);

    fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        shell.selected_remote = None;
        cx.notify();
    });
    fixture.wait(local_error);
    fixture.click("role-reviewer");
    fixture.wait(model_selector(HarnessKind::ALL[1], "fast"));
    fixture.wait_for_error_gone(local_error, "local error gone after the local Role change");

    fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        shell.selected_remote = Some(peer.clone());
        cx.notify();
    });
    fixture.wait(remote_error);

    fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        shell.selected_remote = None;
        cx.notify();
    });
    let local_error = fixture.start_error();
    fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        shell.selected_remote = Some(peer.clone());
        cx.notify();
    });
    fixture.wait(remote_error);
    fixture.click(remote_model);
    fixture.click("model-override");
    fixture.view.simulate_input("other");
    fixture.wait(model_selector(HarnessKind::ALL[1], "other"));
    fixture.wait_for_error_gone(
        remote_error,
        "remote error gone after the remote model change",
    );
    fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        shell.selected_remote = None;
        cx.notify();
    });
    fixture.wait(local_error);
}
