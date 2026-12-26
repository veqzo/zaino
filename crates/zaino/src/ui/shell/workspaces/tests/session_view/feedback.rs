//! Toasts, the usage notice, the offline bar and overlay scrollbars (#252).
use super::*;
use crate::daemon_client::DaemonClientError;
use crate::model::ConnectionState;

/// Settles motion without the Reduce motion setting.
fn settle(fixture: &mut Fixture) {
    fixture.advance(1000);
    fixture.advance(1000);
}

fn show_toast(fixture: &mut Fixture, text: &str) {
    let text = text.to_owned();
    fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        shell.show_toast(text, false, cx);
    });
}

#[gpui::test]
async fn toast_sits_in_the_corner_of_the_main_panel(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.freeze_motion();
    fixture.view.simulate_keystrokes(shortcut_b());
    fixture.wait("right-panel");
    show_toast(&mut fixture, "Saved");
    let main = fixture.wait("main-panel");
    let toast = fixture.wait("ui-toast");
    assert_eq!(main.right() - toast.right(), px(16.0 + 1.0));
    assert_eq!(main.bottom() - toast.bottom(), px(16.0 + 1.0));
}

#[gpui::test]
async fn toast_rises_and_jumps_under_reduce_motion(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.wait("main-panel");
    show_toast(&mut fixture, "Saved");
    let start = fixture.wait("ui-toast");
    settle(&mut fixture);
    let end = fixture.wait("ui-toast");
    assert_eq!(start.bottom() - end.bottom(), px(10.0));
    assert!(!fixture.requests_frames());

    fixture.advance(3000);
    fixture.freeze_motion();
    assert!(fixture.view.drawn_bounds("ui-toast").is_none());
    show_toast(&mut fixture, "Again");
    assert_eq!(fixture.wait("ui-toast").bottom(), end.bottom());
}

#[gpui::test]
async fn a_new_sync_toast_replaces_the_current_toast(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.wait("main-panel");
    fixture.freeze_motion();
    show_toast(&mut fixture, &"A long message. ".repeat(8));
    let long = fixture.wait("ui-toast");
    fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        shell.sync.record_failure(&DaemonClientError::Transport {
            detail: "no".to_owned(),
        });
        shell.schedule_toast_clear(cx);
    });
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.wait("ui-toast").size.width < long.size.width);
}

#[gpui::test]
async fn usage_notice_has_a_badge_and_collapses(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    show_usage_notice(&mut fixture);
    settle(&mut fixture);
    fixture.wait("usage-badge");
    assert_eq!(fixture.wait("usage-notice").size.height, px(40.0));

    fixture.click("usage-dismiss");
    fixture.advance(50);
    let mid = fixture.wait("usage-notice").size.height;
    assert!(mid > px(0.0) && mid < px(40.0), "{mid:?}");
    settle(&mut fixture);
    assert!(fixture.view.drawn_bounds("usage-notice").is_none());
    assert!(!fixture.requests_frames());
}

#[gpui::test]
async fn usage_notice_jumps_shut_under_reduce_motion(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    show_usage_notice(&mut fixture);
    fixture.freeze_motion();
    assert_eq!(fixture.wait("usage-notice").size.height, px(40.0));
    fixture.click("usage-dismiss");
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.drawn_bounds("usage-notice").is_none());
}

#[gpui::test]
async fn offline_bar_stays_inside_the_rounded_panel(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.wait("main-panel");
    fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        let rt = shell.tokio_rt.clone();
        let fonts = shell.fonts.clone();
        let peer = cx.new(|cx| {
            let page = cx.new(|cx| crate::ui::views::SettingsPage::new(rt.clone(), None, cx));
            ZainoShell::build(rt, fonts, page, cx)
        });
        shell.set_remotes(vec![("vps".into(), peer)], cx);
        *shell.connection = ConnectionState::Offline {
            reason: "gone".into(),
        };
        cx.notify();
    });
    let main = fixture.wait("main-panel");
    let first = fixture.wait("daemon-select-0");
    let reconnect = fixture.wait("daemon-reconnect-0");
    assert!(first.top() - main.top() >= px(12.0), "{first:?} {main:?}");
    assert!(
        main.right() - reconnect.right() >= px(14.0),
        "{reconnect:?} {main:?}"
    );
}

#[gpui::test]
async fn scrollbar_appears_only_for_long_content_and_follows_the_wheel(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.wait("main-panel");
    fixture.freeze_motion();
    fixture.click("nav-settings");
    fixture
        .view
        .simulate_resize(gpui::size(px(1280.0), px(3000.0)));
    fixture.view.run_until_parked_with_frame();
    fixture.wait("settings-panel");
    fixture.click("Daemons");
    fixture.click("settings-daemon-0");
    assert!(
        fixture
            .view
            .drawn_bounds("scrollbar-settings-scroll")
            .is_none()
    );

    fixture
        .view
        .simulate_resize(gpui::size(px(1024.0), px(300.0)));
    let top = fixture.wait("scrollbar-settings-scroll");
    let main = fixture.wait("main-panel");
    assert!(top.size.width <= px(4.0), "{top:?}");
    assert!(top.right() < main.right(), "{top:?} {main:?}");

    fixture.view.simulate_event(gpui::ScrollEvent {
        position: top.origin + gpui::point(px(-20.0), px(5.0)),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(-100.0))),
        ..Default::default()
    });
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.wait("scrollbar-settings-scroll").top() > top.top());
    assert!(!fixture.requests_frames());
}

#[gpui::test]
async fn settings_scrollbar_stays_clear_of_cards_at_each_supported_width(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.wait("main-panel");
    fixture.freeze_motion();
    fixture.click("nav-settings");
    fixture.wait("settings-panel");
    fixture.click("Daemons");
    fixture.click("settings-daemon-0");
    for (width, height) in [(1024.0, 700.0), (1280.0, 800.0), (1920.0, 1080.0)] {
        fixture
            .view
            .simulate_resize(gpui::size(px(width), px(height)));
        fixture.view.run_until_parked_with_frame();
        if fixture
            .view
            .drawn_bounds("scrollbar-settings-scroll")
            .is_none()
        {
            let content = fixture.wait("settings-content");
            assert!(content.bottom() <= fixture.wait("main-panel").bottom());
            continue;
        }
        let thumb = fixture.wait("scrollbar-settings-scroll");
        let card = fixture.wait("Daemon");
        let main = fixture.wait("main-panel");
        assert!(
            thumb.left() >= card.right(),
            "scrollbar covers the card at {width}x{height}: thumb {thumb:?}, card {card:?}"
        );
        assert!(
            thumb.right() <= main.right(),
            "scrollbar leaves the main panel at {width}x{height}: thumb {thumb:?}, main {main:?}"
        );
    }
}

#[gpui::test]
async fn scrollbar_covers_the_virtualized_timeline(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    for seq in 1..=200 {
        fixture.client.record_session_event(SessionEventEnvelope {
            session_id: fixture.session_id.clone(),
            seq,
            timestamp_ms: 0,
            event: SessionEventKind::PromptSubmitted {
                text: format!("Message {seq}"),
                prompt_id: None,
            },
        });
    }
    fixture.open_session();
    fixture.freeze_motion();
    let thumb = fixture.wait("scrollbar-session-timeline");
    let timeline = fixture.wait("session-timeline");
    assert!(thumb.bottom() <= timeline.bottom() && thumb.right() == timeline.right() - px(2.0));
}
