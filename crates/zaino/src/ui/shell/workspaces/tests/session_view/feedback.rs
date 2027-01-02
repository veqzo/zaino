//! Toasts, the offline bar and overlay scrollbars (#252).
use super::*;
use crate::daemon_client::{DaemonClientError, DaemonNotification};
use crate::model::ConnectionState;
use crate::model::settings::UiScale;

#[gpui::test]
async fn reports_window_focus(app: &mut TestAppContext) {
    let mut f = Fixture::with_title(app, false, "Focus").await.unwrap();
    f.view.update(|window, _| window.activate_window());
    f.wait_until("active window", |f| {
        f.client.focus_reports().last() == Some(&true)
    });
    f.view.deactivate_window();
    f.wait_until("inactive window", |f| {
        f.client.focus_reports().ends_with(&[true, false])
    });
    f.view.update(|window, _| window.activate_window());
    f.wait_until("reactivated window", |f| {
        f.client.focus_reports().ends_with(&[true, false, true])
    });
}
#[gpui::test]
async fn archived_session_ignores_late_attention(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    f.open_session();
    open_session_context_menu(&mut f);
    f.click("context-menu-archive");
    f.wait("workspace-no-tabs");
    let messages = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    f.root_shell.update(&mut f.view, |shell, _| {
        let captured = messages.clone();
        shell.notices.sink = Box::new(move |message| captured.borrow_mut().push(message));
    });
    for id in [f.session_id.as_str(), "new-session"] {
        f.client.emit_notification(DaemonNotification::Attention(
            zaino_protocol::SessionAttention {
                session_id: id.into(),
                kind: zaino_protocol::AttentionKind::NeedsYou,
                seq: 10,
                schedule_request: None,
            },
        ));
    }
    f.advance(10);
    f.advance(500);
    assert_eq!(*messages.borrow(), ["Session needs you"]);
}

#[gpui::test]
async fn a_schedule_request_attention_adds_no_second_notification(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    let messages = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    f.root_shell.update(&mut f.view, |shell, _| {
        let captured = messages.clone();
        shell.notices.sink = Box::new(move |message| captured.borrow_mut().push(message));
    });
    f.client.emit_notification(DaemonNotification::Attention(
        zaino_protocol::SessionAttention {
            session_id: "asking-session".into(),
            kind: zaino_protocol::AttentionKind::NeedsYou,
            seq: 10,
            schedule_request: Some("10".into()),
        },
    ));
    f.advance(10);
    f.advance(500);
    assert!(messages.borrow().is_empty());
}

#[gpui::test]
async fn attention_delivery(app: &mut TestAppContext) {
    use zaino_protocol::{
        AttentionKind::{Completed, Error, NeedsYou},
        SessionAttention,
    };
    let title = format!("<A>\n&\t$(x){}", "界".repeat(90));
    let mut f = Fixture::with_title(app, false, &title).await.unwrap();
    let messages = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    f.root_shell.update(&mut f.view, |shell, _| {
        let captured = messages.clone();
        shell.notices.sink = Box::new(move |message: String| captured.borrow_mut().push(message));
    });
    f.open_session();
    f.view.update(|window, _| window.activate_window());
    f.wait("session-composer");
    let notice = |id: &str, kind, seq| {
        DaemonNotification::Attention(SessionAttention {
            session_id: id.to_owned(),
            kind,
            seq,
            schedule_request: None,
        })
    };
    let current = notice(&f.session_id, NeedsYou, 1);
    f.client.emit_notification(current.clone());
    f.advance(10);
    f.advance(500);
    assert!(messages.borrow().is_empty());
    let other = "<b>synthetic-secret</b>";
    for (seq, kind) in [(1, Completed), (2, Completed), (3, Error)] {
        f.client.emit_notification(notice(other, kind, seq));
    }
    f.advance(10);
    f.advance(500);
    assert_eq!(*messages.borrow(), ["Session completed", "Session failed"]);
    f.click("nav-settings");
    f.client.emit_notification(current);
    f.advance(10);
    f.advance(500);
    assert_eq!(
        *messages.borrow(),
        [
            "Session completed",
            "Session failed",
            &format!("Session needs you — <A>&$(x){}", "界".repeat(72))
        ]
    );
}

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
        peer.update(cx, |peer, _| {
            *peer.connection = ConnectionState::Offline {
                reason: "gone".into(),
                retry_pending: false,
            };
        });
        shell.set_remotes(vec![("vps".into(), peer)], cx);
        *shell.connection = ConnectionState::Offline {
            reason: "gone".into(),
            retry_pending: false,
        };
        cx.notify();
    });
    let main = fixture.wait("main-panel");
    let first = fixture.wait("daemon-select-0");
    let reconnect = fixture.wait("daemon-reconnect-1");
    assert!(first.top() - main.top() >= px(12.0), "{first:?} {main:?}");
    assert!(
        main.right() - reconnect.right() >= px(14.0),
        "{reconnect:?} {main:?}"
    );
}

#[gpui::test]
async fn settings_restart_confirmation(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    f.client
        .set_session_state(&f.session_id, SessionStateKind::NeedsYou);
    f.advance(3000);
    f.open_session();
    f.wait("session-composer");
    f.permission(1);
    f.freeze_motion();
    f.click("nav-settings");
    f.wait("session-island-pill");
    f.click("Daemons");
    f.click("settings-daemon-0");
    f.click("settings-restart");
    f.runtime.block_on(tokio::task::yield_now());
    assert_eq!(f.client.restart_count(), 0);
    f.wait("restart-confirm");
    f.view.simulate_keystrokes("escape");
    f.view.run_until_parked_with_frame();
    assert!(f.view.drawn_bounds("restart-confirm").is_none());
    f.click("settings-restart");
    f.wait("restart-confirm");
    f.view.simulate_keystrokes("tab");
    f.view.run_until_parked_with_frame();
    f.view.simulate_keystrokes("enter");
    f.view.run_until_parked_with_frame();
    f.runtime.block_on(tokio::task::yield_now());
    assert_eq!(f.client.restart_count(), 1);
}

#[gpui::test]
async fn settings_dialog_keeps_the_tab_key_inside(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    f.click("nav-settings");
    f.click("Daemons");
    f.click("settings-add-daemon");
    f.wait("add-daemon-cancel");
    let mut stops = Vec::new();
    for key in ["tab"; 6].into_iter().chain(["shift-tab"; 6]) {
        f.view.simulate_keystrokes(key);
        f.view.run_until_parked_with_frame();
        let page = f
            .root_shell
            .read_with(&f.view, |shell, _| shell.root_focus.clone());
        let focused = f.view.update(|window, cx| {
            assert!(!page.contains_focused(window, cx), "{key} left the dialog");
            window.focused(cx).unwrap()
        });
        if !stops.contains(&focused) {
            stops.push(focused);
        }
    }
    assert_eq!(stops.len(), 3, "destination, name and Cancel");
}

#[gpui::test]
async fn settings_island_clearance(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    f.open_session();
    f.wait("session-composer");
    f.permission(1);
    f.freeze_motion();
    f.click("nav-settings");
    f.wait("session-island-pill");
    f.click("Daemons");
    f.click("settings-daemon-0");
    f.view.simulate_resize(gpui::size(px(1024.), px(500.)));
    let top = f.wait("scrollbar-settings-scroll");
    f.view.simulate_event(gpui::ScrollEvent {
        position: top.origin + gpui::point(px(-20.), px(5.)),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-5000.))),
        ..Default::default()
    });
    let last = f.wait("Install RTK");
    let pill = f.wait("session-island-pill");
    assert!(last.bottom() <= pill.top(), "{last:?} {pill:?}");
}

#[gpui::test]
async fn settings_save_bar_stays_at_the_bottom_under_the_island(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    f.open_session();
    f.wait("session-composer");
    f.freeze_motion();
    f.click("nav-settings");
    f.root_shell.update(&mut f.view, |shell, cx| {
        shell.settings_page.update(
            cx,
            crate::ui::views::settings::SettingsPage::toggle_reduce_motion,
        );
    });
    f.view.simulate_resize(gpui::size(px(1024.), px(400.)));
    let without_pill = f.wait("settings-save-bar");
    f.permission(1);
    let pill = f.wait("session-island-pill");
    f.view.run_until_parked_with_frame();
    let bar = f.wait("settings-save-bar");
    let content = f.wait("scrollbar-settings-scroll");
    assert_eq!(bar, without_pill);
    assert!(pill.bottom() < bar.top(), "{pill:?} {bar:?}");
    assert!(content.bottom() <= pill.top(), "{content:?} {pill:?}");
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
async fn timeline_scrollbar_stays_in_the_right_gutter(app: &mut TestAppContext) {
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
    let column = fixture.wait("session-column");
    assert!(thumb.bottom() <= timeline.bottom());
    assert!(
        thumb.left() >= timeline.right(),
        "scrollbar covers the timeline: thumb {thumb:?}, timeline {timeline:?}"
    );
    assert!(
        thumb.right() <= column.right(),
        "scrollbar leaves the column: thumb {thumb:?}, column {column:?}"
    );
}

#[gpui::test]
async fn offline_session_keeps_composer_at_bottom_with_one_reconnect_line(
    app: &mut TestAppContext,
) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture
        .client
        .emit_notification(DaemonNotification::ConnectionClosed {
            reason: "connection closed".into(),
        });
    let notice = fixture.wait("session-offline-notice");
    let reason = fixture.wait("session-offline-reason");
    let composer = fixture.wait("session-composer-box");
    let main = fixture.wait("main-panel");
    assert!(fixture.view.drawn_bounds("session-meta").is_none());
    assert_eq!(reason.left(), composer.left());
    assert!(notice.bottom() <= composer.top());
    assert!(composer.bottom() <= main.bottom());
    assert!(
        main.bottom() - composer.bottom() <= px(30.0),
        "composer left the bottom of the page: {composer:?} in {main:?}"
    );
    assert!(fixture.view.drawn_bounds("offline-bar").is_none());
    assert!(fixture.view.drawn_bounds("offline-retry-btn").is_none());
    assert!(fixture.view.drawn_bounds("Daemon offline").is_none());
    assert!(fixture.wait("offline-reconnect-btn").size.width > px(0.0));
    assert!(fixture.view.drawn_bounds("session-cancel").is_none());
    assert!(fixture.view.drawn_bounds("session-send").is_none());
    assert!(fixture.view.drawn_bounds("session-progress-pill").is_none());
}

#[gpui::test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
async fn offline_composer_is_disabled_and_editable_after_reconnect(app: &mut TestAppContext) {
    use crate::daemon_client::DaemonClient as _;

    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    let draft_focus = fixture
        .root_shell
        .read_with(&fixture.view, |shell, _| {
            shell
                .workspace_shell
                .sessions
                .draft_focus(&fixture.session_id)
        })
        .expect("draft focus");
    fixture.click("session-composer");
    fixture.view.simulate_input("keep this");
    fixture.wait_until("draft", |f| {
        f.root_shell.read_with(&f.view, |shell, _| {
            shell.workspace_shell.sessions.draft_text(&f.session_id) == Some("keep this")
        })
    });
    fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        *shell.connection = ConnectionState::Offline {
            reason: "connection closed".into(),
            retry_pending: false,
        };
        cx.notify();
    });
    fixture.wait("session-composer-disabled");
    assert_ne!(
        fixture.view.update(|window, cx| window.focused(cx)),
        Some(draft_focus),
        "the disabled composer must not show a text cursor"
    );
    fixture.click("session-composer");
    fixture.view.simulate_input(" typed");
    fixture.view.simulate_keystrokes("enter");
    fixture.view.platform().write_clipboard(
        gpui::ClipboardKind::Standard,
        gpui::ClipboardItem::new_string("pasted".into()),
    );
    let paste = if cfg!(target_os = "macos") {
        "cmd-v"
    } else {
        "ctrl-v"
    };
    fixture.view.simulate_keystrokes(paste);
    fixture.view.run_until_parked_with_frame();
    fixture.root_shell.read_with(&fixture.view, |shell, _| {
        assert_eq!(
            shell
                .workspace_shell
                .sessions
                .draft_text(&fixture.session_id),
            Some("keep this"),
            "typing, paste and Enter must not change the disabled draft"
        );
    });
    let history = fixture
        .client
        .session_subscribe(zaino_protocol::SessionSubscribeParams {
            session_id: fixture.session_id.clone(),
            after_seq: None,
        })
        .await
        .unwrap();
    assert!(
        history
            .events
            .iter()
            .all(|event| !matches!(event.event, SessionEventKind::PromptSubmitted { .. })),
        "Enter sent the disabled draft"
    );

    let init = fixture.client.initialize().await.unwrap();
    let client = fixture.client.clone();
    fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        shell.attach_daemon(client, init, None, cx);
    });
    fixture.wait_until("connected", |f| {
        f.root_shell
            .read_with(&f.view, |shell, _| shell.connection.is_connected())
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        fixture.view.run_until_parked_with_frame();
        if fixture
            .view
            .drawn_bounds("session-composer-disabled")
            .is_none()
            && fixture.view.drawn_bounds("session-composer").is_some()
        {
            break;
        }
        assert!(Instant::now() < deadline, "online composer did not appear");
        fixture
            .runtime
            .block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
    }
    fixture.root_shell.read_with(&fixture.view, |shell, _| {
        assert_eq!(
            shell
                .workspace_shell
                .sessions
                .draft_text(&fixture.session_id),
            Some("keep this")
        );
    });
    fixture.click("session-composer");
    fixture.view.simulate_input(" more");
    fixture.wait_until("editable draft", |f| {
        f.root_shell.read_with(&f.view, |shell, _| {
            shell.workspace_shell.sessions.draft_text(&f.session_id) == Some("keep this more")
        })
    });
}

#[gpui::test]
async fn offline_reconnect_label_is_centered_at_each_scale(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture
        .client
        .emit_notification(DaemonNotification::ConnectionClosed {
            reason: "connection closed".into(),
        });
    fixture.wait("offline-reconnect-btn");
    for scale in [UiScale::Normal, UiScale::Largest] {
        fixture.root_shell.update(&mut fixture.view, |shell, cx| {
            shell
                .settings_page
                .update(cx, |page, cx| page.set_ui_scale(scale, cx));
            cx.notify();
        });
        fixture.advance(100);
        let button = fixture.wait("offline-reconnect-btn");
        let label = fixture.wait("offline-reconnect-label");
        let above = label.top() - button.top();
        let below = button.bottom() - label.bottom();
        assert!(
            (above - below).abs() <= px(1.0),
            "Reconnect label is not centered at {}%: above {above:?}, below {below:?}",
            scale as u8
        );
    }
}

fn emit_permission(fixture: &Fixture, seq: u64, request_id: &str, command: String) {
    fixture.emit(
        seq,
        SessionEventKind::PermissionRequested {
            request_id: request_id.into(),
            tool_call_id: None,
            title: command,
            policy_files: Vec::new(),
            options: vec![
                zaino_protocol::PermissionOptionDto {
                    option_id: "allow-opt".into(),
                    name: "Allow once".into(),
                    kind: "allow_once".into(),
                },
                zaino_protocol::PermissionOptionDto {
                    option_id: "deny-opt".into(),
                    name: "Deny".into(),
                    kind: "reject_once".into(),
                },
            ],
        },
    );
}

#[gpui::test]
async fn long_permission_command_blocks_allow_until_scrolled_to_end(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();

    let long_cmd = (1..=40)
        .map(|i| format!("echo line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    emit_permission(&fixture, 1, "req-long", long_cmd);
    fixture.wait("session-permission-card-1");
    fixture.wait("session-permission-scroll-hint-1");

    // Clicking Allow or pressing Enter on Allow before scrolling to the end sends nothing.
    fixture.click("session-allow-1");
    fixture.view.simulate_keystrokes("enter");
    fixture.view.run_until_parked_with_frame();
    assert!(
        fixture.client.session_permission_calls().is_empty(),
        "Allow must not send before the end of a long command was read"
    );

    // Focus the command box and press End to scroll to the bottom.
    fixture.click("session-permission-command-1");
    fixture.view.simulate_keystrokes("end");
    fixture.view.run_until_parked_with_frame();
    fixture.advance(500);

    // Now clicking Allow sends the decision.
    fixture.click("session-allow-1");
    fixture.wait_until("permission decision sent", |f| {
        !f.client.session_permission_calls().is_empty()
    });
    assert_eq!(
        fixture.client.session_permission_calls()[0].request_id,
        "req-long"
    );
}

#[gpui::test]
async fn short_permission_command_allows_immediately_and_next_long_locks_again(
    app: &mut TestAppContext,
) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();

    emit_permission(&fixture, 1, "req-short", "cargo test".into());
    let long_cmd = (1..=40)
        .map(|i| format!("echo line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    emit_permission(&fixture, 2, "req-next-long", long_cmd);

    fixture.wait("session-permission-card-1");
    assert!(
        fixture
            .view
            .drawn_bounds("session-permission-scroll-hint-1")
            .is_none()
    );
    fixture.advance(500);
    fixture.click("session-allow-1");
    fixture.wait_until("short permission answered", |f| {
        f.client.session_permission_calls().len() == 1
    });
    assert_eq!(
        fixture.client.session_permission_calls()[0].request_id,
        "req-short"
    );

    // Second request in the queue starts locked again.
    fixture.wait("session-permission-card-2");
    fixture.wait("session-permission-scroll-hint-2");
    fixture.click("session-allow-2");
    fixture.view.run_until_parked_with_frame();
    assert_eq!(
        fixture.client.session_permission_calls().len(),
        1,
        "Second request in queue must start locked until read"
    );
}

#[gpui::test]
async fn session_island_sits_above_settings_save_bar_and_resets_after_discard(
    app: &mut TestAppContext,
) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();

    emit_permission(&fixture, 1, "req-island", "cargo test".into());
    fixture.wait("session-permission-card-1");

    // Navigate to Settings so the Session island shows for the background session.
    fixture.click("nav-settings");
    let initial_island = fixture.wait("session-island");
    let initial_gap = f32::from(
        fixture
            .view
            .update(|window, _| window.viewport_size().height)
            - initial_island.bottom(),
    );
    fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        shell.settings_page.update(
            cx,
            crate::ui::views::settings::SettingsPage::toggle_reduce_motion,
        );
    });
    for (w, h, scale) in [
        (1280.0, 800.0, UiScale::Normal),
        (1024.0, 700.0, UiScale::Normal),
        (1280.0, 800.0, UiScale::Large),
    ] {
        fixture.root_shell.update(&mut fixture.view, |shell, cx| {
            shell
                .settings_page
                .update(cx, |page, cx| page.set_ui_scale(scale, cx));
        });
        fixture.view.simulate_resize(gpui::size(px(w), px(h)));
        let expected_gap = 12.0 * f32::from(scale as u8) / 100.0;
        let mut save_bar = fixture.wait("settings-save-bar");
        let mut island = fixture.wait("session-island-pill");
        for _ in 0..12 {
            fixture.view.run_until_parked_with_frame();
            if let (Some(bar), Some(isl)) = (
                fixture.view.drawn_bounds("settings-save-bar"),
                fixture.view.drawn_bounds("session-island-pill"),
            ) {
                save_bar = bar;
                island = isl;
                let gap = f32::from(save_bar.top() - island.bottom());
                if (gap - expected_gap).abs() <= 1.0 {
                    break;
                }
            }
        }
        let gap = f32::from(save_bar.top() - island.bottom());
        assert!(
            (gap - expected_gap).abs() <= 1.0,
            "collapsed island gap must be {expected_gap}px (±1px) at {w}x{h} {scale:?}, got {gap}px (island {island:?}, save_bar {save_bar:?})"
        );
        fixture.click("session-island");
        fixture.wait("session-island-expanded");
        let mut expanded = fixture.wait("session-island-pill");
        for _ in 0..12 {
            fixture.view.run_until_parked_with_frame();
            if let (Some(bar), Some(isl)) = (
                fixture.view.drawn_bounds("settings-save-bar"),
                fixture.view.drawn_bounds("session-island-pill"),
            ) {
                save_bar = bar;
                expanded = isl;
                let expanded_gap = f32::from(save_bar.top() - expanded.bottom());
                if (expanded_gap - expected_gap).abs() <= 1.0 {
                    break;
                }
            }
        }
        let expanded_gap = f32::from(save_bar.top() - expanded.bottom());
        assert!(
            (expanded_gap - expected_gap).abs() <= 1.0,
            "expanded island gap must be {expected_gap}px (±1px) at {w}x{h} {scale:?}, got {expanded_gap}px (expanded {expanded:?}, save_bar {save_bar:?})"
        );
        // Collapse again before next resize.
        fixture.click("session-island");
        fixture.view.run_until_parked_with_frame();
    }
    fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        shell
            .settings_page
            .update(cx, |page, cx| page.set_ui_scale(UiScale::Normal, cx));
    });
    fixture
        .view
        .simulate_resize(gpui::size(px(1280.0), px(800.0)));
    fixture.view.run_until_parked_with_frame();
    fixture.click("settings-discard");
    let mut gap = f32::MAX;
    for _ in 0..8 {
        fixture.view.run_until_parked_with_frame();
        let viewport_h = fixture
            .view
            .update(|window, _| window.viewport_size().height);
        if let Some(island) = fixture.view.drawn_bounds("session-island") {
            gap = f32::from(viewport_h - island.bottom());
            if (gap - initial_gap).abs() <= 1.0 {
                break;
            }
        }
    }
    assert!(
        (gap - initial_gap).abs() <= 1.0,
        "expected island to return to initial gap {initial_gap}px after Discard, got {gap}"
    );
}

#[gpui::test]
async fn permission_card_allow_waits_500ms_after_open_and_after_request_changes(
    app: &mut TestAppContext,
) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();

    emit_permission(&fixture, 1, "req-a", "cargo test".into());
    emit_permission(&fixture, 2, "req-b", "cargo check".into());
    fixture.wait("session-permission-card-1");
    fixture.view.run_until_parked_with_frame();

    // Immediately after showing, Allow is ignored for mouse and keyboard.
    fixture.click("session-allow-1");
    fixture.view.simulate_keystrokes("enter");
    fixture.view.run_until_parked_with_frame();
    assert!(
        fixture.client.session_permission_calls().is_empty(),
        "Allow must stay inactive during the initial 500 ms guard"
    );

    // Still inactive just before 500 ms.
    fixture.advance(499);
    fixture.click("session-allow-1");
    fixture.view.run_until_parked_with_frame();
    assert!(
        fixture.client.session_permission_calls().is_empty(),
        "Allow must stay inactive at 499 ms"
    );

    // Active once 500 ms elapse; another client resolving req-a shows req-b locked again.
    fixture.advance(1);
    fixture.emit(
        3,
        SessionEventKind::PermissionResolved {
            request_id: "req-a".into(),
            decision: zaino_protocol::PermissionDecision::Allow,
        },
    );
    fixture.wait("session-permission-card-2");
    fixture.click("session-allow-2");
    fixture.view.simulate_keystrokes("enter");
    fixture.view.run_until_parked_with_frame();
    assert!(
        fixture.client.session_permission_calls().is_empty(),
        "Next request after another client answered must start locked for 500 ms"
    );

    // Deny stays active immediately during the 500 ms guard.
    fixture.click("session-deny-2");
    fixture.wait_until("deny decision sent during guard", |f| {
        f.client.session_permission_calls().len() == 1
    });
    assert_eq!(
        fixture.client.session_permission_calls()[0].request_id,
        "req-b"
    );
    assert_eq!(
        fixture.client.session_permission_calls()[0].decision,
        zaino_protocol::PermissionDecision::Deny
    );
}

#[gpui::test]
async fn island_allow_waits_500ms_after_expand_and_after_request_changes(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();

    emit_permission(&fixture, 1, "req-i1", "cargo test".into());
    emit_permission(&fixture, 2, "req-i2", "cargo check".into());
    fixture.wait("session-permission-card-1");

    fixture.click("nav-settings");
    fixture.wait("session-island");
    fixture.click("session-island");
    fixture.wait("session-island-allow");

    // Immediately after expanding, Allow is inactive; Deny stays active.
    assert!(!fixture.requests_frames());
    fixture.click("session-island-allow");
    fixture.view.simulate_keystrokes("enter");
    fixture.view.run_until_parked_with_frame();
    assert!(
        fixture.client.session_permission_calls().is_empty(),
        "Island Allow must stay inactive during the 500 ms guard"
    );

    // Advance 500 ms and Allow sends req-i1.
    fixture.advance(500);
    fixture.click("session-island-allow");
    fixture.wait_until("island allow sent", |f| {
        f.client.session_permission_calls().len() == 1
    });
    assert_eq!(
        fixture.client.session_permission_calls()[0].request_id,
        "req-i1"
    );

    // Expand req-i2 in the island: it starts locked again.
    fixture.wait("session-island");
    fixture.click("session-island");
    fixture.wait("session-island-allow");
    fixture.click("session-island-allow");
    fixture.view.run_until_parked_with_frame();
    assert_eq!(
        fixture.client.session_permission_calls().len(),
        1,
        "Next island request must start locked for 500 ms"
    );

    // Deny works immediately during the guard.
    fixture.click("session-island-deny");
    fixture.wait_until("island deny sent", |f| {
        f.client.session_permission_calls().len() == 2
    });
    assert_eq!(
        fixture.client.session_permission_calls()[1].request_id,
        "req-i2"
    );
    assert_eq!(
        fixture.client.session_permission_calls()[1].decision,
        zaino_protocol::PermissionDecision::Deny
    );
}

#[gpui::test]
async fn permission_errors_are_cleared_on_resolve_expire_and_archive(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    let session_id = fixture.session_id.clone();

    emit_permission(&fixture, 1, "req-resolved", "cargo test".into());
    fixture.wait("session-allow-1");
    fixture.client.fail_next_permission("temporary error");
    fixture.advance(500);
    fixture.click("session-allow-1");
    fixture.wait("session-permission-error-1");
    assert!(fixture.root_shell.read_with(&fixture.view, |shell, _| {
        shell
            .workspace_shell
            .sessions
            .has_permission_error(&session_id, "req-resolved")
    }));

    fixture.emit(
        2,
        SessionEventKind::PermissionResolved {
            request_id: "req-resolved".into(),
            decision: zaino_protocol::PermissionDecision::Allow,
        },
    );
    fixture.wait("session-permission-answered-1");
    assert!(!fixture.root_shell.read_with(&fixture.view, |shell, _| {
        shell
            .workspace_shell
            .sessions
            .has_permission_error(&session_id, "req-resolved")
    }));

    emit_permission(&fixture, 3, "req-expired", "cargo check".into());
    fixture.wait("session-allow-3");
    fixture.client.fail_next_permission("temporary error");
    fixture.advance(500);
    fixture.click("session-allow-3");
    fixture.wait("session-permission-error-3");
    fixture.emit(
        4,
        SessionEventKind::TurnCompleted {
            stop_reason: "cancelled".into(),
        },
    );
    fixture.wait("session-permission-expired-3");
    assert!(!fixture.root_shell.read_with(&fixture.view, |shell, _| {
        shell
            .workspace_shell
            .sessions
            .has_permission_error(&session_id, "req-expired")
    }));

    emit_permission(&fixture, 5, "req-archived", "cargo clippy".into());
    fixture.wait("session-allow-5");
    fixture.client.fail_next_permission("temporary error");
    fixture.advance(500);
    fixture.click("session-allow-5");
    fixture.wait("session-permission-error-5");
    fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        shell.archive_session(&session_id, cx);
    });
    fixture.wait_until("session archived error cleared", |f| {
        !f.root_shell.read_with(&f.view, |shell, _| {
            shell
                .workspace_shell
                .sessions
                .has_permission_error(&session_id, "req-archived")
        })
    });
}

#[gpui::test]
async fn archive_active_requires_confirmation(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    f.client
        .set_session_state(&f.session_id, SessionStateKind::Running);
    f.advance(3000);
    f.open_session();
    open_session_context_menu(&mut f);
    f.click("context-menu-archive");
    f.wait("archive-confirm");
    f.view.simulate_keystrokes("escape");
    f.advance(10);
    f.wait("session-composer");
    open_session_context_menu(&mut f);
    f.click("context-menu-archive");
    f.click("archive-confirm");
    f.wait("workspace-no-tabs");
}

#[gpui::test]
async fn attention_after_inactivity(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    f.open_session();
    f.view.update(|window, _| window.activate_window());
    f.wait("session-composer");
    let messages = capture_attention(&mut f);
    f.advance(180_001);
    emit_attention(&f, &f.session_id);
    f.advance(10);
    f.advance(1000);
    assert_eq!(messages.borrow().len(), 1);
}

fn capture_attention(f: &mut Fixture) -> std::rc::Rc<std::cell::RefCell<Vec<String>>> {
    let messages = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    f.root_shell.update(&mut f.view, |shell, _| {
        let captured = messages.clone();
        shell.notices.sink = Box::new(move |message| captured.borrow_mut().push(message));
    });
    messages
}

fn emit_attention(f: &Fixture, id: &str) {
    f.client.emit_notification(DaemonNotification::Attention(
        zaino_protocol::SessionAttention {
            session_id: id.into(),
            kind: zaino_protocol::AttentionKind::NeedsYou,
            seq: 10,
            schedule_request: None,
        },
    ));
}

#[gpui::test]
async fn attention_burst(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    let messages = capture_attention(&mut f);
    for id in ["one", "two", "three"] {
        emit_attention(&f, id);
    }
    f.advance(10);
    f.advance(1000);
    assert_eq!(*messages.borrow(), ["3 Sessions need attention"]);
}
