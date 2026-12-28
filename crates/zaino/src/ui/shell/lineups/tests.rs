use crate::ui::test_frames::DrawnBounds as _;
use std::time::{Duration, Instant};

use gpui::TestBackgroundExecutorExt as _;
use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext, WindowVisibility, px};
use tokio::runtime::Builder;
use zaino_protocol::{
    HarnessKind, LineupAssignmentDto, LineupDto, LineupListResult, UsageGetResult, UsageSnapshot,
    UsageStatus, UsageWindowDto,
};

use super::*;
use crate::assets::FontFamilies;
use crate::daemon_client::MockDaemonClient;

const PRIMARY: HarnessKind = HarnessKind::ALL[0];
const ALTERNATE: HarnessKind = HarnessKind::ALL[1];

fn role_lineup(id: &str, name: &str, assignments: [&str; 4]) -> LineupDto {
    LineupDto {
        id: id.into(),
        name: name.into(),
        description: format!("{name} description"),
        fallback: None,
        thresholds: BTreeMap::new(),
        roles: ["planner", "implementer", "explorer", "reviewer"]
            .into_iter()
            .zip(assignments)
            .map(|(role, harness)| {
                (
                    role.into(),
                    LineupAssignmentDto {
                        harness: harness.into(),
                        model: Some(format!("{harness}-{role}")),
                    },
                )
            })
            .collect(),
    }
}

fn orb_fixture() -> LineupListResult {
    LineupListResult {
        machine: Some("example".into()),
        active_id: Some("one".into()),
        lineups: vec![
            role_lineup(
                "one",
                "One",
                [
                    PRIMARY.as_str(),
                    PRIMARY.as_str(),
                    ALTERNATE.as_str(),
                    ALTERNATE.as_str(),
                ],
            ),
            role_lineup(
                "two",
                "Two",
                [
                    ALTERNATE.as_str(),
                    ALTERNATE.as_str(),
                    ALTERNATE.as_str(),
                    ALTERNATE.as_str(),
                ],
            ),
        ],
    }
}

fn usage_selector(kind: &str, period: &str, value: &str) -> &'static str {
    Box::leak(format!("usage-{kind}-{}-{period}-{value}", PRIMARY.as_str()).into_boxed_str())
}

fn usage_fixture() -> UsageGetResult {
    UsageGetResult {
        harnesses: [
            (
                PRIMARY.as_str().into(),
                UsageSnapshot {
                    status: UsageStatus::Available,
                    account: Some("personal-pro".into()),
                    windows: [("5h", 18_000, 86.), ("week", 604_800, 41.)]
                        .map(|(id, seconds, used)| UsageWindowDto {
                            id: id.into(),
                            label: id.into(),
                            duration_seconds: Some(seconds),
                            used_percent: Some(used),
                            resets_at_epoch_seconds: None,
                        })
                        .into(),
                    ..Default::default()
                },
            ),
            (
                ALTERNATE.as_str().into(),
                UsageSnapshot {
                    account: Some("team-key".into()),
                    ..Default::default()
                },
            ),
        ]
        .into(),
    }
}

#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
fn wait_for(
    runtime: &Arc<tokio::runtime::Runtime>,
    view: &mut VisualTestContext,
    selector: &'static str,
) -> gpui::Bounds<gpui::Pixels> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        view.run_until_parked_with_frame();
        if let Some(bounds) = view.drawn_bounds(selector) {
            return bounds;
        }
        assert!(Instant::now() < deadline, "Missing {selector}");
        runtime.block_on(tokio::task::yield_now());
    }
}

fn click_selector(
    runtime: &Arc<tokio::runtime::Runtime>,
    view: &mut VisualTestContext,
    selector: &'static str,
) {
    let bounds = wait_for(runtime, view, selector);
    view.simulate_click(bounds.center(), Modifiers::default());
    view.run_until_parked_with_frame();
}

fn model_catalogs() -> BTreeMap<String, Vec<String>> {
    BTreeMap::from([
        (PRIMARY.as_str().to_owned(), vec!["deep".into()]),
        (ALTERNATE.as_str().to_owned(), vec!["other".into()]),
    ])
}

async fn open_lineups(
    app: &mut TestAppContext,
    fixture: LineupListResult,
) -> (
    Arc<tokio::runtime::Runtime>,
    Arc<MockDaemonClient>,
    Entity<ZainoShell>,
    VisualTestContext,
) {
    open_lineups_with_usage(app, fixture, usage_fixture()).await
}

async fn open_lineups_with_usage(
    app: &mut TestAppContext,
    fixture: LineupListResult,
    usage: UsageGetResult,
) -> (
    Arc<tokio::runtime::Runtime>,
    Arc<MockDaemonClient>,
    Entity<ZainoShell>,
    VisualTestContext,
) {
    open_lineups_full(app, fixture, usage, BTreeMap::new()).await
}

async fn open_lineups_with_catalogs(
    app: &mut TestAppContext,
    fixture: LineupListResult,
    catalogs: BTreeMap<String, Vec<String>>,
) -> (
    Arc<tokio::runtime::Runtime>,
    Arc<MockDaemonClient>,
    Entity<ZainoShell>,
    VisualTestContext,
) {
    open_lineups_full(app, fixture, usage_fixture(), catalogs).await
}

#[expect(
    clippy::expect_used,
    reason = "a missing runtime, mock response or UI element fails the test"
)]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
async fn open_lineups_full(
    app: &mut TestAppContext,
    fixture: LineupListResult,
    usage: UsageGetResult,
    catalogs: BTreeMap<String, Vec<String>>,
) -> (
    Arc<tokio::runtime::Runtime>,
    Arc<MockDaemonClient>,
    Entity<ZainoShell>,
    VisualTestContext,
) {
    let runtime = Arc::new(
        Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime"),
    );
    let client = Arc::new(MockDaemonClient::new());
    client.set_lineups(fixture, None);
    client.set_usage(usage);
    client.set_model_catalogs(catalogs);
    let mut init = client.initialize().await.expect("mock initialize");
    init.capabilities.usage = true;
    let (shell, mut view) = app.add_window_view(|_, cx| {
        let fonts = FontFamilies {
            ui: ".SystemUIFont".into(),
            mono: ".SystemUIFont".into(),
        };
        ZainoShell::new_with_client(runtime.clone(), fonts, client.clone(), init, cx)
    });
    let view = &mut view;
    let nav = view
        .drawn_bounds("nav-lineups")
        .expect("Lineups navigation");
    view.simulate_click(nav.center(), Modifiers::default());
    wait_for(&runtime, view, "lineup-page");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        view.run_until_parked_with_frame();
        if shell.read_with(view, |shell, _| {
            !shell.lineups.busy() && shell.lineups.first_status().is_some()
        }) {
            break;
        }
        assert!(Instant::now() < deadline, "Lineups did not finish loading");
        runtime.block_on(tokio::task::yield_now());
    }
    (runtime, client, shell, view.clone())
}

#[gpui::test]
async fn lineup_role_lists_models_of_its_harness(app: &mut TestAppContext) {
    let (runtime, _client, _shell, mut view) =
        open_lineups_with_catalogs(app, orb_fixture(), model_catalogs()).await;
    let view = &mut view;
    click_selector(&runtime, view, "lineup-role-model-planner");
    let _ = wait_for(&runtime, view, "model-choice-deep");
    assert!(view.drawn_bounds("model-choice-other").is_none());
    click_selector(&runtime, view, "lineup-role-cancel-planner");
    assert!(view.drawn_bounds("lineup-editor-planner").is_none());
    click_selector(&runtime, view, "lineup-role-model-explorer");
    let _ = wait_for(&runtime, view, "model-choice-other");
    assert!(view.drawn_bounds("model-choice-deep").is_none());
}

#[gpui::test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
async fn lineup_role_accepts_a_custom_model(app: &mut TestAppContext) {
    let (runtime, client, _shell, mut view) =
        open_lineups_with_catalogs(app, orb_fixture(), model_catalogs()).await;
    let view = &mut view;
    click_selector(&runtime, view, "lineup-role-model-planner");
    click_selector(&runtime, view, "lineup-model-input-planner");
    view.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    });
    view.simulate_input("custom-7");
    view.run_until_parked_with_frame();
    click_selector(&runtime, view, "lineup-role-save-planner");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        view.run_until_parked_with_frame();
        let lineups = runtime.block_on(client.lineup_list()).expect("lineup list");
        if lineups
            .lineups
            .first()
            .and_then(|lineup| lineup.roles.get("planner"))
            .and_then(|assignment| assignment.model.as_deref())
            == Some("custom-7")
        {
            break;
        }
        assert!(Instant::now() < deadline, "custom model was not saved");
        runtime.block_on(tokio::task::yield_now());
    }
    assert!(view.drawn_bounds("lineup-editor-planner").is_none());
}

#[gpui::test]
async fn lineup_model_list_follows_the_harness(app: &mut TestAppContext) {
    let (runtime, _client, _shell, mut view) =
        open_lineups_with_catalogs(app, orb_fixture(), model_catalogs()).await;
    let view = &mut view;
    click_selector(&runtime, view, "lineup-role-model-planner");
    let _ = wait_for(&runtime, view, "model-choice-deep");
    let alternate: &'static str = format!("lineup-harness-choice-{}", ALTERNATE.as_str()).leak();
    click_selector(&runtime, view, alternate);
    let _ = wait_for(&runtime, view, "model-choice-other");
    assert!(view.drawn_bounds("model-choice-deep").is_none());
}

#[test]
fn one_harness_lineup_gives_one_orb_color() {
    let lineup = role_lineup(
        "same",
        "Same",
        [
            ALTERNATE.as_str(),
            ALTERNATE.as_str(),
            ALTERNATE.as_str(),
            ALTERNATE.as_str(),
        ],
    );
    let roles = orb_roles(&lineup);
    assert_eq!(roles.len(), 4);
    assert!(roles.iter().all(|role| role.color == roles[0].color));
}

#[gpui::test]
async fn lineup_switch_sweeps_the_new_colors(app: &mut TestAppContext) {
    let (runtime, _client, shell, mut view) = open_lineups(app, orb_fixture()).await;
    let view = &mut view;
    view.update(|window, _| window.activate_window());
    view.run_until_parked_with_frame();
    wait_for(&runtime, view, "lineup-choice-two");
    assert!(!shell.read_with(view, |shell, cx| {
        shell.lineups.orb.read(cx).is_sweeping()
    }));
    let button = wait_for(&runtime, view, "lineup-choice-two");
    view.simulate_click(button.center(), Modifiers::default());
    wait_for(&runtime, view, "lineup-active-0-two");
    assert!(shell.read_with(view, |shell, cx| {
        shell.lineups.orb.read(cx).is_sweeping()
    }));
}

#[gpui::test]
async fn role_click_highlights_and_second_click_clears(app: &mut TestAppContext) {
    let (runtime, _client, shell, mut view) = open_lineups(app, orb_fixture()).await;
    let view = &mut view;
    let role = wait_for(&runtime, view, "lineup-role-planner");
    view.simulate_click(role.center(), Modifiers::default());
    view.run_until_parked_with_frame();
    assert_eq!(
        shell.read_with(view, |shell, _| shell.lineups.role.clone()),
        Some("planner".into())
    );
    let role = wait_for(&runtime, view, "lineup-role-planner");
    view.simulate_click(role.center(), Modifiers::default());
    view.run_until_parked_with_frame();
    assert_eq!(
        shell.read_with(view, |shell, _| shell.lineups.role.clone()),
        None
    );
}

#[gpui::test]
async fn unknown_harness_shows_the_plain_fallback_icon(app: &mut TestAppContext) {
    let fixture = LineupListResult {
        machine: Some("example".into()),
        active_id: Some("future".into()),
        lineups: vec![role_lineup("future", "Future", ["future"; 4])],
    };
    let (runtime, _client, _shell, mut view) = open_lineups(app, fixture).await;
    let view = &mut view;
    let icon = wait_for(&runtime, view, "lineup-role-icon-planner");
    assert_eq!(icon.size.width, px(15.0));
    assert_eq!(icon.size.height, px(15.0));
}

#[gpui::test]
async fn lineup_controls_activate_from_the_keyboard(app: &mut TestAppContext) {
    let (runtime, _client, shell, mut view) = open_lineups(app, orb_fixture()).await;
    let view = &mut view;
    let role = wait_for(&runtime, view, "lineup-role-planner");
    view.simulate_click(role.center(), Modifiers::default());
    view.run_until_parked_with_frame();
    assert_eq!(
        shell.read_with(view, |shell, _| shell.lineups.role.clone()),
        Some("planner".into())
    );
    let role = wait_for(&runtime, view, "lineup-role-planner");
    view.simulate_click(role.center(), Modifiers::default());
    view.run_until_parked_with_frame();
    assert_eq!(
        shell.read_with(view, |shell, _| shell.lineups.role.clone()),
        None
    );
    view.simulate_keystrokes("enter");
    view.run_until_parked_with_frame();
    assert_eq!(
        shell.read_with(view, |shell, _| shell.lineups.role.clone()),
        Some("planner".into()),
        "a focused Role row must toggle with Enter"
    );
}

#[gpui::test]
async fn orb_stops_requesting_frames_when_hidden_and_for_reduce_motion(app: &mut TestAppContext) {
    let (runtime, _client, shell, mut view) = open_lineups(app, orb_fixture()).await;
    let view = &mut view;
    wait_for(&runtime, view, "lineup-orb");
    view.update(|window, _| window.activate_window());
    view.run_until_parked_with_frame();
    assert!(view.update(|window, _| window.is_window_active()));

    let drain_frame = |view: &mut VisualTestContext| {
        let count = view.update(gpui::Window::run_next_frame_callbacks);
        view.run_until_parked_with_frame();
        count
    };
    assert!(
        drain_frame(view) > 0,
        "a visible orb requests animation frames"
    );

    view.simulate_visibility_change(WindowVisibility::Hidden);
    view.run_until_parked_with_frame();
    let _ = drain_frame(view);
    assert_eq!(
        drain_frame(view),
        0,
        "a hidden window must not request frames"
    );

    view.simulate_visibility_change(WindowVisibility::Visible);
    view.run_until_parked_with_frame();
    view.update(|_, cx| cx.set_reduce_motion(true));
    shell.update(view, |_, cx| cx.notify());
    view.run_until_parked_with_frame();
    let _ = drain_frame(view);
    assert_eq!(
        drain_frame(view),
        0,
        "Reduce motion must not request frames"
    );

    view.update(|_, cx| cx.set_reduce_motion(false));
    shell.update(view, |_, cx| cx.notify());
    view.run_until_parked_with_frame();
    let agent_config = view.drawn_bounds("nav-agent-config");
    assert!(agent_config.is_some(), "Agent config navigation");
    if let Some(agent_config) = agent_config {
        view.simulate_click(agent_config.center(), Modifiers::default());
    }
    view.run_until_parked_with_frame();
    let _ = drain_frame(view);
    assert_eq!(
        drain_frame(view),
        0,
        "a hidden Lineups page must not request frames"
    );
}

#[gpui::test]
async fn orb_scales_with_window_rem_size(app: &mut TestAppContext) {
    let (runtime, _client, shell, mut view) = open_lineups(app, orb_fixture()).await;
    let view = &mut view;
    let default = wait_for(&runtime, view, "lineup-orb");
    assert_eq!(default.size.width, px(310.0));
    assert_eq!(default.size.height, px(274.0));
    let row = wait_for(&runtime, view, "lineup-role-planner");
    assert_eq!(row.size.height, px(52.0));

    view.update(|window, _| window.set_rem_size(px(24.0)));
    shell.update(view, |_, cx| cx.notify());
    view.run_until_parked_with_frame();
    let scaled = wait_for(&runtime, view, "lineup-orb");
    assert_eq!(scaled.size.width, px(465.0));
    assert_eq!(scaled.size.height, px(411.0));
    let row = wait_for(&runtime, view, "lineup-role-planner");
    assert_eq!(row.size.height, px(78.0));
}

#[expect(
    clippy::expect_used,
    reason = "a missing mock response or UI element fails the test"
)]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
#[expect(
    clippy::cognitive_complexity,
    reason = "This integration fixture verifies both Daemons in one activation sequence"
)]
async fn switch_lineup(
    app: &mut TestAppContext,
    refusal: Option<&str>,
    mixed: bool,
    expected: &'static str,
) {
    let runtime = Arc::new(
        Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime"),
    );
    let client = Arc::new(MockDaemonClient::new());
    let fixture = LineupListResult {
        machine: Some("example".into()),
        active_id: Some("one".into()),
        lineups: ["one", "two"]
            .into_iter()
            .map(|id| LineupDto {
                id: id.into(),
                name: id.into(),
                description: String::new(),
                fallback: None,
                thresholds: BTreeMap::new(),
                roles: BTreeMap::new(),
            })
            .collect(),
    };
    client.set_lineups(fixture.clone(), refusal.map(str::to_owned));
    let second = mixed.then(|| {
        let other = Arc::new(MockDaemonClient::new());
        other.set_lineups(
            LineupListResult {
                machine: Some("second".into()),
                ..fixture
            },
            Some("Login needed".into()),
        );
        other
    });
    let init = client.initialize().await.expect("mock initialize");
    let (_, mut view) = app.add_window_view(|_, cx| {
        let fonts = FontFamilies {
            ui: ".SystemUIFont".into(),
            mono: ".SystemUIFont".into(),
        };
        let mut shell =
            ZainoShell::new_with_client(runtime.clone(), fonts, client.clone(), init, cx);
        if let Some(other) = &second {
            shell.lineups.set_daemons(vec![
                ("Local".into(), client.clone()),
                ("Remote".into(), other.clone()),
            ]);
        }
        shell
    });
    let view = &mut view;
    let nav = view
        .drawn_bounds("nav-lineups")
        .expect("Lineups navigation");
    view.simulate_click(nav.center(), Modifiers::default());
    let deadline = Instant::now() + Duration::from_secs(5);
    let button = loop {
        view.run_until_parked_with_frame();
        if let Some(bounds) = view.drawn_bounds("lineup-choice-two") {
            break bounds;
        }
        assert!(Instant::now() < deadline, "Lineup switch did not render");
        runtime.block_on(tokio::task::yield_now());
    };
    assert!(view.drawn_bounds("lineup-active-0-one").is_some());
    view.simulate_click(button.center(), Modifiers::default());
    let deadline = Instant::now() + Duration::from_secs(5);
    while view.drawn_bounds(expected).is_none() {
        view.run_until_parked_with_frame();
        assert!(Instant::now() < deadline, "Daemon result did not render");
        runtime.block_on(tokio::task::yield_now());
    }
    for index in 0..if second.is_some() { 2 } else { 1 } {
        let row_selector: &'static str = if index == 0 {
            "lineup-daemon-0"
        } else {
            "lineup-daemon-1"
        };
        let row = view.drawn_bounds(row_selector).expect("Daemon row");
        let error_selector: &'static str = if index == 0 {
            "lineup-error-0"
        } else {
            "lineup-error-1"
        };
        if let Some(error) = view.drawn_bounds(error_selector) {
            assert!(
                error.top() >= row.top() && error.bottom() <= row.bottom() + px(0.5),
                "{error_selector} is outside {row_selector}: {error:?} vs {row:?}"
            );
        }
    }
    if let Some(other) = second {
        assert!(view.drawn_bounds("lineup-active-0-two").is_some());
        assert!(view.drawn_bounds("lineup-active-1-one").is_some());
        assert_eq!(
            other
                .lineup_list()
                .await
                .expect("second Daemon status")
                .active_id
                .as_deref(),
            Some("one")
        );
    }
    let status = client.lineup_list().await.expect("first Daemon status");
    assert_eq!(
        status.active_id.as_deref(),
        Some(if refusal.is_some() { "one" } else { "two" })
    );
}

#[gpui::test]
async fn lineup_page_reports_activation(app: &mut TestAppContext) {
    switch_lineup(app, None, false, "lineup-active-0-two").await;
}

#[gpui::test]
async fn lineup_page_reports_login_refusal(app: &mut TestAppContext) {
    switch_lineup(app, Some("Login needed"), false, "lineup-error-0").await;
}

#[gpui::test]
async fn lineup_page_reports_partial_activation(app: &mut TestAppContext) {
    switch_lineup(app, None, true, "lineup-error-1").await;
}

fn lineup_with_roles(id: &str, roles: &[&str]) -> LineupDto {
    LineupDto {
        id: id.into(),
        name: id.into(),
        description: format!("{id} description"),
        fallback: None,
        thresholds: BTreeMap::new(),
        roles: roles
            .iter()
            .map(|role| {
                (
                    (*role).into(),
                    LineupAssignmentDto {
                        harness: PRIMARY.as_str().into(),
                        model: Some(format!("{role}-model")),
                    },
                )
            })
            .collect(),
    }
}

#[gpui::test]
async fn lineup_card_splits_roles_and_orb_with_aligned_columns(app: &mut TestAppContext) {
    let (runtime, _client, _shell, mut view) = open_lineups(app, orb_fixture()).await;
    let view = &mut view;
    let card = wait_for(&runtime, view, "lineup-card");
    let left = wait_for(&runtime, view, "lineup-card-left");
    let right = wait_for(&runtime, view, "lineup-card-right");
    assert_eq!(right.size.width, px(310.0));
    assert!(left.right() <= right.left() + px(0.5));
    assert!(card.top() <= left.top() && left.bottom() <= card.bottom() + px(0.5));
    assert!(right.size.height >= card.size.height - px(2.5));

    for selector in [
        "lineup-role-planner",
        "lineup-role-implementer",
        "lineup-role-explorer",
        "lineup-role-reviewer",
    ] {
        assert_eq!(wait_for(&runtime, view, selector).size.height, px(52.0));
    }
    let planner = wait_for(&runtime, view, "lineup-role-planner");
    let implementer = wait_for(&runtime, view, "lineup-role-implementer");
    let explorer = wait_for(&runtime, view, "lineup-role-explorer");
    let reviewer = wait_for(&runtime, view, "lineup-role-reviewer");
    assert!(planner.top() < implementer.top());
    assert!(implementer.top() < explorer.top());
    assert!(explorer.top() < reviewer.top());

    let tile = wait_for(&runtime, view, "lineup-role-tile-planner");
    assert_eq!(tile.size.width, px(30.0));
    assert_eq!(tile.size.height, px(30.0));
    let names = [
        "lineup-role-name-planner",
        "lineup-role-name-implementer",
        "lineup-role-name-explorer",
        "lineup-role-name-reviewer",
    ]
    .map(|selector| wait_for(&runtime, view, selector).left());
    assert!(
        names
            .windows(2)
            .all(|pair| (pair[0] - pair[1]).abs() < px(0.5)),
        "{names:?}"
    );
    let harnesses = [
        "lineup-role-harness-planner",
        "lineup-role-harness-implementer",
        "lineup-role-harness-explorer",
        "lineup-role-harness-reviewer",
    ]
    .map(|selector| wait_for(&runtime, view, selector).left());
    assert!(
        harnesses
            .windows(2)
            .all(|pair| (pair[0] - pair[1]).abs() < px(0.5)),
        "{harnesses:?}"
    );
    let models = [
        "lineup-role-model-planner",
        "lineup-role-model-implementer",
        "lineup-role-model-explorer",
        "lineup-role-model-reviewer",
    ]
    .map(|selector| wait_for(&runtime, view, selector).right());
    assert!(
        models
            .windows(2)
            .all(|pair| (pair[0] - pair[1]).abs() < px(0.5)),
        "{models:?}"
    );
    assert!(wait_for(&runtime, view, "lineup-legend").left() > right.left());
}

#[gpui::test]
async fn lineup_card_grows_with_more_than_four_roles(app: &mut TestAppContext) {
    let lineup = lineup_with_roles(
        "wide",
        &[
            "planner",
            "implementer",
            "explorer",
            "reviewer",
            "tester",
            "writer",
        ],
    );
    let fixture = LineupListResult {
        machine: Some("example".into()),
        active_id: Some("wide".into()),
        lineups: vec![lineup],
    };
    let (runtime, _client, _shell, mut view) = open_lineups(app, fixture).await;
    let view = &mut view;
    let card = wait_for(&runtime, view, "lineup-card");
    let right = wait_for(&runtime, view, "lineup-card-right");
    let writer = wait_for(&runtime, view, "lineup-role-writer");
    let _ = wait_for(&runtime, view, "lineup-role-tester");
    assert!(card.size.height > px(274.0));
    assert!(writer.bottom() <= card.bottom() + px(0.5));
    assert!(right.size.height >= card.size.height - px(2.5));
}

fn many_lineup_fixture(count: usize) -> LineupListResult {
    LineupListResult {
        machine: Some("example".into()),
        active_id: Some("lineup-0".into()),
        lineups: (0..count)
            .map(|index| {
                let roles = ["planner", "implementer", "explorer", "reviewer"];
                lineup_with_roles(&format!("lineup-{index}"), &roles)
            })
            .collect(),
    }
}

#[gpui::test]
async fn lineup_switch_keeps_store_order(app: &mut TestAppContext) {
    let roles = ["planner", "implementer", "explorer", "reviewer"];
    let fixture = LineupListResult {
        machine: Some("example".into()),
        active_id: Some("zeta".into()),
        lineups: vec![
            lineup_with_roles("zeta", &roles),
            lineup_with_roles("alpha", &roles),
        ],
    };
    let (runtime, _client, _shell, mut view) = open_lineups(app, fixture).await;
    let view = &mut view;
    let first = wait_for(&runtime, view, "lineup-choice-zeta");
    let second = wait_for(&runtime, view, "lineup-choice-alpha");
    let highlight = wait_for(&runtime, view, "lineup-switch-highlight");
    assert!(first.left() < second.left());
    assert_eq!(highlight.left(), first.left());
}

#[gpui::test]
async fn lineup_switch_matches_design_and_handles_many_lineups(app: &mut TestAppContext) {
    let (runtime, _client, _shell, mut view) = open_lineups(app, many_lineup_fixture(8)).await;
    let view = &mut view;
    let first = wait_for(&runtime, view, "lineup-choice-lineup-0");
    let second = wait_for(&runtime, view, "lineup-choice-lineup-1");
    let last = wait_for(&runtime, view, "lineup-choice-lineup-7");
    let switch = wait_for(&runtime, view, "lineup-switch");
    assert_eq!(switch.size.height, px(38.0));
    assert_eq!(first.size.width, px(156.0));
    assert_eq!(first.size.height, px(30.0));
    assert_eq!(second.top(), first.top());
    assert_eq!(last.top(), first.top());
    let highlight = wait_for(&runtime, view, "lineup-switch-highlight");
    assert_eq!(highlight.left(), first.left());
    assert_eq!(highlight.top(), first.top());
    assert_eq!(highlight.size.width, px(156.0));
    assert_eq!(highlight.size.height, px(30.0));

    view.simulate_click(second.center(), Modifiers::default());
    let _ = wait_for(&runtime, view, "lineup-active-0-lineup-1");
    let second = wait_for(&runtime, view, "lineup-choice-lineup-1");
    view.background_executor()
        .advance_clock(Duration::from_millis(20));
    view.update(|window, _| crate::ui::full_redraw(window));
    view.run_until_parked_with_frame();
    let mid = wait_for(&runtime, view, "lineup-switch-highlight");
    assert!(
        mid.left() > first.left() && mid.left() < second.left(),
        "{:?} -> {:?} -> {:?}",
        first.left(),
        mid.left(),
        second.left()
    );
    view.background_executor()
        .advance_clock(Duration::from_millis(240));
    view.update(|window, _| crate::ui::full_redraw(window));
    view.run_until_parked_with_frame();
    let settled = wait_for(&runtime, view, "lineup-switch-highlight");
    assert_eq!(settled.left(), second.left());
}

#[gpui::test]
async fn usage_fill_continues_when_the_page_reopens_mid_flight(app: &mut TestAppContext) {
    let (runtime, _client, _shell, mut view) = open_lineups(app, orb_fixture()).await;
    let view = &mut view;
    let fill0 = usage_selector("fill", "5h", "0%");
    let fill86 = usage_selector("fill", "5h", "86%");
    let _ = wait_for(&runtime, view, "lineup-choice-one");
    let _ = wait_for(&runtime, view, fill0);
    view.background_executor()
        .advance_clock(Duration::from_millis(300));
    view.update(|window, _| crate::ui::full_redraw(window));
    view.run_until_parked_with_frame();
    let nav = view.drawn_bounds("nav-agent-config").unwrap();
    view.simulate_click(nav.center(), Modifiers::default());
    view.run_until_parked_with_frame();
    let nav = view.drawn_bounds("nav-lineups").unwrap();
    view.simulate_click(nav.center(), Modifiers::default());
    let _ = wait_for(&runtime, view, "lineup-choice-one");
    assert!(
        view.drawn_bounds(fill0).is_none(),
        "reopening mid-flight must continue from the current value"
    );
    assert!(view.drawn_bounds(fill86).is_none());
    view.background_executor()
        .advance_clock(Duration::from_millis(300));
    view.update(|window, _| crate::ui::full_redraw(window));
    view.run_until_parked_with_frame();
    let _ = wait_for(&runtime, view, fill86);
}

#[gpui::test]
async fn lineups_page_fits_small_and_wide_windows(app: &mut TestAppContext) {
    let (runtime, _client, _shell, mut view) = open_lineups(app, many_lineup_fixture(8)).await;
    let view = &mut view;
    let _ = wait_for(&runtime, view, "lineup-choice-lineup-0");
    for (width, height) in [(1024.0, 700.0), (1920.0, 1080.0)] {
        view.simulate_resize(gpui::size(px(width), px(height)));
        view.update(|window, _| crate::ui::full_redraw(window));
        view.run_until_parked_with_frame();
        let page = wait_for(&runtime, view, "lineup-page");
        let card = wait_for(&runtime, view, "lineup-card");
        let usage = wait_for(&runtime, view, "usage-limits-card");
        let switch = wait_for(&runtime, view, "lineup-switch");
        assert!(card.left() >= page.left() && card.right() <= page.right());
        assert!(usage.left() >= page.left() && usage.right() <= page.right());
        assert!(switch.left() >= page.left() && switch.right() <= page.right());
        assert!(card.size.width <= px(900.0));
        assert!(card.size.width >= px(700.0));
        if width > 1280.0 {
            assert_eq!(card.size.width, px(900.0));
        }
    }
}

fn tabular_glyph(face: &ttf_parser::Face<'_>, glyph: ttf_parser::GlyphId) -> ttf_parser::GlyphId {
    let Some(gsub) = face.tables().gsub else {
        return glyph;
    };
    for feature_index in 0..gsub.features.len() {
        let Some(feature) = gsub.features.get(feature_index) else {
            continue;
        };
        if feature.tag != ttf_parser::Tag::from_bytes(b"tnum") {
            continue;
        }
        for lookup_index in 0..feature.lookup_indices.len() {
            let Some(lookup_index) = feature.lookup_indices.get(lookup_index) else {
                continue;
            };
            let Some(lookup) = gsub.lookups.get(lookup_index) else {
                continue;
            };
            for subtable_index in 0..lookup.subtables.len() {
                let Some(subtable) = lookup
                    .subtables
                    .get::<ttf_parser::gsub::SubstitutionSubtable>(subtable_index)
                else {
                    continue;
                };
                let ttf_parser::gsub::SubstitutionSubtable::Single(single) = subtable else {
                    continue;
                };
                match single {
                    ttf_parser::gsub::SingleSubstitution::Format1 { coverage, delta }
                        if coverage.contains(glyph) =>
                    {
                        let mapped = i32::from(glyph.0) + i32::from(delta);
                        if let Ok(mapped) = u16::try_from(mapped) {
                            return ttf_parser::GlyphId(mapped);
                        }
                    }
                    ttf_parser::gsub::SingleSubstitution::Format2 {
                        coverage,
                        substitutes,
                    } => {
                        if let Some(position) = coverage.get(glyph)
                            && let Some(mapped) = substitutes.get(position)
                        {
                            return mapped;
                        }
                    }
                    ttf_parser::gsub::SingleSubstitution::Format1 { .. } => {}
                }
            }
        }
    }
    glyph
}

#[expect(
    clippy::expect_used,
    clippy::cast_precision_loss,
    reason = "the bundled Figtree face and its Latin glyphs are part of the Client build"
)]
fn percent_advance(font_size: f32, text: &str) -> f32 {
    let face = ttf_parser::Face::parse(
        include_bytes!("../../../../assets/fonts/Figtree-Regular.ttf"),
        0,
    )
    .expect("bundled Figtree face");
    let units_per_em = f32::from(face.units_per_em());
    let units: u32 = text
        .chars()
        .map(|character| {
            let glyph = face.glyph_index(character).expect("Figtree glyph");
            let glyph = tabular_glyph(&face, glyph);
            u32::from(face.glyph_hor_advance(glyph).expect("Figtree advance"))
        })
        .sum();
    units as f32 * font_size / units_per_em
}

#[gpui::test]
async fn usage_table_keeps_100_percent_on_one_line(app: &mut TestAppContext) {
    let mut usage = usage_fixture();
    if let Some(snapshot) = usage.harnesses.get_mut(PRIMARY.as_str()) {
        for window in &mut snapshot.windows {
            if window.id == "5h" {
                window.used_percent = Some(100.0);
            }
        }
    }
    let (runtime, _client, shell, mut view) =
        open_lineups_with_usage(app, orb_fixture(), usage).await;
    let view = &mut view;
    let fill100 = usage_selector("fill", "5h", "100%");
    let fill41 = usage_selector("fill", "week", "41%");
    view.background_executor()
        .advance_clock(Duration::from_millis(700));
    view.update(|window, _| crate::ui::full_redraw(window));
    view.run_until_parked_with_frame();

    for rem in [16.0, 24.0] {
        view.update(|window, _| window.set_rem_size(px(rem)));
        shell.update(view, |_, cx| cx.notify());
        view.run_until_parked_with_frame();
        let scale = rem / 16.0;
        let required = percent_advance(13.0 * scale, "100%");
        for width in [1024.0, 1280.0, 1920.0] {
            view.simulate_resize(gpui::size(px(width), px(800.0)));
            view.update(|window, _| crate::ui::full_redraw(window));
            view.run_until_parked_with_frame();
            let value = wait_for(&runtime, view, fill100);
            let single_line = wait_for(&runtime, view, fill41);
            assert!(
                f32::from(value.size.width) >= required,
                "value column is {:?}, needs {required}px for 100% at {width}px and {rem}px rem",
                value.size.width
            );
            assert!(
                (value.size.height - single_line.size.height).abs() < px(0.5),
                "100% wrapped at {width}px and {rem}px rem: {value:?} vs {single_line:?}"
            );
        }
    }
}

#[gpui::test]
async fn usage_table_is_one_card_and_fills_from_zero_on_open(app: &mut TestAppContext) {
    let (runtime, _client, _shell, mut view) = open_lineups(app, orb_fixture()).await;
    let view = &mut view;
    let _ = wait_for(&runtime, view, "lineup-choice-one");
    let fill0 = usage_selector("fill", "5h", "0%");
    let fill86 = usage_selector("fill", "5h", "86%");
    let row_selector = usage_selector("table", "5h", "86%");
    let ticks0 = usage_selector("ticks", "5h", "0");
    let ticks21 = usage_selector("ticks", "5h", "21");
    let card = wait_for(&runtime, view, "usage-limits-card");
    let label = wait_for(&runtime, view, "usage-limits-label");
    assert!(label.bottom() <= card.top());
    let header = wait_for(&runtime, view, "usage-table-header");
    let row = wait_for(&runtime, view, row_selector);
    for item in [header, row] {
        assert!(item.left() >= card.left() && item.right() <= card.right());
        assert!(
            item.top() >= card.top() && item.bottom() <= card.bottom(),
            "item {item:?} card {card:?}"
        );
    }
    let _ = wait_for(&runtime, view, fill0);
    let _ = wait_for(&runtime, view, ticks0);
    assert!(view.drawn_bounds(fill86).is_none());

    view.background_executor()
        .advance_clock(Duration::from_millis(300));
    view.update(|window, _| crate::ui::full_redraw(window));
    view.run_until_parked_with_frame();
    assert!(view.drawn_bounds(fill0).is_none());
    assert!(view.drawn_bounds(fill86).is_none());

    view.background_executor()
        .advance_clock(Duration::from_millis(300));
    view.update(|window, _| crate::ui::full_redraw(window));
    view.run_until_parked_with_frame();
    let _ = wait_for(&runtime, view, fill86);
    let _ = wait_for(&runtime, view, ticks21);

    let nav = view.drawn_bounds("nav-agent-config").unwrap();
    view.simulate_click(nav.center(), Modifiers::default());
    view.run_until_parked_with_frame();
    let nav = view.drawn_bounds("nav-lineups").unwrap();
    view.simulate_click(nav.center(), Modifiers::default());
    let _ = wait_for(&runtime, view, "lineup-choice-one");
    let _ = wait_for(&runtime, view, fill0);
}

#[gpui::test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
async fn lineups_animations_jump_under_reduce_motion_without_idle_frames(app: &mut TestAppContext) {
    let (runtime, _client, shell, mut view) = open_lineups(app, orb_fixture()).await;
    let view = &mut view;
    view.update(|window, _| window.activate_window());
    view.run_until_parked_with_frame();
    let nav = view.drawn_bounds("nav-agent-config").unwrap();
    view.simulate_click(nav.center(), Modifiers::default());
    view.update(|_, cx| cx.set_reduce_motion(true));
    shell.update(view, |_, cx| cx.notify());
    view.run_until_parked_with_frame();
    let nav = view.drawn_bounds("nav-lineups").unwrap();
    view.simulate_click(nav.center(), Modifiers::default());
    let fill0 = usage_selector("fill", "5h", "0%");
    let fill86 = usage_selector("fill", "5h", "86%");
    let _ = wait_for(&runtime, view, "lineup-choice-one");
    let _ = wait_for(&runtime, view, fill86);
    assert!(view.drawn_bounds(fill0).is_none());
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        view.run_until_parked_with_frame();
        if !shell.read_with(view, |shell, _| shell.lineups.busy()) {
            break;
        }
        assert!(Instant::now() < deadline, "Lineups did not finish loading");
        runtime.block_on(tokio::task::yield_now());
    }

    let second = wait_for(&runtime, view, "lineup-choice-two");
    view.simulate_click(second.center(), Modifiers::default());
    let _ = wait_for(&runtime, view, "lineup-active-0-two");
    let second = wait_for(&runtime, view, "lineup-choice-two");
    let highlight = wait_for(&runtime, view, "lineup-switch-highlight");
    assert_eq!(highlight.left(), second.left());

    let drain_frame = |view: &mut VisualTestContext| {
        let count = view.update(gpui::Window::run_next_frame_callbacks);
        view.run_until_parked_with_frame();
        count
    };
    let _ = drain_frame(view);
    assert_eq!(
        drain_frame(view),
        0,
        "Reduce motion must not leave Lineups animations requesting frames"
    );
}

/// Lineups whose active Lineup is near a Usage limit and offers a switch to "two".
fn limited_fixtures() -> (LineupListResult, UsageGetResult) {
    let mut fixture = orb_fixture();
    if let Some(lineup) = fixture.lineups.first_mut() {
        lineup.fallback = Some("two".into());
    }
    let mut usage = usage_fixture();
    if let Some(snapshot) = usage.harnesses.get_mut(PRIMARY.as_str()) {
        snapshot.status = UsageStatus::Limited;
    }
    (fixture, usage)
}

/// Presses the mouse on `selector`, lets one frame of the orb render, then releases.
fn click_across_an_orb_frame(
    runtime: &Arc<tokio::runtime::Runtime>,
    view: &mut VisualTestContext,
    selector: &'static str,
) {
    view.update(|window, _| window.activate_window());
    view.run_until_parked_with_frame();
    let _ = wait_for(runtime, view, selector);
    view.background_executor()
        .advance_clock(Duration::from_millis(700));
    view.update(|window, _| crate::ui::full_redraw(window));
    view.run_until_parked_with_frame();
    let position = wait_for(runtime, view, selector).center();
    view.simulate_mouse_move(position, None, Modifiers::default());
    view.run_until_parked_with_frame();
    view.simulate_mouse_down(position, gpui::MouseButton::Left, Modifiers::default());
    view.run_until_parked_with_frame();
    assert!(
        view.update(gpui::Window::run_next_frame_callbacks) > 0,
        "the orb must be animating"
    );
    view.run_until_parked_with_frame();
    view.simulate_mouse_up(position, gpui::MouseButton::Left, Modifiers::default());
    view.run_until_parked_with_frame();
}

#[gpui::test]
async fn usage_suggestion_is_one_quiet_line_without_a_dismiss_button(app: &mut TestAppContext) {
    let (fixture, usage) = limited_fixtures();
    let (runtime, _client, shell, mut view) = open_lineups_with_usage(app, fixture, usage).await;
    let view = &mut view;
    let _ = wait_for(&runtime, view, "usage-suggestion");
    let _ = wait_for(&runtime, view, "usage-switch");
    assert!(view.drawn_bounds("usage-dismiss").is_none());
    assert!(view.drawn_bounds("usage-notice").is_none());
    assert!(shell.read_with(view, |shell, cx| shell.toast_view.read(cx).text().is_none()));
    assert!(shell.read_with(view, |shell, _| shell.usage.has_suggestion(&shell.lineups)));
}

#[gpui::test]
async fn usage_switch_reacts_across_an_orb_frame(app: &mut TestAppContext) {
    let (fixture, usage) = limited_fixtures();
    let (runtime, _client, _shell, mut view) = open_lineups_with_usage(app, fixture, usage).await;
    let view = &mut view;
    click_across_an_orb_frame(&runtime, view, "usage-switch");
    let _ = wait_for(&runtime, view, "lineup-active-0-two");
}
