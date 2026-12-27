//! Agent message Markdown view, copy, scroll, and link-safety tests (#441).

use super::*;
use gpui::{ClipboardItem, ClipboardKind, MouseButton, point};

use crate::model::agent_config::markdown::FileRef;
use crate::ui::shell::workspaces::session::agent_markdown::{
    is_inside_workspace, resolve_file_link,
};

const COPY: &str = if cfg!(target_os = "macos") {
    "cmd-c"
} else {
    "ctrl-c"
};

fn read_clipboard(fixture: &mut Fixture) -> String {
    fixture
        .view
        .platform()
        .read_clipboard(ClipboardKind::Standard)
        .and_then(|item| item.text())
        .unwrap_or_default()
}

fn clear_clipboard(fixture: &mut Fixture) {
    fixture.view.platform().write_clipboard(
        ClipboardKind::Standard,
        ClipboardItem::new_string("kept".into()),
    );
}

#[gpui::test]
async fn code_block_copy_and_copy_message_give_expected_text(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();

    let source = "# Focus\n\nThe bug is **fixed**.\n\n```rust\nfn next() -> usize { 1 }\n```\n";
    fixture.emit(
        1,
        SessionEventKind::AgentMessageChunk {
            text: source.into(),
        },
    );
    fixture.wait("session-agent-1");

    // Copy button on the code block copies only the raw code.
    let copy_code = fixture.wait("md-code-copy-agent-1-2-2");
    clear_clipboard(&mut fixture);
    fixture
        .view
        .simulate_mouse_down(copy_code.center(), MouseButton::Left, Modifiers::default());
    fixture
        .view
        .simulate_mouse_up(copy_code.center(), MouseButton::Left, Modifiers::default());
    fixture.view.run_until_parked_with_frame();
    assert_eq!(read_clipboard(&mut fixture), "fn next() -> usize { 1 }");

    // "Copy message" copies the full original Markdown source.
    let copy_msg = fixture.wait("session-copy-message-1");
    clear_clipboard(&mut fixture);
    fixture
        .view
        .simulate_mouse_down(copy_msg.center(), MouseButton::Left, Modifiers::default());
    fixture
        .view
        .simulate_mouse_up(copy_msg.center(), MouseButton::Left, Modifiers::default());
    fixture.view.run_until_parked_with_frame();
    assert_eq!(read_clipboard(&mut fixture), source);
}

#[gpui::test]
async fn selection_across_markdown_blocks_copies_rendered_text(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();

    fixture.emit(
        1,
        SessionEventKind::AgentMessageChunk {
            text: "# Heading\n\nPlain **bold** and `code`.\n\n> Quoted line\n".into(),
        },
    );
    let top = fixture.wait("md-block-agent-1-0-0");
    let bottom = fixture.wait("md-block-agent-1-2-2");
    clear_clipboard(&mut fixture);
    fixture.view.simulate_mouse_down(
        point(top.left() + px(1.), top.center().y),
        MouseButton::Left,
        Modifiers::default(),
    );
    fixture.view.simulate_mouse_move(
        point(bottom.right() - px(1.), bottom.center().y),
        MouseButton::Left,
        Modifiers::default(),
    );
    fixture.view.run_until_parked_with_frame();
    fixture.view.simulate_mouse_up(
        point(bottom.right() - px(1.), bottom.center().y),
        MouseButton::Left,
        Modifiers::default(),
    );
    fixture.view.run_until_parked_with_frame();
    fixture.view.simulate_keystrokes(COPY);
    assert_eq!(
        read_clipboard(&mut fixture),
        "Heading\nPlain bold and code.\nQuoted line"
    );
}

#[gpui::test]
async fn wide_code_and_tables_scroll_horizontally_inside_their_own_box(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();

    let long_code = format!("```rust\nlet x = \"{}\";\n```\n", "a".repeat(200));
    let wide_table = "| Col1 | Col2 | Col3 | Col4 | Col5 | Col6 | Col7 |\n| --- | --- | --- | --- | --- | --- | --- |\n| one | two | three | four | five | six | seven |\n";
    fixture.emit(
        1,
        SessionEventKind::AgentMessageChunk {
            text: format!("{long_code}\n{wide_table}"),
        },
    );
    fixture.wait("md-block-agent-1-0-0");
    let code_thumb = fixture.wait("scrollbar-x-md-code-agent-1-0-0");
    let table_thumb = fixture.wait("scrollbar-x-md-table-agent-1-1-1");
    let column = fixture.wait("session-column");
    assert!(code_thumb.right() <= column.right());
    assert!(table_thumb.right() <= column.right());
}

#[gpui::test]
async fn user_message_keeps_plain_text_and_show_more_fold(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();

    let lines = (1..=24)
        .map(|i| format!("**line {i}**"))
        .collect::<Vec<_>>()
        .join("\n");
    fixture.emit(
        1,
        SessionEventKind::PromptSubmitted {
            text: lines,
            prompt_id: None,
        },
    );
    fixture.wait("session-user-1");
    fixture.wait("session-user-fold-1");
}

#[gpui::test]
async fn drag_inside_paragraph_with_link_copies_text_without_opening_link(
    app: &mut TestAppContext,
) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();

    fixture.emit(
        1,
        SessionEventKind::AgentMessageChunk {
            text: "See [GPUI docs](https://gpui.rs) for details.\n\n".into(),
        },
    );
    let block = fixture.wait("md-block-agent-1-0-0");
    clear_clipboard(&mut fixture);
    fixture.view.simulate_mouse_down(
        point(block.left() + px(1.), block.center().y),
        MouseButton::Left,
        Modifiers::default(),
    );
    fixture.view.simulate_mouse_move(
        point(block.right() - px(1.), block.center().y),
        MouseButton::Left,
        Modifiers::default(),
    );
    fixture.view.run_until_parked_with_frame();
    fixture.view.simulate_mouse_up(
        point(block.right() - px(1.), block.center().y),
        MouseButton::Left,
        Modifiers::default(),
    );
    fixture.view.run_until_parked_with_frame();
    fixture.view.simulate_keystrokes(COPY);
    assert_eq!(read_clipboard(&mut fixture), "See GPUI docs for details.");
    assert!(
        fixture.view.platform().opened_url().is_none(),
        "a drag must not open a link"
    );
}

#[gpui::test]
async fn gap_after_last_block_of_agent_message_is_fourteen(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();

    fixture.emit(
        1,
        SessionEventKind::AgentMessageChunk {
            text: "# Title\n\nBody paragraph.\n\n".into(),
        },
    );
    fixture.emit(
        2,
        SessionEventKind::PromptSubmitted {
            text: "follow-up".into(),
            prompt_id: None,
        },
    );
    let last_agent = fixture.wait("md-block-agent-1-1-1");
    let next_user = fixture.wait("session-user-2");
    let gap = f32::from(next_user.top() - last_agent.bottom());
    assert!(
        gap >= 14.0,
        "expected >= 14px gap after last agent block, got {gap}"
    );
}

#[gpui::test]
async fn link_tooltip_shows_only_when_hovering_link_range(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();

    fixture.emit(
        1,
        SessionEventKind::AgentMessageChunk {
            text: "See [docs](https://example.com/full) here plain.\n\n".into(),
        },
    );
    let block = fixture.wait("md-block-agent-1-0-0");
    // Hover over the link word ("docs" near the start of the line).
    fixture.view.simulate_mouse_move(
        point(block.left() + px(38.), block.center().y),
        None,
        Modifiers::default(),
    );
    fixture.advance(800);
    assert!(
        fixture.view.drawn_bounds("markdown-link-tooltip").is_some(),
        "tooltip should show while hovering the link"
    );
    // Hover over plain text at the end of the line ("plain.").
    fixture.view.simulate_mouse_move(
        point(block.right() - px(4.), block.center().y),
        None,
        Modifiers::default(),
    );
    fixture.advance(800);
    assert!(
        fixture.view.drawn_bounds("markdown-link-tooltip").is_none(),
        "tooltip must not show while hovering non-link text"
    );
}

fn editor_record_template(destination: &str) -> String {
    if cfg!(windows) {
        format!(
            "powershell.exe -NoProfile -NonInteractive -Command Copy-Item -LiteralPath '{{path}}' -Destination '{destination}'"
        )
    } else {
        format!("/bin/cp {{path}} {destination}")
    }
}

#[gpui::test]
async fn remote_daemon_file_link_with_line_opens_resolved_path_at_line(app: &mut TestAppContext) {
    let workspace = tempfile::TempDir::new().unwrap();
    let workspace_dir = workspace.path().join("repo");
    let source = "fn close_tab() {}\n";
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.freeze_motion();
    let dir = workspace_dir.clone();
    fixture
        .runtime
        .block_on(async {
            tokio::task::spawn_blocking(move || std::fs::create_dir_all(&dir))
                .await
                .unwrap()
        })
        .unwrap();
    let target = workspace_dir.join("tab_bar.rs");
    fixture
        .runtime
        .block_on(async {
            tokio::task::spawn_blocking(move || std::fs::write(target, source))
                .await
                .unwrap()
        })
        .unwrap();
    let workspace_path = workspace_dir.to_string_lossy().into_owned();

    let remote = std::sync::Arc::new(crate::daemon_client::MockDaemonClient::new());
    let remote_ws = remote
        .workspace_add(zaino_protocol::WorkspaceAddParams {
            path: workspace_path.clone(),
            confirmed_common_dir: None,
        })
        .await
        .unwrap()
        .workspace;
    let remote_session = remote
        .session_create(zaino_protocol::SessionCreateParams {
            workspace_id: remote_ws.id,
            title: Some("Remote session".into()),
            harness: zaino_protocol::HarnessKind::DEFAULT.as_str().into(),
            role: None,
            model: None,
        })
        .await
        .unwrap()
        .session;
    let remote_init = remote.initialize().await.unwrap();

    let template = editor_record_template("{path}.{line}.record");
    let local_template = template.clone();
    fixture
        .root_shell
        .update(&mut fixture.view, move |root, cx| {
            root.settings_page.update(cx, move |page, cx| {
                let mut settings = page.model_client_settings_for_test();
                settings.editor_preset = crate::model::EditorPreset::Custom;
                settings.custom_remote_template = local_template;
                page.set_client_settings_for_test(settings, cx);
            });
        });
    let peer_client = remote.clone();
    fixture
        .root_shell
        .update(&mut fixture.view, move |root, cx| {
            let rt = root.tokio_rt.clone();
            let fonts = root.fonts.clone();
            let local_page = root.settings_page.clone();
            let peer = cx.new(|cx| {
                let page = cx.new(|cx| {
                    crate::ui::views::SettingsPage::for_remote(
                        &local_page,
                        crate::model::workspaces::DaemonId(Some("remote".into())),
                        cx,
                    )
                });
                let mut peer = ZainoShell::build(rt, fonts, page, cx);
                peer.daemon = crate::model::workspaces::DaemonId(Some("remote".into()));
                peer.state.navigate(NavRoute::Workspace);
                peer
            });
            peer.update(cx, move |peer, cx| {
                peer.attach_daemon(peer_client, remote_init, None, cx);
            });
            root.set_remotes(vec![("Remote".into(), peer.clone())], cx);
            root.selected_remote = Some(peer);
        });

    let session_row: &'static str = format!("session-{}", remote_session.id).leak();
    fixture.wait(session_row);
    fixture.click(session_row);
    fixture.wait("session-composer");

    let envelope = zaino_protocol::SessionEventEnvelope {
        session_id: remote_session.id,
        seq: 1,
        timestamp_ms: 0,
        event: SessionEventKind::AgentMessageChunk {
            text: "tab_bar.rs:142\n".into(),
        },
    };
    remote.record_session_event(envelope.clone());
    remote.emit_notification(crate::daemon_client::DaemonNotification::SessionEvent(
        envelope,
    ));
    let block = fixture.wait("md-block-agent-1-0-0");

    fixture.view.background_executor().allow_parking();
    let at = point(block.left() + px(10.), block.center().y);
    fixture
        .view
        .simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
    fixture
        .view
        .simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
    let expected = format!("{}/tab_bar.rs", workspace_path.trim_end_matches('/'));
    let record = format!("{expected}.142.record");
    fixture.wait_until("remote editor copy", |f| {
        let path = record.clone();
        f.runtime.block_on(async move {
            tokio::task::spawn_blocking(move || {
                std::fs::read(path).is_ok_and(|bytes| bytes.len() == source.len())
            })
            .await
            .unwrap_or(false)
        })
    });
    let contents = fixture
        .runtime
        .block_on(async {
            tokio::task::spawn_blocking(move || std::fs::read_to_string(record))
                .await
                .unwrap()
        })
        .unwrap();
    assert_eq!(contents, source);
}

#[gpui::test]
async fn click_on_outside_workspace_file_link_toasts_resolved_path(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    let template = if cfg!(windows) {
        "cmd.exe /C exit"
    } else {
        "true"
    };
    fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        shell.settings_page.update(cx, |page, cx| {
            let mut settings = page.model_client_settings_for_test();
            settings.editor_preset = crate::model::EditorPreset::Custom;
            settings.custom_local_template = template.to_owned();
            page.set_client_settings_for_test(settings, cx);
        });
    });
    fixture.emit(
        1,
        SessionEventKind::AgentMessageChunk {
            text: "[open](/work/other/tab_bar.rs)\n".into(),
        },
    );
    let block = fixture.wait("md-block-agent-1-0-0");
    fixture.view.background_executor().allow_parking();
    fixture.view.simulate_mouse_down(
        point(block.left() + px(10.), block.center().y),
        MouseButton::Left,
        Modifiers::default(),
    );
    fixture.view.simulate_mouse_up(
        point(block.left() + px(10.), block.center().y),
        MouseButton::Left,
        Modifiers::default(),
    );
    fixture.wait_until("outside toast", |f| {
        f.root_shell.read_with(&f.view, |shell, cx| {
            shell
                .toast_view
                .read(cx)
                .text()
                .is_some_and(|text| text.contains("outside the Workspace"))
        })
    });
    assert_eq!(
        fixture.root_shell.read_with(&fixture.view, |shell, cx| {
            shell.toast_view.read(cx).text().map(str::to_owned)
        }),
        Some("Opened /work/other/tab_bar.rs (outside the Workspace)".into())
    );
}

#[test]
fn workspace_boundary_compares_whole_path_parts() {
    use crate::editor::Editor;
    use crate::model::ClientSettings;

    let local = Editor::new(&ClientSettings::default(), None, None);
    assert!(is_inside_workspace(
        &local,
        Some("/work/zaino"),
        "/work/zaino/src/main.rs"
    ));
    assert!(is_inside_workspace(
        &local,
        Some("/work/zaino"),
        "/work/zaino"
    ));
    assert!(!is_inside_workspace(
        &local,
        Some("/work/zaino"),
        "/work/zaino-other/src/main.rs"
    ));
    assert!(!is_inside_workspace(&local, Some("/work/zaino"), "/work"));
    assert!(is_inside_workspace(&local, Some("/"), "/etc/hosts"));
    assert!(is_inside_workspace(
        &local,
        Some(r"/work\zaino"),
        r"\work\zaino\src\main.rs"
    ));
    assert!(is_inside_workspace(
        &local,
        Some(r"C:\work\zaino"),
        r"C:/work/zaino/src/main.rs"
    ));
    assert!(!is_inside_workspace(
        &local,
        Some(r"C:\work\zaino"),
        r"C:\work\zaino-other\src\main.rs"
    ));
    assert!(!is_inside_workspace(
        &local,
        None,
        "/work/zaino/src/main.rs"
    ));
    assert!(!is_inside_workspace(
        &local,
        Some("relative"),
        "/work/zaino/src/main.rs"
    ));

    let paths = std::collections::BTreeMap::from([("/work".into(), "/srv/host".into())]);
    let docker = Editor::new(
        &ClientSettings::default(),
        Some("dev".into()),
        Some(std::sync::Arc::new(paths)),
    );
    assert!(is_inside_workspace(
        &docker,
        Some("/work"),
        "/srv/host/src/main.rs"
    ));
    assert!(!is_inside_workspace(
        &docker,
        Some("/work"),
        "/srv/host-other/src/main.rs"
    ));
    assert!(!is_inside_workspace(&docker, Some("/work"), "/etc/hosts"));
}

#[test]
fn file_link_resolution_respects_editor_rules_and_rejects_option_injection() {
    use crate::editor::Editor;
    use crate::model::ClientSettings;
    use std::collections::BTreeMap;
    use std::sync::Arc;

    let local = Editor::new(&ClientSettings::default(), None, None);
    let resolved = resolve_file_link(
        &local,
        Some("/repo"),
        &FileRef {
            path: "src/tab_bar.rs".into(),
            line: Some(142),
        },
    );
    let native = std::path::Path::new("/repo").join("src/tab_bar.rs");
    assert_eq!(
        resolved,
        Ok((native.to_string_lossy().into_owned(), "tab_bar.rs".into()))
    );

    // Paths starting with '-' must never become editor options.
    assert!(
        resolve_file_link(
            &local,
            Some("/repo"),
            &FileRef {
                path: "--install-extension".into(),
                line: None,
            },
        )
        .is_err()
    );
    assert!(
        resolve_file_link(
            &local,
            Some("/repo"),
            &FileRef {
                path: "-n".into(),
                line: Some(1),
            },
        )
        .is_err()
    );

    // Remote + Docker path mapping uses the existing Editor::path logic.
    let paths = BTreeMap::from([("/work".into(), "/srv/host".into())]);
    let docker = Editor::new(
        &ClientSettings::default(),
        Some("me@dev".into()),
        Some(Arc::new(paths)),
    );
    assert_eq!(
        resolve_file_link(
            &docker,
            Some("/work"),
            &FileRef {
                path: "crates/a.rs".into(),
                line: Some(7),
            },
        ),
        Ok(("/srv/host/crates/a.rs".into(), "a.rs".into()))
    );
    assert!(
        resolve_file_link(
            &docker,
            Some("/unmapped"),
            &FileRef {
                path: "a.rs".into(),
                line: Some(1),
            },
        )
        .is_err()
    );
}

#[gpui::test]
async fn selection_in_second_paragraph_of_blockquote_copies_second_paragraph(
    app: &mut TestAppContext,
) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();

    fixture.emit(
        1,
        SessionEventKind::AgentMessageChunk {
            text: "> First\n>\n> Second\n\n".into(),
        },
    );
    let second = fixture.wait("md-block-agent-1-0-q0-1");
    clear_clipboard(&mut fixture);
    fixture.view.simulate_mouse_down(
        point(second.left() + px(1.), second.center().y),
        MouseButton::Left,
        Modifiers::default(),
    );
    fixture.view.simulate_mouse_move(
        point(second.right() - px(1.), second.center().y),
        MouseButton::Left,
        Modifiers::default(),
    );
    fixture.view.run_until_parked_with_frame();
    fixture.view.simulate_mouse_up(
        point(second.right() - px(1.), second.center().y),
        MouseButton::Left,
        Modifiers::default(),
    );
    fixture.view.run_until_parked_with_frame();
    fixture.view.simulate_keystrokes(COPY);
    assert_eq!(read_clipboard(&mut fixture), "Second");
}

#[gpui::test]
async fn selection_in_blockquote_after_table_and_nested_quote_copies_target_text(
    app: &mut TestAppContext,
) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();

    fixture.emit(
        1,
        SessionEventKind::AgentMessageChunk {
            text: concat!(
                "> ---\n>\n",
                "> | H1 | H2 |\n> | --- | --- |\n> | C1 | C2 |\n>\n",
                "> > Nested\n>\n",
                "> After\n\n",
            )
            .into(),
        },
    );
    let after = fixture.wait("md-block-agent-1-0-q0-3");
    clear_clipboard(&mut fixture);
    fixture.view.simulate_mouse_down(
        point(after.left() + px(1.), after.center().y),
        MouseButton::Left,
        Modifiers::default(),
    );
    fixture.view.simulate_mouse_move(
        point(after.right() - px(1.), after.center().y),
        MouseButton::Left,
        Modifiers::default(),
    );
    fixture.view.run_until_parked_with_frame();
    fixture.view.simulate_mouse_up(
        point(after.right() - px(1.), after.center().y),
        MouseButton::Left,
        Modifiers::default(),
    );
    fixture.view.run_until_parked_with_frame();
    fixture.view.simulate_keystrokes(COPY);
    assert_eq!(read_clipboard(&mut fixture), "After");
}

#[gpui::test]
async fn rich_view_copy_and_unknown_widget(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    let event = |widgets| {
        serde_json::from_value(serde_json::json!({"kind":"agent_view","view":{"version":1,"title":"Report","widgets":widgets}})).unwrap()
    };
    fixture.emit(
        1,
        event(serde_json::json!([
        {"type":"metric","value":"3s","label":"Build"},
        {"type":"callout","text":"Done"},
        {"type":"table","columns":["File"],"rows":[["main.rs"]]},
        {"type":"file_link","path":"src/main.rs"}
        ])),
    );
    fixture.wait("session-view-1");
    let copy_msg = fixture.wait("session-copy-message-1");
    clear_clipboard(&mut fixture);
    fixture
        .view
        .simulate_mouse_down(copy_msg.center(), MouseButton::Left, Modifiers::default());
    fixture
        .view
        .simulate_mouse_up(copy_msg.center(), MouseButton::Left, Modifiers::default());
    fixture.view.run_until_parked_with_frame();

    assert_eq!(
        read_clipboard(&mut fixture),
        "Report\nBuild: 3s\nDone\nFile\nmain.rs\nsrc/main.rs"
    );
    fixture.emit(2, event(serde_json::json!([{"type":"unknown"}])));
    fixture.wait("session-view-error-2");
}

#[gpui::test]
async fn rich_view_preparing_work_line(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.emit(1,SessionEventKind::AgentUpdate{update:serde_json::json!({"sessionUpdate":"tool_call","toolCallId":"display","title":"render_view","status":"in_progress"})});
    fixture.wait("session-preparing-view-1");
}

#[gpui::test]
async fn rich_graph_selection(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    fixture.emit(1,serde_json::from_value(serde_json::json!({"kind":"agent_view","view":{"version":1,"title":"Report","widgets":[{"type":"graph","nodes":[{"id":"a","title":"Client","detail":"Connect"},{"id":"b","title":"Daemon","detail":"Serve","path":"src/main.rs"}],"edges":[{"from":"a","to":"b"}]}]}})).unwrap());
    let node = fixture.wait("session-graph-node-0");
    fixture
        .view
        .simulate_mouse_down(node.center(), MouseButton::Left, Modifiers::default());
    fixture
        .view
        .simulate_mouse_up(node.center(), MouseButton::Left, Modifiers::default());
    fixture.wait("session-graph-detail-0");
    fixture.view.simulate_keystrokes("tab enter");
    fixture.wait("session-graph-detail-1");
    fixture.wait("graph-file");
}

#[gpui::test]
async fn rich_graph_large_preview_keeps_detail_and_timeline_scroll(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.activate();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    for seq in 1..=12 {
        fixture.emit(
            seq,
            SessionEventKind::PromptSubmitted {
                text: format!("Message {seq}"),
                prompt_id: None,
            },
        );
    }
    let nodes = (0..100)
        .map(|id| serde_json::json!({"id":id.to_string(),"title":"Client","detail":"Connect"}))
        .collect::<Vec<_>>();
    fixture.emit(13,SessionEventKind::AgentView{view:serde_json::json!({"version":1,"title":"Report","widgets":[{"type":"graph","nodes":nodes,"edges":[]}]})});
    fixture.click("session-graph-node-4");
    let detail = fixture.wait("session-graph-detail-4");
    let frame = fixture.wait("session-view-13");
    assert!(detail.bottom() <= frame.bottom());
    let node = fixture.wait("session-graph-node-4");
    fixture.view.simulate_event(gpui::ScrollEvent {
        position: node.center(),
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(90.))),
        ..Default::default()
    });
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.wait("session-view-13").origin.y > frame.origin.y);
}
