//! Rich View tabs: full view, focus, restore, zoom and pan (#452).

use super::*;
use gpui::{MouseButton, ScrollDelta, point, px};

fn graph_widget(nodes: usize) -> serde_json::Value {
    let node_list: Vec<_> = (0..nodes)
        .map(|i| serde_json::json!({"id": format!("n{i}"), "title": format!("Node {i}")}))
        .collect();
    let edges: Vec<_> = (1..nodes)
        .map(|i| serde_json::json!({"from": format!("n{}", i - 1), "to": format!("n{i}")}))
        .collect();
    serde_json::json!({"type": "graph", "nodes": node_list, "edges": edges})
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "test helper takes ownership of the widgets JSON it wraps"
)]
#[expect(clippy::expect_used, reason = "the test fixture JSON must deserialize")]
fn view_event(title: &str, widgets: serde_json::Value) -> SessionEventKind {
    serde_json::from_value(serde_json::json!({
        "kind": "agent_view",
        "view": {"version": 1, "title": title, "widgets": widgets},
    }))
    .expect("valid AgentView event")
}

#[expect(clippy::expect_used, reason = "the test writes its own tab layout")]
fn write_layout(
    runtime: &tokio::runtime::Runtime,
    path: &std::path::Path,
    workspace: &str,
    session: &str,
    seq: u64,
) {
    let layout = serde_json::json!({
        "current": workspace,
        "sets": { workspace: {
            "tabs": [
                {"kind": "session", "value": session},
                {"kind": "view", "value": {"session": session, "seq": seq, "title": "Restored view"}},
            ],
            "active": {"kind": "view", "value": {"session": session, "seq": seq, "title": "Restored view"}},
        }},
    });
    let saved = path.to_owned();
    runtime
        .block_on(async move {
            tokio::task::spawn_blocking(move || std::fs::write(saved, layout.to_string())).await
        })
        .expect("tab layout writer")
        .expect("write tab layout");
}

#[gpui::test]
async fn view_tab_shows_full_content_and_focuses_the_open_tab(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    let rows: Vec<_> = (1..=20)
        .map(|i| serde_json::json!([format!("Suite {i}"), format!("{i}s")]))
        .collect();
    let widgets = serde_json::json!([
        graph_widget(16),
        {"type": "table", "columns": ["A", "B"], "rows": rows},
    ]);
    fixture.emit(1, view_event("Big graph", widgets));
    fixture.wait("session-view-1");
    assert!(fixture.view.drawn_bounds("session-graph-node-15").is_none());
    assert!(
        fixture
            .view
            .drawn_bounds("session-view-table-row-1-1-19")
            .is_none()
    );
    assert!(fixture.wait("session-view-1").size.height <= px(480.0));
    fixture.wait("session-open-tab-1");

    fixture.click("session-open-tab-1");
    fixture.wait("view-tab-frame");
    fixture.wait("session-graph-node-15");
    fixture.wait("session-view-table-row-1-1-19");
    let frame = fixture.wait("view-tab-frame");
    assert!(frame.size.height > px(480.0));
    let tabs = fixture.root_shell.read_with(&fixture.view, |shell, _| {
        (
            shell.workspace_shell.model.tabs().to_vec(),
            shell.workspace_shell.model.active().cloned(),
        )
    });
    assert_eq!(tabs.0.len(), 2);
    assert!(matches!(tabs.1, Some(Tab::View { .. })));

    // Returning to the message and clicking again focuses the existing tab.
    fixture.click("tab-label-0");
    fixture.wait("session-open-tab-1");
    fixture.click("session-open-tab-1");
    fixture.wait("session-graph-node-15");
    assert!(fixture.view.drawn_bounds("tab-label-2").is_none());
    assert_eq!(
        fixture.root_shell.read_with(&fixture.view, |shell, _| {
            shell.workspace_shell.model.tabs().len()
        }),
        2
    );
}

#[gpui::test]
async fn archived_session_tabs_are_not_restored(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    f.wait(format!("session-{}", f.session_id).leak());
    let workspace = f.root_shell.read_with(&f.view, |shell, _| {
        shell.workspace_shell.model.current().unwrap().to_owned()
    });
    f.client
        .session_archive(zaino_protocol::SessionArchiveParams {
            session_id: f.session_id.clone(),
        })
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workspace-tabs.json");
    write_layout(&f.runtime, &path, &workspace, &f.session_id, 2);
    f.view.background_executor().allow_parking();
    let init = f.client.initialize().await.unwrap();
    let client = f.client.clone();
    f.root_shell.update(&mut f.view, |shell, cx| {
        shell
            .workspace_shell
            .model
            .replace(crate::model::workspaces::Workspaces::default());
        shell.workspace_shell.path = Some(path);
        shell.workspace_shell.loaded = false;
        shell.attach_daemon(client, init, None, cx);
    });
    f.wait_until("restored Session list", |f| {
        f.root_shell.read_with(&f.view, |shell, _| {
            shell.workspace_shell.model.lists_loaded()
        })
    });
    assert!(f.view.drawn_bounds("tab-label-0").is_none());
    assert!(f.view.drawn_bounds("tab-label-1").is_none());
    assert_eq!(
        f.client.session_subscribe_calls(),
        Vec::<zaino_protocol::SessionSubscribeParams>::new()
    );
}

#[gpui::test]
async fn restored_view_tab_reads_second_history_page(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.wait(format!("session-{}", fixture.session_id).leak());
    let workspace = fixture.root_shell.read_with(&fixture.view, |shell, _| {
        shell.workspace_shell.model.current().unwrap().to_owned()
    });
    let session = fixture
        .client
        .session_get(SessionGetParams {
            session_id: fixture.session_id.clone(),
        })
        .await
        .unwrap()
        .session;
    fixture.client.set_session_subscribe_pages(vec![
        subscribe_page(
            &session,
            vec![replay_event(&fixture.session_id, 1, "Before")],
            true,
            2,
        ),
        subscribe_page(
            &session,
            vec![SessionEventEnvelope {
                session_id: fixture.session_id.clone(),
                seq: 2,
                timestamp_ms: 0,
                event: view_event("Restored view", serde_json::json!([graph_widget(2)])),
            }],
            false,
            2,
        ),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workspace-tabs.json");
    write_layout(&fixture.runtime, &path, &workspace, &fixture.session_id, 2);
    let sessions = fixture
        .client
        .session_list(zaino_protocol::SessionListParams::default())
        .await
        .unwrap();
    let held = fixture.client.hold_session_list();
    let (release_layout, held_layout) = tokio::sync::oneshot::channel();
    fixture.view.background_executor().allow_parking();
    let init = fixture.client.initialize().await.unwrap();
    let client = fixture.client.clone();
    fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        shell
            .workspace_shell
            .model
            .replace(crate::model::workspaces::Workspaces::default());
        shell.workspace_shell.path = Some(path.clone());
        shell.workspace_shell.loaded = false;
        shell.workspace_shell.layout_load = Some(held_layout);
        shell.attach_daemon(client.clone(), init.clone(), None, cx);
    });
    fixture.view.run_until_parked_with_frame();
    // Finish reconnect redraws before the cached tab bar gets its layout.
    fixture.runtime.block_on(tokio::task::yield_now());
    fixture.advance(0);
    release_layout.send(()).unwrap();
    fixture.wait("tab-label-1");
    fixture.click("tab-label-1");
    held.send(Ok(sessions)).unwrap();
    fixture.wait("view-tab-frame");
    fixture.wait("session-graph-node-0");
}

#[gpui::test]
async fn restored_view_tab_replays_the_view_and_handles_a_missing_view(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.wait(format!("session-{}", fixture.session_id).leak());
    let workspace = fixture.root_shell.read_with(&fixture.view, |shell, _| {
        shell.workspace_shell.model.current().unwrap().to_owned()
    });
    fixture.client.record_session_event(SessionEventEnvelope {
        session_id: fixture.session_id.clone(),
        seq: 1,
        timestamp_ms: 0,
        event: view_event("Restored view", serde_json::json!([graph_widget(2)])),
    });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workspace-tabs.json");
    write_layout(&fixture.runtime, &path, &workspace, &fixture.session_id, 1);
    fixture.view.background_executor().allow_parking();
    let init = fixture.client.initialize().await.unwrap();
    let client = fixture.client.clone();
    fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        shell
            .workspace_shell
            .model
            .replace(crate::model::workspaces::Workspaces::default());
        shell.workspace_shell.path = Some(path.clone());
        shell.workspace_shell.loaded = false;
        shell.attach_daemon(client.clone(), init.clone(), None, cx);
    });
    fixture.wait("tab-label-1");
    fixture.click("tab-label-1");
    fixture.wait("view-tab-frame");
    fixture.wait("session-graph-node-0");

    // A restored tab whose view event is not in the Session history shows a notice.
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("workspace-tabs.json");
    write_layout(
        &fixture.runtime,
        &missing,
        &workspace,
        &fixture.session_id,
        99,
    );
    fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        shell
            .workspace_shell
            .model
            .replace(crate::model::workspaces::Workspaces::default());
        shell.workspace_shell.path = Some(missing.clone());
        shell.workspace_shell.loaded = false;
        shell.attach_daemon(client, init, None, cx);
    });
    fixture.wait("tab-label-1");
    fixture.click("tab-label-1");
    let mut probe = fixture.view.clone();
    fixture.wait_until("missing view notice", move |_| {
        probe.drawn_bounds("view-tab-missing").is_some()
    });
    assert!(fixture.view.drawn_bounds("view-tab-frame").is_none());
}

#[gpui::test]
async fn view_tab_graph_zooms_with_wheel_keys_fit_and_pans_by_drag(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    fixture.emit(
        1,
        view_event(
            "Diagram",
            serde_json::json!([
                {"type": "graph", "nodes": [
                    {"id":"a","title":"Client","detail":"Connect"},
                    {"id":"b","title":"Daemon","detail":"Serve"},
                    {"id":"c","title":"Harness","detail":"Run"},
                ], "edges":[{"from":"a","to":"b"},{"from":"b","to":"c"}]}
            ]),
        ),
    );
    fixture.click("session-open-tab-1");
    fixture.wait("view-tab-graph-0");
    let viewport = fixture.wait("view-tab-graph-0");
    let node = fixture.wait("session-graph-node-0");
    let width = node.size.width;

    // Wheel over the graph zooms in.
    fixture.view.simulate_event(gpui::ScrollEvent {
        position: node.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(-40.))),
        ..Default::default()
    });
    fixture.view.run_until_parked_with_frame();
    let zoomed = fixture.wait("session-graph-node-0");
    assert!(zoomed.size.width > width);

    // Fit returns to the original size.
    fixture.click("view-tab-graph-fit-0");
    let fitted = fixture.wait("session-graph-node-0");
    assert!((fitted.size.width - width).abs() < px(0.5));

    // Keys zoom in and reset to fit.
    fixture.click("session-graph-node-0");
    fixture.view.simulate_keystrokes("=");
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.wait("session-graph-node-0").size.width > width);
    fixture.view.simulate_keystrokes("0");
    fixture.view.run_until_parked_with_frame();
    assert!((fixture.wait("session-graph-node-0").size.width - width).abs() < px(0.5));

    // Dragging in an empty area pans the diagram.
    let before = fixture.wait("session-graph-node-0");
    let start = point(viewport.left() + px(4.0), viewport.top() + px(4.0));
    let end = point(start.x + px(36.0), start.y);
    fixture
        .view
        .simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    fixture
        .view
        .simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
    fixture
        .view
        .simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    fixture.view.run_until_parked_with_frame();
    let after = fixture.wait("session-graph-node-0");
    assert!((after.origin.x - before.origin.x - px(36.0)).abs() < px(1.0));
    assert!((after.origin.y - before.origin.y).abs() < px(1.0));
}

#[gpui::test]
async fn view_tab_graph_nodes_are_all_reachable_with_the_keyboard(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    fixture.emit(
        1,
        view_event("Long graph", serde_json::json!([graph_widget(16)])),
    );
    fixture.click("session-open-tab-1");
    fixture.wait("session-graph-node-0");
    fixture.click("session-graph-node-0");
    fixture.wait("session-graph-detail-0");
    for _ in 0..15 {
        fixture.view.simulate_keystrokes("tab");
    }
    fixture.view.simulate_keystrokes("enter");
    fixture.wait("session-graph-detail-15");
}
