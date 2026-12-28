use crate::ui::test_frames::DrawnBounds as _;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use gpui::{
    Bounds, Entity, Modifiers, Pixels, TestAppContext, TestBackgroundExecutorExt as _,
    VisualTestContext,
};
use tokio::runtime::Builder;
use zaino_protocol::{
    HarnessKind, LineupAssignmentDto, LineupDto, LineupListResult, SessionCreateParams,
    SessionEventEnvelope, SessionEventKind, UsageGetResult, UsageSnapshot, UsageStatus,
    UsageWindowDto, WorkspaceAddParams,
};

use super::*;
use crate::assets::FontFamilies;
use crate::daemon_client::{DaemonNotification, MockDaemonClient};
use crate::ui::redraw_budget::{self, Measurement, View};

mod layers;

struct Fixture {
    runtime: Arc<tokio::runtime::Runtime>,
    client: Arc<MockDaemonClient>,
    shell: Entity<ZainoShell>,
    view: VisualTestContext,
    workspace_id: String,
    session_id: String,
}

impl Fixture {
    async fn base(app: &mut TestAppContext) -> anyhow::Result<Self> {
        Self::build(app, false, false).await
    }

    async fn with_lineups(app: &mut TestAppContext) -> anyhow::Result<Self> {
        Self::build(app, true, false).await
    }

    async fn with_notice(app: &mut TestAppContext) -> anyhow::Result<Self> {
        Self::build(app, true, true).await
    }

    async fn build(app: &mut TestAppContext, lineups: bool, notice: bool) -> anyhow::Result<Self> {
        let runtime = Arc::new(Builder::new_current_thread().enable_all().build()?);
        let client = Arc::new(MockDaemonClient::new());
        if lineups {
            let mut lineups = lineup_fixture();
            if notice && let Some(lineup) = lineups.lineups.first_mut() {
                lineup.fallback = Some("two".into());
            }
            client.set_lineups(lineups, None);
            let mut usage = usage_fixture();
            if notice && let Some(snapshot) = usage.harnesses.get_mut(HarnessKind::ALL[0].as_str())
            {
                snapshot.status = UsageStatus::Limited;
            }
            client.set_usage(usage);
        }
        let workspace = client
            .workspace_add(WorkspaceAddParams {
                path: "/work/project".into(),
                confirmed_common_dir: None,
            })
            .await?
            .workspace;
        let session = client
            .session_create(SessionCreateParams {
                workspace_id: workspace.id.clone(),
                title: Some("Review changes".into()),
                harness: HarnessKind::DEFAULT.as_str().to_owned(),
                role: None,
                model: None,
            })
            .await?
            .session;
        let mut init = client.initialize().await?;
        if lineups {
            init.capabilities.usage = true;
        }
        let (shell, mut view) = app.add_window_view(|_, cx| {
            let fonts = FontFamilies {
                ui: ".SystemUIFont".into(),
                mono: ".SystemUIFont".into(),
            };
            ZainoShell::new_with_client(runtime.clone(), fonts, client.clone(), init, cx)
        });
        let view = &mut view;
        Ok(Self {
            runtime,
            client,
            shell,
            view: view.clone(),
            workspace_id: workspace.id,
            session_id: session.id,
        })
    }

    fn activate(&mut self) {
        self.view.update(|window, _| window.activate_window());
        self.view.run_until_parked_with_frame();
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
    fn wait_lineups_loaded(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            self.view.run_until_parked_with_frame();
            if self.shell.read_with(&self.view, |shell, _| {
                !shell.lineups.busy() && shell.lineups.first_status().is_some()
            }) {
                return;
            }
            assert!(Instant::now() < deadline, "Lineups did not finish loading");
            self.runtime
                .block_on(async { tokio::task::yield_now().await });
        }
    }

    fn open_session(&mut self) {
        let row: &'static str = format!("session-{}", self.session_id).leak();
        let bounds = self.wait(row);
        self.view
            .simulate_click(bounds.center(), Modifiers::default());
        self.view.run_until_parked_with_frame();
    }

    fn record(&self, seq: u64, event: SessionEventKind) {
        self.client.record_session_event(SessionEventEnvelope {
            session_id: self.session_id.clone(),
            seq,
            timestamp_ms: 0,
            event,
        });
    }

    fn emit(&self, seq: u64, event: SessionEventKind) {
        self.client
            .emit_notification(DaemonNotification::SessionEvent(SessionEventEnvelope {
                session_id: self.session_id.clone(),
                seq,
                timestamp_ms: 0,
                event,
            }));
    }

    fn settle(&mut self, duration: Duration) {
        let _ = self.measure(duration);
    }

    fn measure(&mut self, duration: Duration) -> Measurement {
        let runtime = Arc::clone(&self.runtime);
        redraw_budget::measure(&mut self.view, Some(runtime.as_ref()), duration)
    }
}

fn lineup_fixture() -> LineupListResult {
    let primary = HarnessKind::ALL[0].as_str();
    let alternate = HarnessKind::ALL[1].as_str();
    let roles = ["planner", "implementer", "explorer", "reviewer"]
        .into_iter()
        .zip([primary, primary, alternate, alternate])
        .map(|(role, harness)| {
            (
                role.into(),
                LineupAssignmentDto {
                    harness: harness.into(),
                    model: Some(format!("{harness}-{role}")),
                },
            )
        })
        .collect();
    LineupListResult {
        machine: Some("example".into()),
        active_id: Some("one".into()),
        lineups: vec![LineupDto {
            id: "one".into(),
            name: "One".into(),
            description: "One description".into(),
            fallback: None,
            thresholds: BTreeMap::new(),
            roles,
        }],
    }
}

fn usage_fixture() -> UsageGetResult {
    let windows = [("five_hour", 18_000, 40.0), ("seven_day", 604_800, 41.0)]
        .into_iter()
        .map(|(id, seconds, value)| UsageWindowDto {
            id: id.into(),
            label: id.into(),
            duration_seconds: Some(seconds),
            used_percent: Some(value),
            resets_at_epoch_seconds: None,
        })
        .collect();
    UsageGetResult {
        harnesses: BTreeMap::from([(
            HarnessKind::ALL[0].as_str().into(),
            UsageSnapshot {
                status: UsageStatus::Available,
                account: Some("personal-pro".into()),
                windows,
                ..UsageSnapshot::default()
            },
        )]),
    }
}

fn assert_render_budgets(measured: &Measurement, budgets: &[(View, usize, &str)]) {
    for view in View::ALL {
        let (budget, lower_in) = budgets
            .iter()
            .find(|(budget_view, _, _)| *budget_view == view)
            .map_or((0, ""), |(_, budget, lower_in)| (*budget, *lower_in));
        measured.assert_render_budget(view, budget, lower_in);
    }
}

#[gpui::test]
async fn nothing_changes_for_ten_seconds(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.activate();
    fixture.settle(Duration::from_secs(1));
    // The two-second list request of an older Daemon reads equal lists and an
    // equal diff, so it renders nothing.
    let measured = fixture.measure(Duration::from_secs(10));
    assert_render_budgets(&measured, &[]);
    measured.assert_frame_budget(0, "");
}

#[gpui::test]
async fn focused_text_field(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.settle(Duration::from_secs(1));
    fixture.activate();
    let composer = fixture.wait("session-composer");
    fixture
        .view
        .simulate_click(composer.center(), Modifiers::default());
    fixture.view.run_until_parked_with_frame();
    assert!(
        fixture
            .view
            .update(|window, cx| window.focused(cx).is_some()),
        "the composer field has focus"
    );
    fixture.settle(Duration::from_secs(1));
    // The caret changes twice per second. Only the field redraws.
    let measured = fixture.measure(Duration::from_secs(10));
    assert_render_budgets(&measured, &[(View::Field, 20, "")]);
    assert!(
        measured.renders(View::Field) >= 19,
        "the caret blinks: {measured}"
    );
    measured.assert_frame_budget(0, "");

    fixture.view.deactivate_window();
    fixture.view.run_until_parked_with_frame();
    fixture.settle(Duration::from_secs(1));
    let measured = fixture.measure(Duration::from_secs(10));
    assert_render_budgets(&measured, &[]);
}

#[gpui::test]
async fn lineups_page_open(app: &mut TestAppContext) {
    let mut fixture = Fixture::with_lineups(app).await.unwrap();
    fixture.activate();
    let nav = fixture.wait("nav-lineups");
    fixture
        .view
        .simulate_click(nav.center(), Modifiers::default());
    fixture.wait("lineup-page");
    fixture.wait_lineups_loaded();
    fixture.wait("lineup-choice-one");
    fixture.wait("lineup-orb");
    fixture.settle(Duration::from_secs(1));
    // The visible orb asks for a frame every step and rebuilds the shell and
    // every page around it. #303 lowers animation frames to the orb itself;
    // #307 makes Lineups, usage and the right panel their own views.
    let measured = fixture.measure(Duration::from_secs(1));
    assert_render_budgets(&measured, &[(View::Orb, 63, "")]);
    measured.assert_frame_budget(63, "");
}

#[gpui::test]
async fn session_thinking(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.record(
        1,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({"sessionUpdate": "agent_thought_chunk"}),
        },
    );
    fixture.open_session();
    fixture.wait("session-thinking");
    fixture.activate();
    fixture.settle(Duration::from_secs(1));
    // Each of the nine animated letters requests a frame every step and
    // rebuilds the shell. #303 lowers the renders to the thinking view and
    // the frame requests to that one view.
    let measured = fixture.measure(Duration::from_secs(1));
    assert_render_budgets(&measured, &[(View::Thinking, 63, "")]);
    measured.assert_frame_budget(63, "");
}

#[gpui::test]
async fn running_session_pulse_ring(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    let row: &'static str = format!("session-{}", fixture.session_id).leak();
    fixture.wait(row);
    fixture.activate();
    let lineups = fixture.wait("nav-lineups");
    fixture
        .view
        .simulate_click(lineups.center(), Modifiers::default());
    fixture.wait("lineup-page");
    fixture.settle(Duration::from_secs(1));
    fixture.client.set_session_state(
        &fixture.session_id,
        zaino_protocol::SessionStateKind::Running,
    );
    fixture.emit(
        1,
        SessionEventKind::StateChanged {
            state: zaino_protocol::SessionStateKind::Running,
            reason: None,
            error: None,
        },
    );
    let pulse: &'static str = format!("session-pulse-{}", fixture.session_id).leak();
    fixture.wait(pulse);
    fixture.settle(Duration::from_millis(1200));
    for _ in 0..8 {
        fixture
            .runtime
            .block_on(async { tokio::task::yield_now().await });
        fixture.view.run_until_parked_with_frame();
    }
    let measured = fixture.measure(Duration::from_secs(1));
    assert_render_budgets(&measured, &[(View::PulseRing, 63, "")]);
    measured.assert_frame_budget(63, "");
}

#[gpui::test]
async fn pixel_wave_animation(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-timeline");
    fixture.activate();
    fixture.settle(Duration::from_secs(1));
    fixture.emit(
        1,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "test-1",
                "title": "Run cargo test -p zaino-ui",
                "kind": "execute",
                "status": "in_progress",
                "rawInput": {"command": "cargo test -p zaino-ui tab_bar_test"},
            }),
        },
    );
    fixture.emit(
        2,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "test-1",
                "status": "completed",
            }),
        },
    );
    fixture.wait("pixel-wave");
    let measured = fixture.measure(Duration::from_millis(16 * 32));
    assert_render_budgets(&measured, &[(View::PixelWave, 32, "")]);
    measured.assert_frame_budget(32, "");
}

fn seed_regenerate(client: &MockDaemonClient) {
    use zaino_protocol::{
        ConfigCategoryKind, ConfigListResult, ConfigRegenerateResult, StoreEntrySummary,
    };
    let path = "skills/pkce/SKILL.md";
    let native = "/work/project/.config-agent/skills/pkce/SKILL.md";
    client.set_config_entries(ConfigListResult {
        entries: vec![StoreEntrySummary {
            path: path.into(),
            category: ConfigCategoryKind::Skills,
            name: "pkce".into(),
            approx_tokens: Some(340),
            drifted: true,
            native_path: Some(native.into()),
            one_to_one: true,
            adopt_into_source: false,
        }],
    });
    client.set_file_content(
        path,
        "---\nname: pkce\ndescription: OAuth flow\n---\n# OAuth\n\n- One\n- Two\n",
    );
    client.set_regenerate_result(ConfigRegenerateResult {
        machine: "mock-machine".into(),
        written_files: vec![native.into()],
        removed_files: Vec::new(),
        skipped_drifted: Vec::new(),
        warnings: Vec::new(),
        entry_errors: Vec::new(),
        pending_approvals: Vec::new(),
    });
}

#[gpui::test]
async fn regenerate_pixel_bar(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    seed_regenerate(&fixture.client);
    fixture.activate();
    let nav = fixture.wait("nav-agent-config");
    fixture
        .view
        .simulate_click(nav.center(), Modifiers::default());
    fixture.wait("drift-card");
    fixture.wait("regenerate-bar");
    fixture.settle(Duration::from_secs(1));
    let regenerate = fixture.wait("drift-regenerate");
    fixture
        .view
        .simulate_click(regenerate.center(), Modifiers::default());
    fixture.view.run_until_parked_with_frame();
    let measured = redraw_budget::measure(&mut fixture.view, None, Duration::from_millis(16 * 32));
    assert_render_budgets(&measured, &[(View::PixelBar, 32, "")]);
    measured.assert_frame_budget(32, "");
}

#[gpui::test]
async fn thinking_stops_when_hidden_or_reduce_motion(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.record(
        1,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({"sessionUpdate": "agent_thought_chunk"}),
        },
    );
    fixture.open_session();
    fixture.wait("session-thinking");
    fixture.activate();
    fixture.settle(Duration::from_secs(1));
    let drain = |view: &mut VisualTestContext| {
        let count = view.update(gpui::Window::run_next_frame_callbacks);
        view.run_until_parked_with_frame();
        count
    };
    assert!(
        drain(&mut fixture.view) > 0,
        "a visible thinking text requests frames"
    );
    fixture
        .view
        .simulate_visibility_change(gpui::WindowVisibility::Hidden);
    fixture.view.run_until_parked_with_frame();
    let _ = drain(&mut fixture.view);
    assert_eq!(
        drain(&mut fixture.view),
        0,
        "a hidden window must not request thinking frames"
    );
    fixture
        .view
        .simulate_visibility_change(gpui::WindowVisibility::Visible);
    fixture.view.run_until_parked_with_frame();
    fixture.view.update(|_, cx| cx.set_reduce_motion(true));
    fixture.shell.update(&mut fixture.view, |_, cx| cx.notify());
    fixture.view.run_until_parked_with_frame();
    let _ = drain(&mut fixture.view);
    assert_eq!(
        drain(&mut fixture.view),
        0,
        "Reduce motion must not request thinking frames"
    );
}

#[gpui::test]
async fn offline_page_removes_the_thinking_overlay(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.record(
        1,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({"sessionUpdate": "agent_thought_chunk"}),
        },
    );
    fixture.open_session();
    fixture.wait("session-thinking");
    fixture.activate();
    fixture.settle(Duration::from_secs(1));
    fixture.shell.update(&mut fixture.view, |shell, cx| {
        *shell.connection = crate::model::ConnectionState::Offline {
            reason: "gone".into(),
            retry_pending: false,
        };
        cx.notify();
    });
    fixture.view.run_until_parked_with_frame();
    fixture.view.update(gpui::Window::run_next_frame_callbacks);
    fixture.view.run_until_parked_with_frame();
    assert_eq!(
        fixture.view.update(gpui::Window::run_next_frame_callbacks),
        0,
        "the offline page must not draw or animate the thinking text"
    );
}

#[gpui::test]
async fn streamed_text_replaces_the_thinking_overlay(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.record(
        1,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({"sessionUpdate": "agent_thought_chunk"}),
        },
    );
    fixture.open_session();
    fixture.wait("session-thinking");
    fixture.activate();
    // Without an animation, nothing but the event itself draws a later frame.
    fixture.view.update(|_, cx| cx.set_reduce_motion(true));
    fixture.shell.update(&mut fixture.view, |_, cx| cx.notify());
    fixture.settle(Duration::from_secs(1));
    emit_and_measure(
        &mut fixture,
        2,
        SessionEventKind::AgentMessageChunk {
            text: "Answer".into(),
        },
    );
    assert!(
        fixture.view.drawn_bounds("session-thinking").is_none(),
        "the thinking text must leave with the first streamed text"
    );
}

#[gpui::test]
async fn pulse_rings_are_not_clipped_to_their_dots(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.activate();
    fixture.settle(Duration::from_secs(1));
    let slots = fixture.shell.update(&mut fixture.view, |shell, cx| {
        shell.sidebar.read(cx).ring_bounds()
    });
    assert!(
        !slots.is_empty(),
        "the Sidebar shows a status dot with a ring"
    );
    for slot in slots {
        let ring = px(crate::motion::pulse::RING_MAX_DIAMETER);
        assert!(
            slot.clip.size.width >= ring && slot.clip.size.height >= ring,
            "the full ring must fit the clip: {slot:?}"
        );
    }
}

#[gpui::test]
async fn hold_delete_pixel_bar(app: &mut TestAppContext) {
    use crate::ui::hold_delete::{HoldDeleteDialog, HoldDeleteProps};
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.activate();
    let fonts = FontFamilies {
        ui: ".SystemUIFont".into(),
        mono: ".SystemUIFont".into(),
    };
    fixture.shell.update(&mut fixture.view, |shell, cx| {
        shell.hold_delete_dialog = Some(cx.new(|cx| {
            HoldDeleteDialog::new(
                HoldDeleteProps {
                    title: "Delete worktree".into(),
                    explanation: "This removes the worktree.".into(),
                    item_name: "zaino-wt".into(),
                    branch: "feat/x".into(),
                },
                fonts,
                |_, _| {},
                cx,
            )
        }));
        cx.notify();
    });
    fixture.wait("hold-delete-button");
    fixture.settle(Duration::from_millis(300));
    let button = fixture.wait("hold-delete-button");
    fixture.view.simulate_mouse_down(
        button.center(),
        gpui::MouseButton::Left,
        Modifiers::default(),
    );
    fixture.view.run_until_parked_with_frame();
    let measured = redraw_budget::measure(&mut fixture.view, None, Duration::from_millis(16 * 32));
    assert_render_budgets(&measured, &[(View::HoldDelete, 32, "")]);
    measured.assert_frame_budget(32, "");
}

#[gpui::test]
async fn one_streamed_chunk(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.record(
        1,
        SessionEventKind::PromptSubmitted {
            text: "Hello".into(),
            prompt_id: None,
        },
    );
    fixture.record(
        2,
        SessionEventKind::AgentMessageChunk {
            text: "First ".into(),
        },
    );
    fixture.open_session();
    fixture.wait("session-agent-2");
    fixture.settle(Duration::from_secs(1));

    redraw_budget::reset();
    fixture.emit(
        3,
        SessionEventKind::AgentMessageChunk {
            text: "chunk".into(),
        },
    );
    for _ in 0..8 {
        fixture.view.run_until_parked_with_frame();
        fixture
            .runtime
            .block_on(async { tokio::task::yield_now().await });
        fixture.view.run_until_parked_with_frame();
        if redraw_budget::measurement(0).total_renders() > 0 {
            break;
        }
    }
    assert!(
        redraw_budget::measurement(0).total_renders() > 0,
        "the streamed chunk did not render"
    );
    let frames = fixture.view.update(gpui::Window::run_next_frame_callbacks);
    fixture.view.run_until_parked_with_frame();
    let measured = redraw_budget::measurement(frames);
    assert_eq!(measured.renders(View::Session), 1);
    assert_render_budgets(
        &measured,
        &[
            (View::Shell, 1, "#306"),
            (View::Session, 1, ""),
            (View::RightPanel, 0, ""),
        ],
    );
    measured.assert_frame_budget(0, "");
}

#[gpui::test]
async fn pointer_moves_over_sidebar(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    let workspace: &'static str = format!("workspace-{}", fixture.workspace_id).leak();
    let session: &'static str = format!("session-{}", fixture.session_id).leak();
    let targets = [
        fixture.wait(workspace),
        fixture.wait(session),
        fixture.wait("nav-agent-config"),
        fixture.wait("nav-settings"),
    ];
    fixture.activate();
    fixture.settle(Duration::from_secs(1));
    let runtime = Arc::clone(&fixture.runtime);
    let mut index = 0_usize;
    let measured = redraw_budget::measure_with(
        &mut fixture.view,
        Some(runtime.as_ref()),
        Duration::from_millis(16 * 24),
        |view| {
            let target = targets[index % targets.len()].center();
            let offset = if index.is_multiple_of(2) { 0.0 } else { 4.0 };
            view.simulate_mouse_move(
                gpui::point(target.x - gpui::px(20.0), target.y + gpui::px(offset)),
                None,
                Modifiers::default(),
            );
            index += 1;
        },
    );
    // Moving over Sidebar rows rebuilds the whole shell today.
    // #305 makes the Sidebar its own cached view and lowers these budgets.
    assert_render_budgets(
        &measured,
        &[
            (View::Shell, 24, "#305"),
            (View::Sidebar, 24, "#305"),
            (View::TabBar, 24, "#305"),
            (View::Session, 24, "#305"),
            (View::Composer, 24, "#305"),
            (View::Field, 24, "#305"),
            (View::RightPanel, 24, "#305"),
        ],
    );
    measured.assert_frame_budget(0, "");
}

#[gpui::test]
async fn typing_leaves_messages_idle(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.open_session();
    let composer = fixture.wait("session-composer");
    fixture.activate();
    fixture
        .view
        .simulate_click(composer.center(), Modifiers::default());
    // GPUI refreshes every view when input switches from mouse to keyboard
    // to clear hover styles. Measure typing in keyboard mode.
    fixture.view.simulate_keystrokes("left");
    fixture.settle(Duration::from_secs(1));
    redraw_budget::reset();
    fixture.view.simulate_input("draft");
    fixture.view.run_until_parked_with_frame();
    let measured = redraw_budget::measurement(0);
    assert!(measured.renders(View::Composer) > 0);
    assert_eq!(measured.renders(View::Session), 0, "{measured:?}");
}

#[gpui::test]
async fn burst_at_end_of_long_answer_has_bounded_layout(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.record(
        1,
        SessionEventKind::AgentMessageChunk {
            text: "completed paragraph\n\n".repeat(4096),
        },
    );
    fixture.open_session();
    fixture.wait("session-agent-1");
    fixture.settle(Duration::from_secs(1));
    redraw_budget::reset();
    for seq in 2..=33 {
        fixture.emit(
            seq,
            SessionEventKind::AgentMessageChunk {
                text: "word ".into(),
            },
        );
    }
    fixture.view.run_until_parked_with_frame();
    let measured = redraw_budget::measurement(0);
    assert_eq!(measured.renders(View::Session), 1);
    measured.assert_render_budget(View::Composer, 0, "");
    measured.assert_render_budget(View::Sidebar, 0, "");
    measured.assert_render_budget(View::TabBar, 0, "");
    let bytes = redraw_budget::MESSAGE_BYTES.get();
    assert!(
        (160..=4096).contains(&bytes),
        "{bytes} bytes sent to layout"
    );
}

#[gpui::test]
async fn burst_in_long_open_paragraph_joins_chunks_into_bounded_parses(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.record(
        1,
        SessionEventKind::AgentMessageChunk {
            text: "line text\n".repeat(128),
        },
    );
    fixture.open_session();
    fixture.wait("session-agent-1");
    fixture.settle(Duration::from_secs(1));
    let before = fixture.shell.read_with(&fixture.view, |shell, _| {
        shell.workspace_shell.sessions.timelines[&fixture.session_id].agent_parse_jobs()
    });
    for seq in 2..=33 {
        fixture.emit(
            seq,
            SessionEventKind::AgentMessageChunk {
                text: "word\n".into(),
            },
        );
    }
    fixture.view.run_until_parked_with_frame();
    let after = fixture.shell.read_with(&fixture.view, |shell, _| {
        shell.workspace_shell.sessions.timelines[&fixture.session_id].agent_parse_jobs()
    });
    let burst_parses = after.saturating_sub(before);
    assert!(
        (1..=4).contains(&burst_parses),
        "expected burst of 32 single-newline chunks to join into 1..=4 parses, got {burst_parses}"
    );
}

fn frame_until(fixture: &mut Fixture, mut done: impl FnMut(&mut Fixture) -> bool) {
    let mut satisfied = false;
    for _ in 0..64 {
        fixture
            .runtime
            .block_on(async { tokio::task::yield_now().await });
        fixture.view.run_until_parked_with_frame();
        if done(fixture) {
            satisfied = true;
            break;
        }
    }
    assert!(satisfied, "condition did not become true");
}

#[gpui::test]
async fn typing_and_open_dialog_do_not_render_sidebar(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.settle(Duration::from_secs(1));
    let composer = fixture.wait("session-composer");
    fixture
        .view
        .simulate_click(composer.center(), Modifiers::default());
    fixture.view.run_until_parked_with_frame();
    fixture.view.simulate_input("x");
    fixture.view.run_until_parked_with_frame();
    fixture.settle(Duration::from_millis(200));

    redraw_budget::reset();
    fixture.view.simulate_input("hello");
    fixture.view.run_until_parked_with_frame();
    let measured = redraw_budget::measurement(0);
    assert_eq!(
        measured.renders(View::Sidebar),
        0,
        "typing in the composer rendered the Sidebar: {measured}"
    );

    let packages = fixture.wait("nav-skill-packages");
    fixture
        .view
        .simulate_click(packages.center(), Modifiers::default());
    fixture.wait("packages-add");
    fixture.wait("packages-page");
    let add = fixture.wait("packages-add");
    fixture
        .view
        .simulate_click(add.center(), Modifiers::default());
    fixture.wait("add-package-title");
    fixture.view.run_until_parked_with_frame();
    fixture.view.simulate_input("x");
    fixture.view.run_until_parked_with_frame();
    fixture.settle(Duration::from_millis(200));

    redraw_budget::reset();
    fixture.view.simulate_input("owner/repo");
    fixture.view.run_until_parked_with_frame();
    let measured = redraw_budget::measurement(0);
    assert_eq!(
        measured.renders(View::Sidebar),
        0,
        "typing in an open dialog rendered the Sidebar: {measured}"
    );
}

#[gpui::test]
async fn session_state_change_renders_sidebar_once(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.wait(format!("session-row-title-{}", fixture.session_id).leak());
    fixture.activate();
    fixture.settle(Duration::from_secs(1));

    redraw_budget::reset();
    fixture.emit(
        1,
        SessionEventKind::StateChanged {
            state: zaino_protocol::SessionStateKind::NeedsYou,
            reason: None,
            error: None,
        },
    );
    frame_until(&mut fixture, |fixture| {
        fixture
            .view
            .debug_bounds(format!("session-row-tag-{}-Allow?", fixture.session_id).leak())
            .is_some()
    });
    let measured = redraw_budget::measurement(0);
    assert_eq!(
        measured.renders(View::Sidebar),
        1,
        "a Session state change rendered the Sidebar {measured}"
    );
}

#[gpui::test]
async fn sidebar_sync_label_ages_while_nothing_else_changes(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.activate();
    frame_until(&mut fixture, |fixture| {
        fixture.client.sync_status_count() > 0
    });
    fixture.settle(Duration::from_millis(100));
    fixture
        .client
        .emit_notification(DaemonNotification::SyncStatusChanged(
            zaino_protocol::SyncStatusChangedNotification {
                status: zaino_protocol::SyncStatusResult {
                    initialized: true,
                    remote: Some("origin".into()),
                    branch: Some("main".into()),
                    dirty: false,
                    ahead: 0,
                    behind: 0,
                    state: "idle".into(),
                },
            },
        ));
    frame_until(&mut fixture, |fixture| {
        fixture.shell.read_with(&fixture.view, |shell, _| {
            matches!(
                &*shell.state.sync,
                crate::model::SyncBadge::Clean { label } if label == "Synced"
            )
        })
    });
    let sync_row = fixture.wait("nav-sync-row");
    fixture
        .view
        .simulate_click(sync_row.center(), Modifiers::default());
    frame_until(&mut fixture, |fixture| {
        fixture.shell.read_with(&fixture.view, |shell, _| {
            matches!(
                &*shell.state.sync,
                crate::model::SyncBadge::Clean { label } if label == "Synced just now"
            )
        })
    });
    fixture.settle(Duration::from_millis(200));

    redraw_budget::reset();
    fixture
        .view
        .background_executor()
        .advance_clock(Duration::from_secs(60));
    frame_until(&mut fixture, |fixture| {
        fixture.shell.read_with(&fixture.view, |shell, _| {
            matches!(
                &*shell.state.sync,
                crate::model::SyncBadge::Clean { label } if label == "Synced 1 min ago"
            )
        })
    });
    let measured = redraw_budget::measurement(0);
    assert_eq!(
        measured.renders(View::Sidebar),
        1,
        "a relative time tick rendered the Sidebar {measured}"
    );
}

fn emit_and_measure(fixture: &mut Fixture, seq: u64, event: SessionEventKind) -> Measurement {
    redraw_budget::reset();
    fixture.emit(seq, event);
    for _ in 0..8 {
        fixture.view.run_until_parked_with_frame();
        fixture
            .runtime
            .block_on(async { tokio::task::yield_now().await });
        fixture.view.run_until_parked_with_frame();
        if redraw_budget::measurement(0).total_renders() > 0 {
            break;
        }
    }
    assert!(
        redraw_budget::measurement(0).total_renders() > 0,
        "the event did not render"
    );
    let frames = fixture.view.update(gpui::Window::run_next_frame_callbacks);
    fixture.view.run_until_parked_with_frame();
    redraw_budget::measurement(frames)
}

#[gpui::test]
async fn usage_update_renders_only_usage_views(app: &mut TestAppContext) {
    let mut fixture = Fixture::with_lineups(app).await.unwrap();
    fixture.activate();
    let nav = fixture.wait("nav-lineups");
    fixture
        .view
        .simulate_click(nav.center(), Modifiers::default());
    fixture.wait("lineup-page");
    fixture.wait_lineups_loaded();
    fixture.wait("usage-table");
    fixture.wait("usage-sidebar");
    fixture.view.update(|_, cx| cx.set_reduce_motion(true));
    fixture.shell.update(&mut fixture.view, |_, cx| cx.notify());
    fixture.settle(Duration::from_secs(1));

    let mut updated = usage_fixture();
    if let Some(snapshot) = updated.harnesses.get_mut(HarnessKind::ALL[0].as_str()) {
        for window in &mut snapshot.windows {
            if window.id == "five_hour" {
                window.used_percent = Some(50.0);
            }
        }
    }
    fixture.client.set_usage(updated);
    let runtime = Arc::clone(&fixture.runtime);
    let measured = redraw_budget::measure(
        &mut fixture.view,
        Some(runtime.as_ref()),
        Duration::from_millis(160),
    );
    assert_render_budgets(
        &measured,
        &[
            (View::Shell, 1, ""),
            (View::Sidebar, 1, ""),
            (View::Lineups, 1, ""),
            (View::UsageSidebar, 1, ""),
            (View::UsageTable, 1, ""),
            (View::OfflineBar, 0, ""),
            (View::RightPanel, 0, ""),
            (View::Orb, 0, ""),
            (View::Session, 0, ""),
            (View::Composer, 0, ""),
            (View::Field, 0, ""),
            (View::TabBar, 1, ""),
        ],
    );
    measured.assert_frame_budget(0, "");
}

#[gpui::test]
async fn orb_does_not_render_usage_table_or_usage_line(app: &mut TestAppContext) {
    let mut fixture = Fixture::with_notice(app).await.unwrap();
    fixture.activate();
    let nav = fixture.wait("nav-lineups");
    fixture
        .view
        .simulate_click(nav.center(), Modifiers::default());
    fixture.wait("lineup-page");
    fixture.wait_lineups_loaded();
    fixture.wait("lineup-choice-one");
    fixture.wait("lineup-orb");
    fixture.wait("usage-sidebar");
    fixture.settle(Duration::from_secs(1));
    let measured = fixture.measure(Duration::from_secs(1));
    assert_render_budgets(
        &measured,
        &[
            (View::Shell, 63, "#303"),
            (View::Sidebar, 63, "#303"),
            (View::TabBar, 63, "#303"),
            (View::Lineups, 63, "#303"),
            (View::UsageSidebar, 0, ""),
            (View::UsageTable, 0, ""),
            (View::OfflineBar, 0, ""),
            (View::RightPanel, 0, ""),
            (View::Orb, 63, ""),
        ],
    );
    measured.assert_frame_budget(63, "");
}

#[gpui::test]
async fn right_panel_width_still_tweens_smoothly(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.activate();
    fixture.settle(Duration::from_secs(1));
    let toggle = fixture.wait("panel-toggle");
    fixture
        .view
        .simulate_click(toggle.center(), Modifiers::default());
    fixture
        .view
        .update(|window, _| crate::ui::full_redraw(window));
    fixture.view.run_until_parked_with_frame();
    let start = fixture.wait("right-panel-host").size.width;
    fixture
        .view
        .background_executor()
        .advance_clock(Duration::from_millis(80));
    fixture
        .view
        .update(|window, _| crate::ui::full_redraw(window));
    fixture.view.run_until_parked_with_frame();
    let middle = fixture.wait("right-panel-host").size.width;
    fixture
        .view
        .background_executor()
        .advance_clock(Duration::from_millis(200));
    fixture
        .view
        .update(|window, _| crate::ui::full_redraw(window));
    fixture.view.run_until_parked_with_frame();
    let end = fixture.wait("right-panel-host").size.width;
    assert!(
        middle > start && middle < end,
        "right panel width jumped from {start:?} to {middle:?} to {end:?}"
    );
    assert_eq!(end, px(272.0));
    let frames = fixture.view.update(gpui::Window::run_next_frame_callbacks);
    fixture.view.run_until_parked_with_frame();
    assert_eq!(frames, 0, "a settled right panel must request no frames");
}

#[gpui::test]
async fn offline_bar_stays_cached_while_the_page_redraws(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.activate();
    fixture.shell.update(&mut fixture.view, |shell, cx| {
        let rt = shell.tokio_rt.clone();
        let fonts = shell.fonts.clone();
        let peer = cx.new(|cx| {
            let page = cx.new(|cx| crate::ui::views::SettingsPage::new(rt.clone(), None, cx));
            ZainoShell::build(rt, fonts, page, cx)
        });
        shell.set_remotes(vec![("vps".into(), peer)], cx);
        *shell.connection = crate::model::ConnectionState::Offline {
            reason: "gone".into(),
            retry_pending: false,
        };
        cx.notify();
    });
    fixture.wait("offline-bar");
    fixture.wait("daemon-select-0");
    fixture.settle(Duration::from_secs(1));
    fixture.shell.update(&mut fixture.view, |shell, cx| {
        shell.show_toast("Saved", false, cx);
    });
    let measured = fixture.measure(Duration::from_millis(300));
    assert_render_budgets(
        &measured,
        &[
            (View::Shell, 30, ""),
            (View::Sidebar, 30, ""),
            (View::OfflineBar, 0, ""),
            // The entrance frames of the toast view (#308).
            (View::Toast, 13, ""),
        ],
    );
    measured.assert_frame_budget(30, "");
}

#[gpui::test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
async fn open_right_panel_skips_unrelated_stream_frames(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.record(
        1,
        SessionEventKind::PromptSubmitted {
            text: "Hello".into(),
            prompt_id: None,
        },
    );
    fixture.record(
        2,
        SessionEventKind::AgentMessageChunk {
            text: "First ".into(),
        },
    );
    fixture.open_session();
    fixture.wait("session-agent-2");
    fixture.wait("session-composer");
    fixture.activate();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        fixture.view.run_until_parked_with_frame();
        let subscribed = fixture.shell.read_with(&fixture.view, |shell, _| {
            shell
                .workspace_shell
                .sessions
                .timelines
                .get(&fixture.session_id)
                .is_some_and(|timeline| timeline.subscribed)
        });
        if subscribed {
            break;
        }
        assert!(Instant::now() < deadline, "the Session did not subscribe");
        fixture
            .runtime
            .block_on(async { tokio::task::yield_now().await });
    }
    fixture.settle(Duration::from_secs(1));
    let toggle = fixture.wait("panel-toggle");
    fixture
        .view
        .simulate_click(toggle.center(), Modifiers::default());
    fixture.wait("right-panel");
    fixture.wait("panel-title");
    fixture.settle(Duration::from_secs(1));

    let measured = emit_and_measure(
        &mut fixture,
        3,
        SessionEventKind::AgentMessageChunk {
            text: "streamed".into(),
        },
    );
    assert_render_budgets(
        &measured,
        &[
            (View::Shell, 2, "#306"),
            (View::Sidebar, 2, "#306"),
            (View::TabBar, 2, "#306"),
            (View::Session, 2, ""),
            (View::Composer, 2, "#306"),
            (View::Field, 2, "#306"),
            (View::RightPanel, 0, ""),
            (View::UsageSidebar, 0, ""),
            (View::UsageTable, 0, ""),
            (View::OfflineBar, 0, ""),
        ],
    );
    measured.assert_frame_budget(0, "");

    let measured = emit_and_measure(
        &mut fixture,
        4,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({"sessionUpdate":"usage_update","used":323,"size":200_000}),
        },
    );
    assert_render_budgets(
        &measured,
        &[
            (View::Shell, 1, ""),
            (View::Sidebar, 1, ""),
            (View::TabBar, 1, ""),
            (View::Session, 1, ""),
            (View::Composer, 1, ""),
            (View::Field, 1, ""),
            (View::RightPanel, 1, ""),
            (View::UsageSidebar, 0, ""),
            (View::UsageTable, 0, ""),
            (View::OfflineBar, 0, ""),
        ],
    );
    measured.assert_frame_budget(0, "");
    fixture.wait("session-context-323-200000");
}

#[gpui::test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
async fn a_new_drift_count_redraws_the_cached_sidebar(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.activate();
    fixture.wait("nav-agent-config");
    fixture.settle(Duration::from_secs(1));
    seed_regenerate(&fixture.client);
    fixture
        .client
        .emit_notification(DaemonNotification::ConfigChanged(
            zaino_protocol::ConfigChangedNotification {
                paths: Vec::new(),
                reason: "filesystem".into(),
            },
        ));
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut renders = 0;
    while renders == 0 {
        assert!(Instant::now() < deadline, "the Sidebar was not redrawn");
        renders += fixture
            .measure(Duration::from_millis(16))
            .renders(View::Sidebar);
    }
    let hint = fixture.shell.read_with(&fixture.view, |shell, _| {
        shell.sidebar_model.drift_hint.clone()
    });
    assert_eq!(hint.as_deref(), Some("1 drift"));
}

#[gpui::test]
async fn offline_typing_leaves_the_draft_and_composer_unchanged(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.open_session();
    let composer = fixture.wait("session-composer");
    fixture.activate();
    fixture.view.update(|_, cx| cx.set_reduce_motion(true));
    fixture
        .view
        .simulate_click(composer.center(), Modifiers::default());
    fixture.view.simulate_input("before");
    fixture.settle(Duration::from_secs(1));
    fixture.shell.update(&mut fixture.view, |shell, cx| {
        *shell.connection = crate::model::ConnectionState::Offline {
            reason: "gone".into(),
            retry_pending: false,
        };
        cx.notify();
    });
    fixture.wait("session-composer-disabled");
    fixture
        .view
        .simulate_click(composer.center(), Modifiers::default());
    fixture.view.simulate_input("d");
    fixture.settle(Duration::from_secs(1));
    redraw_budget::reset();
    fixture.view.simulate_input("raft");
    fixture.view.run_until_parked_with_frame();
    fixture.shell.read_with(&fixture.view, |shell, _| {
        assert_eq!(
            shell
                .workspace_shell
                .sessions
                .draft_text(&fixture.session_id),
            Some("before"),
            "offline typing must not change the draft"
        );
    });
    assert_eq!(
        redraw_budget::measurement(0).renders(View::Composer),
        0,
        "offline typing must not redraw the disabled composer"
    );
}

#[gpui::test]
async fn a_window_may_span_two_monitors_until_the_scale_changes(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.shell.update(&mut fixture.view, |shell, cx| {
        shell.fit_window_to_work_area = true;
        cx.notify();
    });
    fixture.view.run_until_parked_with_frame();
    let wide = gpui::size(px(3000.0), px(900.0));
    fixture.view.simulate_resize(wide);
    fixture.view.run_until_parked_with_frame();
    assert_eq!(
        fixture.view.update(|window, _| window.bounds().size),
        wide,
        "a resize must not shrink the window"
    );
    // The test window cannot change its scale, so forget the known one.
    fixture.shell.update(&mut fixture.view, |shell, _| {
        shell.window_scale_factor = Some(1.0);
    });
    fixture
        .view
        .simulate_resize(gpui::size(px(3000.0), px(901.0)));
    fixture.view.run_until_parked_with_frame();
    assert!(
        fixture.view.update(|window, _| window.bounds().size.width) < wide.width,
        "a new scale must fit the window into the work area"
    );
}

fn palette_shortcut() -> &'static str {
    if cfg!(target_os = "macos") {
        "cmd-k"
    } else {
        "ctrl-k"
    }
}

fn assert_page_idle(measured: &Measurement, context: &str) {
    // The root Shell and the inline right panel still render on every dirty frame
    // until #303/#307 cache them; the cached page views must stay untouched.
    for view in [View::Sidebar, View::TabBar, View::Session, View::Composer] {
        assert_eq!(
            measured.renders(view),
            0,
            "{context} rendered {}: {measured}",
            view.label()
        );
    }
}

fn flush_dirty(fixture: &mut Fixture) {
    fixture.view.simulate_mouse_move(
        gpui::point(gpui::px(1.0), gpui::px(1.0)),
        None,
        Modifiers::default(),
    );
    fixture.view.run_until_parked_with_frame();
    redraw_budget::reset();
}

fn permission(fixture: &Fixture, seq: u64) {
    fixture.emit(
        seq,
        SessionEventKind::PermissionRequested {
            request_id: format!("request-{seq}"),
            tool_call_id: None,
            title: "Run cargo test".into(),
            policy_files: Vec::new(),
            options: [
                ("once", "Allow once", "allow_once"),
                ("reject", "Deny", "reject_once"),
            ]
            .into_iter()
            .map(|(id, name, kind)| zaino_protocol::PermissionOptionDto {
                option_id: id.into(),
                name: name.into(),
                kind: kind.into(),
            })
            .collect(),
        },
    );
}

#[gpui::test]
async fn palette_typing_and_moving_render_only_the_palette(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.activate();
    fixture.settle(Duration::from_secs(1));

    fixture.view.simulate_keystrokes(palette_shortcut());
    fixture.wait("palette-input");
    fixture.measure(Duration::from_millis(16 * 12));
    // The first input flushes the focus-change refresh.
    fixture.view.simulate_input("x");
    fixture.view.run_until_parked_with_frame();
    fixture.measure(Duration::from_millis(16));

    redraw_budget::reset();
    fixture.view.simulate_input("session");
    fixture.view.run_until_parked_with_frame();
    let typed = redraw_budget::measurement(0);
    assert!(typed.renders(View::Palette) > 0, "{typed}");
    assert_page_idle(&typed, "typing in the palette");

    // An empty list cannot move, so clear the query to get the entries back.
    for _ in 0.."xsession".len() {
        fixture.view.simulate_keystrokes("backspace");
    }
    fixture.view.run_until_parked_with_frame();
    fixture.measure(Duration::from_millis(16));

    redraw_budget::reset();
    fixture.view.simulate_keystrokes("down");
    fixture.view.simulate_keystrokes("up");
    fixture.view.run_until_parked_with_frame();
    let moved = redraw_budget::measurement(0);
    assert!(moved.renders(View::Palette) > 0, "{moved}");
    assert_page_idle(&moved, "moving in the palette");

    // The caret needs text to move in.
    fixture.view.simulate_input("x");
    fixture.view.run_until_parked_with_frame();
    fixture.measure(Duration::from_millis(16));

    redraw_budget::reset();
    fixture.view.simulate_keystrokes("left");
    fixture.view.run_until_parked_with_frame();
    let caret = redraw_budget::measurement(0);
    assert!(caret.renders(View::Palette) > 0, "{caret}");
    assert_page_idle(&caret, "moving the palette caret");
}

#[gpui::test]
async fn palette_open_motion_renders_only_the_palette(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.activate();
    fixture.settle(Duration::from_secs(1));
    fixture.view.simulate_keystrokes(palette_shortcut());
    fixture.wait("palette-input");
    // Let the focus-change refresh finish before measuring the rise.
    fixture.measure(Duration::from_millis(16 * 2));
    let measured = fixture.measure(Duration::from_millis(16 * 8));
    assert!(measured.renders(View::Palette) > 0, "{measured}");
    assert_page_idle(&measured, "palette open motion");
    measured.assert_render_budget(View::Palette, 8, "");
    measured.assert_frame_budget(16, "");
}

#[gpui::test]
async fn context_menu_motion_renders_only_the_menu(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.activate();
    fixture.settle(Duration::from_secs(1));
    let row: &'static str = format!("session-{}", fixture.session_id).leak();
    let point = fixture.wait(row).center();
    fixture
        .view
        .simulate_mouse_down(point, gpui::MouseButton::Right, Modifiers::default());
    fixture
        .view
        .simulate_mouse_up(point, gpui::MouseButton::Right, Modifiers::default());
    fixture.wait("session-context-menu");
    fixture.measure(Duration::from_millis(16 * 2));
    let measured = fixture.measure(Duration::from_millis(16 * 8));
    assert!(measured.renders(View::ContextMenu) > 0, "{measured}");
    assert_page_idle(&measured, "context menu motion");
    measured.assert_render_budget(View::ContextMenu, 8, "");
    measured.assert_frame_budget(8, "");

    // The first key switches input from mouse to keyboard mode, which refreshes
    // every view once. Measure the following selection move.
    fixture.view.simulate_keystrokes("down");
    fixture.view.run_until_parked_with_frame();
    redraw_budget::reset();
    fixture.view.simulate_keystrokes("up");
    fixture.view.run_until_parked_with_frame();
    let moved = redraw_budget::measurement(0);
    assert!(moved.renders(View::ContextMenu) > 0, "{moved}");
    assert_page_idle(&moved, "moving in the context menu");
}

#[gpui::test]
async fn toast_renders_only_itself_and_hides_without_page_renders(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.activate();
    fixture.settle(Duration::from_secs(1));
    fixture.shell.update(&mut fixture.view, |shell, cx| {
        shell.show_toast("Saved", false, cx);
    });
    fixture.wait("ui-toast");
    let shown = fixture.measure(Duration::from_millis(200));
    assert!(shown.renders(View::Toast) > 0, "{shown}");
    assert_page_idle(&shown, "toast entrance");
    shown.assert_render_budget(View::Toast, 13, "");
    shown.assert_frame_budget(13, "");

    fixture.measure(Duration::from_millis(2400));
    assert!(
        fixture.view.drawn_bounds("ui-toast").is_none(),
        "toast did not hide"
    );
}

#[gpui::test]
async fn island_motion_renders_only_the_island(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.activate();
    let row: &'static str = format!("session-{}", fixture.session_id).leak();
    fixture.wait(row);
    permission(&fixture, 1);
    fixture.wait("session-island");
    // The closed Session also shows a toast. Its motion is not part of the island budget.
    fixture.settle(Duration::from_secs(3));
    flush_dirty(&mut fixture);

    let pill = fixture.wait("session-island");
    redraw_budget::reset();
    fixture
        .view
        .simulate_click(pill.center(), Modifiers::default());
    fixture.view.run_until_parked_with_frame();
    let clicked = redraw_budget::measurement(0);
    assert!(clicked.renders(View::Island) > 0, "{clicked}");
    fixture.view.run_until_parked_with_frame();

    let measured = fixture.measure(Duration::from_millis(16 * 12));
    assert!(measured.renders(View::Island) > 0, "{measured}");
    assert_page_idle(&measured, "island morph");
    measured.assert_render_budget(View::Island, 12, "");
    measured.assert_frame_budget(12, "");
}

#[gpui::test]
async fn pin_dialog_typing_and_motion_render_only_the_dialog(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.activate();
    fixture.settle(Duration::from_secs(1));
    let session = fixture.session_id.clone();
    let shell = fixture.shell.clone();
    fixture.view.update(|window, cx| {
        shell.update(cx, |shell, cx| shell.open_pin(&session, window, cx));
    });
    fixture.wait("ticket-pin-input");
    fixture.measure(Duration::from_millis(16 * 2));
    fixture.view.simulate_input("x");
    fixture.view.run_until_parked_with_frame();
    fixture.measure(Duration::from_millis(16));

    redraw_budget::reset();
    fixture.view.simulate_input("#42");
    fixture.view.run_until_parked_with_frame();
    let typed = redraw_budget::measurement(0);
    assert!(typed.renders(View::PinDialog) > 0, "{typed}");
    assert_page_idle(&typed, "typing in the pin dialog");

    let measured = fixture.measure(Duration::from_millis(16 * 10));
    assert!(measured.renders(View::PinDialog) > 0, "{measured}");
    assert_page_idle(&measured, "pin dialog motion");
    measured.assert_render_budget(View::PinDialog, 10, "");
    measured.assert_frame_budget(30, "");
}

#[gpui::test]
async fn ticket_details_motion_renders_only_the_popover(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.activate();
    fixture.settle(Duration::from_secs(1));
    fixture.client.set_session_progress(
        &fixture.session_id,
        Some(zaino_protocol::SessionProgress {
            binding: Some(zaino_protocol::TicketBinding {
                repo: "octo/zaino".into(),
                number: 42,
                source: zaino_protocol::BindingSource::Branch,
            }),
            github: zaino_protocol::TicketSnapshot {
                ticket: Some(zaino_protocol::TicketData {
                    title: "Add a GPUI test".into(),
                    state: zaino_protocol::TicketState::Open,
                    spec: None,
                    counts: None,
                }),
                last_updated_ms: Some(crate::model::progress::now_epoch_ms()),
                ..Default::default()
            },
            ..Default::default()
        }),
    );
    fixture.emit(
        1,
        SessionEventKind::ProgressChanged {
            progress: zaino_protocol::SessionProgress {
                binding: Some(zaino_protocol::TicketBinding {
                    repo: "octo/zaino".into(),
                    number: 42,
                    source: zaino_protocol::BindingSource::Branch,
                }),
                github: zaino_protocol::TicketSnapshot {
                    ticket: Some(zaino_protocol::TicketData {
                        title: "Add a GPUI test".into(),
                        state: zaino_protocol::TicketState::Open,
                        spec: None,
                        counts: None,
                    }),
                    last_updated_ms: Some(crate::model::progress::now_epoch_ms()),
                    ..Default::default()
                },
                ..Default::default()
            },
        },
    );
    let pill = fixture.wait("session-progress-pill");
    fixture
        .view
        .simulate_click(pill.center(), Modifiers::default());
    fixture.wait("ticket-details");
    fixture.measure(Duration::from_millis(16 * 2));
    let measured = fixture.measure(Duration::from_millis(16 * 8));
    assert!(measured.renders(View::TicketDetails) > 0, "{measured}");
    assert_page_idle(&measured, "ticket details motion");
    measured.assert_render_budget(View::TicketDetails, 8, "");
    measured.assert_frame_budget(8, "");
}

#[gpui::test]
async fn package_dialog_typing_and_motion_render_only_the_dialog(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.activate();
    fixture.settle(Duration::from_secs(1));
    let packages = fixture.wait("nav-skill-packages");
    fixture
        .view
        .simulate_click(packages.center(), Modifiers::default());
    fixture.wait("packages-page");
    let add = fixture.wait("packages-add");
    fixture
        .view
        .simulate_click(add.center(), Modifiers::default());
    fixture.wait("add-package-repo");
    fixture.measure(Duration::from_millis(16 * 14));
    fixture.view.simulate_input("x");
    fixture.view.run_until_parked_with_frame();
    fixture.measure(Duration::from_millis(16));

    redraw_budget::reset();
    fixture.view.simulate_input("acme/plugins");
    fixture.view.run_until_parked_with_frame();
    let typed = redraw_budget::measurement(0);
    assert!(typed.renders(View::PackageDialog) > 0, "{typed}");
    assert_page_idle(&typed, "typing in the package dialog");

    fixture.view.simulate_keystrokes("escape");
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.drawn_bounds("add-package-repo").is_none());
    let add = fixture.wait("packages-add");
    fixture
        .view
        .simulate_click(add.center(), Modifiers::default());
    fixture.wait("add-package-repo");
    fixture.measure(Duration::from_millis(16 * 2));
    let measured = fixture.measure(Duration::from_millis(16 * 8));
    assert!(measured.renders(View::PackageDialog) > 0, "{measured}");
    assert_page_idle(&measured, "package dialog motion");
    measured.assert_render_budget(View::PackageDialog, 8, "");
    measured.assert_frame_budget(24, "");
}

#[gpui::test]
async fn hold_delete_motion_renders_only_the_dialog(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.activate();
    fixture.settle(Duration::from_secs(1));
    let fonts = FontFamilies {
        ui: ".SystemUIFont".into(),
        mono: ".SystemUIFont".into(),
    };
    fixture.shell.update(&mut fixture.view, |shell, cx| {
        shell.hold_delete_dialog = Some(cx.new(|cx| {
            crate::ui::hold_delete::HoldDeleteDialog::new(
                crate::ui::hold_delete::HoldDeleteProps {
                    title: "Delete worktree".into(),
                    explanation: "This removes the worktree.".into(),
                    item_name: "zaino-wt".into(),
                    branch: "feat/x".into(),
                },
                fonts,
                |_, _| {},
                cx,
            )
        }));
        cx.notify();
    });
    fixture.wait("hold-delete-button");
    fixture.measure(Duration::from_millis(16 * 2));
    let button = fixture.wait("hold-delete-button");
    fixture.view.simulate_mouse_down(
        button.center(),
        gpui::MouseButton::Left,
        Modifiers::default(),
    );
    fixture.view.run_until_parked_with_frame();
    let measured = fixture.measure(Duration::from_millis(16 * 12));
    assert!(measured.renders(View::HoldDelete) > 0, "{measured}");
    assert_page_idle(&measured, "hold-to-delete");
    measured.assert_render_budget(View::HoldDelete, 12, "");
    measured.assert_frame_budget(32, "");
}

/// Opens a page from the Sidebar and waits until its content is drawn.
fn open_page(fixture: &mut Fixture, nav: &'static str, content: &'static str) {
    let nav = fixture.wait(nav);
    fixture
        .view
        .simulate_click(nav.center(), Modifiers::default());
    fixture.view.run_until_parked_with_frame();
    fixture.wait(content);
}

/// Lets the page settle, then expects no render and no frame for ten seconds.
#[track_caller]
fn assert_idle(fixture: &mut Fixture, page: &str) {
    fixture.settle(Duration::from_secs(3));
    let measured = fixture.measure(Duration::from_secs(10));
    assert_eq!(measured.total_renders(), 0, "{page}: {measured}");
    measured.assert_frame_budget(0, "");
}

#[gpui::test]
async fn each_page_is_idle_while_nothing_changes(app: &mut TestAppContext) {
    let mut fixture = Fixture::with_lineups(app).await.unwrap();
    fixture.activate();
    fixture.open_session();
    fixture.wait("session-composer");
    assert_idle(&mut fixture, "Session");

    open_page(
        &mut fixture,
        "nav-label-new-session-tab-false",
        "new-session-title",
    );
    assert_idle(&mut fixture, "New session");

    open_page(&mut fixture, "nav-agent-config", "agent-config-files");
    assert_idle(&mut fixture, "Agent config files");

    open_page(
        &mut fixture,
        "agent-config-effective",
        "effective-directory",
    );
    assert_idle(&mut fixture, "Effective config");

    open_page(&mut fixture, "nav-skill-packages", "packages-page");
    assert_idle(&mut fixture, "Skill packages");

    open_page(&mut fixture, "nav-settings", "settings-content");
    assert_idle(&mut fixture, "Settings");

    // The orb moves all the time. Reduce motion stops it, so the page is idle.
    open_page(&mut fixture, "nav-lineups", "lineup-page");
    fixture.wait_lineups_loaded();
    fixture.view.update(|_, cx| cx.set_reduce_motion(true));
    fixture.shell.update(&mut fixture.view, |shell, cx| {
        shell.settings_page.update(cx, |page, cx| {
            page.set_reduce_motion_for_test(true, cx);
        });
        cx.notify();
    });
    assert_idle(&mut fixture, "Lineups");
}

#[gpui::test]
async fn offline_page_is_idle(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.activate();
    fixture.open_session();
    fixture.wait("session-composer");
    // Keep the Daemon down so the automatic reconnect cannot bring the screen back.
    fixture.client.set_offline(Some("gone".into()));
    fixture
        .client
        .emit_notification(DaemonNotification::ConnectionClosed {
            reason: "gone".into(),
        });
    fixture.view.run_until_parked_with_frame();
    assert!(
        fixture
            .shell
            .read_with(&fixture.view, |shell, _| shell.connection.is_offline())
    );
    assert_idle(&mut fixture, "Offline");
}

fn sync_labels(fixture: &mut Fixture) -> (String, String) {
    fixture.shell.read_with(&fixture.view, |shell, _| {
        let label = |badge: &crate::model::SyncBadge| match badge {
            crate::model::SyncBadge::Clean { label } => label.clone(),
            other => format!("{other:?}"),
        };
        (label(&shell.state.sync), label(&shell.sidebar_model.sync))
    })
}

fn synced_fixture(fixture: &mut Fixture) {
    fixture.activate();
    frame_until(fixture, |fixture| fixture.client.sync_status_count() > 0);
    fixture.settle(Duration::from_millis(100));
    fixture
        .client
        .emit_notification(DaemonNotification::SyncStatusChanged(
            zaino_protocol::SyncStatusChangedNotification {
                status: zaino_protocol::SyncStatusResult {
                    initialized: true,
                    remote: Some("origin".into()),
                    branch: Some("main".into()),
                    dirty: false,
                    ahead: 0,
                    behind: 0,
                    state: "idle".into(),
                },
            },
        ));
    frame_until(fixture, |fixture| sync_labels(fixture).1 == "Synced");
    let sync_row = fixture.wait("nav-sync-row");
    fixture
        .view
        .simulate_click(sync_row.center(), Modifiers::default());
    frame_until(fixture, |fixture| {
        sync_labels(fixture).1 == "Synced just now"
    });
    fixture.settle(Duration::from_millis(200));
}

#[gpui::test]
async fn sidebar_sync_label_is_current_after_the_window_was_hidden(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    synced_fixture(&mut fixture);
    fixture
        .view
        .simulate_visibility_change(gpui::WindowVisibility::Hidden);
    fixture.view.run_until_parked_with_frame();
    fixture
        .view
        .background_executor()
        .advance_clock(Duration::from_secs(300));
    fixture
        .view
        .simulate_visibility_change(gpui::WindowVisibility::Visible);
    fixture.view.run_until_parked_with_frame();
    assert_eq!(
        sync_labels(&mut fixture),
        ("Synced 5 min ago".into(), "Synced 5 min ago".into())
    );
}

#[gpui::test]
async fn sidebar_sync_label_is_current_after_a_remote_daemon(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    synced_fixture(&mut fixture);
    fixture.shell.update(&mut fixture.view, |shell, cx| {
        let rt = shell.tokio_rt.clone();
        let fonts = shell.fonts.clone();
        let peer = cx.new(|cx| {
            let page = cx.new(|cx| crate::ui::views::SettingsPage::new(rt.clone(), None, cx));
            ZainoShell::build(rt, fonts, page, cx)
        });
        shell.set_remotes(vec![("vps".into(), peer)], cx);
        shell.state.navigate(crate::model::NavRoute::Settings);
        cx.notify();
    });
    let list = fixture.wait("Daemons");
    fixture
        .view
        .simulate_click(list.center(), Modifiers::default());
    let remote = fixture.wait("daemon-select-1");
    fixture
        .view
        .simulate_click(remote.center(), Modifiers::default());
    fixture.view.run_until_parked_with_frame();
    fixture
        .view
        .background_executor()
        .advance_clock(Duration::from_secs(300));
    let local = fixture.wait("daemon-select-0");
    fixture
        .view
        .simulate_click(local.center(), Modifiers::default());
    fixture.view.run_until_parked_with_frame();
    assert_eq!(
        sync_labels(&mut fixture),
        ("Synced 5 min ago".into(), "Synced 5 min ago".into())
    );
}

#[gpui::test]
async fn hold_delete_dialog_keeps_the_shell_keys_and_text_style(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.activate();
    fixture.shell.update(&mut fixture.view, |shell, cx| {
        shell.show_hold_delete(
            crate::ui::views::settings::HoldDeleteRequest {
                title: "Delete worktree".into(),
                explanation: "This removes the worktree.".into(),
                item_name: "zaino-wt".into(),
                branch: "feat/x".into(),
            },
            cx,
        );
    });
    let title = fixture.wait("hold-delete-title");
    let line = f32::from(title.size.height);
    assert!((line - 25.5).abs() <= 1.0, "title line height {line}");

    let scale = fixture.shell.read_with(&fixture.view, |shell, cx| {
        shell.settings_page.read(cx).ui_scale()
    });
    fixture
        .view
        .simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-="
        } else {
            "ctrl-="
        });
    fixture.view.run_until_parked_with_frame();
    assert_eq!(
        fixture.shell.read_with(&fixture.view, |shell, cx| {
            shell.settings_page.read(cx).ui_scale()
        }),
        scale.step(true)
    );
    fixture.view.simulate_keystrokes(palette_shortcut());
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.shell.read_with(&fixture.view, |shell, cx| {
        shell.palette_view.read(cx).is_open()
    }));
}

#[gpui::test]
async fn orb_takes_a_selection_without_a_draw_of_the_lineups_page(app: &mut TestAppContext) {
    let mut fixture = Fixture::with_lineups(app).await.unwrap();
    fixture.activate();
    let nav = fixture.wait("nav-lineups");
    fixture
        .view
        .simulate_click(nav.center(), Modifiers::default());
    fixture.wait("lineup-page");
    fixture.wait_lineups_loaded();
    fixture.shell.update(&mut fixture.view, |shell, cx| {
        shell.state.navigate(crate::model::NavRoute::Workspace);
        shell.lineups.toggle_role("planner");
        cx.notify();
    });
    fixture.view.run_until_parked_with_frame();
    let selected = fixture.shell.read_with(&fixture.view, |shell, cx| {
        shell
            .lineups
            .orb
            .read(cx)
            .selected_role()
            .map(str::to_owned)
    });
    assert_eq!(selected.as_deref(), Some("planner"));
}

#[gpui::test]
async fn offline_bar_height_follows_the_connections(app: &mut TestAppContext) {
    use crate::model::ConnectionState;
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.activate();
    let peer = fixture.shell.update(&mut fixture.view, |shell, cx| {
        let rt = shell.tokio_rt.clone();
        let fonts = shell.fonts.clone();
        let peer = cx.new(|cx| {
            let page = cx.new(|cx| crate::ui::views::SettingsPage::new(rt.clone(), None, cx));
            ZainoShell::build(rt, fonts, page, cx)
        });
        shell.set_remotes(vec![("vps".into(), peer.clone())], cx);
        *shell.connection = ConnectionState::Retrying;
        cx.notify();
        peer
    });
    // A row is 31.5 high without a Reconnect button and 42 with it.
    let height = |fixture: &mut Fixture| f32::from(fixture.wait("offline-bar").size.height);
    fixture.wait("daemon-select-0");
    let connecting = height(&mut fixture);
    assert!((connecting - 80.0).abs() <= 1.0, "connecting {connecting}");

    fixture.shell.update(&mut fixture.view, |shell, cx| {
        *shell.connection = ConnectionState::Offline {
            reason: "gone".into(),
            retry_pending: false,
        };
        cx.notify();
    });
    fixture.view.run_until_parked_with_frame();
    let offline = height(&mut fixture);
    assert!((offline - 80.0).abs() <= 1.0, "offline {offline}");

    peer.update(&mut fixture.view, |shell, cx| {
        *shell.connection = ConnectionState::Offline {
            reason: "gone".into(),
            retry_pending: false,
        };
        cx.notify();
    });
    fixture.view.run_until_parked_with_frame();
    let both = height(&mut fixture);
    assert!((both - 90.5).abs() <= 1.0, "both offline {both}");
}

#[gpui::test]
async fn a_selection_drag_redraws_only_the_session_and_idles_without_frames(
    app: &mut TestAppContext,
) {
    let mut fixture = Fixture::base(app).await.unwrap();
    for seq in 1..=40 {
        fixture.record(
            seq,
            SessionEventKind::PromptSubmitted {
                text: format!("message {seq}"),
                prompt_id: None,
            },
        );
    }
    fixture.open_session();
    fixture.wait("session-user-40");
    fixture.activate();
    fixture.settle(Duration::from_secs(2));
    let last = fixture.wait("session-user-40");
    let viewport = fixture.wait("session-timeline");
    let left = gpui::MouseButton::Left;
    let drag_to = gpui::point(viewport.left() + gpui::px(1.), viewport.center().y);
    // The first pointer events of a window redraw it once, without a button too.
    fixture
        .view
        .simulate_mouse_move(drag_to, None, Modifiers::default());
    fixture
        .view
        .simulate_mouse_move(last.center(), None, Modifiers::default());
    fixture.settle(Duration::from_secs(1));
    fixture
        .view
        .simulate_mouse_down(last.center(), left, Modifiers::default());
    fixture.view.run_until_parked_with_frame();
    redraw_budget::reset();
    fixture
        .view
        .simulate_mouse_move(drag_to, left, Modifiers::default());
    fixture.view.run_until_parked_with_frame();
    let dragged = redraw_budget::measurement(0);
    assert!(dragged.renders(View::Session) >= 1, "{dragged:?}");
    // A notified view also draws its parent, the shell, until #306.
    assert_render_budgets(
        &dragged,
        &[(View::Shell, 1, "#306"), (View::Session, 1, "")],
    );

    // Held at the edge, the list scrolls and still only the Session draws.
    let above = gpui::point(viewport.center().x, viewport.top() - gpui::px(30.));
    fixture
        .view
        .simulate_mouse_move(above, left, Modifiers::default());
    fixture.view.run_until_parked_with_frame();
    let scrolling = fixture.measure(Duration::from_millis(160));
    assert!(scrolling.renders(View::Session) >= 1, "{scrolling:?}");
    assert_render_budgets(
        &scrolling,
        &[(View::Shell, 10, "#306"), (View::Session, 10, "")],
    );
    scrolling.assert_frame_budget(0, "");

    fixture
        .view
        .simulate_mouse_up(above, left, Modifiers::default());
    fixture.settle(Duration::from_secs(1));
    let idle = fixture.measure(Duration::from_secs(2));
    idle.assert_frame_budget(0, "");
    assert_eq!(idle.total_renders(), 0, "{idle:?}");
}
