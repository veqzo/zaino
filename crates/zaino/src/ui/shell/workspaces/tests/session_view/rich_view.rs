//! Rich View tabs, bars and interactive table tests (#450).

use super::*;
use gpui::{ClipboardItem, ClipboardKind, MouseButton, point};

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

#[expect(
    clippy::needless_pass_by_value,
    reason = "test helper takes ownership of the widgets JSON it wraps"
)]
#[expect(clippy::expect_used, reason = "the test fixture JSON must deserialize")]
fn view_event(widgets: serde_json::Value) -> SessionEventKind {
    serde_json::from_value(serde_json::json!({
        "kind": "agent_view",
        "view": {"version": 1, "title": "Report", "widgets": widgets}
    }))
    .expect("valid AgentView event")
}

#[gpui::test]
async fn rich_view_fades_eight_top_level_callouts(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    fixture.emit(
        1,
        view_event(serde_json::Value::Array(vec![
            serde_json::json!({"type":"callout","text":"Note"});
            8
        ])),
    );
    fixture.wait("session-view-1");
    assert!(fixture.view.drawn_bounds("session-view-fade-1").is_some());
}

#[gpui::test]
async fn rich_view_preparing_in_mixed_group(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    for (seq, title) in [(1, "other"), (2, "render_view")] {
        fixture.emit(seq,SessionEventKind::AgentUpdate{update:serde_json::json!({"sessionUpdate":"tool_call","kind":"execute","toolCallId":title,"title":title,"status":"in_progress"})});
    }
    fixture.wait("session-work-group-1");
    assert!(
        fixture
            .view
            .drawn_bounds("session-preparing-view-1")
            .is_some()
    );
}

#[gpui::test]
async fn rich_view_copy_preserves_message_order(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    fixture.emit(
        1,
        SessionEventKind::AgentMessageChunk {
            text: "**Before**".into(),
        },
    );
    fixture.emit(
        2,
        view_event(serde_json::json!([{"type":"callout","text":"Done"}])),
    );
    fixture.emit(
        3,
        SessionEventKind::AgentMessageChunk {
            text: "After".into(),
        },
    );
    fixture.wait("session-agent-3");
    click_copy_message(&mut fixture, 1);
    assert_eq!(
        read_clipboard(&mut fixture),
        "**Before**\nReport\nDone\nAfter"
    );
}

#[gpui::test]
async fn rich_view_keyboard_actions(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    fixture.emit(
        1,
        view_event(serde_json::json!([{"type":"tabs","tabs":[
            {"label":"First","widgets":[{"type":"callout","text":"Start"}]},
            {"label":"Second","widgets":[{"type":"table","columns":["Name"],"rows":[["b"],["a"]]}]}
        ]}])),
    );
    fixture.click("session-view-tab-1-0-0");
    fixture.view.simulate_keystrokes("tab enter");
    fixture.wait("session-view-table-head-1-0-1-0-0");
    fixture.view.simulate_keystrokes("tab enter");
    fixture.view.run_until_parked_with_frame();
    let a = fixture.wait("session-view-table-row-1-0-1-0-1");
    let b = fixture.wait("session-view-table-row-1-0-1-0-0");
    assert!(a.top() < b.top());
    clear_clipboard(&mut fixture);
    fixture.view.simulate_keystrokes("tab enter");
    fixture.view.run_until_parked_with_frame();
    assert!(read_clipboard(&mut fixture).starts_with("Report\n"));
    fixture.click("session-view-tab-1-0-0");
    fixture.view.simulate_keystrokes("shift-tab enter");
    fixture.wait("view-tab-frame");
}

#[gpui::test]
async fn rich_view_outside_link_warns_on_hover(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    fixture.emit(
        1,
        view_event(serde_json::json!([{"type":"file_link","path":"/work/other/tab_bar.rs"}])),
    );
    let link = fixture.wait("view-file-link");
    fixture
        .view
        .simulate_mouse_move(link.center(), None, Modifiers::default());
    fixture.advance(800);
    assert!(
        fixture
            .view
            .drawn_bounds("tooltip-Outside the Workspace: /work/other/tab_bar.rs")
            .is_some()
    );
}

#[gpui::test]
async fn rich_view_nested_graphs_keep_independent_details(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    let group = |title| {
        serde_json::json!({"type":"tabs","tabs":[
            {"label":"Files","widgets":[
                {"type":"file_link","path":"src/lib.rs"},
                {"type":"graph","nodes":[{"id":"a","title":title,"detail":"File","path":"src/main.rs"}],"edges":[]}
            ]},
            {"label":"Other","widgets":[{"type":"callout","text":"Note"}]}
        ]})
    };
    fixture.emit(
        1,
        view_event(serde_json::json!([group("One"), group("Two")])),
    );
    fixture.wait("session-view-1");
    for selector in ["view-widget-1-0-0-0", "view-widget-1-1-0-0"] {
        assert!(fixture.view.drawn_bounds(selector).is_some());
    }
    for selector in ["view-widget-1-0-0-1", "view-widget-1-1-0-1"] {
        let before = fixture.wait(selector);
        fixture
            .view
            .simulate_click(before.center(), Modifiers::default());
        fixture.view.run_until_parked_with_frame();
        assert!(fixture.wait(selector).size.height > before.size.height);
    }
}

fn click_copy_message(fixture: &mut Fixture, seq: u64) {
    let selector: &'static str = Box::leak(format!("session-copy-message-{seq}").into_boxed_str());
    let bounds = fixture.wait(selector);
    clear_clipboard(fixture);
    fixture
        .view
        .simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::default());
    fixture
        .view
        .simulate_mouse_up(bounds.center(), MouseButton::Left, Modifiers::default());
    fixture.view.run_until_parked_with_frame();
}

#[gpui::test]
async fn view_copy_action_stays_below_the_frame(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    fixture.emit(
        1,
        view_event(serde_json::json!([{"type": "metric", "label": "passed", "value": "1"}])),
    );
    let frame = fixture.wait("session-view-1");
    let copy = fixture.wait("session-copy-message-1");
    assert!(copy.top() >= frame.bottom());
}

#[gpui::test]
async fn rich_view_tabs_switch_content_and_keep_their_choice(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    fixture.emit(
        1,
        view_event(serde_json::json!([{
            "type": "tabs",
            "tabs": [
                {"label": "First", "widgets": [{"type": "table", "columns": ["Tab"], "rows": [["first"]]}]},
                {"label": "Second", "widgets": [{"type": "table", "columns": ["Tab"], "rows": [["second"]]}]}
            ]
        }])),
    );
    fixture.wait("session-view-1");
    fixture.wait("session-view-tab-1-0-0");
    fixture.wait("session-view-tab-1-0-1");
    assert!(
        fixture
            .view
            .drawn_bounds("session-view-table-row-1-0-0-0-0")
            .is_some()
    );
    assert!(
        fixture
            .view
            .drawn_bounds("session-view-table-row-1-0-1-0-0")
            .is_none()
    );

    fixture.click("session-view-tab-1-0-1");
    assert!(
        fixture
            .view
            .drawn_bounds("session-view-table-row-1-0-1-0-0")
            .is_some()
    );
    assert!(
        fixture
            .view
            .drawn_bounds("session-view-table-row-1-0-0-0-0")
            .is_none()
    );

    // A later event re-renders the timeline; the chosen tab stays.
    fixture.emit(
        2,
        SessionEventKind::AgentMessageChunk {
            text: "Still on the second tab.".into(),
        },
    );
    fixture.wait("session-agent-2");
    assert!(
        fixture
            .view
            .drawn_bounds("session-view-table-row-1-0-1-0-0")
            .is_some()
    );
    assert!(
        fixture
            .view
            .drawn_bounds("session-view-table-row-1-0-0-0-0")
            .is_none()
    );
}

#[gpui::test]
async fn rich_view_table_sorts_numbers_and_never_changes_stored_rows(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    fixture.emit(
        1,
        view_event(serde_json::json!([{
            "type": "table",
            "columns": ["Name", "Count"],
            "rows": [["b", "10"], ["a", "2"], ["c", "3.5"]]
        }])),
    );
    fixture.wait("session-view-1");
    fixture.wait("session-view-table-head-1-0-1");
    assert!(
        fixture
            .view
            .drawn_bounds("session-view-table-filter-1-0")
            .is_none()
    );

    fixture.click("session-view-table-head-1-0-1");
    let two = fixture.wait("session-view-table-row-1-0-1");
    let three_half = fixture.wait("session-view-table-row-1-0-2");
    let ten = fixture.wait("session-view-table-row-1-0-0");
    assert!(two.origin.y < three_half.origin.y && three_half.origin.y < ten.origin.y);

    fixture.click("session-view-table-head-1-0-1");
    let ten = fixture.wait("session-view-table-row-1-0-0");
    let three_half = fixture.wait("session-view-table-row-1-0-2");
    let two = fixture.wait("session-view-table-row-1-0-1");
    assert!(ten.origin.y < three_half.origin.y && three_half.origin.y < two.origin.y);

    click_copy_message(&mut fixture, 1);
    assert_eq!(
        read_clipboard(&mut fixture),
        "Report\nName\tCount\nb\t10\na\t2\nc\t3.5"
    );
}

#[gpui::test]
async fn rich_view_table_filter_appears_over_ten_rows_and_updates_the_fade(
    app: &mut TestAppContext,
) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    let rows: Vec<_> = (0..13)
        .map(|index| serde_json::json!([format!("Row {}", index + 1), format!("{}", index + 1)]))
        .collect();
    let expected: String = format!(
        "Report\nName\tCount\n{}",
        (1..=13)
            .map(|index| format!("Row {index}\t{index}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    fixture.emit(
        1,
        view_event(serde_json::json!([{
            "type": "table",
            "columns": ["Name", "Count"],
            "rows": rows
        }])),
    );
    fixture.wait("session-view-1");
    fixture.wait("session-view-table-filter-1-0");
    assert!(fixture.view.drawn_bounds("session-view-fade-1").is_some());

    fixture.click("session-view-table-filter-1-0");
    fixture.view.simulate_input("row 3");
    fixture.view.run_until_parked_with_frame();
    assert!(
        fixture
            .view
            .drawn_bounds("session-view-table-row-1-0-2")
            .is_some()
    );
    assert!(
        fixture
            .view
            .drawn_bounds("session-view-table-row-1-0-0")
            .is_none()
    );
    assert!(
        fixture
            .view
            .drawn_bounds("session-view-table-row-1-0-11")
            .is_none()
    );
    assert!(fixture.view.drawn_bounds("session-view-fade-1").is_none());

    click_copy_message(&mut fixture, 1);
    assert_eq!(read_clipboard(&mut fixture), expected);
}

#[gpui::test]
async fn chart_value_with_unit_fits_one_line_at_both_scales(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    fixture.emit(
        1,
        view_event(serde_json::json!([{
            "type": "chart",
            "unit": "lines",
            "bars": [{"label": "Source", "value": 9806}]
        }])),
    );
    for rem in [16., 24.] {
        fixture.view.update(|window, _| {
            window.set_rem_size(px(rem));
            crate::ui::full_redraw(window);
        });
        fixture.view.run_until_parked_with_frame();
        let row = fixture.wait("session-view-bar-1-0-0");
        let value = fixture.wait("session-view-bar-value-1-0-0");
        assert!(value.size.height <= row.size.height, "{value:?} in {row:?}");
        assert!(value.size.width >= px(60. * rem / 16.));
        assert!(value.right() <= row.right());
    }
}

#[gpui::test]
async fn rich_view_chart_lengths_hover_and_focus_show_exact_values(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    fixture.emit(
        1,
        view_event(serde_json::json!([{
            "type": "chart",
            "unit": "s",
            "bars": [
                {"label": "zero", "value": 0},
                {"label": "negative", "value": -4},
                {"label": "positive", "value": 4},
                {"label": "tiny", "value": 0.001}
            ]
        }])),
    );
    fixture.wait("session-view-1");
    let zero = fixture.wait("session-view-bar-1-0-0");
    assert_eq!(zero.size.height, px(24.0));
    let negative = fixture.wait("session-view-bar-1-0-1");
    let positive = fixture.wait("session-view-bar-1-0-2");
    let negative_fill = fixture.wait("session-view-bar-fill-1-0-1");
    let positive_fill = fixture.wait("session-view-bar-fill-1-0-2");
    let tiny_fill = fixture.wait("session-view-bar-fill-1-0-3");
    assert_eq!(negative_fill.size.width, positive_fill.size.width);
    assert!(positive_fill.size.width > px(0.0));
    assert!(tiny_fill.size.width > px(0.0));
    assert!(tiny_fill.size.width < positive_fill.size.width);

    fixture.view.simulate_mouse_move(
        point(positive.center().x, positive.center().y),
        None,
        Modifiers::default(),
    );
    fixture.advance(800);
    assert!(fixture.view.drawn_bounds("rich-view-bar-tooltip").is_some());

    fixture
        .view
        .simulate_click(negative.center(), Modifiers::default());
    fixture.view.run_until_parked_with_frame();
    assert!(
        fixture
            .view
            .drawn_bounds("rich-view-bar-focus-tooltip")
            .is_some()
    );
    assert!(
        fixture
            .view
            .drawn_bounds("session-view-bar-value-1-0-1")
            .is_some()
    );
    assert!(
        fixture
            .view
            .drawn_bounds("session-view-bar-value-1-0-2")
            .is_some()
    );
    assert!(
        fixture
            .view
            .drawn_bounds("session-view-bar-value-1-0-3")
            .is_some()
    );
    assert!(
        fixture
            .view
            .drawn_bounds("session-view-bar-value-1-0-0")
            .is_some()
    );
}

#[gpui::test]
async fn rich_view_tabs_fade_follows_the_active_tab_content(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    let rows: Vec<_> = (0..13)
        .map(|index| serde_json::json!([format!("Row {}", index + 1), format!("{}", index + 1)]))
        .collect();
    fixture.emit(
        1,
        view_event(serde_json::json!([{
            "type": "tabs",
            "tabs": [
                {"label": "Short", "widgets": [{"type": "callout", "text": "short"}]},
                {"label": "Tall", "widgets": [{
                    "type": "table",
                    "columns": ["Name", "Count"],
                    "rows": rows
                }]}
            ]
        }])),
    );
    fixture.wait("session-view-1");
    fixture.wait("session-view-tab-1-0-1");
    assert!(fixture.view.drawn_bounds("session-view-fade-1").is_none());

    fixture.click("session-view-tab-1-0-1");
    assert!(
        fixture
            .view
            .drawn_bounds("session-view-table-filter-1-0-1-0")
            .is_some()
    );
    assert!(fixture.view.drawn_bounds("session-view-fade-1").is_some());

    fixture.click("session-view-tab-1-0-0");
    assert!(fixture.view.drawn_bounds("session-view-fade-1").is_none());
}

#[gpui::test]
async fn rich_view_tabs_use_remaining_inline_height(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    let mut widgets = vec![serde_json::json!({"type":"callout","text":"Note"}); 4];
    widgets.push(serde_json::json!({"type":"tabs","tabs":[
        {"label":"Data","widgets":[
            {"type":"table","columns":["Name"],"rows":[["a"],["b"],["c"],["d"],["e"]]},
            {"type":"table","columns":["More"],"rows":[["f"]]}
        ]},
        {"label":"Other","widgets":[{"type":"callout","text":"Done"}]}
    ]}));
    fixture.emit(1, view_event(widgets.into()));
    fixture.wait("session-view-table-head-1-4-0-0-0");
    fixture.wait("session-view-fade-1");
    let last = "session-view-table-head-1-4-0-1-0";
    assert!(fixture.view.drawn_bounds(last).is_none());
    fixture.click("session-open-tab-1");
    fixture.wait("view-tab-frame");
    fixture.wait(last);
}
