use crate::ui::test_frames::DrawnBounds as _;
use gpui::Platform as _;
use gpui::TestBackgroundExecutorExt as _;
use std::time::{Duration, Instant};

use gpui::{AppContext as _, TestAppContext};
use tempfile::TempDir;

use super::workspaces::{confirmation_explanation, delete_explanation};
use super::*;
use crate::model::settings::CLIENT_SETTINGS_FILE;
use crate::test_support;

#[gpui::test]
fn relay_settings_manage_clients(app: &mut TestAppContext) {
    manage_relay_clients(app, false);
}

#[gpui::test]
fn relay_settings_refresh_after_unconfirmed_revoke(app: &mut TestAppContext) {
    manage_relay_clients(app, true);
}

fn manage_relay_clients(app: &mut TestAppContext, lose_confirmation: bool) {
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap(),
    );
    let (_, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::in_memory(rt.clone(), cx);
        let mut client = crate::daemon_client::MockDaemonClient::new();
        client.lose_revoke_confirmation = lose_confirmation;
        page.client = Some(Arc::new(client));
        page.section = Section::Daemon(0);
        page
    });
    view.run_until_parked_with_frame();
    for action in ["relay-list", "relay-revoke-0", "relay-pair", "relay-copy"] {
        let bounds = view.drawn_bounds(action).expect(action);
        view.simulate_click(bounds.center(), gpui::Modifiers::default());
        rt.block_on(tokio::task::yield_now());
        view.run_until_parked_with_frame();
        if action == "relay-revoke-0" {
            if lose_confirmation {
                rt.block_on(tokio::task::yield_now());
                view.run_until_parked_with_frame();
            }
            assert!(view.drawn_bounds("relay-revoke-0").is_none());
        }
    }
    assert!(view.drawn_bounds("relay-qr").is_some());
    assert_eq!(
        view.platform()
            .read_clipboard(gpui::ClipboardKind::Standard)
            .and_then(|item| item.text())
            .as_deref(),
        Some("zaino://synthetic-invitation")
    );
}

#[gpui::test]
fn settings_sections_group_controls(app: &mut TestAppContext) {
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap(),
    );
    let (_, mut view) = app.add_window_view(|_, cx| SettingsPage::in_memory(rt, cx));
    view.run_until_parked_with_frame();
    assert!(view.drawn_bounds("ui-scale-100").is_some());
    assert!(view.drawn_bounds("settings-machine").is_none());
    for (row, field) in [
        ("Workspaces", "settings-add-workspace"),
        ("Approvals", "settings-approvals"),
        ("Daemons", "settings-daemon-0"),
        ("settings-daemon-0", "settings-machine"),
    ] {
        let bounds = view.drawn_bounds(row).unwrap();
        view.simulate_click(bounds.center(), gpui::Modifiers::default());
        view.run_until_parked_with_frame();
        assert!(view.drawn_bounds(field).is_some(), "{field}");
        assert!(view.drawn_bounds("ui-scale-100").is_none());
    }
}

#[gpui::test]
fn clean_settings_hide_save(app: &mut TestAppContext) {
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap(),
    );
    let (_, mut view) = app.add_window_view(|_, cx| SettingsPage::in_memory(rt, cx));
    view.run_until_parked_with_frame();
    assert!(view.drawn_bounds("settings-save").is_none());
}

fn approval_poll_counts(app: &mut TestAppContext, hide: bool) -> (usize, usize) {
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap(),
    );
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::new(rt.clone(), None, cx);
        page.section = Section::Approvals;
        page
    });
    let view = &mut view;
    page.update(view, |page, cx| {
        page.client = Some(Arc::new(crate::daemon_client::MockDaemonClient::new()));
        cx.notify();
    });
    view.run_until_parked_with_frame();
    view.background_executor()
        .advance_clock(Duration::from_secs(5));
    view.run_until_parked_with_frame();
    page.update(view, |page, cx| {
        assert_eq!(page.approval_refresh.requests, 0, "closed review");
        page.scripts = Some(Vec::new());
        cx.notify();
    });
    view.run_until_parked_with_frame();
    if hide {
        view.update(|window, cx| {
            window.replace_root(cx, |_, _| gpui::Empty);
        });
        view.run_until_parked_with_frame();
    }
    let before = page.read_with(view, |page, _| page.approval_refresh.renders);
    for _ in 0..3 {
        view.background_executor()
            .advance_clock(Duration::from_secs(5));
        view.run_until_parked_with_frame();
        rt.block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
        view.run_until_parked_with_frame();
    }
    page.read_with(view, |page, _| {
        assert!(!page.approval_refresh.busy);
        (
            page.approval_refresh.requests,
            page.approval_refresh.renders - before,
        )
    })
}

#[gpui::test]
fn unchanged_approval_polls_do_not_render(app: &mut TestAppContext) {
    assert_eq!(approval_poll_counts(app, false), (3, 0));
}

#[gpui::test]
fn hidden_settings_stop_approval_polls(app: &mut TestAppContext) {
    assert_eq!(approval_poll_counts(app, true), (0, 0));
}

#[gpui::test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
fn local_motion_change_preserves_remote_editor(app: &mut TestAppContext) {
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap(),
    );
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join(CLIENT_SETTINGS_FILE);
    let local = app.update(|cx| cx.new(|cx| SettingsPage::new(rt.clone(), Some(path.clone()), cx)));
    let wait = |app: &mut TestAppContext, ready: &dyn Fn(&mut TestAppContext) -> bool| {
        let deadline = test_support::deadline();
        while !ready(app) {
            assert!(Instant::now() < deadline);
            rt.block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
            app.run_until_parked_with_frame();
        }
    };
    wait(app, &|app| {
        app.update(|cx| local.read(cx).client_settings_writable)
    });
    let remote = app.update(|cx| {
        cx.new(|cx| SettingsPage::for_remote(&local, DaemonId(Some("remote".into())), cx))
    });
    wait(app, &|app| {
        app.update(|cx| remote.read(cx).client_settings_writable)
    });
    app.update(|cx| {
        remote.update(cx, |page, cx| {
            page.model.set_editor_preset(EditorPreset::Zed);
            page.save_general(cx);
        });
    });
    wait(app, &|_| {
        ClientSettings::load_from_path(&path).is_ok_and(|s| s.editor_preset == EditorPreset::Zed)
    });
    app.update(|cx| {
        local.update(cx, |page, cx| {
            page.toggle_reduce_motion(cx);
            page.save_general(cx);
        });
    });
    assert!(app.update(|cx| remote.read(cx).reduce_motion()));
    wait(app, &|_| {
        ClientSettings::load_from_path(&path).is_ok_and(|s| s.reduce_motion)
    });
    assert_eq!(
        ClientSettings::load_from_path(&path).unwrap().editor_preset,
        EditorPreset::Zed
    );
}

#[gpui::test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
fn pin_change_saves_at_once_without_writing_settings_drafts(app: &mut TestAppContext) {
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap(),
    );
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join(CLIENT_SETTINGS_FILE);
    let client = Arc::new(crate::daemon_client::MockDaemonClient::new());
    let page = app.update(|cx| cx.new(|cx| SettingsPage::new(rt.clone(), Some(path.clone()), cx)));
    let wait = |app: &mut TestAppContext, ready: &dyn Fn(&mut TestAppContext) -> bool| {
        let deadline = test_support::deadline();
        while !ready(app) {
            assert!(Instant::now() < deadline);
            rt.block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
            app.run_until_parked_with_frame();
        }
    };
    wait(app, &|app| {
        app.update(|cx| page.read(cx).client_settings_writable)
    });
    app.update(|cx| {
        page.update(cx, |page, _| {
            page.client = Some(client.clone());
        });
        page.update(cx, |page, _| {
            page.model.set_machine("draft-machine");
        });
        page.update(cx, |page, cx| {
            page.set_usage_pins(vec!["alpha".into()], cx);
        });
    });
    wait(app, &|_| {
        ClientSettings::load_from_path(&path)
            .is_ok_and(|settings| settings.usage_pins == Some(vec!["alpha".into()]))
    });
    assert_eq!(client.settings_update_count(), 0);
    app.update(|cx| {
        let page = page.read(cx);
        assert!(page.model.daemon_fields_dirty());
        assert_eq!(page.model.machine(), "draft-machine");
    });

    // A pin change does not write an unsaved General draft, and Discard keeps the pins.
    app.update(|cx| {
        page.update(cx, |page, cx| {
            page.model.set_reduce_motion(true);
            page.set_usage_pins(vec!["beta".into()], cx);
        });
    });
    wait(app, &|_| {
        ClientSettings::load_from_path(&path)
            .is_ok_and(|settings| settings.usage_pins == Some(vec!["beta".into()]))
    });
    assert!(!ClientSettings::load_from_path(&path).unwrap().reduce_motion);
    app.update(|cx| {
        page.update(cx, |page, cx| {
            assert!(page.general_dirty());
            page.discard_general(cx);
            assert!(!page.model.reduce_motion());
            assert_eq!(page.usage_pins(), Some(vec!["beta".into()]));
        });
    });

    // A later Settings save keeps the pins.
    app.update(|cx| {
        page.update(cx, |page, cx| {
            page.model.set_reduce_motion(true);
            page.save_general(cx);
        });
    });
    wait(app, &|_| {
        ClientSettings::load_from_path(&path)
            .is_ok_and(|settings| settings.reduce_motion && settings.usage_pins.is_some())
    });
    let loaded = ClientSettings::load_from_path(&path).unwrap();
    assert_eq!(loaded.usage_pins, Some(vec!["beta".into()]));
    assert!(loaded.reduce_motion);
}

#[gpui::test]
async fn remote_rtk_actions_use_the_remote_daemon(app: &mut TestAppContext) {
    use crate::daemon_client::MockDaemonClient;

    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap(),
    );
    let local = Arc::new(MockDaemonClient::new());
    let remote = Arc::new(MockDaemonClient::new());
    let local_page = app.new(|cx| SettingsPage::new(rt.clone(), None, cx));
    local_page.update(app, |page, cx| page.connect(local.clone(), cx));
    let remote_page =
        app.new(|cx| SettingsPage::for_remote(&local_page, DaemonId(Some("remote".into())), cx));
    remote_page.update(app, |page, cx| page.connect(remote.clone(), cx));
    let drain = |app: &mut TestAppContext| {
        rt.block_on(tokio::task::yield_now());
        app.run_until_parked_with_frame();
    };
    drain(app);
    remote_page.update(app, SettingsPage::request_rtk_install);
    remote_page.update(app, SettingsPage::confirm_rtk_install);
    drain(app);
    for action in [RtkAction::Wire, RtkAction::Status] {
        remote_page.update(app, |page, cx| page.run_rtk(action, cx));
        drain(app);
    }
    app.update(|cx| {
        assert!(matches!(&remote_page.read(cx).rtk, RtkView::Ready(status)
            if status.version.is_some() && status.wired));
    });
    let unchanged = local.rtk(RtkAction::Status).await.unwrap();
    assert!(unchanged.version.is_none() && !unchanged.wired);
}

#[gpui::test]
fn completed_status_cannot_replace_pending_install(app: &mut TestAppContext) {
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime"),
    );
    let page = app.new(|cx| {
        let mut page = SettingsPage::new(rt.clone(), None, cx);
        page.section = Section::General;
        page.client = Some(Arc::new(crate::daemon_client::MockDaemonClient::new()));
        page.run_rtk(RtkAction::Status, cx);
        page
    });
    rt.block_on(tokio::task::yield_now());
    page.update(app, |page, cx| {
        assert!(
            page.rtk_status
                .as_ref()
                .is_some_and(tokio::task::AbortHandle::is_finished)
        );
        page.request_rtk_install(cx);
        page.confirm_rtk_install(cx);
    });
    app.run_until_parked_with_frame();
    app.update(|cx| {
        assert!(matches!(
            page.read(cx).rtk,
            RtkView::Pending("Installing RTK…")
        ));
    });
}

#[gpui::test]
async fn rtk_install_requires_confirmation(app: &mut TestAppContext) {
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime"),
    );
    let mock = Arc::new(crate::daemon_client::MockDaemonClient::new());
    let missing = mock.rtk(RtkAction::Status).await.expect("status");
    let page = app.new(|cx| {
        let mut page = SettingsPage::new(rt.clone(), None, cx);
        page.section = Section::General;
        page.client = Some(mock.clone());
        page.rtk = RtkView::Ready(missing);
        page
    });

    let installs = || mock.install_calls.load(std::sync::atomic::Ordering::SeqCst);
    page.update(app, SettingsPage::confirm_rtk_install);
    rt.block_on(tokio::task::yield_now());
    app.run_until_parked_with_frame();
    assert_eq!(installs(), 0);

    page.update(app, SettingsPage::request_rtk_install);
    rt.block_on(tokio::task::yield_now());
    app.run_until_parked_with_frame();
    app.update(|cx| assert!(matches!(page.read(cx).rtk, RtkView::Confirm)));
    assert_eq!(installs(), 0);

    page.update(app, SettingsPage::confirm_rtk_install);
    rt.block_on(tokio::task::yield_now());
    app.run_until_parked_with_frame();
    assert_eq!(installs(), 1);
}

#[gpui::test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
async fn settings_save_completion_starts_the_queued_write(app: &mut TestAppContext) {
    tokio::task::yield_now().await;
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("runtime"),
    );
    let tmp = TempDir::new().expect("temp dir");
    let path = tmp.path().join(CLIENT_SETTINGS_FILE);
    let page = app.update(|cx| {
        cx.new(|cx| SettingsPage {
            relay: relay::Panel::default(),
            section: Section::General,
            local: None,
            compact: false,
            peers: Vec::new(),
            last_seen: None,
            saved_general: General::default(),
            saving_general: None,
            host_paths: None,
            connections: None,
            progress_subscriptions: Vec::new(),
            rt: rt.clone(),
            model: SettingsViewModel::new(ClientSettings::default()),
            focus: SettingsFocus::new(cx),
            client: None,
            settings_path: Some(path.clone()),
            client_settings_writable: true,
            busy: false,
            daemon: DaemonId::default(),
            workspace_add_seq: 0,
            workspace_add_busy: false,
            workspace_confirm: None,
            archive: None,
            archive_busy: false,
            archive_seq: 0,
            archive_feedback: None,
            add_daemon: None,
            remove_confirm: None,
            ssh_probe: None,
            relay_editor: None,
            shell_hosts_dialogs: false,
            pill_clearance: 0.,
            script_runs: Vec::new(),
            rtk: RtkView::Pending("Disconnected"),
            approval_refresh: ApprovalRefresh::default(),
            scripts: None,
            rtk_status: None,
            save_queue: ClientSaveQueue::default(),
            save_bar_top: std::rc::Rc::new(std::cell::Cell::new(None)),
        })
    });

    app.update(|cx| {
        page.update(cx, |page, cx| {
            page.model.set_editor_preset(EditorPreset::Custom);
            page.model
                .set_text(SettingsField::CustomTemplate, "first".to_owned());
            page.save_general(cx);
        });
    });

    // The second request is queued while the first write is in flight. Only
    // the real save completion callback can start it.
    app.update(|cx| {
        page.update(cx, |page, cx| {
            page.model
                .set_text(SettingsField::CustomTemplate, "first-queued".to_owned());
            page.save_general(cx);
        });
    });

    let deadline = test_support::deadline();
    loop {
        rt.block_on(async {
            tokio::time::sleep(Duration::from_millis(2)).await;
        });
        app.run_until_parked_with_frame();
        if ClientSettings::load_from_path(&path)
            .is_ok_and(|settings| settings.custom_local_template == "first-queued")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the queued Client settings write never ran"
        );
    }
}

use gpui::{ClipboardItem, Entity, VisualTestContext};

fn focused_machine_field(
    cx: &mut TestAppContext,
    value: &str,
) -> (Entity<SettingsPage>, VisualTestContext) {
    let rt = Arc::new(Runtime::new().expect("runtime"));
    cx.add_window_view(|window, cx| {
        let focus = SettingsFocus::new(cx);
        window.focus(focus.handle(SettingsField::Machine), cx);
        let mut model = SettingsViewModel::new(ClientSettings::default());
        model.set_machine(value);
        SettingsPage {
            relay: relay::Panel::default(),
            section: Section::Daemon(0),
            local: None,
            compact: false,
            peers: Vec::new(),
            last_seen: None,
            saved_general: General::default(),
            saving_general: None,
            host_paths: None,
            connections: None,
            progress_subscriptions: Vec::new(),
            rt,
            model,
            focus,
            client: None,
            settings_path: None,
            client_settings_writable: false,
            busy: false,
            daemon: DaemonId::default(),
            workspace_add_seq: 0,
            workspace_add_busy: false,
            workspace_confirm: None,
            archive: None,
            archive_busy: false,
            archive_seq: 0,
            archive_feedback: None,
            add_daemon: None,
            remove_confirm: None,
            ssh_probe: None,
            relay_editor: None,
            shell_hosts_dialogs: false,
            pill_clearance: 0.,
            script_runs: Vec::new(),
            rtk: RtkView::Pending("Disconnected"),
            approval_refresh: ApprovalRefresh::default(),
            scripts: None,
            rtk_status: None,
            save_queue: ClientSaveQueue::default(),
            save_bar_top: std::rc::Rc::new(std::cell::Cell::new(None)),
        }
    })
}

#[gpui::test]
fn typing_follows_caret_movement(cx: &mut TestAppContext) {
    let (page, mut cx) = focused_machine_field(cx, "abcd");

    cx.simulate_keystrokes("left");
    cx.simulate_input("x");
    cx.simulate_keystrokes("home right");
    cx.simulate_input("y");
    cx.simulate_keystrokes("end");
    cx.simulate_input("z");
    page.read_with(&cx, |page, _| assert_eq!(page.model.machine(), "aybcxdz"));
}

#[gpui::test]
fn editing_preserves_line_breaks_in_a_loaded_value(cx: &mut TestAppContext) {
    let (page, mut cx) = focused_machine_field(cx, "a\r\nb");
    cx.simulate_keystrokes("left");
    cx.simulate_input("x");
    page.read_with(&cx, |page, _| assert_eq!(page.model.machine(), "a\r\nxb"));
}

#[gpui::test]
fn delete_removes_the_character_after_the_caret(cx: &mut TestAppContext) {
    let (page, mut cx) = focused_machine_field(cx, "ae\u{301}b");
    cx.simulate_keystrokes("home right delete");
    page.read_with(&cx, |page, _| assert_eq!(page.model.machine(), "ab"));
}

#[gpui::test]
fn shift_arrows_extend_and_shrink_the_selection(cx: &mut TestAppContext) {
    let (page, mut cx) = focused_machine_field(cx, "abcd");
    cx.simulate_keystrokes("left shift-left shift-left shift-right");
    cx.simulate_input("x");
    page.read_with(&cx, |page, _| assert_eq!(page.model.machine(), "abxd"));
}

#[gpui::test]
fn select_all_paste_and_backspace_edit_the_field(cx: &mut TestAppContext) {
    let (page, mut cx) = focused_machine_field(cx, "abcd");
    cx.update(|_, cx| {
        cx.write_clipboard(
            gpui::ClipboardKind::Standard,
            ClipboardItem::new_string("a\nb".to_owned()),
        );
    });
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-a cmd-v backspace"
    } else {
        "ctrl-a ctrl-v backspace"
    });
    page.read_with(&cx, |page, _| assert_eq!(page.model.machine(), "a"));
}

#[cfg(debug_assertions)]
#[gpui::test]
fn dragging_past_the_field_edge_keeps_the_selection(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};

    let (page, mut cx) = focused_machine_field(cx, "abcd");
    let bounds = cx
        .drawn_bounds("settings-machine")
        .expect("machine field bounds");
    let start = point(bounds.right() - px(3.0), bounds.center().y);
    let end = point(bounds.left() - px(5.0), bounds.center().y);
    let modifiers = Modifiers::default();
    cx.simulate_mouse_down(start, MouseButton::Left, modifiers);
    cx.simulate_mouse_move(end, MouseButton::Left, modifiers);
    cx.simulate_mouse_up(end, MouseButton::Left, modifiers);
    cx.simulate_input("x");
    page.read_with(&cx, |page, _| assert_eq!(page.model.machine(), "x"));
}

#[gpui::test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
fn workspace_add_confirmation_card_cancel_and_confirm_send_exact_common_dir(
    app: &mut TestAppContext,
) {
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime"),
    );
    let client = Arc::new(crate::daemon_client::MockDaemonClient::new());
    client.require_workspace_confirmation(
        "/tmp/wt-unseen",
        "/tmp/repo-b/.git",
        "/tmp/repo-b/.git/worktrees/wt-unseen",
    );

    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::new(rt.clone(), None, cx);
        page.section = Section::Workspaces;
        page.connect(client.clone(), cx);
        page
    });
    let view = &mut view;

    page.update(view, |page, cx| {
        page.set_text(
            SettingsField::WorkspacePath,
            "/tmp/wt-unseen".to_owned(),
            cx,
        );
        page.add_workspace(cx);
    });

    let deadline = test_support::deadline();
    loop {
        rt.block_on(tokio::task::yield_now());
        view.run_until_parked_with_frame();
        if page.read_with(view, |page, _| page.workspace_confirm.is_some()) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "confirmation card did not appear"
        );
    }

    page.read_with(view, |page, _| {
        let confirm = page.workspace_confirm.as_ref().expect("confirmation");
        assert_eq!(confirm.path, "/tmp/wt-unseen");
        assert_eq!(confirm.common_dir, "/tmp/repo-b/.git");
    });

    // Cancel clears the card and registers nothing.
    page.update(view, SettingsPage::cancel_workspace_confirm);
    view.run_until_parked_with_frame();
    page.read_with(view, |page, _| assert!(page.workspace_confirm.is_none()));
    assert_eq!(client.workspace_add_calls().len(), 1);
    assert_eq!(
        rt.block_on(client.workspace_list())
            .expect("list")
            .workspaces
            .len(),
        0
    );

    // Retry and click Add: sends the exact shown common dir.
    page.update(view, SettingsPage::add_workspace);
    let deadline = test_support::deadline();
    loop {
        rt.block_on(tokio::task::yield_now());
        view.run_until_parked_with_frame();
        if page.read_with(view, |page, _| page.workspace_confirm.is_some()) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "confirmation card did not reopen"
        );
    }

    page.update(view, SettingsPage::confirm_workspace_add);
    let deadline = test_support::deadline();
    loop {
        rt.block_on(tokio::task::yield_now());
        view.run_until_parked_with_frame();
        if page.read_with(view, |page, _| {
            page.workspace_confirm.is_none() && !page.workspace_add_busy
        }) {
            break;
        }
        assert!(Instant::now() < deadline, "confirmed add did not finish");
    }

    let calls = client.workspace_add_calls();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[2].path, "/tmp/wt-unseen");
    assert_eq!(
        calls[2].confirmed_common_dir.as_deref(),
        Some("/tmp/repo-b/.git")
    );
    assert_eq!(
        rt.block_on(client.workspace_list())
            .expect("list")
            .workspaces
            .len(),
        1
    );
}

#[gpui::test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
fn workspace_add_shows_changed_pin_error_without_confirmation(app: &mut TestAppContext) {
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime"),
    );
    let client = Arc::new(crate::daemon_client::MockDaemonClient::new());
    let response = client.hold_workspace_add();
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::new(rt.clone(), None, cx);
        page.section = Section::Workspaces;
        page.connect(client.clone(), cx);
        page
    });
    let view = &mut view;
    let loaded = test_support::deadline();
    while page.read_with(view, |page, _| page.busy) {
        rt.block_on(tokio::task::yield_now());
        view.run_until_parked_with_frame();
        assert!(Instant::now() < loaded, "Settings load timed out");
    }
    page.update(view, |page, cx| {
        page.set_text(SettingsField::WorkspacePath, "/repo".to_owned(), cx);
        page.add_workspace(cx);
    });
    let message = "The Git common directory for this Workspace has changed since registration.";
    assert!(
        response
            .send(Err(DaemonClientError::Rpc {
                code: zaino_protocol::DOMAIN_ERROR,
                message: message.to_owned(),
                data: None,
            }))
            .is_ok()
    );
    let deadline = test_support::deadline();
    while page.read_with(view, |page, _| page.workspace_add_busy) {
        rt.block_on(tokio::task::yield_now());
        view.run_until_parked_with_frame();
        assert!(Instant::now() < deadline, "Workspace add timed out");
    }
    page.read_with(view, |page, _| {
        assert!(
            page.model
                .error()
                .is_some_and(|error| error.contains(message))
        );
        assert!(page.model.notice().is_none());
        assert!(page.workspace_confirm.is_none());
        assert_eq!(page.model.workspace_path(), "/repo");
    });
}

#[gpui::test]
fn workspace_add_ignores_stale_response_for_other_daemon_or_path(app: &mut TestAppContext) {
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime"),
    );
    let client_one = Arc::new(crate::daemon_client::MockDaemonClient::new());
    let client_two = Arc::new(crate::daemon_client::MockDaemonClient::new());
    let held_path = client_one.hold_workspace_add();
    let held_daemon = client_one.hold_workspace_add();

    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::new(rt.clone(), None, cx);
        page.section = Section::Workspaces;
        page.connect(client_one.clone(), cx);
        page
    });
    let view = &mut view;

    let stale_err = || DaemonClientError::Rpc {
        code: zaino_protocol::DOMAIN_ERROR,
        message: "confirm".to_owned(),
        data: serde_json::to_value(zaino_protocol::WorkspaceAddErrorData::ConfirmCommonDir {
            common_dir: "/tmp/repo-old/.git".to_owned(),
            git_dir: "/tmp/repo-old/.git/worktrees/wt-old".to_owned(),
            path: "/tmp/wt-old".to_owned(),
            reason: "confirm".to_owned(),
            matches_workspace: None,
        })
        .ok(),
    };

    // 1. Editing the path while a request is in flight invalidates the stale response.
    page.update(view, |page, cx| {
        page.set_text(SettingsField::WorkspacePath, "/tmp/wt-old".to_owned(), cx);
        page.add_workspace(cx);
    });
    page.update(view, |page, cx| {
        page.set_text(SettingsField::WorkspacePath, "/tmp/wt-new".to_owned(), cx);
    });
    drop(held_path.send(Err(stale_err())));
    rt.block_on(tokio::task::yield_now());
    view.run_until_parked_with_frame();
    page.read_with(view, |page, _| assert!(page.workspace_confirm.is_none()));

    // 2. Switching Daemon/client while a request is in flight invalidates the stale response.
    page.update(view, SettingsPage::add_workspace);
    page.update(view, |page, cx| {
        page.daemon = DaemonId(Some("other-daemon".to_owned()));
        page.connect(client_two.clone(), cx);
    });
    drop(held_daemon.send(Err(stale_err())));
    rt.block_on(tokio::task::yield_now());
    view.run_until_parked_with_frame();
    page.read_with(view, |page, _| assert!(page.workspace_confirm.is_none()));
}

#[gpui::test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
fn workspace_add_confirmation_card_shows_matching_workspace_and_escapes_controls(
    app: &mut TestAppContext,
) {
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime"),
    );
    let client = Arc::new(crate::daemon_client::MockDaemonClient::new());
    let crafted_path = "/tmp/wt-\u{202e}evil\nline";
    let crafted_common = "/tmp/repo-\u{202e}b\n/.git";
    client.require_workspace_confirmation_with_match(
        crafted_path,
        crafted_common,
        "/tmp/repo-b/.git/worktrees/wt",
        zaino_protocol::MatchingWorkspaceRef {
            id: "ws-1".to_owned(),
            path: "/tmp/repo-\u{202e}b\n".to_owned(),
        },
    );

    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::new(rt.clone(), None, cx);
        page.section = Section::Workspaces;
        page.connect(client.clone(), cx);
        page
    });
    let view = &mut view;

    page.update(view, |page, cx| {
        page.set_text(SettingsField::WorkspacePath, crafted_path.to_owned(), cx);
        page.add_workspace(cx);
    });

    let deadline = test_support::deadline();
    loop {
        rt.block_on(tokio::task::yield_now());
        view.run_until_parked_with_frame();
        if page.read_with(view, |page, _| page.workspace_confirm.is_some()) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "confirmation card did not appear"
        );
    }

    page.read_with(view, |page, _| {
        let confirm = page.workspace_confirm.as_ref().expect("confirmation");
        let lines = workspace_confirm_display_lines(confirm);
        assert_eq!(
            lines.matches_workspace.as_deref(),
            Some("Belongs to Workspace repo-\\u{202e}b\\n (/tmp/repo-\\u{202e}b\\n)")
        );
        assert_eq!(lines.path, "Path: /tmp/wt-\\u{202e}evil\\nline");
        assert_eq!(lines.common_dir, "Common dir: /tmp/repo-\\u{202e}b\\n/.git");
    });
}

#[gpui::test]
fn render_scripts_escapes_cyrillic_lookalike_store_path_and_preserves_ascii(
    app: &mut TestAppContext,
) {
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime"),
    );
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::new(rt.clone(), None, cx);
        page.section = Section::Approvals;
        page
    });
    let view = &mut view;

    let ascii_path = "/tmp/repo/zaino";
    let cyrillic_user_path = "/home/\u{0418}\u{0432}\u{0430}\u{043d}/repo";
    let cyrillic_path = "/tmp/r\u{0435}po/zain\u{043e}";

    page.update(view, |page, cx| {
        page.scripts = Some(vec![
            zaino_protocol::PendingApproval {
                kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                redacted: Some(false),
                id: "script-ascii".to_owned(),
                harness: "workspace".to_owned(),
                store_path: ascii_path.to_owned(),
                old: None,
                old_not_compared: false,
                new: "cargo test".to_owned(),
            },
            zaino_protocol::PendingApproval {
                kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                redacted: Some(false),
                id: "script-cyrillic-user".to_owned(),
                harness: "workspace".to_owned(),
                store_path: cyrillic_user_path.to_owned(),
                old: None,
                old_not_compared: false,
                new: "cargo test".to_owned(),
            },
            zaino_protocol::PendingApproval {
                kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                redacted: Some(false),
                id: "script-cyrillic".to_owned(),
                harness: "workspace".to_owned(),
                store_path: cyrillic_path.to_owned(),
                old: None,
                old_not_compared: false,
                new: "cargo test".to_owned(),
            },
        ]);
        cx.notify();
    });
    view.run_until_parked_with_frame();

    assert!(
        view.drawn_bounds("settings-script-path-/tmp/repo/zaino")
            .is_some(),
        "ASCII store_path should render unchanged"
    );
    assert!(
        view.drawn_bounds("settings-script-path-/home/\u{0418}\u{0432}\u{0430}\u{043d}/repo")
            .is_some(),
        "fully Cyrillic segment store_path should render unchanged"
    );
    assert!(
        view.drawn_bounds("settings-script-path-/tmp/r\\u{435}po/zain\\u{43e}")
            .is_some(),
        "mixed-script Cyrillic-lookalike store_path should render escaped"
    );
}

#[gpui::test]
fn render_scripts_warns_when_command_names_checkout_path(app: &mut TestAppContext) {
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime"),
    );
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::new(rt.clone(), None, cx);
        page.section = Section::Approvals;
        page
    });
    let view = &mut view;

    page.update(view, |page, cx| {
        page.scripts = Some(vec![
            // Must trigger: names a relative path inside the checkout.
            zaino_protocol::PendingApproval {
                kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                redacted: Some(false),
                id: "script-path".to_owned(),
                harness: "workspace".to_owned(),
                store_path: "/tmp/repo".to_owned(),
                old: None,
                old_not_compared: false,
                new: "./scripts/check.sh".to_owned(),
            },
            // Nearest command that must not trigger: bare tool + subcommand with no path separator.
            zaino_protocol::PendingApproval {
                kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                redacted: Some(false),
                id: "script-bare".to_owned(),
                harness: "workspace".to_owned(),
                store_path: "/tmp/repo".to_owned(),
                old: None,
                old_not_compared: false,
                new: "cargo test".to_owned(),
            },
        ]);
        cx.notify();
    });
    view.run_until_parked_with_frame();

    assert!(
        view.drawn_bounds("settings-script-path-warning-0")
            .is_some(),
        "relative checkout path command should show a warning"
    );
    assert!(
        view.drawn_bounds("settings-script-path-warning-1")
            .is_none(),
        "nearest non-path command (`cargo test`) should not show a warning"
    );
}

#[gpui::test]
fn render_scripts_warns_when_interpreter_runs_checkout_script(app: &mut TestAppContext) {
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime"),
    );
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::new(rt.clone(), None, cx);
        page.section = Section::Approvals;
        page
    });
    let view = &mut view;

    page.update(view, |page, cx| {
        page.scripts = Some(vec![
            // Must trigger: an interpreter runs a checkout-relative script without a separator.
            zaino_protocol::PendingApproval {
                kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                redacted: Some(false),
                id: "script-bash".to_owned(),
                harness: "workspace".to_owned(),
                store_path: "/tmp/repo".to_owned(),
                old: None,
                old_not_compared: false,
                new: "bash check.sh".to_owned(),
            },
            zaino_protocol::PendingApproval {
                kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                redacted: Some(false),
                id: "script-python".to_owned(),
                harness: "workspace".to_owned(),
                store_path: "/tmp/repo".to_owned(),
                old: None,
                old_not_compared: false,
                new: "python check.py".to_owned(),
            },
            // Nearest non-script subcommand: must not trigger.
            zaino_protocol::PendingApproval {
                kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                redacted: Some(false),
                id: "script-cargo".to_owned(),
                harness: "workspace".to_owned(),
                store_path: "/tmp/repo".to_owned(),
                old: None,
                old_not_compared: false,
                new: "cargo test".to_owned(),
            },
        ]);
        cx.notify();
    });
    view.run_until_parked_with_frame();

    assert!(
        view.drawn_bounds("settings-script-path-warning-0")
            .is_some(),
        "`bash check.sh` runs a checkout-relative script and should show a warning"
    );
    assert!(
        view.drawn_bounds("settings-script-path-warning-1")
            .is_some(),
        "`python check.py` runs a checkout-relative script and should show a warning"
    );
    assert!(
        view.drawn_bounds("settings-script-path-warning-2")
            .is_none(),
        "`cargo test` names no script and should not show a warning"
    );
}

#[gpui::test]
fn render_scripts_ignores_paths_outside_checkout(app: &mut TestAppContext) {
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime"),
    );
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::new(rt.clone(), None, cx);
        page.section = Section::Approvals;
        page
    });
    let view = &mut view;

    page.update(view, |page, cx| {
        page.scripts = Some(vec![
            // Must not trigger: Windows absolute path outside the checkout.
            zaino_protocol::PendingApproval {
                kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                redacted: Some(false),
                id: "script-drive".to_owned(),
                harness: "workspace".to_owned(),
                store_path: "/tmp/repo".to_owned(),
                old: None,
                old_not_compared: false,
                new: r"C:\tools\lint.exe".to_owned(),
            },
            // Must not trigger: home-relative path outside the checkout.
            zaino_protocol::PendingApproval {
                kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                redacted: Some(false),
                id: "script-home".to_owned(),
                harness: "workspace".to_owned(),
                store_path: "/tmp/repo".to_owned(),
                old: None,
                old_not_compared: false,
                new: "~/bin/x".to_owned(),
            },
            // Must not trigger: interpreter runs an absolute script outside the checkout.
            zaino_protocol::PendingApproval {
                kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                redacted: Some(false),
                id: "script-interpreter-outside".to_owned(),
                harness: "workspace".to_owned(),
                store_path: "/tmp/repo".to_owned(),
                old: None,
                old_not_compared: false,
                new: "bash /tmp/check.sh".to_owned(),
            },
        ]);
        cx.notify();
    });
    view.run_until_parked_with_frame();

    assert!(
        view.drawn_bounds("settings-script-path-warning-0")
            .is_none(),
        r"`C:\tools\lint.exe` is outside the checkout and should not show a warning"
    );
    assert!(
        view.drawn_bounds("settings-script-path-warning-1")
            .is_none(),
        "`~/bin/x` is outside the checkout and should not show a warning"
    );
    assert!(
        view.drawn_bounds("settings-script-path-warning-2")
            .is_none(),
        "`bash /tmp/check.sh` runs a file outside the checkout and should not show a warning"
    );
}

#[gpui::test]
fn render_scripts_ignores_inline_code_flags(app: &mut TestAppContext) {
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime"),
    );
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::new(rt.clone(), None, cx);
        page.section = Section::Approvals;
        page
    });
    let view = &mut view;

    page.update(view, |page, cx| {
        page.scripts = Some(vec![
            // Must not trigger: inline code body is not a script path.
            zaino_protocol::PendingApproval {
                kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                redacted: Some(false),
                id: "script-bash-inline".to_owned(),
                harness: "workspace".to_owned(),
                store_path: "/tmp/repo".to_owned(),
                old: None,
                old_not_compared: false,
                new: r#"bash -c "echo hi""#.to_owned(),
            },
            // Must not trigger: node eval body is not a script path.
            zaino_protocol::PendingApproval {
                kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                redacted: Some(false),
                id: "script-node-inline".to_owned(),
                harness: "workspace".to_owned(),
                store_path: "/tmp/repo".to_owned(),
                old: None,
                old_not_compared: false,
                new: r#"node -e "console.log(1 + 2)""#.to_owned(),
            },
            // Must not trigger: `-m` selects a module, and its trailing argument is not a script.
            zaino_protocol::PendingApproval {
                kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                redacted: Some(false),
                id: "script-python-module".to_owned(),
                harness: "workspace".to_owned(),
                store_path: "/tmp/repo".to_owned(),
                old: None,
                old_not_compared: false,
                new: "python -m http.server 8000".to_owned(),
            },
            // Must still trigger: an interpreter runs a checkout-relative script.
            zaino_protocol::PendingApproval {
                kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                redacted: Some(false),
                id: "script-bash-file".to_owned(),
                harness: "workspace".to_owned(),
                store_path: "/tmp/repo".to_owned(),
                old: None,
                old_not_compared: false,
                new: "bash check.sh".to_owned(),
            },
        ]);
        cx.notify();
    });
    view.run_until_parked_with_frame();

    for (selector, command) in [
        ("settings-script-path-warning-0", r#"bash -c "echo hi""#),
        (
            "settings-script-path-warning-1",
            r#"node -e "console.log(1 + 2)""#,
        ),
    ] {
        assert!(
            view.drawn_bounds(selector).is_none(),
            "`{command}` uses inline code and should not show a warning"
        );
    }
    assert!(
        view.drawn_bounds("settings-script-path-warning-2")
            .is_none(),
        "`python -m http.server 8000` selects a module and should not show a warning"
    );
    assert!(
        view.drawn_bounds("settings-script-path-warning-3")
            .is_some(),
        "`bash check.sh` runs a checkout-relative script and should show a warning"
    );
}

#[gpui::test]
fn native_approvals_refresh_after_replacement_and_cli_approval(app: &mut TestAppContext) {
    use zaino_protocol::ApprovalKind;
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap(),
    );
    let client = Arc::new(crate::daemon_client::MockDaemonClient::new());
    let entry = |kind, id: &str| zaino_protocol::PendingApproval {
        kind,
        id: id.into(),
        harness: "fixture".into(),
        store_path: "hooks/test.toml".into(),
        new: format!("echo {id}"),
        redacted: Some(false),
        old: None,
        old_not_compared: false,
    };
    *client.pending.lock().unwrap() = vec![
        entry(ApprovalKind::Hook, "old"),
        entry(ApprovalKind::McpServer, "server"),
        entry(ApprovalKind::GuardedSetting, "setting"),
        zaino_protocol::PendingApproval {
            redacted: Some(true),
            ..entry(ApprovalKind::Hook, "hidden")
        },
    ];
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::new(rt.clone(), None, cx);
        page.section = Section::Approvals;
        page
    });
    let view = &mut view;
    page.update(view, |page, cx| {
        page.client = Some(client.clone());
        page.review_scripts(None, cx);
    });
    let pump = |view: &mut gpui::VisualTestContext| {
        view.run_until_parked_with_frame();
        rt.block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
        view.run_until_parked_with_frame();
    };
    pump(view);
    for selector in [
        "approval-kind-0-Hook",
        "approval-kind-1-MCP server",
        "approval-kind-2-Guarded setting",
        "settings-script-path-hooks/test.toml",
        "settings-script-command-echo old",
        "settings-script-approve-0",
        "settings-script-approve-1",
        "settings-script-approve-2",
        "settings-script-incomplete-3",
    ] {
        assert!(view.drawn_bounds(selector).is_some(), "{selector}");
    }
    assert!(view.drawn_bounds("settings-script-approve-3").is_none());
    client.pending.lock().unwrap()[0] = entry(ApprovalKind::Hook, "changed");
    page.update(view, |page, cx| page.review_scripts(Some("old".into()), cx));
    pump(view);
    assert!(
        view.drawn_bounds("settings-script-command-echo changed")
            .is_some()
    );
    assert_eq!(client.pending.lock().unwrap().len(), 4);
    page.update(view, |page, cx| {
        page.review_scripts(Some("changed".into()), cx);
    });
    pump(view);
    assert_eq!(client.pending.lock().unwrap().len(), 3);
    assert!(
        view.drawn_bounds("settings-script-command-echo changed")
            .is_none()
    );
    rt.block_on(client.approve(vec!["server".into()])).unwrap();
    view.background_executor()
        .advance_clock(Duration::from_secs(5));
    pump(view);
    assert!(
        view.drawn_bounds("settings-script-command-echo server")
            .is_none()
    );
    assert!(
        view.drawn_bounds("settings-script-command-echo setting")
            .is_some()
    );
}

#[gpui::test]
fn incomplete_script_has_warning_and_no_approval(app: &mut TestAppContext) {
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime"),
    );
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::new(rt.clone(), None, cx);
        page.section = Section::Approvals;
        page
    });
    let view = &mut view;
    page.update(view, |page, cx| {
        let legacy = serde_json::json!({
            "id":"old", "harness":"workspace", "store_path":"zaino.toml",
            "old":null, "new":"echo old"
        });
        let mut hidden = legacy.clone();
        hidden["kind"] = serde_json::json!("workspace_script");
        hidden["redacted"] = serde_json::json!(true);
        hidden["new"] = serde_json::json!("echo [redacted]");
        let mut visible = hidden.clone();
        visible["redacted"] = serde_json::json!(false);
        visible["new"] = serde_json::json!("echo ok");
        let mut native = legacy.clone();
        native["harness"] = serde_json::json!("fixture");
        let mut empty = legacy.clone();
        empty["new"] = serde_json::json!("  ");
        page.scripts = Some(
            serde_json::from_value(serde_json::json!([legacy, hidden, visible, native, empty]))
                .expect("scripts"),
        );
        cx.notify();
    });
    view.run_until_parked_with_frame();
    assert!(view.drawn_bounds("settings-script-incomplete-0").is_none());
    assert!(view.drawn_bounds("settings-script-incomplete-1").is_some());
    assert!(view.drawn_bounds("settings-script-approve-0").is_some());
    assert!(view.drawn_bounds("settings-script-approve-1").is_none());
    assert!(view.drawn_bounds("settings-script-approve-2").is_some());
    assert!(view.drawn_bounds("settings-script-approve-3").is_none());
    assert!(view.drawn_bounds("settings-script-approve-4").is_none());
    assert!(view.drawn_bounds("settings-script-incomplete-3").is_some());
    assert!(view.drawn_bounds("settings-script-incomplete-4").is_some());
}

#[gpui::test]
fn render_scripts_escapes_pending_command_bidi_and_keeps_ascii(app: &mut TestAppContext) {
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime"),
    );
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::new(rt.clone(), None, cx);
        page.section = Section::Approvals;
        page
    });
    let view = &mut view;

    page.update(view, |page, cx| {
        page.scripts = Some(vec![
            // Must catch: synthetic bidi-override (U+202E) in pending command.
            zaino_protocol::PendingApproval {
                kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                redacted: Some(false),
                id: "script-bidi".to_owned(),
                harness: "workspace".to_owned(),
                store_path: "/tmp/repo".to_owned(),
                old: None,
                old_not_compared: false,
                new: "echo \u{202e}evil".to_owned(),
            },
            // Nearest safe value: plain ASCII command must stay unchanged.
            zaino_protocol::PendingApproval {
                kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                redacted: Some(false),
                id: "script-ascii".to_owned(),
                harness: "workspace".to_owned(),
                store_path: "/tmp/repo".to_owned(),
                old: None,
                old_not_compared: false,
                new: "cargo test".to_owned(),
            },
        ]);
        cx.notify();
    });
    view.run_until_parked_with_frame();

    assert!(
        view.drawn_bounds("settings-script-command-echo \\u{202e}evil")
            .is_some(),
        "bidi-override pending command should render escaped"
    );
    assert!(
        view.drawn_bounds("settings-script-command-cargo test")
            .is_some(),
        "ASCII pending command should render unchanged"
    );
}

#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
fn wait_loaded(
    rt: &Arc<Runtime>,
    page: &gpui::Entity<SettingsPage>,
    view: &mut gpui::VisualTestContext,
    workspaces: usize,
) {
    let deadline = test_support::deadline();
    loop {
        rt.block_on(tokio::task::yield_now());
        view.run_until_parked_with_frame();
        if page.read_with(view, |page, _| {
            page.model.workspaces().len() == workspaces && !page.busy
        }) {
            break;
        }
        assert!(Instant::now() < deadline, "Settings load timed out");
    }
}

#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
fn wait_archive_idle(
    rt: &Arc<Runtime>,
    page: &gpui::Entity<SettingsPage>,
    view: &mut gpui::VisualTestContext,
) {
    let deadline = test_support::deadline();
    loop {
        rt.block_on(tokio::task::yield_now());
        view.run_until_parked_with_frame();
        if page.read_with(view, |page, _| !page.archive_busy) {
            break;
        }
        assert!(Instant::now() < deadline, "Workspace archive timed out");
    }
}

#[test]
fn delete_and_confirmation_explanations_name_the_reason_and_keep_branch() {
    let delete = delete_explanation("wt-demo", "feat/demo");
    assert!(delete.contains("wt-demo"));
    assert!(delete.contains("The branch feat/demo stays."));
    assert!(delete.contains("Ignored files in the worktree are deleted too."));
    let hostile = delete_explanation("wt\u{202e}x", "feat/\u{1b}[2J");
    assert!(!hostile.contains(['\u{202e}', '\u{1b}']), "{hostile}");
    let both = confirmation_explanation(
        "worktree contains submodules and has uncommitted changes; confirmation required",
        "feat/demo",
    );
    assert!(both.contains("submodules"), "{both}");
    assert!(both.contains("uncommitted changes"), "{both}");

    let dirty = confirmation_explanation(
        "worktree has uncommitted changes; confirmation required",
        "feat/demo",
    );
    assert!(dirty.contains("uncommitted changes"));
    assert!(dirty.contains("The branch feat/demo stays."));

    let submodules = confirmation_explanation(
        "worktree contains submodules; confirmation required",
        "feat/demo",
    );
    assert!(submodules.contains("submodules"));
    assert!(submodules.contains("The branch feat/demo stays."));

    let broken = confirmation_explanation(
        "worktree Git data is missing and Zaino cannot check for uncommitted changes; confirmation required",
        "feat/demo",
    );
    assert!(
        broken.contains("Git data of this worktree is missing"),
        "{broken}"
    );
    assert!(
        broken.contains("cannot check for uncommitted changes"),
        "{broken}"
    );
    assert!(broken.contains("The branch feat/demo stays."));
}

#[gpui::test]
fn only_managed_worktrees_offer_archive_and_refusal_needs_a_second_hold(app: &mut TestAppContext) {
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime"),
    );
    let client = Arc::new(crate::daemon_client::MockDaemonClient::new());
    let normal = rt
        .block_on(client.workspace_add(zaino_protocol::WorkspaceAddParams {
            path: "/work/normal".to_owned(),
            confirmed_common_dir: None,
        }))
        .expect("normal workspace")
        .workspace;
    let managed = client.add_managed_worktree("/work/root/checkout", "wt-demo", "feat/demo");
    client.require_workspace_archive_confirmation(
        &managed.id,
        "worktree has uncommitted changes; confirmation required",
    );
    let session = rt
        .block_on(client.session_create(zaino_protocol::SessionCreateParams {
            workspace_id: managed.id.clone(),
            title: Some("Work".to_owned()),
            harness: zaino_protocol::HarnessKind::DEFAULT.as_str().to_owned(),
            role: None,
            model: None,
        }))
        .expect("session")
        .session;
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::new(rt.clone(), None, cx);
        page.section = Section::Workspaces;
        page.connect(client.clone(), cx);
        page
    });
    let view = &mut view;
    wait_loaded(&rt, &page, view, 2);

    let normal_archive: &'static str = format!("settings-archive-{}", normal.id).leak();
    let managed_card: &'static str = format!("settings-worktree-{}", managed.id).leak();
    let managed_archive: &'static str = format!("settings-archive-{}", managed.id).leak();
    let feedback_selector: &'static str =
        format!("settings-archive-feedback-{}", managed.id).leak();
    assert!(view.drawn_bounds(normal_archive).is_none());
    assert!(view.drawn_bounds(managed_card).is_some());
    let archive_bounds = view.drawn_bounds(managed_archive).expect("archive button");
    view.simulate_click(archive_bounds.center(), gpui::Modifiers::default());
    view.run_until_parked_with_frame();
    page.read_with(view, |page, _| {
        assert!(!page.archive.as_ref().expect("archive flow").force);
        assert!(page.archive_feedback.is_none());
    });

    page.update(view, SettingsPage::archive_hold_completed);
    wait_archive_idle(&rt, &page, view);
    page.read_with(view, |page, _| {
        assert_eq!(page.archive.as_ref().map(|flow| flow.force), Some(true));
        let feedback = page.archive_feedback.as_ref().expect("refusal feedback");
        assert_eq!(feedback.workspace_id, managed.id);
        assert!(feedback.text.contains("worktree has uncommitted changes"));
        assert!(
            feedback
                .text
                .contains("The worktree /work/root/checkout and its sessions stay on disk.")
        );
        assert!(feedback.text.contains("The branch feat/demo stays."));
        assert!(page.model.workspaces().iter().any(|ws| ws.id == managed.id));
    });
    assert!(view.drawn_bounds(feedback_selector).is_some());
    let calls = client.workspace_archive_calls();
    assert_eq!(calls.len(), 1);
    assert!(!calls[0].force);

    page.update(view, SettingsPage::archive_hold_completed);
    wait_archive_idle(&rt, &page, view);
    page.read_with(view, |page, _| {
        assert!(page.archive.is_none());
        assert!(page.archive_feedback.is_none());
        assert!(!page.model.workspaces().iter().any(|ws| ws.id == managed.id));
    });
    assert!(view.drawn_bounds(managed_card).is_none());
    let calls = client.workspace_archive_calls();
    assert_eq!(calls.len(), 2);
    assert!(calls[1].force);
    assert!(
        !rt.block_on(client.workspace_list())
            .expect("list")
            .workspaces
            .iter()
            .any(|ws| ws.id == managed.id)
    );
    let sessions = rt
        .block_on(client.session_list(zaino_protocol::SessionListParams {
            workspace_id: Some(managed.id.clone()),
            include_archived: true,
        }))
        .expect("sessions")
        .sessions;
    assert!(
        sessions
            .iter()
            .any(|entry| entry.id == session.id && entry.archived)
    );
}

#[gpui::test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
fn refused_cancelled_and_partial_archive_show_what_stays_on_disk(app: &mut TestAppContext) {
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime"),
    );
    let client = Arc::new(crate::daemon_client::MockDaemonClient::new());
    let managed = client.add_managed_worktree("/work/root/checkout", "wt-demo", "feat/demo");
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::new(rt.clone(), None, cx);
        page.section = Section::Workspaces;
        page.connect(client.clone(), cx);
        page
    });
    let view = &mut view;
    wait_loaded(&rt, &page, view, 1);
    let feedback_selector: &'static str =
        format!("settings-archive-feedback-{}", managed.id).leak();

    for (index, (message, expected)) in [
        (
            "Sessions archived, worktree archive incomplete: worktree is locked",
            "Sessions are archived and keep their history.",
        ),
        ("archive cancelled", "Archive cancelled."),
    ]
    .into_iter()
    .enumerate()
    {
        let expected_calls = index + 1;
        let response = client.hold_workspace_archive();
        page.update(view, |page, cx| {
            page.request_archive(&managed.id, cx);
            page.archive_hold_completed(cx);
        });
        let deadline = test_support::deadline();
        while client.workspace_archive_calls().len() < expected_calls {
            rt.block_on(tokio::task::yield_now());
            view.run_until_parked_with_frame();
            assert!(Instant::now() < deadline, "archive request did not start");
        }
        assert!(
            response
                .send(Err(crate::daemon_client::DaemonClientError::Rpc {
                    code: zaino_protocol::DOMAIN_ERROR,
                    message: message.to_owned(),
                    data: None,
                }))
                .is_ok()
        );
        wait_archive_idle(&rt, &page, view);
        page.read_with(view, |page, _| {
            let feedback = page
                .archive_feedback(&managed.id)
                .expect("failure feedback");
            assert!(feedback.contains(expected), "{feedback}");
            assert!(feedback.contains("/work/root/checkout"), "{feedback}");
            assert!(
                feedback.contains("The branch feat/demo stays."),
                "{feedback}"
            );
            assert!(page.model.workspaces().iter().any(|ws| ws.id == managed.id));
        });
        assert!(view.drawn_bounds(feedback_selector).is_some());
        assert!(
            rt.block_on(client.workspace_list())
                .expect("list")
                .workspaces
                .iter()
                .any(|ws| ws.id == managed.id)
        );
    }
}

fn script_event(
    operation: &str,
    event: zaino_protocol::ScriptOutputEvent,
) -> zaino_protocol::ScriptOutputNotification {
    zaino_protocol::ScriptOutputNotification {
        operation_id: operation.to_owned(),
        workspace_id: "ws\u{202e}".to_owned(),
        script: zaino_protocol::WorkspaceScript::Check,
        event,
    }
}

#[gpui::test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
fn parallel_and_silent_scripts_keep_their_own_card_and_cancel(app: &mut TestAppContext) {
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime"),
    );
    let client = Arc::new(crate::daemon_client::MockDaemonClient::new());
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::new(rt.clone(), None, cx);
        page.section = Section::Workspaces;
        page.connect(client.clone(), cx);
        page
    });
    let view = &mut view;
    view.simulate_resize(gpui::size(gpui::px(1200.0), gpui::px(4000.0)));
    page.update(view, |page, cx| {
        use zaino_protocol::ScriptOutputEvent::{Started, Stdout};
        page.apply_script_output(script_event("op-silent", Started), cx);
        page.apply_script_output(script_event("op-loud", Started), cx);
        for text in ["one\n", "two\u{1b}[2J\r\n"] {
            let event = Stdout {
                text: text.to_owned(),
            };
            page.apply_script_output(script_event("op-loud", event), cx);
        }
    });
    view.run_until_parked_with_frame();
    assert!(view.drawn_bounds("settings-script-run-op-silent").is_some());
    assert!(view.drawn_bounds("settings-script-run-op-loud").is_some());
    let cancel = view
        .drawn_bounds("settings-script-cancel-op-silent")
        .expect("cancel silent script");
    view.simulate_click(cancel.center(), gpui::Modifiers::default());
    let deadline = test_support::deadline();
    while client.workspace_cancel_calls().is_empty() {
        rt.block_on(tokio::task::yield_now());
        view.run_until_parked_with_frame();
        assert!(Instant::now() < deadline, "cancel request did not run");
    }
    assert_eq!(client.workspace_cancel_calls()[0].operation_id, "op-silent");
    page.read_with(view, |page, _| {
        let outputs: Vec<_> = page
            .script_runs
            .iter()
            .map(|run| (run.output.as_str(), run.cancel_requested))
            .collect();
        assert_eq!(outputs, [("", true), ("one\ntwo\u{1b}[2J\r\n", false)]);
    });
}

#[gpui::test]
fn script_output_scrolls_and_follows_the_last_line(app: &mut TestAppContext) {
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime"),
    );
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::new(rt.clone(), None, cx);
        page.section = Section::Workspaces;
        page
    });
    let view = &mut view;
    view.simulate_resize(gpui::size(gpui::px(1200.0), gpui::px(4000.0)));
    for chunk in 0..3 {
        page.update(view, |page, cx| {
            let text = (0..40).fold(String::new(), |text, line| {
                format!("{text}{chunk}:{line}\n")
            });
            let event = zaino_protocol::ScriptOutputEvent::Stdout { text };
            page.apply_script_output(script_event("op", event), cx);
        });
        view.run_until_parked_with_frame();
        view.update(|window, _| crate::ui::full_redraw(window));
        view.run_until_parked_with_frame();
        let output = view
            .drawn_bounds("settings-script-output")
            .expect("output box");
        let last = view
            .drawn_bounds("settings-script-output-end-op")
            .expect("last line");
        assert!(output.size.height <= gpui::px(200.0));
        assert!(
            last.top() >= output.top() && last.bottom() <= output.bottom(),
            "last line {last:?} is outside {output:?}"
        );
    }
}

#[gpui::test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
fn running_workspace_script_shows_output_exit_code_and_cancel(app: &mut TestAppContext) {
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime"),
    );
    let client = Arc::new(crate::daemon_client::MockDaemonClient::new());
    let workspace = rt
        .block_on(client.workspace_add(zaino_protocol::WorkspaceAddParams {
            path: "/work/repo".to_owned(),
            confirmed_common_dir: None,
        }))
        .expect("workspace")
        .workspace;
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::new(rt.clone(), None, cx);
        page.section = Section::Workspaces;
        page.connect(client.clone(), cx);
        page
    });
    let view = &mut view;
    wait_loaded(&rt, &page, view, 1);

    page.update(view, |page, cx| {
        page.apply_script_output(
            zaino_protocol::ScriptOutputNotification {
                operation_id: "workspace-op-1".to_owned(),
                workspace_id: workspace.id.clone(),
                script: zaino_protocol::WorkspaceScript::Check,
                event: zaino_protocol::ScriptOutputEvent::Stdout {
                    text: "check-started\n".to_owned(),
                },
            },
            cx,
        );
    });
    view.run_until_parked_with_frame();
    assert!(view.drawn_bounds("settings-script-card").is_some());
    assert!(view.drawn_bounds("settings-script-output").is_some());
    assert!(view.drawn_bounds("settings-script-status").is_some());
    let cancel = view
        .drawn_bounds("settings-script-cancel")
        .expect("cancel button");
    view.simulate_click(cancel.center(), gpui::Modifiers::default());
    let deadline = test_support::deadline();
    while client.workspace_cancel_calls().is_empty() {
        rt.block_on(tokio::task::yield_now());
        view.run_until_parked_with_frame();
        assert!(Instant::now() < deadline, "cancel request did not run");
    }
    assert_eq!(
        client.workspace_cancel_calls()[0].operation_id,
        "workspace-op-1"
    );
    page.read_with(view, |page, _| {
        let run = page.script_runs.first().expect("script run");
        assert_eq!(run.output, "check-started\n");
        assert!(
            page.script_runs
                .first()
                .is_some_and(|run| run.cancel_requested)
        );
    });

    page.update(view, |page, cx| {
        page.apply_script_output(
            zaino_protocol::ScriptOutputNotification {
                operation_id: "workspace-op-1".to_owned(),
                workspace_id: workspace.id.clone(),
                script: zaino_protocol::WorkspaceScript::Check,
                event: zaino_protocol::ScriptOutputEvent::Finished {
                    exit_code: Some(7),
                    error: None,
                },
            },
            cx,
        );
    });
    view.run_until_parked_with_frame();
    page.read_with(view, |page, _| {
        let run = page.script_runs.first().expect("script run");
        let finished = run.finished.as_ref().expect("finished");
        assert_eq!(finished.exit_code, Some(7));
        assert!(!run.cancel_requested);
    });
}

#[gpui::test]
fn preview_discard_preserves_scale_shortcut(app: &mut TestAppContext) {
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap(),
    );
    let (page, mut view) = app.add_window_view(|_, cx| SettingsPage::in_memory(rt, cx));
    view.run_until_parked_with_frame();
    let scale = view.drawn_bounds("ui-scale-125").unwrap();
    view.simulate_click(scale.center(), gpui::Modifiers::default());
    view.run_until_parked_with_frame();
    assert_eq!(page.read_with(&view, |p, _| p.ui_scale()), UiScale::Large);
    assert!(view.drawn_bounds("settings-save").is_some());
    page.update(&mut view, |p, cx| {
        p.toggle_reduce_motion(cx);
        p.set_ui_scale(UiScale::Medium, cx);
    });
    view.run_until_parked_with_frame();
    let discard = view.drawn_bounds("settings-discard").unwrap();
    view.simulate_click(discard.center(), gpui::Modifiers::default());
    view.run_until_parked_with_frame();
    assert_eq!(
        page.read_with(&view, |p, _| (p.ui_scale(), p.reduce_motion())),
        (UiScale::Medium, false)
    );
    assert!(view.drawn_bounds("settings-save").is_none());
}
