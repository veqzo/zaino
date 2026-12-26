use super::*;
use gpui::Background;

#[gpui::test]
async fn tab_strip_scrollbar_clears_active_underline_and_border_reaches_panel(
    app: &mut TestAppContext,
) {
    let (mut fixture, sessions) = tabs_fixture(app, 8).await.unwrap();
    fixture
        .view
        .simulate_resize(gpui::size(px(1280.0), px(800.0)));
    fixture.wait("session-sess-1");
    fixture.freeze_motion();
    fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        shell.state.navigate(super::super::NavRoute::Workspace);
        shell.change_workspace_tabs(cx, |model| {
            let mut changed = false;
            for id in &sessions {
                changed |= model.open_session(id, false);
            }
            changed
        });
    });
    fixture.wait("tab-7");
    fixture.advance(300);
    let underline = fixture.wait("tab-underline");
    let thumb = fixture.wait("scrollbar-x-workspace-tabs");
    assert!(
        thumb.bottom() <= underline.top(),
        "tab strip scrollbar covers the active underline: thumb {thumb:?}, underline {underline:?}"
    );
    let strip = fixture.wait("workspace-tabs");
    let panel = fixture.wait("panel-toggle");
    let scale = fixture.view.update(|window, _| window.scale_factor());
    let strip_scaled = strip.scale(scale);
    let panel_scaled = panel.scale(scale);
    let quads = fixture.view.update(|window, _| window.painted_quads());
    let border = quads
        .iter()
        .filter(|quad| {
            quad.background == Background::from(crate::theme::colors::BORDER_FAINT.to_hsla())
                && quad.content_mask.bounds.bottom().as_f32()
                    - quad.content_mask.bounds.top().as_f32()
                    <= 4.0
                && (quad.content_mask.bounds.left().as_f32() - strip_scaled.left().as_f32()).abs()
                    <= 0.6
                && (quad.content_mask.bounds.bottom().as_f32() - strip_scaled.bottom().as_f32())
                    .abs()
                    <= 4.0
        })
        .max_by(|left, right| {
            left.content_mask
                .bounds
                .right()
                .as_f32()
                .total_cmp(&right.content_mask.bounds.right().as_f32())
        })
        .expect("tab bar bottom border");
    assert!(
        border.content_mask.bounds.right().as_f32() >= panel_scaled.right().as_f32() - 0.6,
        "tab bar bottom border stops before the Panel button: border {:?}, panel {:?}",
        border.content_mask.bounds,
        panel_scaled
    );
}
