//! Paint order of the layers above the page.

use gpui::{Background, Quad};

use super::*;
use crate::theme::colors;

fn quads(fixture: &mut Fixture) -> (f32, Vec<Quad>) {
    fixture
        .view
        .update(|window, _| (window.scale_factor(), window.painted_quads()))
}

fn encloses(outer: Bounds<Pixels>, quad: &Quad, scale: f32) -> bool {
    outer.scale(scale).contains(&quad.bounds.center())
}

#[gpui::test]
async fn a_dialog_covers_the_animation_layers(app: &mut TestAppContext) {
    let mut fixture = Fixture::base(app).await.unwrap();
    fixture.record(
        1,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({"sessionUpdate": "agent_thought_chunk"}),
        },
    );
    fixture.open_session();
    fixture.wait("session-thinking");
    fixture.activate();
    fixture.client.set_session_state(
        &fixture.session_id,
        zaino_protocol::SessionStateKind::Running,
    );
    fixture.emit(
        2,
        SessionEventKind::StateChanged {
            state: zaino_protocol::SessionStateKind::Running,
            reason: None,
            error: None,
        },
    );
    let pulse: &'static str = format!("session-pulse-{}", fixture.session_id).leak();
    fixture.wait(pulse);
    let session = fixture.session_id.clone();
    let shell = fixture.shell.clone();
    fixture.view.update(|window, cx| {
        shell.update(cx, |shell, cx| shell.open_pin(&session, window, cx));
    });
    fixture.wait("ticket-pin-input");
    fixture.settle(Duration::from_secs(1));

    let body = fixture.wait("ticket-pin-dialog");
    let ring = fixture.wait(pulse);
    let window_width = fixture
        .view
        .update(|window, _| window.viewport_size().width);
    let (scale, quads) = quads(&mut fixture);
    let scrim = quads
        .iter()
        .position(|quad| {
            quad.bounds.size.width >= window_width.scale(scale)
                && quad.background != Background::from(colors::BG_WINDOW.to_hsla())
        })
        .expect("the dialog scrim");
    // The list is in paint order.
    let above: Vec<_> = quads
        .iter()
        .skip(scrim + 1)
        .filter(|quad| !encloses(body, quad, scale))
        .map(|quad| quad.bounds)
        .collect();
    assert!(
        above.is_empty(),
        "drawn over the dialog: {above:?}, ring {ring:?}"
    );
}
