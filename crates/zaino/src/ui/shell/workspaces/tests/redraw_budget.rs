use crate::ui::test_frames::DrawnBounds as _;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use gpui::{Bounds, Entity, Modifiers, Pixels, TestAppContext, VisualTestContext};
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
        Self::build(app, false).await
    }

    async fn with_lineups(app: &mut TestAppContext) -> anyhow::Result<Self> {
        Self::build(app, true).await
    }

    async fn build(app: &mut TestAppContext, lineups: bool) -> anyhow::Result<Self> {
        let runtime = Arc::new(Builder::new_current_thread().enable_all().build()?);
        let client = Arc::new(MockDaemonClient::new());
        if lineups {
            client.set_lineups(lineup_fixture(), None);
            client.set_usage(usage_fixture());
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
    // Today the two-second list request refreshes the diff list and notifies
    // the shell even when nothing changed: five renders in ten seconds.
    // #300 removes the list request; #309 keeps every page at zero.
    let measured = fixture.measure(Duration::from_secs(10));
    assert_render_budgets(
        &measured,
        &[
            (View::Shell, 5, "#300"),
            (View::Sidebar, 5, "#300"),
            (View::TabBar, 5, "#300"),
            (View::Session, 5, "#300"),
            (View::Composer, 5, "#300"),
            (View::Field, 5, "#300"),
            (View::RightPanel, 5, "#300"),
        ],
    );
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
    // Today the repeating caret animation rebuilds the shell every frame.
    // #279 makes the field its own view: two caret redraws per second, no
    // other view renders and no frame request between caret changes.
    let measured = fixture.measure(Duration::from_secs(1));
    assert_render_budgets(
        &measured,
        &[
            (View::Shell, 63, "#279"),
            (View::Sidebar, 63, "#279"),
            (View::TabBar, 63, "#279"),
            (View::Session, 63, "#279"),
            (View::Composer, 63, "#279"),
            (View::Field, 63, "#279"),
            (View::RightPanel, 63, "#279"),
        ],
    );
    measured.assert_frame_budget(63, "#279");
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
    assert_render_budgets(
        &measured,
        &[
            (View::Shell, 63, "#303"),
            (View::Sidebar, 63, "#303"),
            (View::TabBar, 63, "#303"),
            (View::Lineups, 63, "#303 and #307"),
            (View::UsageSidebar, 63, "#303 and #307"),
            (View::UsageTable, 63, "#303 and #307"),
            (View::RightPanel, 63, "#303 and #307"),
            (View::Orb, 63, ""),
        ],
    );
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
    assert_render_budgets(
        &measured,
        &[
            (View::Shell, 63, "#303"),
            (View::Sidebar, 63, "#303"),
            (View::TabBar, 63, "#303"),
            (View::Session, 63, "#303"),
            (View::Composer, 63, "#303"),
            (View::Field, 63, "#303"),
            (View::RightPanel, 63, "#303"),
            (View::Thinking, 63, ""),
        ],
    );
    measured.assert_frame_budget(567, "#303");
}

#[gpui::test]
async fn one_streamed_chunk(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.record(
        1,
        SessionEventKind::PromptSubmitted {
            text: "Hello".into(),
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
            (View::RightPanel, 1, "#307"),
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
            text: "completed paragraph\n".repeat(4096),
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

    redraw_budget::reset();
    fixture.view.simulate_keystrokes("down");
    fixture.view.simulate_keystrokes("up");
    fixture.view.run_until_parked_with_frame();
    let moved = redraw_budget::measurement(0);
    assert!(moved.renders(View::Palette) > 0, "{moved}");
    assert_page_idle(&moved, "moving in the palette");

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
    fixture.measure(Duration::from_millis(16 * 2));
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
