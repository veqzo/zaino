use super::*;
use crate::ui::test_frames::DrawnBounds as _;
use gpui::TestBackgroundExecutorExt as _;
use gpui::{Bounds, Pixels, Platform as _, VisualTestContext};
use std::fmt::Write as _;
use zaino_protocol::{
    BindingSource, HarnessKind, ParentSpec, PermissionOptionDto, SessionEventEnvelope,
    SessionEventKind, SessionGetParams, SessionProgress, SessionStep, SessionSubscribeResult,
    SpecCounts, TicketBinding, TicketData, TicketError, TicketSnapshot, TicketState,
};

const PRIMARY: HarnessKind = HarnessKind::ALL[0];
const ALTERNATE: HarnessKind = HarnessKind::ALL[1];

fn model_selector(harness: HarnessKind, model: &str) -> &'static str {
    format!("new-model-{}-{model}", harness.as_str()).leak()
}

async fn new_session_fixture(app: &mut TestAppContext) -> anyhow::Result<Fixture> {
    let mut fixture = Fixture::new(app).await?;
    fixture.client.set_lineups(
        serde_json::from_value(serde_json::json!({
            "active_id":"one", "lineups":[
                {"id":"one","name":"One","description":"","roles":{
                    "planner":{"harness":PRIMARY.as_str(),"model":"large"},
                    "reviewer":{"harness":ALTERNATE.as_str(),"model":"fast"}
                }},
                {"id":"two","name":"Two","description":"","roles":{
                    "reviewer":{"harness":PRIMARY.as_str(),"model":"small"}
                }}
            ]
        }))?,
        None,
    );
    fixture.wait("session-sess-1");
    fixture.click("new-session-tab");
    fixture.wait(model_selector(PRIMARY, "large"));
    Ok(fixture)
}

mod audit;
mod dialog_keys;
mod feedback;
mod markdown;
mod rich_view;
mod rich_view_tab;
mod selection;
mod undo;
mod window_keys;

#[gpui::test]
async fn new_session_role_pills_show_design_icons_and_neutral_fallback(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.client.set_lineups(
        serde_json::from_value(serde_json::json!({
            "active_id":"roles", "lineups":[
                {"id":"roles","name":"Roles","description":"","roles":{
                    "planner":{"harness":PRIMARY.as_str(),"model":"large"},
                    "Default":{"harness":PRIMARY.as_str(),"model":"large"},
                    "asker":{"harness":ALTERNATE.as_str(),"model":"fast"}
                }}
            ]
        }))
        .unwrap(),
        None,
    );
    fixture.wait("session-sess-1");
    fixture.click("new-session-tab");
    fixture.wait(model_selector(PRIMARY, "large"));
    fixture.wait_until("Lineup refresh", |fixture| {
        fixture
            .root_shell
            .read_with(&fixture.view, |shell, _| !shell.lineups.busy())
    });
    for role in ["planner", "Default", "asker"] {
        let selector: &'static str = format!("role-icon-{role}").leak();
        let icon = fixture.wait(selector);
        assert_eq!(icon.size.width, px(14.0), "{role}");
        assert_eq!(icon.size.height, px(14.0), "{role}");
    }
}

#[gpui::test]
async fn new_session_picks_only_the_selected_harness_models(app: &mut TestAppContext) {
    let mut fixture = new_session_fixture(app).await.unwrap();
    let mut list = fixture
        .client
        .session_list(zaino_protocol::SessionListParams::default())
        .await
        .unwrap();
    list.model_catalogs
        .insert(PRIMARY.as_str().to_owned(), vec!["deep".into()]);
    list.model_catalogs
        .insert(ALTERNATE.as_str().to_owned(), vec!["other".into()]);
    fixture
        .client
        .hold_session_list()
        .send(Ok(list.clone()))
        .unwrap();
    fixture.client.hold_session_list().send(Ok(list)).unwrap();
    fixture.click(model_selector(PRIMARY, "large"));
    fixture.wait("model-choice-deep");
    assert_not_drawn(&mut fixture, &["model-choice-other".into()]);
    fixture.click("model-choice-deep");
    fixture.wait(model_selector(PRIMARY, "deep"));
    fixture.click("role-reviewer");
    fixture.click(model_selector(ALTERNATE, "fast"));
    fixture.click("model-choice-other");
    fixture.wait(model_selector(ALTERNATE, "other"));
}

#[gpui::test]
async fn new_session_resets_model_on_role_and_lineup_changes(app: &mut TestAppContext) {
    let mut fixture = new_session_fixture(app).await.unwrap();
    fixture.click(model_selector(PRIMARY, "large"));
    fixture.click("model-override");
    fixture.view.simulate_input("custom");
    fixture.wait(model_selector(PRIMARY, "custom"));
    fixture.click("role-reviewer");
    fixture.click(model_selector(ALTERNATE, "fast"));
    fixture.click("model-override");
    fixture.view.simulate_input("other");
    fixture.wait(model_selector(ALTERNATE, "other"));
    fixture.click("new-lineup");
    fixture.click("activate-two");
    fixture.wait(model_selector(PRIMARY, "small"));
}

#[gpui::test]
async fn new_session_context_lists_are_popovers_and_keep_the_page_still(app: &mut TestAppContext) {
    let mut fixture = new_session_fixture(app).await.unwrap();
    fixture.wait("new-session-column");
    let column = fixture.wait("new-session-column");
    let title = fixture.wait("new-session-title");

    fixture.click("new-workspace");
    let workspace_menu = fixture.wait("new-workspace-popover");
    assert_eq!(workspace_menu.size.width, px(240.0));
    assert_eq!(fixture.wait("new-session-column").origin, column.origin);
    assert_eq!(fixture.wait("new-session-title").origin, title.origin);
    assert_eq!(fixture.wait("choose-ws-1").size.height, px(32.0));

    fixture
        .view
        .simulate_click(gpui::point(px(4.0), px(4.0)), Modifiers::default());
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.drawn_bounds("new-workspace-popover").is_none());
    assert_eq!(fixture.wait("new-session-column").origin, column.origin);

    fixture.click("new-lineup");
    let lineup_menu = fixture.wait("new-lineup-popover");
    assert_eq!(lineup_menu.size.width, px(260.0));
    assert_eq!(fixture.wait("new-session-column").origin, column.origin);
    fixture.view.simulate_keystrokes("escape");
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.drawn_bounds("new-lineup-popover").is_none());
}

#[gpui::test]
async fn new_session_menus_and_controls_work_with_the_keyboard(app: &mut TestAppContext) {
    let mut fixture = new_session_fixture(app).await.unwrap();
    fixture.click("new-lineup");
    fixture.wait("new-lineup-popover");
    fixture.view.simulate_keystrokes("escape");
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.drawn_bounds("new-lineup-popover").is_none());

    fixture.press_enter();
    fixture.wait("new-lineup-popover");
    fixture.view.simulate_keystrokes("down");
    fixture.view.run_until_parked_with_frame();
    fixture.press_enter();
    fixture.wait(model_selector(PRIMARY, "small"));
    assert!(fixture.view.drawn_bounds("new-lineup-popover").is_none());
}

#[gpui::test]
async fn new_session_previews_workspace_pack(app: &mut TestAppContext) {
    use zaino_protocol::{
        ConfigCategoryKind, EffectiveComputeResult, EffectiveConfigRowDto, ItemSourceDto,
        LoadTimingKind, TokenEstimateDto,
    };
    let mut fixture = new_session_fixture(app).await.unwrap();
    fixture.client.set_effective_result(EffectiveComputeResult {
        dir: "/work/project".into(),
        harness: ALTERNATE,
        machine: "test".into(),
        role_id: Some("reviewer".into()),
        role_name: None,
        policy_id: None,
        harness_installed: true,
        directory_issue: None,
        total_at_start_tokens: 78,
        warnings: vec![],
        rows: vec![
            EffectiveConfigRowDto {
                name: "rules.md".into(),
                path: "rules.md".into(),
                category: ConfigCategoryKind::Rules,
                timing: LoadTimingKind::AtStart,
                source: ItemSourceDto::Project,
                tokens: TokenEstimateDto::Exact { tokens: 73 },
            },
            EffectiveConfigRowDto {
                name: "native-skill".into(),
                path: "native-skill/SKILL.md".into(),
                category: ConfigCategoryKind::Skills,
                timing: LoadTimingKind::AtStart,
                source: ItemSourceDto::Project,
                tokens: TokenEstimateDto::Exact { tokens: 5 },
            },
        ],
    });
    fixture.click("role-reviewer");
    fixture.click("1 skill · 1 rule · ≈78 tokens");
    fixture.wait("pack-item-rules.md");
    let calls = fixture.client.effective_calls();
    let last = calls.last().unwrap();
    assert_eq!(last.dir, "/work/project");
    assert_eq!(last.harness, ALTERNATE);
    assert_eq!(last.role.as_deref(), Some("reviewer"));
    assert!(!last.probe_project_mcp);
}

#[gpui::test]
#[expect(
    clippy::cognitive_complexity,
    reason = "The geometry assertions share one measured layout at each scale"
)]
async fn new_session_geometry_matches_the_design_and_scales_with_rem(app: &mut TestAppContext) {
    use zaino_protocol::{
        ConfigCategoryKind, EffectiveComputeResult, EffectiveConfigRowDto, ItemSourceDto,
        LoadTimingKind, TokenEstimateDto,
    };
    let mut fixture = new_session_fixture(app).await.unwrap();
    fixture.client.set_effective_result(EffectiveComputeResult {
        dir: "/work/project".into(),
        harness: ALTERNATE,
        machine: "test".into(),
        role_id: Some("reviewer".into()),
        role_name: None,
        policy_id: None,
        harness_installed: true,
        directory_issue: None,
        total_at_start_tokens: 78,
        warnings: vec![],
        rows: vec![
            EffectiveConfigRowDto {
                name: "rules.md".into(),
                path: "rules.md".into(),
                category: ConfigCategoryKind::Rules,
                timing: LoadTimingKind::AtStart,
                source: ItemSourceDto::Project,
                tokens: TokenEstimateDto::Exact { tokens: 73 },
            },
            EffectiveConfigRowDto {
                name: "native-skill".into(),
                path: "native-skill/SKILL.md".into(),
                category: ConfigCategoryKind::Skills,
                timing: LoadTimingKind::AtStart,
                source: ItemSourceDto::Project,
                tokens: TokenEstimateDto::Exact { tokens: 5 },
            },
        ],
    });
    fixture.click("role-reviewer");
    let summary = "1 skill · 1 rule · ≈78 tokens";
    fixture.click(summary);
    fixture.view.update(|_, cx| cx.set_reduce_motion(true));
    fixture.view.run_until_parked_with_frame();

    let main = fixture.wait("main-panel");
    let column = fixture.wait("new-session-column");
    assert_eq!(column.size.width, px(680.0));
    assert!(column.left() >= main.left() && column.right() <= main.right());
    let title = fixture.wait("new-session-title");
    let workspace = fixture.wait("new-workspace");
    assert_eq!(workspace.size.height, px(30.0));
    let workspace_tile = fixture.wait("new-workspace-tile");
    assert_eq!(workspace_tile.size.width, px(18.0));
    assert_eq!(workspace_tile.size.height, px(18.0));
    let dot = fixture.wait("new-daemon-dot");
    assert_eq!(dot.size.width, px(6.0));
    assert_eq!(dot.size.height, px(6.0));
    fixture.wait("new-branch");
    let lineup = fixture.wait("new-lineup");
    assert_eq!(lineup.size.height, px(30.0));
    let role = fixture.wait("role-planner");
    assert_eq!(role.size.height, px(32.0));
    fixture.wait("new-composer");
    let prompt = fixture.wait("new-prompt");
    assert_eq!(prompt.size.height, px(46.0));
    let attach = fixture.wait("reference-file");
    assert_eq!(attach.size.width, px(28.0));
    assert_eq!(attach.size.height, px(28.0));
    let model = fixture.wait(model_selector(ALTERNATE, "fast"));
    assert_eq!(model.size.height, px(28.0));
    let start = fixture.wait("start-session");
    assert_eq!(start.size.width, px(32.0));
    assert_eq!(start.size.height, px(32.0));
    let summary_button = fixture.wait(summary);
    assert_eq!(summary_button.size.height, px(34.0));
    let card = fixture.wait("new-pack-card");
    assert_eq!(card.size.width, column.size.width);
    assert_eq!(fixture.wait("pack-item-rules.md").size.height, px(28.0));
    assert_eq!(
        fixture.wait("new-pack-list").size.height,
        px(47.0 + 2.0 * 28.0)
    );
    let base_title_height = title.size.height;

    fixture
        .view
        .simulate_resize(gpui::size(px(1920.0), px(1080.0)));
    fixture.view.update(|window, _| {
        window.set_rem_size(px(24.0));
        crate::ui::full_redraw(window);
    });
    fixture.view.run_until_parked_with_frame();
    let column = fixture.wait("new-session-column");
    assert_eq!(column.size.width, px(1020.0));
    assert_eq!(fixture.wait("new-workspace").size.height, px(45.0));
    assert_eq!(fixture.wait("new-workspace-tile").size.width, px(27.0));
    assert_eq!(fixture.wait("new-daemon-dot").size.width, px(9.0));
    assert_eq!(fixture.wait("new-lineup").size.height, px(45.0));
    assert_eq!(fixture.wait("role-planner").size.height, px(48.0));
    assert_eq!(fixture.wait("new-prompt").size.height, px(69.0));
    assert_eq!(fixture.wait("reference-file").size.width, px(42.0));
    assert_eq!(
        fixture.wait(model_selector(ALTERNATE, "fast")).size.height,
        px(42.0)
    );
    assert_eq!(fixture.wait("start-session").size.width, px(48.0));
    assert_eq!(fixture.wait(summary).size.height, px(51.0));
    assert_eq!(fixture.wait("pack-item-rules.md").size.height, px(42.0));
    assert!(
        fixture.wait("new-session-title").size.height > base_title_height,
        "the title scales with the rem size"
    );

    fixture.view.update(|window, _| {
        window.set_rem_size(px(16.0));
        crate::ui::full_redraw(window);
    });
    for (width, height) in [(1024.0, 700.0), (1280.0, 800.0), (1920.0, 1080.0)] {
        fixture
            .view
            .simulate_resize(gpui::size(px(width), px(height)));
        fixture
            .view
            .update(|window, _| crate::ui::full_redraw(window));
        fixture.view.run_until_parked_with_frame();
        let main = fixture.wait("main-panel");
        let column = fixture.wait("new-session-column");
        let start = fixture.wait("start-session");
        let pack = fixture.wait("new-pack-list");
        assert!(
            column.left() >= main.left() && column.right() <= main.right(),
            "column fits {width}x{height}"
        );
        assert!(
            column.top() >= main.top() && column.bottom() <= main.bottom(),
            "column fits vertically at {width}x{height}"
        );
        assert!(start.bottom() <= main.bottom());
        assert!(pack.bottom() <= main.bottom());
    }
}

#[gpui::test]
async fn new_session_pack_opens_in_220ms_with_readable_kinds_and_honors_reduce_motion(
    app: &mut TestAppContext,
) {
    use zaino_protocol::{
        ConfigCategoryKind, EffectiveComputeResult, EffectiveConfigRowDto, ItemSourceDto,
        LoadTimingKind, TokenEstimateDto,
    };
    let mut fixture = new_session_fixture(app).await.unwrap();
    fixture.client.set_effective_result(EffectiveComputeResult {
        dir: "/work/project".into(),
        harness: ALTERNATE,
        machine: "test".into(),
        role_id: Some("reviewer".into()),
        role_name: None,
        policy_id: None,
        harness_installed: true,
        directory_issue: None,
        total_at_start_tokens: 78,
        warnings: vec![],
        rows: vec![
            EffectiveConfigRowDto {
                name: "rules.md".into(),
                path: "rules.md".into(),
                category: ConfigCategoryKind::Rules,
                timing: LoadTimingKind::AtStart,
                source: ItemSourceDto::Project,
                tokens: TokenEstimateDto::Exact { tokens: 73 },
            },
            EffectiveConfigRowDto {
                name: "native-skill".into(),
                path: "native-skill/SKILL.md".into(),
                category: ConfigCategoryKind::Skills,
                timing: LoadTimingKind::AtStart,
                source: ItemSourceDto::Project,
                tokens: TokenEstimateDto::Exact { tokens: 5 },
            },
        ],
    });
    fixture.click("role-reviewer");
    let summary = "1 skill · 1 rule · ≈78 tokens";
    fixture.click(summary);
    fixture.wait("pack-kind-rules.md-rules");
    fixture.wait("pack-kind-native-skill-skill");
    fixture.wait("new-pack-list");
    fixture.wait("new-pack-card");
    fixture.activate();

    let full = px(47.0 + 2.0 * 28.0);
    fixture.advance(30);
    let mid = fixture.wait("new-pack-list").size.height;
    assert!(mid > px(0.0) && mid < full, "pack mid height {mid:?}");

    fixture.click(summary);
    let reversed = fixture.wait("new-pack-list").size.height;
    assert_eq!(
        reversed, mid,
        "an interrupted pack continues from its current height"
    );
    fixture.advance(30);
    let closing = fixture.wait("new-pack-list").size.height;
    assert!(closing < mid && closing > px(0.0), "{mid:?} -> {closing:?}");

    fixture.click(summary);
    fixture.wait("new-pack-list");
    fixture.advance(320);
    assert_eq!(fixture.wait("new-pack-list").size.height, full);
    assert!(
        !fixture.requests_frames(),
        "a settled pack requests no frames"
    );

    fixture.view.update(|_, cx| cx.set_reduce_motion(true));
    fixture.view.run_until_parked_with_frame();
    fixture.click(summary);
    fixture.view.run_until_parked_with_frame();
    assert!(
        fixture.view.drawn_bounds("new-pack-list").is_none(),
        "Reduce motion closes the pack immediately"
    );

    fixture.click(summary);
    fixture.view.run_until_parked_with_frame();
    assert_eq!(
        fixture.wait("new-pack-list").size.height,
        full,
        "Reduce motion opens the pack at its end height"
    );
    assert!(
        !fixture.requests_frames(),
        "Reduce motion opens the pack without frames"
    );
}

#[gpui::test]
async fn new_session_starts_in_selected_workspace_without_opening_tabs(app: &mut TestAppContext) {
    let executor = app.executor();
    let mut fixture = new_session_fixture(app).await.unwrap();
    let second = fixture
        .client
        .workspace_add(WorkspaceAddParams {
            path: "/work/other".into(),
            confirmed_common_dir: None,
        })
        .await
        .unwrap()
        .workspace;
    executor.advance_clock(Duration::from_secs(3));
    fixture.click("new-workspace");
    fixture.click("choose-ws-2");
    fixture.click(model_selector(PRIMARY, "large"));
    fixture.click("model-override");
    fixture.view.simulate_input("custom");
    fixture.click("new-prompt");
    fixture.view.simulate_input("Plan changes");
    fixture.click("start-session");
    fixture.wait("session-started");
    let session = fixture
        .client
        .session_get(SessionGetParams {
            session_id: "sess-2".into(),
        })
        .await
        .unwrap()
        .session;
    assert_eq!(session.workspace_id, second.id);
    assert_eq!(session.role.as_deref(), Some("planner"));
    assert_eq!(session.harness, PRIMARY.as_str());
    assert_eq!(session.model.unwrap().current_id, "custom");
    let history = fixture
        .client
        .session_subscribe(zaino_protocol::SessionSubscribeParams {
            session_id: session.id,
            after_seq: None,
        })
        .await
        .unwrap();
    assert!(matches!(
        &history.events[0].event,
        SessionEventKind::PromptSubmitted { text, .. } if text == "Plan changes"
    ));
    executor.advance_clock(Duration::from_secs(3));
    fixture.wait("session-sess-2");
    assert!(fixture.view.drawn_bounds("tab-label-1").is_none());
}

#[gpui::test]
async fn new_session_shows_lineup_refusal_and_keeps_selection(app: &mut TestAppContext) {
    let mut fixture = new_session_fixture(app).await.unwrap();
    fixture.client.set_lineups(
        fixture.client.lineup_list().await.unwrap(),
        Some("Login needed".into()),
    );
    fixture.click("new-lineup");
    fixture.click("activate-two");
    fixture.wait("new-lineup-error-Login needed");
    fixture.wait(model_selector(PRIMARY, "large"));
}

fn policy_effective_result(
    harness: HarnessKind,
    role: Option<&str>,
    policy_id: &str,
) -> zaino_protocol::EffectiveComputeResult {
    zaino_protocol::EffectiveComputeResult {
        dir: "/work/project".into(),
        harness,
        machine: "test".into(),
        role_id: role.map(str::to_owned),
        role_name: None,
        policy_id: Some(policy_id.to_owned()),
        harness_installed: true,
        directory_issue: None,
        rows: Vec::new(),
        total_at_start_tokens: 0,
        warnings: Vec::new(),
    }
}

async fn start_session_and_compare_policy(
    fixture: &mut Fixture,
    policy_id: &str,
) -> anyhow::Result<()> {
    let policy_selector: &'static str = format!("new-policy-{policy_id}").leak();
    fixture.wait(policy_selector);
    fixture.click("new-prompt");
    fixture.view.simulate_input("policy check");
    fixture.click("start-session");
    fixture.wait("session-started");
    let sessions = fixture
        .client
        .session_list(zaino_protocol::SessionListParams {
            workspace_id: None,
            include_archived: false,
        })
        .await?
        .sessions;
    let session_id = sessions
        .last()
        .ok_or_else(|| anyhow::anyhow!("missing started Session"))?
        .id
        .clone();
    let row_selector: &'static str = format!("session-{session_id}").leak();
    fixture.advance(3000);
    fixture.wait(row_selector);
    fixture.click(row_selector);
    fixture.wait("session-composer");
    let policy_file = format!("{policy_id}.toml");
    fixture.permission_with_policies_for(&session_id, 1, None, vec![policy_file.clone()]);
    let card_selector: &'static str = format!("session-permission-policy-1-{policy_file}").leak();
    fixture.wait(card_selector);
    fixture.click("new-session-tab");
    fixture.wait("new-session-column");
    fixture.wait_until("Lineup refresh", |fixture| {
        fixture
            .root_shell
            .read_with(&fixture.view, |shell, _| !shell.lineups.busy())
    });
    Ok(())
}

#[gpui::test]
async fn new_session_policy_matches_started_session_for_each_harness_and_role(
    app: &mut TestAppContext,
) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.client.set_lineups(
        serde_json::from_value(serde_json::json!({
            "active_id":"first-lineup", "lineups":[
                {"id":"first-lineup","name":"First","description":"","roles":{
                    "asker":{"harness":PRIMARY.as_str(),"model":"large"},
                    "Default":{"harness":PRIMARY.as_str(),"model":"large"}
                }},
                {"id":"second-lineup","name":"Second","description":"","roles":{
                    "asker":{"harness":ALTERNATE.as_str(),"model":"fast"},
                    "Default":{"harness":ALTERNATE.as_str(),"model":"fast"}
                }}
            ]
        }))
        .unwrap(),
        None,
    );
    fixture.client.set_effective_result(policy_effective_result(
        PRIMARY,
        Some("asker"),
        "ask-role-first",
    ));
    fixture.wait("session-sess-1");
    fixture.click("new-session-tab");
    fixture.wait(model_selector(PRIMARY, "large"));
    fixture.wait_until("Lineup refresh", |fixture| {
        fixture
            .root_shell
            .read_with(&fixture.view, |shell, _| !shell.lineups.busy())
    });

    fixture.click("role-asker");
    start_session_and_compare_policy(&mut fixture, "ask-role-first")
        .await
        .unwrap();

    fixture.client.set_effective_result(policy_effective_result(
        PRIMARY,
        Some("Default"),
        "ask-default-first",
    ));
    fixture.click("role-Default");
    start_session_and_compare_policy(&mut fixture, "ask-default-first")
        .await
        .unwrap();

    fixture.client.set_effective_result(policy_effective_result(
        ALTERNATE,
        Some("Default"),
        "ask-default-second",
    ));
    fixture.click("new-lineup");
    fixture.click("activate-second-lineup");
    fixture.wait(model_selector(ALTERNATE, "fast"));
    start_session_and_compare_policy(&mut fixture, "ask-default-second")
        .await
        .unwrap();

    fixture.client.set_effective_result(policy_effective_result(
        ALTERNATE,
        Some("asker"),
        "ask-role-second",
    ));
    fixture.click("role-asker");
    start_session_and_compare_policy(&mut fixture, "ask-role-second")
        .await
        .unwrap();
}

#[gpui::test]
async fn new_session_uses_role_fallback_when_daemon_omits_policy(app: &mut TestAppContext) {
    let mut fixture = new_session_fixture(app).await.unwrap();
    fixture
        .client
        .set_effective_result(zaino_protocol::EffectiveComputeResult {
            dir: "/work/project".into(),
            harness: ALTERNATE,
            machine: "test".into(),
            role_id: Some("reviewer".into()),
            role_name: None,
            policy_id: None,
            harness_installed: true,
            directory_issue: None,
            rows: Vec::new(),
            total_at_start_tokens: 0,
            warnings: Vec::new(),
        });
    fixture.click("role-reviewer");
    fixture.wait("new-policy-readonly-audit");
}

fn wait_for_selected_policy(fixture: &mut Fixture, path: &str) {
    use crate::model::{AgentConfigMode, NavRoute};
    fixture.wait_until("policy selected in Agent config", |fixture| {
        fixture.root_shell.read_with(&fixture.view, |shell, cx| {
            shell.state.route == NavRoute::AgentConfig(AgentConfigMode::Files)
                && shell.files_view.read(cx).selected_path() == Some(path)
        })
    });
}

#[gpui::test]
async fn new_session_policy_button_opens_policy_files_in_agent_config(app: &mut TestAppContext) {
    use crate::model::{AgentConfigMode, NavRoute};
    use zaino_protocol::{ConfigCategoryKind, ConfigListResult, StoreEntrySummary};
    let mut fixture = new_session_fixture(app).await.unwrap();
    fixture.client.set_config_entries(ConfigListResult {
        entries: vec![
            StoreEntrySummary {
                path: "policies/readonly-audit.toml".into(),
                category: ConfigCategoryKind::Policy,
                name: "readonly-audit".into(),
                approx_tokens: Some(10),
                drifted: false,
                native_path: None,
                one_to_one: true,
                adopt_into_source: false,
            },
            StoreEntrySummary {
                path: "policies/standard-dev.toml".into(),
                category: ConfigCategoryKind::Policy,
                name: "standard-dev".into(),
                approx_tokens: Some(10),
                drifted: false,
                native_path: None,
                one_to_one: true,
                adopt_into_source: false,
            },
            StoreEntrySummary {
                path: "rules/notes.md".into(),
                category: ConfigCategoryKind::Rules,
                name: "notes".into(),
                approx_tokens: Some(10),
                drifted: false,
                native_path: None,
                one_to_one: true,
                adopt_into_source: false,
            },
        ],
    });
    fixture
        .client
        .set_file_content("policies/standard-dev.toml", "mode = 'auto'\n");
    fixture
        .client
        .set_file_content("policies/readonly-audit.toml", "mode = 'plan'\n");
    fixture
        .client
        .set_file_content("rules/notes.md", "# Notes\n");

    fixture.wait("new-policy-standard-dev");
    fixture.click("new-policy-standard-dev");
    wait_for_selected_policy(&mut fixture, "policies/standard-dev.toml");
    fixture.wait("agent-config-detail");
    fixture.root_shell.read_with(&fixture.view, |shell, _| {
        assert_eq!(
            shell.state.route,
            NavRoute::AgentConfig(AgentConfigMode::Files)
        );
    });

    fixture.click("new-session-tab");
    fixture.wait("role-reviewer");
    fixture.click("role-reviewer");
    fixture.wait("new-policy-readonly-audit");
    fixture.click("new-policy-readonly-audit");
    wait_for_selected_policy(&mut fixture, "policies/readonly-audit.toml");
    fixture.wait("agent-config-detail");
    fixture.root_shell.read_with(&fixture.view, |shell, _| {
        assert_eq!(
            shell.state.route,
            NavRoute::AgentConfig(AgentConfigMode::Files)
        );
    });
}

#[gpui::test]
async fn new_session_policy_missing_from_store_opens_agent_config_without_error(
    app: &mut TestAppContext,
) {
    use crate::model::{AgentConfigMode, NavRoute};
    use zaino_protocol::{ConfigCategoryKind, ConfigListResult, StoreEntrySummary};
    let mut fixture = new_session_fixture(app).await.unwrap();
    fixture.client.set_config_entries(ConfigListResult {
        entries: vec![StoreEntrySummary {
            path: "rules/notes.md".into(),
            category: ConfigCategoryKind::Rules,
            name: "notes".into(),
            approx_tokens: Some(10),
            drifted: false,
            native_path: None,
            one_to_one: true,
            adopt_into_source: false,
        }],
    });
    fixture
        .client
        .set_file_content("rules/notes.md", "# Notes\n");
    fixture.wait("new-policy-standard-dev");
    fixture.click("new-policy-standard-dev");
    fixture.wait_until("Agent config normal state", |fixture| {
        fixture.root_shell.read_with(&fixture.view, |shell, cx| {
            shell.state.route == NavRoute::AgentConfig(AgentConfigMode::Files)
                && shell.files_view.read(cx).selected_path() == Some("rules/notes.md")
        })
    });
    fixture.wait("file-row-rules/notes.md");
    fixture.wait("agent-config-detail");
    fixture.root_shell.read_with(&fixture.view, |shell, cx| {
        assert_ne!(
            shell.files_view.read(cx).selected_path(),
            Some("policies/standard-dev.toml")
        );
    });
}

#[gpui::test]
async fn sync_conflict_returns_focus_to_the_row(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    f.client.set_sync_status(zaino_protocol::SyncStatusResult {
        initialized: true,
        remote: Some("origin".into()),
        branch: Some("main".into()),
        dirty: true,
        ahead: 0,
        behind: 0,
        state: "dirty".into(),
    });
    f.client.fail_sync_run_conflict(&["skills/oauth/SKILL.md"]);
    f.wait_until("sync status", |f| f.client.sync_status_count() > 0);
    f.click("nav-sync-row");
    f.wait("sync-conflict-popover");
    f.view.simulate_keystrokes("tab");
    f.view.simulate_keystrokes("escape");
    assert!(f.view.drawn_bounds("sync-conflict-popover").is_none());
    f.view.simulate_keystrokes("enter");
    f.wait("sync-conflict-popover");
}

#[gpui::test]
async fn effective_popovers_dismiss_outside_the_view(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    f.client
        .set_suggestions(zaino_protocol::DirectoriesSuggestResult {
            directories: vec![zaino_protocol::SuggestedDirectory {
                path: "/work/zaino".into(),
                name: "zaino".into(),
                origin: zaino_protocol::DirectoryOrigin::Recent,
            }],
        });
    f.wait_until("directory suggestions", |f| f.client.suggest_count() > 0);
    f.click("nav-agent-config");
    f.click("agent-config-effective");
    for (trigger, card) in [
        ("effective-directory", "effective-suggestions"),
        ("effective-role", "effective-role-popover"),
    ] {
        f.click(trigger);
        f.wait(card);
        f.view
            .simulate_click(gpui::point(px(4.), px(4.)), gpui::Modifiers::default());
        f.view.run_until_parked_with_frame();
        assert!(f.view.drawn_bounds(card).is_none(), "{card}");
        f.click(trigger);
        f.wait(card);
        f.view.simulate_keystrokes("escape");
        assert!(f.view.drawn_bounds(card).is_none(), "{card}");
    }
}

#[gpui::test]
async fn effective_role_list_covers_the_rows_below_it(app: &mut TestAppContext) {
    use zaino_protocol::{
        ConfigCategoryKind, EffectiveComputeResult, EffectiveConfigRowDto, ItemSourceDto,
        LoadTimingKind, TokenEstimateDto,
    };
    let mut f = Fixture::new(app).await.unwrap();
    f.client
        .set_config_entries(zaino_protocol::ConfigListResult {
            entries: (0..10)
                .map(|n| zaino_protocol::StoreEntrySummary {
                    path: format!("roles/role-{n}.toml"),
                    category: ConfigCategoryKind::Roles,
                    name: format!("role-{n}"),
                    approx_tokens: None,
                    drifted: false,
                    native_path: None,
                    one_to_one: false,
                    adopt_into_source: false,
                })
                .collect(),
        });
    f.client.set_effective_result(EffectiveComputeResult {
        dir: "/work/project".into(),
        harness: PRIMARY,
        machine: "test".into(),
        role_id: None,
        role_name: None,
        policy_id: None,
        harness_installed: true,
        directory_issue: None,
        total_at_start_tokens: 10,
        warnings: vec![],
        rows: (0..10)
            .map(|n| EffectiveConfigRowDto {
                name: format!("rule-{n}"),
                path: format!("rules/rule-{n}.md"),
                category: ConfigCategoryKind::Rules,
                timing: LoadTimingKind::AtStart,
                source: ItemSourceDto::Zaino {
                    store_path: format!("rules/rule-{n}.md"),
                    drifted: false,
                    overridden_by_project: false,
                },
                tokens: TokenEstimateDto::Exact { tokens: 1 },
            })
            .collect(),
    });
    f.view.simulate_resize(gpui::size(px(1024.), px(700.)));
    f.click("nav-agent-config");
    f.click("agent-config-effective");
    f.click("effective-directory");
    f.view.simulate_input("/work/project");
    f.view.simulate_keystrokes("enter");
    f.wait_until("effective rows", |f| !f.client.effective_calls().is_empty());
    f.click("effective-role");
    let card = f.wait("effective-role-popover");
    // Every item of the list must take its own click, not the row under it.
    f.view.simulate_click(
        gpui::point(card.left() + px(20.), card.bottom() - px(24.)),
        gpui::Modifiers::default(),
    );
    f.view.run_until_parked_with_frame();
    assert!(f.view.drawn_bounds("effective-role").is_some());
}

#[gpui::test]
async fn effective_drawer_shows_context_from_first_usage_update(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.client.record_session_config(
        fixture.session_id.clone(),
        zaino_protocol::SessionEffectiveConfig {
            total_at_start_tokens: 0,
            rows: Vec::new(),
        },
    );
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    fixture.click("panel-toggle");
    fixture.wait("session-estimate-0");
    assert!(
        fixture
            .view
            .drawn_bounds("session-context-323-200000")
            .is_none()
    );
    fixture.emit(
        1,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({"sessionUpdate":"usage_update","used":323,"size":200_000}),
        },
    );
    fixture.wait("session-context-323-200000");
    assert!(fixture.view.drawn_bounds("session-estimate-0").is_some());
}

#[gpui::test]
async fn effective_drawer_shows_recorded_session_rows(app: &mut TestAppContext) {
    use zaino_protocol::{
        ConfigCategoryKind, EffectiveConfigRowDto, ItemSourceDto, LoadTimingKind,
        SessionEffectiveConfig, TokenEstimateDto,
    };
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.client.record_session_config(
        fixture.session_id.clone(),
        SessionEffectiveConfig {
            total_at_start_tokens: 73,
            rows: vec![EffectiveConfigRowDto {
                name: "AGENTS.md".into(),
                path: "/work/project/AGENTS.md".into(),
                category: ConfigCategoryKind::Rules,
                timing: LoadTimingKind::AtStart,
                source: ItemSourceDto::Project,
                tokens: TokenEstimateDto::Exact { tokens: 73 },
            }],
        },
    );
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    fixture.click("panel-toggle");
    fixture.wait("session-estimate-73");
    assert_eq!(
        fixture.wait("session-config-AGENTS.md").size.height,
        px(40.)
    );
}

#[gpui::test]
async fn diff_drawer_opens_one_virtualized_tab_and_returns_to_session(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.client.set_diff(zaino_protocol::FileDiff {
        file: zaino_protocol::DiffFile {
            path: format!("{}lib.rs", "directory/".repeat(80)),
            old_path: None,
            revision: None,
            unavailable: None,
            status: zaino_protocol::DiffStatus::Modified,
            added: Some(10000),
            removed: Some(1),
        },
        patch: format!("@@ -1 +1,10000 @@\n-before\n{}", "+after\n".repeat(10000)),
        sizes: None,
    });
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    fixture.click("diff-pill");
    fixture.click("diff-file-0");
    fixture.wait("diff-line-0");
    assert!(fixture.view.drawn_bounds("diff-editor").is_some());
    let name = fixture.view.drawn_bounds("diff-basename").unwrap();
    let directory = fixture.view.drawn_bounds("diff-directory").unwrap();
    assert!(name.size.width > px(30.) && directory.right() <= name.left());
    assert!(name.right() <= fixture.wait("diff-editor").left());
    assert!(fixture.view.drawn_bounds("diff-line-9999").is_none());
    assert!(fixture.view.drawn_bounds("session-send").is_none());
    let row = fixture.wait("diff-line-5");
    fixture.view.simulate_event(gpui::ScrollEvent {
        position: row.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(-300.0))),
        ..Default::default()
    });
    fixture.wait("diff-line-50");
    assert!(fixture.view.drawn_bounds("diff-line-0").is_none());
    fixture.click("diff-file-0");
    assert!(fixture.view.drawn_bounds("tab-label-2").is_none());
    fixture.click("panel-toggle");
    assert!(fixture.view.drawn_bounds("diff-file-0").is_none());
    fixture.click("panel-toggle");
    fixture.wait("diff-file-0");
    fixture.click("close-tab-1");
    fixture.wait("session-send");
    assert!(fixture.view.drawn_bounds("tab-label-1").is_none());
}

#[gpui::test]
async fn diff_drawer_skips_unavailable_patch(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.client.set_diff(
        serde_json::from_value(serde_json::json!({
            "file":{"path":"big","status":"added","unavailable":"File too large"},
            "patch":""
        }))
        .unwrap(),
    );
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    fixture.click("diff-pill");
    fixture.click("diff-file-0");
    fixture.wait("diff-unavailable");
    assert_eq!(
        fixture
            .client
            .patch_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[gpui::test]
async fn diff_drawer_reuses_patch_revision(app: &mut TestAppContext) {
    let executor = app.executor();
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.client.set_diff(
        serde_json::from_value(serde_json::json!({
            "file":{"path":"small","status":"added","revision":42,"added":1,"removed":0},
            "patch":"@@ -0,0 +1 @@\n+hello\n"
        }))
        .unwrap(),
    );
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    fixture.click("diff-pill");
    assert_eq!(
        fixture
            .client
            .patch_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    fixture.click("diff-file-0");
    fixture.wait("diff-line-0");
    for round in 0..10 {
        if round == 5 {
            fixture.click("nav-lineups");
            fixture.client.set_diff(
                serde_json::from_value(serde_json::json!({
                    "file":{"path":"small","status":"added","revision":43,"added":1,"removed":0},
                    "patch":"@@ -0,0 +1 @@\n+edited\n"
                }))
                .unwrap(),
            );
        }
        executor.advance_clock(Duration::from_secs(3));
        fixture.view.run_until_parked_with_frame();
        fixture
            .runtime
            .block_on(async { tokio::time::sleep(Duration::from_millis(5)).await });
    }
    assert_eq!(
        fixture
            .client
            .patch_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
}

#[gpui::test]
async fn diff_drawer_unmapped_container_file_disables_editor(app: &mut TestAppContext) {
    let mut fixture = Fixture::with_container(app, true).await.unwrap();
    fixture.client.set_diff(zaino_protocol::FileDiff {
        file: zaino_protocol::DiffFile {
            path: "changed.rs".into(),
            old_path: None,
            revision: None,
            unavailable: None,
            status: zaino_protocol::DiffStatus::Modified,
            added: Some(1),
            removed: Some(1),
        },
        patch: "@@ -1 +1 @@\n-before\n+after\n".into(),
        sizes: None,
    });
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    fixture.click("diff-pill");
    fixture.click("diff-file-0");
    fixture.wait("diff-line-0");
    assert!(fixture.view.drawn_bounds("diff-editor-disabled").is_some());
    assert!(fixture.view.drawn_bounds("diff-editor").is_none());
}

#[gpui::test]
async fn diff_drawer_deleted_file_disables_editor(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.client.set_diff(zaino_protocol::FileDiff {
        file: zaino_protocol::DiffFile {
            path: "gone.rs".into(),
            old_path: None,
            revision: None,
            unavailable: None,
            status: zaino_protocol::DiffStatus::Deleted,
            added: Some(0),
            removed: Some(1),
        },
        patch: "@@ -1 +0,0 @@\n-removed\n".into(),
        sizes: None,
    });
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    fixture.click("diff-pill");
    fixture.click("diff-file-0");
    fixture.wait("diff-line-0");
    assert!(fixture.view.drawn_bounds("diff-editor-disabled").is_some());
    assert!(fixture.view.drawn_bounds("diff-editor").is_none());
}

#[gpui::test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
async fn open_diff_refreshes_equal_counts_in_place_and_clears_stale_selection(
    app: &mut TestAppContext,
) {
    let executor = app.executor();
    let mut fixture = Fixture::new(app).await.unwrap();
    let changed = |path: &str, text: &str| zaino_protocol::FileDiff {
        file: zaino_protocol::DiffFile {
            path: path.into(),
            old_path: None,
            revision: None,
            unavailable: None,
            status: zaino_protocol::DiffStatus::Added,
            added: Some(200),
            removed: Some(0),
        },
        patch: format!("@@ -0,0 +1,200 @@\n{}", format!("+{text}\n").repeat(200)),
        sizes: None,
    };
    fixture.client.set_diff(changed("new.txt", "before"));
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    fixture.click("diff-pill");
    fixture.click("diff-file-0");
    let row = fixture.wait("diff-line-5");
    fixture.view.simulate_event(gpui::ScrollEvent {
        position: row.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-600.))),
        ..Default::default()
    });
    let y = fixture.wait("diff-line-35").origin.y;
    let copy = if cfg!(target_os = "macos") {
        "cmd-c"
    } else {
        "ctrl-c"
    };
    let clipboard = |view: &VisualTestContext| {
        view.platform()
            .read_clipboard(gpui::ClipboardKind::Standard)
            .and_then(|item| item.text())
    };
    fixture.click("diff-line-35");
    fixture.view.simulate_keystrokes(copy);
    assert_eq!(clipboard(&fixture.view).as_deref(), Some("before"));

    fixture.client.set_diff(changed("new.txt", "after"));
    executor.advance_clock(Duration::from_secs(3));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        fixture.view.run_until_parked_with_frame();
        assert_eq!(
            fixture
                .view
                .drawn_bounds("diff-line-35")
                .map(|b| b.origin.y),
            Some(y)
        );
        fixture.view.platform().write_clipboard(
            gpui::ClipboardKind::Standard,
            gpui::ClipboardItem::new_string("no selection".into()),
        );
        fixture.view.simulate_keystrokes(copy);
        if clipboard(&fixture.view).as_deref() == Some("no selection") {
            break;
        }
        assert!(Instant::now() < deadline, "stale selection after refresh");
        fixture
            .runtime
            .block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
    }
    fixture.click("diff-line-35");
    fixture.view.simulate_keystrokes(copy);
    assert_eq!(clipboard(&fixture.view).as_deref(), Some("after"));
    fixture.client.set_diff(changed("other.txt", "another"));
    executor.advance_clock(Duration::from_secs(3));
    fixture.wait("diff-unchanged");
    assert!(fixture.view.drawn_bounds("diff-line-35").is_none());
}

#[gpui::test]
async fn diff_header_matches_design_measurements(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    let mut diff = small_diff();
    diff.file.added = Some(4);
    diff.file.removed = Some(2);
    diff.patch =
        "@@ -1,2 +1,3 @@ impl A\n ctx\n-old\n+new\n+more\n@@ -20,2 +21,2 @@ fn b\n x\n-y\n+z\n"
            .into();
    fixture.client.set_diff(diff);
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    fixture.click("diff-pill");
    fixture.click("diff-file-0");
    fixture.wait("diff-line-0");
    let header = fixture.wait("diff-header");
    assert_eq!(header.size.height, px(44.0));
    let badge = fixture.wait("diff-badge");
    assert_eq!(badge.left() - header.left(), px(16.0));
    let directory = fixture.wait("diff-directory");
    assert_eq!(directory.left() - badge.right(), px(12.0));
    let editor = fixture.wait("diff-editor");
    assert_eq!(editor.size.height, px(28.0));
    assert_eq!(header.right() - editor.right(), px(12.0));
    let hunk = fixture.wait("diff-hunk-count");
    assert_eq!(editor.left() - hunk.right(), px(12.0));
}

#[gpui::test]
async fn diff_hunk_separators_have_height_structure_and_stick(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    let mut first = String::new();
    let mut second = String::new();
    for i in 0..120 {
        writeln!(first, " context {i}").expect("write to string");
        writeln!(second, " more {i}").expect("write to string");
    }
    fixture.client.set_diff(zaino_protocol::FileDiff {
        file: zaino_protocol::DiffFile {
            path: "src/lib.rs".into(),
            old_path: None,
            revision: None,
            unavailable: None,
            status: zaino_protocol::DiffStatus::Modified,
            added: Some(2),
            removed: Some(2),
        },
        patch: format!(
            "@@ -138,41 +138,41 @@ impl TabBar\n-old\n+new\n{first}@@ -300,41 +300,41 @@ fn focus_tab\n-a\n+b\n{second}"
        ),
        sizes: None,
    });
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    fixture.click("diff-pill");
    fixture.click("diff-file-0");
    fixture.wait("diff-line-0");

    let sep = fixture.wait("diff-separator-0");
    assert_eq!(sep.size.height, px(28.0));
    let range = fixture.wait("diff-separator-0-range");
    let symbol = fixture.wait("diff-separator-0-symbol");
    let skipped = fixture.wait("diff-separator-0-skipped");
    assert_eq!(range.left() - sep.left(), px(14.0));
    assert_eq!(symbol.left() - range.right(), px(14.0));
    assert_eq!(skipped.left() - symbol.right(), px(14.0));
    let header = fixture.wait("diff-header");
    let sticky = fixture.wait("diff-sticky-separator-0");
    assert_eq!(sticky.size.height, px(28.0));
    assert_eq!(sticky.top(), header.bottom());
    assert_eq!(sticky.left(), header.left());

    let row = fixture.wait("diff-line-5");
    fixture.view.simulate_event(gpui::ScrollEvent {
        position: row.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(-2600.0))),
        ..Default::default()
    });
    fixture.wait("diff-sticky-separator-1");
    assert!(
        fixture
            .view
            .drawn_bounds("diff-sticky-separator-0")
            .is_none()
    );
    let before = fixture.wait("diff-line-130").origin;
    fixture.click("tab-label-0");
    fixture.wait("session-composer");
    fixture.click("tab-label-1");
    fixture.wait("diff-line-130");
    assert_eq!(fixture.wait("diff-line-130").origin, before);
}

#[gpui::test]
async fn diff_binary_shows_icon_tile_and_centered_text(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.client.set_diff(zaino_protocol::FileDiff {
        file: zaino_protocol::DiffFile {
            path: "assets/icons/tab_close.png".into(),
            old_path: None,
            revision: None,
            unavailable: None,
            status: zaino_protocol::DiffStatus::Modified,
            added: None,
            removed: None,
        },
        patch: String::new(),
        sizes: Some([2150, 3480]),
    });
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    fixture.click("diff-pill");
    fixture.click("diff-file-0");
    fixture.wait("diff-binary");
    let icon = fixture.wait("diff-binary-icon");
    assert_eq!(icon.size.width, px(44.0));
    assert_eq!(icon.size.height, px(44.0));
    let title = fixture.wait("diff-binary-title");
    let subtitle = fixture.wait("diff-binary-subtitle");
    let size = fixture.wait("diff-binary-size");
    assert_eq!(title.top() - icon.bottom(), px(10.0));
    assert_eq!(subtitle.top() - title.bottom(), px(10.0));
    assert_eq!(size.top() - subtitle.bottom(), px(10.0));
}

#[gpui::test]
async fn diff_failure_shows_reason_and_retry_reloads(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.client.set_diff(small_diff());
    fixture
        .client
        .set_diff_failure(Some("daemon offline".into()));
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    fixture.click("diff-pill");
    fixture.click("diff-file-0");
    fixture.wait("diff-failed");
    fixture.wait("diff-failed-reason");
    fixture.wait("diff-failed-icon");
    fixture.wait("diff-retry");
    fixture.client.set_diff_failure(None);
    fixture.click("diff-retry");
    fixture.wait("diff-line-0");
    assert_eq!(
        fixture
            .client
            .patch_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        2
    );
}

#[gpui::test]
async fn diff_long_lines_scroll_horizontally_with_static_gutter_and_separator(
    app: &mut TestAppContext,
) {
    let mut fixture = Fixture::new(app).await.unwrap();
    let long = "x".repeat(400);
    fixture.client.set_diff(zaino_protocol::FileDiff {
        file: zaino_protocol::DiffFile {
            path: "assets/keymaps/default.json".into(),
            old_path: None,
            revision: None,
            unavailable: None,
            status: zaino_protocol::DiffStatus::Modified,
            added: Some(1),
            removed: Some(1),
        },
        patch: format!("@@ -12,2 +12,2 @@\n-old\n+{long}\n kept\n"),
        sizes: None,
    });
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    fixture.click("diff-pill");
    fixture.click("diff-file-0");
    fixture.wait("diff-code-1");
    let gutter = fixture.wait("diff-gutter-1");
    let separator = fixture.wait("diff-separator-0");
    let code = fixture.wait("diff-code-1").left();
    let row = fixture.wait("diff-line-1");
    fixture.view.simulate_event(gpui::ScrollEvent {
        position: row.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(-200.0), px(0.0))),
        ..Default::default()
    });
    fixture.view.run_until_parked_with_frame();
    let moved = fixture.view.drawn_bounds("diff-code-1").unwrap().left();
    assert_eq!(code - moved, px(200.0));
    assert_eq!(fixture.wait("diff-gutter-1"), gutter);
    assert_eq!(fixture.wait("diff-separator-0"), separator);
}

#[gpui::test]
async fn diff_measurements_scale_with_rem(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.client.set_diff(small_diff());
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    fixture.click("diff-pill");
    fixture.click("diff-file-0");
    fixture.wait("diff-line-0");
    fixture
        .view
        .simulate_resize(gpui::size(px(1920.0), px(1080.0)));
    fixture.view.update(|window, _| {
        window.set_rem_size(px(24.0));
        crate::ui::full_redraw(window);
    });
    fixture.view.run_until_parked_with_frame();
    assert_eq!(fixture.wait("diff-header").size.height, px(66.0));
    assert_eq!(fixture.wait("diff-separator-0").size.height, px(42.0));
    assert_eq!(fixture.wait("diff-line-0").size.height, px(30.0));
    assert_eq!(fixture.wait("diff-editor").size.height, px(42.0));
    let header = fixture.wait("diff-header");
    let badge = fixture.wait("diff-badge");
    assert_eq!(badge.left() - header.left(), px(24.0));
}

#[gpui::test]
async fn diff_view_fits_supported_window_sizes(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    let mut diff = small_diff();
    diff.file.path = format!("{}lib.rs", "directory/".repeat(80));
    fixture.client.set_diff(diff);
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    fixture.click("diff-pill");
    fixture.click("diff-file-0");
    fixture.wait("diff-line-0");
    for (width, height) in [(1280.0, 800.0), (1024.0, 700.0), (1920.0, 1080.0)] {
        fixture
            .view
            .simulate_resize(gpui::size(px(width), px(height)));
        fixture.view.run_until_parked_with_frame();
        let main = fixture.wait("main-panel");
        let header = fixture.wait("diff-header");
        let editor = fixture.wait("diff-editor");
        let basename = fixture.wait("diff-basename");
        let line = fixture.wait("diff-line-0");
        assert!(header.left() >= main.left());
        assert!(header.right() <= main.right());
        assert!(editor.right() <= main.right());
        assert!(basename.right() <= editor.left());
        assert!(line.right() <= main.right());
    }
}

#[gpui::test]
async fn context_menu_has_two_dividers_and_refresh_needs_binding(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");

    open_session_context_menu(&mut fixture);
    fixture.wait("session-context-menu");
    fixture.wait("context-menu-divider-1");
    fixture.wait("context-menu-divider-2");
    fixture.wait("context-menu-bind");
    fixture.wait("context-menu-no-ticket");
    assert!(fixture.view.drawn_bounds("context-menu-refresh").is_none());
    assert!(fixture.view.drawn_bounds("context-menu-unpin").is_none());
    fixture.view.simulate_keystrokes("escape");
    fixture.view.run_until_parked_with_frame();

    fixture.set_progress(1, ticket_progress(42, None, None, false, None, None));
    open_session_context_menu(&mut fixture);
    fixture.wait("session-context-menu");
    fixture.wait("context-menu-divider-1");
    fixture.wait("context-menu-divider-2");
    fixture.wait("context-menu-refresh");
    fixture.click("context-menu-refresh");
    fixture.wait_until("session.progress.refresh", |fixture| {
        !fixture.client.progress_refresh_calls().is_empty()
    });
}

#[gpui::test]
async fn context_menu_honors_reduce_motion_and_requests_no_frames(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    fixture.advance(300);
    open_session_context_menu(&mut fixture);
    let menu = fixture.wait("session-context-menu");
    assert!(menu.size.width > px(0.0));
    assert!(!fixture.requests_frames());
}

#[gpui::test]
async fn context_menu_measurements_scale_with_rem(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    fixture
        .view
        .simulate_resize(gpui::size(px(1920.0), px(1080.0)));
    fixture.view.update(|window, _| {
        window.set_rem_size(px(24.0));
        crate::ui::full_redraw(window);
    });
    fixture.view.run_until_parked_with_frame();
    open_session_context_menu(&mut fixture);
    let menu = fixture.wait("session-context-menu");
    assert_eq!(menu.size.width, px(330.0));
    assert_eq!(fixture.wait("context-menu-open").size.height, px(45.0));
    assert_eq!(fixture.wait("context-menu-divider-1").size.height, px(1.0));
}

fn open_session_context_menu(fixture: &mut Fixture) {
    let row: &'static str = format!("session-{}", fixture.session_id).leak();
    let point = fixture.wait(row).center();
    fixture
        .view
        .simulate_mouse_down(point, gpui::MouseButton::Right, gpui::Modifiers::default());
    fixture
        .view
        .simulate_mouse_up(point, gpui::MouseButton::Right, gpui::Modifiers::default());
}

async fn seeded_session() -> anyhow::Result<(Arc<MockDaemonClient>, String)> {
    seeded_session_with_title("Review changes").await
}

async fn seeded_session_with_title(title: &str) -> anyhow::Result<(Arc<MockDaemonClient>, String)> {
    let client = Arc::new(MockDaemonClient::new());
    let workspace = client
        .workspace_add(WorkspaceAddParams {
            path: "/work/project".into(),
            confirmed_common_dir: None,
        })
        .await?
        .workspace;
    let session = client
        .session_create(SessionCreateParams {
            workspace_id: workspace.id,
            title: Some(title.into()),
            harness: zaino_protocol::HarnessKind::DEFAULT.as_str().into(),
            role: None,
            model: None,
        })
        .await?
        .session;
    Ok((client, session.id))
}

async fn tabs_fixture(
    app: &mut TestAppContext,
    session_count: usize,
) -> anyhow::Result<(Fixture, Vec<String>)> {
    let runtime = Arc::new(Builder::new_current_thread().enable_all().build()?);
    let client = Arc::new(MockDaemonClient::new());
    let workspace = client
        .workspace_add(WorkspaceAddParams {
            path: "/work/tabs".into(),
            confirmed_common_dir: None,
        })
        .await?
        .workspace;
    let mut sessions = Vec::new();
    for index in 0..session_count {
        let session = client
            .session_create(SessionCreateParams {
                workspace_id: workspace.id.clone(),
                title: Some(format!("Tab session {index}")),
                harness: HarnessKind::DEFAULT.as_str().into(),
                role: None,
                model: None,
            })
            .await?
            .session;
        sessions.push(session.id);
    }
    let init = client.initialize().await?;
    let (root_shell, mut view) = app.add_window_view(|_, cx| {
        let fonts = FontFamilies {
            ui: ".SystemUIFont".into(),
            mono: ".SystemUIFont".into(),
        };
        ZainoShell::new_with_client(runtime.clone(), fonts, client.clone(), init, cx)
    });
    let view = &mut view;
    let fixture = Fixture {
        runtime,
        client,
        root_shell,
        view: view.clone(),
        session_id: sessions[0].clone(),
    };
    Ok((fixture, sessions))
}

fn assert_active_tab_visible(fixture: &mut Fixture, index: usize, case: &str) {
    let strip = fixture.wait("workspace-tabs");
    let selector: &'static str = format!("tab-{index}").leak();
    let active = fixture.wait(selector);
    assert!(
        active.left() >= strip.left() && active.right() <= strip.right(),
        "active tab {index} is not fully visible after {case}: tab {active:?}, strip {strip:?}"
    );
}

#[gpui::test]
async fn active_tab_stays_visible_on_width_changes_and_manual_scroll_stays_put(
    app: &mut TestAppContext,
) {
    let (mut fixture, sessions) = tabs_fixture(app, 8).await.unwrap();
    fixture
        .view
        .simulate_resize(gpui::size(px(1280.0), px(800.0)));
    fixture.view.run_until_parked_with_frame();
    fixture.wait("session-sess-1");
    fixture.freeze_motion();
    fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        shell.change_workspace_tabs(cx, |model| {
            let mut changed = false;
            for id in &sessions {
                changed |= model.open_session(id, false);
            }
            changed
        });
    });
    fixture.wait("tab-7");
    assert_active_tab_visible(&mut fixture, 7, "opening the tabs");

    fixture
        .view
        .simulate_resize(gpui::size(px(1024.0), px(700.0)));
    fixture.view.run_until_parked_with_frame();
    assert_active_tab_visible(&mut fixture, 7, "narrowing the window");

    fixture.click("panel-toggle");
    fixture.view.run_until_parked_with_frame();
    fixture.wait("right-panel");
    assert_active_tab_visible(&mut fixture, 7, "opening the right panel");

    fixture.click("panel-toggle");
    fixture.view.run_until_parked_with_frame();
    assert_active_tab_visible(&mut fixture, 7, "closing the right panel");

    fixture.view.update(|window, _| {
        window.set_rem_size(px(20.0));
        crate::ui::full_redraw(window);
    });
    fixture.view.run_until_parked_with_frame();
    assert_active_tab_visible(
        &mut fixture,
        7,
        "changing the sidebar width with the UI scale",
    );

    fixture.view.update(|window, _| {
        window.set_rem_size(px(16.0));
        crate::ui::full_redraw(window);
    });
    fixture
        .view
        .simulate_resize(gpui::size(px(1024.0), px(700.0)));
    fixture.view.run_until_parked_with_frame();
    assert_active_tab_visible(&mut fixture, 7, "returning to the base scale");

    let strip = fixture.wait("workspace-tabs");
    let before_scroll = fixture.wait("tab-7");
    fixture.view.simulate_event(gpui::ScrollEvent {
        position: strip.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(300.0), px(0.0))),
        ..Default::default()
    });
    fixture.view.run_until_parked_with_frame();
    let scrolled = fixture.wait("tab-7");
    assert!(
        scrolled.left() > before_scroll.left(),
        "the hand scroll moved the strip: {before_scroll:?} -> {scrolled:?}"
    );
    assert!(
        scrolled.right() > strip.right(),
        "the active tab should be partly out of view after the hand scroll"
    );

    fixture
        .view
        .simulate_resize(gpui::size(px(1024.0), px(600.0)));
    fixture.view.run_until_parked_with_frame();
    assert_eq!(
        fixture.wait("tab-7"),
        scrolled,
        "a height-only resize must not move a hand-scrolled strip"
    );
}

#[gpui::test]
async fn effective_drawer_uses_remote_session_with_same_local_id(app: &mut TestAppContext) {
    use crate::ui::shell::SettingsPage;
    use gpui::AppContext as _;
    let runtime = Arc::new(Builder::new_current_thread().enable_all().build().unwrap());
    let (local, local_id) = seeded_session().await.unwrap();
    let (remote, session_id) = seeded_session().await.unwrap();
    assert_eq!(local_id, session_id);
    for (client, tokens) in [(&local, 11), (&remote, 42)] {
        client.record_session_config(
            session_id.clone(),
            zaino_protocol::SessionEffectiveConfig {
                total_at_start_tokens: tokens,
                rows: Vec::new(),
            },
        );
    }
    let init = local.initialize().await.unwrap();
    let other = remote.initialize().await.unwrap();
    let (root_shell, mut view) = app.add_window_view(|_, cx| {
        let fonts = FontFamilies {
            ui: ".SystemUIFont".into(),
            mono: ".SystemUIFont".into(),
        };
        let mut shell =
            ZainoShell::new_with_client(runtime.clone(), fonts.clone(), local, init, cx);
        let peer = cx.new(|cx| {
            let page = cx.new(|cx| {
                SettingsPage::for_remote(
                    &shell.settings_page,
                    crate::model::workspaces::DaemonId::default(),
                    cx,
                )
            });
            let mut peer = ZainoShell::build(runtime.clone(), fonts, page, cx);
            peer.daemon = crate::model::workspaces::DaemonId(Some("build".into()));
            peer.state.navigate(NavRoute::Workspace);
            peer.attach_daemon(remote.clone(), other, None, cx);
            peer
        });
        shell.set_remotes(vec![("Build".into(), peer.clone())], cx);
        shell.selected_remote = Some(peer);
        shell
    });
    let view = &mut view;
    let mut fixture = Fixture {
        runtime,
        client: remote,
        root_shell,
        view: view.clone(),
        session_id,
    };
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    fixture.click("panel-toggle");
    fixture.wait("session-estimate-42");
    assert!(fixture.view.drawn_bounds("session-estimate-11").is_none());
}

fn recorded_config(tokens: usize) -> zaino_protocol::SessionEffectiveConfig {
    use zaino_protocol::{
        ConfigCategoryKind, EffectiveConfigRowDto, ItemSourceDto, LoadTimingKind,
        SessionEffectiveConfig, TokenEstimateDto,
    };
    SessionEffectiveConfig {
        total_at_start_tokens: tokens,
        rows: vec![
            EffectiveConfigRowDto {
                name: "AGENTS.md".into(),
                path: "/work/project/AGENTS.md".into(),
                category: ConfigCategoryKind::Rules,
                timing: LoadTimingKind::AtStart,
                source: ItemSourceDto::Project,
                tokens: TokenEstimateDto::Exact { tokens: 63 },
            },
            EffectiveConfigRowDto {
                name: "skill.md".into(),
                path: "/work/project/skills/demo/SKILL.md".into(),
                category: ConfigCategoryKind::Skills,
                timing: LoadTimingKind::AtStart,
                source: ItemSourceDto::Project,
                tokens: TokenEstimateDto::Exact { tokens: 10 },
            },
        ],
    }
}

fn shortcut_b() -> &'static str {
    if cfg!(target_os = "macos") {
        "cmd-b"
    } else {
        "ctrl-b"
    }
}

#[gpui::test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
async fn right_panel_is_a_separate_panel_and_honors_reduce_motion(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture
        .client
        .record_session_config(fixture.session_id.clone(), recorded_config(73));
    fixture.view.update(|window, _| window.activate_window());
    fixture.view.run_until_parked_with_frame();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.advance(300);
    fixture.view.update(|_, cx| cx.set_reduce_motion(true));
    fixture.view.run_until_parked_with_frame();

    fixture.click("panel-toggle");
    let host = fixture.wait("right-panel-host");
    let panel = fixture.wait("right-panel");
    let main = fixture.wait("main-panel");
    assert_eq!(host.size.width, px(272.));
    assert_eq!(panel.size.width, px(264.));
    assert_eq!(panel.left() - main.right(), px(8.));
    assert_eq!(panel.right(), host.right() - px(8.));

    let drain_frame = |view: &mut VisualTestContext| {
        let count = view.update(gpui::Window::run_next_frame_callbacks);
        view.run_until_parked_with_frame();
        count
    };
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        if drain_frame(&mut fixture.view) == 0 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Reduce motion must not leave the panel requesting frames"
        );
        fixture
            .runtime
            .block_on(async { tokio::time::sleep(Duration::from_millis(10)).await });
    }
    assert_eq!(
        drain_frame(&mut fixture.view),
        0,
        "Reduce motion must not request frames for a settled panel"
    );

    fixture.click("panel-toggle");
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.drawn_bounds("right-panel").is_none());
}

#[gpui::test]
async fn panel_button_works_on_pages_for_the_last_active_session(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture
        .client
        .record_session_config(fixture.session_id.clone(), recorded_config(73));
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.view.update(|_, cx| cx.set_reduce_motion(true));
    fixture.view.run_until_parked_with_frame();

    for nav in [
        "nav-lineups",
        "nav-agent-config",
        "nav-skill-packages",
        "nav-settings",
    ] {
        fixture.click(nav);
        fixture.view.run_until_parked_with_frame();
        fixture.wait("panel-toggle");
        fixture.wait("panel-shortcut");
        fixture.click("panel-toggle");
        fixture.wait("effective-panel");
        fixture.wait("panel-title");
        fixture.wait("session-estimate-73");
        fixture.click("panel-toggle");
        fixture.view.run_until_parked_with_frame();
        assert!(fixture.view.drawn_bounds("right-panel").is_none());
    }
}

#[gpui::test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
async fn panel_button_is_disabled_without_a_session(app: &mut TestAppContext) {
    let runtime = Arc::new(Builder::new_current_thread().enable_all().build().unwrap());
    let client = Arc::new(MockDaemonClient::new());
    let init = client.initialize().await.unwrap();
    let (root_shell, mut view) = app.add_window_view(|_, cx| {
        let fonts = FontFamilies {
            ui: ".SystemUIFont".into(),
            mono: ".SystemUIFont".into(),
        };
        ZainoShell::new_with_client(runtime.clone(), fonts, client.clone(), init, cx)
    });
    let view = &mut view;
    let deadline = Instant::now() + Duration::from_secs(5);
    let button = loop {
        view.run_until_parked_with_frame();
        if let Some(bounds) = view.drawn_bounds("panel-toggle") {
            break bounds;
        }
        assert!(Instant::now() < deadline, "Panel button did not render");
        runtime.block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
    };
    view.simulate_click(button.center(), Modifiers::default());
    view.run_until_parked_with_frame();
    assert!(view.drawn_bounds("right-panel").is_none());
    assert!(view.drawn_bounds("effective-panel").is_none());
    let _ = root_shell;
}

#[gpui::test]
async fn effective_panel_shows_title_big_number_rows_and_tokens_without_switch(
    app: &mut TestAppContext,
) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture
        .client
        .record_session_config(fixture.session_id.clone(), recorded_config(73));
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.view.update(|_, cx| cx.set_reduce_motion(true));
    fixture.view.run_until_parked_with_frame();
    fixture.click("panel-toggle");
    fixture.wait("effective-panel");

    let title = fixture.wait("panel-title");
    assert!(title.size.height > px(10.));
    let estimate = fixture.wait("session-estimate-73");
    assert!(estimate.size.height >= px(34.), "big token number is 34px");
    let row = fixture.wait("session-config-AGENTS.md");
    assert_eq!(row.size.height, px(40.));
    let token = fixture.wait("session-config-token-AGENTS.md");
    assert!(
        token.right() >= row.right() - px(10.),
        "row tokens sit at the right without a switch"
    );

    let skills = fixture.wait("category-bar-segment-0");
    let rules = fixture.wait("category-bar-segment-2");
    assert!(skills.size.width > px(0.));
    assert!(rules.size.width > skills.size.width);
}

#[gpui::test]
async fn diff_panel_shows_title_rows_and_opens_on_diff_tab(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.client.set_diff(zaino_protocol::FileDiff {
        file: zaino_protocol::DiffFile {
            path: "src/lib.rs".into(),
            old_path: None,
            revision: None,
            unavailable: None,
            status: zaino_protocol::DiffStatus::Modified,
            added: Some(4),
            removed: Some(1),
        },
        patch: "@@ -1 +1 @@\n-before\n+after\n".into(),
        sizes: None,
    });
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.view.update(|_, cx| cx.set_reduce_motion(true));
    fixture.view.run_until_parked_with_frame();

    fixture.click("diff-pill");
    fixture.wait("diff-panel");
    fixture.wait("panel-title");
    assert!(fixture.view.drawn_bounds("effective-panel").is_none());
    fixture.wait("diff-file-count-1");
    let row = fixture.wait("diff-file-0");
    assert_eq!(row.size.height, px(40.));
    let letter = fixture.wait("diff-file-letter-0");
    assert_eq!(letter.size.width, px(12.));

    fixture.click("diff-file-0");
    fixture.wait("diff-line-0");
    fixture.click("panel-toggle");
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.drawn_bounds("right-panel").is_none());
    fixture.click("panel-toggle");
    fixture.wait("diff-panel");
    fixture.wait("diff-file-count-1");
    fixture.wait("diff-file-0");
}

#[gpui::test]
async fn panel_keyboard_shortcut_opens_on_pages(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture
        .client
        .record_session_config(fixture.session_id.clone(), recorded_config(73));
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.view.update(|_, cx| cx.set_reduce_motion(true));
    fixture.view.run_until_parked_with_frame();
    fixture.click("nav-settings");
    fixture.wait("settings-panel");
    fixture.view.simulate_keystrokes(shortcut_b());
    fixture.wait("effective-panel");
    fixture.wait("session-estimate-73");
    fixture.view.simulate_keystrokes(shortcut_b());
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.drawn_bounds("right-panel").is_none());
}

#[gpui::test]
async fn right_panel_fits_window_sizes_and_scales_with_rem(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture
        .client
        .record_session_config(fixture.session_id.clone(), recorded_config(73));
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.view.update(|_, cx| cx.set_reduce_motion(true));
    fixture.view.run_until_parked_with_frame();
    fixture.click("panel-toggle");
    for (width, height, base, host_width, panel_width, gap) in [
        (1280., 800., 16., 272., 264., 8.),
        (1024., 700., 16., 272., 264., 8.),
        (1920., 1080., 16., 272., 264., 8.),
        (1280., 800., 24., 408., 396., 12.),
    ] {
        fixture
            .view
            .simulate_resize(gpui::size(px(width), px(height)));
        fixture.view.update(|window, _| {
            window.set_rem_size(px(base));
            crate::ui::full_redraw(window);
        });
        fixture.view.run_until_parked_with_frame();
        let host = fixture.wait("right-panel-host");
        let panel = fixture.wait("right-panel");
        let main = fixture.wait("main-panel");
        assert_eq!(host.size.width, px(host_width));
        assert_eq!(panel.size.width, px(panel_width));
        assert_eq!(panel.left() - main.right(), px(gap));
        assert!(main.size.width > px(100.));
        assert!(panel.bottom() <= px(height));
        assert!(panel.right() <= px(width));
    }
}

#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
fn enable_reduce_motion(fixture: &mut Fixture) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        fixture.view.run_until_parked_with_frame();
        if fixture.root_shell.read_with(&fixture.view, |shell, cx| {
            shell.settings_page.read(cx).client_settings_loaded()
        }) {
            break;
        }
        assert!(Instant::now() < deadline, "Client settings did not load");
        fixture.runtime.block_on(async {
            tokio::time::sleep(Duration::from_millis(2)).await;
        });
    }
    fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        shell.settings_page.update(cx, |page, cx| {
            page.set_reduce_motion_for_test(true, cx);
        });
    });
    fixture.view.run_until_parked_with_frame();
}

fn seed_agent_config(client: &MockDaemonClient) {
    use zaino_protocol::{
        ConfigCategoryKind, ConfigListResult, ConfigRegenerateResult, StoreEntrySummary,
    };
    let path = "skills/pkce/SKILL.md";
    let native = "/work/project/.config-agent/skills/pkce/SKILL.md";
    client.set_config_entries(ConfigListResult {
        entries: vec![StoreEntrySummary {
            path: path.into(),
            category: ConfigCategoryKind::Skills,
            name: "pkce".into(),
            approx_tokens: Some(340),
            drifted: true,
            native_path: Some(native.into()),
            one_to_one: true,
            adopt_into_source: false,
        }],
    });
    client.set_file_content(
        path,
        "---\nname: pkce\ndescription: OAuth flow\n---\n# OAuth\n\n- One\n- Two\n",
    );
    client.set_regenerate_result(ConfigRegenerateResult {
        machine: "mock-machine".into(),
        written_files: vec![native.into()],
        removed_files: Vec::new(),
        skipped_drifted: Vec::new(),
        warnings: Vec::new(),
        entry_errors: Vec::new(),
        pending_approvals: Vec::new(),
    });
}

fn seed_effective(client: &MockDaemonClient) {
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
        total_at_start_tokens: 200,
        warnings: Vec::new(),
        rows: vec![
            EffectiveConfigRowDto {
                name: "style".into(),
                path: "rules/style.md".into(),
                category: ConfigCategoryKind::Rules,
                timing: LoadTimingKind::AtStart,
                source: ItemSourceDto::Zaino {
                    store_path: "rules/style.md".into(),
                    drifted: false,
                    overridden_by_project: true,
                },
                tokens: TokenEstimateDto::Exact { tokens: 120 },
            },
            EffectiveConfigRowDto {
                name: "project-skill".into(),
                path: "/work/project/.config-agent/skills/project/SKILL.md".into(),
                category: ConfigCategoryKind::Skills,
                timing: LoadTimingKind::AtStart,
                source: ItemSourceDto::Project,
                tokens: TokenEstimateDto::Exact { tokens: 80 },
            },
            EffectiveConfigRowDto {
                name: "home-root".into(),
                path: "/home/user/.config-agent/AGENTS.md".into(),
                category: ConfigCategoryKind::Rules,
                timing: LoadTimingKind::AtStart,
                source: ItemSourceDto::Leak {
                    reason: "~/.config-agent is a parent directory.".into(),
                    hint: "Move the file into the project.".into(),
                },
                tokens: TokenEstimateDto::Exact { tokens: 0 },
            },
        ],
    });
}

#[gpui::test]
async fn agent_config_files_match_design_measurements_and_drift_bar(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    seed_agent_config(&f.client);
    f.click("nav-agent-config");
    let row = f.wait("file-row-skills/pkce/SKILL.md");
    assert_eq!(row.size.height, px(34.0));
    let name = f.wait("file-row-name-skills/pkce/SKILL.md");
    let dot = f.wait("file-drift-dot-skills/pkce/SKILL.md");
    let token = f.wait("file-row-token-skills/pkce/SKILL.md");
    assert!(
        dot.left() >= name.right(),
        "drift dot sits after the file name"
    );
    assert!(
        dot.right() <= token.left(),
        "drift dot sits before the token count"
    );

    let heading = f.wait("md-block-skills/pkce/SKILL.md-0");
    let first = f.wait("md-block-skills/pkce/SKILL.md-1");
    let second = f.wait("md-block-skills/pkce/SKILL.md-2");
    assert_eq!(
        first.top() - heading.bottom(),
        px(8.0),
        "first Markdown list item has 8px above it"
    );
    assert_eq!(
        second.top() - first.bottom(),
        px(3.0),
        "later Markdown list items have 3px above them"
    );

    f.wait("drift-card");
    let bar = f.wait("regenerate-bar");
    assert_eq!(bar.size.width, px(400.0), "80 cells on a 5px grid");
    assert_eq!(bar.size.height, px(20.0));
    f.click("drift-regenerate");
    f.wait("regenerate-bar-running");
    f.wait_until("regenerate call", |f| {
        !f.client.regenerate_calls().is_empty()
    });
    assert!(
        f.requests_frames(),
        "a running Regenerate bar requests frames"
    );
    f.advance(600);
    f.wait("regenerate-bar-running");
    f.advance(700);
    f.wait("regenerate-bar-done");
    assert!(
        !f.requests_frames(),
        "a settled Regenerate bar requests no frames"
    );
}

#[gpui::test]
async fn agent_config_regenerate_bar_honors_reduce_motion(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    seed_agent_config(&f.client);
    enable_reduce_motion(&mut f);
    f.click("nav-agent-config");
    f.wait("drift-card");
    let bar = f.wait("regenerate-bar");
    assert_eq!(bar.size.height, px(20.0));
    f.click("drift-regenerate");
    f.wait("regenerate-bar-done");
    f.wait_until("regenerate call", |f| {
        !f.client.regenerate_calls().is_empty()
    });
    assert!(
        !f.requests_frames(),
        "Reduce motion jumps the Regenerate bar to its end without frames"
    );
}

#[gpui::test]
async fn effective_config_matches_design_layout_and_reduce_motion(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    seed_effective(&f.client);
    enable_reduce_motion(&mut f);
    f.click("nav-agent-config");
    f.click("agent-config-effective");
    f.click("effective-directory");
    f.view.simulate_input("/work/project");
    f.view.simulate_keystrokes("enter");
    f.wait_until("effective compute", |f| {
        !f.client.effective_calls().is_empty()
    });
    let total = f.wait("effective-total");
    let label = f.wait("effective-total-label");
    assert!(
        label.top() >= total.bottom(),
        "the tokens label sits under the big number"
    );
    let summary = f.wait("effective-summary");
    assert_eq!(summary.size.width, px(760.0));
    f.wait("source-pill-Zaino · overridden");
    f.click("effective-role");
    let option = f.wait("effective-role-option-Default");
    assert_eq!(option.size.height, px(30.0));
    let row = f.wait("effective-row-AT START-0");
    assert_eq!(row.size.height, px(40.0));
    assert!(
        !f.requests_frames(),
        "Reduce motion settles the Effective view without idle frames"
    );
}

#[gpui::test]
async fn agent_config_and_effective_fit_window_sizes_and_scale(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    seed_agent_config(&f.client);
    seed_effective(&f.client);
    enable_reduce_motion(&mut f);
    f.click("nav-agent-config");
    f.wait("drift-card");
    f.click("agent-config-effective");
    f.click("effective-directory");
    f.view.simulate_input("/work/project");
    f.view.simulate_keystrokes("enter");
    f.wait_until("effective compute", |f| {
        !f.client.effective_calls().is_empty()
    });
    f.wait("effective-summary");
    for (width, height) in [(1280.0, 800.0), (1024.0, 700.0), (1920.0, 1080.0)] {
        f.view.simulate_resize(gpui::size(px(width), px(height)));
        f.view.run_until_parked_with_frame();
        let main = f.wait("main-panel");
        let summary = f.wait("effective-summary");
        assert!(summary.left() >= main.left() && summary.right() <= main.right());
        assert!(summary.size.width <= px(760.0));
        let controls = f.wait("effective-controls");
        assert!(controls.left() >= main.left() && controls.right() <= main.right());
    }
    f.click("agent-config-files");
    f.wait("drift-card");
    for (width, height) in [(1280.0, 800.0), (1024.0, 700.0)] {
        f.view.simulate_resize(gpui::size(px(width), px(height)));
        f.view.run_until_parked_with_frame();
        let main = f.wait("main-panel");
        let card = f.wait("drift-card");
        let row = f.wait("file-row-skills/pkce/SKILL.md");
        assert!(card.left() >= main.left() && card.right() <= main.right());
        assert!(row.left() >= main.left() && row.right() <= main.right());
    }

    f.view.simulate_resize(gpui::size(px(1920.0), px(1080.0)));
    f.view.update(|window, _| {
        window.set_rem_size(px(24.0));
        crate::ui::full_redraw(window);
    });
    f.view.run_until_parked_with_frame();
    let bar = f.wait("regenerate-bar");
    assert_eq!(bar.size.width, px(600.0));
    assert_eq!(bar.size.height, px(30.0));
    let row = f.wait("file-row-skills/pkce/SKILL.md");
    assert_eq!(row.size.height, px(51.0));
    let mode = f.wait("agent-config-files");
    assert_eq!(mode.size.height, px(42.0));

    f.click("agent-config-effective");
    f.wait("effective-summary");
    let directory = f.wait("effective-directory");
    assert_eq!(directory.size.height, px(48.0));
    f.click("effective-role");
    let option = f.wait("effective-role-option-Default");
    assert_eq!(option.size.height, px(45.0));
    let row = f.wait("effective-row-AT START-0");
    assert_eq!(row.size.height, px(60.0));
}

#[gpui::test]
async fn hold_delete_keeps_focus_in_both_tab_directions(app: &mut TestAppContext) {
    use crate::ui::hold_delete::{HoldDeleteDialog, HoldDeleteProps};

    let mut f = Fixture::new(app).await.unwrap();
    f.activate();
    f.freeze_motion();
    f.root_shell.update(&mut f.view, |shell, cx| {
        shell.hold_delete_dialog = Some(cx.new(|cx| {
            HoldDeleteDialog::new(
                HoldDeleteProps {
                    title: "Delete worktree".into(),
                    explanation: "This removes the worktree.".into(),
                    item_name: "login".into(),
                    branch: "feat/login".into(),
                },
                shell.fonts.clone(),
                |_, _| {},
                cx,
            )
        }));
        cx.notify();
    });
    f.wait("hold-delete-button");
    let focus = f.view.update(|window, cx| window.focused(cx).unwrap());
    for key in ["tab", "shift-tab"] {
        f.view.simulate_keystrokes(key);
        f.view
            .update(|window, _| assert!(focus.is_focused(window), "{key} moved focus"));
    }
}

struct Fixture {
    runtime: Arc<tokio::runtime::Runtime>,
    client: Arc<MockDaemonClient>,
    root_shell: gpui::Entity<ZainoShell>,
    view: VisualTestContext,
    session_id: String,
}

impl Fixture {
    async fn new(app: &mut TestAppContext) -> anyhow::Result<Self> {
        Self::with_container(app, false).await
    }

    async fn with_container(app: &mut TestAppContext, container: bool) -> anyhow::Result<Self> {
        Self::with_title(app, container, "Review changes").await
    }

    async fn with_title(
        app: &mut TestAppContext,
        container: bool,
        title: &str,
    ) -> anyhow::Result<Self> {
        let runtime = Arc::new(Builder::new_current_thread().enable_all().build()?);
        let (client, session_id) = seeded_session_with_title(title).await?;
        let mut init = client.initialize().await?;
        init.container = container;
        let (root_shell, mut view) = app.add_window_view(|_, cx| {
            let fonts = FontFamilies {
                ui: ".SystemUIFont".into(),
                mono: ".SystemUIFont".into(),
            };
            ZainoShell::new_with_client(runtime.clone(), fonts, client.clone(), init, cx)
        });
        let view = &mut view;
        Ok(Self {
            runtime,
            client,
            root_shell,
            view: view.clone(),
            session_id,
        })
    }

    fn freeze_motion(&mut self) {
        self.view.update(|_, cx| cx.set_reduce_motion(true));
        self.view.run_until_parked_with_frame();
    }

    fn activate(&mut self) {
        self.view.update(|window, _| window.activate_window());
        self.view.run_until_parked_with_frame();
    }

    fn advance(&mut self, ms: u64) {
        self.view
            .background_executor()
            .advance_clock(Duration::from_millis(ms));
        self.view.update(|window, _| crate::ui::full_redraw(window));
        self.view.run_until_parked_with_frame();
    }

    fn wait_real(&mut self, ms: u64) {
        self.runtime
            .block_on(async { tokio::time::sleep(Duration::from_millis(ms)).await });
        self.view.update(|window, _| crate::ui::full_redraw(window));
        self.view.run_until_parked_with_frame();
    }

    fn requests_frames(&mut self) -> bool {
        let mut callbacks = self.view.update(gpui::Window::run_next_frame_callbacks);
        self.view.run_until_parked_with_frame();
        if callbacks == 0 {
            return false;
        }
        callbacks = self.view.update(gpui::Window::run_next_frame_callbacks);
        self.view.run_until_parked_with_frame();
        callbacks > 0
    }

    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    fn wait(&mut self, selector: &'static str) -> Bounds<Pixels> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            self.view.run_until_parked_with_frame();
            if let Some(bounds) = self.view.drawn_bounds(selector) {
                return bounds;
            }
            assert!(Instant::now() < deadline, "Missing {selector}");
            self.runtime
                .block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
        }
    }

    fn click(&mut self, selector: &'static str) {
        let bounds = self.wait(selector);
        self.view
            .simulate_click(bounds.center(), Modifiers::default());
        self.view.run_until_parked_with_frame();
    }

    fn press_enter(&mut self) {
        self.view.simulate_keystrokes("enter");
        self.view.run_until_parked_with_frame();
    }

    fn open_session(&mut self) {
        self.click(format!("session-{}", self.session_id).leak());
    }

    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    fn wait_until(&mut self, label: &str, mut condition: impl FnMut(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            self.view.run_until_parked_with_frame();
            if condition(self) {
                return;
            }
            assert!(Instant::now() < deadline, "Timed out waiting for {label}");
            self.runtime
                .block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
        }
    }

    fn set_progress(&self, seq: u64, progress: SessionProgress) {
        self.client
            .set_session_progress(&self.session_id, Some(progress.clone()));
        self.emit(seq, SessionEventKind::ProgressChanged { progress });
    }

    fn emit(&self, seq: u64, event: SessionEventKind) {
        self.emit_for(&self.session_id, seq, event);
    }

    fn emit_for(&self, session_id: &str, seq: u64, event: SessionEventKind) {
        let envelope = SessionEventEnvelope {
            session_id: session_id.to_owned(),
            seq,
            timestamp_ms: 0,
            event,
        };
        // Events received without a tab must be available on the next subscription.
        // Open-tab tests control the recorded history separately from live updates.
        if !self.root_shell.read_with(&self.view, |shell, _| {
            shell.workspace_shell.model.has_session_tab(session_id)
        }) {
            self.client.record_session_event(envelope.clone());
        }
        self.client
            .emit_notification(crate::daemon_client::DaemonNotification::SessionEvent(
                envelope,
            ));
    }

    fn tool_started(&self, seq: u64, id: &str, command: &str) {
        self.emit(
            seq,
            SessionEventKind::AgentUpdate {
                update: serde_json::json!({
                    "sessionUpdate": "tool_call",
                    "toolCallId": id,
                    "title": command,
                    "kind": "execute",
                    "status": "in_progress",
                    "rawInput": {"command": command},
                }),
            },
        );
    }

    fn tool_finished(&self, seq: u64, id: &str, status: &str) {
        self.emit(
            seq,
            SessionEventKind::AgentUpdate {
                update: serde_json::json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": id,
                    "status": status,
                }),
            },
        );
    }

    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    fn assert_no_wave(&mut self) {
        let deadline = Instant::now() + Duration::from_millis(80);
        loop {
            self.view.run_until_parked_with_frame();
            assert!(
                self.view.drawn_bounds("pixel-wave").is_none(),
                "unexpected Pixel Wave"
            );
            if Instant::now() >= deadline {
                break;
            }
            self.runtime
                .block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
        }
    }

    fn permission(&self, seq: u64) {
        self.permission_for_tool(seq, None);
    }

    fn permission_for_tool(&self, seq: u64, tool_call_id: Option<&str>) {
        self.permission_with_policies(seq, tool_call_id, Vec::new());
    }

    fn permission_with_policies(
        &self,
        seq: u64,
        tool_call_id: Option<&str>,
        policy_files: Vec<String>,
    ) {
        self.permission_with_policies_for(&self.session_id, seq, tool_call_id, policy_files);
    }

    fn permission_with_policies_for(
        &self,
        session_id: &str,
        seq: u64,
        tool_call_id: Option<&str>,
        policy_files: Vec<String>,
    ) {
        self.emit_for(
            session_id,
            seq,
            SessionEventKind::PermissionRequested {
                request_id: format!("request-{seq}"),
                tool_call_id: tool_call_id.map(str::to_owned),
                title: "Run cargo test".into(),
                policy_files,
                options: [
                    ("once", "Allow once", "allow_once"),
                    ("reject", "Deny", "reject_once"),
                ]
                .into_iter()
                .map(|(id, name, kind)| PermissionOptionDto {
                    option_id: id.into(),
                    name: name.into(),
                    kind: kind.into(),
                })
                .collect(),
            },
        );
    }
}

#[gpui::test]
async fn live_permission_can_be_answered_from_the_timeline(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.permission(1);
    fixture.wait("session-allow-1");
    fixture.advance(500);
    fixture.click("session-allow-1");
    fixture.wait("session-permission-answered-1");
    assert!(fixture.view.drawn_bounds("session-allow-1").is_none());
    let current = fixture
        .client
        .session_get(SessionGetParams {
            session_id: fixture.session_id,
        })
        .await
        .unwrap()
        .session;
    assert_eq!(current.state, SessionStateKind::Running);
}

#[gpui::test]
async fn allowed_permission_title_shows_tool_progress_and_result(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.permission_for_tool(1, Some("tool-1"));
    fixture.wait("session-allow-1");
    fixture.advance(500);
    fixture.click("session-allow-1");
    fixture.wait("session-permission-answered-1");
    fixture.wait("session-permission-title-1-Allowed cargo test");
    fixture.emit(
        2,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tool-1",
                "status": "in_progress",
                "title": "Running tests…",
            }),
        },
    );
    fixture.wait("session-permission-title-1-Allowed cargo test");
    fixture.wait("session-permission-right-1-Running tests…");
    fixture.emit(
        3,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tool-1",
                "status": "completed",
                "content": [
                    {"type": "content", "content": {"type": "text", "text": "1 passed"}},
                ],
            }),
        },
    );
    fixture.wait("session-permission-title-1-Allowed cargo test");
    fixture.wait("session-permission-right-1-1 passed");
}

#[gpui::test]
async fn every_permission_for_one_tool_call_receives_tool_updates(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.permission_for_tool(1, Some("tool-1"));
    fixture.permission_for_tool(2, Some("tool-1"));
    fixture.wait("session-allow-1");
    fixture.advance(500);
    fixture.click("session-allow-1");
    fixture.wait("session-permission-answered-1");
    fixture.wait("session-allow-2");
    fixture.advance(500);
    fixture.click("session-allow-2");
    fixture.wait("session-permission-answered-2");
    fixture.wait("session-permission-title-1-Allowed cargo test");
    fixture.wait("session-permission-title-2-Allowed cargo test");
    fixture.emit(
        3,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tool-1",
                "status": "in_progress",
                "title": "Running tests…",
            }),
        },
    );
    fixture.wait("session-permission-right-1-Running tests…");
    fixture.wait("session-permission-right-2-Running tests…");
    fixture.emit(
        4,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tool-1",
                "status": "completed",
                "content": [
                    {"type": "content", "content": {"type": "text", "text": "1 passed"}},
                ],
            }),
        },
    );
    fixture.wait("session-permission-right-1-1 passed");
    fixture.wait("session-permission-right-2-1 passed");
}

#[gpui::test]
async fn failed_allowed_permission_title_says_it_failed(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.permission_for_tool(1, Some("tool-1"));
    fixture.wait("session-allow-1");
    fixture.advance(500);
    fixture.click("session-allow-1");
    fixture.wait("session-permission-answered-1");
    fixture.wait("session-permission-title-1-Allowed cargo test");
    fixture.emit(
        2,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tool-1",
                "status": "failed",
                "content": [
                    {"type": "content", "content": {"type": "text", "text": "test failed: exit 1"}},
                ],
            }),
        },
    );
    fixture.wait("session-permission-right-1-test failed: exit 1");
    fixture.root_shell.read_with(&fixture.view, |shell, _| {
        let line = shell.workspace_shell.sessions.timelines[&fixture.session_id]
            .permission_line(1)
            .unwrap();
        assert_eq!(
            line,
            (
                "Allowed cargo test".to_owned(),
                "test failed: exit 1".to_owned(),
                true
            )
        );
    });
}

#[gpui::test]
async fn allowed_permission_result_ignores_a_trailing_code_fence(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.activate();
    fixture.open_session();
    fixture.permission_for_tool(1, Some("tool-1"));
    fixture.wait("session-allow-1");
    fixture.advance(500);
    fixture.click("session-allow-1");
    fixture.wait("session-permission-answered-1");
    fixture.emit(
        2,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tool-1",
                "status": "completed",
                "content": [
                    {"type": "content", "content": {"type": "text", "text": "```text\nrunning tests\n1 passed\n```"}},
                ],
            }),
        },
    );
    fixture.wait("session-permission-right-1-1 passed");
    assert!(
        fixture
            .view
            .drawn_bounds("session-permission-right-1-```")
            .is_none(),
        "the closing code fence never shows in the permission work line"
    );
    fixture.click("session-permission-answered-1");
    fixture.wait("session-permission-result-1");
    fixture.click("session-tool-2");
    fixture.advance(250);
    let output = fixture.wait("session-tool-output-2");
    assert!(
        output.size.height < px(65.0),
        "the tool row expands to the cleaned two-line output"
    );
}

#[gpui::test]
async fn failed_permission_result_never_reads_like_a_success(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.permission_for_tool(1, Some("tool-1"));
    fixture.wait("session-allow-1");
    fixture.advance(500);
    fixture.click("session-allow-1");
    fixture.wait("session-permission-answered-1");
    fixture.emit(
        2,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tool-1",
                "status": "failed",
                "content": [
                    {"type": "content", "content": {"type": "text", "text": "```\n1 passed\n```"}},
                ],
            }),
        },
    );
    fixture.wait("session-permission-right-1-1 passed");
    fixture.root_shell.read_with(&fixture.view, |shell, _| {
        let (_, _, danger) = shell.workspace_shell.sessions.timelines[&fixture.session_id]
            .permission_line(1)
            .unwrap();
        assert!(danger, "a failed command uses danger styling");
    });
}

#[gpui::test]
async fn denied_permission_result_ignores_tool_output(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.permission_for_tool(1, Some("tool-1"));
    fixture.click("session-deny-1");
    fixture.wait("session-permission-answered-1");
    fixture.wait("session-permission-title-1-Denied cargo test");
    fixture.emit(
        2,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tool-1",
                "status": "failed",
                "content": [
                    {"type": "content", "content": {"type": "text", "text": "```\n1 passed\n```"}},
                ],
            }),
        },
    );
    fixture.wait("session-permission-title-1-Denied cargo test");
    assert!(
        fixture
            .view
            .drawn_bounds("session-permission-title-1-Allowed cargo test")
            .is_none()
    );
}

#[gpui::test]
async fn cancelled_permission_result_never_reads_like_a_success(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.permission_for_tool(1, Some("tool-1"));
    fixture.wait("session-allow-1");
    fixture.advance(500);
    fixture.click("session-allow-1");
    fixture.wait("session-permission-answered-1");
    fixture.emit(
        2,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tool-1",
                "status": "cancelled",
                "content": [
                    {"type": "content", "content": {"type": "text", "text": "```\n1 passed\n```"}},
                ],
            }),
        },
    );
    fixture.wait("session-permission-right-1-cancelled");
}

#[gpui::test]
async fn cancelled_turn_expires_pending_permission_without_tool_output(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.permission_for_tool(1, Some("tool-1"));
    fixture.emit(
        2,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tool-1",
                "status": "completed",
                "content": [
                    {"type": "content", "content": {"type": "text", "text": "```\n1 passed\n```"}},
                ],
            }),
        },
    );
    fixture.wait("session-permission-title-1-Permission required");
    fixture.emit(
        3,
        SessionEventKind::TurnCompleted {
            stop_reason: "cancelled".into(),
        },
    );
    fixture.wait("session-permission-expired-1");
    fixture.wait("session-permission-title-1-Expired cargo test");
    assert!(
        fixture
            .view
            .drawn_bounds("session-permission-card-1")
            .is_none()
    );
    assert!(
        fixture
            .view
            .drawn_bounds("session-permission-title-1-Allowed cargo test")
            .is_none()
    );
}

#[gpui::test]
async fn closed_tab_releases_history_and_reloads_with_draft(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.client.record_session_event(SessionEventEnvelope {
        session_id: fixture.session_id.clone(),
        seq: 1,
        timestamp_ms: 0,
        event: SessionEventKind::PromptSubmitted {
            text: "Review".into(),
            prompt_id: None,
        },
    });
    fixture.open_session();
    fixture.wait("session-user-1");
    fixture.click("session-composer");
    fixture.view.simulate_input("Keep this draft");
    fixture.click("close-tab-0");
    let result = SessionEventKind::AgentMessageChunk {
        text: "Done".into(),
    };
    fixture.emit(2, result);
    fixture.emit(
        3,
        SessionEventKind::TurnCompleted {
            stop_reason: "end_turn".into(),
        },
    );
    fixture.wait_until("completion toast", |f| {
        f.root_shell.read_with(&f.view, |shell, cx| {
            shell
                .toast_view
                .read(cx)
                .text()
                .is_some_and(|text| text.ends_with("finished"))
        })
    });
    fixture.root_shell.read_with(&fixture.view, |shell, _| {
        assert!(
            !shell
                .workspace_shell
                .sessions
                .timelines
                .contains_key(&fixture.session_id)
        );
    });
    fixture.open_session();
    fixture.wait("session-user-1");
    fixture.wait("session-agent-2");
    fixture.click("session-composer");
    fixture.view.simulate_keystrokes("enter");
    fixture.wait("session-user-4");
    let history = fixture
        .client
        .session_subscribe(zaino_protocol::SessionSubscribeParams {
            session_id: fixture.session_id.clone(),
            after_seq: Some(3),
        })
        .await
        .unwrap();
    assert!(matches!(
        &history.events[0].event,
        SessionEventKind::PromptSubmitted { text, .. } if text == "Keep this draft"
    ));
    fixture.click("close-tab-0");
    fixture.permission(5);
    fixture.wait("session-island");
    fixture.root_shell.read_with(&fixture.view, |shell, cx| {
        assert!(
            shell
                .toast_view
                .read(cx)
                .text()
                .is_some_and(|text| text.ends_with("needs you"))
        );
    });
}

fn permission_titled(title: &str) -> SessionEventKind {
    let mut event = permission_request();
    if let SessionEventKind::PermissionRequested {
        title: shown,
        options,
        ..
    } = &mut event
    {
        title.clone_into(shown);
        options.push(PermissionOptionDto {
            option_id: "reject".into(),
            name: "Deny".into(),
            kind: "reject_once".into(),
        });
    }
    event
}

#[gpui::test]
async fn needs_you_pill_and_toast_escape_the_session_title(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    let row: &'static str = format!("session-{}", fixture.session_id).leak();
    fixture.wait(row);
    let mut session = fixture
        .client
        .session_get(SessionGetParams {
            session_id: fixture.session_id.clone(),
        })
        .await
        .unwrap()
        .session;
    session.title = Some(format!("a\u{202e}\u{1b}\u{200b}\nb{}c", " ".repeat(200)));
    fixture.root_shell.update(&mut fixture.view, |shell, _| {
        shell.workspace_shell.model.refresh_session(session);
    });
    fixture.emit(1, permission_request());
    // Both places are one line, so they show the line break as an escape.
    let shown = "a\\u{202e}\\u{1b}\\u{200b}\\nb\\x20{200}c needs you";
    fixture.wait(format!("session-island-label-{shown}").leak());
    fixture.root_shell.read_with(&fixture.view, |shell, cx| {
        assert_eq!(shell.toast_view.read(cx).text(), Some(shown));
    });
}

#[gpui::test]
async fn island_shows_the_whole_escaped_command(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.wait(format!("session-{}", fixture.session_id).leak());
    let command = format!("RED \u{202e} gnp.exe\u{1b}\u{200b}\nls{}x", " ".repeat(200));
    fixture.emit(1, permission_titled(&command));
    fixture.click("session-island");
    fixture.wait("session-island-command-RED \\u{202e} gnp.exe\\u{1b}\\u{200b}\nls\\x20{200}x");
    fixture.wait("session-island-allow");
}

#[gpui::test]
async fn island_offers_no_allow_for_a_command_it_has_to_cut(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.wait(format!("session-{}", fixture.session_id).leak());
    fixture.emit(1, permission_titled(&"echo safe\n".repeat(20)));
    fixture.click("session-island");
    fixture.wait("session-island-review");
    assert!(fixture.view.drawn_bounds("session-island-allow").is_none());
    assert!(fixture.view.drawn_bounds("session-island-deny").is_some());
    fixture.click("session-island-review");
    fixture.wait("session-allow-1");
}

const LONG_HISTORY: u64 = 130;

/// History with a permission request in the first replay batch and its answer in the second.
fn record_answered_request(fixture: &Fixture) {
    for seq in 1..=LONG_HISTORY {
        let event = match seq {
            1 => SessionEventKind::PromptSubmitted {
                text: "Review".into(),
                prompt_id: None,
            },
            2 => permission_request(),
            LONG_HISTORY => permission_resolved(),
            _ => SessionEventKind::AgentMessageChunk { text: "a".into() },
        };
        record(fixture, seq, event);
    }
}

fn record(fixture: &Fixture, seq: u64, event: SessionEventKind) {
    fixture.client.record_session_event(SessionEventEnvelope {
        session_id: fixture.session_id.clone(),
        seq,
        timestamp_ms: 0,
        event,
    });
}

fn permission_request() -> SessionEventKind {
    SessionEventKind::PermissionRequested {
        request_id: "request-2".into(),
        tool_call_id: None,
        title: "Run cargo test".into(),
        policy_files: Vec::new(),
        options: vec![PermissionOptionDto {
            option_id: "once".into(),
            name: "Allow once".into(),
            kind: "allow_once".into(),
        }],
    }
}

fn permission_resolved() -> SessionEventKind {
    permission_resolved_for("request-2")
}

fn permission_resolved_for(request_id: &str) -> SessionEventKind {
    SessionEventKind::PermissionResolved {
        request_id: request_id.into(),
        decision: zaino_protocol::PermissionDecision::Allow,
    }
}

/// The last replayed sequence number and the counts of unanswered requests and rows.
fn timeline_state(fixture: &Fixture) -> Option<(u64, usize, usize)> {
    fixture.root_shell.read_with(&fixture.view, |shell, _| {
        let timelines = &shell.workspace_shell.sessions.timelines;
        let timeline = timelines.get(&fixture.session_id)?;
        Some(timeline.replay_state())
    })
}

fn timeline_subscribed(fixture: &Fixture) -> bool {
    fixture.root_shell.read_with(&fixture.view, |shell, _| {
        shell
            .workspace_shell
            .sessions
            .timelines
            .get(&fixture.session_id)
            .is_some_and(|timeline| timeline.subscribed)
    })
}

fn replay_event(session_id: &str, seq: u64, text: &str) -> SessionEventEnvelope {
    SessionEventEnvelope {
        session_id: session_id.to_owned(),
        seq,
        timestamp_ms: 0,
        event: SessionEventKind::AgentMessageChunk {
            text: text.to_owned(),
        },
    }
}

fn subscribe_page(
    session: &zaino_protocol::SessionDto,
    events: Vec<SessionEventEnvelope>,
    has_more: bool,
    latest_seq: u64,
) -> SessionSubscribeResult {
    let mut session = session.clone();
    session.latest_seq = latest_seq;
    SessionSubscribeResult {
        effective_config: None,
        session,
        events,
        latest_seq,
        has_more,
    }
}

/// Opens the Session and stops after the first replay batch.
fn open_until_first_batch(fixture: &mut Fixture) {
    record_answered_request(fixture);
    fixture.open_session();
    // The pause between two batches needs the Tokio runtime, which only `wait_until` drives.
    fixture.wait_until("first batch", |f| {
        timeline_state(f).is_some_and(|(seq, ..)| seq > 0)
    });
    assert!(matches!(timeline_state(fixture), Some((128, 1, _))));
}

#[gpui::test]
async fn paged_history_replay_applies_pages_in_order(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    let session = fixture
        .client
        .session_get(SessionGetParams {
            session_id: fixture.session_id.clone(),
        })
        .await
        .unwrap()
        .session;
    let id = fixture.session_id.clone();
    fixture.client.set_session_subscribe_pages(vec![
        subscribe_page(
            &session,
            vec![replay_event(&id, 1, "one"), replay_event(&id, 2, "two")],
            true,
            5,
        ),
        subscribe_page(
            &session,
            vec![replay_event(&id, 3, "three"), replay_event(&id, 4, "four")],
            true,
            5,
        ),
        subscribe_page(&session, vec![replay_event(&id, 5, "five")], false, 5),
    ]);
    fixture.open_session();
    fixture.wait_until("paged history", timeline_subscribed);
    assert_eq!(
        timeline_state(&fixture).map(|(seq, ..)| seq),
        Some(5),
        "all pages were not applied in order"
    );
    let calls = fixture.client.session_subscribe_calls();
    let after_seqs: Vec<_> = calls.iter().map(|call| call.after_seq).collect();
    assert_eq!(
        after_seqs,
        vec![Some(0), Some(2), Some(4)],
        "wrong after_seq across pages"
    );
    assert!(
        calls
            .iter()
            .all(|call| call.session_id == fixture.session_id),
        "{calls:?}"
    );
}

#[gpui::test]
async fn replay_stops_on_empty_page_with_more(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    let session = fixture
        .client
        .session_get(SessionGetParams {
            session_id: fixture.session_id.clone(),
        })
        .await
        .unwrap()
        .session;
    let id = fixture.session_id.clone();
    record(
        &fixture,
        3,
        SessionEventKind::AgentMessageChunk {
            text: "hidden".into(),
        },
    );
    fixture.client.set_session_subscribe_pages(vec![
        subscribe_page(
            &session,
            vec![replay_event(&id, 1, "one"), replay_event(&id, 2, "two")],
            true,
            2,
        ),
        subscribe_page(&session, Vec::new(), true, 2),
    ]);
    fixture.open_session();
    fixture.wait_until("replay stopped", timeline_subscribed);
    assert_eq!(
        timeline_state(&fixture).map(|(seq, ..)| seq),
        Some(2),
        "empty page continued into the fallback history"
    );
    assert_eq!(
        fixture.client.session_subscribe_calls().len(),
        2,
        "empty page requested another page"
    );
}

#[gpui::test]
async fn replay_stops_on_non_advancing_page(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    let session = fixture
        .client
        .session_get(SessionGetParams {
            session_id: fixture.session_id.clone(),
        })
        .await
        .unwrap()
        .session;
    let id = fixture.session_id.clone();
    record(
        &fixture,
        3,
        SessionEventKind::AgentMessageChunk {
            text: "hidden".into(),
        },
    );
    fixture.client.set_session_subscribe_pages(vec![
        subscribe_page(
            &session,
            vec![replay_event(&id, 1, "one"), replay_event(&id, 2, "two")],
            true,
            2,
        ),
        subscribe_page(&session, vec![replay_event(&id, 2, "two")], true, 2),
    ]);
    fixture.open_session();
    fixture.wait_until("replay stopped", timeline_subscribed);
    assert_eq!(
        timeline_state(&fixture).map(|(seq, ..)| seq),
        Some(2),
        "non-advancing page continued into the fallback history"
    );
    assert_eq!(
        fixture.client.session_subscribe_calls().len(),
        2,
        "non-advancing page requested another page"
    );
}

fn toast_ends_with(fixture: &Fixture, suffix: &str) -> bool {
    fixture.root_shell.read_with(&fixture.view, |shell, cx| {
        shell
            .toast_view
            .read(cx)
            .text()
            .is_some_and(|text| text.ends_with(suffix))
    })
}

#[gpui::test]
async fn close_during_loading_drops_a_request_answered_later(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    open_until_first_batch(&mut fixture);
    fixture.click("close-tab-0");
    fixture.wait_until("released history", |f| {
        timeline_state(f).is_none_or(|state| state == (LONG_HISTORY, 0, 0))
    });
}

#[gpui::test]
async fn reopen_during_loading_shows_the_complete_history(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    open_until_first_batch(&mut fixture);
    fixture.click("session-composer");
    fixture.view.simulate_input("Keep this draft");
    fixture.click("close-tab-0");
    fixture.open_session();
    fixture.wait_until("complete history", |f| {
        timeline_state(f).is_some_and(|(seq, pending, _)| seq == LONG_HISTORY && pending == 0)
    });
    fixture.click("session-composer");
    fixture.press_enter();
    fixture.wait_until("sent draft", |f| {
        let history = f
            .runtime
            .block_on(
                f.client
                    .session_subscribe(zaino_protocol::SessionSubscribeParams {
                        session_id: f.session_id.clone(),
                        after_seq: Some(LONG_HISTORY),
                    }),
            )
            .unwrap();
        history.events.first().is_some_and(|event| {
            matches!(
                &event.event,
                SessionEventKind::PromptSubmitted { text, .. } if text == "Keep this draft"
            )
        })
    });
}

#[gpui::test]
async fn reconnect_drops_a_closed_tab_request_answered_offline(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.emit(1, permission_request());
    fixture.wait_until("request", |f| timeline_state(f) == Some((1, 1, 1)));
    record(&fixture, 1, permission_request());
    fixture.click("close-tab-0");
    fixture.wait("session-island");
    fixture
        .client
        .emit_notification(crate::daemon_client::DaemonNotification::ConnectionClosed {
            reason: "offline".into(),
        });
    fixture.wait_until("offline", |f| {
        f.root_shell
            .read_with(&f.view, |shell, _| shell.client.is_none())
    });
    record(&fixture, 2, permission_resolved());
    let init = fixture.client.initialize().await.unwrap();
    let client = fixture.client.clone();
    fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        shell.attach_daemon(client, init, None, cx);
    });
    fixture.wait_until("answered request", |f| {
        timeline_state(f).is_none_or(|(_, pending, _)| pending == 0)
    });
}

#[gpui::test]
async fn request_in_an_idle_session_has_no_active_buttons_or_toast(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.wait(format!("session-{}", fixture.session_id).leak());
    record(&fixture, 1, permission_request());
    fixture.emit(
        2,
        SessionEventKind::StateChanged {
            state: SessionStateKind::Idle,
            reason: Some("turn_completed".into()),
            error: None,
        },
    );
    fixture.emit(1, permission_request());
    fixture.view.run_until_parked_with_frame();
    assert!(!toast_ends_with(&fixture, "needs you"));
    fixture.open_session();
    fixture.wait("session-permission-expired-1");
    assert!(
        fixture.view.drawn_bounds("session-allow-1").is_none(),
        "an idle Session must not offer Allow for an old request"
    );
    assert!(
        fixture.view.drawn_bounds("session-deny-1").is_none(),
        "an idle Session must not offer Deny for an old request"
    );
    assert!(!toast_ends_with(&fixture, "needs you"));
}

#[gpui::test]
async fn live_request_after_idle_state_stays_active_and_toasts(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.wait(format!("session-{}", fixture.session_id).leak());
    fixture.emit(1, permission_request());
    fixture.wait_until("request toast", |f| toast_ends_with(f, "needs you"));
    fixture.emit(
        2,
        SessionEventKind::StateChanged {
            state: SessionStateKind::NeedsYou,
            reason: Some("permission_requested".into()),
            error: None,
        },
    );
    fixture.open_session();
    fixture.wait("session-allow-1");
    assert!(fixture.view.drawn_bounds("session-allow-1").is_some());
}

#[gpui::test]
async fn old_list_cannot_reopen_archived_session(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    f.open_session();
    let old = f
        .runtime
        .block_on(crate::model::workspaces::WorkspaceSnapshot::fetch(
            f.client.as_ref(),
            &crate::model::workspaces::DaemonId(None),
        ))
        .unwrap();
    open_session_context_menu(&mut f);
    f.click("context-menu-archive");
    f.wait("workspace-no-tabs");
    f.root_shell.update(&mut f.view, |shell, cx| {
        shell.workspace_shell.model.apply(old);
        shell.watch_selected_session(cx);
        cx.notify();
    });
    f.view.run_until_parked_with_frame();
    assert!(
        f.view
            .drawn_bounds(format!("session-{}", f.session_id).leak())
            .is_none()
    );
}

#[gpui::test]
async fn old_list_snapshot_keeps_a_live_request_active(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.wait(format!("session-{}", fixture.session_id).leak());
    let old = fixture
        .runtime
        .block_on(crate::model::workspaces::WorkspaceSnapshot::fetch(
            fixture.client.as_ref(),
            &crate::model::workspaces::DaemonId(None),
        ))
        .unwrap();
    fixture.open_session();
    fixture.emit(1, permission_request());
    fixture.wait("session-allow-1");
    fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        shell.workspace_shell.model.apply(old);
        shell.watch_selected_session(cx);
    });
    fixture.view.run_until_parked_with_frame();
    assert!(
        fixture.view.drawn_bounds("session-allow-1").is_some(),
        "an older list snapshot expired the live request"
    );
}

#[gpui::test]
async fn old_list_snapshot_with_following_progress_keeps_live_request_active(
    app: &mut TestAppContext,
) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.wait(format!("session-{}", fixture.session_id).leak());
    let old = fixture
        .runtime
        .block_on(crate::model::workspaces::WorkspaceSnapshot::fetch(
            fixture.client.as_ref(),
            &crate::model::workspaces::DaemonId(None),
        ))
        .unwrap();
    fixture.open_session();
    fixture.emit(1, permission_request());
    fixture.emit(
        2,
        SessionEventKind::StateChanged {
            state: SessionStateKind::NeedsYou,
            reason: Some("permission_requested".into()),
            error: None,
        },
    );
    fixture.wait("session-allow-1");
    fixture.root_shell.update(&mut fixture.view, |shell, _| {
        shell.workspace_shell.model.apply(old);
    });
    fixture.emit(
        3,
        SessionEventKind::ProgressChanged {
            progress: zaino_protocol::SessionProgress::default(),
        },
    );
    fixture.view.run_until_parked_with_frame();
    assert!(
        fixture.view.drawn_bounds("session-allow-1").is_some(),
        "an older list snapshot plus a progress event expired the live request"
    );
}

#[gpui::test]
async fn watch_workspaces_on_same_connection_keeps_live_request_active(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.wait(format!("session-{}", fixture.session_id).leak());
    let old = fixture
        .runtime
        .block_on(crate::model::workspaces::WorkspaceSnapshot::fetch(
            fixture.client.as_ref(),
            &crate::model::workspaces::DaemonId(None),
        ))
        .unwrap();
    fixture.open_session();
    fixture.emit(1, permission_request());
    fixture.emit(
        2,
        SessionEventKind::StateChanged {
            state: SessionStateKind::NeedsYou,
            reason: Some("permission_requested".into()),
            error: None,
        },
    );
    fixture.wait("session-allow-1");
    let client = fixture.client.clone();
    fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        shell.workspace_shell.watch = None;
        shell.watch_workspaces(client, cx);
        shell.workspace_shell.model.apply(old);
    });
    fixture.emit(
        3,
        SessionEventKind::ProgressChanged {
            progress: zaino_protocol::SessionProgress::default(),
        },
    );
    fixture.view.run_until_parked_with_frame();
    assert!(
        fixture.view.drawn_bounds("session-allow-1").is_some(),
        "watch_workspaces on the same connection let an older list snapshot expire the live request"
    );
}

#[gpui::test]
async fn attach_daemon_accepts_list_with_lower_latest_seq(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.wait(format!("session-{}", fixture.session_id).leak());
    let old = fixture
        .runtime
        .block_on(crate::model::workspaces::WorkspaceSnapshot::fetch(
            fixture.client.as_ref(),
            &crate::model::workspaces::DaemonId(None),
        ))
        .unwrap();
    fixture.open_session();
    fixture.emit(1, permission_request());
    fixture.emit(
        2,
        SessionEventKind::StateChanged {
            state: SessionStateKind::NeedsYou,
            reason: Some("permission_requested".into()),
            error: None,
        },
    );
    fixture.wait("session-allow-1");
    let init = fixture.client.initialize().await.unwrap();
    let client = fixture.client.clone();
    fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        shell.attach_daemon(client, init, None, cx);
        shell.workspace_shell.model.apply(old);
    });
    fixture.emit(
        3,
        SessionEventKind::ProgressChanged {
            progress: zaino_protocol::SessionProgress::default(),
        },
    );
    fixture.view.run_until_parked_with_frame();
    assert!(
        fixture.view.drawn_bounds("session-allow-1").is_none(),
        "a real reconnect through attach_daemon should accept a list with a lower latest_seq"
    );
}

#[gpui::test]
async fn replayed_request_in_an_idle_session_expires_without_a_toast(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    record(&fixture, 1, permission_request());
    record(
        &fixture,
        2,
        SessionEventKind::StateChanged {
            state: SessionStateKind::NeedsYou,
            reason: Some("permission_requested".into()),
            error: None,
        },
    );
    fixture
        .client
        .set_session_state(&fixture.session_id, SessionStateKind::Idle);
    fixture.open_session();
    fixture.wait("session-permission-expired-1");
    assert!(fixture.view.drawn_bounds("session-allow-1").is_none());
    assert!(!toast_ends_with(&fixture, "needs you"));
}

#[gpui::test]
async fn never_opened_session_shows_a_toast_only_for_a_request(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.wait(format!("session-{}", fixture.session_id).leak());
    let finished = SessionEventKind::TurnCompleted {
        stop_reason: "end_turn".into(),
    };
    fixture.emit(1, finished.clone());
    fixture.permission(2);
    fixture.wait_until("request toast", |f| toast_ends_with(f, "needs you"));
    fixture.emit(3, finished);
    // The answer follows the result in the stream, so the Client has read both.
    fixture.emit(4, permission_resolved_for("request-2"));
    fixture.wait_until("answer", |f| {
        timeline_state(f).is_some_and(|(seq, pending, _)| seq == 4 && pending == 0)
    });
    assert!(toast_ends_with(&fixture, "needs you"));
}

#[gpui::test]
async fn restored_tab_closed_without_viewing_shows_the_result_toast(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.wait(format!("session-{}", fixture.session_id).leak());
    let workspace_id = fixture.root_shell.read_with(&fixture.view, |shell, _| {
        let model = &shell.workspace_shell.model;
        model.current().unwrap().to_owned()
    });
    let viewed = fixture
        .client
        .session_create(SessionCreateParams {
            workspace_id: workspace_id.clone(),
            title: Some("Other work".into()),
            harness: zaino_protocol::HarnessKind::DEFAULT.as_str().into(),
            role: None,
            model: None,
        })
        .await
        .unwrap()
        .session
        .id;
    let tab = |id: &str| serde_json::json!({"kind": "session", "value": id});
    let layout = serde_json::json!({
        "current": workspace_id,
        "sets": { workspace_id.clone(): {
            "tabs": [tab(&viewed), tab(&fixture.session_id)],
            "active": tab(&viewed),
        }},
    });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workspace-tabs.json");
    let saved = path.clone();
    fixture
        .runtime
        .block_on(async {
            tokio::task::spawn_blocking(move || std::fs::write(saved, layout.to_string())).await
        })
        .unwrap()
        .unwrap();
    // Load the saved tabs in the same way as a new Client does.
    // The file reader wakes the Client from a Tokio thread.
    fixture.view.background_executor().allow_parking();
    let init = fixture.client.initialize().await.unwrap();
    let client = fixture.client.clone();
    fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        shell.workspace_shell.path = Some(path);
        shell.workspace_shell.loaded = false;
        shell.attach_daemon(client, init, None, cx);
    });
    fixture.wait("close-tab-1");
    fixture.click("close-tab-1");
    fixture.emit(
        1,
        SessionEventKind::TurnCompleted {
            stop_reason: "end_turn".into(),
        },
    );
    fixture.wait_until("result toast", |f| toast_ends_with(f, "finished"));
}

#[gpui::test]
async fn restored_tab_closed_before_lists_apply_shows_the_result_toast(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.wait(format!("session-{}", fixture.session_id).leak());
    let workspace_id = fixture.root_shell.read_with(&fixture.view, |shell, _| {
        let model = &shell.workspace_shell.model;
        model.current().unwrap().to_owned()
    });
    let viewed = fixture
        .client
        .session_create(SessionCreateParams {
            workspace_id: workspace_id.clone(),
            title: Some("Other work".into()),
            harness: zaino_protocol::HarnessKind::DEFAULT.as_str().into(),
            role: None,
            model: None,
        })
        .await
        .unwrap()
        .session
        .id;
    let tab = |id: &str| serde_json::json!({"kind": "session", "value": id});
    let layout = serde_json::json!({
        "current": workspace_id,
        "sets": { workspace_id.clone(): {
            "tabs": [tab(&viewed), tab(&fixture.session_id)],
            "active": tab(&viewed),
        }},
    });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workspace-tabs.json");
    let saved = path.clone();
    fixture
        .runtime
        .block_on(async {
            tokio::task::spawn_blocking(move || std::fs::write(saved, layout.to_string())).await
        })
        .unwrap()
        .unwrap();
    fixture.view.background_executor().allow_parking();
    let sessions = fixture
        .client
        .session_list(zaino_protocol::SessionListParams::default())
        .await
        .unwrap();
    let held = fixture.client.hold_session_list();
    let init = fixture.client.initialize().await.unwrap();
    let client = fixture.client.clone();
    fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        shell.workspace_shell.path = Some(path);
        shell.workspace_shell.loaded = false;
        shell.attach_daemon(client, init, None, cx);
    });
    fixture.wait("close-tab-1");
    assert!(fixture.root_shell.read_with(&fixture.view, |shell, _| {
        shell
            .workspace_shell
            .model
            .session(&fixture.session_id)
            .is_none()
    }));
    fixture.click("close-tab-1");
    fixture.emit(
        1,
        SessionEventKind::TurnCompleted {
            stop_reason: "end_turn".into(),
        },
    );
    // The event reaches the Client before the lists.
    fixture.view.run_until_parked_with_frame();
    assert!(!toast_ends_with(&fixture, "finished"));
    held.send(Ok(sessions)).unwrap();
    fixture.wait_until("result toast", |f| toast_ends_with(f, "finished"));
}

#[gpui::test]
async fn event_before_saved_tabs_load_shows_the_result_toast(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.wait(format!("session-{}", fixture.session_id).leak());
    let workspace_id = fixture.root_shell.read_with(&fixture.view, |shell, _| {
        let model = &shell.workspace_shell.model;
        model.current().unwrap().to_owned()
    });
    let viewed = fixture
        .client
        .session_create(SessionCreateParams {
            workspace_id: workspace_id.clone(),
            title: Some("Other work".into()),
            harness: zaino_protocol::HarnessKind::DEFAULT.as_str().into(),
            role: None,
            model: None,
        })
        .await
        .unwrap()
        .session
        .id;
    let tab = |id: &str| serde_json::json!({"kind": "session", "value": id});
    let layout = serde_json::json!({
        "current": workspace_id,
        "sets": { workspace_id.clone(): {
            "tabs": [tab(&viewed), tab(&fixture.session_id)],
            "active": tab(&viewed),
        }},
    });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workspace-tabs.json");
    let saved = path.clone();
    fixture
        .runtime
        .block_on(async {
            tokio::task::spawn_blocking(move || std::fs::write(saved, layout.to_string())).await
        })
        .unwrap()
        .unwrap();
    fixture.view.background_executor().allow_parking();
    let sessions = fixture
        .client
        .session_list(zaino_protocol::SessionListParams::default())
        .await
        .unwrap();
    let held_lists = fixture.client.hold_session_list();
    let (release_layout, held_layout) = tokio::sync::oneshot::channel();
    let init = fixture.client.initialize().await.unwrap();
    let client = fixture.client.clone();
    fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        shell
            .workspace_shell
            .model
            .replace(crate::model::workspaces::Workspaces::default());
        shell.workspace_shell.path = Some(path);
        shell.workspace_shell.loaded = false;
        shell.workspace_shell.layout_load = Some(held_layout);
        shell.attach_daemon(client, init, None, cx);
    });
    fixture.emit(
        1,
        SessionEventKind::TurnCompleted {
            stop_reason: "end_turn".into(),
        },
    );
    fixture.view.run_until_parked_with_frame();
    release_layout.send(()).unwrap();
    fixture.wait("close-tab-1");
    fixture.click("close-tab-1");
    held_lists.send(Ok(sessions)).unwrap();
    fixture.wait_until("result toast", |f| toast_ends_with(f, "finished"));
}

#[gpui::test]
async fn history_joins_the_live_timeline_and_renders_acp_updates(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    for (seq, event) in [
        (
            1,
            SessionEventKind::PromptSubmitted {
                text: "Review this patch".into(),
                prompt_id: None,
            },
        ),
        (
            2,
            SessionEventKind::AgentMessageChunk {
                text: "I will ".into(),
            },
        ),
    ] {
        fixture.client.record_session_event(SessionEventEnvelope {
            session_id: fixture.session_id.clone(),
            seq,
            timestamp_ms: 0,
            event,
        });
    }
    fixture.open_session();
    fixture.emit(
        3,
        SessionEventKind::AgentMessageChunk {
            text: "review it.".into(),
        },
    );
    fixture.emit(
        3,
        SessionEventKind::AgentMessageChunk {
            text: "duplicate".into(),
        },
    );
    fixture.wait("session-user-1");
    fixture.wait("session-agent-2");
    assert!(fixture.view.drawn_bounds("session-agent-3").is_none());
    fixture.emit(
        4,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "plan",
                "entries": [{"content": "Review changes", "status": "in_progress"}],
            }),
        },
    );
    fixture.emit(
        5,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call", "toolCallId": "edit", "title": "Edit test.txt",
                "content": [
                    {"type": "content", "content": {"type": "text", "text": "Updated fixture"}},
                    {"type": "diff", "path": "test.txt", "oldText": "old\n", "newText": "new\n"}
                ],
            }),
        },
    );
    fixture.emit(
        6,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call", "toolCallId": "delegate", "title": "Review helper",
                "kind": "other", "_meta": {"subagent": true}, "status": "in_progress",
            }),
        },
    );
    fixture.emit(
        7,
        SessionEventKind::StateChanged {
            state: SessionStateKind::Running,
            reason: None,
            error: None,
        },
    );
    fixture.click("session-tool-5");
    fixture.wait("session-tool-output-5");
    fixture.wait("session-work-diff-5-0");
    fixture.wait("session-open-full-diff-5-0");
    fixture.wait("session-tool-6");
    assert!(fixture.view.drawn_bounds("session-plan-4").is_none());
    fixture.wait("session-thinking");
    fixture.emit(
        8,
        SessionEventKind::StateChanged {
            state: SessionStateKind::Idle,
            reason: None,
            error: None,
        },
    );
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.drawn_bounds("session-thinking").is_none());
}

#[gpui::test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
async fn composer_sends_a_multiline_message_and_cancels_the_turn(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.click("session-composer");
    fixture.view.simulate_input("first");
    fixture.view.simulate_keystrokes("shift-enter");
    assert!(fixture.view.drawn_bounds("session-cancel").is_none());
    fixture.view.simulate_input("second");
    fixture.view.simulate_keystrokes("enter");
    fixture.wait("session-user-1");
    let history = fixture
        .client
        .session_subscribe(zaino_protocol::SessionSubscribeParams {
            session_id: fixture.session_id.clone(),
            after_seq: None,
        })
        .await
        .unwrap();
    assert!(matches!(
        &history.events[0].event,
        SessionEventKind::PromptSubmitted { text, .. } if text == "first\nsecond"
    ));
    fixture.click("session-cancel");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        fixture.view.run_until_parked_with_frame();
        if fixture.view.drawn_bounds("session-cancel").is_none() {
            break;
        }
        assert!(Instant::now() < deadline, "Turn did not stop");
        fixture
            .runtime
            .block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
    }
    let reply = fixture
        .client
        .session_get(SessionGetParams {
            session_id: fixture.session_id,
        })
        .await
        .unwrap();
    assert_eq!(reply.session.state, SessionStateKind::Idle);
}

#[gpui::test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
async fn island_collapses_on_navigation_and_hides_when_session_is_open(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.wait(format!("session-{}", fixture.session_id).leak());
    fixture.permission(1);
    fixture.click("session-island");
    fixture.wait("session-island-expanded");
    fixture.click("nav-lineups");
    fixture.wait("session-island");
    assert!(
        fixture
            .view
            .drawn_bounds("session-island-expanded")
            .is_none()
    );
    fixture.open_session();
    fixture.wait("session-deny-1");
    assert!(fixture.view.drawn_bounds("session-island").is_none());
    fixture.click("close-tab-0");
    fixture.click("session-island");
    fixture.click("session-island-deny");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        fixture.view.run_until_parked_with_frame();
        if fixture.view.drawn_bounds("session-island").is_none() {
            break;
        }
        assert!(Instant::now() < deadline, "Island did not clear");
        fixture
            .runtime
            .block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
    }
    let reply = fixture
        .client
        .session_get(SessionGetParams {
            session_id: fixture.session_id,
        })
        .await
        .unwrap();
    assert_eq!(reply.session.state, SessionStateKind::Running);
}

#[gpui::test]
async fn composer_switches_live_advertised_model_and_mode(app: &mut TestAppContext) {
    use zaino_protocol::{SessionSelection, SessionSelectionOption};

    fn choices(current: &str, other: &str) -> SessionSelection {
        SessionSelection {
            current_id: current.into(),
            current_name: Some(current.into()),
            available: [current, other]
                .into_iter()
                .map(|id| SessionSelectionOption {
                    id: id.into(),
                    name: id.into(),
                    description: None,
                })
                .collect(),
        }
    }

    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    assert!(fixture.view.drawn_bounds("session-select-Model").is_none());
    assert!(fixture.view.drawn_bounds("session-select-Mode").is_none());
    let event = SessionEventKind::ModelModeChanged {
        model: Some(choices("fast", "balanced")),
        mode: Some(choices("plan", "build")),
    };
    fixture.client.record_session_event(SessionEventEnvelope {
        session_id: fixture.session_id.clone(),
        seq: 1,
        timestamp_ms: 0,
        event: event.clone(),
    });
    fixture.emit(1, event);
    fixture.click("session-select-Model");
    fixture.click("session-option-Model-balanced");
    fixture.wait("session-current-Model-balanced");
    fixture.click("session-select-Mode");
    fixture.click("session-option-Mode-build");
    fixture.wait("session-current-Mode-build");
    let current = fixture
        .client
        .session_get(SessionGetParams {
            session_id: fixture.session_id,
        })
        .await
        .unwrap()
        .session;
    assert_eq!(current.model.unwrap().current_id, "balanced");
    assert_eq!(current.mode.unwrap().current_id, "build");
}

#[gpui::test]
#[expect(
    clippy::cognitive_complexity,
    reason = "Assertions follow one Session before and after the Harness list arrives"
)]
async fn composer_shows_stored_model_and_mode_until_the_harness_list_arrives(
    app: &mut TestAppContext,
) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");

    // No stored value and no list: nothing is shown.
    assert!(fixture.view.drawn_bounds("session-select-Model").is_none());
    assert!(fixture.view.drawn_bounds("session-select-Mode").is_none());
    assert!(fixture.view.drawn_bounds("session-stored-Model").is_none());
    assert!(fixture.view.drawn_bounds("session-stored-Mode").is_none());

    // A restarted Daemon has the stored values and names, with an empty list.
    let model_selection = zaino_protocol::SessionSelection {
        current_id: "fast".into(),
        current_name: Some("Fast 5.5".into()),
        available: Vec::new(),
    };
    let mode_entry = zaino_protocol::SessionSelection {
        current_id: "plan".into(),
        current_name: Some("Plan mode".into()),
        available: Vec::new(),
    };
    assert_eq!(
        ZainoShell::selection_display_name(&model_selection),
        "Fast 5.5"
    );
    assert_eq!(ZainoShell::selection_display_name(&mode_entry), "Plan mode");
    assert_eq!(
        ZainoShell::selection_display_name(&zaino_protocol::SessionSelection {
            current_id: "haiku".into(),
            current_name: None,
            available: Vec::new(),
        }),
        "haiku"
    );
    assert_eq!(
        ZainoShell::selection_display_name(&zaino_protocol::SessionSelection {
            current_id: "haiku".into(),
            current_name: Some(String::new()),
            available: Vec::new(),
        }),
        "haiku"
    );
    let stored = SessionEventKind::ModelModeChanged {
        model: Some(model_selection),
        mode: Some(mode_entry),
    };
    fixture.client.record_session_event(SessionEventEnvelope {
        session_id: fixture.session_id.clone(),
        seq: 1,
        timestamp_ms: 0,
        event: stored.clone(),
    });
    fixture.emit(1, stored);
    let stored_model = fixture.wait("session-stored-Model");
    let stored_mode = fixture.wait("session-stored-Mode");
    let composer_before = fixture.wait("session-composer-box");
    assert_eq!(stored_model.size.height, px(28.0));
    assert_eq!(stored_mode.size.height, px(28.0));
    assert!(fixture.view.drawn_bounds("session-select-Model").is_none());
    assert!(fixture.view.drawn_bounds("session-select-Mode").is_none());

    // The label takes no focus of its own and opens no menu.
    let root_focus = fixture
        .root_shell
        .read_with(&fixture.view, |shell, _| shell.root_focus.clone());
    fixture.click("session-composer");
    let composer_focus = fixture.view.update(|window, cx| window.focused(cx));
    assert!(composer_focus.is_some());
    assert_ne!(composer_focus, Some(root_focus.clone()));
    fixture.click("session-stored-Model");
    assert_eq!(
        fixture.view.update(|window, cx| window.focused(cx)),
        Some(root_focus)
    );
    assert!(
        fixture
            .view
            .drawn_bounds("session-selection-Model")
            .is_none()
    );

    // The label explains when it can be changed.
    fixture
        .view
        .simulate_mouse_move(stored_model.center(), None, Modifiers::default());
    fixture.advance(600);
    fixture.wait("tooltip-You can change this after the next message starts the agent");

    // When the Harness list arrives, the control replaces the label in place.
    let live = SessionEventKind::ModelModeChanged {
        model: Some(live_selection(
            "fast",
            &[("fast", "Fast 5.5"), ("balanced", "balanced")],
        )),
        mode: Some(live_selection(
            "plan",
            &[("plan", "Plan mode"), ("build", "build")],
        )),
    };
    fixture.client.record_session_event(SessionEventEnvelope {
        session_id: fixture.session_id.clone(),
        seq: 2,
        timestamp_ms: 0,
        event: live.clone(),
    });
    fixture.emit(2, live);
    let control_model = fixture.wait("session-select-Model");
    let control_mode = fixture.wait("session-select-Mode");
    assert!(fixture.view.drawn_bounds("session-stored-Model").is_none());
    assert!(fixture.view.drawn_bounds("session-stored-Mode").is_none());
    assert_eq!(control_model.origin, stored_model.origin);
    assert_eq!(control_mode.origin, stored_mode.origin);
    assert_eq!(control_model.size.height, stored_model.size.height);
    assert_eq!(control_mode.size.height, stored_mode.size.height);
    assert_eq!(
        fixture.wait("session-composer-box"),
        composer_before,
        "the composer does not jump when the list arrives"
    );
}

#[gpui::test]
async fn inline_image_scales_with_rem(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    let media_type = zaino_protocol::ImageMediaType::Png;
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::RgbaImage::new(100, 50)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    let byte_len = bytes.get_ref().len() as u64;
    fixture
        .client
        .set_session_image(&fixture.session_id, "photo", media_type, bytes.into_inner());
    fixture.emit(
        1,
        SessionEventKind::AgentImageAttached {
            image_id: "photo".into(),
            name: "photo.png".into(),
            caption: None,
            media_type,
            width: 100,
            height: 50,
            byte_len,
        },
    );
    assert_eq!(
        fixture.wait("agent-inline-image").size,
        gpui::size(px(100.), px(50.))
    );
    fixture.view.update(|window, _| {
        window.set_rem_size(px(24.));
        crate::ui::full_redraw(window);
    });
    fixture.view.run_until_parked_with_frame();
    assert_eq!(
        fixture.wait("agent-inline-image").size,
        gpui::size(px(150.), px(75.))
    );
}

#[gpui::test]
async fn archiving_releases_session_images(app: &mut TestAppContext) {
    use crate::ui::shell::workspaces::session::agent_images::AgentImageRow;
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    let id = fixture.session_id.clone();
    let media_type = zaino_protocol::ImageMediaType::Png;
    fixture.emit(
        1,
        SessionEventKind::AgentImageAttached {
            image_id: "photo".into(),
            name: "photo.png".into(),
            caption: None,
            media_type,
            width: 10,
            height: 10,
            byte_len: 10,
        },
    );
    fixture.wait_until("image requested", |f| {
        f.root_shell.read_with(&f.view, |shell, _| {
            shell
                .workspace_shell
                .sessions
                .images
                .get(&id, "photo")
                .is_some()
        })
    });
    fixture.view.update(|window, cx| {
        fixture.root_shell.update(cx, |shell, cx| {
            shell.open_image_lightbox(
                id.clone(),
                AgentImageRow {
                    image_id: "photo".into(),
                    name: "photo.png".into(),
                    caption: None,
                    media_type,
                    width: 10,
                    height: 10,
                },
                window,
                cx,
            );
            shell.archive_session(&id, cx);
        });
    });
    fixture.wait("workspace-no-tabs");
    fixture.root_shell.update(&mut fixture.view, |shell, _| {
        let images = &shell.workspace_shell.sessions.images;
        assert!(images.lightbox.is_none() && images.get(&id, "photo").is_none());
    });
}

#[gpui::test]
async fn archived_session_retains_cached_images_on_watch(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    let id = fixture.session_id.clone();
    fixture.emit(
        1,
        SessionEventKind::AgentImageAttached {
            image_id: "photo".into(),
            name: "photo.png".into(),
            caption: None,
            media_type: zaino_protocol::ImageMediaType::Png,
            width: 10,
            height: 10,
            byte_len: 10,
        },
    );
    fixture.wait_until("image cached", |f| {
        f.root_shell.read_with(&f.view, |shell, _| {
            shell
                .workspace_shell
                .sessions
                .images
                .get(&id, "photo")
                .is_some()
        })
    });
    let mut archived = fixture
        .client
        .session_subscribe(zaino_protocol::SessionSubscribeParams {
            session_id: id.clone(),
            after_seq: None,
        })
        .await
        .unwrap()
        .session;
    archived.archived = true;
    fixture.view.update(|_, cx| {
        fixture.root_shell.update(cx, |shell, cx| {
            shell.workspace_shell.model.refresh_session(archived);
            shell.watch_selected_session(cx);
        });
    });
    fixture.root_shell.read_with(&fixture.view, |shell, _| {
        assert!(
            shell
                .workspace_shell
                .sessions
                .images
                .get(&id, "photo")
                .is_some(),
            "archived session should keep its cached images when selected"
        );
    });
    fixture.view.update(|_, cx| {
        fixture.root_shell.update(cx, |shell, cx| {
            assert!(
                shell
                    .workspace_shell
                    .model
                    .close(&crate::model::workspaces::Tab::Session(id.clone()))
            );
            shell.watch_selected_session(cx);
            assert!(
                shell
                    .workspace_shell
                    .sessions
                    .images
                    .get(&id, "photo")
                    .is_none()
            );
        });
    });
}

#[gpui::test]
async fn archiving_closes_the_session_tab_and_preserves_history(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.client.record_session_event(SessionEventEnvelope {
        session_id: fixture.session_id.clone(),
        seq: 1,
        timestamp_ms: 0,
        event: SessionEventKind::PromptSubmitted {
            text: "Keep this message".into(),
            prompt_id: None,
        },
    });
    fixture.open_session();
    fixture.wait("session-user-1");
    open_session_context_menu(&mut fixture);
    fixture.click("context-menu-archive");
    fixture.wait("workspace-no-tabs");
    assert!(fixture.view.drawn_bounds("tab-label-0").is_none());
    let history = fixture
        .client
        .session_subscribe(zaino_protocol::SessionSubscribeParams {
            session_id: fixture.session_id,
            after_seq: None,
        })
        .await
        .unwrap();
    assert!(history.session.archived);
    assert_eq!(history.events.len(), 1);
}

#[gpui::test]
async fn long_session_recovers_missed_events_without_moving_the_scrolled_view(
    app: &mut TestAppContext,
) {
    let executor = app.executor();
    let mut fixture = Fixture::new(app).await.unwrap();
    for seq in 1..=1200 {
        fixture.client.record_session_event(SessionEventEnvelope {
            session_id: fixture.session_id.clone(),
            seq,
            timestamp_ms: 0,
            event: SessionEventKind::PromptSubmitted {
                text: format!("Message {seq}"),
                prompt_id: None,
            },
        });
    }
    fixture.open_session();
    fixture.wait("session-user-1200");
    let viewport = fixture.wait("session-timeline");
    let before_scroll = fixture.wait("session-user-1190");
    assert!(fixture.view.drawn_bounds("session-user-1").is_none());
    let scroll = |delta| gpui::ScrollEvent {
        position: viewport.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(delta))),
        ..Default::default()
    };
    fixture.view.simulate_event(scroll(240.0));
    let scrolled = fixture.wait("session-user-1190");
    assert!(scrolled.origin.y > before_scroll.origin.y);

    // The Daemon has a new event but the broadcast did not reach this Client.
    fixture.client.record_session_event(SessionEventEnvelope {
        session_id: fixture.session_id.clone(),
        seq: 1201,
        timestamp_ms: 0,
        event: SessionEventKind::PromptSubmitted {
            text: "Recovered message".into(),
            prompt_id: None,
        },
    });
    executor.advance_clock(Duration::from_secs(3));
    fixture.view.run_until_parked_with_frame();
    fixture
        .runtime
        .block_on(async { tokio::task::yield_now().await });
    fixture.view.run_until_parked_with_frame();
    assert_eq!(
        fixture.wait("session-user-1190").origin.y,
        scrolled.origin.y
    );

    fixture.view.simulate_event(scroll(-500.0));
    fixture.wait("session-user-1201");
}

#[gpui::test]
async fn reduce_motion_expands_the_island_immediately_in_an_active_window(
    app: &mut TestAppContext,
) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.view.update(|window, _| window.activate_window());
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.update(|window, _| window.is_window_active()));
    fixture.wait(format!("session-{}", fixture.session_id).leak());
    fixture.permission(1);
    let compact = fixture.wait("session-island");
    assert_eq!(compact.size.width, px(262.0));
    fixture.view.update(|_, cx| cx.set_reduce_motion(true));
    fixture.click("session-island");
    fixture.wait("session-island-expanded");
    assert!(fixture.view.update(|_, cx| cx.reduce_motion()));
    let expanded = fixture.wait("session-island");
    assert_eq!(expanded.size.width, px(392.0));
    assert!(
        fixture
            .view
            .drawn_bounds("session-island-expanded")
            .is_some()
    );
    assert!(fixture.view.drawn_bounds("session-island-allow").is_some());
    assert!(!fixture.requests_frames());
}

#[gpui::test]
async fn permission_is_no_longer_actionable_when_the_harness_exits(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.wait(format!("session-{}", fixture.session_id).leak());
    fixture.permission(1);
    fixture.wait("session-island");
    fixture.emit(
        2,
        SessionEventKind::StateChanged {
            state: SessionStateKind::Error,
            reason: Some("agent_exited".into()),
            error: Some("Harness exited".into()),
        },
    );
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.drawn_bounds("session-island").is_none());
    fixture.open_session();
    fixture.wait("session-permission-expired-1");
    assert!(fixture.view.drawn_bounds("session-allow-1").is_none());
}

#[gpui::test]
async fn notification_lag_replays_the_open_timeline(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.client.record_session_event(SessionEventEnvelope {
        session_id: fixture.session_id.clone(),
        seq: 1,
        timestamp_ms: 0,
        event: SessionEventKind::PromptSubmitted {
            text: "First prompt".into(),
            prompt_id: None,
        },
    });
    fixture.open_session();
    fixture.wait("session-user-1");

    fixture.client.record_session_event(SessionEventEnvelope {
        session_id: fixture.session_id.clone(),
        seq: 2,
        timestamp_ms: 0,
        event: SessionEventKind::AgentMessageChunk {
            text: "Missed reply".into(),
        },
    });
    // Overflow the mock's 32-entry broadcast without yielding to GPUI.
    for _ in 0..64 {
        fixture
            .client
            .emit_notification(crate::daemon_client::DaemonNotification::UsageChanged);
    }
    fixture.wait("session-agent-2");
}

#[gpui::test]
async fn permission_card_shows_applied_policy_files_when_present(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.permission_with_policies(1, None, vec!["review.toml".into()]);
    fixture.wait("session-permission-policy-1");
}

#[gpui::test]
async fn permission_card_hides_policy_label_when_none_applied(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.permission(1);
    fixture.wait("session-allow-1");
    assert!(
        fixture
            .view
            .drawn_bounds("session-permission-policy-1")
            .is_none()
    );
}

#[gpui::test]
async fn permission_card_puts_policy_beside_the_short_title(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.permission_with_policies(1, None, vec!["standard-dev.toml".into()]);
    let title = fixture.wait("session-permission-title-1-Permission required");
    let policy = fixture.wait("session-permission-policy-1");
    let card = fixture.wait("session-permission-card-1");
    assert!(
        policy.left() >= title.right(),
        "policy file name sits at the right of the title"
    );
    assert!(
        (policy.top() - title.top()).abs() <= px(6.),
        "policy file name shares the title row"
    );
    assert!(policy.right() <= card.right());
}

#[gpui::test]
async fn permission_title_hides_raw_json_and_result_opens_on_click(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.permission_for_tool(1, Some("tool-1"));
    fixture.wait("session-allow-1");
    fixture.advance(500);
    fixture.click("session-allow-1");
    fixture.wait("session-permission-answered-1");
    fixture.emit(
        2,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tool-1",
                "status": "completed",
                "content": [
                    {"type": "content", "content": {"type": "text", "text": "{\"ok\":true,\"items\":[1,2]}"}},
                ],
            }),
        },
    );
    fixture.wait("session-permission-title-1-Allowed cargo test");
    assert!(
        fixture
            .view
            .drawn_bounds("session-permission-right-1-{\"ok\":true,\"items\":[1,2]}")
            .is_none(),
        "raw JSON never shows in the permission work line"
    );
    let line = fixture.wait("session-permission-title-line-1");
    assert!(line.size.height <= px(24.0), "title is one line");
    assert!(
        fixture
            .view
            .drawn_bounds("session-permission-result-1")
            .is_none()
    );
    fixture.click("session-permission-answered-1");
    fixture.wait("session-permission-result-1");
}

#[gpui::test]
async fn long_permission_result_truncates_title_and_opens_full_result(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.permission_for_tool(1, Some("tool-1"));
    fixture.wait("session-allow-1");
    fixture.advance(500);
    fixture.click("session-allow-1");
    fixture.wait("session-permission-answered-1");
    let long = "result-".to_owned() + &"x".repeat(240);
    fixture.emit(
        2,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tool-1",
                "status": "completed",
                "content": [
                    {"type": "content", "content": {"type": "text", "text": long}},
                ],
            }),
        },
    );
    let line = fixture.wait("session-permission-title-line-1");
    let row = fixture.wait("session-permission-answered-1");
    assert!(line.size.height <= px(24.0), "title is one short line");
    assert!(line.size.width <= row.size.width);
    assert!(
        fixture
            .view
            .drawn_bounds("session-permission-result-1")
            .is_none()
    );
    fixture.click("session-permission-answered-1");
    let result = fixture.wait("session-permission-result-1");
    assert!(result.size.width <= row.size.width);
    assert!(result.size.height > px(12.0));
}

#[gpui::test]
async fn session_view_column_and_user_message_follow_design(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.client.record_session_event(SessionEventEnvelope {
        session_id: fixture.session_id.clone(),
        seq: 1,
        timestamp_ms: 0,
        event: SessionEventKind::PromptSubmitted {
            text: "First message".into(),
            prompt_id: None,
        },
    });
    fixture.client.record_session_event(SessionEventEnvelope {
        session_id: fixture.session_id.clone(),
        seq: 2,
        timestamp_ms: 0,
        event: SessionEventKind::AgentMessageChunk {
            text: "Reply".into(),
        },
    });
    fixture.open_session();
    let user = fixture.wait("session-user-1");
    let reply = fixture.wait("session-agent-2");
    let column = fixture.wait("session-column");
    assert!(fixture.view.drawn_bounds("session-meta").is_none());
    assert_eq!(column.size.width, px(660.0));
    assert_eq!(
        column.right() - user.right(),
        px(20.0),
        "column has 20px horizontal padding"
    );
    assert_eq!(
        user.top() - column.top(),
        px(14.0),
        "14px gap above the first message"
    );
    assert_eq!(
        reply.top() - user.bottom(),
        px(14.0),
        "14px gap between messages"
    );
}

#[gpui::test]
async fn session_view_measurements_scale_with_rem(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.client.record_session_event(SessionEventEnvelope {
        session_id: fixture.session_id.clone(),
        seq: 1,
        timestamp_ms: 0,
        event: SessionEventKind::PromptSubmitted {
            text: "First message".into(),
            prompt_id: None,
        },
    });
    fixture.open_session();
    fixture
        .view
        .simulate_resize(gpui::size(px(1920.0), px(1080.0)));
    fixture.view.update(|window, _| {
        window.set_rem_size(px(24.0));
        crate::ui::full_redraw(window);
    });
    fixture.view.run_until_parked_with_frame();
    let user = fixture.wait("session-user-1");
    let column = fixture.wait("session-column");
    assert_eq!(column.size.width, px(990.0));
    assert_eq!(column.right() - user.right(), px(30.0));
}

#[gpui::test]
async fn messages_and_composer_share_edges_at_supported_widths(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.client.record_session_event(SessionEventEnvelope {
        session_id: fixture.session_id.clone(),
        seq: 1,
        timestamp_ms: 0,
        event: SessionEventKind::PromptSubmitted {
            text: "First message".into(),
            prompt_id: None,
        },
    });
    fixture.client.record_session_event(SessionEventEnvelope {
        session_id: fixture.session_id.clone(),
        seq: 2,
        timestamp_ms: 0,
        event: SessionEventKind::AgentMessageChunk {
            text: "Reply".into(),
        },
    });
    fixture.open_session();
    fixture.wait("session-agent-2");
    for (width, height) in [(1024.0, 700.0), (1280.0, 800.0), (1920.0, 1080.0)] {
        fixture
            .view
            .simulate_resize(gpui::size(px(width), px(height)));
        fixture.view.run_until_parked_with_frame();
        let reply = fixture.wait("session-agent-2");
        let composer = fixture.wait("session-composer-box");
        assert_eq!(
            composer.left(),
            reply.left(),
            "left edges differ at {width}x{height}"
        );
        assert_eq!(
            composer.right(),
            reply.right(),
            "right edges differ at {width}x{height}"
        );
    }
}

#[gpui::test]
async fn composer_model_shows_harness_icon_and_mode_shows_ask_first(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    let mode = zaino_protocol::SessionSelection {
        current_id: "default".into(),
        current_name: Some("Ask first".into()),
        available: vec![
            zaino_protocol::SessionSelectionOption {
                id: "default".into(),
                name: "Ask first".into(),
                description: None,
            },
            zaino_protocol::SessionSelectionOption {
                id: "plan".into(),
                name: "Plan".into(),
                description: None,
            },
        ],
    };
    set_live_selections(
        &fixture,
        live_selection("balanced", &[("fast", "Fast"), ("balanced", "Balanced")]),
        mode,
    );
    fixture.wait("session-current-Mode-default");
    fixture.wait("session-current-label-Ask first");
    assert!(fixture.wait("session-model-icon").size.width > px(0.0));
    assert!(fixture.wait("session-role-icon").size.width > px(0.0));
    fixture.click("session-select-Mode");
    fixture.click("session-option-Mode-plan");
    fixture.wait("session-current-Mode-plan");
    fixture.click("session-select-Mode");
    fixture.click("session-option-Mode-default");
    fixture.wait("session-current-Mode-default");
    let current = fixture
        .client
        .session_get(SessionGetParams {
            session_id: fixture.session_id,
        })
        .await
        .unwrap()
        .session;
    assert_eq!(current.mode.unwrap().current_id, "default");
}

#[gpui::test]
async fn composer_role_button_shows_the_role_icon_and_a_capitalized_name(app: &mut TestAppContext) {
    let runtime = Arc::new(Builder::new_current_thread().enable_all().build().unwrap());
    let client = Arc::new(MockDaemonClient::new());
    let workspace = client
        .workspace_add(WorkspaceAddParams {
            path: "/work/project".into(),
            confirmed_common_dir: None,
        })
        .await
        .unwrap()
        .workspace;
    let session = client
        .session_create(SessionCreateParams {
            workspace_id: workspace.id,
            title: Some("Review changes".into()),
            harness: HarnessKind::DEFAULT.as_str().into(),
            role: Some("implementer".into()),
            model: None,
        })
        .await
        .unwrap()
        .session;
    let init = client.initialize().await.unwrap();
    let (root_shell, mut view) = app.add_window_view(|_, cx| {
        let fonts = FontFamilies {
            ui: ".SystemUIFont".into(),
            mono: ".SystemUIFont".into(),
        };
        ZainoShell::new_with_client(runtime.clone(), fonts, client.clone(), init, cx)
    });
    let view = &mut view;
    let mut fixture = Fixture {
        runtime,
        client,
        root_shell,
        view: view.clone(),
        session_id: session.id,
    };
    fixture.open_session();
    let role = fixture.wait("session-role");
    assert_eq!(role.size.height, px(28.0));
    assert!(fixture.wait("session-role-icon").size.width > px(0.0));
    fixture.wait("session-role-label-Implementer");
}

#[gpui::test]
async fn timeline_motion_rises_live_messages_and_honors_reduce_motion(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.activate();
    fixture.client.record_session_event(SessionEventEnvelope {
        session_id: fixture.session_id.clone(),
        seq: 1,
        timestamp_ms: 0,
        event: SessionEventKind::PromptSubmitted {
            text: "Replayed".into(),
            prompt_id: None,
        },
    });
    fixture.open_session();
    let replayed = fixture.wait("session-user-1");
    fixture.advance(30);
    assert_eq!(
        fixture.wait("session-user-1").origin,
        replayed.origin,
        "first load and replay do not animate"
    );
    fixture.advance(300);
    assert!(
        !fixture.requests_frames(),
        "the settled view requests no frames"
    );

    fixture.emit(
        2,
        SessionEventKind::PromptSubmitted {
            text: "Live message".into(),
            prompt_id: None,
        },
    );
    fixture.wait("session-user-2");
    assert!(
        fixture.requests_frames(),
        "a live message requests animation frames"
    );
    fixture.advance(90);
    assert!(
        fixture.requests_frames(),
        "the rise is still running halfway through 180ms"
    );
    fixture.advance(120);
    assert!(
        !fixture.requests_frames(),
        "the message animation stops when it finishes"
    );

    fixture.view.update(|_, cx| cx.set_reduce_motion(true));
    fixture.view.run_until_parked_with_frame();
    fixture.advance(100);
    fixture.emit(
        3,
        SessionEventKind::PromptSubmitted {
            text: "Reduced message".into(),
            prompt_id: None,
        },
    );
    fixture.wait("session-user-3");
    assert!(
        !fixture.requests_frames(),
        "Reduce motion jumps the message to its end without frames"
    );

    fixture.emit(
        4,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call", "toolCallId": "tool-r",
                "title": "rg thing", "kind": "execute", "status": "completed",
                "content": [
                    {"type": "content", "content": {"type": "text", "text": "line one\nline two"}},
                ],
            }),
        },
    );
    fixture.wait("session-tool-4");
    fixture.click("session-tool-4");
    fixture.wait("session-tool-output-4");
    assert!(!fixture.requests_frames());

    fixture.emit(
        5,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "plan_update",
                "plan": {"type": "items", "planId": "plan", "entries": [
                    {"content": "Plan step", "status": "in_progress"}
                ]},
            }),
        },
    );
    fixture.emit(
        6,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "plan_update",
                "plan": {"type": "items", "planId": "plan", "entries": [
                    {"content": "Plan step", "status": "completed"}
                ]},
            }),
        },
    );
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.drawn_bounds("session-plan-5").is_none());
    assert!(!fixture.requests_frames());

    for (seq, id, title) in [(7, "sub-1", "Trace callers"), (8, "sub-2", "Check retries")] {
        fixture.emit(
            seq,
            SessionEventKind::AgentUpdate {
                update: serde_json::json!({
                    "sessionUpdate": "tool_call", "toolCallId": id, "title": title,
                    "kind": "other", "_meta": {"subagent": true}, "status": "in_progress",
                }),
            },
        );
    }
    fixture.wait("session-work-group-7");
    fixture.click("session-work-group-7");
    fixture.wait("session-tool-7-1");
    fixture.wait("session-tool-7-2");
    assert!(!fixture.requests_frames());

    fixture.permission(9);
    fixture.wait("session-allow-9");
    fixture.advance(500);
    fixture.click("session-allow-9");
    fixture.wait("session-permission-answered-9");
    assert!(fixture.view.drawn_bounds("session-allow-9").is_none());
    assert!(!fixture.requests_frames());
}

#[gpui::test]
async fn colliding_group_item_and_single_row_have_different_ids(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    fixture.tool_started(1, "c1", "ls");
    fixture.tool_started(2, "c2", "pwd");
    fixture.wait("session-work-group-1");
    for chunk_start in (3..=1000).step_by(8) {
        for seq in chunk_start..=(chunk_start + 7).min(1000) {
            fixture.emit(
                seq,
                SessionEventKind::ModelModeChanged {
                    model: None,
                    mode: None,
                },
            );
        }
        fixture.view.run_until_parked_with_frame();
        fixture
            .runtime
            .block_on(async { tokio::time::sleep(Duration::from_millis(1)).await });
    }
    fixture.emit(
        1001,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "edit-1",
                "kind": "edit",
                "title": "Edit lib.rs",
                "status": "completed",
            }),
        },
    );
    fixture.wait("session-tool-1001");
    fixture.click("session-work-group-1");
    let group_item = fixture.wait("session-tool-1-1");
    let single_row = fixture.wait("session-tool-1001");
    assert_ne!(group_item, single_row);
    fixture.wait("session-tool-1-2");
}

#[gpui::test]
async fn scrolling_a_long_session_does_not_animate_messages(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.activate();
    for seq in 1..=60 {
        fixture.client.record_session_event(SessionEventEnvelope {
            session_id: fixture.session_id.clone(),
            seq,
            timestamp_ms: 0,
            event: SessionEventKind::PromptSubmitted {
                text: format!("Message {seq}"),
                prompt_id: None,
            },
        });
    }
    fixture.open_session();
    fixture.wait("session-user-60");
    fixture.advance(300);
    let viewport = fixture.wait("session-timeline");
    fixture.view.simulate_event(gpui::ScrollEvent {
        position: viewport.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(240.0))),
        ..Default::default()
    });
    fixture.view.run_until_parked_with_frame();
    let scrolled = fixture.wait("session-user-50");
    let origin = scrolled.origin;
    fixture.advance(30);
    assert_eq!(fixture.wait("session-user-50").origin, origin);
    assert!(!fixture.requests_frames());
}

#[gpui::test]
async fn tool_output_and_permission_buttons_animate_height(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.activate();
    fixture.open_session();
    fixture.advance(300);
    fixture.emit(
        1,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call", "toolCallId": "tool-1",
                "title": "rg thing", "kind": "execute", "status": "completed",
                "content": [
                    {"type": "content", "content": {"type": "text", "text": "line one\nline two"}},
                ],
            }),
        },
    );
    fixture.wait("session-tool-1");
    fixture.click("session-tool-1");
    fixture.advance(30);
    let mid = fixture.wait("session-tool-output-1");
    fixture.advance(250);
    let open = fixture.wait("session-tool-output-1");
    assert!(
        mid.size.height > px(0.0) && mid.size.height < open.size.height,
        "tool output height is mid-transition: {mid:?} -> {open:?}"
    );
    assert!(!fixture.requests_frames());
    fixture.click("session-tool-1");
    fixture.advance(30);
    let closing = fixture.wait("session-tool-output-1");
    assert!(
        closing.size.height > px(0.0) && closing.size.height < open.size.height,
        "tool output closes smoothly: {closing:?} -> {open:?}"
    );
    fixture.advance(250);
    assert!(fixture.view.drawn_bounds("session-tool-output-1").is_none());
    assert!(!fixture.requests_frames());

    fixture.permission(2);
    let actions = fixture.wait("session-permission-card-2");
    assert!(actions.size.height > px(42.0));
    fixture.advance(500);
    fixture.click("session-allow-2");
    fixture.wait("session-permission-answered-2");
    assert!(
        fixture
            .view
            .drawn_bounds("session-permission-card-2")
            .is_none()
    );
    assert!(fixture.view.drawn_bounds("session-allow-2").is_none());
    // Stop the Running pulse ring so we can assert no stray permission animation frames remain.
    fixture.view.update(|window, cx| {
        cx.set_reduce_motion(true);
        crate::ui::full_redraw(window);
    });
    fixture.view.run_until_parked_with_frame();
    assert!(!fixture.requests_frames());
}

#[gpui::test]
async fn plan_updates_add_no_row_and_subagent_deck_animates(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.activate();
    fixture.open_session();
    fixture.advance(300);
    fixture.emit(
        1,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "plan_update",
                "plan": {"type": "items", "planId": "plan", "entries": [
                    {"content": "Inspect", "status": "completed"},
                    {"content": "Fix", "status": "in_progress"},
                    {"content": "Verify", "status": "pending"}
                ]},
            }),
        },
    );
    fixture.emit(
        2,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "plan_update",
                "plan": {"type": "items", "planId": "plan", "entries": [
                    {"content": "Inspect", "status": "completed"},
                    {"content": "Fix", "status": "completed"},
                    {"content": "Verify", "status": "in_progress"}
                ]},
            }),
        },
    );
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.drawn_bounds("session-plan-1").is_none());
    assert!(fixture.view.drawn_bounds("session-plan-2").is_none());
    assert!(!fixture.requests_frames());

    for (seq, id, title) in [
        (3, "sub-1", "Trace callers"),
        (4, "sub-2", "Check retries"),
        (5, "sub-3", "Review mutex"),
    ] {
        fixture.emit(
            seq,
            SessionEventKind::AgentUpdate {
                update: serde_json::json!({
                    "sessionUpdate": "tool_call", "toolCallId": id, "title": title,
                    "kind": "other", "_meta": {"subagent": true}, "status": "in_progress",
                }),
            },
        );
    }
    fixture.wait("session-work-group-3");
    fixture.click("session-work-group-3");
    fixture.advance(220);
    fixture.wait("session-tool-3-1");
    fixture.wait("session-tool-3-2");
    fixture.wait("session-tool-3-3");
    assert!(!fixture.requests_frames());
}

#[gpui::test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
async fn composer_keeps_the_draft_but_hides_paths_offline(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture
        .client
        .set_workspace_paths(vec!["src/lib.rs".into()]);
    fixture.open_session();
    fixture.click("session-composer");
    let empty_height = fixture.wait("session-composer").size.height;
    fixture.view.simulate_input("first");
    fixture.view.simulate_keystrokes("shift-enter shift-enter");
    fixture.view.simulate_input("read @lib");
    fixture.wait("completion-src/lib.rs");
    // Offline, the next frame moves focus to Retry. Pointer input hides the focus ring,
    // so that both heights show only the draft.
    fixture
        .view
        .simulate_mouse_move(gpui::Point::default(), None, Modifiers::default());
    let draft_height = fixture.wait("session-composer").size.height;
    assert!(draft_height > empty_height);
    fixture
        .client
        .emit_notification(crate::daemon_client::DaemonNotification::ConnectionClosed {
            reason: "offline".into(),
        });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        fixture.view.run_until_parked_with_frame();
        if fixture.view.drawn_bounds("completion-src/lib.rs").is_none() {
            break;
        }
        assert!(Instant::now() < deadline, "paths still visible");
        fixture
            .runtime
            .block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
    }
    assert_eq!(fixture.wait("session-composer").size.height, draft_height);
}

#[gpui::test]
async fn composer_accepts_a_workspace_path(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture
        .client
        .set_workspace_paths(vec!["src/lib.rs".into()]);
    fixture.open_session();
    fixture.click("session-composer");
    fixture.view.simulate_input("read @lib");
    fixture.wait("completion-src/lib.rs");
    fixture.click("completion-src/lib.rs");
    fixture.click("session-send");
    fixture.wait("session-user-1");
    let history = fixture
        .client
        .session_subscribe(zaino_protocol::SessionSubscribeParams {
            session_id: fixture.session_id.clone(),
            after_seq: None,
        })
        .await
        .unwrap();
    assert!(matches!(
        &history.events[0].event,
        SessionEventKind::PromptSubmitted { text, .. } if text == "read src/lib.rs"
    ));
}

#[gpui::test]
async fn composer_keeps_draft_and_reports_a_too_large_message(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.click("session-composer");
    fixture.view.simulate_input("keep this draft");
    let release = fixture.client.hold_session_prompt();
    fixture.click("session-send");
    release
        .send(Err(
            crate::daemon_client::DaemonClientError::RequestTooLarge {
                method: zaino_protocol::METHOD_SESSION_PROMPT.to_owned(),
                size: zaino_protocol::MAX_FRAME_SIZE_BYTES + 64,
                limit: zaino_protocol::MAX_FRAME_SIZE_BYTES,
            },
        ))
        .unwrap();
    fixture.wait_until("too large toast", |f| {
        f.root_shell.read_with(&f.view, |shell, cx| {
            shell
                .toast_view
                .read(cx)
                .text()
                .is_some_and(|text| text.contains("message is too large"))
        })
    });
    fixture.click("session-send");
    fixture.wait("session-user-1");
    let history = fixture
        .client
        .session_subscribe(zaino_protocol::SessionSubscribeParams {
            session_id: fixture.session_id.clone(),
            after_seq: None,
        })
        .await
        .unwrap();
    assert!(matches!(
        &history.events[0].event,
        SessionEventKind::PromptSubmitted { text, prompt_id }
            if text == "keep this draft" && prompt_id.is_some()
    ));
}

#[gpui::test]
async fn composer_reports_unknown_delivery_on_timeout_and_clears_draft_on_late_event(
    app: &mut TestAppContext,
) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.click("session-composer");
    fixture.view.simulate_input("maybe running");
    let release = fixture.client.hold_session_prompt();
    fixture.click("session-send");
    release
        .send(Err(crate::daemon_client::DaemonClientError::Timeout {
            operation: zaino_protocol::METHOD_SESSION_PROMPT.to_owned(),
        }))
        .unwrap();
    fixture.wait_until("unknown delivery toast", |f| {
        f.root_shell.read_with(&f.view, |shell, cx| {
            shell
                .toast_view
                .read(cx)
                .text()
                .is_some_and(|text| text.contains("already be running"))
        })
    });
    // Draft stays after timeout.
    fixture.root_shell.read_with(&fixture.view, |shell, _| {
        assert_eq!(
            shell
                .workspace_shell
                .sessions
                .draft_text(&fixture.session_id),
            Some("maybe running")
        );
    });
    // Later prompt_submitted event clears the unchanged draft.
    fixture.emit(
        1,
        SessionEventKind::PromptSubmitted {
            text: "maybe running".into(),
            prompt_id: None,
        },
    );
    fixture.wait_until("draft cleared on late event", |f| {
        f.root_shell.read_with(&f.view, |shell, _| {
            shell.workspace_shell.sessions.draft_text(&f.session_id) == Some("")
        })
    });
}

#[gpui::test]
async fn composer_replaces_harness_commands_on_update_and_clears_on_session_change(
    app: &mut TestAppContext,
) {
    let executor = app.executor();
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.emit(
        1,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "available_commands_update",
                "availableCommands": [
                    { "name": "compact", "description": "Compact context" },
                    { "name": "review", "description": "Review diff" }
                ]
            }),
        },
    );
    fixture.click("session-composer");
    fixture.view.simulate_input("/");
    fixture.wait("completion-/compact");
    fixture.wait("completion-/review");

    fixture.emit(
        2,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "available_commands_update",
                "availableCommands": [
                    { "name": "plan", "description": "Plan work" }
                ]
            }),
        },
    );
    fixture.view.simulate_keystrokes("backspace");
    fixture.view.simulate_input("/");
    fixture.wait("completion-/plan");
    assert!(fixture.view.drawn_bounds("completion-/compact").is_none());
    assert!(fixture.view.drawn_bounds("completion-/review").is_none());

    let second = fixture
        .client
        .session_create(zaino_protocol::SessionCreateParams {
            workspace_id: "ws-1".into(),
            harness: PRIMARY.as_str().into(),
            model: None,
            role: None,
            title: Some("Second".into()),
        })
        .await
        .unwrap()
        .session;
    executor.advance_clock(Duration::from_secs(3));
    fixture.wait(format!("session-{}", second.id).leak());
    fixture.click(format!("session-{}", second.id).leak());
    fixture.click("session-composer");
    fixture.view.simulate_input("/");
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.drawn_bounds("completion-/clear").is_none());
    assert!(fixture.view.drawn_bounds("completion-/plan").is_none());
}

#[gpui::test]
async fn composer_completion_menu_is_keyboard_driven(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.emit(
        1,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "available_commands_update",
                "availableCommands": [
                    { "name": "clear", "description": "Harness clear" },
                    { "name": "plan", "description": "Plan work" },
                    { "name": "review", "description": "Review diff" }
                ]
            }),
        },
    );
    fixture.click("session-composer");
    fixture.view.simulate_input("/");
    fixture.wait("completion-/clear");
    fixture.wait("completion-/plan");
    fixture.wait("completion-/review");
    fixture.view.simulate_keystrokes("down");
    fixture.view.simulate_keystrokes("tab");
    fixture.view.run_until_parked_with_frame();
    assert_eq!(
        fixture.root_shell.read_with(&fixture.view, |shell, _| {
            shell
                .workspace_shell
                .sessions
                .draft_text(&fixture.session_id)
                .unwrap_or_default()
                .to_owned()
        }),
        "/plan"
    );
    assert!(fixture.view.drawn_bounds("completion-/plan").is_none());
    assert_eq!(fixture.client.session_prompt_calls(), Vec::new());

    fixture
        .view
        .simulate_keystrokes("backspace backspace backspace backspace backspace");
    fixture.view.run_until_parked_with_frame();
    fixture.view.simulate_input("/");
    fixture.wait("completion-/clear");
    fixture.wait("completion-/plan");
    fixture.wait("completion-/review");
    fixture.view.simulate_keystrokes("up");
    fixture.view.simulate_keystrokes("enter");
    fixture.view.run_until_parked_with_frame();
    assert_eq!(
        fixture.root_shell.read_with(&fixture.view, |shell, _| {
            shell
                .workspace_shell
                .sessions
                .draft_text(&fixture.session_id)
                .unwrap_or_default()
                .to_owned()
        }),
        "/review"
    );
    assert!(fixture.view.drawn_bounds("completion-/review").is_none());
    assert_eq!(fixture.client.session_prompt_calls(), Vec::new());

    fixture.view.simulate_keystrokes(
        "backspace backspace backspace backspace backspace backspace backspace",
    );
    fixture.view.run_until_parked_with_frame();
    fixture.view.simulate_input("/");
    fixture.wait("completion-/clear");
    fixture.view.simulate_keystrokes("escape");
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.drawn_bounds("completion-/clear").is_none());
    assert_eq!(
        fixture.root_shell.read_with(&fixture.view, |shell, _| {
            shell
                .workspace_shell
                .sessions
                .draft_text(&fixture.session_id)
                .unwrap_or_default()
                .to_owned()
        }),
        "/"
    );
    assert_eq!(fixture.client.session_prompt_calls(), Vec::new());
}

#[gpui::test]
async fn composer_shows_failed_completion_reason(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    let detail = "completion index unavailable";
    fixture.client.set_complete_paths_error(Some(detail.into()));
    fixture.open_session();
    fixture.click("session-composer");
    fixture.view.simulate_input("read @lib");
    let error = crate::daemon_client::DaemonClientError::Transport {
        detail: detail.into(),
    }
    .to_string();
    let selector: &'static str = format!("completion-error-{error}").leak();
    fixture.wait(selector);
    fixture.view.simulate_keystrokes("escape");
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.drawn_bounds(selector).is_none());
    assert_eq!(
        fixture.root_shell.read_with(&fixture.view, |shell, _| {
            shell
                .workspace_shell
                .sessions
                .draft_text(&fixture.session_id)
                .unwrap_or_default()
                .to_owned()
        }),
        "read @lib"
    );
}

#[gpui::test]
async fn composer_remeasures_height_after_completion_error_clears(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    let detail = "completion index unavailable";
    fixture.client.set_complete_paths_error(Some(detail.into()));
    fixture.open_session();
    fixture.click("session-composer");
    let read_height = |fixture: &Fixture| {
        fixture.root_shell.read_with(&fixture.view, |shell, _| {
            shell.workspace_shell.sessions.composer_height.get()
        })
    };
    fixture.wait_until("initial composer height", |fixture| {
        read_height(fixture).is_some()
    });
    let initial_height = read_height(&fixture).expect("initial composer height");
    fixture.view.simulate_input("read @lib");
    let error = crate::daemon_client::DaemonClientError::Transport {
        detail: detail.into(),
    }
    .to_string();
    let selector: &'static str = format!("completion-error-{error}").leak();
    fixture.wait(selector);
    fixture.wait_until("taller composer with completion error", |fixture| {
        read_height(fixture).is_some_and(|height| height > initial_height)
    });
    let error_height = read_height(&fixture).expect("composer height with error");
    fixture.view.simulate_keystrokes("home");
    fixture.view.simulate_input("x");
    assert!(fixture.view.drawn_bounds(selector).is_none());
    fixture.wait_until("remeasured composer height", |fixture| {
        read_height(fixture).is_some_and(|height| height < error_height)
    });
}

#[gpui::test]
async fn composer_dismisses_completions_without_losing_input(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.emit(
        1,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "available_commands_update",
                "availableCommands": [{"name": "clear", "description": "Harness clear"}]
            }),
        },
    );
    fixture.click("session-composer");
    fixture.view.simulate_input("/");
    fixture.wait("completion-/clear");
    fixture.view.simulate_keystrokes("escape");
    assert!(fixture.view.drawn_bounds("completion-/clear").is_none());
    fixture.view.simulate_input("c");
    fixture.wait("completion-/clear");
    fixture
        .view
        .simulate_click(gpui::point(px(4.), px(4.)), gpui::Modifiers::default());
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.drawn_bounds("completion-/clear").is_none());
    fixture.view.simulate_input("l");
    fixture.wait("completion-/clear");
}

#[gpui::test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
async fn composer_lists_only_harness_commands_and_shows_source_labels(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.emit(
        1,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "available_commands_update",
                "availableCommands": [
                    { "name": "clear", "description": "Harness clear" },
                    { "name": "compact", "description": "Compact context" }
                ]
            }),
        },
    );
    fixture.click("session-composer");
    fixture.view.simulate_input("/cl");
    fixture.wait("completion-/clear");
    fixture.wait(format!("completion-source-/clear-{}", PRIMARY.display_name()).leak());
    assert!(
        fixture
            .view
            .drawn_bounds("completion-/zaino:clear")
            .is_none()
    );
    assert!(fixture.view.drawn_bounds("completion-/compact").is_none());
    assert!(fixture.view.drawn_bounds("completion-/help").is_none());

    fixture.click("completion-/clear");
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.drawn_bounds("completion-/clear").is_none());
    fixture.click("session-send");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        fixture.view.run_until_parked_with_frame();
        let history = fixture
            .client
            .session_subscribe(zaino_protocol::SessionSubscribeParams {
                session_id: fixture.session_id.clone(),
                after_seq: None,
            })
            .await
            .unwrap();
        if let Some(first) = history.events.first() {
            assert!(matches!(
                &first.event,
                SessionEventKind::PromptSubmitted { text, prompt_id }
                    if text == "/clear" && prompt_id.is_some()
            ));
            break;
        }
        assert!(Instant::now() < deadline, "prompt was not submitted");
        fixture
            .runtime
            .block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
    }
}

#[gpui::test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
async fn composer_closes_the_completion_menu_when_disconnected(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.emit(
        1,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "available_commands_update",
                "availableCommands": [
                    { "name": "compact", "description": "Compact context" },
                    { "name": "clear", "description": "Harness clear" }
                ]
            }),
        },
    );
    fixture.click("session-composer");
    fixture.view.simulate_input("/");
    fixture.wait("completion-/compact");
    fixture.wait("completion-/clear");
    assert!(fixture.view.drawn_bounds("completion-/help").is_none());

    fixture
        .client
        .emit_notification(crate::daemon_client::DaemonNotification::ConnectionClosed {
            reason: "offline".into(),
        });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        fixture.view.run_until_parked_with_frame();
        if fixture.view.drawn_bounds("completion-/compact").is_none()
            && fixture.view.drawn_bounds("session-send").is_none()
            && fixture
                .view
                .drawn_bounds("session-composer-disabled")
                .is_some()
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "still connected or showing completions"
        );
        fixture
            .runtime
            .block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
    }

    fixture.click("session-composer");
    fixture.view.simulate_keystrokes("backspace");
    fixture.view.simulate_input("/");
    fixture.view.run_until_parked_with_frame();
    for selector in ["completion-/clear", "completion-/compact"] {
        assert!(
            fixture.view.drawn_bounds(selector).is_none(),
            "{selector} is visible offline"
        );
    }
    fixture.root_shell.read_with(&fixture.view, |shell, _| {
        assert_eq!(
            shell
                .workspace_shell
                .sessions
                .draft_text(&fixture.session_id),
            Some("/")
        );
    });
}

#[gpui::test]
async fn session_view_and_permission_card_show_notice_when_policy_rules_unenforced(
    app: &mut TestAppContext,
) {
    let runtime = Arc::new(Builder::new_current_thread().enable_all().build().unwrap());
    let (client, session_id) = seeded_session().await.unwrap();
    client.set_session_policy_rules_unenforced(&session_id, true);
    let init = client.initialize().await.unwrap();
    let (root_shell, mut view) = app.add_window_view(|_, cx| {
        let fonts = FontFamilies {
            ui: ".SystemUIFont".into(),
            mono: ".SystemUIFont".into(),
        };
        ZainoShell::new_with_client(runtime.clone(), fonts, client.clone(), init, cx)
    });
    let view = &mut view;
    let mut fixture = Fixture {
        runtime,
        client,
        root_shell,
        view: view.clone(),
        session_id,
    };
    fixture.open_session();
    fixture.wait("session-policy-rules-notice");
    fixture.permission(1);
    fixture.wait("session-permission-policy-notice-1");
}

#[gpui::test]
async fn session_view_and_permission_card_hide_notice_when_policy_rules_enforced(
    app: &mut TestAppContext,
) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.permission(1);
    fixture.wait("session-allow-1");
    assert!(
        fixture
            .view
            .drawn_bounds("session-policy-rules-notice")
            .is_none()
    );
    assert!(
        fixture
            .view
            .drawn_bounds("session-permission-policy-notice-1")
            .is_none()
    );
}

#[gpui::test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
async fn composer_shows_degraded_completion_notice_and_clears_offline(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture
        .client
        .set_workspace_paths(vec!["src/lib.rs".into()]);
    fixture.open_session();
    fixture.click("session-composer");
    fixture.view.simulate_input("read @lib");
    fixture.wait("completion-src/lib.rs");
    assert!(
        fixture
            .view
            .drawn_bounds("completion-degraded-notice")
            .is_none()
    );

    let workspace_id = fixture
        .client
        .session_get(zaino_protocol::SessionGetParams {
            session_id: fixture.session_id.clone(),
        })
        .await
        .unwrap()
        .session
        .workspace_id;
    fixture.client.emit_notification(
        crate::daemon_client::DaemonNotification::CompletePathsDegraded(
            zaino_protocol::CompletePathsDegradedNotification { workspace_id },
        ),
    );
    fixture.wait("completion-degraded-notice");

    fixture
        .client
        .emit_notification(crate::daemon_client::DaemonNotification::ConnectionClosed {
            reason: "offline".into(),
        });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        fixture.view.run_until_parked_with_frame();
        if fixture
            .view
            .drawn_bounds("completion-degraded-notice")
            .is_none()
        {
            break;
        }
        assert!(Instant::now() < deadline, "degraded notice still visible");
        fixture
            .runtime
            .block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
    }
}

#[gpui::test]
async fn timeline_has_no_plan_row_for_live_events_and_history(app: &mut TestAppContext) {
    let plan_update = SessionEventKind::AgentUpdate {
        update: serde_json::json!({
            "sessionUpdate": "plan_update",
            "plan": {"type": "items", "planId": "plan", "entries": [
                {"content": "Review changes", "status": "in_progress"}
            ]},
        }),
    };

    let mut live = Fixture::new(app).await.unwrap();
    live.open_session();
    live.emit(
        1,
        SessionEventKind::PromptSubmitted {
            text: "Check the plan".into(),
            prompt_id: None,
        },
    );
    live.emit(2, plan_update.clone());
    live.emit(
        3,
        SessionEventKind::AgentMessageChunk {
            text: "Done".into(),
        },
    );
    live.wait("session-agent-3");
    assert!(live.view.drawn_bounds("session-plan-2").is_none());
    assert!(live.view.drawn_bounds("session-plan-1").is_none());

    let mut history = Fixture::new(app).await.unwrap();
    for (seq, event) in [
        (
            1,
            SessionEventKind::PromptSubmitted {
                text: "Check history".into(),
                prompt_id: None,
            },
        ),
        (2, plan_update),
        (
            3,
            SessionEventKind::AgentMessageChunk {
                text: "Replayed".into(),
            },
        ),
    ] {
        history.client.record_session_event(SessionEventEnvelope {
            session_id: history.session_id.clone(),
            seq,
            timestamp_ms: 0,
            event,
        });
    }
    history.open_session();
    history.wait("session-user-1");
    history.wait("session-agent-3");
    assert!(history.view.drawn_bounds("session-plan-2").is_none());
}

#[gpui::test]
async fn ticket_popover_shows_the_plan_and_updates_while_open(app: &mut TestAppContext) {
    use zaino_protocol::StepStatus;

    let mut fixture = Fixture::new(app).await.unwrap();
    let now = crate::model::progress::now_epoch_ms();
    let first = progress_step(
        2,
        &[
            ("Read spec", StepStatus::Done),
            ("Add a GPUI test", StepStatus::Current),
            ("Run checks", StepStatus::Rest),
            ("Commit", StepStatus::Rest),
        ],
    );
    fixture.set_progress(
        1,
        ticket_progress(
            42,
            Some(mock_ticket("Add a GPUI test", TicketState::Open)),
            None,
            false,
            Some(now),
            first.step,
        ),
    );
    fixture.open_session();
    fixture.wait("session-progress-pill");
    fixture.click("session-progress-pill");
    fixture.wait("ticket-details");
    fixture.wait("ticket-details-plan");
    fixture.wait("ticket-details-plan-position-2-4");
    fixture.wait("ticket-details-plan-bar");
    for segment in [
        "ticket-details-plan-segment-0-done",
        "ticket-details-plan-segment-1-current",
        "ticket-details-plan-segment-2-rest",
        "ticket-details-plan-segment-3-rest",
    ] {
        fixture.wait(segment);
    }
    for step in [
        "ticket-details-plan-step-0-done-Read spec",
        "ticket-details-plan-step-1-current-Add a GPUI test",
        "ticket-details-plan-step-2-rest-Run checks",
        "ticket-details-plan-step-3-rest-Commit",
    ] {
        fixture.wait(step);
    }

    let second = progress_step(
        3,
        &[
            ("Read spec", StepStatus::Done),
            ("Add a GPUI test", StepStatus::Done),
            ("Ship it", StepStatus::Current),
            ("Commit", StepStatus::Rest),
        ],
    );
    fixture.set_progress(
        2,
        ticket_progress(
            42,
            Some(mock_ticket("Add a GPUI test", TicketState::Open)),
            None,
            false,
            Some(now),
            second.step,
        ),
    );
    fixture.wait("ticket-details-plan-position-3-4");
    fixture.wait("ticket-details-plan-segment-1-done");
    fixture.wait("ticket-details-plan-segment-2-current");
    fixture.wait("ticket-details-plan-step-2-current-Ship it");
    assert!(
        fixture
            .view
            .drawn_bounds("ticket-details-plan-step-1-current-Add a GPUI test")
            .is_none()
    );
}

#[gpui::test]
async fn composer_pill_needs_a_ticket_or_a_plan_and_a_plan_alone_opens_the_popover(
    app: &mut TestAppContext,
) {
    use zaino_protocol::StepStatus;

    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    assert!(
        fixture.view.drawn_bounds("session-progress-pill").is_none(),
        "no pill without a Ticket and without a plan"
    );
    assert!(
        fixture
            .view
            .drawn_bounds("session-progress-state-Idle")
            .is_none()
    );

    let step = progress_step(
        2,
        &[
            ("Read spec", StepStatus::Done),
            ("Build the pill", StepStatus::Current),
            ("Commit", StepStatus::Rest),
        ],
    );
    fixture.set_progress(1, step);
    fixture.wait("session-progress-pill");
    fixture.wait("session-progress-position-2-3");
    fixture.wait("session-progress-step-Build the pill");
    fixture.click("session-progress-pill");
    fixture.wait("ticket-details");
    fixture.wait("ticket-details-plan-position-2-3");
    fixture.wait("ticket-details-plan-step-1-current-Build the pill");
    assert!(
        fixture
            .view
            .drawn_bounds("ticket-details-bound-by")
            .is_none(),
        "no Ticket rows without a binding"
    );
    fixture.view.simulate_keystrokes("escape");
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.drawn_bounds("ticket-details").is_none());

    fixture.click("session-progress-pill");
    fixture.wait("ticket-details");
    fixture.view.simulate_keystrokes("enter");
    fixture.wait("ticket-pin-input");
}

#[gpui::test]
async fn long_plan_scrolls_inside_the_popover_and_it_dismisses_inside_the_window(
    app: &mut TestAppContext,
) {
    use zaino_protocol::StepStatus;

    let mut fixture = Fixture::new(app).await.unwrap();
    fixture
        .view
        .simulate_resize(gpui::size(px(1024.0), px(700.0)));
    fixture.view.run_until_parked_with_frame();
    let labels: Vec<String> = (0..30).map(|index| format!("Step {index}")).collect();
    let entries: Vec<(&str, StepStatus)> = labels
        .iter()
        .enumerate()
        .map(|(index, label)| {
            let status = match index {
                0 => StepStatus::Done,
                1 => StepStatus::Current,
                _ => StepStatus::Rest,
            };
            (label.as_str(), status)
        })
        .collect();
    let step = progress_step(2, &entries);
    fixture.set_progress(
        1,
        ticket_progress(
            42,
            Some(mock_ticket("Long plan", TicketState::Open)),
            None,
            false,
            Some(crate::model::progress::now_epoch_ms()),
            step.step,
        ),
    );
    fixture.open_session();
    fixture.wait("session-progress-pill");
    fixture.click("session-progress-pill");
    let details = fixture.wait("ticket-details");
    assert!(details.left() >= px(0.0), "{details:?}");
    assert!(details.top() >= px(0.0), "{details:?}");
    assert!(details.right() <= px(1024.0), "{details:?}");
    assert!(details.bottom() <= px(700.0), "{details:?}");
    let first_before = fixture.wait("ticket-details-plan-step-0-done-Step 0");

    let list = fixture.wait("ticket-details-plan-steps");
    let last_selector = "ticket-details-plan-step-29-rest-Step 29";
    let last_before = fixture.wait(last_selector);
    assert!(
        last_before.top() >= list.bottom(),
        "the last Step starts below the visible list: {last_before:?} not below {list:?}"
    );
    fixture.view.simulate_event(gpui::ScrollEvent {
        position: list.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(-1200.0))),
        ..Default::default()
    });
    fixture.view.run_until_parked_with_frame();
    let last_after = fixture.wait(last_selector);
    let list = fixture.wait("ticket-details-plan-steps");
    assert!(
        last_after.top() >= list.top() && last_after.bottom() <= list.bottom(),
        "the last Step scrolls into the list: {last_after:?} not in {list:?}"
    );
    assert!(
        fixture.wait("ticket-details-plan-step-0-done-Step 0").top() < first_before.top(),
        "the step list moved up"
    );
    let details = fixture.wait("ticket-details");
    assert!(
        details.bottom() <= px(700.0),
        "scrolling keeps the popover inside the window: {details:?}"
    );

    fixture.view.simulate_keystrokes("escape");
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.drawn_bounds("ticket-details").is_none());

    fixture.click("session-progress-pill");
    fixture.wait("ticket-details");
    fixture
        .view
        .simulate_click(gpui::point(px(4.0), px(4.0)), Modifiers::default());
    fixture.view.run_until_parked_with_frame();
    assert!(
        fixture.view.drawn_bounds("ticket-details").is_none(),
        "an outside click closes the popover"
    );
}

fn progress_step(
    position: usize,
    entries: &[(&str, zaino_protocol::StepStatus)],
) -> zaino_protocol::SessionProgress {
    let text = entries
        .iter()
        .find(|(_, status)| *status == zaino_protocol::StepStatus::Current)
        .map_or_else(String::new, |(text, _)| (*text).to_owned());
    zaino_protocol::SessionProgress {
        step: Some(zaino_protocol::SessionStep {
            position,
            count: entries.len(),
            text,
            entries: entries
                .iter()
                .map(|(text, status)| zaino_protocol::StepEntry {
                    text: (*text).to_owned(),
                    status: *status,
                })
                .collect(),
        }),
        ..zaino_protocol::SessionProgress::default()
    }
}

#[gpui::test]
async fn composer_pill_renders_step_from_view_model_and_updates_on_progress_changed(
    app: &mut TestAppContext,
) {
    use zaino_protocol::StepStatus;

    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    assert!(fixture.view.drawn_bounds("session-progress-pill").is_none());
    fixture.emit(
        1,
        SessionEventKind::ProgressChanged {
            progress: progress_step(
                2,
                &[
                    ("Read spec", StepStatus::Done),
                    ("Add a GPUI test", StepStatus::Current),
                    ("Run checks", StepStatus::Rest),
                    ("Commit", StepStatus::Rest),
                ],
            ),
        },
    );
    fixture.wait("session-progress-step-Add a GPUI test");
    fixture.wait("session-progress-position-2-4");
    fixture.wait("session-progress-segment-0-done");
    fixture.wait("session-progress-segment-1-current");
    fixture.wait("session-progress-segment-2-rest");
    fixture.wait("session-progress-segment-3-rest");

    fixture.emit(
        2,
        SessionEventKind::ProgressChanged {
            progress: progress_step(
                3,
                &[
                    ("Read spec", StepStatus::Done),
                    ("Add a GPUI test", StepStatus::Done),
                    ("Ship it", StepStatus::Current),
                    ("Commit", StepStatus::Rest),
                ],
            ),
        },
    );
    fixture.wait("session-progress-step-Ship it");
    fixture.wait("session-progress-position-3-4");
    assert!(
        fixture
            .view
            .drawn_bounds("session-progress-step-Add a GPUI test")
            .is_none()
    );
    assert!(
        fixture
            .view
            .drawn_bounds("session-progress-state-Idle")
            .is_none()
    );
}

#[gpui::test]
async fn composer_pill_renders_one_bar_for_long_plan(app: &mut TestAppContext) {
    use zaino_protocol::StepStatus;

    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    let entries: Vec<(String, StepStatus)> = (0..13)
        .map(|index| {
            let status = match index {
                0 => StepStatus::Done,
                1 => StepStatus::Current,
                _ => StepStatus::Rest,
            };
            (format!("Step {index}"), status)
        })
        .collect();
    let progress = zaino_protocol::SessionProgress {
        step: Some(zaino_protocol::SessionStep {
            position: 2,
            count: entries.len(),
            text: "Step 1".to_owned(),
            entries: entries
                .into_iter()
                .map(|(text, status)| zaino_protocol::StepEntry { text, status })
                .collect(),
        }),
        ..zaino_protocol::SessionProgress::default()
    };
    fixture.emit(1, SessionEventKind::ProgressChanged { progress });
    fixture.wait("session-progress-bar");
    fixture.wait("session-progress-position-2-13");
    fixture.wait("session-progress-step-Step 1");
    assert!(
        fixture
            .view
            .drawn_bounds("session-progress-segment-0-done")
            .is_none()
    );
}

#[gpui::test]
async fn composer_pill_hides_without_a_ticket_or_a_plan(app: &mut TestAppContext) {
    let executor = app.executor();
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture
        .client
        .set_session_progress(&fixture.session_id, None);
    fixture
        .client
        .set_session_state(&fixture.session_id, SessionStateKind::NeedsYou);
    executor.advance_clock(Duration::from_secs(3));
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.wait(format!("session-row-tag-{}-Allow?", fixture.session_id).leak());
    assert!(fixture.view.drawn_bounds("session-progress-pill").is_none());
    assert!(
        fixture
            .view
            .drawn_bounds("session-progress-state-Needs you")
            .is_none()
    );
    assert!(fixture.view.drawn_bounds("session-progress-bar").is_none());
    assert!(
        fixture
            .view
            .drawn_bounds("session-progress-step-Idle")
            .is_none()
    );
}

#[gpui::test]
async fn failed_tool_and_stopped_session_rows_show_failed_and_idle(app: &mut TestAppContext) {
    use zaino_protocol::StepStatus;

    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-timeline");
    fixture.view.simulate_accessibility_activation();

    fixture.emit(
        1,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "failed-tool",
                "title": "cargo test -p zaino-ui",
                "kind": "execute",
                "status": "in_progress",
                "rawInput": {"command": "cargo test -p zaino-ui"},
            }),
        },
    );
    fixture.emit(
        2,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "failed-tool",
                "status": "failed",
                "content": [
                    {"type": "content", "content": {"type": "text", "text": "test failed: exit 1"}},
                ],
            }),
        },
    );
    fixture.wait("session-tool-1");
    fixture.emit(
        3,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "no-status",
                "title": "echo ok",
            }),
        },
    );
    fixture.wait("session-tool-3");
    fixture
        .view
        .update(|window, _| crate::ui::full_redraw(window));
    fixture.view.run_until_parked_with_frame();
    let tree = fixture
        .view
        .update(|window, _| window.debug_a11y_tree_json())
        .expect("accessibility tree");
    let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
    let labels: Vec<&str> = tree["nodes"]
        .as_object()
        .unwrap()
        .values()
        .filter_map(|node| node["aria"]["label"].as_str())
        .collect();
    assert!(
        labels
            .iter()
            .any(|label| label.contains("cargo test -p zaino-ui") && label.contains("failed")),
        "{tree}"
    );
    assert!(labels.contains(&"echo ok"), "{tree}");
    assert!(
        !labels
            .iter()
            .any(|label| label.starts_with("echo ok · failed")),
        "{tree}"
    );
    fixture.click("session-tool-1");
    fixture.wait("session-tool-output-1");

    let id = fixture.session_id.clone();
    let progress = progress_step(
        3,
        &[
            ("Read spec", StepStatus::Done),
            ("Write tests", StepStatus::Done),
            ("Add a GPUI test", StepStatus::Current),
            ("Commit", StepStatus::Rest),
        ],
    );
    for (seq, event) in [
        (
            4,
            SessionEventKind::ProgressChanged {
                progress: progress.clone(),
            },
        ),
        (
            5,
            SessionEventKind::StateChanged {
                state: SessionStateKind::Running,
                reason: None,
                error: None,
            },
        ),
    ] {
        fixture.client.record_session_event(SessionEventEnvelope {
            session_id: id.clone(),
            seq,
            timestamp_ms: 0,
            event: event.clone(),
        });
        fixture.emit(seq, event);
    }
    fixture.click("session-cancel");
    fixture.wait_until("a stopped Session", |fixture| {
        fixture.root_shell.read_with(&fixture.view, |shell, _| {
            shell
                .workspace_shell
                .model
                .session(&id)
                .is_some_and(|session| session.state == SessionStateKind::Idle)
        })
    });
    assert!(
        fixture
            .view
            .drawn_bounds(format!("session-row-position-{id}-3/4").leak())
            .is_none(),
        "the sidebar row never shows the plan Step"
    );
    assert!(
        fixture
            .view
            .drawn_bounds(format!("session-row-step-{id}-Add a GPUI test").leak())
            .is_none()
    );
}

#[gpui::test]
async fn sidebar_row_stays_one_line_and_composer_pill_keeps_the_step(app: &mut TestAppContext) {
    use zaino_protocol::StepStatus;

    let mut fixture = Fixture::new(app).await.unwrap();
    let id = fixture.session_id.clone();
    let row_selector: &'static str = format!("session-{id}").leak();
    let line_selector: &'static str = format!("session-row-progress-{id}").leak();
    assert_eq!(fixture.wait(row_selector).size.height, px(28.0));
    assert!(fixture.view.drawn_bounds(line_selector).is_none());

    fixture.emit(
        1,
        SessionEventKind::ProgressChanged {
            progress: progress_step(
                3,
                &[
                    ("Read spec", StepStatus::Done),
                    ("Write tests", StepStatus::Done),
                    ("Add a GPUI test", StepStatus::Current),
                    ("Commit", StepStatus::Rest),
                ],
            ),
        },
    );
    fixture.view.run_until_parked_with_frame();
    assert_eq!(fixture.wait(row_selector).size.height, px(28.0));
    assert!(fixture.view.drawn_bounds(line_selector).is_none());
    for selector in [
        format!("session-row-step-{id}-Add a GPUI test"),
        format!("session-row-position-{id}-3/4"),
    ] {
        let selector: &'static str = selector.leak();
        assert!(
            fixture.view.drawn_bounds(selector).is_none(),
            "the sidebar must not show the plan Step: {selector}"
        );
    }

    fixture.open_session();
    fixture.wait("session-progress-pill");
    fixture.wait("session-progress-step-Add a GPUI test");
    fixture.wait("session-progress-position-3-4");
}

#[gpui::test]
async fn composer_pill_reduce_motion_skips_step_text_crossfade(app: &mut TestAppContext) {
    use zaino_protocol::StepStatus;

    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.view.update(|window, _| window.activate_window());
    fixture.view.run_until_parked_with_frame();
    fixture.open_session();
    fixture.emit(
        1,
        SessionEventKind::ProgressChanged {
            progress: progress_step(1, &[("First step", StepStatus::Current)]),
        },
    );
    fixture.wait("session-progress-step-First step");
    fixture.view.update(|_, cx| cx.set_reduce_motion(true));
    fixture.emit(
        2,
        SessionEventKind::ProgressChanged {
            progress: progress_step(
                1,
                &[
                    ("First step", StepStatus::Done),
                    ("Second step", StepStatus::Current),
                ],
            ),
        },
    );
    fixture.wait("session-progress-step-Second step");
    assert!(
        fixture
            .view
            .drawn_bounds("session-progress-previous-First step")
            .is_none()
    );
}

fn mock_binding(number: u64) -> TicketBinding {
    TicketBinding {
        repo: "octo/project".to_owned(),
        number,
        source: BindingSource::Branch,
    }
}

fn mock_ticket(title: &str, state: TicketState) -> TicketData {
    TicketData {
        title: title.to_owned(),
        state,
        spec: None,
        counts: None,
    }
}

fn assert_not_drawn(fixture: &mut Fixture, selectors: &[String]) {
    for selector in selectors {
        let leaked: &'static str = selector.clone().leak();
        assert!(
            fixture.view.drawn_bounds(leaked).is_none(),
            "{selector} must not render"
        );
    }
}

fn ticket_progress(
    number: u64,
    ticket: Option<TicketData>,
    error_reason: Option<TicketError>,
    stale: bool,
    last_updated_ms: Option<u64>,
    step: Option<SessionStep>,
) -> SessionProgress {
    SessionProgress {
        binding: Some(mock_binding(number)),
        github: TicketSnapshot {
            ticket,
            stale,
            last_updated_ms,
            error_reason,
        },
        step,
        ..SessionProgress::default()
    }
}

#[gpui::test]
async fn github_off_shows_title_and_step(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    let step = progress_step(1, &[("Build", zaino_protocol::StepStatus::Current)]);
    fixture.set_progress(1, ticket_progress(42, None, None, false, None, step.step));
    fixture.wait("session-progress-pill");
    fixture.wait("session-progress-ticket-number-42");
    fixture.root_shell.update(&mut fixture.view, |shell, cx| {
        shell.settings_page.update(
            cx,
            crate::ui::views::settings::SettingsPage::toggle_github_tickets,
        );
    });
    fixture.wait("session-progress-ticket-title-Review changes");
    fixture.wait("session-progress-step-Build");
    assert!(
        fixture
            .view
            .drawn_bounds("session-progress-ticket-number-42")
            .is_none()
    );
    assert!(
        fixture
            .view
            .drawn_bounds(format!("session-row-ticket-{}-#42", fixture.session_id).leak())
            .is_none(),
        "the sidebar also hides the Ticket number when GitHub is off"
    );
    fixture.click("session-progress-pill");
    fixture.wait("ticket-details-plan");
    assert!(
        fixture.view.drawn_bounds("ticket-details-change").is_none(),
        "the plan popover offers no Ticket action when GitHub is off"
    );
    fixture.view.simulate_keystrokes("escape");
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.drawn_bounds("ticket-details").is_none());
}

#[gpui::test]
async fn mock_scenarios_cover_ticket_step_spec_no_binding_no_plan_failure_and_404(
    app: &mut TestAppContext,
) {
    use zaino_protocol::StepStatus;

    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    let id = fixture.session_id.clone();
    let now = crate::model::progress::now_epoch_ms();

    // Ticket + Step.
    let step_progress = progress_step(
        2,
        &[
            ("Read spec", StepStatus::Done),
            ("Add a GPUI test", StepStatus::Current),
            ("Run checks", StepStatus::Rest),
            ("Commit", StepStatus::Rest),
        ],
    );
    fixture.set_progress(
        1,
        ticket_progress(
            42,
            Some(mock_ticket("Add a GPUI test", TicketState::Open)),
            None,
            false,
            Some(now),
            step_progress.step,
        ),
    );
    fixture.wait("session-progress-ticket-number-42");
    fixture.wait("session-progress-ticket-title-Add a GPUI test");
    fixture.wait("session-progress-position-2-4");
    fixture.wait("session-progress-step-Add a GPUI test");
    fixture.wait(format!("session-row-ticket-{id}-#42").leak());
    assert_not_drawn(
        &mut fixture,
        &[
            format!("session-row-position-{id}-2/4"),
            format!("session-row-step-{id}-Add a GPUI test"),
        ],
    );

    // Spec bound.
    let mut spec = mock_ticket("Session Progress", TicketState::Open);
    spec.counts = Some(SpecCounts {
        closed: 3,
        total: 7,
    });
    fixture.set_progress(
        2,
        ticket_progress(28, Some(spec), None, false, Some(now), None),
    );
    fixture.wait("session-progress-ticket-number-28");
    fixture.wait("session-progress-ticket-title-Session Progress");
    fixture.wait("session-progress-ticket-counts-3-7");
    assert!(
        fixture
            .view
            .drawn_bounds("session-progress-ticket-number-42")
            .is_none()
    );

    // No binding: Session title in the pill and sidebar; the Step stays only in the pill.
    fixture.set_progress(3, progress_step(1, &[("First step", StepStatus::Current)]));
    fixture.wait("session-progress-ticket-title-Review changes");
    fixture.wait("session-progress-step-First step");
    assert_not_drawn(
        &mut fixture,
        &[
            format!("session-row-ticket-{id}-#28"),
            format!("session-row-step-{id}-First step"),
        ],
    );

    // No plan: Session state instead of the Step.
    fixture.set_progress(
        4,
        ticket_progress(
            42,
            Some(mock_ticket("Add a GPUI test", TicketState::Open)),
            None,
            false,
            Some(now),
            None,
        ),
    );
    fixture.emit(
        5,
        SessionEventKind::StateChanged {
            state: SessionStateKind::NeedsYou,
            reason: None,
            error: None,
        },
    );
    fixture.wait("session-progress-state-Needs you");
    fixture.wait(format!("session-row-tag-{id}-Allow?").leak());
    assert_not_drawn(&mut fixture, &[format!("session-row-step-{id}-Needs you")]);
    assert!(fixture.view.drawn_bounds("session-progress-bar").is_none());

    // Refresh failed: stale dot, tooltip tooltip data and recovery step.
    let updated = now.saturating_sub(14 * 60 * 1_000);
    fixture.set_progress(
        6,
        ticket_progress(
            42,
            Some(mock_ticket("Add a GPUI test", TicketState::Open)),
            Some(TicketError::GhNotSignedIn),
            true,
            Some(updated),
            None,
        ),
    );
    fixture.wait("session-progress-ticket-stale");
    fixture.wait(format!("session-row-stale-{id}").leak());
    fixture.wait("session-progress-ticket-title-Add a GPUI test");
    fixture.click("session-progress-pill");
    fixture.wait("ticket-details");
    fixture.wait("ticket-details-header-#42 Add a GPUI test");
    fixture.wait("ticket-details-recovery-Sign in to gh for github.com");
    fixture.wait("ticket-details-reason-gh not signed in for github.com");
    fixture.view.simulate_keystrokes("escape");
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.drawn_bounds("ticket-details").is_none());

    // Ticket 404.
    fixture.set_progress(
        7,
        ticket_progress(42, None, Some(TicketError::NotFound), false, None, None),
    );
    fixture.wait("session-progress-ticket-unavailable");
    fixture.wait(format!("session-row-ticket-{id}-#42").leak());
    fixture.click("session-progress-pill");
    fixture.wait("ticket-details");
    fixture.wait("ticket-details-header-#42 · Ticket unavailable");
    fixture.wait("ticket-details-recovery-Check the Ticket link and your access.");
    fixture.view.simulate_keystrokes("escape");
    fixture.view.run_until_parked_with_frame();

    // Setup error without a cached title: only #42.
    fixture.set_progress(
        8,
        ticket_progress(42, None, Some(TicketError::GhMissing), false, None, None),
    );
    fixture.wait("session-progress-ticket-number-42");
    fixture.wait(format!("session-row-ticket-{id}-#42").leak());
    assert!(
        fixture
            .view
            .drawn_bounds("session-progress-ticket-title-Add a GPUI test")
            .is_none()
    );
    fixture.click("session-progress-pill");
    fixture.wait("ticket-details");
    fixture.wait("ticket-details-header-#42");
    fixture.wait("ticket-details-recovery-Install gh on the Daemon host");
}

#[gpui::test]
async fn ticket_popover_rises_unless_motion_is_reduced(app: &mut TestAppContext) {
    let clock = app.executor();
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.set_progress(
        1,
        ticket_progress(
            42,
            Some(mock_ticket("Test", TicketState::Open)),
            None,
            false,
            None,
            None,
        ),
    );
    fixture.open_session();
    fixture.click("session-progress-pill");
    let start = fixture.wait("ticket-details").origin.y;
    clock.advance_clock(Duration::from_millis(130));
    fixture.view.update(|w, _| crate::ui::full_redraw(w));
    let end = fixture.wait("ticket-details").origin.y;
    assert_eq!(start - end, px(8.));
    fixture.view.simulate_keystrokes("escape");
    fixture.view.update(|_, cx| cx.set_reduce_motion(true));
    fixture.click("session-progress-pill");
    assert_eq!(fixture.wait("ticket-details").origin.y, end);
}

#[gpui::test]
async fn ticket_details_keyboard_actions(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.set_progress(
        1,
        ticket_progress(
            42,
            Some(mock_ticket("Test", TicketState::Open)),
            None,
            false,
            None,
            None,
        ),
    );
    fixture.open_session();
    fixture.wait("session-progress-pill");
    fixture.click("session-progress-pill");
    fixture.wait("ticket-details");
    fixture.view.simulate_keystrokes("enter");
    fixture.wait_until("refresh from keyboard", |f| {
        !f.client.progress_refresh_calls().is_empty()
    });
    fixture.view.simulate_keystrokes("tab");
    fixture.view.simulate_keystrokes("enter");
    fixture.view.run_until_parked_with_frame();
    assert_eq!(
        fixture.view.platform().opened_url().as_deref(),
        Some("https://github.com/octo/project/issues/42")
    );
}

#[gpui::test]
async fn ticket_details_open_from_pill_and_selected_row_and_run_actions(app: &mut TestAppContext) {
    use zaino_protocol::StepStatus;

    let mut fixture = Fixture::new(app).await.unwrap();
    let id = fixture.session_id.clone();
    let now = crate::model::progress::now_epoch_ms();
    let mut ticket = mock_ticket("Add a GPUI test", TicketState::Open);
    ticket.spec = Some(ParentSpec {
        number: 28,
        title: "Session Progress".to_owned(),
        counts: SpecCounts {
            closed: 3,
            total: 7,
        },
    });
    let step = progress_step(
        3,
        &[
            ("Read spec", StepStatus::Done),
            ("Write tests", StepStatus::Done),
            ("Add a GPUI test", StepStatus::Current),
            ("Commit", StepStatus::Rest),
        ],
    );
    fixture.set_progress(
        1,
        ticket_progress(
            42,
            Some(ticket),
            None,
            false,
            Some(now.saturating_sub(14 * 60 * 1_000)),
            step.step,
        ),
    );
    fixture.open_session();
    fixture.wait("session-progress-pill");

    fixture.click("session-progress-pill");
    fixture.wait("ticket-details");
    fixture.wait("ticket-details-header-#42 Add a GPUI test");
    fixture.wait("ticket-details-spec-#28 Session Progress · 3/7 done");
    fixture.wait("ticket-details-state-open");
    fixture.wait("ticket-details-bound-by-branch");
    fixture.wait("ticket-details-plan-position-3-4");
    fixture.wait("ticket-details-plan-step-2-current-Add a GPUI test");
    fixture.wait("ticket-details-last-updated-14 min ago");
    fixture
        .view
        .background_executor()
        .advance_clock(Duration::from_secs(61));
    fixture.view.run_until_parked_with_frame();
    fixture.wait("ticket-details-last-updated-15 min ago");

    fixture.click("ticket-details-refresh");
    fixture.wait_until("session.progress.refresh", |fixture| {
        fixture
            .client
            .progress_refresh_calls()
            .iter()
            .any(|call| call.session_id == fixture.session_id)
    });

    fixture.click("ticket-details-open-github");
    assert_eq!(
        fixture.view.platform().opened_url().as_deref(),
        Some("https://github.com/octo/project/issues/42")
    );

    fixture.view.simulate_keystrokes("escape");
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.drawn_bounds("ticket-details").is_none());

    fixture.click(format!("session-{id}").leak());
    fixture.wait("ticket-details");
    fixture.wait("ticket-details-header-#42 Add a GPUI test");
}

#[gpui::test]
async fn client_reports_shown_sessions_to_the_daemon(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.wait_until("session.progress.shown", |fixture| {
        fixture
            .client
            .progress_shown_calls()
            .iter()
            .any(|ids| ids.contains(&fixture.session_id))
    });
}

#[gpui::test]
async fn composer_pill_truncates_step_then_spec_then_ticket(app: &mut TestAppContext) {
    use zaino_protocol::StepStatus;

    let mut fixture = Fixture::new(app).await.unwrap();
    let spec_title = "Spec title ".repeat(4);
    let ticket_title = "Ticket title ".repeat(4);
    let mut ticket = mock_ticket(ticket_title.trim(), TicketState::Open);
    ticket.spec = Some(ParentSpec {
        number: 28,
        title: spec_title.trim().to_owned(),
        counts: SpecCounts {
            closed: 3,
            total: 7,
        },
    });
    let step = progress_step(
        1,
        &[("Step", StepStatus::Current), ("Rest", StepStatus::Rest)],
    );
    fixture.set_progress(
        1,
        ticket_progress(
            42,
            Some(ticket),
            None,
            false,
            Some(crate::model::progress::now_epoch_ms()),
            step.step,
        ),
    );
    fixture.open_session();
    fixture.wait("session-progress-pill");

    let step_bounds = fixture.view.drawn_bounds("session-progress-step-Step");
    let step_width = step_bounds.map_or(px(0.0), |bounds| bounds.size.width);
    let spec_bounds =
        fixture.wait(format!("session-progress-ticket-spec-{}", spec_title.trim()).leak());
    let title_bounds =
        fixture.wait(format!("session-progress-ticket-title-{}", ticket_title.trim()).leak());
    assert!(step_width < px(5.0), "Step text must shrink first");
    assert!(spec_bounds.size.width > px(0.0));
    assert!(
        spec_bounds.size.width < title_bounds.size.width,
        "Spec title must shrink before Ticket title: spec={} title={}",
        spec_bounds.size.width,
        title_bounds.size.width
    );
}

#[gpui::test]
async fn ticket_details_hide_open_on_github_for_invalid_repository(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    let progress = SessionProgress {
        binding: Some(TicketBinding {
            repo: "octo/project?tab=1".to_owned(),
            number: 42,
            source: BindingSource::Branch,
        }),
        github: TicketSnapshot {
            ticket: Some(mock_ticket("Add a GPUI test", TicketState::Open)),
            last_updated_ms: Some(crate::model::progress::now_epoch_ms()),
            ..TicketSnapshot::default()
        },
        ..SessionProgress::default()
    };
    fixture.set_progress(1, progress);
    fixture.open_session();
    fixture.wait("session-progress-pill");
    fixture.click("session-progress-pill");
    fixture.wait("ticket-details");
    assert!(
        fixture
            .view
            .drawn_bounds("ticket-details-open-github")
            .is_none()
    );
    assert_eq!(fixture.view.platform().opened_url(), None);
}

#[gpui::test]
async fn bind_dialog_rises_and_keeps_tab_in_the_field(app: &mut TestAppContext) {
    let clock = app.executor();
    let mut f = Fixture::new(app).await.unwrap();
    f.set_progress(1, ticket_progress(42, None, None, false, None, None));
    f.open_session();
    f.click("session-progress-pill");
    f.click("ticket-details-change");
    let first = f.wait("ticket-pin-input");
    clock.advance_clock(Duration::from_millis(200));
    f.view.update(|w, _| crate::ui::full_redraw(w));
    let last = f.wait("ticket-pin-input");
    assert_eq!(first.origin.y - last.origin.y, px(8.));
    assert_eq!(last.size.width, px(306.));
    f.client
        .unknown_ticket
        .store(true, std::sync::atomic::Ordering::SeqCst);
    f.view.simulate_keystrokes("tab");
    f.view.simulate_input("#42");
    f.view.simulate_keystrokes("enter");
    f.wait("ticket-pin-unknown");
}

#[gpui::test]
async fn ticket_pin_menu_and_input(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    f.open_session();
    let mut progress = ticket_progress(42, None, None, false, None, None);
    progress.pinned = true;
    f.set_progress(1, progress);
    f.wait("session-progress-ticket-number-42");
    f.client
        .unknown_ticket
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let row: &'static str = format!("session-{}", f.session_id).leak();
    let items = [
        "context-menu-bind",
        "context-menu-no-ticket",
        "context-menu-unpin",
        "context-menu-refresh",
    ];
    for input in [
        "#42",
        "owner/repo#42",
        "https://github.com/owner/repo/issues/42",
    ] {
        let point = f.wait(row).center();
        f.view
            .simulate_mouse_down(point, gpui::MouseButton::Right, gpui::Modifiers::default());
        f.view
            .simulate_mouse_up(point, gpui::MouseButton::Right, gpui::Modifiers::default());
        for item in items {
            f.wait(item);
        }
        f.click(items[0]);
        f.wait("ticket-pin-input");
        f.view.simulate_input(input);
        f.view.simulate_keystrokes("enter");
        f.wait("ticket-pin-unknown");
        f.view.simulate_keystrokes("escape");
    }
    f.root_shell.update(&mut f.view, |shell, cx| {
        shell.settings_page.update(
            cx,
            crate::ui::views::settings::SettingsPage::toggle_github_tickets,
        );
    });
    // Settings updates complete asynchronously. Wait for the Session title to replace the Ticket.
    f.wait("session-progress-ticket-title-Review changes");
    let point = f.wait(row).center();
    f.view
        .simulate_mouse_down(point, gpui::MouseButton::Right, gpui::Modifiers::default());
    f.view
        .simulate_mouse_up(point, gpui::MouseButton::Right, gpui::Modifiers::default());
    f.wait("session-context-menu");
    for item in items {
        assert!(f.view.drawn_bounds(item).is_none());
    }
    // With GitHub Tickets hidden, only the Copy/Archive and Triggers dividers remain.
    assert!(f.view.drawn_bounds("context-menu-divider-3").is_none());
    assert!(f.view.drawn_bounds("context-menu-divider-2").is_some());
    assert!(f.view.drawn_bounds("context-menu-divider-1").is_some());
}

#[gpui::test]
async fn pixel_wave_plays_when_the_visible_session_starts(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-timeline");
    fixture.assert_no_wave();
    fixture.emit(
        1,
        SessionEventKind::StateChanged {
            state: SessionStateKind::Running,
            reason: Some("agent_streaming".into()),
            error: None,
        },
    );
    let wave = fixture.wait("pixel-wave");
    let panel = fixture.wait("main-panel");
    assert!(wave.left() >= panel.left());
    assert!(wave.right() <= panel.right());
    assert!(wave.top() >= panel.top());
    assert!(wave.bottom() <= panel.bottom());
    assert!(wave.size.width >= panel.size.width - px(2.0));
    assert!(wave.size.height >= panel.size.height - px(2.0));
}

#[gpui::test]
async fn pixel_wave_ignores_sessions_that_are_not_visible(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-timeline");
    let second = fixture
        .client
        .session_create(SessionCreateParams {
            workspace_id: "ws-1".into(),
            harness: PRIMARY.as_str().into(),
            model: None,
            role: None,
            title: Some("Second".into()),
        })
        .await
        .unwrap()
        .session;
    fixture.emit_for(
        &second.id,
        1,
        SessionEventKind::PromptSubmitted {
            text: "Start in the background".into(),
            prompt_id: None,
        },
    );
    fixture.assert_no_wave();
}

#[gpui::test]
async fn pixel_wave_plays_when_a_test_command_passes(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-timeline");
    fixture.tool_started(1, "test-1", "cargo test -p zaino-ui tab_bar_test");
    fixture.tool_finished(2, "test-1", "completed");
    fixture.wait("pixel-wave");
}

#[gpui::test]
async fn pixel_wave_ignores_non_test_and_failed_test_commands(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-timeline");
    fixture.tool_started(1, "near-miss", "cargo test-assets");
    fixture.tool_finished(2, "near-miss", "completed");
    fixture.wait("session-tool-1");
    fixture.assert_no_wave();

    fixture.tool_started(3, "failed", "cargo test -p zaino-ui");
    fixture.tool_finished(4, "failed", "failed");
    fixture.wait("session-work-group-1");
    fixture.assert_no_wave();

    fixture.emit(
        5,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "title-only",
                "title": "Run cargo test -p zaino-ui",
                "status": "completed",
            }),
        },
    );
    fixture.wait("session-tool-5");
    fixture.wait("pixel-wave");
}

#[gpui::test]
async fn replayed_start_and_test_pass_events_do_not_start_the_wave(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    for (seq, event) in [
        (
            1,
            SessionEventKind::StateChanged {
                state: SessionStateKind::Running,
                reason: Some("agent_streaming".into()),
                error: None,
            },
        ),
        (
            2,
            SessionEventKind::AgentUpdate {
                update: serde_json::json!({
                    "sessionUpdate": "tool_call",
                    "toolCallId": "old-test",
                    "title": "cargo test -p zaino-ui",
                    "status": "in_progress",
                    "rawInput": {"command": "cargo test -p zaino-ui"},
                }),
            },
        ),
        (
            3,
            SessionEventKind::AgentUpdate {
                update: serde_json::json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "old-test",
                    "status": "completed",
                }),
            },
        ),
    ] {
        fixture.client.record_session_event(SessionEventEnvelope {
            session_id: fixture.session_id.clone(),
            seq,
            timestamp_ms: 0,
            event,
        });
    }
    fixture.open_session();
    fixture.wait("session-tool-2");
    fixture.assert_no_wave();

    // Missed notifications replay after a reconnect.
    fixture.client.record_session_event(SessionEventEnvelope {
        session_id: fixture.session_id.clone(),
        seq: 4,
        timestamp_ms: 0,
        event: SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "missed-test",
                "title": "cargo test -p zaino-ui",
                "status": "in_progress",
                "rawInput": {"command": "cargo test -p zaino-ui"},
            }),
        },
    });
    fixture.client.record_session_event(SessionEventEnvelope {
        session_id: fixture.session_id.clone(),
        seq: 5,
        timestamp_ms: 0,
        event: SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "missed-test",
                "status": "completed",
            }),
        },
    });
    for _ in 0..64 {
        fixture
            .client
            .emit_notification(crate::daemon_client::DaemonNotification::UsageChanged);
    }
    fixture.wait("session-work-group-2");
    fixture.assert_no_wave();

    // A new live pass still triggers the wave after the replay.
    fixture.tool_started(6, "live-test", "cargo test -p zaino-ui");
    fixture.tool_finished(7, "live-test", "completed");
    fixture.wait("pixel-wave");
}

#[gpui::test]
async fn pixel_wave_respects_reduce_motion_and_hidden_window(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-timeline");
    fixture.view.update(|_, cx| cx.set_reduce_motion(true));
    fixture.tool_started(1, "reduced", "cargo test -p zaino-ui");
    fixture.tool_finished(2, "reduced", "completed");
    fixture.wait("session-tool-1");
    fixture.assert_no_wave();

    fixture.view.update(|_, cx| cx.set_reduce_motion(false));
    fixture
        .view
        .simulate_visibility_change(gpui::WindowVisibility::Hidden);
    fixture.view.run_until_parked_with_frame();
    fixture.tool_started(3, "hidden", "cargo test -p zaino-ui");
    fixture.tool_finished(4, "hidden", "completed");
    fixture.wait("session-work-group-1");
    fixture.assert_no_wave();
    fixture
        .view
        .simulate_visibility_change(gpui::WindowVisibility::Visible);
    fixture.view.run_until_parked_with_frame();
    fixture.assert_no_wave();

    fixture.tool_started(5, "visible", "cargo test -p zaino-ui");
    fixture.tool_finished(6, "visible", "completed");
    fixture.wait("pixel-wave");
    fixture
        .view
        .simulate_visibility_change(gpui::WindowVisibility::Hidden);
    fixture.view.run_until_parked_with_frame();
    fixture
        .view
        .update(|window, _| crate::ui::full_redraw(window));
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.drawn_bounds("pixel-wave").is_none());
    fixture
        .view
        .simulate_visibility_change(gpui::WindowVisibility::Visible);
    fixture.view.run_until_parked_with_frame();
    fixture
        .view
        .update(|window, _| crate::ui::full_redraw(window));
    fixture.view.run_until_parked_with_frame();
    fixture.assert_no_wave();
}

#[gpui::test]
async fn pixel_wave_does_not_take_clicks_keys_or_focus(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.click("session-composer");
    let focused = fixture.view.update(|window, cx| window.focused(cx));
    assert!(focused.is_some());
    fixture.tool_started(1, "test-1", "cargo test -p zaino-ui");
    fixture.tool_finished(2, "test-1", "completed");
    let wave = fixture.wait("pixel-wave");
    assert_eq!(
        fixture.view.update(|window, cx| window.focused(cx)),
        focused
    );
    let composer = fixture.wait("session-composer");
    assert!(wave.contains(&composer.center()));
    fixture.emit(
        3,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "available_commands_update",
                "availableCommands": [{"name": "clear", "description": "Harness clear"}]
            }),
        },
    );
    fixture.view.run_until_parked_with_frame();

    fixture.view.simulate_input("/");
    fixture.wait("completion-/clear");
    assert!(fixture.view.drawn_bounds("pixel-wave").is_some());

    fixture.click("panel-toggle");
    fixture.view.run_until_parked_with_frame();
    fixture.advance(250);
    fixture.wait("effective-panel");
    assert!(fixture.view.drawn_bounds("pixel-wave").is_some());
}

#[gpui::test]
async fn pixel_wave_runs_one_pass_for_1_1_seconds(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-timeline");
    fixture.advance(300);
    fixture.tool_started(1, "test-1", "cargo test -p zaino-ui");
    fixture.tool_finished(2, "test-1", "completed");
    fixture.wait("pixel-wave");
    let callbacks = fixture.view.update(gpui::Window::run_next_frame_callbacks);
    assert!(callbacks > 0);
    fixture.view.run_until_parked_with_frame();
    fixture
        .view
        .background_executor()
        .advance_clock(Duration::from_millis(1100));
    let callbacks = fixture.view.update(gpui::Window::run_next_frame_callbacks);
    assert!(callbacks > 0);
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.drawn_bounds("pixel-wave").is_none());
    assert_eq!(
        fixture.view.update(gpui::Window::run_next_frame_callbacks),
        0
    );
}

fn live_selection(current: &str, options: &[(&str, &str)]) -> zaino_protocol::SessionSelection {
    zaino_protocol::SessionSelection {
        current_id: current.into(),
        current_name: options
            .iter()
            .find(|(id, _)| *id == current)
            .map(|(_, name)| (*name).into()),
        available: options
            .iter()
            .map(|(id, name)| zaino_protocol::SessionSelectionOption {
                id: (*id).into(),
                name: (*name).into(),
                description: None,
            })
            .collect(),
    }
}

fn set_live_selections(
    fixture: &Fixture,
    model: zaino_protocol::SessionSelection,
    mode: zaino_protocol::SessionSelection,
) {
    let event = SessionEventKind::ModelModeChanged {
        model: Some(model),
        mode: Some(mode),
    };
    fixture.client.record_session_event(SessionEventEnvelope {
        session_id: fixture.session_id.clone(),
        seq: 1,
        timestamp_ms: 0,
        event: event.clone(),
    });
    fixture.emit(1, event);
}

fn press_key(view: &mut VisualTestContext, key: &'static str) {
    let Ok(stroke) = gpui::Keystroke::parse(key) else {
        return;
    };
    view.update(|window, cx| {
        window.dispatch_event(
            gpui::PlatformInput::KeyDown(gpui::KeyDownEvent {
                keystroke: stroke.clone(),
                is_held: false,
                prefer_character_input: false,
            }),
            cx,
        );
        window.dispatch_event(
            gpui::PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke: stroke }),
            cx,
        );
    });
    view.run_until_parked_with_frame();
}

fn small_diff() -> zaino_protocol::FileDiff {
    zaino_protocol::FileDiff {
        file: zaino_protocol::DiffFile {
            path: "src/lib.rs".into(),
            old_path: None,
            revision: None,
            unavailable: None,
            status: zaino_protocol::DiffStatus::Modified,
            added: Some(3),
            removed: Some(1),
        },
        patch: "@@ -1 +1,3 @@\n-old\n+new\n+more\n+lines\n".into(),
        sizes: None,
    }
}

#[gpui::test]
async fn composer_send_and_stop_are_round_30px_buttons_with_icons(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    let send = fixture.wait("session-send");
    assert_eq!(send.size.width, px(30.0));
    assert_eq!(send.size.height, px(30.0));
    assert!(fixture.view.drawn_bounds("session-send-icon").is_some());
    fixture.click("session-composer");
    fixture.view.simulate_input("run");
    fixture.view.simulate_keystrokes("enter");
    fixture.wait("session-cancel");
    let stop = fixture.wait("session-cancel");
    assert_eq!(stop.size.width, px(30.0));
    assert_eq!(stop.size.height, px(30.0));
    assert!(fixture.view.drawn_bounds("session-cancel-icon").is_some());
}

#[gpui::test]
async fn composer_model_and_mode_popovers_open_upward_without_moving_the_view(
    app: &mut TestAppContext,
) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    set_live_selections(
        &fixture,
        live_selection("balanced", &[("fast", "Fast"), ("balanced", "Balanced")]),
        live_selection("build", &[("plan", "Plan"), ("build", "Build")]),
    );
    fixture.wait("session-current-Model-balanced");
    fixture.wait("session-current-Mode-build");
    let composer_before = fixture.wait("session-composer");
    let model_anchor = fixture.wait("session-select-Model");
    fixture.click("session-select-Model");
    let option = fixture.wait("session-option-Model-fast");
    assert!(
        option.bottom() <= model_anchor.top(),
        "Model menu opens upward: option bottom {} button top {}",
        option.bottom(),
        model_anchor.top()
    );
    assert_eq!(
        fixture.wait("session-composer"),
        composer_before,
        "the composer does not move when Model opens"
    );
    fixture.view.simulate_keystrokes("escape");
    assert!(
        fixture
            .view
            .drawn_bounds("session-option-Model-fast")
            .is_none()
    );
    let choice_anchor = fixture.wait("session-select-Mode");
    fixture.click("session-select-Mode");
    let mode_option = fixture.wait("session-option-Mode-plan");
    assert!(
        mode_option.bottom() <= choice_anchor.top(),
        "Mode menu opens upward: option bottom {} button top {}",
        mode_option.bottom(),
        choice_anchor.top()
    );
    assert_eq!(
        fixture.wait("session-composer"),
        composer_before,
        "the composer does not move when Mode opens"
    );
}

#[gpui::test]
async fn composer_selection_popover_works_with_the_keyboard(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    set_live_selections(
        &fixture,
        live_selection("balanced", &[("fast", "Fast"), ("balanced", "Balanced")]),
        live_selection("build", &[("plan", "Plan"), ("build", "Build")]),
    );
    fixture.wait("session-current-Model-balanced");
    fixture.click("session-select-Model");
    fixture.wait("session-option-Model-fast");
    fixture.view.simulate_keystrokes("escape");
    assert!(
        fixture
            .view
            .drawn_bounds("session-option-Model-fast")
            .is_none()
    );
    assert!(
        fixture
            .view
            .update(|window, cx| window.focused(cx))
            .is_some()
    );
    press_key(&mut fixture.view, "enter");
    fixture.wait("session-option-Model-fast");
    press_key(&mut fixture.view, "enter");
    fixture.wait("session-current-Model-fast");
}

#[gpui::test]
async fn composer_selection_popover_scrolls_the_highlighted_option_into_view(
    app: &mut TestAppContext,
) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    let ids: Vec<String> = (0..12).map(|index| format!("model-{index}")).collect();
    let options: Vec<(&str, &str)> = ids.iter().map(|id| (id.as_str(), id.as_str())).collect();
    set_live_selections(
        &fixture,
        live_selection("model-0", &options),
        live_selection("build", &[("plan", "Plan"), ("build", "Build")]),
    );
    fixture.wait("session-current-Model-model-0");
    fixture.click("session-select-Model");
    fixture.wait("session-option-Model-model-0");

    let assert_shown = |fixture: &mut Fixture, index: usize| {
        let option = fixture.wait(format!("session-option-Model-model-{index}").leak());
        let popover = fixture.wait("session-selection-Model");
        assert!(
            option.top() >= popover.top() && option.bottom() <= popover.bottom(),
            "option {index} is hidden: {option:?} not in {popover:?}"
        );
    };
    // Up from the first option wraps to the last one, which starts below the list.
    fixture.view.simulate_keystrokes("up");
    assert_shown(&mut fixture, 11);
    fixture.view.simulate_keystrokes("down");
    assert_shown(&mut fixture, 0);
    for index in 1..10 {
        fixture.view.simulate_keystrokes("down");
        assert_shown(&mut fixture, index);
    }
    press_key(&mut fixture.view, "enter");
    fixture.wait("session-current-Model-model-9");
}

#[gpui::test]
async fn composer_role_button_opens_the_effective_config_panel(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.freeze_motion();
    assert!(fixture.view.drawn_bounds("session-role").is_some());
    fixture.click("session-role");
    fixture.wait("effective-panel");
    fixture.wait("right-panel");
}

#[gpui::test]
async fn composer_context_chips_share_the_composer_chip_style(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.client.set_diff(small_diff());
    let step = progress_step(1, &[("Build", zaino_protocol::StepStatus::Current)]);
    fixture.set_progress(1, step);
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.wait("diff-pill");
    fixture.freeze_motion();
    let branch = fixture.wait("composer-branch-chip");
    let progress = fixture.wait("session-progress-pill");
    let diff = fixture.wait("diff-pill");
    assert_eq!(branch.size.height, px(30.0));
    assert_eq!(progress.size.height, px(30.0));
    assert_eq!(diff.size.height, px(30.0));
    fixture.click("diff-pill");
    fixture.wait("diff-panel");
    fixture.wait("diff-file-0");
}

#[gpui::test]
async fn island_sits_at_bottom_centre_on_diff_tab_and_pages_without_composer(
    app: &mut TestAppContext,
) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.client.set_diff(small_diff());
    fixture.open_session();
    fixture.wait("session-composer");
    fixture.permission(1);
    fixture.freeze_motion();
    // Hidden while the open Session has its own open permission.
    assert!(fixture.view.drawn_bounds("session-island-pill").is_none());

    fixture.wait("diff-pill");
    fixture.click("diff-pill");
    fixture.click("diff-file-0");
    fixture.wait("diff-line-0");
    let main = fixture.wait("main-panel");
    let island = fixture.wait("session-island-pill");
    assert!(
        (main.bottom() - island.bottom() - px(16.0)).abs() <= px(2.0),
        "island sits 16px above main bottom on diff tab: main={main:?} island={island:?}"
    );
    let center_diff = (island.center().x - main.center().x).abs();
    assert!(center_diff <= px(2.0), "island is centred horizontally");

    // Expanded island grows upward and stays 16px above main bottom.
    fixture.click("session-island");
    let expanded = fixture.wait("session-island-pill");
    assert!(
        (main.bottom() - expanded.bottom() - px(16.0)).abs() <= px(2.0),
        "expanded island keeps 16px bottom offset on diff tab"
    );

    // Also sits 16px above main bottom on pages without a composer (Lineups).
    fixture.click("nav-lineups");
    let lineups_island = fixture.wait("session-island-pill");
    let main = fixture.wait("main-panel");
    assert!(
        (main.bottom() - lineups_island.bottom() - px(16.0)).abs() <= px(2.0),
        "island sits 16px above main bottom on Lineups"
    );
}

#[gpui::test]
async fn open_permission_card_stays_above_composer_at_1024x700_and_scroll_positions(
    app: &mut TestAppContext,
) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    for seq in 1..=20 {
        fixture.emit(
            seq,
            SessionEventKind::PromptSubmitted {
                text: format!("Message {seq} to make the timeline scrollable"),
                prompt_id: None,
            },
        );
    }
    fixture.permission_with_policies(21, None, vec!["standard-dev.toml".into()]);
    fixture
        .view
        .simulate_resize(gpui::size(px(1024.0), px(700.0)));
    fixture.view.run_until_parked_with_frame();
    let card = fixture.wait("session-permission-card-21");
    let composer = fixture.wait("session-composer-box");
    let timeline = fixture.wait("session-timeline");
    let main = fixture.wait("main-panel");
    assert!(
        card.bottom() <= composer.top(),
        "permission card sits above composer: card={card:?} composer={composer:?}"
    );
    assert!(
        (card.left() - composer.left()).abs() <= px(1.0)
            && (card.right() - composer.right()).abs() <= px(1.0),
        "permission card matches composer width: card={card:?} composer={composer:?}"
    );
    assert!(
        timeline.size.height >= px(120.0),
        "timeline keeps a usable height: {timeline:?}"
    );
    assert!(composer.bottom() <= main.bottom());
    // Scroll timeline to top — card must stay visible and unmoved.
    let card_before = card;
    fixture.root_shell.update(&mut fixture.view, |shell, _| {
        if let Some(tl) = shell
            .workspace_shell
            .sessions
            .timelines
            .get(&fixture.session_id)
        {
            tl.scroll_to_top();
        }
    });
    fixture.view.run_until_parked_with_frame();
    let card_after = fixture.wait("session-permission-card-21");
    assert_eq!(card_after.origin, card_before.origin);
}

#[gpui::test]
async fn long_command_scrolls_inside_card_with_buttons_and_composer_visible(
    app: &mut TestAppContext,
) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    let long_cmd = (1..=40)
        .map(|i| format!("echo line {i} of a very long permission command"))
        .collect::<Vec<_>>()
        .join("\n");
    fixture.emit(1, permission_titled(&long_cmd));
    fixture.click("session-composer");
    fixture.view.simulate_input("Draft line 1");
    fixture
        .view
        .simulate_resize(gpui::size(px(1024.0), px(700.0)));
    fixture.view.run_until_parked_with_frame();
    let card = fixture.wait("session-permission-card-1");
    let cmd = fixture.wait("session-permission-command-1");
    let allow = fixture.wait("session-allow-1");
    let deny = fixture.wait("session-deny-1");
    let composer = fixture.wait("session-composer-box");
    let timeline = fixture.wait("session-timeline");
    let main = fixture.wait("main-panel");
    assert!(
        cmd.size.height <= px(220.0),
        "command box is bounded: {cmd:?}"
    );
    assert!(
        allow.top() >= cmd.bottom(),
        "buttons stay below command box"
    );
    assert!(allow.bottom() <= card.bottom());
    assert!(deny.bottom() <= card.bottom());
    assert!(card.bottom() <= composer.top());
    assert!(composer.bottom() <= main.bottom());
    assert!(timeline.size.height >= px(120.0));
}

#[gpui::test]
async fn multiple_open_permissions_show_oldest_first_with_counter(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    // Use reverse alphabetical request_ids so alphabetical sorting would pick the newer one.
    fixture.emit(
        1,
        SessionEventKind::PermissionRequested {
            request_id: "z-oldest".into(),
            tool_call_id: None,
            title: "cargo check".into(),
            policy_files: Vec::new(),
            options: vec![
                PermissionOptionDto {
                    option_id: "once-1".into(),
                    name: "Allow once".into(),
                    kind: "allow_once".into(),
                },
                PermissionOptionDto {
                    option_id: "deny-1".into(),
                    name: "Deny".into(),
                    kind: "reject_once".into(),
                },
            ],
        },
    );
    fixture.emit(
        2,
        SessionEventKind::PermissionRequested {
            request_id: "a-newest".into(),
            tool_call_id: None,
            title: "cargo test".into(),
            policy_files: Vec::new(),
            options: vec![
                PermissionOptionDto {
                    option_id: "once-2".into(),
                    name: "Allow once".into(),
                    kind: "allow_once".into(),
                },
                PermissionOptionDto {
                    option_id: "deny-2".into(),
                    name: "Deny".into(),
                    kind: "reject_once".into(),
                },
            ],
        },
    );
    fixture.wait("session-permission-card-1");
    fixture.wait("session-permission-counter");
    assert!(
        fixture
            .view
            .drawn_bounds("session-permission-card-2")
            .is_none(),
        "only one permission card shows at a time"
    );
    fixture.advance(500);
    fixture.click("session-allow-1");
    fixture.wait("session-permission-answered-1");
    fixture.wait("session-permission-card-2");
    assert!(
        fixture
            .view
            .drawn_bounds("session-permission-counter")
            .is_none(),
        "counter hides when only one permission remains"
    );
}

#[gpui::test]
async fn failed_permission_answer_keeps_card_open_and_shows_error(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.permission(1);
    fixture.wait("session-allow-1");
    fixture
        .client
        .fail_next_permission("Daemon refused decision");
    fixture.advance(500);
    fixture.click("session-allow-1");
    fixture.wait("session-permission-error-1");
    assert!(
        fixture
            .view
            .drawn_bounds("session-permission-card-1")
            .is_some(),
        "card stays open after failed answer"
    );
    assert!(
        fixture
            .view
            .drawn_bounds("session-permission-answered-1")
            .is_none(),
        "never show Allowed before Daemon accepts"
    );
}

#[gpui::test]
async fn double_click_and_held_key_do_not_answer_next_permission(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.permission(1);
    fixture.permission(2);
    let allow_1 = fixture.wait("session-allow-1");
    fixture.advance(500);
    fixture
        .view
        .simulate_click(allow_1.center(), Modifiers::default());
    fixture.wait("session-permission-answered-1");
    fixture.wait("session-permission-card-2");
    // A second click of a double-click (click_count == 2) on the newly shown card must not answer it.
    let allow_2 = fixture.wait("session-allow-2");
    fixture.view.simulate_event(gpui::MouseDownEvent {
        button: gpui::MouseButton::Left,
        position: allow_2.center(),
        modifiers: Modifiers::default(),
        click_count: 2,
        first_mouse: false,
    });
    fixture.view.simulate_event(gpui::MouseUpEvent {
        button: gpui::MouseButton::Left,
        position: allow_2.center(),
        modifiers: Modifiers::default(),
        click_count: 2,
    });
    // A held Enter key on the focused button must not answer the second permission.
    fixture.view.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
        is_held: true,
        prefer_character_input: false,
    });
    fixture.view.run_until_parked_with_frame();
    let calls = fixture.client.session_permission_calls();
    assert_eq!(calls.len(), 1, "only the first permission was answered");
    assert_eq!(calls[0].request_id, "request-1");
    assert_eq!(calls[0].option_id.as_deref(), Some("once"));
    assert!(
        fixture
            .view
            .drawn_bounds("session-permission-card-2")
            .is_some(),
        "second permission card stays open"
    );
}

#[gpui::test]
async fn composer_fits_the_supported_window_sizes(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-composer");
    set_live_selections(
        &fixture,
        live_selection("balanced", &[("fast", "Fast"), ("balanced", "Balanced")]),
        live_selection("build", &[("plan", "Plan"), ("build", "Build")]),
    );
    fixture.wait("session-current-Model-balanced");
    fixture.wait("session-current-Mode-build");
    for (width, height) in [(1280.0, 800.0), (1024.0, 700.0), (1920.0, 1080.0)] {
        fixture
            .view
            .simulate_resize(gpui::size(px(width), px(height)));
        fixture.view.run_until_parked_with_frame();
        let main = fixture.wait("main-panel");
        let composer = fixture.wait("session-composer");
        let send = fixture.wait("session-send");
        let role = fixture.wait("session-role");
        assert!(composer.left() >= main.left());
        assert!(composer.right() <= main.right());
        assert!(composer.bottom() <= main.bottom());
        assert!(send.right() <= main.right());
        assert!(role.left() >= main.left());
    }
}

#[gpui::test]
async fn leaving_workspace_stops_diff_requests(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    f.open_session();
    f.wait("session-composer");
    f.wait_real(20); // Complete the initial preview job on the single-thread runtime.
    f.freeze_motion();
    f.wait_real(20);
    let before = f
        .client
        .diff_calls
        .load(std::sync::atomic::Ordering::SeqCst);
    f.root_shell.update(&mut f.view, |shell, cx| {
        shell.watch_diff(cx);
        shell.state.navigate(NavRoute::Settings);
    });
    f.wait_real(20);
    f.wait_real(20);
    assert_eq!(
        f.client
            .diff_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        before + 1
    );
}

#[gpui::test]
async fn new_session_shows_a_slow_start_and_its_error(app: &mut TestAppContext) {
    let mut fixture = new_session_fixture(app).await.unwrap();
    let release = fixture.client.hold_session_create();
    fixture.click("new-prompt");
    fixture.view.simulate_input("Plan changes");
    fixture.click("start-session");
    fixture.wait("session-starting");
    release
        .send(Err(crate::daemon_client::DaemonClientError::Transport {
            detail: "synthetic start failure".to_owned(),
        }))
        .unwrap();
    fixture.wait("session-start-failed");
    assert!(fixture.view.debug_bounds("session-starting").is_none());
}

#[gpui::test]
async fn text_fields_copy_cut_and_ignore_empty_selection(app: &mut TestAppContext) {
    let mut fixture = new_session_fixture(app).await.unwrap();
    let select_all = if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    };
    let copy = if cfg!(target_os = "macos") {
        "cmd-c"
    } else {
        "ctrl-c"
    };
    let cut = if cfg!(target_os = "macos") {
        "cmd-x"
    } else {
        "ctrl-x"
    };
    let clipboard = |view: &VisualTestContext| {
        view.platform()
            .read_clipboard(gpui::ClipboardKind::Standard)
            .and_then(|item| item.text())
    };
    let set_clipboard = |view: &VisualTestContext, text: &str| {
        view.platform().write_clipboard(
            gpui::ClipboardKind::Standard,
            gpui::ClipboardItem::new_string(text.to_owned()),
        );
    };

    fixture.click(model_selector(PRIMARY, "large"));
    fixture.click("model-override");
    fixture.view.simulate_input("oldmodel");
    fixture.wait(model_selector(PRIMARY, "oldmodel"));
    fixture.view.simulate_keystrokes(select_all);
    fixture.view.simulate_keystrokes(copy);
    assert_eq!(clipboard(&fixture.view).as_deref(), Some("oldmodel"));
    fixture.view.simulate_keystrokes("right");
    set_clipboard(&fixture.view, "keep");
    fixture.view.simulate_keystrokes(copy);
    assert_eq!(clipboard(&fixture.view).as_deref(), Some("keep"));
    fixture.view.simulate_keystrokes(select_all);
    fixture.view.simulate_keystrokes(cut);
    assert_eq!(clipboard(&fixture.view).as_deref(), Some("oldmodel"));
    fixture.view.simulate_input("x");
    fixture.wait(model_selector(PRIMARY, "x"));

    fixture.click("new-prompt");
    fixture.view.simulate_input("draft");
    fixture.view.simulate_keystrokes(select_all);
    fixture.view.simulate_keystrokes(copy);
    assert_eq!(clipboard(&fixture.view).as_deref(), Some("draft"));
    fixture.view.simulate_keystrokes("right");
    set_clipboard(&fixture.view, "keep");
    fixture.view.simulate_keystrokes(copy);
    assert_eq!(clipboard(&fixture.view).as_deref(), Some("keep"));
    fixture.view.simulate_keystrokes(select_all);
    fixture.view.simulate_keystrokes(cut);
    assert_eq!(clipboard(&fixture.view).as_deref(), Some("draft"));
    fixture.view.simulate_input("next");
    fixture.view.simulate_keystrokes(select_all);
    fixture.view.simulate_keystrokes(copy);
    assert_eq!(clipboard(&fixture.view).as_deref(), Some("next"));
}

#[gpui::test]
async fn session_composer_copies_and_cuts_selected_message_text(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    let select_all = if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    };
    let copy = if cfg!(target_os = "macos") {
        "cmd-c"
    } else {
        "ctrl-c"
    };
    let cut = if cfg!(target_os = "macos") {
        "cmd-x"
    } else {
        "ctrl-x"
    };
    let clipboard = |view: &VisualTestContext| {
        view.platform()
            .read_clipboard(gpui::ClipboardKind::Standard)
            .and_then(|item| item.text())
    };

    fixture.open_session();
    fixture.wait("session-composer");
    fixture.click("session-composer");
    fixture.view.simulate_input("message");
    fixture.view.simulate_keystrokes(select_all);
    fixture.view.simulate_keystrokes(copy);
    assert_eq!(clipboard(&fixture.view).as_deref(), Some("message"));
    fixture.view.simulate_keystrokes(select_all);
    fixture.view.simulate_keystrokes(cut);
    assert_eq!(clipboard(&fixture.view).as_deref(), Some("message"));
    fixture.view.simulate_input("after");
    fixture.view.simulate_keystrokes(select_all);
    fixture.view.simulate_keystrokes(copy);
    assert_eq!(clipboard(&fixture.view).as_deref(), Some("after"));
}

#[gpui::test]
async fn work_lines_stay_open_cap_height_open_diff_and_fold_user_message(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.wait("session-timeline");

    let long_user = (1..=24)
        .map(|i| format!("user line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    fixture.emit(
        1,
        SessionEventKind::PromptSubmitted {
            text: long_user,
            prompt_id: None,
        },
    );
    fixture.wait("session-user-fold-1");
    fixture.click("session-user-fold-1");
    fixture.view.run_until_parked_with_frame();
    fixture.wait("session-user-fold-1");

    let long_agent = (1..=24)
        .map(|i| format!("agent line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    fixture.emit(2, SessionEventKind::AgentMessageChunk { text: long_agent });
    fixture.wait("session-agent-2");
    assert!(fixture.view.drawn_bounds("session-agent-fold-2").is_none());

    fixture.tool_started(3, "c1", "ls -la");
    fixture.emit(
        4,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "c1",
                "status": "completed",
                "rawOutput": (1..=60).map(|i| format!("output line {i}")).collect::<Vec<_>>().join("\n"),
            }),
        },
    );
    fixture.tool_started(5, "c2", "pwd");
    fixture.tool_finished(6, "c2", "completed");

    fixture.wait("session-work-group-3");
    fixture.click("session-work-group-3");
    fixture.wait("session-tool-3-1");
    fixture.wait("session-tool-3-2");

    // A third command joining the group must keep the opened group open.
    fixture.tool_started(7, "c3", "git status");
    fixture.tool_finished(8, "c3", "completed");
    fixture.wait("session-tool-3-3");

    // Long output caps at 280 design pixels.
    fixture.click("session-tool-3-1");
    let long_box = fixture.wait("session-tool-output-3-1");
    assert!(
        long_box.size.height <= px(281.0),
        "expected capped box height <= 280px, got {:?}",
        long_box.size.height
    );

    // Diff opens a Tab::Diff when clicking "Open full diff".
    fixture.emit(
        9,
        SessionEventKind::AgentUpdate {
            update: serde_json::json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "e1",
                "kind": "edit",
                "title": "Edit tab_bar.rs",
                "status": "completed",
                "content": [
                    {"type": "diff", "path": "crates/zaino/src/tab_bar.rs", "oldText": "old\n", "newText": "new\n"}
                ],
            }),
        },
    );
    fixture.wait("session-tool-9");
    fixture.click("session-tool-9");
    fixture.wait("session-open-full-diff-9-0");
    fixture.click("session-open-full-diff-9-0");
    fixture.view.run_until_parked_with_frame();
    let is_diff_tab = fixture.root_shell.read_with(&fixture.view, |shell, _| {
        matches!(
            shell.workspace_shell.model.active(),
            Some(Tab::Diff { path, .. }) if path == "crates/zaino/src/tab_bar.rs"
        )
    });
    assert!(is_diff_tab, "Open full diff should open the diff tab");
}

#[gpui::test]
async fn composer_quit_preserves_a_cancelled_draft(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    f.open_session();
    f.click("session-composer");
    f.view.simulate_input("   ");
    let quit = |f: &mut Fixture| {
        f.view
            .update(|_, cx| ZainoShell::confirm_quit(&f.root_shell, cx))
    };
    assert!(!quit(&mut f));
    f.view.simulate_input("draft");
    assert!(quit(&mut f));
    assert!(quit(&mut f));
    f.wait("settings-stay");
    f.view.simulate_keystrokes("escape");
    f.root_shell.read_with(&f.view, |shell, _| {
        assert_eq!(
            shell.workspace_shell.sessions.draft_text(&f.session_id),
            Some("   draft")
        );
        assert!(!shell.quitting);
    });
    assert!(quit(&mut f));
    f.click("draft-quit");
    assert!(f.root_shell.read_with(&f.view, |shell, _| shell.quitting));
}

#[gpui::test]
async fn composer_quit_dialog_works_with_the_keyboard(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    f.open_session();
    f.click("session-composer");
    f.view.simulate_input("draft");
    let quit = |f: &mut Fixture| {
        assert!(
            f.view
                .update(|_, cx| ZainoShell::confirm_quit(&f.root_shell, cx))
        );
        f.wait("draft-quit");
    };
    quit(&mut f);
    f.view.simulate_keystrokes("enter");
    f.view.run_until_parked_with_frame();
    assert!(f.view.drawn_bounds("draft-quit").is_none());
    assert!(!f.root_shell.read_with(&f.view, |shell, _| shell.quitting));
    quit(&mut f);
    f.view.simulate_keystrokes("tab");
    f.view.run_until_parked_with_frame();
    f.view.simulate_keystrokes("enter");
    f.view.run_until_parked_with_frame();
    assert!(f.root_shell.read_with(&f.view, |shell, _| shell.quitting));
}

#[gpui::test]
async fn composer_quit_replaces_an_open_question_about_leaving_settings(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    f.click("nav-settings");
    f.click("ui-scale-125");
    f.click("nav-lineups");
    f.wait("settings-leave-discard");
    assert!(
        f.view
            .update(|_, cx| ZainoShell::confirm_quit(&f.root_shell, cx))
    );
    f.click("settings-leave-discard");
    assert!(f.root_shell.read_with(&f.view, |shell, _| shell.quitting));
}

#[gpui::test]
async fn composer_quit_counts_remote_new_session_with_dirty_settings(app: &mut TestAppContext) {
    let mut peer = new_session_fixture(app).await.unwrap();
    peer.click("new-prompt");
    peer.view.simulate_input("remote draft");
    let mut f = Fixture::new(app).await.unwrap();
    f.root_shell.update(&mut f.view, |shell, cx| {
        shell.set_remotes(vec![("Build".into(), peer.root_shell.clone())], cx);
        shell.state.navigate(crate::model::NavRoute::Settings);
        cx.notify();
    });
    let quit = |f: &mut Fixture| {
        f.view
            .update(|_, cx| ZainoShell::confirm_quit(&f.root_shell, cx))
    };
    assert!(quit(&mut f));
    f.click("settings-stay");
    f.click("ui-scale-125");
    assert!(quit(&mut f));
    f.click("settings-leave-discard");
    assert!(f.root_shell.read_with(&f.view, |shell, _| shell.quitting));
}

#[gpui::test]
async fn composer_busy_enter_keeps_the_message(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    f.open_session();
    f.click("session-composer");
    f.view.simulate_input("run");
    f.view.simulate_keystrokes("enter");
    f.wait("session-cancel");
    f.click("session-composer");
    f.view.simulate_input("later");
    f.view.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
        is_held: true,
        prefer_character_input: false,
    });
    assert!(!toast_ends_with(&f, "or stop it."));
    f.view.simulate_keystrokes("enter");
    assert!(toast_ends_with(
        &f,
        "The agent is working. Send the message when it is done, or stop it."
    ));
    f.root_shell.read_with(&f.view, |shell, _| {
        assert_eq!(
            shell.workspace_shell.sessions.draft_text(&f.session_id),
            Some("later")
        );
    });
}

#[gpui::test]
async fn composer_busy_permission_enter(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    f.open_session();
    f.permission(1);
    f.wait("session-allow-1");
    f.click("session-composer");
    f.view.simulate_input("later");
    f.view.simulate_keystrokes("enter");
    assert!(toast_ends_with(&f, "Answer the permission request first."));
}

#[gpui::test]
async fn composer_upload_queued_file(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    let saved = path.clone();
    f.runtime
        .block_on(async {
            tokio::task::spawn_blocking(move || std::fs::write(saved, "a".repeat(1_250_000))).await
        })
        .unwrap()
        .unwrap();
    f.open_session();
    f.click("session-composer");
    f.view.simulate_input("run");
    f.view.simulate_keystrokes("enter");
    f.wait("session-cancel");
    f.click("session-attach");
    f.view
        .platform()
        .simulate_path_prompt_response(move |_| Some(vec![path]));
    f.wait("session-attached");
    f.click("session-composer");
    f.view.simulate_input("review");
    f.wait("session-queue");
    f.click("session-queue");
    f.wait("queued-prompt");
    let calls = f.client.session_prompt_calls();
    assert_eq!(calls[1].text, "review");
    assert_eq!(
        serde_json::to_value(&calls[1]).unwrap()["attachments"],
        serde_json::json!([{"name":"notes.md","path":"/mock/attachment"}])
    );
    assert_eq!(serde_json::to_value(&calls[1]).unwrap()["mode"], "queue");
}

#[gpui::test]
async fn composer_upload_refusal_keeps_text(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    f.open_session();
    f.click("session-composer");
    f.view.simulate_input("keep this draft");
    for (name, reason) in [
        (
            "screen.png",
            "Invalid image. Check the file type and dimensions.",
        ),
        (
            "run.exe",
            "Select a .txt, .md, PNG, JPEG, GIF or WebP file.",
        ),
    ] {
        let path = dir.path().join(name);
        let saved = path.clone();
        f.runtime
            .block_on(async {
                tokio::task::spawn_blocking(move || std::fs::write(saved, "not text")).await
            })
            .unwrap()
            .unwrap();
        f.click("session-attach");
        f.view
            .platform()
            .simulate_path_prompt_response(move |_| Some(vec![path]));
        f.wait_until("refusal toast", |f| toast_ends_with(f, reason));
        f.root_shell.read_with(&f.view, |shell, _| {
            assert_eq!(
                shell.workspace_shell.sessions.draft_text(&f.session_id),
                Some("keep this draft")
            );
        });
    }
}

#[gpui::test]
async fn composer_follow_up_modes(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    f.open_session();
    f.click("session-composer");
    f.view.simulate_input("run");
    f.view.simulate_keystrokes("enter");
    f.wait("session-cancel");
    for (selector, text) in [("session-queue", "later"), ("session-interrupt", "now")] {
        f.click("session-composer");
        f.view.simulate_input(text);
        f.wait(selector);
        f.click(selector);
        f.wait("queued-prompt");
        f.wait_until("follow-up accepted", |f| {
            f.root_shell.read_with(&f.view, |shell, _| {
                shell.workspace_shell.sessions.draft_text(&f.session_id) == Some("")
            })
        });
    }
    let calls = f.client.session_prompt_calls();
    assert_eq!(calls.len(), 3);
    assert_eq!(serde_json::to_value(&calls[1]).unwrap()["mode"], "queue");
    assert_eq!(
        serde_json::to_value(&calls[2]).unwrap()["mode"],
        "interrupt"
    );
}

#[gpui::test]
async fn queued_failure_moves_from_composer_to_timeline(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    f.open_session();
    f.click("session-composer");
    f.view.simulate_input("run");
    f.view.simulate_keystrokes("enter");
    f.wait("session-cancel");
    f.click("session-composer");
    f.view.simulate_input("retry this");
    f.click("session-queue");
    f.wait("queued-prompt");
    let prompt = f.client.session_prompt_calls().pop().unwrap();
    f.emit(
        2,
        SessionEventKind::QueuedPromptFailed {
            text: prompt.text,
            prompt_id: prompt.prompt_id,
        },
    );
    f.wait("session-queued-failure-2");
    assert!(f.view.drawn_bounds("queued-prompt").is_none());
}

#[gpui::test]
async fn composer_image_preview_and_removal(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("screen.png");
    let saved = path.clone();
    f.runtime.block_on(async {
        tokio::task::spawn_blocking(move || std::fs::write(saved, base64::Engine::decode(&base64::engine::general_purpose::STANDARD,"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=").unwrap())).await
    }).unwrap().unwrap();
    f.open_session();
    f.click("session-composer");
    f.view.simulate_input("review");
    f.click("session-attach");
    f.view
        .platform()
        .simulate_path_prompt_response(move |_| Some(vec![path]));
    f.wait("session-image-preview");
    f.click("session-attached");
    f.wait("session-attach");
    f.click("session-composer");
    f.view.simulate_keystrokes("enter");
    f.wait_until("text only", |f| !f.client.session_prompt_calls().is_empty());
    assert_eq!(f.client.session_prompt_calls()[0].text, "review");
}

#[gpui::test]
async fn steer_composer_sends_without_queueing(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    f.client.set_steering(&f.session_id);
    f.open_session();
    f.click("session-composer");
    f.view.simulate_input("run");
    f.press_enter();
    f.wait("session-cancel");
    f.click("session-composer");
    f.view.simulate_input("adjust");
    f.click("session-steer");
    f.wait_until("steer accepted", |f| {
        f.root_shell.read_with(&f.view, |shell, _| {
            shell.workspace_shell.sessions.draft_text(&f.session_id) == Some("")
        })
    });
    let calls = f.client.session_prompt_calls();
    assert_eq!(calls[1].mode, zaino_protocol::PromptMode::Steer);
    assert_eq!(calls[1].text, "adjust");
    assert!(f.view.drawn_bounds("queued-prompt").is_none());
}

#[gpui::test]
async fn steer_hidden_when_unsupported(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    f.open_session();
    f.click("session-composer");
    f.view.simulate_input("run");
    f.press_enter();
    f.wait("session-cancel");
    f.click("session-composer");
    f.view.simulate_input("adjust");
    f.wait("session-queue");
    assert!(f.view.drawn_bounds("session-steer").is_none());
}

#[gpui::test]
async fn steer_refusal_keeps_draft(app: &mut TestAppContext) {
    let mut f = Fixture::new(app).await.unwrap();
    f.client.set_steering(&f.session_id);
    f.open_session();
    f.click("session-composer");
    f.view.simulate_input("run");
    f.press_enter();
    f.wait("session-cancel");
    let hold = f.client.hold_session_prompt();
    f.click("session-composer");
    f.view.simulate_input("adjust");
    f.click("session-steer");
    hold.send(Err(crate::daemon_client::DaemonClientError::Rpc {
        code: -32000,
        message: "Harness did not confirm steering the running turn".to_owned(),
        data: None,
    }))
    .unwrap();
    f.wait_until("steer refusal settled", |f| {
        toast_ends_with(f, "Harness did not confirm steering the running turn")
    });
    let draft = f.root_shell.read_with(&f.view, |shell, _| {
        shell
            .workspace_shell
            .sessions
            .draft_text(&f.session_id)
            .map(str::to_owned)
    });
    assert_eq!(draft.as_deref(), Some("adjust"));
    assert!(f.view.drawn_bounds("queued-prompt").is_none());
}

#[gpui::test]
async fn steer_hidden_with_image_attachment_and_shown_with_text_attachment(
    app: &mut TestAppContext,
) {
    let mut f = Fixture::new(app).await.unwrap();
    f.client.set_steering(&f.session_id);
    let dir = tempfile::tempdir().unwrap();
    let img_path = dir.path().join("screen.png");
    let txt_path = dir.path().join("notes.txt");
    let saved_img = img_path.clone();
    let saved_txt = txt_path.clone();
    f.runtime
        .block_on(async {
            tokio::task::spawn_blocking(move || {
                let bytes = base64::Engine::decode(
                    &base64::engine::general_purpose::STANDARD,
                    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=",
                )
                .unwrap();
                std::fs::write(saved_img, bytes).unwrap();
                std::fs::write(saved_txt, "hello").unwrap();
            })
            .await
        })
        .unwrap();
    f.open_session();
    f.click("session-composer");
    f.view.simulate_input("run");
    f.press_enter();
    f.wait("session-cancel");
    f.click("session-composer");
    f.view.simulate_input("adjust");
    f.wait("session-steer");

    f.click("session-attach");
    f.view
        .platform()
        .simulate_path_prompt_response(move |_| Some(vec![img_path]));
    f.wait("session-image-preview");
    f.wait("session-queue");
    assert!(f.view.drawn_bounds("session-steer").is_none());
    f.root_shell.read_with(&f.view, |shell, _| {
        assert_eq!(
            shell.workspace_shell.sessions.draft_text(&f.session_id),
            Some("adjust")
        );
    });

    f.click("session-attached");
    f.wait("session-attach");
    f.click("session-attach");
    f.view
        .platform()
        .simulate_path_prompt_response(move |_| Some(vec![txt_path]));
    f.wait("session-attached");
    f.wait("session-steer");
    let hold = f.client.hold_session_prompt();
    f.click("session-steer");
    hold.send(Err(crate::daemon_client::DaemonClientError::Rpc {
        code: -32000,
        message: "Invalid attachment".to_owned(),
        data: None,
    }))
    .unwrap();
    f.wait_until("attachment refusal", |f| {
        toast_ends_with(f, "Invalid attachment")
    });
    f.wait("session-attached");
    f.root_shell.read_with(&f.view, |shell, _| {
        assert_eq!(
            shell.workspace_shell.sessions.draft_text(&f.session_id),
            Some("adjust")
        );
    });
}

#[gpui::test]
async fn event_before_response_with_attachment_clears_draft_without_queued_row(
    app: &mut TestAppContext,
) {
    let mut f = Fixture::new(app).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    let saved = path.clone();
    f.runtime
        .block_on(async {
            tokio::task::spawn_blocking(move || std::fs::write(saved, "hello")).await
        })
        .unwrap()
        .unwrap();
    f.open_session();
    f.click("session-composer");
    f.view.simulate_input("run");
    f.press_enter();
    f.wait("session-cancel");

    f.click("session-attach");
    f.view
        .platform()
        .simulate_path_prompt_response(move |_| Some(vec![path]));
    f.wait("session-attached");
    f.click("session-composer");
    f.view.simulate_input("review");
    f.wait("session-queue");

    let hold = f.client.hold_session_prompt();
    f.click("session-queue");
    f.wait_until("queued prompt sent", |f| {
        f.client.session_prompt_calls().len() == 2
    });
    let prompt = f.client.session_prompt_calls().pop().unwrap();
    assert_eq!(prompt.text, "review");
    assert_eq!(prompt.attachments[0].name, "notes.md");
    f.emit(
        2,
        SessionEventKind::PromptSubmitted {
            text: "review\n\nAttached file: notes.md".to_owned(),
            prompt_id: prompt.prompt_id.clone(),
        },
    );
    f.wait("session-user-2");

    let session = f
        .client
        .session_subscribe(zaino_protocol::SessionSubscribeParams {
            session_id: f.session_id.clone(),
            after_seq: None,
        })
        .await
        .unwrap()
        .session;
    hold.send(Ok(zaino_protocol::SessionPromptResult { session }))
        .unwrap();
    f.wait_until("draft cleared after event-before-response", |f| {
        f.root_shell.read_with(&f.view, |shell, _| {
            shell.workspace_shell.sessions.draft_text(&f.session_id) == Some("")
        })
    });
    assert!(f.view.drawn_bounds("session-attach").is_some());
    assert!(f.view.drawn_bounds("queued-prompt").is_none());
}

#[gpui::test]
async fn delivery_unknown_with_attachment_clears_on_late_prompt_submitted(
    app: &mut TestAppContext,
) {
    let mut f = Fixture::new(app).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    let saved = path.clone();
    f.runtime
        .block_on(async {
            tokio::task::spawn_blocking(move || std::fs::write(saved, "hello")).await
        })
        .unwrap()
        .unwrap();
    f.open_session();
    f.click("session-attach");
    f.view
        .platform()
        .simulate_path_prompt_response(move |_| Some(vec![path]));
    f.wait("session-attached");
    f.click("session-composer");
    f.view.simulate_input("review");

    let hold = f.client.hold_session_prompt();
    f.press_enter();
    f.wait_until("prompt sent", |f| {
        !f.client.session_prompt_calls().is_empty()
    });
    let prompt = f.client.session_prompt_calls().pop().unwrap();
    assert_eq!(prompt.text, "review");
    assert_eq!(prompt.attachments[0].name, "notes.md");
    hold.send(Err(crate::daemon_client::DaemonClientError::Timeout {
        operation: "session.prompt".to_owned(),
    }))
    .unwrap();
    f.wait_until("timeout toast shown", |f| {
        toast_ends_with(
            f,
            zaino_protocol::method_rule("session.prompt")
                .unwrap()
                .repeat
                .timeout_message(),
        )
    });

    f.emit(
        1,
        SessionEventKind::PromptSubmitted {
            text: "review\n\nAttached file: notes.md".to_owned(),
            prompt_id: None,
        },
    );
    f.wait_until("late event clears draft with attachment", |f| {
        f.root_shell.read_with(&f.view, |shell, _| {
            shell.workspace_shell.sessions.draft_text(&f.session_id) == Some("")
        })
    });
    assert!(f.view.drawn_bounds("session-attach").is_some());
}
