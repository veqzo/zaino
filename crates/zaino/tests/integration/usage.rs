#![expect(
    clippy::expect_used,
    reason = "a missing test runtime, mock response or UI element fails the test"
)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
use tokio::runtime::{Builder, Runtime};
use zaino_protocol::{
    HarnessKind, LineupAssignmentDto, LineupDto, LineupListResult, UsageGetResult, UsageSnapshot,
    UsageStatus, UsageWindowDto,
};

use zaino::assets::FontFamilies;
use zaino::daemon_client::{DaemonClient as _, MockDaemonClient};
use zaino::ui::ZainoShell;

const RESET: u64 = 1_893_553_445;

fn runtime() -> Arc<Runtime> {
    Arc::new(
        Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime"),
    )
}

/// Draws a pending frame first: a simulated window does not redraw by itself.
trait DrawnBounds {
    fn drawn_bounds(&mut self, selector: &'static str) -> Option<gpui::Bounds<gpui::Pixels>>;
}

impl DrawnBounds for VisualTestContext {
    fn drawn_bounds(&mut self, selector: &'static str) -> Option<gpui::Bounds<gpui::Pixels>> {
        self.run_until_parked_with_frame();
        self.debug_bounds(selector)
    }
}

fn fonts() -> FontFamilies {
    FontFamilies {
        ui: ".SystemUIFont".into(),
        mono: ".SystemUIFont".into(),
    }
}

async fn start_shell(
    app: &mut TestAppContext,
    rt: &Arc<Runtime>,
    client: &Arc<MockDaemonClient>,
) -> (Entity<ZainoShell>, VisualTestContext) {
    let mut init = client.initialize().await.expect("mock initialize");
    init.capabilities.usage = true;
    app.add_window_view(|_, cx| {
        ZainoShell::new_with_client(rt.clone(), fonts(), client.clone(), init, cx)
    })
}

async fn start(
    app: &mut TestAppContext,
    rt: &Arc<Runtime>,
    client: &Arc<MockDaemonClient>,
) -> VisualTestContext {
    start_shell(app, rt, client).await.1
}

#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
fn wait_for(
    view: &mut VisualTestContext,
    rt: &Runtime,
    description: &str,
    check: impl Fn(&mut VisualTestContext) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        view.run_until_parked_with_frame();
        if check(view) {
            return;
        }
        assert!(Instant::now() < deadline, "{description}");
        rt.block_on(tokio::task::yield_now());
    }
}

fn click(view: &mut VisualTestContext, selector: &'static str) {
    let bounds = view.drawn_bounds(selector).expect("usage element");
    view.simulate_click(bounds.center(), Modifiers::default());
    view.run_until_parked_with_frame();
}

fn fixture(harness: HarnessKind, five_hour: f64, week: f64, observed: u64) -> UsageGetResult {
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
        resets_at_epoch_seconds: Some(RESET),
    })
    .collect();
    UsageGetResult {
        harnesses: BTreeMap::from([(
            harness.as_str().into(),
            UsageSnapshot {
                status: UsageStatus::Available,
                manual_refresh: harness == HarnessKind::Agy,
                observed_at_epoch_ms: Some(observed * 1000),
                resets_at_epoch_seconds: None,
                windows,
                ..UsageSnapshot::default()
            },
        )]),
    }
}

fn multi_usage(entries: Vec<(HarnessKind, UsageSnapshot)>) -> UsageGetResult {
    UsageGetResult {
        harnesses: entries
            .into_iter()
            .map(|(harness, snapshot)| (harness.as_str().to_owned(), snapshot))
            .collect(),
    }
}

fn snapshot(status: UsageStatus, used: f64) -> UsageSnapshot {
    let mut usage = fixture(HarnessKind::Claude, used, 1.0, RESET - 100);
    let mut snapshot = usage.harnesses.remove("claude").expect("fake usage");
    snapshot.status = status;
    snapshot
}

fn lineup(id: &str, harness: HarnessKind) -> LineupDto {
    lineup_with_roles(id, &[("Default", harness)], None)
}

fn lineup_with_roles(id: &str, roles: &[(&str, HarnessKind)], fallback: Option<&str>) -> LineupDto {
    LineupDto {
        id: id.into(),
        name: id.into(),
        description: String::new(),
        fallback: fallback.map(str::to_owned),
        thresholds: BTreeMap::new(),
        roles: roles
            .iter()
            .map(|(role, harness)| {
                (
                    (*role).into(),
                    LineupAssignmentDto {
                        harness: (*harness).as_str().into(),
                        model: None,
                    },
                )
            })
            .collect(),
    }
}

fn switching_client() -> Arc<MockDaemonClient> {
    let client = Arc::new(MockDaemonClient::new());
    let mut day = lineup("day", HarnessKind::Claude);
    day.fallback = Some("alternate".into());
    day.thresholds = BTreeMap::from([(
        "claude".into(),
        BTreeMap::from([("five_hour".into(), 70), ("seven_day".into(), 90)]),
    )]);
    client.set_lineups(
        LineupListResult {
            active_id: Some(day.id.clone()),
            machine: None,
            lineups: vec![day, lineup("alternate", HarnessKind::Agy)],
        },
        None,
    );

    client
}

fn open_lineups(view: &mut VisualTestContext, rt: &Runtime) {
    click(view, "nav-lineups");
    wait_for(view, rt, "Lineups page did not open", |view| {
        view.drawn_bounds("lineup-page").is_some()
    });
}

fn assert_no_legacy_usage_chrome(view: &mut VisualTestContext) {
    for selector in [
        "usage-notice",
        "usage-badge",
        "usage-dismiss",
        "suggestion-switch",
        "suggestion-dismiss",
    ] {
        assert!(
            view.drawn_bounds(selector).is_none(),
            "{selector} must not show"
        );
    }
}

fn active_lineup(client: &MockDaemonClient, rt: &Runtime) -> Option<String> {
    rt.block_on(client.lineup_list())
        .expect("Lineups")
        .active_id
}

#[gpui::test]
async fn unknown_usage_appears_in_lineups_table_and_not_on_the_line(app: &mut TestAppContext) {
    let rt = runtime();
    let client = Arc::new(MockDaemonClient::new());
    let mut view = start(app, &rt, &client).await;
    let view = &mut view;
    wait_for(view, &rt, "usage line did not render", |view| {
        view.drawn_bounds("usage-line").is_some()
    });
    assert!(view.drawn_bounds("usage-entry-claude").is_none());
    open_lineups(view, &rt);
    wait_for(view, &rt, "unknown usage did not render", |view| {
        view.drawn_bounds("usage-table-claude-5h-unknown").is_some()
    });
    assert!(view.drawn_bounds("usage-entry-claude").is_none());
}

#[gpui::test]
async fn usage_reset_clears_expired_limit(app: &mut TestAppContext) {
    let rt = runtime();
    let client = Arc::new(MockDaemonClient::new());
    let mut entry = snapshot(UsageStatus::Limited, 100.0);
    entry.observed_at_epoch_ms = Some(1000);
    entry
        .windows
        .first_mut()
        .expect("five hour")
        .resets_at_epoch_seconds = Some(2);
    client.set_usage(multi_usage(vec![(HarnessKind::Claude, entry)]));
    let mut view = start(app, &rt, &client).await;
    open_lineups(&mut view, &rt);
    wait_for(&mut view, &rt, "weekly usage did not render", |view| {
        view.drawn_bounds("usage-table-claude-week-1%").is_some()
    });
    assert!(view.drawn_bounds("usage-limited-claude").is_none());
    assert!(view.drawn_bounds("usage-table-claude-5h-0%").is_some());
    assert!(view.drawn_bounds("usage-line-claude-5h-0%").is_some());
}

#[gpui::test]
async fn usage_line_shows_both_values_and_only_harnesses_with_data(app: &mut TestAppContext) {
    let rt = runtime();
    let client = Arc::new(MockDaemonClient::new());
    client.set_usage(multi_usage(vec![
        (
            HarnessKind::Claude,
            fixture(HarnessKind::Claude, 90.0, 40.0, RESET - 100)
                .harnesses
                .remove("claude")
                .expect("claude"),
        ),
        (HarnessKind::Agy, UsageSnapshot::default()),
    ]));
    let mut view = start(app, &rt, &client).await;
    let view = &mut view;
    wait_for(view, &rt, "usage line did not render", |view| {
        view.drawn_bounds("usage-entry-claude").is_some()
    });
    assert!(view.drawn_bounds("usage-line-claude-5h-90%").is_some());
    assert!(view.drawn_bounds("usage-line-claude-week-40%").is_some());
    let icon = view.drawn_bounds("usage-icon-claude").expect("grey icon");
    assert_eq!(icon.size.width, gpui::px(11.0));
    assert_eq!(icon.size.height, gpui::px(11.0));
    assert!(view.drawn_bounds("usage-entry-agy").is_none());
}

#[gpui::test]
async fn usage_popover_pins_harnesses_and_keeps_saved_empty_apart_from_no_choice(
    app: &mut TestAppContext,
) {
    let rt = runtime();
    let client = Arc::new(MockDaemonClient::new());
    client.set_usage(fixture(HarnessKind::Claude, 86.0, 41.0, RESET - 100));
    let mut view = start(app, &rt, &client).await;
    let view = &mut view;
    wait_for(view, &rt, "usage line did not render", |view| {
        view.drawn_bounds("usage-line-claude-5h-86%").is_some()
    });
    click(view, "usage-line");
    wait_for(view, &rt, "usage popover did not open", |view| {
        view.drawn_bounds("usage-popover").is_some()
    });
    for selector in [
        "claude",
        "agy",
        "codex",
        "opencode",
        "usage-pin-claude-checked",
        "usage-pin-agy-unchecked",
        "usage-popover-claude-5h-86%",
        "usage-popover-claude-week-41%",
        "usage-reset-claude-5h",
        "usage-reset-claude-week",
    ] {
        assert!(view.drawn_bounds(selector).is_some(), "{selector}");
    }
    assert!(
        view.drawn_bounds("usage-reset-agy-5h").is_none(),
        "a Harness without reset times must not show a line of dashes"
    );

    click(view, "agy");
    wait_for(view, &rt, "agy pin did not show", |view| {
        view.drawn_bounds("usage-line-agy-5h-–").is_some()
            && view.drawn_bounds("usage-line-agy-week-–").is_some()
    });
    assert!(view.drawn_bounds("usage-line-claude-5h-86%").is_some());
    assert!(view.drawn_bounds("usage-pin-agy-checked").is_some());

    click(view, "claude");
    wait_for(view, &rt, "claude pin did not clear", |view| {
        view.drawn_bounds("usage-entry-claude").is_none()
    });
    assert!(view.drawn_bounds("usage-entry-agy").is_some());

    click(view, "agy");
    wait_for(
        view,
        &rt,
        "empty pin choice did not clear the line",
        |view| view.drawn_bounds("usage-entry-agy").is_none(),
    );
    assert!(view.drawn_bounds("usage-pin-agy-unchecked").is_some());
    assert!(view.drawn_bounds("usage-pin-claude-unchecked").is_some());
    assert!(view.drawn_bounds("usage-line").is_some());

    click(view, "agy");
    wait_for(
        view,
        &rt,
        "pinned harness without data did not return",
        |view| view.drawn_bounds("usage-line-agy-5h-–").is_some(),
    );
}

#[gpui::test]
async fn usage_popover_works_with_keyboard_and_closes_with_escape(app: &mut TestAppContext) {
    let rt = runtime();
    let client = Arc::new(MockDaemonClient::new());
    client.set_usage(fixture(HarnessKind::Claude, 86.0, 41.0, RESET - 100));
    let mut view = start(app, &rt, &client).await;
    let view = &mut view;
    wait_for(view, &rt, "usage line did not render", |view| {
        view.drawn_bounds("usage-line").is_some()
    });
    click(view, "usage-line");
    wait_for(view, &rt, "usage popover did not open", |view| {
        view.drawn_bounds("usage-popover").is_some()
    });
    view.simulate_keystrokes("down");
    view.simulate_keystrokes("enter");
    wait_for(view, &rt, "keyboard did not pin agy", |view| {
        view.drawn_bounds("usage-pin-agy-checked").is_some()
    });
    view.simulate_keystrokes("escape");
    wait_for(view, &rt, "escape did not close the popover", |view| {
        view.drawn_bounds("usage-popover").is_none()
    });
    assert!(view.drawn_bounds("usage-line-agy-5h-–").is_some());
    view.simulate_keystrokes("enter");
    wait_for(view, &rt, "enter did not reopen the focused line", |view| {
        view.drawn_bounds("usage-popover").is_some()
    });
    view.simulate_keystrokes("escape");
    view.run_until_parked_with_frame();
}

#[gpui::test]
async fn usage_line_wraps_more_than_two_harnesses_at_100_and_150_percent(app: &mut TestAppContext) {
    let rt = runtime();
    let client = Arc::new(MockDaemonClient::new());
    let all = HarnessKind::ALL.map(|harness| {
        (
            harness,
            fixture(harness, 20.0, 30.0, RESET - 100)
                .harnesses
                .remove(harness.as_str())
                .expect("fake usage"),
        )
    });
    client.set_usage(multi_usage(all.into()));
    let (shell, mut view) = start_shell(app, &rt, &client).await;
    let view = &mut view;
    wait_for(view, &rt, "usage line did not render", |view| {
        view.drawn_bounds("usage-entry-opencode").is_some()
    });
    for rem in [16.0, 24.0] {
        view.update(|window, _| window.set_rem_size(gpui::px(rem)));
        shell.update(view, |_, cx| cx.notify());
        view.run_until_parked_with_frame();
        let claude = view.drawn_bounds("usage-entry-claude").expect("claude");
        let agy = view.drawn_bounds("usage-entry-agy").expect("agy");
        let codex = view.drawn_bounds("usage-entry-codex").expect("codex");
        let opencode = view.drawn_bounds("usage-entry-opencode").expect("opencode");
        assert_eq!(claude.top(), agy.top(), "two Harnesses on the first line");
        assert_eq!(
            codex.top(),
            opencode.top(),
            "two Harnesses on the second line"
        );
        assert!(
            codex.top() >= claude.bottom(),
            "more than two Harnesses wrap: {claude:?} {codex:?}"
        );
    }
}

#[gpui::test]
async fn lineups_manual_refresh_displays_agy_windows(app: &mut TestAppContext) {
    let rt = runtime();
    let client = Arc::new(MockDaemonClient::new());
    client.set_usage(UsageGetResult {
        harnesses: BTreeMap::from([(
            "agy".into(),
            UsageSnapshot {
                manual_refresh: true,
                ..UsageSnapshot::default()
            },
        )]),
    });
    let mut refreshed = fixture(HarnessKind::Agy, 18.0, 5.0, RESET - 100);
    let windows = &mut refreshed.harnesses.get_mut("agy").expect("agy").windows;
    let mut other_group = Vec::new();
    for (window, period) in windows.iter_mut().zip(["5h", "Week"]) {
        window.label = format!("Gemini Models · {period} used");
        other_group.push(UsageWindowDto {
            id: format!("other-{}", window.id),
            label: format!("Claude and GPT models · {period} used"),
            used_percent: Some(0.0),
            ..window.clone()
        });
    }
    windows.extend(other_group);
    windows.push(UsageWindowDto {
        id: "carbon".into(),
        label: "All Models · Carbon (High) used".into(),
        duration_seconds: None,
        used_percent: Some(75.0),
        resets_at_epoch_seconds: None,
    });
    client.set_usage_after_refresh(refreshed);
    let mut view = start(app, &rt, &client).await;
    let view = &mut view;
    open_lineups(view, &rt);
    assert!(view.drawn_bounds("usage-table-agy-5h-unknown").is_some());
    assert!(view.drawn_bounds("usage-table-agy-week-unknown").is_some());
    wait_for(
        view,
        &rt,
        "the manual Usage refresh did not render",
        |view| view.drawn_bounds("usage-refresh-agy").is_some(),
    );
    click(view, "usage-refresh-agy");
    wait_for(
        view,
        &rt,
        "agy refresh did not display the snapshot",
        |view| {
            view.drawn_bounds("usage-table-agy-5h-18%").is_some()
                && view.drawn_bounds("usage-table-agy-week-5%").is_some()
        },
    );
    for selector in [
        "usage-unclassified-All Models · Carbon (High) used-75%",
        "usage-label-Gemini Models · 5h used-18%",
        "usage-label-Gemini Models · Week used-5%",
        "usage-label-Claude and GPT models · 5h used-0%",
        "usage-label-Claude and GPT models · Week used-0%",
    ] {
        assert!(view.drawn_bounds(selector).is_some(), "{selector}");
    }
    assert!(view.drawn_bounds("usage-line-agy-5h-18%").is_some());
    assert!(view.drawn_bounds("usage-line-agy-week-5%").is_some());
}

#[gpui::test]
async fn threshold_suggestion_appears_at_the_configured_threshold(app: &mut TestAppContext) {
    let rt = runtime();
    let client = switching_client();
    client.set_usage(fixture(HarnessKind::Claude, 69.0, 1.0, RESET - 100));
    let mut view = start(app, &rt, &client).await;
    let view = &mut view;
    open_lineups(view, &rt);
    wait_for(view, &rt, "usage did not load", |view| {
        view.drawn_bounds("usage-line-claude-5h-69%").is_some()
    });
    assert!(view.drawn_bounds("usage-suggestion").is_none());
    client.set_usage(fixture(HarnessKind::Claude, 70.0, 1.0, RESET - 99));
    wait_for(view, &rt, "threshold suggestion did not appear", |view| {
        view.drawn_bounds("usage-switch").is_some()
    });
    assert_no_legacy_usage_chrome(view);
    assert_eq!(active_lineup(&client, &rt).as_deref(), Some("day"));
}

async fn assert_no_suggestion_without_confirmed_alternative(
    app: &mut TestAppContext,
    lineups: LineupListResult,
    usage: UsageGetResult,
    active: &'static str,
) {
    let rt = runtime();
    let client = Arc::new(MockDaemonClient::new());
    client.set_lineups(lineups, None);
    client.set_usage(usage);
    let mut view = start(app, &rt, &client).await;
    let view = &mut view;
    open_lineups(view, &rt);
    wait_for(view, &rt, "usage line did not load", |view| {
        view.drawn_bounds("usage-line-claude-5h-75%").is_some()
            || view.drawn_bounds("usage-line-claude-5h-85%").is_some()
    });
    assert!(view.drawn_bounds("usage-suggestion").is_none());
    assert!(view.drawn_bounds("usage-switch").is_none());
    assert_no_legacy_usage_chrome(view);
    assert_eq!(active_lineup(&client, &rt).as_deref(), Some(active));
}

#[gpui::test]
async fn fallback_with_same_limited_harness_keeps_no_suggestion(app: &mut TestAppContext) {
    let mut day = lineup("day", HarnessKind::Claude);
    day.fallback = Some("alternate".into());
    day.thresholds =
        BTreeMap::from([("claude".into(), BTreeMap::from([("five_hour".into(), 70)]))]);
    let mut alternate = lineup("alternate", HarnessKind::Claude);
    alternate.thresholds =
        BTreeMap::from([("claude".into(), BTreeMap::from([("five_hour".into(), 95)]))]);
    assert_no_suggestion_without_confirmed_alternative(
        app,
        LineupListResult {
            active_id: Some("day".into()),
            machine: None,
            lineups: vec![day, alternate],
        },
        multi_usage(vec![(
            HarnessKind::Claude,
            snapshot(UsageStatus::Available, 75.0),
        )]),
        "day",
    )
    .await;
}

#[gpui::test]
async fn fallback_on_a_limited_harness_keeps_no_suggestion(app: &mut TestAppContext) {
    let mut day = lineup("day", HarnessKind::Claude);
    day.fallback = Some("alternate".into());
    let alternate = lineup("alternate", HarnessKind::Agy);
    assert_no_suggestion_without_confirmed_alternative(
        app,
        LineupListResult {
            active_id: Some("day".into()),
            machine: None,
            lineups: vec![day, alternate],
        },
        multi_usage(vec![
            (HarnessKind::Claude, snapshot(UsageStatus::Limited, 75.0)),
            (HarnessKind::Agy, snapshot(UsageStatus::Limited, 75.0)),
        ]),
        "day",
    )
    .await;
}

#[gpui::test]
async fn fallback_above_its_threshold_keeps_no_suggestion(app: &mut TestAppContext) {
    let mut day = lineup("day", HarnessKind::Claude);
    day.fallback = Some("alternate".into());
    let mut alternate = lineup("alternate", HarnessKind::Agy);
    alternate.thresholds =
        BTreeMap::from([("agy".into(), BTreeMap::from([("five_hour".into(), 80)]))]);
    assert_no_suggestion_without_confirmed_alternative(
        app,
        LineupListResult {
            active_id: Some("day".into()),
            machine: None,
            lineups: vec![day, alternate],
        },
        multi_usage(vec![
            (HarnessKind::Claude, snapshot(UsageStatus::Limited, 75.0)),
            (HarnessKind::Agy, snapshot(UsageStatus::Available, 85.0)),
        ]),
        "day",
    )
    .await;
}

#[gpui::test]
async fn fallback_without_each_active_role_keeps_no_suggestion(app: &mut TestAppContext) {
    let day = lineup_with_roles(
        "day",
        &[
            ("Default", HarnessKind::Claude),
            ("Reviewer", HarnessKind::Claude),
        ],
        Some("alternate"),
    );
    let alternate = lineup("alternate", HarnessKind::Agy);
    assert_no_suggestion_without_confirmed_alternative(
        app,
        LineupListResult {
            active_id: Some("day".into()),
            machine: None,
            lineups: vec![day, alternate],
        },
        multi_usage(vec![(
            HarnessKind::Claude,
            snapshot(UsageStatus::Limited, 75.0),
        )]),
        "day",
    )
    .await;
}

#[gpui::test]
async fn fallback_with_unknown_status_still_offers_switch(app: &mut TestAppContext) {
    let rt = runtime();
    let client = Arc::new(MockDaemonClient::new());
    let day = lineup_with_roles(
        "day",
        &[("Default", HarnessKind::Claude)],
        Some("alternate"),
    );
    let alternate = lineup("alternate", HarnessKind::Agy);
    client.set_lineups(
        LineupListResult {
            active_id: Some("day".into()),
            machine: None,
            lineups: vec![day, alternate],
        },
        None,
    );
    let mut unknown = snapshot(UsageStatus::Unknown, 100.0);
    unknown.default_thresholds = BTreeMap::from([("five_hour".into(), 80)]);
    client.set_usage(multi_usage(vec![
        (HarnessKind::Claude, snapshot(UsageStatus::Limited, 75.0)),
        (HarnessKind::Agy, unknown),
    ]));
    let mut view = start(app, &rt, &client).await;
    let view = &mut view;
    open_lineups(view, &rt);
    wait_for(view, &rt, "suggestion did not offer the switch", |view| {
        view.drawn_bounds("usage-switch").is_some()
    });
    click(view, "usage-switch");
    wait_for(view, &rt, "suggestion did not close after switch", |view| {
        view.drawn_bounds("usage-suggestion").is_none()
    });
    assert_eq!(active_lineup(&client, &rt).as_deref(), Some("alternate"));
}

#[gpui::test]
async fn return_offer_follows_the_same_takeover_rule(app: &mut TestAppContext) {
    let rt = runtime();
    let client = Arc::new(MockDaemonClient::new());
    let day = lineup_with_roles(
        "day",
        &[("Default", HarnessKind::Claude)],
        Some("alternate"),
    );
    let alternate = lineup_with_roles(
        "alternate",
        &[
            ("Default", HarnessKind::Agy),
            ("Reviewer", HarnessKind::Agy),
        ],
        None,
    );
    client.set_lineups(
        LineupListResult {
            active_id: Some("day".into()),
            machine: None,
            lineups: vec![day, alternate],
        },
        None,
    );
    let mut usage = fixture(HarnessKind::Claude, 75.0, 1.0, RESET - 100);
    let claude = usage.harnesses.get_mut("claude").expect("fake usage");
    claude.status = UsageStatus::Limited;
    claude.windows.clear();
    claude.resets_at_epoch_seconds = Some(RESET);
    client.set_usage(usage);
    let mut view = start(app, &rt, &client).await;
    let view = &mut view;
    open_lineups(view, &rt);
    wait_for(view, &rt, "suggestion did not offer the switch", |view| {
        view.drawn_bounds("usage-switch").is_some()
    });
    click(view, "usage-switch");
    wait_for(view, &rt, "suggestion did not close after switch", |view| {
        view.drawn_bounds("usage-suggestion").is_none()
    });
    assert_eq!(active_lineup(&client, &rt).as_deref(), Some("alternate"));
    let mut reset = fixture(HarnessKind::Claude, 0.0, 1.0, RESET);
    if let Some(claude) = reset.harnesses.get_mut("claude") {
        claude.resets_at_epoch_seconds = Some(RESET);
    }
    client.set_usage(reset);
    wait_for(view, &rt, "reset usage did not render", |view| {
        view.drawn_bounds("usage-line-claude-5h-0%").is_some()
    });
    assert!(view.drawn_bounds("usage-suggestion").is_none());
}

#[gpui::test]
async fn usage_suggestion_switches_only_on_confirmation_and_offers_switch_back(
    app: &mut TestAppContext,
) {
    let rt = runtime();
    let client = switching_client();
    client.set_usage(fixture(HarnessKind::Claude, 75.0, 1.0, RESET - 100));
    let mut view = start(app, &rt, &client).await;
    let view = &mut view;
    open_lineups(view, &rt);
    wait_for(view, &rt, "threshold suggestion did not appear", |view| {
        view.drawn_bounds("usage-switch").is_some()
    });
    assert_eq!(active_lineup(&client, &rt).as_deref(), Some("day"));
    click(view, "usage-switch");
    wait_for(view, &rt, "suggestion did not close after switch", |view| {
        view.drawn_bounds("usage-suggestion").is_none()
    });
    assert_eq!(active_lineup(&client, &rt).as_deref(), Some("alternate"));
    client.set_usage(fixture(HarnessKind::Claude, 0.0, 1.0, RESET + 100));
    wait_for(view, &rt, "switch-back offer did not appear", |view| {
        view.drawn_bounds("usage-suggestion-Claude Code Usage has reset.")
            .is_some()
    });
    click(view, "usage-switch");
    wait_for(view, &rt, "switch-back offer did not close", |view| {
        view.drawn_bounds("usage-suggestion").is_none()
    });
    assert_eq!(active_lineup(&client, &rt).as_deref(), Some("day"));
}

#[gpui::test]
async fn agy_limit_suggests_and_waits_for_confirmation(app: &mut TestAppContext) {
    let rt = runtime();
    let client = Arc::new(MockDaemonClient::new());
    let mut day = lineup("day", HarnessKind::Agy);
    day.fallback = Some("alternate".into());
    client.set_lineups(
        LineupListResult {
            active_id: Some(day.id.clone()),
            machine: None,
            lineups: vec![day, lineup("alternate", HarnessKind::Claude)],
        },
        None,
    );
    let limited = |reset| {
        let mut usage = fixture(HarnessKind::Agy, 1.0, 1.0, reset - 100);
        let snapshot = usage.harnesses.get_mut("agy").expect("fake usage");
        snapshot.status = UsageStatus::Limited;
        snapshot.windows.clear();
        snapshot.resets_at_epoch_seconds = Some(reset);
        usage
    };
    client.set_usage(limited(RESET));
    let mut view = start(app, &rt, &client).await;
    let view = &mut view;
    open_lineups(view, &rt);
    wait_for(view, &rt, "missing limit suggestion", |view| {
        view.drawn_bounds("usage-switch").is_some()
    });
    assert_no_legacy_usage_chrome(view);
    assert_eq!(active_lineup(&client, &rt).as_deref(), Some("day"));
    click(view, "usage-switch");
    wait_for(view, &rt, "suggestion did not close after switch", |view| {
        view.drawn_bounds("usage-suggestion").is_none()
    });
    assert_eq!(active_lineup(&client, &rt).as_deref(), Some("alternate"));
}

#[gpui::test]
async fn limit_suggestion_offers_return_only_after_reset(app: &mut TestAppContext) {
    let rt = runtime();
    let client = switching_client();
    let mut usage = fixture(HarnessKind::Claude, 1.0, 1.0, RESET - 100);
    let snapshot = usage.harnesses.get_mut("claude").expect("fake usage");
    snapshot.status = UsageStatus::Limited;
    snapshot.windows.clear();
    snapshot.resets_at_epoch_seconds = Some(RESET);
    client.set_usage(usage);
    let mut view = start(app, &rt, &client).await;
    let view = &mut view;
    open_lineups(view, &rt);
    wait_for(view, &rt, "missing limit suggestion", |view| {
        view.drawn_bounds("usage-switch").is_some()
    });
    click(view, "usage-switch");
    wait_for(view, &rt, "suggestion did not close after switch", |view| {
        view.drawn_bounds("usage-suggestion").is_none()
    });
    client.set_usage(fixture(HarnessKind::Claude, 2.0, 1.0, RESET - 1));
    wait_for(view, &rt, "missing pre-reset reading", |view| {
        view.drawn_bounds("usage-line-claude-5h-2%").is_some()
    });
    assert!(view.drawn_bounds("usage-suggestion").is_none());
    client.set_usage(fixture(HarnessKind::Claude, 0.0, 1.0, RESET));
    wait_for(view, &rt, "missing return suggestion", |view| {
        view.drawn_bounds("usage-switch").is_some()
    });
    assert_eq!(active_lineup(&client, &rt).as_deref(), Some("alternate"));
    click(view, "usage-switch");
    wait_for(view, &rt, "return suggestion did not close", |view| {
        view.drawn_bounds("usage-suggestion").is_none()
    });
    assert_eq!(active_lineup(&client, &rt).as_deref(), Some("day"));
}

#[gpui::test]
async fn lineups_shows_refresh_after_sign_in_on_refusal(app: &mut TestAppContext) {
    let rt = runtime();
    let client = Arc::new(MockDaemonClient::new());
    let mut usage = fixture(HarnessKind::Codex, 30.0, 40.0, RESET - 100);
    let entry = usage.harnesses.get_mut("codex").expect("codex");
    entry.manual_refresh = true;
    entry.stale = true;
    entry.refresh_after_sign_in = true;
    client.set_usage(usage.clone());
    let mut view = start(app, &rt, &client).await;
    open_lineups(&mut view, &rt);
    let selector = "usage-refresh-after-sign-in-codex";
    wait_for(&mut view, &rt, "missing sign-in guidance", |view| {
        view.drawn_bounds(selector).is_some()
    });
    usage
        .harnesses
        .get_mut("codex")
        .expect("codex")
        .refresh_after_sign_in = false;
    client.set_usage(usage);
    client.emit_notification(zaino::daemon_client::DaemonNotification::UsageChanged);
    wait_for(
        &mut view,
        &rt,
        "ordinary stale data should not ask for sign-in",
        |view| view.drawn_bounds(selector).is_none(),
    );
}

#[gpui::test]
async fn lineups_usage_table_shows_account_under_harness_name(app: &mut TestAppContext) {
    let rt = runtime();
    let client = Arc::new(MockDaemonClient::new());
    let mut usage = fixture(HarnessKind::Claude, 90.0, 40.0, RESET - 100);
    if let Some(claude) = usage.harnesses.get_mut("claude") {
        claude.account = Some("synthetic@example.com".into());
    }
    usage.harnesses.insert(
        "agy".into(),
        UsageSnapshot {
            status: UsageStatus::Available,
            manual_refresh: true,
            account: Some("agy-synthetic@example.com".into()),
            ..UsageSnapshot::default()
        },
    );
    client.set_usage(usage.clone());
    let mut view = start(app, &rt, &client).await;
    let view = &mut view;
    wait_for(view, &rt, "the 5-hour Usage did not render", |view| {
        view.drawn_bounds("usage-line-claude-5h-90%").is_some()
    });
    open_lineups(view, &rt);
    wait_for(
        view,
        &rt,
        "the account did not render under Claude",
        |view| {
            view.drawn_bounds("usage-table-claude-account-synthetic@example.com")
                .is_some()
                && view.drawn_bounds("usage-table-agy-account").is_some()
        },
    );
    if let Some(agy) = usage.harnesses.get_mut("agy") {
        agy.account = None;
    }
    client.set_usage(usage);
    client.emit_notification(zaino::daemon_client::DaemonNotification::UsageChanged);
    wait_for(
        view,
        &rt,
        "the agy account did not clear when absent",
        |view| view.drawn_bounds("usage-table-agy-account").is_none(),
    );
}

async fn check_suggestion_on_page(app: &mut TestAppContext, page: &str) {
    let rt = runtime();
    let client = Arc::new(MockDaemonClient::new());
    let mut day = lineup("day", HarnessKind::Claude);
    day.fallback = Some("alternate".into());
    day.thresholds = BTreeMap::from([(
        "claude".into(),
        BTreeMap::from([("five_hour".into(), 70), ("seven_day".into(), 90)]),
    )]);
    client.set_lineups(
        LineupListResult {
            active_id: Some(day.id.clone()),
            machine: None,
            lineups: vec![day, lineup("alternate", HarnessKind::Agy)],
        },
        None,
    );
    client.set_usage(fixture(HarnessKind::Claude, 75.0, 1.0, RESET - 100));
    let workspace = rt
        .block_on(client.workspace_add(zaino_protocol::WorkspaceAddParams {
            path: "/work/project".into(),
            confirmed_common_dir: None,
        }))
        .expect("workspace")
        .workspace;
    let workspace_id = workspace.id;
    let session = rt
        .block_on(client.session_create(zaino_protocol::SessionCreateParams {
            workspace_id: workspace_id.clone(),
            title: Some("Review changes".into()),
            harness: HarnessKind::Claude.as_str().to_owned(),
            role: None,
            model: None,
        }))
        .expect("session")
        .session;
    let mut view = start(app, &rt, &client).await;
    let view = &mut view;
    match page {
        "Session" => {
            let selector: &'static str = format!("session-{}", session.id).leak();
            wait_for(view, &rt, "session row did not render", |view| {
                view.drawn_bounds(selector).is_some()
            });
            let row = view.drawn_bounds(selector).expect("session row");
            view.simulate_click(row.center(), Modifiers::default());
            wait_for(view, &rt, "session page did not open", |view| {
                view.drawn_bounds("session-composer").is_some()
            });
        }
        "New session" => {
            let selector: &'static str = format!("workspace-{workspace_id}").leak();
            wait_for(view, &rt, "workspace row did not render", |view| {
                view.drawn_bounds(selector).is_some()
            });
            click(view, "new-session-tab");
            wait_for(view, &rt, "New session page did not open", |view| {
                view.drawn_bounds("new-session-column").is_some()
            });
        }
        "Lineups" => {
            click(view, "nav-lineups");
            wait_for(view, &rt, "Lineups page did not open", |view| {
                view.drawn_bounds("lineup-page").is_some()
            });
        }
        "Agent config" => {
            click(view, "nav-agent-config");
            wait_for(view, &rt, "Agent config page did not open", |view| {
                view.drawn_bounds("agent-config-files").is_some()
            });
        }
        "Effective" => {
            click(view, "nav-agent-config");
            click(view, "agent-config-effective");
            wait_for(view, &rt, "Effective page did not open", |view| {
                view.drawn_bounds("effective-controls").is_some()
            });
        }
        "Skill packages" => {
            click(view, "nav-skill-packages");
            wait_for(view, &rt, "Skill packages page did not open", |view| {
                view.drawn_bounds("packages-empty").is_some()
            });
        }
        "Settings" => {
            click(view, "nav-settings");
            wait_for(view, &rt, "Settings page did not open", |view| {
                view.drawn_bounds("settings-panel").is_some()
            });
        }
        _ => unreachable!("unknown page"),
    }
    wait_for(view, &rt, "usage line did not render", |view| {
        view.drawn_bounds("usage-line-claude-5h-75%").is_some()
    });
    assert_no_legacy_usage_chrome(view);
    let shows_suggestion = matches!(page, "New session" | "Lineups");
    assert_eq!(
        view.drawn_bounds("usage-suggestion").is_some(),
        shows_suggestion,
        "{page}: suggestion visibility"
    );
    assert_eq!(
        view.drawn_bounds("usage-switch").is_some(),
        shows_suggestion,
        "{page}: Switch visibility"
    );
    if shows_suggestion {
        click(view, "usage-switch");
        wait_for(view, &rt, &format!("{page}: switch did not run"), |view| {
            view.drawn_bounds("usage-suggestion").is_none()
        });
        assert_eq!(
            active_lineup(&client, &rt).as_deref(),
            Some("alternate"),
            "{page}: Switch did not change the lineup"
        );
    }
}

#[gpui::test]
async fn suggestion_shows_once_only_on_new_session_and_lineups(app: &mut TestAppContext) {
    for page in [
        "Session",
        "New session",
        "Lineups",
        "Agent config",
        "Effective",
        "Skill packages",
        "Settings",
    ] {
        check_suggestion_on_page(app, page).await;
    }
}
