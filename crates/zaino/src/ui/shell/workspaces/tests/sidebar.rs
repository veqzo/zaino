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

    fn drain_frame(&mut self) -> usize {
        let count = self.view.update(gpui::Window::run_next_frame_callbacks);
        self.view.run_until_parked_with_frame();
        count
    }

    fn press_enter(&mut self) {
        self.view.simulate_keystrokes("enter");
        self.view.run_until_parked_with_frame();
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
async fn palette_action_rows_show_page_icons(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.click("nav-search");
    fixture.wait("palette-overlay");
    for title in ["Agent config", "Skill packages", "Lineups"] {
        let selector: &'static str = format!("palette-action-icon-{title}").leak();
        let icon = fixture.view.drawn_bounds(selector).expect(selector);
        assert_eq!(icon.size.width, gpui::px(14.0), "{selector}");
        assert_eq!(icon.size.height, gpui::px(14.0), "{selector}");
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
    assert_eq!(fixture.wait(session).size.height, gpui::px(40.0));

    fixture
        .view
        .update(|window, _| window.set_rem_size(gpui::px(24.0)));
    fixture.shell.update(&mut fixture.view, |_, cx| cx.notify());
    fixture.view.run_until_parked_with_frame();
    assert_eq!(fixture.wait(workspace).size.height, gpui::px(54.0));
    assert_eq!(fixture.wait(session).size.height, gpui::px(60.0));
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
async fn usage_bar_moves_to_new_value_in_320ms_and_honors_reduce_motion(app: &mut TestAppContext) {
    let clock = app.executor();
    let mut fixture = Fixture::with_usage(app, Some(usage_fixture(40.0, 90.0)))
        .await
        .unwrap();
    let harness = HarnessKind::DEFAULT.as_str();
    let bar: &'static str = format!("usage-sidebar-bar-{harness}").leak();
    let start_row: &'static str = format!("usage-sidebar-{harness}-40%").leak();
    fixture.wait(start_row);
    fixture.advance(320);
    let start = fixture.wait(bar).size.width;
    assert!(start > gpui::px(0.0), "{start:?}");

    fixture.click("week");
    fixture.view.run_until_parked_with_frame();
    clock.advance_clock(Duration::from_millis(40));
    fixture
        .view
        .update(|window, _| crate::ui::full_redraw(window));
    fixture.view.run_until_parked_with_frame();
    let mid = fixture.wait(bar).size.width;
    assert!(mid > start, "{start:?} -> {mid:?}");

    fixture.click("5h");
    fixture.view.run_until_parked_with_frame();
    assert_eq!(
        fixture.wait(bar).size.width,
        mid,
        "an interrupted usage bar continues from its current width"
    );
    fixture.advance(40);
    let returning = fixture.wait(bar).size.width;
    assert!(
        returning < mid && returning > start,
        "{mid:?} -> {returning:?}"
    );
    fixture.advance(320);
    assert_eq!(fixture.wait(bar).size.width, start);

    fixture.click("week");
    fixture.advance(40);
    let mid = fixture.wait(bar).size.width;
    fixture.advance(320);
    let end = fixture.wait(bar).size.width;
    assert!(mid > start && mid < end, "{start:?} {mid:?} {end:?}");
    fixture.settle_frames();
    assert_eq!(fixture.drain_frame(), 0, "a settled usage bar is still");

    fixture.view.update(|_, cx| cx.set_reduce_motion(true));
    fixture.shell.update(&mut fixture.view, |_, cx| cx.notify());
    fixture.view.run_until_parked_with_frame();
    fixture.click("5h");
    fixture.view.run_until_parked_with_frame();
    assert_eq!(fixture.wait(bar).size.width, start);
    let _ = fixture.drain_frame();
    assert_eq!(
        fixture.drain_frame(),
        0,
        "Reduce motion must not request frames"
    );
}

#[test]
fn session_tag_colors_follow_state() {
    assert_eq!(
        session_status(SessionStateKind::NeedsYou).2,
        colors::ACCENT_TEXT
    );
    assert_eq!(session_status(SessionStateKind::Error).2, colors::DANGER);
    assert_eq!(
        session_status(SessionStateKind::Running).2,
        colors::TEXT_MUTED
    );
    assert_eq!(
        session_status(SessionStateKind::WaitingForReply).2,
        colors::TEXT_MUTED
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
