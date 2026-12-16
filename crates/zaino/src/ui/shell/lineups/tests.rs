use std::time::{Duration, Instant};

use gpui::{Modifiers, TestAppContext};
use tokio::runtime::Builder;
use zaino_protocol::{LineupDto, LineupListResult};

use super::*;
use crate::assets::FontFamilies;
use crate::daemon_client::MockDaemonClient;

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
