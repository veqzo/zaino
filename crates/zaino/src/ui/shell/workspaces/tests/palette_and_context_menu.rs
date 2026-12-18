use super::*;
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
    &mut VisualTestContext,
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
    let (shell, view) = app.add_window_view(|_, cx| {
        let fonts = FontFamilies {
            ui: ".SystemUIFont".into(),
            mono: ".SystemUIFont".into(),
        };
        ZainoShell::new_with_client(runtime.clone(), fonts, client.clone(), init, cx)
    });
    wait_for(&runtime, view, format!("session-{}", s1.id).leak());
    wait_for(&runtime, view, format!("session-{}", s2.id).leak());
    Ok((runtime, client, shell, view, s1.id, s2.id))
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
        runtime.block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
    }
}

#[gpui::test]
async fn palette_opens_filters_navigates_and_runs_or_closes(app: &mut TestAppContext) {
    let (runtime, _client, shell, view, _s1, s2) = two_workspace_fixture(app).await.unwrap();

    // Open with Cmd+K (macOS) / Ctrl+K (elsewhere).
    view.simulate_keystrokes(palette_shortcut());
    wait_for(&runtime, view, "palette-overlay");
    wait_for(&runtime, view, "palette-input");

    // Esc closes the palette.
    view.simulate_keystrokes("escape");
    view.run_until_parked();
    assert!(view.debug_bounds("palette-overlay").is_none());

    // Re-open, type to filter, move with Up/Down, and run with Enter.
    view.simulate_keystrokes(palette_shortcut());
    wait_for(&runtime, view, "palette-input");
    view.simulate_input("session");
    view.run_until_parked();

    // Matches: [0] New session, [1] Alpha session, [2] Beta session.
    wait_for(&runtime, view, "palette-item-2");
    assert!(view.debug_bounds("palette-item-3").is_none());
    view.simulate_keystrokes("down");
    view.simulate_keystrokes("down");
    view.simulate_keystrokes("up");
    view.simulate_keystrokes("down");
    view.simulate_keystrokes("enter");
    view.run_until_parked();

    assert!(view.debug_bounds("palette-overlay").is_none());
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
async fn context_menu_opens_by_right_click_shift_f10_and_menu_key(app: &mut TestAppContext) {
    let (runtime, _client, _shell, view, s1, _s2) = two_workspace_fixture(app).await.unwrap();
    let row_sel: &'static str = format!("session-{s1}").leak();
    let bounds = wait_for(&runtime, view, row_sel);

    // 1. Right-click opens context menu; Esc closes and returns focus to the row.
    view.simulate_mouse_down(bounds.center(), MouseButton::Right, Modifiers::default());
    view.simulate_mouse_up(bounds.center(), MouseButton::Right, Modifiers::default());
    wait_for(&runtime, view, "session-context-menu");
    view.simulate_keystrokes("escape");
    view.run_until_parked();
    assert!(view.debug_bounds("session-context-menu").is_none());

    // 2. Shift+F10 on focused row opens context menu.
    view.simulate_keystrokes("shift-f10");
    wait_for(&runtime, view, "session-context-menu");
    view.simulate_keystrokes("escape");
    view.run_until_parked();
    assert!(view.debug_bounds("session-context-menu").is_none());

    // 3. Menu key on focused row opens context menu.
    view.simulate_keystrokes("menu");
    wait_for(&runtime, view, "session-context-menu");
    view.simulate_keystrokes("escape");
    view.run_until_parked();
    assert!(view.debug_bounds("session-context-menu").is_none());
}

#[gpui::test]
async fn ctrl_or_cmd_click_opens_session_in_new_tab(app: &mut TestAppContext) {
    let (runtime, _client, shell, view, _s1, s2) = two_workspace_fixture(app).await.unwrap();
    let first_ws = shell.read_with(view, |shell, _| {
        shell.workspace_shell.model.current().unwrap().to_owned()
    });

    let row_sel: &'static str = format!("session-{s2}").leak();
    let bounds = wait_for(&runtime, view, row_sel);
    view.simulate_click(bounds.center(), primary_shortcut_modifiers());
    view.run_until_parked();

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
async fn context_menu_actions_open_copy_branch_and_archive_with_toast(app: &mut TestAppContext) {
    let (runtime, _client, shell, view, s1, s2) = two_workspace_fixture(app).await.unwrap();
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
    view.run_until_parked();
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
    view.run_until_parked();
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
    view.run_until_parked();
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
        view.run_until_parked();
        if view.debug_bounds(s1_sel).is_none() {
            break;
        }
        assert!(Instant::now() < deadline, "Session {s1} was not archived");
        runtime.block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
    }
    wait_for(&runtime, view, "ui-toast");
}
