use super::*;
use crate::assets::FontFamilies;
use crate::daemon_client::{DaemonNotification, MockDaemonClient};
use crate::model::SyncBadge;
use crate::ui::test_frames::DrawnBounds as _;
use gpui::TestBackgroundExecutorExt as _;
use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use zaino_protocol::{
    HarnessKind, SessionCreateParams, SessionEventEnvelope, SessionEventKind, SessionStateKind,
    SyncStatusChangedNotification, SyncStatusResult, UsageGetResult, UsageSnapshot, UsageStatus,
    UsageWindowDto, WorkspaceAddParams,
};

struct Fixture {
    runtime: Arc<tokio::runtime::Runtime>,
    client: Arc<MockDaemonClient>,
    shell: Entity<ZainoShell>,
    view: VisualTestContext,
    workspace_id: String,
    session_id: String,
}

impl Fixture {
    async fn new(app: &mut TestAppContext) -> anyhow::Result<Self> {
        Self::with_usage(app, None).await
    }

    async fn with_usage(
        app: &mut TestAppContext,
        usage: Option<UsageGetResult>,
    ) -> anyhow::Result<Self> {
        Self::with_options(app, usage, 1).await
    }

    async fn with_sessions(app: &mut TestAppContext, session_count: usize) -> anyhow::Result<Self> {
        Self::with_options(app, None, session_count).await
    }

    async fn with_options(
        app: &mut TestAppContext,
        usage: Option<UsageGetResult>,
        session_count: usize,
    ) -> anyhow::Result<Self> {
        Self::with_session(app, usage, session_count, SessionStateKind::Idle, 0).await
    }

    async fn with_session(
        app: &mut TestAppContext,
        usage: Option<UsageGetResult>,
        session_count: usize,
        state: SessionStateKind,
        updated_at_ms: u64,
    ) -> anyhow::Result<Self> {
        let runtime = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?,
        );
        let client = Arc::new(MockDaemonClient::new());
        let workspace = client
            .workspace_add(WorkspaceAddParams {
                path: "/work/project".into(),
                confirmed_common_dir: None,
            })
            .await?
            .workspace;
        let mut session_id = String::new();
        for index in 0..session_count {
            let session = client
                .session_create(SessionCreateParams {
                    workspace_id: workspace.id.clone(),
                    title: Some(if index == 0 {
                        "Alpha session".into()
                    } else {
                        format!("Session {index}")
                    }),
                    harness: HarnessKind::DEFAULT.as_str().to_owned(),
                    role: None,
                    model: None,
                })
                .await?
                .session;
            client.set_session_state(&session.id, state);
            client.set_session_updated_at_ms(&session.id, updated_at_ms);
            session_id = session.id;
        }
        let mut init = client.initialize().await?;
        if let Some(usage) = usage {
            client.set_usage(usage);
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
        let mut fixture = Self {
            runtime,
            client,
            shell,
            view: view.clone(),
            workspace_id: workspace.id,
            session_id,
        };
        fixture.wait(format!("session-{}", fixture.session_id).leak());
        Ok(fixture)
    }

    fn advance(&mut self, millis: u64) {
        self.view
            .background_executor()
            .advance_clock(Duration::from_millis(millis));
        self.view.update(|window, _| crate::ui::full_redraw(window));
        self.view.run_until_parked_with_frame();
    }

    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    fn settle_frames(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            if self.drain_frame() == 0 {
                return;
            }
            assert!(Instant::now() < deadline, "frames stayed active");
        }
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

    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    fn wait_until(&mut self, label: &str, mut condition: impl FnMut(&Self) -> bool) {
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

    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    fn wait_absent(&mut self, selector: &'static str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            self.view.run_until_parked_with_frame();
            if self.view.drawn_bounds(selector).is_none() {
                return;
            }
            assert!(Instant::now() < deadline, "{selector} stayed visible");
            self.runtime
                .block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
        }
    }

    fn drain_frame(&mut self) -> usize {
        let count = self.view.update(gpui::Window::run_next_frame_callbacks);
        self.view.run_until_parked_with_frame();
        count
    }

    fn press_enter(&mut self) {
        self.view.simulate_keystrokes("enter");
        self.view.run_until_parked_with_frame();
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

    fn set_progress(&self, seq: u64, progress: zaino_protocol::SessionProgress) {
        self.client
            .set_session_progress(&self.session_id, Some(progress.clone()));
        self.emit(seq, SessionEventKind::ProgressChanged { progress });
    }
}

#[gpui::test]
async fn sync_row_uses_reported_relation_without_another_request(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.wait_until("initial sync status", |f| f.client.sync_status_count() > 0);
    let calls = fixture.client.sync_status_count();

    fixture
        .client
        .emit_notification(DaemonNotification::SyncStatusChanged(
            SyncStatusChangedNotification {
                status: SyncStatusResult {
                    initialized: true,
                    remote: Some("origin".into()),
                    branch: Some("main".into()),
                    dirty: false,
                    ahead: 1,
                    behind: 1,
                    state: "diverged".into(),
                },
            },
        ));
    fixture.wait_until("diverged sync badge", |f| {
        f.shell.read_with(&*f.view, |shell, _| {
            matches!(*shell.state.sync, SyncBadge::Diverged { .. })
        })
    });
    assert_eq!(fixture.client.sync_status_count(), calls);

    fixture
        .client
        .emit_notification(DaemonNotification::SyncStatusChanged(
            SyncStatusChangedNotification {
                status: SyncStatusResult {
                    initialized: true,
                    remote: Some("origin".into()),
                    branch: Some("main".into()),
                    dirty: false,
                    ahead: 0,
                    behind: 0,
                    state: "unknown".into(),
                },
            },
        ));
    fixture.wait_until("uncompared sync badge", |f| {
        f.shell.read_with(&*f.view, |shell, _| {
            matches!(
                &*shell.state.sync,
                SyncBadge::Unknown { label } if label == "Not compared yet"
            )
        })
    });
    assert_eq!(fixture.client.sync_status_count(), calls);

    fixture
        .client
        .emit_notification(DaemonNotification::SyncStatusChanged(
            SyncStatusChangedNotification {
                status: SyncStatusResult {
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
    fixture.wait_until("clean sync badge", |f| {
        f.shell.read_with(&*f.view, |shell, _| {
            matches!(
                &*shell.state.sync,
                SyncBadge::Clean { label } if label == "Synced"
            )
        })
    });
    assert_eq!(fixture.client.sync_status_count(), calls);
}

#[gpui::test]
async fn scale_shortcuts_with_focused_search(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.click("nav-search");
    for (key, width) in [
        ("ctrl-+", 17.6),
        ("ctrl-shift-=", 20.),
        ("cmd-+", 24.),
        ("ctrl--", 20.),
        ("ctrl-0", 16.),
    ] {
        fixture.view.simulate_keystrokes(key);
        fixture.view.run_until_parked_with_frame();
        fixture.wait("palette-overlay");
        assert!(
            (f32::from(
                fixture
                    .wait("nav-icon-nav-search-icons/search.svg")
                    .size
                    .width
            ) - width)
                .abs()
                < 0.6,
            "{key}"
        );
    }
}

#[gpui::test]
async fn scale_choice_in_settings(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture
        .view
        .simulate_resize(gpui::size(gpui::px(1280.), gpui::px(1800.)));
    fixture.click("nav-settings");
    fixture.click("ui-scale-125");
    assert_eq!(
        fixture
            .wait("nav-icon-nav-search-icons/search.svg")
            .size
            .width,
        gpui::px(20.)
    );
}

fn platform_shortcut(key: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("⌘{key}")
    } else {
        format!("Ctrl+{key}")
    }
}

#[gpui::test]
async fn new_session_nav_row_is_active_only_on_its_page(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.wait("session-sess-1");
    assert!(
        fixture
            .view
            .drawn_bounds("nav-label-new-session-tab-false")
            .is_some(),
        "the row starts inactive on the default page"
    );

    fixture.click("new-session-tab");
    fixture.wait("new-session-column");
    assert!(
        fixture
            .view
            .drawn_bounds("nav-label-new-session-tab-true")
            .is_some()
    );
    assert!(
        fixture
            .view
            .drawn_bounds("nav-label-new-session-tab-false")
            .is_none()
    );

    fixture.click("nav-lineups");
    fixture.wait("lineup-page");
    assert!(
        fixture
            .view
            .drawn_bounds("nav-label-new-session-tab-false")
            .is_some(),
        "a page hides the active New session row"
    );

    let session: &'static str = format!("session-{}", fixture.session_id).leak();
    fixture.click(session);
    fixture.wait("session-composer");
    assert!(
        fixture
            .view
            .drawn_bounds("nav-label-new-session-tab-false")
            .is_some(),
        "another Workspace tab hides the active New session row"
    );

    fixture.click("new-session-tab");
    fixture.wait("new-session-column");
    assert!(
        fixture
            .view
            .drawn_bounds("nav-label-new-session-tab-true")
            .is_some()
    );
}

#[gpui::test]
async fn search_row_opens_palette_and_nav_rows_have_icons_and_shortcuts(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();

    for (id, key, path) in [
        ("new-session-tab", "N", "icons/new-session.svg"),
        ("nav-search", "K", "icons/search.svg"),
    ] {
        let hint: &'static str = format!("nav-hint-{id}-{}", platform_shortcut(key)).leak();
        fixture.wait(hint);
        let icon: &'static str = format!("nav-icon-{id}-{path}").leak();
        let icon = fixture.wait(icon);
        assert_eq!(icon.size.width, gpui::px(16.0));
        assert_eq!(icon.size.height, gpui::px(16.0));
    }

    fixture.click("nav-search");
    fixture.wait("palette-overlay");
    fixture.view.simulate_keystrokes("escape");
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.drawn_bounds("palette-overlay").is_none());
}

#[gpui::test]
async fn page_nav_rows_show_their_own_icons(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    for (id, path) in [
        ("nav-agent-config", "icons/agent-config.svg"),
        ("nav-skill-packages", "icons/skill-packages.svg"),
        ("nav-lineups", "icons/lineups.svg"),
    ] {
        let selector: &'static str = format!("nav-icon-{id}-{path}").leak();
        let icon = fixture.view.drawn_bounds(selector).expect(selector);
        assert_eq!(icon.size.width, gpui::px(16.0), "{selector}");
        assert_eq!(icon.size.height, gpui::px(16.0), "{selector}");
    }
}

#[gpui::test]
async fn sidebar_keyboard_focus_reaches_new_session_and_search(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.wait("new-session-tab");
    fixture.view.simulate_keystrokes("down");
    fixture.view.run_until_parked_with_frame();
    fixture.view.simulate_keystrokes("down");
    fixture.view.run_until_parked_with_frame();
    fixture.press_enter();
    fixture.wait("palette-overlay");
    fixture.view.simulate_keystrokes("escape");
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.drawn_bounds("palette-overlay").is_none());

    fixture.view.simulate_keystrokes("up");
    fixture.view.run_until_parked_with_frame();
    fixture.press_enter();
    fixture.wait("tab-label-0");
}

#[gpui::test]
async fn nav_rows_scale_with_the_window_rem_size(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture
        .view
        .update(|window, _| window.set_rem_size(gpui::px(24.0)));
    fixture.shell.update(&mut fixture.view, |_, cx| cx.notify());
    let icon = fixture.wait("nav-icon-nav-search-icons/search.svg");
    assert_eq!(icon.size.width, gpui::px(24.0));
    assert_eq!(icon.size.height, gpui::px(24.0));
    let row = fixture.wait("nav-search");
    assert_eq!(row.size.height, gpui::px(48.0));
}

#[gpui::test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
async fn workspace_header_shows_daemon_count_and_remote_tag(app: &mut TestAppContext) {
    let runtime = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap(),
    );
    let local = Arc::new(MockDaemonClient::new());
    let remote = Arc::new(MockDaemonClient::new());
    let remote_ws = remote
        .workspace_add(WorkspaceAddParams {
            path: "/work/remote".into(),
            confirmed_common_dir: None,
        })
        .await
        .unwrap()
        .workspace;
    let remote_session = remote
        .session_create(SessionCreateParams {
            workspace_id: remote_ws.id.clone(),
            title: Some("Remote session".into()),
            harness: HarnessKind::DEFAULT.as_str().to_owned(),
            role: None,
            model: None,
        })
        .await
        .unwrap()
        .session;
    let local_init = local.initialize().await.unwrap();
    let remote_init = remote.initialize().await.unwrap();
    let (_root, mut view) = app.add_window_view(|_, cx| {
        let fonts = FontFamilies {
            ui: ".SystemUIFont".into(),
            mono: ".SystemUIFont".into(),
        };
        let mut shell =
            ZainoShell::new_with_client(runtime.clone(), fonts.clone(), local, local_init, cx);
        let peer = cx.new(|cx| {
            let page = cx.new(|cx| crate::ui::views::SettingsPage::new(runtime.clone(), None, cx));
            let mut peer = ZainoShell::build(runtime.clone(), fonts, page, cx);
            peer.daemon = crate::model::workspaces::DaemonId(Some("vps".into()));
            peer.state.navigate(NavRoute::Workspace);
            peer.attach_daemon(remote, remote_init, None, cx);
            peer
        });
        shell.set_remotes(vec![("vps".into(), peer.clone())], cx);
        shell.selected_remote = Some(peer);
        shell
    });
    let view = &mut view;
    let runtime_wait = Arc::clone(&runtime);
    let mut wait = |selector: &'static str| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            view.run_until_parked_with_frame();
            if let Some(bounds) = view.drawn_bounds(selector) {
                return bounds;
            }
            assert!(Instant::now() < deadline, "Missing {selector}");
            runtime_wait.block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
        }
    };
    wait(format!("session-{}", remote_session.id).leak());
    wait("workspaces-daemon-count-2 DAEMONS");
    wait(format!("workspace-tag-{}-vps", remote_ws.id).leak());
}

#[gpui::test]
async fn sidebar_measurements_scale_with_the_window_rem_size(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    let workspace: &'static str = format!("workspace-{}", fixture.workspace_id).leak();
    let session: &'static str = format!("session-{}", fixture.session_id).leak();
    assert_eq!(fixture.wait(workspace).size.height, gpui::px(36.0));
    assert_eq!(fixture.wait(session).size.height, gpui::px(28.0));

    fixture
        .view
        .update(|window, _| window.set_rem_size(gpui::px(24.0)));
    fixture.shell.update(&mut fixture.view, |_, cx| cx.notify());
    fixture.view.run_until_parked_with_frame();
    assert_eq!(fixture.wait(workspace).size.height, gpui::px(54.0));
    assert_eq!(fixture.wait(session).size.height, gpui::px(42.0));
}

fn usage_fixture(five_hour: f64, week: f64) -> UsageGetResult {
    let windows = [
        ("five_hour", 18_000, five_hour),
        ("seven_day", 604_800, week),
    ]
    .into_iter()
    .map(|(id, seconds, value)| UsageWindowDto {
        id: id.into(),
        label: id.into(),
        duration_seconds: Some(seconds),
        used_percent: Some(value),
        resets_at_epoch_seconds: Some(1_893_553_445),
    })
    .collect();
    UsageGetResult {
        harnesses: BTreeMap::from([(
            HarnessKind::DEFAULT.as_str().into(),
            UsageSnapshot {
                status: UsageStatus::Available,
                observed_at_epoch_ms: Some(1_893_553_445_000),
                windows,
                ..UsageSnapshot::default()
            },
        )]),
    }
}

#[gpui::test]
async fn running_session_pulse_ring_stops_when_hidden_and_for_reduce_motion(
    app: &mut TestAppContext,
) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.view.update(|window, _| window.activate_window());
    fixture.view.run_until_parked_with_frame();
    fixture.settle_frames();
    assert_eq!(fixture.drain_frame(), 0, "an idle sidebar must be still");

    fixture
        .client
        .emit_notification(DaemonNotification::SessionEvent(SessionEventEnvelope {
            session_id: fixture.session_id.clone(),
            seq: 1,
            timestamp_ms: 0,
            event: SessionEventKind::StateChanged {
                state: SessionStateKind::Running,
                reason: None,
                error: None,
            },
        }));
    let pulse: &'static str = format!("session-pulse-{}", fixture.session_id).leak();
    fixture.wait(pulse);
    fixture.view.run_until_parked_with_frame();
    assert!(
        fixture.drain_frame() > 0,
        "a visible running Session requests frames"
    );

    fixture
        .view
        .simulate_visibility_change(gpui::WindowVisibility::Hidden);
    fixture.view.run_until_parked_with_frame();
    let _ = fixture.drain_frame();
    assert_eq!(
        fixture.drain_frame(),
        0,
        "a hidden window must not request frames"
    );

    fixture
        .view
        .simulate_visibility_change(gpui::WindowVisibility::Visible);
    fixture.view.run_until_parked_with_frame();
    fixture.view.update(|_, cx| cx.set_reduce_motion(true));
    fixture.shell.update(&mut fixture.view, |_, cx| cx.notify());
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.drawn_bounds(pulse).is_none());
    let _ = fixture.drain_frame();
    assert_eq!(
        fixture.drain_frame(),
        0,
        "Reduce motion must not request frames"
    );
}

#[gpui::test]
async fn workspace_group_collapses_in_220ms_with_an_svg_chevron(app: &mut TestAppContext) {
    let clock = app.executor();
    let mut fixture = Fixture::new(app).await.unwrap();
    let header: &'static str = format!("workspace-{}", fixture.workspace_id).leak();
    let sessions: &'static str = format!("workspace-sessions-{}", fixture.workspace_id).leak();
    let chevron: &'static str = format!("workspace-chevron-{}", fixture.workspace_id).leak();
    assert_eq!(fixture.wait(chevron).size.width, gpui::px(12.0));
    let initial = fixture.wait(sessions).size.height;
    assert!(initial > gpui::px(0.0));

    fixture.click(header);
    fixture.view.run_until_parked_with_frame();
    assert_eq!(fixture.wait(sessions).size.height, initial);
    clock.advance_clock(Duration::from_millis(40));
    fixture
        .view
        .update(|window, _| crate::ui::full_redraw(window));
    fixture.view.run_until_parked_with_frame();
    let mid = fixture.wait(sessions).size.height;
    assert!(mid < initial && mid > gpui::px(0.0), "{mid:?}");

    fixture.click(header);
    fixture.view.run_until_parked_with_frame();
    assert_eq!(
        fixture.wait(sessions).size.height,
        mid,
        "an interrupted collapse continues from its current height"
    );
    fixture.advance(20);
    assert!(fixture.wait(sessions).size.height > mid);
    fixture.advance(220);
    assert_eq!(fixture.wait(sessions).size.height, initial);

    fixture.view.update(|_, cx| cx.set_reduce_motion(true));
    fixture.shell.update(&mut fixture.view, |_, cx| cx.notify());
    fixture.view.run_until_parked_with_frame();
    fixture.click(header);
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.drawn_bounds(sessions).is_none());
    fixture.settle_frames();
}

#[gpui::test]
async fn usage_line_shows_both_values_without_bars_and_stays_still(app: &mut TestAppContext) {
    let mut fixture = Fixture::with_usage(app, Some(usage_fixture(40.0, 90.0)))
        .await
        .unwrap();
    let harness = HarnessKind::DEFAULT.as_str();
    let five: &'static str = format!("usage-line-{harness}-5h-40%").leak();
    let week: &'static str = format!("usage-line-{harness}-week-90%").leak();
    fixture.wait(five);
    fixture.wait(week);
    for removed in ["week", "5h", format!("usage-sidebar-bar-{harness}").leak()] {
        assert!(
            fixture.view.drawn_bounds(removed).is_none(),
            "{removed} must not show"
        );
    }
    fixture.advance(320);
    fixture.settle_frames();
    assert_eq!(fixture.drain_frame(), 0, "a settled usage line is still");

    fixture.client.set_usage(usage_fixture(86.0, 40.0));
    fixture
        .client
        .emit_notification(DaemonNotification::UsageChanged);
    let updated_five: &'static str = format!("usage-line-{harness}-5h-86%").leak();
    let updated_week: &'static str = format!("usage-line-{harness}-week-40%").leak();
    fixture.wait(updated_five);
    fixture.wait(updated_week);
    fixture.settle_frames();
    assert_eq!(
        fixture.drain_frame(),
        0,
        "an updated usage line requests no frames"
    );
}

#[test]
fn session_tag_colors_follow_state() {
    assert_eq!(
        session_status(SessionStateKind::NeedsYou),
        (colors::ACCENT, Some("Allow?"), colors::ACCENT_TEXT)
    );
    assert_eq!(
        session_status(SessionStateKind::Error),
        (colors::DANGER, Some("Error"), colors::DANGER)
    );
    assert_eq!(
        session_status(SessionStateKind::Running),
        (colors::SUCCESS, None, colors::TEXT_MUTED)
    );
    assert_eq!(
        session_status(SessionStateKind::WaitingForReply),
        (colors::SUCCESS, None, colors::TEXT_MUTED)
    );
    assert_eq!(
        session_status(SessionStateKind::Idle),
        (colors::IDLE, None, colors::TEXT_MUTED)
    );
}

#[gpui::test]
async fn sidebar_orders_sessions_by_id_number(app: &mut TestAppContext) {
    let mut fixture = Fixture::with_sessions(app, 10).await.unwrap();
    let mut previous = None;
    for n in 1..=10 {
        let selector: &'static str = format!("session-sess-{n}").leak();
        let y = fixture.wait(selector).origin.y;
        if let Some(previous) = previous {
            assert!(y > previous, "sess-{n} must follow the previous session");
        }
        previous = Some(y);
    }
}

fn ticket_session_progress(number: u64, step: bool) -> zaino_protocol::SessionProgress {
    use zaino_protocol::{
        BindingSource, SessionStep, StepEntry, StepStatus, TicketBinding, TicketData,
        TicketSnapshot, TicketState,
    };

    zaino_protocol::SessionProgress {
        binding: Some(TicketBinding {
            repo: "octo/project".into(),
            number,
            source: BindingSource::Branch,
        }),
        github: TicketSnapshot {
            ticket: Some(TicketData {
                title: "Fix focus".into(),
                state: TicketState::Open,
                spec: None,
                counts: None,
            }),
            last_updated_ms: Some(crate::model::progress::now_epoch_ms()),
            ..TicketSnapshot::default()
        },
        step: step.then(|| SessionStep {
            position: 2,
            count: 4,
            text: "Add a GPUI test".into(),
            entries: vec![
                StepEntry {
                    text: "Read spec".into(),
                    status: StepStatus::Done,
                },
                StepEntry {
                    text: "Add a GPUI test".into(),
                    status: StepStatus::Current,
                },
            ],
        }),
        ..zaino_protocol::SessionProgress::default()
    }
}

#[gpui::test]
async fn sidebar_row_with_ticket_binding_shows_number_before_title_and_no_step(
    app: &mut TestAppContext,
) {
    let mut fixture = Fixture::new(app).await.unwrap();
    let id = fixture.session_id.clone();
    let ticket: &'static str = format!("session-row-ticket-{id}-#42").leak();
    let title: &'static str = format!("session-row-title-{id}").leak();
    let row: &'static str = format!("session-{id}").leak();
    fixture.wait(title);
    assert!(
        fixture.view.drawn_bounds(ticket).is_none(),
        "a row without a binding starts with its title"
    );

    fixture.set_progress(1, ticket_session_progress(42, true));
    fixture.wait(ticket);
    let ticket_bounds = fixture.wait(ticket);
    let title_bounds = fixture.wait(title);
    assert!(
        ticket_bounds.right() <= title_bounds.left(),
        "Ticket number sits before the title: {ticket_bounds:?} vs {title_bounds:?}"
    );
    assert_eq!(
        fixture.wait(row).size.height,
        gpui::px(28.0),
        "a Session row stays one 28px line without a Step"
    );
    for selector in [
        format!("session-row-progress-{id}"),
        format!("session-row-position-{id}-2/4"),
        format!("session-row-step-{id}-Add a GPUI test"),
    ] {
        let selector: &'static str = selector.leak();
        assert!(
            fixture.view.drawn_bounds(selector).is_none(),
            "an old sidebar progress element must not render: {selector}"
        );
    }
}

#[gpui::test]
async fn waiting_for_reply_looks_running_and_shows_time_tag(app: &mut TestAppContext) {
    let now = crate::model::progress::now_epoch_ms();
    let updated = now.saturating_sub(4 * 60 * 1000);
    let mut fixture =
        Fixture::with_session(app, None, 1, SessionStateKind::WaitingForReply, updated)
            .await
            .unwrap();
    let id = fixture.session_id.clone();
    let time_tag: &'static str = format!("session-row-tag-{id}-4m").leak();
    let pulse: &'static str = format!("session-pulse-{id}").leak();
    fixture.view.update(|window, _| window.activate_window());
    fixture.view.run_until_parked_with_frame();
    fixture.wait(time_tag);
    fixture.wait(pulse);

    fixture.emit(
        1,
        SessionEventKind::StateChanged {
            state: SessionStateKind::Running,
            reason: None,
            error: None,
        },
    );
    fixture.wait(time_tag);
    fixture.wait(pulse);

    fixture.emit(
        2,
        SessionEventKind::StateChanged {
            state: SessionStateKind::NeedsYou,
            reason: None,
            error: None,
        },
    );
    fixture.wait(format!("session-row-tag-{id}-Allow?").leak());
    fixture.wait_absent(pulse);

    fixture.emit(
        3,
        SessionEventKind::StateChanged {
            state: SessionStateKind::Error,
            reason: None,
            error: None,
        },
    );
    fixture.wait(format!("session-row-tag-{id}-Error").leak());
}

#[gpui::test]
async fn collapsed_workspace_needs_you_dot_tracks_open_permission(app: &mut TestAppContext) {
    let mut fixture = Fixture::with_session(app, None, 1, SessionStateKind::NeedsYou, 0)
        .await
        .unwrap();
    let workspace: &'static str = format!("workspace-{}", fixture.workspace_id).leak();
    let needs_you: &'static str = format!("workspace-needs-you-{}", fixture.workspace_id).leak();
    fixture.view.update(|_, cx| cx.set_reduce_motion(true));
    fixture.view.run_until_parked_with_frame();
    assert!(
        fixture.view.drawn_bounds(needs_you).is_none(),
        "an expanded Workspace header has no dot"
    );

    fixture.click(workspace);
    fixture.wait(needs_you);

    fixture.emit(
        1,
        SessionEventKind::StateChanged {
            state: SessionStateKind::Running,
            reason: None,
            error: None,
        },
    );
    fixture.wait_absent(needs_you);

    fixture.emit(
        2,
        SessionEventKind::StateChanged {
            state: SessionStateKind::NeedsYou,
            reason: None,
            error: None,
        },
    );
    fixture.wait(needs_you);
}

#[gpui::test]
async fn sidebar_scrollbar_stays_clear_of_workspace_chevrons_and_tags(app: &mut TestAppContext) {
    let now = crate::model::progress::now_epoch_ms();
    let mut fixture = Fixture::with_session(
        app,
        None,
        30,
        SessionStateKind::Idle,
        now.saturating_sub(4 * 60 * 1000),
    )
    .await
    .unwrap();
    fixture
        .view
        .simulate_resize(gpui::size(gpui::px(1024.0), gpui::px(700.0)));
    fixture
        .view
        .update(|window, _| crate::ui::full_redraw(window));
    fixture.view.run_until_parked_with_frame();
    let thumb = fixture.wait("scrollbar-workspace-tree");
    let chevron = fixture.wait(format!("workspace-chevron-{}", fixture.workspace_id).leak());
    let tag = fixture.wait("session-row-tag-sess-1-4m");
    assert!(
        thumb.left() >= chevron.right() + gpui::px(6.0),
        "scrollbar thumb touches the Workspace chevron: {thumb:?}, {chevron:?}"
    );
    assert!(
        thumb.left() >= tag.right() + gpui::px(6.0),
        "scrollbar thumb touches a Session tag: {thumb:?}, {tag:?}"
    );
}

#[gpui::test]
async fn a_short_session_title_keeps_its_tag_at_the_right_edge(app: &mut TestAppContext) {
    let mut fixture = Fixture::with_session(app, None, 1, SessionStateKind::NeedsYou, 0)
        .await
        .unwrap();
    let row = fixture.wait(format!("session-{}", fixture.session_id).leak());
    let tag = fixture.wait(format!("session-row-tag-{}-Allow?", fixture.session_id).leak());
    assert_eq!(tag.right(), row.right() - gpui::px(8.0));
}

struct WaitingFixture {
    runtime: Arc<tokio::runtime::Runtime>,
    root: Entity<ZainoShell>,
    remote: Entity<ZainoShell>,
    remote_client: Arc<MockDaemonClient>,
    view: VisualTestContext,
    remote_ids: Vec<String>,
}

impl WaitingFixture {
    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    fn wait_drawn(&mut self, selector: &'static str) -> gpui::Bounds<gpui::Pixels> {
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
    fn wait_absent(&mut self, selector: &'static str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            self.view.run_until_parked_with_frame();
            if self.view.drawn_bounds(selector).is_none() {
                return;
            }
            assert!(Instant::now() < deadline, "{selector} stayed visible");
            self.runtime
                .block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
        }
    }
}

async fn add_sessions(
    client: &MockDaemonClient,
    path: &str,
    sessions: &[(&str, SessionStateKind, u64)],
) -> anyhow::Result<Vec<String>> {
    let workspace = client
        .workspace_add(WorkspaceAddParams {
            path: path.into(),
            confirmed_common_dir: None,
        })
        .await?
        .workspace;
    let mut ids = Vec::with_capacity(sessions.len());
    for (title, state, updated_at_ms) in sessions {
        let session = client
            .session_create(SessionCreateParams {
                workspace_id: workspace.id.clone(),
                title: Some((*title).into()),
                harness: HarnessKind::DEFAULT.as_str().to_owned(),
                role: None,
                model: None,
            })
            .await?
            .session;
        client.set_session_state(&session.id, *state);
        client.set_session_updated_at_ms(&session.id, *updated_at_ms);
        ids.push(session.id);
    }
    Ok(ids)
}

#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
async fn waiting_fixture(
    app: &mut TestAppContext,
    local_sessions: &[(&str, SessionStateKind, u64)],
    remote_sessions: &[(&str, SessionStateKind, u64)],
) -> anyhow::Result<WaitingFixture> {
    let runtime = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?,
    );
    let local_client = Arc::new(MockDaemonClient::new());
    let remote_client = Arc::new(MockDaemonClient::new());
    add_sessions(&local_client, "/work/local", local_sessions).await?;
    let remote_ids = add_sessions(&remote_client, "/work/remote", remote_sessions).await?;
    let local_init = local_client.initialize().await?;
    let remote_init = remote_client.initialize().await?;
    let local_for_shell = Arc::clone(&local_client);
    let remote_for_shell = Arc::clone(&remote_client);
    let runtime_for_view = Arc::clone(&runtime);
    let (root, mut view) = app.add_window_view(|_, cx| {
        let fonts = FontFamilies {
            ui: ".SystemUIFont".into(),
            mono: ".SystemUIFont".into(),
        };
        let mut shell = ZainoShell::new_with_client(
            runtime_for_view.clone(),
            fonts.clone(),
            local_for_shell,
            local_init,
            cx,
        );
        let peer = cx.new(|cx| {
            let page = cx
                .new(|cx| crate::ui::views::SettingsPage::new(runtime_for_view.clone(), None, cx));
            let mut peer = ZainoShell::build(runtime_for_view.clone(), fonts, page, cx);
            peer.daemon = crate::model::workspaces::DaemonId(Some("vps".into()));
            peer.state.navigate(NavRoute::Workspace);
            peer.attach_daemon(remote_for_shell, remote_init, None, cx);
            peer
        });
        shell.set_remotes(vec![("vps".into(), peer)], cx);
        shell
    });
    view.update(|_, cx| cx.set_reduce_motion(true));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        view.run_until_parked_with_frame();
        let ready = root.read_with(&view, |shell, cx| {
            let local_ready = shell
                .workspace_shell
                .model
                .entity
                .as_ref()
                .is_some_and(|model| model.read(cx).lists_loaded());
            let remote_ready = shell.remotes.first().is_some_and(|peer| {
                peer.read(cx)
                    .workspace_shell
                    .model
                    .entity
                    .as_ref()
                    .is_some_and(|model| model.read(cx).lists_loaded())
            });
            local_ready && remote_ready
        });
        if ready {
            break;
        }
        assert!(Instant::now() < deadline, "both Daemon lists did not load");
        runtime.block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
    }
    let remote = root.read_with(&view, |shell, _| shell.remotes[0].clone());
    let view = view.clone();
    Ok(WaitingFixture {
        runtime,
        root,
        remote,
        remote_client,
        view,
        remote_ids,
    })
}

#[gpui::test]
async fn sidebar_counts_waiting_sessions_of_other_daemons(app: &mut TestAppContext) {
    let now = crate::model::progress::now_epoch_ms();
    let mut fixture = waiting_fixture(
        app,
        &[("Local waiting", SessionStateKind::NeedsYou, now - 300_000)],
        &[
            (
                "Remote waiting one",
                SessionStateKind::NeedsYou,
                now - 120_000,
            ),
            (
                "Remote waiting two",
                SessionStateKind::NeedsYou,
                now - 60_000,
            ),
            ("Remote idle", SessionStateKind::Idle, now - 10_000),
        ],
    )
    .await
    .unwrap();
    fixture.wait_drawn("sidebar-other-waiting");
    fixture.wait_drawn("sidebar-other-waiting-count-2");
    fixture.wait_drawn("sidebar-other-waiting-label-needs you");
    assert!(
        fixture
            .view
            .drawn_bounds("sidebar-other-waiting-count-1")
            .is_none()
    );
    assert!(
        fixture
            .view
            .drawn_bounds("sidebar-other-waiting-count-3")
            .is_none()
    );
}

#[gpui::test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
async fn waiting_count_click_opens_the_oldest_session(app: &mut TestAppContext) {
    let now = crate::model::progress::now_epoch_ms();
    let mut fixture = waiting_fixture(
        app,
        &[("Local waiting", SessionStateKind::NeedsYou, now - 600_000)],
        &[
            ("Remote newer", SessionStateKind::NeedsYou, now - 30_000),
            ("Remote oldest", SessionStateKind::NeedsYou, now - 180_000),
            ("Remote middle", SessionStateKind::NeedsYou, now - 90_000),
        ],
    )
    .await
    .unwrap();
    let oldest_id = fixture.remote_ids[1].clone();
    let row = fixture.wait_drawn("sidebar-other-waiting");
    fixture
        .view
        .simulate_click(row.center(), Modifiers::default());
    fixture.view.run_until_parked_with_frame();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        fixture.view.run_until_parked_with_frame();
        let switched = fixture
            .root
            .read_with(&fixture.view, |shell, _| shell.selected_remote.is_some());
        let opened = fixture.remote.read_with(&fixture.view, |remote, _| {
            remote
                .workspace_shell
                .model
                .active()
                .and_then(Tab::session_id)
                == Some(oldest_id.as_str())
        });
        if switched && opened {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "click did not switch to the oldest waiting Session (switched={switched}, opened={opened})"
        );
        fixture
            .runtime
            .block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
    }
}

#[gpui::test]
async fn sidebar_hides_waiting_row_without_waiting_sessions(app: &mut TestAppContext) {
    let now = crate::model::progress::now_epoch_ms();
    let mut fixture = waiting_fixture(
        app,
        &[("Local waiting", SessionStateKind::NeedsYou, now - 60_000)],
        &[("Remote waiting", SessionStateKind::NeedsYou, now - 30_000)],
    )
    .await
    .unwrap();
    fixture.wait_drawn("sidebar-other-waiting");
    let remote_id = fixture.remote_ids[0].clone();
    fixture
        .remote_client
        .set_session_state(&remote_id, SessionStateKind::Idle);
    fixture
        .remote_client
        .emit_notification(DaemonNotification::SessionEvent(SessionEventEnvelope {
            session_id: remote_id,
            seq: 1,
            timestamp_ms: 0,
            event: SessionEventKind::StateChanged {
                state: SessionStateKind::Idle,
                reason: None,
                error: None,
            },
        }));
    fixture.wait_absent("sidebar-other-waiting");
}
