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
