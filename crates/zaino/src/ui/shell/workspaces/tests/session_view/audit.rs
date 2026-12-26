use super::*;
use gpui::Background;

fn background_at(fixture: &mut Fixture, bounds: Bounds<Pixels>) -> Background {
    let scale = fixture.view.update(|window, _| window.scale_factor());
    let target = bounds.scale(scale);
    let quads = fixture.view.update(|window, _| window.painted_quads());
    quads
        .iter()
        .find(|quad| {
            (quad.bounds.left().as_f32() - target.left().as_f32()).abs() <= 1.0
                && (quad.bounds.right().as_f32() - target.right().as_f32()).abs() <= 1.0
                && (quad.bounds.top().as_f32() - target.top().as_f32()).abs() <= 1.0
                && (quad.bounds.bottom().as_f32() - target.bottom().as_f32()).abs() <= 1.0
        })
        .map(|quad| quad.background)
        .expect("a painted element at the bounds rect")
}

fn seed_large_effective(client: &MockDaemonClient, drifted: bool) {
    use zaino_protocol::{
        ConfigCategoryKind, EffectiveComputeResult, EffectiveConfigRowDto, HarnessKind,
        ItemSourceDto, LoadTimingKind, TokenEstimateDto,
    };
    client.set_effective_result(EffectiveComputeResult {
        dir: "/work/project".into(),
        harness: HarnessKind::DEFAULT,
        machine: "test".into(),
        role_id: None,
        role_name: None,
        policy_id: None,
        harness_installed: true,
        directory_issue: None,
        total_at_start_tokens: 1200,
        warnings: Vec::new(),
        rows: vec![EffectiveConfigRowDto {
            name: "style".into(),
            path: "rules/style.md".into(),
            category: ConfigCategoryKind::Skills,
            timing: LoadTimingKind::AtStart,
            source: ItemSourceDto::Zaino {
                store_path: "rules/style.md".into(),
                drifted,
                overridden_by_project: false,
            },
            tokens: TokenEstimateDto::Exact { tokens: 1050 },
        }],
    });
}

fn compute_effective(fixture: &mut Fixture) {
    fixture.click("agent-config-effective");
    fixture.click("effective-directory");
    fixture.view.simulate_input("/work/project");
    fixture.view.simulate_keystrokes("enter");
    fixture.wait_until("effective compute", |fixture| {
        !fixture.client.effective_calls().is_empty()
    });
}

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

#[gpui::test]
async fn drift_dot_uses_the_same_colour_in_files_and_effective(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    seed_agent_config(&fixture.client);
    seed_large_effective(&fixture.client, true);
    enable_reduce_motion(&mut fixture);
    fixture.click("nav-agent-config");
    let files_dot = fixture.wait("file-drift-dot-skills/pkce/SKILL.md");
    let files_color = background_at(&mut fixture, files_dot);
    compute_effective(&mut fixture);
    let effective_dot = fixture.wait("effective-drift-dot-AT START-0");
    let effective_color = background_at(&mut fixture, effective_dot);
    assert_eq!(
        files_color, effective_color,
        "Files and Effective drift dots differ"
    );
    assert_eq!(
        effective_color,
        Background::from(crate::theme::colors::ACCENT.to_hsla())
    );
}

#[gpui::test]
async fn ticket_details_button_labels_are_centred_at_both_scales(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.freeze_motion();
    let mut progress = ticket_progress(
        42,
        Some(mock_ticket("Test", TicketState::Open)),
        None,
        false,
        Some(crate::model::progress::now_epoch_ms()),
        None,
    );
    progress.pinned = true;
    fixture.set_progress(1, progress);
    fixture.open_session();
    fixture.wait("session-progress-pill");
    fixture.click("session-progress-pill");
    fixture.wait("ticket-details");
    for base in [16.0_f32, 24.0] {
        fixture.view.update(|window, _| {
            window.set_rem_size(px(base));
            crate::ui::full_redraw(window);
        });
        fixture.view.run_until_parked_with_frame();
        for selector in [
            "ticket-details-refresh",
            "ticket-details-open-github",
            "ticket-details-change",
            "ticket-details-unpin",
        ] {
            let button = fixture.wait(selector);
            let label_selector: &'static str = format!("{selector}-label").leak();
            let label = fixture.wait(label_selector);
            let delta = (label.center().y - button.center().y).abs();
            assert!(
                delta <= px(1.0),
                "{selector} label is not vertically centred at {base}px rem: button {button:?}, label {label:?}"
            );
        }
    }
}

#[gpui::test]
async fn new_session_model_field_text_is_centred_at_both_scales(app: &mut TestAppContext) {
    let mut fixture = new_session_fixture(app).await.unwrap();
    fixture.activate();
    fixture.freeze_motion();
    fixture.click(model_selector(PRIMARY, "large"));
    fixture.wait("model-override");
    fixture.click("model-override");
    fixture.view.simulate_input("abc");
    fixture.view.run_until_parked_with_frame();
    for base in [16.0_f32, 24.0] {
        if (base - 16.0).abs() > f32::EPSILON {
            fixture
                .view
                .simulate_resize(gpui::size(px(1920.0), px(1080.0)));
            fixture.view.update(|window, _| {
                window.set_rem_size(px(base));
                crate::ui::full_redraw(window);
            });
            fixture.view.run_until_parked_with_frame();
        }
        let field = fixture.wait("model-override");
        let scale = fixture.view.update(|window, _| window.scale_factor());
        let field_scaled = field.scale(scale);
        let quads = fixture.view.update(|window, _| window.painted_quads());
        let caret = quads
            .iter()
            .rev()
            .find(|quad| {
                quad.background == Background::from(crate::theme::colors::TEXT.to_hsla())
                    && quad.bounds.size.width.as_f32() <= 2.0
                    && quad.bounds.center().x.as_f32() >= field_scaled.left().as_f32()
                    && quad.bounds.center().x.as_f32() <= field_scaled.right().as_f32()
                    && quad.bounds.center().y.as_f32() >= field_scaled.top().as_f32()
                    && quad.bounds.center().y.as_f32() <= field_scaled.bottom().as_f32()
            })
            .expect("caret in model field");
        let delta = (caret.bounds.center().y.as_f32() - field_scaled.center().y.as_f32()).abs();
        assert!(
            delta <= 1.5,
            "model field text is not centred at {base}px rem: caret {:?}, field {field_scaled:?}",
            caret.bounds
        );
    }
}

#[gpui::test]
async fn effective_numbers_use_thousands_separators_and_harness_names_fit(
    app: &mut TestAppContext,
) {
    let mut fixture = Fixture::new(app).await.unwrap();
    seed_large_effective(&fixture.client, false);
    enable_reduce_motion(&mut fixture);
    fixture.click("nav-agent-config");
    compute_effective(&mut fixture);
    fixture.wait("effective-total");
    assert!(
        fixture
            .view
            .drawn_bounds("effective-total-value-≈1,200")
            .is_some(),
        "Effective total lacks a thousands separator"
    );
    fixture.wait("effective-row-AT START-0");
    assert!(
        fixture
            .view
            .drawn_bounds("effective-token-AT START-0-≈1,050")
            .is_some(),
        "Effective row tokens lack a thousands separator"
    );
    for harness in HarnessKind::ALL {
        let cell_selector: &'static str = format!("effective-harness-{}", harness.as_str()).leak();
        let name_selector: &'static str =
            format!("effective-harness-name-{}", harness.as_str()).leak();
        let cell = fixture.wait(cell_selector);
        let name = fixture.wait(name_selector);
        assert!(
            name.left() >= cell.left() && cell.right() - name.right() >= px(2.0),
            "{} name does not fit in its Harness switch cell: name {name:?}, cell {cell:?}",
            harness.as_str()
        );
    }
}
