//! Text selection in the Session timeline (#330). The tests use the mouse, the
//! keys and the clipboard only.
use super::*;
use gpui::{ClipboardItem, ClipboardKind, MouseButton, MouseDownEvent, MouseUpEvent, Point, point};

const COPY: &str = if cfg!(target_os = "macos") {
    "cmd-c"
} else {
    "ctrl-c"
};

fn prompt(fixture: &Fixture, seq: u64, text: &str) {
    fixture.emit(
        seq,
        SessionEventKind::PromptSubmitted {
            text: text.into(),
            prompt_id: None,
        },
    );
}

fn chunk(fixture: &Fixture, seq: u64, text: &str) {
    fixture.emit(
        seq,
        SessionEventKind::AgentMessageChunk { text: text.into() },
    );
}

/// Four messages: rows `user-1`, `agent-2`, `user-3` and `agent-4`.
async fn conversation(app: &mut TestAppContext) -> anyhow::Result<Fixture> {
    let mut fixture = Fixture::new(app).await?;
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    prompt(&fixture, 1, "first ask");
    chunk(&fixture, 2, "alpha beta");
    prompt(&fixture, 3, "second ask");
    chunk(&fixture, 4, "gamma delta");
    fixture.wait("session-agent-4");
    Ok(fixture)
}

fn start_of(bounds: Bounds<Pixels>) -> Point<Pixels> {
    point(bounds.left() + px(1.), bounds.center().y)
}

fn end_of(bounds: Bounds<Pixels>) -> Point<Pixels> {
    point(bounds.right() - px(1.), bounds.center().y)
}

fn press(fixture: &mut Fixture, at: Point<Pixels>) {
    fixture
        .view
        .simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
}

fn move_to(fixture: &mut Fixture, at: Point<Pixels>) {
    fixture
        .view
        .simulate_mouse_move(at, MouseButton::Left, Modifiers::default());
    fixture.view.run_until_parked_with_frame();
}

fn release(fixture: &mut Fixture, at: Point<Pixels>) {
    fixture
        .view
        .simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
    fixture.view.run_until_parked_with_frame();
}

fn drag(fixture: &mut Fixture, from: Point<Pixels>, to: Point<Pixels>) {
    press(fixture, from);
    move_to(fixture, to);
    release(fixture, to);
}

fn click_times(fixture: &mut Fixture, at: Point<Pixels>, count: usize) {
    for click_count in 1..=count {
        fixture.view.simulate_event(MouseDownEvent {
            position: at,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count,
            first_mouse: false,
        });
        fixture.view.simulate_event(MouseUpEvent {
            position: at,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count,
        });
    }
    fixture.view.run_until_parked_with_frame();
}

/// The clipboard after Ctrl+C or Cmd+C, when it held `kept` before.
fn copied(fixture: &mut Fixture) -> String {
    fixture.view.platform().write_clipboard(
        ClipboardKind::Standard,
        ClipboardItem::new_string("kept".into()),
    );
    fixture.view.simulate_keystrokes(COPY);
    fixture
        .view
        .platform()
        .read_clipboard(ClipboardKind::Standard)
        .and_then(|item| item.text())
        .unwrap_or_default()
}

/// Selects the four messages of [`conversation`].
fn select_all_messages(fixture: &mut Fixture) {
    let from = start_of(fixture.wait("session-user-1"));
    let to = end_of(fixture.wait("session-agent-4"));
    drag(fixture, from, to);
}

const ALL_MESSAGES: &str = "first ask\nalpha beta\nsecond ask\ngamma delta";

#[gpui::test]
async fn a_drag_over_messages_copies_their_text_with_line_breaks(app: &mut TestAppContext) {
    let mut fixture = conversation(app).await.unwrap();
    assert_eq!(copied(&mut fixture), "kept", "nothing is selected yet");
    select_all_messages(&mut fixture);
    assert_eq!(copied(&mut fixture), ALL_MESSAGES);
    // Upwards gives the same text.
    let from = end_of(fixture.wait("session-agent-4"));
    let to = start_of(fixture.wait("session-user-1"));
    drag(&mut fixture, from, to);
    assert_eq!(copied(&mut fixture), ALL_MESSAGES);
}

#[gpui::test]
async fn a_double_click_selects_a_word_and_a_triple_click_a_line(app: &mut TestAppContext) {
    let mut fixture = conversation(app).await.unwrap();
    let at = start_of(fixture.wait("session-agent-2")) + point(px(4.), px(0.));
    click_times(&mut fixture, at, 2);
    assert_eq!(copied(&mut fixture), "alpha");
    click_times(&mut fixture, at, 3);
    assert_eq!(copied(&mut fixture), "alpha beta");
}

#[gpui::test]
async fn a_click_elsewhere_ends_the_selection(app: &mut TestAppContext) {
    let mut fixture = conversation(app).await.unwrap();
    select_all_messages(&mut fixture);
    fixture.click("session-composer-box");
    assert_eq!(copied(&mut fixture), "kept");

    select_all_messages(&mut fixture);
    let at = start_of(fixture.wait("session-agent-2"));
    click_times(&mut fixture, at, 1);
    assert_eq!(copied(&mut fixture), "kept", "a click in the timeline");
}

#[gpui::test]
async fn a_tab_change_ends_the_selection(app: &mut TestAppContext) {
    let mut fixture = conversation(app).await.unwrap();
    select_all_messages(&mut fixture);
    fixture
        .view
        .simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-n"
        } else {
            "ctrl-n"
        });
    fixture.wait("new-session-column");
    assert_eq!(copied(&mut fixture), "kept", "on the other tab");
    fixture.open_session();
    fixture.wait("session-agent-4");
    assert_eq!(copied(&mut fixture), "kept", "back on the Session");
}

#[gpui::test]
async fn the_selection_stays_on_its_text_while_a_reply_streams(app: &mut TestAppContext) {
    let mut fixture = conversation(app).await.unwrap();
    select_all_messages(&mut fixture);
    chunk(&fixture, 5, " epsilon\nzeta");
    chunk(&fixture, 6, " eta\ntheta");
    fixture.wait("session-agent-4");
    assert_eq!(copied(&mut fixture), ALL_MESSAGES);
}

#[gpui::test]
async fn a_drag_at_the_edge_scrolls_and_copies_rows_that_are_not_drawn(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    for seq in 1..=80 {
        prompt(&fixture, seq, &format!("message {seq}"));
        // The notification channel of the mock is short.
        if seq % 16 == 0 {
            fixture.view.run_until_parked_with_frame();
        }
    }
    let last = fixture.wait("session-user-80");
    let viewport = fixture.wait("session-timeline");
    assert!(fixture.view.drawn_bounds("session-user-1").is_none());

    press(&mut fixture, end_of(last));
    let above = point(viewport.center().x, viewport.top() - px(30.));
    move_to(&mut fixture, above);
    for _ in 0..400 {
        if fixture
            .view
            .drawn_bounds("session-user-1")
            .is_some_and(|bounds| bounds.top() >= viewport.top())
        {
            break;
        }
        fixture.advance(16);
    }
    let first = start_of(fixture.wait("session-user-1"));
    move_to(&mut fixture, first);
    release(&mut fixture, first);

    let expected: Vec<_> = (1..=80).map(|seq| format!("message {seq}")).collect();
    assert!(fixture.view.drawn_bounds("session-user-80").is_none());
    assert_eq!(copied(&mut fixture), expected.join("\n"));

    // The bottom edge scrolls back down.
    press(&mut fixture, first);
    let below = point(viewport.center().x, viewport.bottom() + px(30.));
    move_to(&mut fixture, below);
    for _ in 0..400 {
        if fixture
            .view
            .drawn_bounds("session-user-80")
            .is_some_and(|bounds| bounds.bottom() <= viewport.bottom())
        {
            break;
        }
        fixture.advance(16);
    }
    fixture.wait("session-user-80");
    release(&mut fixture, below);
    assert!(copied(&mut fixture).ends_with("message 80"));
}

#[gpui::test]
async fn tool_output_copies_as_shown_and_a_drag_does_not_toggle_the_row(app: &mut TestAppContext) {
    let mut fixture = conversation(app).await.unwrap();
    fixture.emit(
        5,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "t",
                "title": "Read \u{202e}notes",
                "status": "completed",
                "rawOutput": "line one\nline two",
            }),
        },
    );
    let row = fixture.wait("session-tool-5");
    drag(&mut fixture, start_of(row), end_of(row));
    assert!(
        fixture.view.drawn_bounds("session-tool-output-5").is_none(),
        "a drag does not open the row"
    );
    assert_eq!(copied(&mut fixture), "Read \\u{202e}notes");

    fixture.click("session-tool-5");
    let output = fixture.wait("session-tool-output-5");
    drag(
        &mut fixture,
        point(output.left() + px(1.), output.top() + px(12.)),
        point(output.right() - px(1.), output.bottom() - px(1.)),
    );
    assert_eq!(copied(&mut fixture), "line one\nline two");
}

#[gpui::test]
async fn permission_text_copies_escaped_and_shortened_as_shown(app: &mut TestAppContext) {
    let mut fixture = conversation(app).await.unwrap();
    fixture.emit(
        5,
        SessionEventKind::PermissionRequested {
            request_id: "r".into(),
            tool_call_id: None,
            title: format!("rm a{}\u{200b}b", " ".repeat(200)),
            policy_files: Vec::new(),
            options: Vec::new(),
        },
    );
    let card = fixture.wait("session-permission-command-5");
    drag(&mut fixture, start_of(card), end_of(card));
    assert_eq!(copied(&mut fixture), "rm a\\x20{200}\\u{200b}b");
}

#[gpui::test]
async fn a_selection_in_a_text_field_has_priority(app: &mut TestAppContext) {
    let mut fixture = conversation(app).await.unwrap();
    fixture.click("session-composer");
    fixture.view.simulate_input("draft");
    select_all_messages(&mut fixture);
    assert_eq!(copied(&mut fixture), ALL_MESSAGES, "no field selection");

    fixture.click("session-composer");
    fixture
        .view
        .simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-a"
        } else {
            "ctrl-a"
        });
    assert_eq!(copied(&mut fixture), "draft");
}

#[gpui::test]
async fn a_plan_update_adds_no_row_and_messages_still_copy(app: &mut TestAppContext) {
    let mut fixture = conversation(app).await.unwrap();
    select_all_messages(&mut fixture);
    fixture.emit(
        5,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "plan_update",
                "plan": {"type": "items", "planId": "plan", "entries": [
                    {"content": "Review changes", "status": "in_progress"}
                ]},
            }),
        },
    );
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.drawn_bounds("session-plan-5").is_none());
    assert_eq!(copied(&mut fixture), ALL_MESSAGES);
    let from = start_of(fixture.wait("session-user-1"));
    let to = end_of(fixture.wait("session-agent-4"));
    drag(&mut fixture, from, to);
    assert_eq!(copied(&mut fixture), ALL_MESSAGES);
}

#[gpui::test]
async fn the_selection_is_painted_in_the_accent_colour(app: &mut TestAppContext) {
    let mut fixture = conversation(app).await.unwrap();
    let accent = crate::theme::colors::SELECTION_BG.to_hsla();
    assert_eq!(
        crate::theme::colors::SELECTION_BG.hex >> 8,
        crate::theme::colors::ACCENT.hex
    );
    let painted = |fixture: &mut Fixture| {
        fixture.view.update(|window, _| {
            window
                .painted_quads()
                .iter()
                .filter(|quad| quad.background == gpui::Background::from(accent))
                .count()
        })
    };
    assert_eq!(painted(&mut fixture), 0);
    select_all_messages(&mut fixture);
    assert_eq!(painted(&mut fixture), 4);
    fixture.click("session-composer-box");
    assert_eq!(painted(&mut fixture), 0);
}

#[gpui::test]
async fn the_selection_stays_on_its_text_while_older_history_loads(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    for seq in 1..=200 {
        record(
            &fixture,
            seq,
            SessionEventKind::PromptSubmitted {
                text: format!("message {seq}"),
                prompt_id: None,
            },
        );
    }
    fixture.open_session();
    // The second batch needs the Tokio runtime, which only the waits below drive.
    let row = fixture.wait("session-user-128");
    assert!(matches!(timeline_state(&fixture), Some((128, _, _))));
    drag(&mut fixture, start_of(row), end_of(row));
    assert_eq!(copied(&mut fixture), "message 128");
    fixture.wait_until("the rest of the history", |f| {
        timeline_state(f).is_some_and(|(seq, ..)| seq == 200)
    });
    fixture.wait("session-user-200");
    assert_eq!(copied(&mut fixture), "message 128");
}

#[gpui::test]
async fn open_work_diff_copies_selected_middle_line_without_sign(app: &mut TestAppContext) {
    let mut fixture = conversation(app).await.unwrap();
    fixture.emit(
        5,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "edit-1",
                "title": "Edit src/lib.rs",
                "kind": "edit",
                "status": "completed",
                "content": [{
                    "type": "diff",
                    "path": "src/lib.rs",
                    "oldText": "ctx_top\nold_mid\nctx_bot",
                    "newText": "ctx_top\nnew_mid\nctx_bot",
                }],
            }),
        },
    );
    fixture.click("session-tool-5");
    let diff = fixture.wait("session-work-diff-5-0");
    // Header is 30px, each preview line is 21.6px: line 2 ("new_mid") is the third line.
    let line_y = diff.top() + px(30.0 + 21.6 * 2.5);
    drag(
        &mut fixture,
        point(diff.left() + px(14.), line_y),
        point(diff.right() - px(14.), line_y),
    );
    assert_eq!(copied(&mut fixture), "new_mid");
}

#[gpui::test]
async fn tool_after_open_work_diff_in_same_group_copies_its_own_title(app: &mut TestAppContext) {
    let mut fixture = conversation(app).await.unwrap();
    fixture.emit(
        5,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "edit-1",
                "title": "Edit src/first.rs",
                "kind": "edit",
                "status": "completed",
                "content": [{
                    "type": "diff",
                    "path": "src/first.rs",
                    "oldText": "ctx_top\nold_mid\nctx_bot",
                    "newText": "ctx_top\nnew_mid\nctx_bot",
                }],
            }),
        },
    );
    fixture.emit(
        6,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "edit-2",
                "title": "Edit src/second.rs",
                "kind": "edit",
                "status": "completed",
                "content": [{
                    "type": "diff",
                    "path": "src/second.rs",
                    "oldText": "before",
                    "newText": "after",
                }],
            }),
        },
    );
    fixture.click("session-work-group-5");
    fixture.wait("session-tool-5-1");
    fixture.click("session-tool-5-1");
    let first_diff = fixture.wait("session-work-diff-5-1-0");
    let line_y = first_diff.top() + px(30.0 + 21.6 * 2.5);
    drag(
        &mut fixture,
        point(first_diff.left() + px(14.), line_y),
        point(first_diff.right() - px(14.), line_y),
    );
    assert_eq!(copied(&mut fixture), "new_mid");

    let second = fixture.wait("session-tool-5-2");
    drag(&mut fixture, start_of(second), end_of(second));
    assert_eq!(copied(&mut fixture), "Edited second.rs");
}
