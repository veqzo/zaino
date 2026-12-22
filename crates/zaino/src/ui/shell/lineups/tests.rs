use std::time::{Duration, Instant};

use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext, WindowVisibility, px};
use tokio::runtime::Builder;
use zaino_protocol::{HarnessKind, LineupAssignmentDto, LineupDto, LineupListResult};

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

fn wait_for(
    runtime: &Arc<tokio::runtime::Runtime>,
    view: &mut VisualTestContext,
    selector: &'static str,
) -> gpui::Bounds<gpui::Pixels> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        view.run_until_parked();
        if let Some(bounds) = view.debug_bounds(selector) {
            return bounds;
        }
        assert!(Instant::now() < deadline, "Missing {selector}");
        runtime.block_on(tokio::task::yield_now());
    }
}

#[expect(
    clippy::expect_used,
    reason = "a missing runtime, mock response or UI element fails the test"
)]
async fn open_lineups(
    app: &mut TestAppContext,
    fixture: LineupListResult,
) -> (
    Arc<tokio::runtime::Runtime>,
    Arc<MockDaemonClient>,
    Entity<ZainoShell>,
    &mut VisualTestContext,
) {
    let runtime = Arc::new(
        Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime"),
    );
    let client = Arc::new(MockDaemonClient::new());
    client.set_lineups(fixture, None);
    let init = client.initialize().await.expect("mock initialize");
    let (shell, view) = app.add_window_view(|_, cx| {
        let fonts = FontFamilies {
            ui: ".SystemUIFont".into(),
            mono: ".SystemUIFont".into(),
        };
        ZainoShell::new_with_client(runtime.clone(), fonts, client.clone(), init, cx)
    });
    let nav = view
        .debug_bounds("nav-lineups")
        .expect("Lineups navigation");
    view.simulate_click(nav.center(), Modifiers::default());
    wait_for(&runtime, view, "lineup-choice-one");
    (runtime, client, shell, view)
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
    let (runtime, _client, shell, view) = open_lineups(app, orb_fixture()).await;
    view.update(|window, _| window.activate_window());
    view.run_until_parked();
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
    let (runtime, _client, shell, view) = open_lineups(app, orb_fixture()).await;
    let role = wait_for(&runtime, view, "lineup-role-planner");
    view.simulate_click(role.center(), Modifiers::default());
    view.run_until_parked();
    assert_eq!(
        shell.read_with(view, |shell, _| shell.lineups.role.clone()),
        Some("planner".into())
    );
    let role = wait_for(&runtime, view, "lineup-role-planner");
    view.simulate_click(role.center(), Modifiers::default());
    view.run_until_parked();
    assert_eq!(
        shell.read_with(view, |shell, _| shell.lineups.role.clone()),
        None
    );
}

#[gpui::test]
async fn orb_stops_requesting_frames_when_hidden_and_for_reduce_motion(app: &mut TestAppContext) {
    let (runtime, _client, shell, view) = open_lineups(app, orb_fixture()).await;
    wait_for(&runtime, view, "lineup-orb");
    view.update(|window, _| window.activate_window());
    view.run_until_parked();
    assert!(view.update(|window, _| window.is_window_active()));

    let drain_frame = |view: &mut VisualTestContext| {
        let count = view.update(gpui::Window::simulate_next_frame);
        view.run_until_parked();
        count
    };
    assert!(
        drain_frame(view) > 0,
        "a visible orb requests animation frames"
    );

    view.simulate_visibility_change(WindowVisibility::Hidden);
    view.run_until_parked();
    let _ = drain_frame(view);
    assert_eq!(
        drain_frame(view),
        0,
        "a hidden window must not request frames"
    );

    view.simulate_visibility_change(WindowVisibility::Visible);
    view.run_until_parked();
    view.update(|_, cx| cx.set_reduce_motion(true));
    shell.update(view, |_, cx| cx.notify());
    view.run_until_parked();
    let _ = drain_frame(view);
    assert_eq!(
        drain_frame(view),
        0,
        "Reduce motion must not request frames"
    );

    view.update(|_, cx| cx.set_reduce_motion(false));
    shell.update(view, |_, cx| cx.notify());
    view.run_until_parked();
    let agent_config = view.debug_bounds("nav-agent-config");
    assert!(agent_config.is_some(), "Agent config navigation");
    if let Some(agent_config) = agent_config {
        view.simulate_click(agent_config.center(), Modifiers::default());
    }
    view.run_until_parked();
    let _ = drain_frame(view);
    assert_eq!(
        drain_frame(view),
        0,
        "a hidden Lineups page must not request frames"
    );
}

#[gpui::test]
async fn orb_scales_with_window_rem_size(app: &mut TestAppContext) {
    let (runtime, _client, shell, view) = open_lineups(app, orb_fixture()).await;
    let default = wait_for(&runtime, view, "lineup-orb");
    assert_eq!(default.size.width, px(310.0));
    assert_eq!(default.size.height, px(274.0));

    view.update(|window, _| window.set_rem_size(px(24.0)));
    shell.update(view, |_, cx| cx.notify());
    view.run_until_parked();
    let scaled = wait_for(&runtime, view, "lineup-orb");
    assert_eq!(scaled.size.width, px(465.0));
    assert_eq!(scaled.size.height, px(411.0));
}

#[expect(
    clippy::expect_used,
    reason = "a missing mock response or UI element fails the test"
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
    let (_, view) = app.add_window_view(|_, cx| {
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
    let nav = view
        .debug_bounds("nav-lineups")
        .expect("Lineups navigation");
    view.simulate_click(nav.center(), Modifiers::default());
    let deadline = Instant::now() + Duration::from_secs(5);
    let button = loop {
        view.run_until_parked();
        if let Some(bounds) = view.debug_bounds("lineup-choice-two") {
            break bounds;
        }
        assert!(Instant::now() < deadline, "Lineup switch did not render");
        runtime.block_on(tokio::task::yield_now());
    };
    assert!(view.debug_bounds("lineup-active-0-one").is_some());
    view.simulate_click(button.center(), Modifiers::default());
    let deadline = Instant::now() + Duration::from_secs(5);
    while view.debug_bounds(expected).is_none() {
        view.run_until_parked();
        assert!(Instant::now() < deadline, "Daemon result did not render");
        runtime.block_on(tokio::task::yield_now());
    }
    if let Some(other) = second {
        assert!(view.debug_bounds("lineup-active-0-two").is_some());
        assert!(view.debug_bounds("lineup-active-1-one").is_some());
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
