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

#[gpui::test]
async fn click_on_outside_workspace_file_link_toasts_resolved_path(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    let template = if cfg!(windows) {
        "cmd.exe /C exit"
    } else {
        "/bin/true"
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
    assert_eq!(
        resolved,
        Ok(("/repo/src/tab_bar.rs".into(), "tab_bar.rs".into()))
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
