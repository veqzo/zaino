use super::*;
use crate::daemon_client::DaemonNotification;
use crate::model::progress::now_epoch_ms;
use crate::ui::test_frames::DrawnBounds as _;
use gpui::{Entity, Modifiers, MouseButton, TestBackgroundExecutorExt as _, VisualTestContext};
use zaino_protocol::{
    HarnessKind, SessionArchiveParams, SessionCreateParams, SessionStateKind, WorkspaceAddParams,
};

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

#[gpui::test]
async fn palette_focus_ring_follows_the_card_corners(app: &mut TestAppContext) {
    let (runtime, _client, _shell, mut view, _s1, _s2) = two_workspace_fixture(app).await.unwrap();
    let view = &mut view;
    open_palette(&runtime, view);
    wait_for(&runtime, view, "palette-input");
    view.background_executor()
        .advance_clock(Duration::from_millis(220));
    view.update(|window, _| crate::ui::full_redraw(window));
    view.run_until_parked_with_frame();
    let input = wait_for(&runtime, view, "palette-input");
    let card = wait_for(&runtime, view, "palette-card");
    let scale = view.update(|window, _| window.scale_factor());
    let input_scaled = input.scale(scale);
    let card_scaled = card.scale(scale);
    let near = |left: f32, right: f32| (left - right).abs() <= 0.6;
    let quads = view.update(|window, _| window.painted_quads());
    let card_quad = quads
        .iter()
        .filter(|quad| {
            quad.background == gpui::Background::from(crate::theme::colors::BG_RAISED.to_hsla())
                && near(quad.bounds.left().as_f32(), card_scaled.left().as_f32())
                && near(quad.bounds.right().as_f32(), card_scaled.right().as_f32())
                && near(quad.bounds.top().as_f32(), card_scaled.top().as_f32())
                && near(quad.bounds.bottom().as_f32(), card_scaled.bottom().as_f32())
        })
        .max_by(|left, right| {
            left.corner_radii
                .top_left
                .as_f32()
                .total_cmp(&right.corner_radii.top_left.as_f32())
        })
        .expect("palette card quad");
    let ring = quads
        .iter()
        .find(|quad| {
            quad.border_color == crate::theme::colors::ACCENT.to_hsla()
                && near(quad.bounds.left().as_f32(), input_scaled.left().as_f32())
                && near(quad.bounds.right().as_f32(), input_scaled.right().as_f32())
                && near(quad.bounds.top().as_f32(), input_scaled.top().as_f32())
                && near(
                    quad.bounds.bottom().as_f32(),
                    input_scaled.bottom().as_f32(),
                )
        })
        .expect("palette input focus ring");
    assert!(
        near(
            ring.corner_radii.top_left.as_f32(),
            card_quad.corner_radii.top_left.as_f32()
        ),
        "focus ring top left corner is square: ring {:?}, card {:?}",
        ring.corner_radii,
        card_quad.corner_radii
    );
    assert!(
        near(
            ring.corner_radii.top_right.as_f32(),
            card_quad.corner_radii.top_right.as_f32()
        ),
        "focus ring top right corner is square: ring {:?}, card {:?}",
        ring.corner_radii,
        card_quad.corner_radii
    );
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
async fn palette_keeps_matching_sessions_visible_when_many_actions_match(app: &mut TestAppContext) {
    let (runtime, _, _, mut view, _, _) = two_workspace_fixture(app).await.unwrap();
    open_palette(&runtime, &mut view);
    view.simulate_input("e");
    view.run_until_parked_with_frame();

    let mut visible = |title: &str| {
        (0..7).any(|index| {
            let selector: &'static str = format!("palette-title-{index}-{title}").leak();
            view.drawn_bounds(selector).is_some()
        })
    };
    assert!(visible("Alpha session"), "matching Session was cut");
    assert!(visible("Beta session"), "matching Session was cut");
}

#[gpui::test]
async fn palette_keeps_newly_archived_session_before_list_refresh(app: &mut TestAppContext) {
    let (runtime, _, _, mut view, id, _) = two_workspace_fixture(app).await.unwrap();
    let row = wait_for(&runtime, &mut view, format!("session-{id}").leak());
    view.simulate_mouse_down(row.center(), MouseButton::Right, Modifiers::default());
    view.simulate_mouse_up(row.center(), MouseButton::Right, Modifiers::default());
    let archive = wait_for(&runtime, &mut view, "context-menu-archive");
    view.simulate_click(archive.center(), Modifiers::default());
    wait_for(&runtime, &mut view, "ui-toast");
    open_palette(&runtime, &mut view);
    view.simulate_input("Alpha");
    view.run_until_parked_with_frame();
    assert!(
        view.drawn_bounds("palette-meta-0-Archived · project-one")
            .is_some()
    );
}

#[gpui::test]
async fn palette_opens_archived_history(app: &mut TestAppContext) {
    let runtime = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap(),
    );
    let client = Arc::new(MockDaemonClient::new());
    let ids = add_workspace_sessions(
        &client,
        "/work/checkout",
        &[("Review", SessionStateKind::Idle, 1)],
    )
    .await
    .unwrap();
    client.record_session_event(zaino_protocol::SessionEventEnvelope {
        session_id: ids[0].clone(),
        seq: 1,
        timestamp_ms: 0,
        event: zaino_protocol::SessionEventKind::PromptSubmitted {
            text: "Invisible body".into(),
            prompt_id: None,
        },
    });
    client
        .session_archive(SessionArchiveParams {
            session_id: ids[0].clone(),
        })
        .await
        .unwrap();
    let permission = |seq| zaino_protocol::SessionEventEnvelope {
        session_id: ids[0].clone(),
        seq,
        timestamp_ms: 0,
        event: zaino_protocol::SessionEventKind::PermissionRequested {
            request_id: format!("stale-{seq}"),
            tool_call_id: None,
            title: "Run cargo test".into(),
            policy_files: Vec::new(),
            options: vec![zaino_protocol::PermissionOptionDto {
                option_id: "once".into(),
                name: "Allow once".into(),
                kind: "allow_once".into(),
            }],
        },
    };
    client.record_session_event(permission(2));
    client.set_session_state(&ids[0], SessionStateKind::NeedsYou);
    let (_, _, mut view) = launch_two_daemons(
        app,
        runtime.clone(),
        client.clone(),
        Arc::new(MockDaemonClient::new()),
    )
    .await
    .unwrap();
    assert!(
        view.drawn_bounds(format!("session-{}", ids[0]).leak())
            .is_none()
    );
    open_palette(&runtime, &mut view);
    assert!(view.drawn_bounds("palette-title-0-Review").is_none());
    view.simulate_input("main");
    view.run_until_parked_with_frame();
    assert!(view.drawn_bounds("palette-title-0-Review").is_some());
    assert!(
        view.drawn_bounds("palette-meta-0-Archived · checkout")
            .is_some()
    );
    assert_eq!(
        client.session_subscribe_calls(),
        Vec::<zaino_protocol::SessionSubscribeParams>::new()
    );
    view.simulate_keystrokes("enter");
    wait_for(&runtime, &mut view, "session-user-1");
    assert!(view.drawn_bounds("session-composer").is_none());
    runtime.block_on(tokio::task::yield_now());
    let reported = client
        .progress_shown_calls()
        .iter()
        .any(|ids| !ids.is_empty());
    let actionable = view.drawn_bounds("session-permission-card-2").is_some();
    assert_eq!((reported, actionable), (false, false));
    client.emit_notification(DaemonNotification::SessionEvent(permission(3)));
    view.run_until_parked_with_frame();
    assert!(view.drawn_bounds("session-permission-card-3").is_none());
}

#[gpui::test]
async fn palette_matches_search_metadata(app: &mut TestAppContext) {
    let runtime = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap(),
    );
    let client = Arc::new(MockDaemonClient::new());
    client.announce_list_changes();
    add_workspace_sessions(
        &client,
        "/work/checkout",
        &[("Review", SessionStateKind::Idle, 1)],
    )
    .await
    .unwrap();
    let mut list = client
        .session_list(zaino_protocol::SessionListParams::default())
        .await
        .unwrap();
    list.sessions[0].branch = Some("fix/Navigation".into());
    list.sessions[0].project = Some("Atlas".into());
    client.hold_session_list().send(Ok(list)).unwrap();
    let (_, _, mut view) = launch_two_daemons(
        app,
        runtime.clone(),
        client.clone(),
        Arc::new(MockDaemonClient::new()),
    )
    .await
    .unwrap();
    for query in ["FIX/nav", "atlAS"] {
        open_palette(&runtime, &mut view);
        view.simulate_input(query);
        view.run_until_parked_with_frame();
        assert!(
            view.drawn_bounds("palette-title-0-Review").is_some(),
            "{query}"
        );
        view.simulate_keystrokes("escape");
        view.run_until_parked_with_frame();
    }
    assert_eq!(
        client.session_subscribe_calls(),
        Vec::<zaino_protocol::SessionSubscribeParams>::new()
    );
}

#[gpui::test]
async fn palette_workspace_name_follows_short_session_title(app: &mut TestAppContext) {
    let (runtime, _client, _shell, mut view, _s1, _s2) = two_workspace_fixture(app).await.unwrap();
    let view = &mut view;
    view.simulate_keystrokes(palette_shortcut());
    wait_for(&runtime, view, "palette-input");
    let row = wait_for(&runtime, view, "palette-item-0");
    let title = wait_for(&runtime, view, "palette-title-0-Alpha session");
    let workspace = wait_for(&runtime, view, "palette-workspace-0-project-one");

    // The Workspace name stands directly after a short title, not at the row edge.
    let title_span = workspace.left() - title.left();
    assert!(
        title_span < gpui::px(200.0),
        "workspace {workspace:?} is far from short title {title:?} in row {row:?}"
    );
    let gap = workspace.left() - title.right();
    assert!(
        gap >= gpui::px(6.0) && gap <= gpui::px(10.0),
        "workspace gap {gap:?} is not 8px: {workspace:?} {title:?}"
    );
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
    // The scrollbar thumb is in the right gutter, so wheel over the list itself.
    wait_for(&runtime, view, "scrollbar-workspace-tree");
    let list_point = wait_for(&runtime, view, first_selector).center();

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
            position: list_point,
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

fn expected_shortcut(key: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("⌘{key}")
    } else {
        format!("Ctrl+{key}")
    }
}

async fn add_workspace_sessions(
    client: &MockDaemonClient,
    path: &str,
    sessions: &[(&str, SessionStateKind, u64)],
) -> anyhow::Result<Vec<String>> {
    let workspace = client
        .workspace_add(WorkspaceAddParams {
            path: path.into(),
            confirmed_common_dir: None,
        })
        .await?
        .workspace;
    let mut ids = Vec::with_capacity(sessions.len());
    for (title, state, updated_at_ms) in sessions {
        let session = client
            .session_create(SessionCreateParams {
                workspace_id: workspace.id.clone(),
                title: Some((*title).into()),
                harness: HarnessKind::DEFAULT.as_str().to_owned(),
                role: None,
                model: None,
            })
            .await?
            .session;
        client.set_session_state(&session.id, *state);
        client.set_session_updated_at_ms(&session.id, *updated_at_ms);
        ids.push(session.id);
    }
    Ok(ids)
}

#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
async fn launch_two_daemons(
    app: &mut TestAppContext,
    runtime: Arc<tokio::runtime::Runtime>,
    local: Arc<MockDaemonClient>,
    remote: Arc<MockDaemonClient>,
) -> anyhow::Result<(Entity<ZainoShell>, Entity<ZainoShell>, VisualTestContext)> {
    let local_init = local.initialize().await?;
    let remote_init = remote.initialize().await?;
    let (shell, mut view) = app.add_window_view(|_, cx| {
        let fonts = FontFamilies {
            ui: ".SystemUIFont".into(),
            mono: ".SystemUIFont".into(),
        };
        let mut shell =
            ZainoShell::new_with_client(runtime.clone(), fonts.clone(), local, local_init, cx);
        let peer = cx.new(|cx| {
            let page = cx.new(|cx| crate::ui::views::SettingsPage::new(runtime.clone(), None, cx));
            let mut peer = ZainoShell::build(runtime.clone(), fonts, page, cx);
            peer.daemon = crate::model::workspaces::DaemonId(Some("remote".into()));
            peer.state.navigate(NavRoute::Workspace);
            peer.attach_daemon(remote, remote_init, None, cx);
            peer
        });
        shell.set_remotes(vec![("Remote".into(), peer.clone())], cx);
        shell
    });
    view.update(|_, cx| cx.set_reduce_motion(true));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        view.run_until_parked_with_frame();
        let ready = shell.read_with(&view, |shell, cx| {
            let local_ready = shell
                .workspace_shell
                .model
                .entity
                .as_ref()
                .is_some_and(|model| model.read(cx).lists_loaded());
            let remote_ready = shell.remotes.first().is_some_and(|peer| {
                let peer = peer.read(cx);
                peer.workspace_shell
                    .model
                    .entity
                    .as_ref()
                    .is_some_and(|model| model.read(cx).lists_loaded())
            });
            local_ready && remote_ready
        });
        if ready {
            break;
        }
        assert!(Instant::now() < deadline, "both Daemon lists did not load");
        runtime.block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
    }
    view.run_until_parked_with_frame();
    let remote_shell = shell.read_with(&view, |shell, _| shell.remotes[0].clone());
    Ok((shell, remote_shell, view))
}

fn open_palette(runtime: &Arc<tokio::runtime::Runtime>, view: &mut VisualTestContext) {
    view.simulate_keystrokes(palette_shortcut());
    wait_for(runtime, view, "palette-input");
}

#[gpui::test]
async fn palette_groups_show_needs_you_recent_and_actions_across_daemons(app: &mut TestAppContext) {
    let runtime = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap(),
    );
    let local = Arc::new(MockDaemonClient::new());
    let remote = Arc::new(MockDaemonClient::new());
    let now = now_epoch_ms();
    add_workspace_sessions(
        &local,
        "/work/local-one",
        &[
            ("Local waiting", SessionStateKind::NeedsYou, now - 180_000),
            ("Local error", SessionStateKind::Error, now - 120_000),
            ("Local old", SessionStateKind::Idle, now - 600_000),
        ],
    )
    .await
    .unwrap();
    let remote_ids = add_workspace_sessions(
        &remote,
        "/work/remote-one",
        &[
            ("Remote waiting", SessionStateKind::NeedsYou, now - 60_000),
            ("Remote recent newest", SessionStateKind::Idle, now - 10_000),
            ("Remote old two", SessionStateKind::Idle, now - 240_000),
            ("Remote old three", SessionStateKind::Idle, now - 300_000),
            ("Remote old four", SessionStateKind::Idle, now - 360_000),
            ("Remote old five", SessionStateKind::Idle, now - 420_000),
        ],
    )
    .await
    .unwrap();
    let remote_waiting = remote_ids[0].clone();
    let (shell, remote_shell, mut view) = launch_two_daemons(app, runtime.clone(), local, remote)
        .await
        .unwrap();
    open_palette(&runtime, &mut view);

    for selector in [
        "palette-group-needs-you",
        "palette-group-recent",
        "palette-group-actions",
    ] {
        wait_for(&runtime, &mut view, selector);
    }
    for (index, title) in [
        (0, "Remote waiting"),
        (1, "Local waiting"),
        (2, "Remote recent newest"),
        (3, "Local error"),
        (4, "Remote old two"),
        (5, "Remote old three"),
        (6, "Remote old four"),
        (7, "New session"),
        (8, "Agent config"),
        (9, "Effective config"),
        (10, "Skill packages"),
        (11, "Lineups"),
        (12, "Triggers"),
        (13, "Settings"),
        (14, "Toggle panel"),
        (15, "Add Daemon"),
    ] {
        let selector: &'static str = format!("palette-title-{index}-{title}").leak();
        wait_for(&runtime, &mut view, selector);
    }
    for selector in [
        "palette-workspace-0-remote-one",
        "palette-workspace-1-local-one",
        "palette-workspace-2-remote-one",
        "palette-workspace-3-local-one",
        "palette-meta-0-Allow?",
        "palette-meta-1-Allow?",
        "palette-meta-2-just now",
        "palette-meta-3-2 min ago",
        "palette-meta-4-4 min ago",
        "palette-meta-5-5 min ago",
        "palette-meta-6-6 min ago",
        "palette-shortcut-7",
        "palette-shortcut-14",
    ] {
        wait_for(&runtime, &mut view, selector);
    }
    let shortcut_n: &'static str =
        format!("palette-shortcut-label-{}", expected_shortcut("N")).leak();
    wait_for(&runtime, &mut view, shortcut_n);
    let shortcut_b: &'static str =
        format!("palette-shortcut-label-{}", expected_shortcut("B")).leak();
    wait_for(&runtime, &mut view, shortcut_b);
    assert!(view.drawn_bounds("palette-shortcut-8").is_none());
    assert!(view.drawn_bounds("palette-shortcut-13").is_none());
    assert!(view.drawn_bounds("palette-item-16").is_none());

    // Enter on the first row opens a Session from the other Daemon.
    view.simulate_keystrokes("enter");
    view.run_until_parked_with_frame();
    shell.read_with(&view, |shell, _| {
        assert!(shell.selected_remote.is_some());
    });
    remote_shell.read_with(&view, |remote, _| {
        assert_eq!(
            remote.workspace_shell.model.active(),
            Some(&Tab::Session(remote_waiting))
        );
    });
}

#[gpui::test]
async fn palette_needs_you_has_no_limit_and_hides_empty_recent_group(app: &mut TestAppContext) {
    let runtime = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap(),
    );
    let local = Arc::new(MockDaemonClient::new());
    let remote = Arc::new(MockDaemonClient::new());
    let now = now_epoch_ms();
    add_workspace_sessions(
        &local,
        "/work/local-wait",
        &[
            ("Local wait 1", SessionStateKind::NeedsYou, now - 60_000),
            ("Local wait 2", SessionStateKind::NeedsYou, now - 120_000),
            ("Local wait 3", SessionStateKind::NeedsYou, now - 180_000),
        ],
    )
    .await
    .unwrap();
    add_workspace_sessions(
        &remote,
        "/work/remote-wait",
        &[
            ("Remote wait 1", SessionStateKind::NeedsYou, now - 30_000),
            ("Remote wait 2", SessionStateKind::NeedsYou, now - 90_000),
            ("Remote wait 3", SessionStateKind::NeedsYou, now - 150_000),
        ],
    )
    .await
    .unwrap();
    let (_shell, _remote, mut view) = launch_two_daemons(app, runtime.clone(), local, remote)
        .await
        .unwrap();
    open_palette(&runtime, &mut view);

    for selector in ["palette-group-needs-you", "palette-group-actions"] {
        wait_for(&runtime, &mut view, selector);
    }
    assert!(view.drawn_bounds("palette-group-recent").is_none());
    for (index, title) in [
        (0, "Remote wait 1"),
        (1, "Local wait 1"),
        (2, "Remote wait 2"),
        (3, "Local wait 2"),
        (4, "Remote wait 3"),
        (5, "Local wait 3"),
        (6, "New session"),
        (7, "Agent config"),
        (8, "Effective config"),
        (9, "Skill packages"),
        (10, "Lineups"),
        (11, "Triggers"),
        (12, "Settings"),
        (13, "Toggle panel"),
        (14, "Add Daemon"),
    ] {
        let selector: &'static str = format!("palette-title-{index}-{title}").leak();
        wait_for(&runtime, &mut view, selector);
    }
    assert!(view.drawn_bounds("palette-item-15").is_none());
}

#[gpui::test]
async fn palette_hides_needs_you_group_without_waiting_sessions(app: &mut TestAppContext) {
    let runtime = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap(),
    );
    let local = Arc::new(MockDaemonClient::new());
    let remote = Arc::new(MockDaemonClient::new());
    let now = now_epoch_ms();
    add_workspace_sessions(
        &local,
        "/work/calm",
        &[("Only recent", SessionStateKind::Idle, now)],
    )
    .await
    .unwrap();
    let (_shell, _remote, mut view) = launch_two_daemons(app, runtime.clone(), local, remote)
        .await
        .unwrap();
    open_palette(&runtime, &mut view);

    for selector in ["palette-group-recent", "palette-group-actions"] {
        wait_for(&runtime, &mut view, selector);
    }
    assert!(view.drawn_bounds("palette-group-needs-you").is_none());
    wait_for(&runtime, &mut view, "palette-title-0-Only recent");
    wait_for(&runtime, &mut view, "palette-meta-0-just now");
    wait_for(&runtime, &mut view, "palette-title-1-New session");
    wait_for(&runtime, &mut view, "palette-title-8-Toggle panel");
    wait_for(&runtime, &mut view, "palette-title-9-Add Daemon");
    assert!(view.drawn_bounds("palette-item-10").is_none());
}

#[gpui::test]
async fn palette_arrows_and_enter_move_across_groups(app: &mut TestAppContext) {
    let runtime = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap(),
    );
    let local = Arc::new(MockDaemonClient::new());
    let remote = Arc::new(MockDaemonClient::new());
    let now = now_epoch_ms();
    let ids = add_workspace_sessions(
        &local,
        "/work/across",
        &[
            ("Waiting first", SessionStateKind::NeedsYou, now),
            ("Recent second", SessionStateKind::Idle, now - 10_000),
        ],
    )
    .await
    .unwrap();
    let (waiting, recent) = (ids[0].clone(), ids[1].clone());
    let (shell, _remote, mut view) = launch_two_daemons(app, runtime.clone(), local, remote)
        .await
        .unwrap();
    open_palette(&runtime, &mut view);

    // Needs you -> Recent.
    view.simulate_keystrokes("down");
    view.simulate_keystrokes("enter");
    view.run_until_parked_with_frame();
    assert!(view.drawn_bounds("palette-overlay").is_none());
    shell.read_with(&view, |shell, _| {
        assert_eq!(
            shell.workspace_shell.model.active(),
            Some(&Tab::Session(recent.clone()))
        );
    });

    // Recent -> Actions: the first action is New session.
    open_palette(&runtime, &mut view);
    view.simulate_keystrokes("down");
    view.simulate_keystrokes("down");
    view.simulate_keystrokes("enter");
    view.run_until_parked_with_frame();
    assert!(view.drawn_bounds("palette-overlay").is_none());
    shell.read_with(&view, |shell, _| {
        assert_eq!(shell.workspace_shell.model.active(), Some(&Tab::NewSession));
    });

    // Enter on the first Needs you row opens that Session.
    open_palette(&runtime, &mut view);
    view.simulate_keystrokes("enter");
    view.run_until_parked_with_frame();
    shell.read_with(&view, |shell, _| {
        assert_eq!(
            shell.workspace_shell.model.active(),
            Some(&Tab::Session(waiting.clone()))
        );
    });
}

#[gpui::test]
async fn palette_toggle_panel_action_has_its_name_and_shortcut(app: &mut TestAppContext) {
    let runtime = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap(),
    );
    let local = Arc::new(MockDaemonClient::new());
    let remote = Arc::new(MockDaemonClient::new());
    let now = now_epoch_ms();
    add_workspace_sessions(
        &local,
        "/work/panel",
        &[("Panel session", SessionStateKind::Idle, now)],
    )
    .await
    .unwrap();
    let (_shell, _remote, mut view) = launch_two_daemons(app, runtime.clone(), local, remote)
        .await
        .unwrap();
    open_palette(&runtime, &mut view);

    wait_for(&runtime, &mut view, "palette-title-8-Toggle panel");
    assert!(view.drawn_bounds("palette-title-8-Toggle drawer").is_none());
    wait_for(&runtime, &mut view, "palette-shortcut-8");
    let shortcut_b: &'static str =
        format!("palette-shortcut-label-{}", expected_shortcut("B")).leak();
    wait_for(&runtime, &mut view, shortcut_b);

    // Up wraps from the first row to the last action ("Add Daemon"); one more selects "Toggle panel".
    view.simulate_keystrokes("up");
    view.simulate_keystrokes("up");
    view.simulate_keystrokes("enter");
    view.run_until_parked_with_frame();
    assert!(view.drawn_bounds("palette-overlay").is_none());
    wait_for(&runtime, &mut view, "right-panel");
}

#[gpui::test]
async fn palette_selection_stays_valid_when_sessions_are_removed(app: &mut TestAppContext) {
    let runtime = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap(),
    );
    let local = Arc::new(MockDaemonClient::new());
    let remote = Arc::new(MockDaemonClient::new());
    local.announce_list_changes();
    remote.announce_list_changes();
    let now = now_epoch_ms();
    let ids = add_workspace_sessions(
        &local,
        "/work/removed",
        &[
            ("Alpha recent", SessionStateKind::Idle, now - 1_000),
            ("Beta recent", SessionStateKind::Idle, now - 2_000),
            ("Gamma recent", SessionStateKind::Idle, now - 3_000),
            ("Delta recent", SessionStateKind::Idle, now - 4_000),
        ],
    )
    .await
    .unwrap();
    let (shell, _remote, mut view) =
        launch_two_daemons(app, runtime.clone(), local.clone(), remote)
            .await
            .unwrap();
    open_palette(&runtime, &mut view);
    wait_for(&runtime, &mut view, "palette-title-11-Toggle panel");

    // Select Toggle panel, then remove two Sessions so the list is shorter than
    // the remembered index.
    view.simulate_keystrokes("up");
    view.simulate_keystrokes("up");
    view.run_until_parked_with_frame();
    for id in &ids[..2] {
        local
            .session_archive(SessionArchiveParams {
                session_id: id.clone(),
            })
            .await
            .unwrap();
    }
    local.emit_notification(DaemonNotification::ListsChanged);
    wait_for(&runtime, &mut view, "palette-title-9-Toggle panel");
    assert!(view.drawn_bounds("palette-title-10-Toggle panel").is_none());
    view.simulate_keystrokes("enter");
    view.run_until_parked_with_frame();
    assert!(view.drawn_bounds("palette-overlay").is_none());
    wait_for(&runtime, &mut view, "right-panel");

    // Remove the selected Session: Enter runs the row highlighted in its place.
    open_palette(&runtime, &mut view);
    wait_for(&runtime, &mut view, "palette-title-1-Delta recent");
    view.simulate_keystrokes("down");
    view.run_until_parked_with_frame();
    local
        .session_archive(SessionArchiveParams {
            session_id: ids[3].clone(),
        })
        .await
        .unwrap();
    local.emit_notification(DaemonNotification::ListsChanged);
    wait_for(&runtime, &mut view, "palette-title-1-New session");
    view.simulate_keystrokes("enter");
    view.run_until_parked_with_frame();
    assert!(view.drawn_bounds("palette-overlay").is_none());
    shell.read_with(&view, |shell, _| {
        assert_eq!(shell.workspace_shell.model.active(), Some(&Tab::NewSession));
    });
}

#[gpui::test]
async fn palette_selection_follows_row_when_a_session_needs_you(app: &mut TestAppContext) {
    let runtime = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap(),
    );
    let local = Arc::new(MockDaemonClient::new());
    let remote = Arc::new(MockDaemonClient::new());
    local.announce_list_changes();
    remote.announce_list_changes();
    let now = now_epoch_ms();
    let ids = add_workspace_sessions(
        &local,
        "/work/reordered",
        &[
            ("Chosen recent", SessionStateKind::Idle, now - 1_000),
            ("Moves to needs you", SessionStateKind::Idle, now - 2_000),
        ],
    )
    .await
    .unwrap();
    let (shell, _remote, mut view) =
        launch_two_daemons(app, runtime.clone(), local.clone(), remote)
            .await
            .unwrap();
    open_palette(&runtime, &mut view);
    wait_for(&runtime, &mut view, "palette-title-0-Chosen recent");
    wait_for(&runtime, &mut view, "palette-title-1-Moves to needs you");

    view.simulate_keystrokes("down");
    view.simulate_keystrokes("up");
    view.run_until_parked_with_frame();
    local.set_session_state(&ids[1], SessionStateKind::NeedsYou);
    local.emit_notification(DaemonNotification::ListsChanged);
    wait_for(&runtime, &mut view, "palette-title-0-Moves to needs you");
    wait_for(&runtime, &mut view, "palette-title-1-Chosen recent");
    view.simulate_keystrokes("enter");
    view.run_until_parked_with_frame();
    assert!(view.drawn_bounds("palette-overlay").is_none());
    shell.read_with(&view, |shell, _| {
        assert_eq!(
            shell.workspace_shell.model.active(),
            Some(&Tab::Session(ids[0].clone()))
        );
    });
}

#[gpui::test]
async fn palette_whitespace_shows_groups_and_first_letter_filters_as_before(
    app: &mut TestAppContext,
) {
    let runtime = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap(),
    );
    let local = Arc::new(MockDaemonClient::new());
    let remote = Arc::new(MockDaemonClient::new());
    let now = now_epoch_ms();
    add_workspace_sessions(
        &local,
        "/work/alpha",
        &[("Alpha session", SessionStateKind::Idle, now - 10_000)],
    )
    .await
    .unwrap();
    add_workspace_sessions(
        &local,
        "/work/beta",
        &[("Beta session", SessionStateKind::Idle, now)],
    )
    .await
    .unwrap();
    let (_shell, _remote, mut view) = launch_two_daemons(app, runtime.clone(), local, remote)
        .await
        .unwrap();
    open_palette(&runtime, &mut view);

    view.simulate_input("   ");
    view.run_until_parked_with_frame();
    wait_for(&runtime, &mut view, "palette-group-recent");
    wait_for(&runtime, &mut view, "palette-group-actions");
    // Recent is newest first: Beta before Alpha.
    wait_for(&runtime, &mut view, "palette-title-0-Beta session");
    wait_for(&runtime, &mut view, "palette-title-1-Alpha session");
    wait_for(&runtime, &mut view, "palette-title-2-New session");

    for _ in 0..3 {
        view.simulate_keystrokes("backspace");
    }
    view.simulate_input("session");
    view.run_until_parked_with_frame();
    wait_for(&runtime, &mut view, "palette-title-0-New session");
    wait_for(&runtime, &mut view, "palette-meta-0-Action");
    wait_for(&runtime, &mut view, "palette-title-1-Alpha session");
    wait_for(&runtime, &mut view, "palette-meta-1-alpha");
    wait_for(&runtime, &mut view, "palette-title-2-Beta session");
    wait_for(&runtime, &mut view, "palette-meta-2-beta");
    assert!(view.drawn_bounds("palette-item-3").is_none());
    assert!(view.drawn_bounds("palette-group-needs-you").is_none());
    assert!(view.drawn_bounds("palette-group-recent").is_none());
    assert!(view.drawn_bounds("palette-group-actions").is_none());
}

#[gpui::test]
async fn palette_arrow_keys_scroll_the_selected_row_into_view(app: &mut TestAppContext) {
    let runtime = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap(),
    );
    let local = Arc::new(MockDaemonClient::new());
    let remote = Arc::new(MockDaemonClient::new());
    let now = now_epoch_ms();
    add_workspace_sessions(
        &local,
        "/work/tall",
        &[
            ("Tall 1", SessionStateKind::Idle, now),
            ("Tall 2", SessionStateKind::Idle, now - 1_000),
            ("Tall 3", SessionStateKind::Idle, now - 2_000),
            ("Tall 4", SessionStateKind::Idle, now - 3_000),
            ("Tall 5", SessionStateKind::Idle, now - 4_000),
        ],
    )
    .await
    .unwrap();
    let (_shell, _remote, mut view) = launch_two_daemons(app, runtime.clone(), local, remote)
        .await
        .unwrap();
    view.simulate_resize(gpui::size(gpui::px(800.0), gpui::px(360.0)));
    view.run_until_parked_with_frame();
    open_palette(&runtime, &mut view);

    wait_for(&runtime, &mut view, "palette-title-12-Toggle panel");
    for _ in 0..12 {
        view.simulate_keystrokes("down");
    }
    view.run_until_parked_with_frame();
    let row = wait_for(&runtime, &mut view, "palette-item-12");
    let viewport = view.update(|window, _| window.viewport_size());
    assert!(row.top() >= gpui::px(0.0), "{row:?}");
    assert!(
        row.bottom() <= viewport.height,
        "{row:?} not in {viewport:?}"
    );
}

#[gpui::test]
async fn palette_switches_between_daemons_and_lists_both_models(app: &mut TestAppContext) {
    let runtime = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap(),
    );
    let local = Arc::new(MockDaemonClient::new());
    let remote = Arc::new(MockDaemonClient::new());
    let now = now_epoch_ms();
    let local_ids = add_workspace_sessions(
        &local,
        "/work/local-switch",
        &[("Local session", SessionStateKind::NeedsYou, now - 2_000)],
    )
    .await
    .unwrap();
    let remote_ids = add_workspace_sessions(
        &remote,
        "/work/remote-switch",
        &[("Remote session", SessionStateKind::NeedsYou, now - 1_000)],
    )
    .await
    .unwrap();
    let (local_id, remote_id) = (local_ids[0].clone(), remote_ids[0].clone());
    let (shell, remote_shell, mut view) = launch_two_daemons(app, runtime.clone(), local, remote)
        .await
        .unwrap();
    let selected_row = |view: &mut VisualTestContext| {
        shell.read_with(view, |shell, cx| {
            crate::ui::shell::daemons::connections_of(shell, cx)
                .unwrap()
                .read(cx)
                .selected()
        })
    };

    open_palette(&runtime, &mut view);
    wait_for(&runtime, &mut view, "palette-title-0-Remote session");
    wait_for(&runtime, &mut view, "palette-title-1-Local session");
    view.simulate_keystrokes("enter");
    view.run_until_parked_with_frame();

    shell.read_with(&view, |shell, _| {
        assert!(shell.selected_remote.is_some());
    });
    remote_shell.read_with(&view, |remote, _| {
        assert_eq!(remote.state.route, NavRoute::Workspace);
        assert_eq!(
            remote.workspace_shell.model.active(),
            Some(&Tab::Session(remote_id.clone()))
        );
    });
    assert_eq!(selected_row(&mut view), 1);

    view.simulate_keystrokes(palette_shortcut());
    wait_for(&runtime, &mut view, "palette-input");
    wait_for(&runtime, &mut view, "palette-title-0-Remote session");
    wait_for(&runtime, &mut view, "palette-title-1-Local session");

    view.simulate_keystrokes("down");
    view.simulate_keystrokes("enter");
    view.run_until_parked_with_frame();
    shell.read_with(&view, |shell, _| {
        assert!(shell.selected_remote.is_none());
        assert_eq!(shell.state.route, NavRoute::Workspace);
        assert_eq!(
            shell.workspace_shell.model.active(),
            Some(&Tab::Session(local_id.clone()))
        );
    });
    assert_eq!(selected_row(&mut view), 0);
}
