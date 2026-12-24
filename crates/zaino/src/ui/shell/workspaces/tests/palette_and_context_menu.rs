use super::*;
use crate::ui::test_frames::DrawnBounds as _;
use gpui::{Entity, Modifiers, MouseButton, VisualTestContext};
use zaino_protocol::{HarnessKind, SessionCreateParams, WorkspaceAddParams};

fn primary_shortcut_modifiers() -> Modifiers {
    if cfg!(target_os = "macos") {
        Modifiers {
            platform: true,
            ..Modifiers::default()
        }
    } else {
        Modifiers {
            control: true,
            ..Modifiers::default()
        }
    }
}

fn palette_shortcut() -> &'static str {
    if cfg!(target_os = "macos") {
        "cmd-k"
    } else {
        "ctrl-k"
    }
}

async fn two_workspace_fixture(
    app: &mut TestAppContext,
) -> anyhow::Result<(
    Arc<tokio::runtime::Runtime>,
    Arc<MockDaemonClient>,
    Entity<ZainoShell>,
    VisualTestContext,
    String,
    String,
)> {
    let runtime = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?,
    );
    let client = Arc::new(MockDaemonClient::new());
    let ws1 = client
        .workspace_add(WorkspaceAddParams {
            path: "/work/project-one".into(),
            confirmed_common_dir: None,
        })
        .await?
        .workspace;
    let ws2 = client
        .workspace_add(WorkspaceAddParams {
            path: "/work/project-two".into(),
            confirmed_common_dir: None,
        })
        .await?
        .workspace;
    let s1 = client
        .session_create(SessionCreateParams {
            workspace_id: ws1.id.clone(),
            title: Some("Alpha session".into()),
            harness: HarnessKind::DEFAULT.as_str().to_owned(),
            role: None,
            model: None,
        })
        .await?
        .session;
    let s2 = client
        .session_create(SessionCreateParams {
            workspace_id: ws2.id.clone(),
            title: Some("Beta session".into()),
            harness: HarnessKind::DEFAULT.as_str().to_owned(),
            role: None,
            model: None,
        })
        .await?
        .session;
    let init = client.initialize().await?;
    let (shell, mut view) = app.add_window_view(|_, cx| {
        let fonts = FontFamilies {
            ui: ".SystemUIFont".into(),
            mono: ".SystemUIFont".into(),
        };
        ZainoShell::new_with_client(runtime.clone(), fonts, client.clone(), init, cx)
    });
    let view = &mut view;
    wait_for(&runtime, view, format!("session-{}", s1.id).leak());
    wait_for(&runtime, view, format!("session-{}", s2.id).leak());
    Ok((runtime, client, shell, view.clone(), s1.id, s2.id))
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
        runtime.block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
    }
}

#[gpui::test]
async fn palette_opens_filters_navigates_and_runs_or_closes(app: &mut TestAppContext) {
    let (runtime, _client, shell, mut view, _s1, s2) = two_workspace_fixture(app).await.unwrap();
    let view = &mut view;

    // Open with Cmd+K (macOS) / Ctrl+K (elsewhere).
    view.simulate_keystrokes(palette_shortcut());
    wait_for(&runtime, view, "palette-overlay");
    wait_for(&runtime, view, "palette-input");

    // Esc closes the palette.
    view.simulate_keystrokes("escape");
    view.run_until_parked_with_frame();
    assert!(view.drawn_bounds("palette-overlay").is_none());

    // Re-open, type to filter, move with Up/Down, and run with Enter.
    view.simulate_keystrokes(palette_shortcut());
    wait_for(&runtime, view, "palette-input");
    view.simulate_input("session");
    view.run_until_parked_with_frame();

    // Matches: [0] New session, [1] Alpha session, [2] Beta session.
    wait_for(&runtime, view, "palette-item-2");
    assert!(view.drawn_bounds("palette-item-3").is_none());
    view.simulate_keystrokes("down");
    view.simulate_keystrokes("down");
    view.simulate_keystrokes("up");
    view.simulate_keystrokes("down");
    view.simulate_keystrokes("enter");
    view.run_until_parked_with_frame();

    assert!(view.drawn_bounds("palette-overlay").is_none());
    shell.read_with(view, |shell, _| {
        assert_eq!(
            shell
                .workspace_shell
                .model
                .active()
                .and_then(Tab::session_id),
            Some(s2.as_str())
        );
    });
}

#[gpui::test]
async fn palette_names_untitled_session_like_sidebar_and_finds_it_by_id(app: &mut TestAppContext) {
    let runtime = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap(),
    );
    let client = Arc::new(MockDaemonClient::new());
    let workspace = client
        .workspace_add(WorkspaceAddParams {
            path: "/work/untitled".into(),
            confirmed_common_dir: None,
        })
        .await
        .unwrap()
        .workspace;
    let session = client
        .session_create(SessionCreateParams {
            workspace_id: workspace.id.clone(),
            title: None,
            harness: HarnessKind::DEFAULT.as_str().to_owned(),
            role: None,
            model: None,
        })
        .await
        .unwrap()
        .session;
    let session_id = session.id.clone();
    let init = client.initialize().await.unwrap();
    let (shell, mut view) = app.add_window_view(|_, cx| {
        let fonts = FontFamilies {
            ui: ".SystemUIFont".into(),
            mono: ".SystemUIFont".into(),
        };
        ZainoShell::new_with_client(runtime.clone(), fonts, client.clone(), init, cx)
    });
    let view = &mut view;
    wait_for(&runtime, view, format!("session-{session_id}").leak());

    // The sidebar shows the Session ID as the name of an untitled Session.
    // The palette must show and find that same name.
    view.simulate_keystrokes(palette_shortcut());
    wait_for(&runtime, view, "palette-input");
    view.simulate_input(&session_id);
    view.run_until_parked_with_frame();
    wait_for(&runtime, view, "palette-item-0");
    assert!(view.drawn_bounds("palette-item-1").is_none());
    view.simulate_keystrokes("enter");
    view.run_until_parked_with_frame();

    assert!(view.drawn_bounds("palette-overlay").is_none());
    shell.read_with(view, |shell, _| {
        assert_eq!(
            shell
                .workspace_shell
                .model
                .active()
                .and_then(Tab::session_id),
            Some(session_id.as_str())
        );
    });
}

#[gpui::test]
async fn context_menu_opens_by_right_click_shift_f10_and_menu_key(app: &mut TestAppContext) {
    let (runtime, _client, _shell, mut view, s1, _s2) = two_workspace_fixture(app).await.unwrap();
    let view = &mut view;
    let row_sel: &'static str = format!("session-{s1}").leak();
    let bounds = wait_for(&runtime, view, row_sel);

    // 1. Right-click opens context menu; Esc closes and returns focus to the row.
    view.simulate_mouse_down(bounds.center(), MouseButton::Right, Modifiers::default());
    view.simulate_mouse_up(bounds.center(), MouseButton::Right, Modifiers::default());
    wait_for(&runtime, view, "session-context-menu");
    view.simulate_keystrokes("escape");
    view.run_until_parked_with_frame();
    assert!(view.drawn_bounds("session-context-menu").is_none());

    // 2. Shift+F10 on focused row opens context menu.
    view.simulate_keystrokes("shift-f10");
    wait_for(&runtime, view, "session-context-menu");
    view.simulate_keystrokes("escape");
    view.run_until_parked_with_frame();
    assert!(view.drawn_bounds("session-context-menu").is_none());

    // 3. Menu key on focused row opens context menu.
    view.simulate_keystrokes("menu");
    wait_for(&runtime, view, "session-context-menu");
    view.simulate_keystrokes("escape");
    view.run_until_parked_with_frame();
    assert!(view.drawn_bounds("session-context-menu").is_none());
}

#[gpui::test]
async fn keyboard_context_menu_opens_at_focused_row_far_down_and_stays_in_window(
    app: &mut TestAppContext,
) {
    let runtime = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap(),
    );
    let client = Arc::new(MockDaemonClient::new());
    let workspace = client
        .workspace_add(WorkspaceAddParams {
            path: "/work/long-list".into(),
            confirmed_common_dir: None,
        })
        .await
        .unwrap()
        .workspace;
    let mut sessions = Vec::new();
    for index in 0..40 {
        let session = client
            .session_create(SessionCreateParams {
                workspace_id: workspace.id.clone(),
                title: Some(format!("Long list session {index}")),
                harness: HarnessKind::DEFAULT.as_str().to_owned(),
                role: None,
                model: None,
            })
            .await
            .unwrap()
            .session;
        sessions.push(session);
    }
    // The sidebar orders Sessions by the number in their ID.
    sessions.sort_by_key(|session| {
        session
            .id
            .rsplit('-')
            .next()
            .and_then(|number| number.parse::<u64>().ok())
    });
    let target = sessions[30].id.clone();
    let first_selector: &'static str = format!("session-{}", sessions[0].id).leak();
    let row_selector: &'static str = format!("session-{target}").leak();
    let init = client.initialize().await.unwrap();
    let (shell, mut view) = app.add_window_view(|_, cx| {
        let fonts = FontFamilies {
            ui: ".SystemUIFont".into(),
            mono: ".SystemUIFont".into(),
        };
        ZainoShell::new_with_client(runtime.clone(), fonts, client.clone(), init, cx)
    });
    let view = &mut view;
    view.simulate_resize(gpui::size(gpui::px(1280.0), gpui::px(800.0)));
    view.update(|_, cx| cx.set_reduce_motion(true));
    wait_for(&runtime, view, first_selector);
    let tree = wait_for(&runtime, view, "scrollbar-workspace-tree");

    // Scroll until the target row, far down in the list, is near the middle of
    // the window. Its bounds must follow the scroll position.
    let mut row_bounds = None;
    for _ in 0..200 {
        view.run_until_parked_with_frame();
        if let Some(bounds) = view.drawn_bounds(row_selector)
            && bounds.top() >= gpui::px(160.0)
            && bounds.bottom() <= gpui::px(500.0)
        {
            row_bounds = Some(bounds);
            break;
        }
        view.simulate_event(gpui::ScrollEvent {
            position: tree.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.0), gpui::px(-40.0))),
            ..Default::default()
        });
        view.run_until_parked_with_frame();
    }
    assert!(
        row_bounds.is_some(),
        "the target row did not scroll into view"
    );

    let focus = shell.read_with(view, |shell, _| {
        shell
            .workspace_shell
            .session_focus
            .get(&target)
            .cloned()
            .unwrap()
    });
    view.update(|window, cx| window.focus(&focus, cx));
    view.run_until_parked_with_frame();
    let row_bounds = view.drawn_bounds(row_selector).unwrap();

    view.simulate_keystrokes("shift-f10");
    let menu = wait_for(&runtime, view, "session-context-menu");
    let viewport = view.update(|window, _| window.viewport_size());
    assert!(menu.left() >= gpui::px(8.0), "{menu:?}");
    assert!(menu.top() >= gpui::px(8.0), "{menu:?}");
    assert!(menu.right() <= viewport.width - gpui::px(8.0), "{menu:?}");
    assert!(menu.bottom() <= viewport.height - gpui::px(8.0), "{menu:?}");
    assert_eq!(menu.left(), row_bounds.left(), "{menu:?} {row_bounds:?}");
    assert_eq!(menu.top(), row_bounds.top(), "{menu:?} {row_bounds:?}");
    view.simulate_keystrokes("escape");
    view.run_until_parked_with_frame();
    assert!(view.drawn_bounds("session-context-menu").is_none());

    view.simulate_keystrokes("menu");
    let menu = wait_for(&runtime, view, "session-context-menu");
    assert_eq!(menu.left(), row_bounds.left(), "{menu:?} {row_bounds:?}");
    assert_eq!(menu.top(), row_bounds.top(), "{menu:?} {row_bounds:?}");
    view.simulate_keystrokes("escape");
    view.run_until_parked_with_frame();

    // Right-click still opens at the pointer.
    let pointer = row_bounds.center();
    view.simulate_mouse_down(pointer, MouseButton::Right, Modifiers::default());
    view.simulate_mouse_up(pointer, MouseButton::Right, Modifiers::default());
    let menu = wait_for(&runtime, view, "session-context-menu");
    assert_eq!(menu.origin, pointer, "{menu:?} {pointer:?}");
    view.simulate_keystrokes("escape");
    view.run_until_parked_with_frame();
}

#[gpui::test]
async fn ctrl_or_cmd_click_opens_session_in_new_tab(app: &mut TestAppContext) {
    let (runtime, _client, shell, mut view, _s1, s2) = two_workspace_fixture(app).await.unwrap();
    let view = &mut view;
    let first_ws = shell.read_with(view, |shell, _| {
        shell.workspace_shell.model.current().unwrap().to_owned()
    });

    let row_sel: &'static str = format!("session-{s2}").leak();
    let bounds = wait_for(&runtime, view, row_sel);
    view.simulate_click(bounds.center(), primary_shortcut_modifiers());
    view.run_until_parked_with_frame();

    shell.read_with(view, |shell, _| {
        assert_eq!(
            shell.workspace_shell.model.current(),
            Some(first_ws.as_str())
        );
        assert_eq!(
            shell
                .workspace_shell
                .model
                .active()
                .and_then(Tab::session_id),
            Some(s2.as_str())
        );
    });
}

#[gpui::test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
async fn context_menu_actions_open_copy_branch_and_archive_with_toast(app: &mut TestAppContext) {
    let (runtime, _client, shell, mut view, s1, s2) = two_workspace_fixture(app).await.unwrap();
    let view = &mut view;
    let first_ws = shell.read_with(view, |shell, _| {
        shell.workspace_shell.model.current().unwrap().to_owned()
    });

    // Open in new tab from context menu.
    let s2_sel: &'static str = format!("session-{s2}").leak();
    let s2_bounds = wait_for(&runtime, view, s2_sel);
    view.simulate_mouse_down(s2_bounds.center(), MouseButton::Right, Modifiers::default());
    view.simulate_mouse_up(s2_bounds.center(), MouseButton::Right, Modifiers::default());
    let item = wait_for(&runtime, view, "context-menu-open-new-tab");
    view.simulate_click(item.center(), Modifiers::default());
    view.run_until_parked_with_frame();
    shell.read_with(view, |shell, _| {
        assert_eq!(
            shell.workspace_shell.model.current(),
            Some(first_ws.as_str())
        );
        assert_eq!(
            shell
                .workspace_shell
                .model
                .active()
                .and_then(Tab::session_id),
            Some(s2.as_str())
        );
    });

    // Open in own workspace from context menu.
    view.simulate_mouse_down(s2_bounds.center(), MouseButton::Right, Modifiers::default());
    view.simulate_mouse_up(s2_bounds.center(), MouseButton::Right, Modifiers::default());
    let open_item = wait_for(&runtime, view, "context-menu-open");
    view.simulate_click(open_item.center(), Modifiers::default());
    view.run_until_parked_with_frame();
    shell.read_with(view, |shell, _| {
        assert_ne!(
            shell.workspace_shell.model.current(),
            Some(first_ws.as_str())
        );
        assert_eq!(
            shell
                .workspace_shell
                .model
                .active()
                .and_then(Tab::session_id),
            Some(s2.as_str())
        );
    });

    // Copy branch name from context menu.
    view.simulate_mouse_down(s2_bounds.center(), MouseButton::Right, Modifiers::default());
    view.simulate_mouse_up(s2_bounds.center(), MouseButton::Right, Modifiers::default());
    let copy_item = wait_for(&runtime, view, "context-menu-copy-branch");
    view.simulate_click(copy_item.center(), Modifiers::default());
    view.run_until_parked_with_frame();
    let toast = wait_for(&runtime, view, "ui-toast");
    assert!(toast.size.width > gpui::px(0.0));

    // Archive from context menu shows a toast.
    let s1_sel: &'static str = format!("session-{s1}").leak();
    let s1_bounds = wait_for(&runtime, view, s1_sel);
    view.simulate_mouse_down(s1_bounds.center(), MouseButton::Right, Modifiers::default());
    view.simulate_mouse_up(s1_bounds.center(), MouseButton::Right, Modifiers::default());
    let archive_item = wait_for(&runtime, view, "context-menu-archive");
    view.simulate_click(archive_item.center(), Modifiers::default());
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        view.run_until_parked_with_frame();
        if view.drawn_bounds(s1_sel).is_none() {
            break;
        }
        assert!(Instant::now() < deadline, "Session {s1} was not archived");
        runtime.block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
    }
    wait_for(&runtime, view, "ui-toast");
}

#[gpui::test]
async fn palette_restores_previous_focus_on_close(app: &mut TestAppContext) {
    let (runtime, _client, shell, mut view, s1, _s2) = two_workspace_fixture(app).await.unwrap();
    let view = &mut view;
    let row_sel: &'static str = format!("session-{s1}").leak();
    wait_for(&runtime, view, row_sel);

    // Focus the session row explicitly, then open and close the palette with Esc.
    let session_focus = shell.read_with(view, |shell, _| {
        shell
            .workspace_shell
            .session_focus
            .get(&s1)
            .cloned()
            .unwrap()
    });
    view.update(|window, cx| {
        window.focus(&session_focus, cx);
    });
    view.run_until_parked_with_frame();
    assert!(view.update(|window, _| session_focus.is_focused(window)));

    view.simulate_keystrokes(palette_shortcut());
    wait_for(&runtime, view, "palette-input");
    view.simulate_keystrokes("escape");
    view.run_until_parked_with_frame();

    assert!(view.drawn_bounds("palette-overlay").is_none());
    assert!(
        view.update(|window, _| session_focus.is_focused(window)),
        "expected focus to return to the previously focused session row"
    );
}

#[gpui::test]
async fn palette_blocks_shell_shortcuts_and_tab_escape(app: &mut TestAppContext) {
    let (runtime, _client, shell, mut view, _s1, _s2) = two_workspace_fixture(app).await.unwrap();
    let view = &mut view;
    let new_session_shortcut = if cfg!(target_os = "macos") {
        "cmd-n"
    } else {
        "ctrl-n"
    };

    view.simulate_keystrokes(palette_shortcut());
    wait_for(&runtime, view, "palette-input");

    // Ctrl/Cmd+N must not open a NewSession tab while the palette is open.
    view.simulate_keystrokes(new_session_shortcut);
    view.run_until_parked_with_frame();
    shell.read_with(view, |shell, _| {
        assert!(
            !shell
                .workspace_shell
                .model
                .tabs()
                .contains(&Tab::NewSession),
            "Ctrl/Cmd+N must not open NewSession tab behind open palette"
        );
    });

    // Tab and Shift+Tab must keep focus inside the palette.
    let palette_focus =
        shell.read_with(view, |shell, cx| shell.palette_view.read(cx).focus.clone());
    assert!(view.update(|window, _| palette_focus.is_focused(window)));
    view.simulate_keystrokes("tab");
    view.run_until_parked_with_frame();
    assert!(
        view.update(|window, _| palette_focus.is_focused(window)),
        "Tab must not move focus out of the open palette"
    );
    view.simulate_keystrokes("shift-tab");
    view.run_until_parked_with_frame();
    assert!(
        view.update(|window, _| palette_focus.is_focused(window)),
        "Shift+Tab must not move focus out of the open palette"
    );

    // Ctrl/Cmd+K still closes the palette.
    view.simulate_keystrokes(palette_shortcut());
    view.run_until_parked_with_frame();
    assert!(view.drawn_bounds("palette-overlay").is_none());
}

#[gpui::test]
async fn palette_orders_sessions_by_id_number(app: &mut TestAppContext) {
    let runtime = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap(),
    );
    let client = Arc::new(MockDaemonClient::new());
    let workspace = client
        .workspace_add(WorkspaceAddParams {
            path: "/work/numbered-palette".into(),
            confirmed_common_dir: None,
        })
        .await
        .unwrap()
        .workspace;
    for _ in 0..10 {
        client
            .session_create(SessionCreateParams {
                workspace_id: workspace.id.clone(),
                title: None,
                harness: HarnessKind::DEFAULT.as_str().to_owned(),
                role: None,
                model: None,
            })
            .await
            .unwrap();
    }
    let init = client.initialize().await.unwrap();
    let (shell, mut view) = app.add_window_view(|_, cx| {
        let fonts = FontFamilies {
            ui: ".SystemUIFont".into(),
            mono: ".SystemUIFont".into(),
        };
        ZainoShell::new_with_client(runtime.clone(), fonts, client.clone(), init, cx)
    });
    let view = &mut view;
    wait_for(&runtime, view, "session-sess-10");

    view.simulate_keystrokes(palette_shortcut());
    wait_for(&runtime, view, "palette-input");
    view.simulate_input("sess-");
    view.run_until_parked_with_frame();
    wait_for(&runtime, view, "palette-item-6");
    assert!(view.drawn_bounds("palette-item-7").is_none());
    view.simulate_keystrokes("down");
    view.simulate_keystrokes("enter");
    view.run_until_parked_with_frame();

    assert!(view.drawn_bounds("palette-overlay").is_none());
    shell.read_with(view, |shell, _| {
        assert_eq!(
            shell
                .workspace_shell
                .model
                .active()
                .and_then(Tab::session_id),
            Some("sess-2")
        );
    });
}
