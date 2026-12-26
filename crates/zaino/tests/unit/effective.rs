use zaino_protocol::{
    ConfigCategoryKind, ConfigListResult, DirectoriesSuggestResult, DirectoryOrigin,
    EffectiveComputeResult, EffectiveConfigRowDto, HarnessKind, ItemSourceDto, LoadTimingKind,
    StoreEntrySummary, SuggestedDirectory, TokenEstimateDto,
};

use super::{
    BarCategory, EffectiveModel, EffectiveState, ImportConfirmationKind, RoleChoice, RowAction,
    SourceKind, import_params, row_action, source_kind, source_note_color, source_pill, token_hint,
    token_label,
};
use crate::daemon_client::{DaemonClient, MockDaemonClient};
use crate::theme::colors;

fn zaino_row(
    name: &str,
    path: &str,
    category: ConfigCategoryKind,
    timing: LoadTimingKind,
    tokens: usize,
    overridden: bool,
    drifted: bool,
) -> EffectiveConfigRowDto {
    EffectiveConfigRowDto {
        name: name.to_owned(),
        path: path.to_owned(),
        category,
        timing,
        source: ItemSourceDto::Zaino {
            store_path: path.to_owned(),
            drifted,
            overridden_by_project: overridden,
        },
        tokens: TokenEstimateDto::Exact { tokens },
    }
}

fn project_row(
    name: &str,
    path: &str,
    category: ConfigCategoryKind,
    timing: LoadTimingKind,
    tokens: usize,
) -> EffectiveConfigRowDto {
    EffectiveConfigRowDto {
        name: name.to_owned(),
        path: path.to_owned(),
        category,
        timing,
        source: ItemSourceDto::Project,
        tokens: TokenEstimateDto::Exact { tokens },
    }
}

fn unmanaged_row(
    name: &str,
    path: &str,
    category: ConfigCategoryKind,
    timing: LoadTimingKind,
    tokens: usize,
) -> EffectiveConfigRowDto {
    EffectiveConfigRowDto {
        name: name.to_owned(),
        path: path.to_owned(),
        category,
        timing,
        source: ItemSourceDto::Unmanaged,
        tokens: TokenEstimateDto::Exact { tokens },
    }
}

fn leak_row(name: &str, hint: &str) -> EffectiveConfigRowDto {
    EffectiveConfigRowDto {
        name: name.to_owned(),
        path: "/home/user/.claude/CLAUDE.md".to_owned(),
        category: ConfigCategoryKind::Rules,
        timing: LoadTimingKind::AtStart,
        source: ItemSourceDto::Leak {
            reason: "~/.claude is a parent directory".to_owned(),
            hint: hint.to_owned(),
        },
        tokens: TokenEstimateDto::Exact { tokens: 0 },
    }
}

fn result(dir: &str, rows: Vec<EffectiveConfigRowDto>) -> EffectiveComputeResult {
    EffectiveComputeResult {
        dir: dir.to_owned(),
        harness: HarnessKind::Claude,
        machine: "laptop".to_owned(),
        role_id: None,
        role_name: None,
        policy_id: None,
        harness_installed: true,
        directory_issue: None,
        total_at_start_tokens: 0,
        rows,
        warnings: Vec::new(),
    }
}

fn suggestion(path: &str, name: &str, origin: DirectoryOrigin) -> SuggestedDirectory {
    SuggestedDirectory {
        path: path.to_owned(),
        name: name.to_owned(),
        origin,
    }
}

#[test]
fn empty_directory_keeps_the_first_open_state_and_recent_suggestions() {
    let mut model = EffectiveModel::new();
    model.set_suggestions(vec![
        suggestion("/home/me/work", "work", DirectoryOrigin::Recent),
        suggestion("/home/me/site", "site", DirectoryOrigin::GitRepo),
    ]);

    assert_eq!(model.state(), EffectiveState::Empty);
    assert!(model.begin_compute().is_none());
    assert_eq!(model.visible_suggestions().len(), 2);
    assert_eq!(
        super::suggestion_origin_label(model.visible_suggestions()[1].origin),
        "repo"
    );
}

#[test]
fn suggestions_filter_by_path_and_name_and_keyboard_navigation_wraps() {
    let mut model = EffectiveModel::new();
    model.set_suggestions(vec![
        suggestion("/home/me/work", "work", DirectoryOrigin::Recent),
        suggestion("/home/me/site", "site", DirectoryOrigin::GitRepo),
        suggestion("/home/me/blog", "blog", DirectoryOrigin::GitRepo),
    ]);

    model.set_dir("work");
    assert_eq!(model.visible_suggestions().len(), 1);

    model.set_dir("home");
    assert_eq!(model.visible_suggestions().len(), 3);
    model.open_suggestions();
    assert_eq!(model.suggestion_index(), None);
    assert!(model.accept_suggestion().is_none());
    model.move_suggestion(1);
    assert_eq!(model.suggestion_index(), Some(0));
    model.move_suggestion(-1);
    assert_eq!(model.suggestion_index(), Some(2));
    model.move_suggestion(1);
    assert_eq!(model.suggestion_index(), Some(0));
}

#[test]
fn accepting_a_suggestion_sets_the_directory_and_closes_the_popover() {
    let mut model = EffectiveModel::new();
    model.set_suggestions(vec![
        suggestion("/home/me/work", "work", DirectoryOrigin::Recent),
        suggestion("/home/me/site", "site", DirectoryOrigin::GitRepo),
    ]);
    model.open_suggestions();
    model.move_suggestion(1);
    model.move_suggestion(1);

    assert_eq!(model.accept_suggestion().as_deref(), Some("/home/me/site"));
    assert_eq!(model.dir(), "/home/me/site");
    assert!(!model.suggestions_open());
}

#[test]
fn compute_params_follow_the_selected_harness_and_role() {
    let mut model = EffectiveModel::new();
    model.set_dir("/home/me/site");
    model.set_harness(HarnessKind::Agy);
    let role = RoleChoice {
        id: "reviewer".to_owned(),
        name: "Reviewer".to_owned(),
    };
    assert!(model.set_role(Some(role)));

    let params = model.begin_compute().expect("params");
    assert_eq!(params.dir, "/home/me/site");
    assert_eq!(params.harness, HarnessKind::Agy);
    assert_eq!(params.role.as_deref(), Some("reviewer"));
    assert!(!params.probe_project_mcp);
}

#[test]
fn rows_are_grouped_by_timing_and_only_at_start_tokens_fill_the_bar() {
    let mut model = EffectiveModel::new();
    model.set_dir("/home/me/site");
    let generation = model.generation();
    let mut computed = result(
        "/home/me/site",
        vec![
            zaino_row(
                "style",
                "rules/style.md",
                ConfigCategoryKind::Rules,
                LoadTimingKind::AtStart,
                120,
                false,
                false,
            ),
            zaino_row(
                "tdd",
                "skills/tdd.md",
                ConfigCategoryKind::Skills,
                LoadTimingKind::AtStart,
                300,
                false,
                false,
            ),
            project_row(
                "project-rule",
                "/home/me/site/CLAUDE.md",
                ConfigCategoryKind::Rules,
                LoadTimingKind::AtStart,
                40,
            ),
            zaino_row(
                "deep",
                "skills/deep.md",
                ConfigCategoryKind::Skills,
                LoadTimingKind::OnDemand,
                900,
                false,
                false,
            ),
        ],
    );
    computed.total_at_start_tokens = 460;
    assert!(model.apply_compute(generation, computed));

    assert_eq!(model.at_start_rows().count(), 3);
    assert_eq!(model.on_demand_rows().count(), 1);
    assert_eq!(model.at_start_tokens(), 460);
    let totals = model.category_totals();
    assert_eq!(
        totals[0],
        super::CategoryTotal {
            category: BarCategory::Skills,
            tokens: 300
        }
    );
    assert_eq!(
        totals[2],
        super::CategoryTotal {
            category: BarCategory::Rules,
            tokens: 160
        }
    );
    assert_eq!(totals[1].tokens, 0);
}

#[test]
fn unknown_tokens_show_a_hint_and_count_as_zero() {
    let mut row = zaino_row(
        "github",
        "mcp/github.toml",
        ConfigCategoryKind::Mcp,
        LoadTimingKind::AtStart,
        0,
        false,
        false,
    );
    row.tokens = TokenEstimateDto::Unknown {
        hint: "server did not respond".to_owned(),
    };
    assert_eq!(token_label(&row), "≈?");
    assert_eq!(token_hint(&row), Some("server did not respond"));

    let large = zaino_row(
        "style",
        "rules/style.md",
        ConfigCategoryKind::Rules,
        LoadTimingKind::AtStart,
        1234,
        false,
        false,
    );
    assert_eq!(token_label(&large), "≈1,234");

    let mut model = EffectiveModel::new();
    model.set_dir("/home/me/site");
    let mut computed = result("/home/me/site", vec![row]);
    computed.total_at_start_tokens = 0;
    assert!(model.apply_compute(model.generation(), computed));
    assert_eq!(model.category_totals()[1].tokens, 0);
}

#[test]
fn overridden_store_rows_expose_the_project_indicator_and_open_in_files() {
    let row = zaino_row(
        "style",
        "rules/style.md",
        ConfigCategoryKind::Rules,
        LoadTimingKind::AtStart,
        20,
        true,
        true,
    );
    assert_eq!(
        source_kind(&row),
        SourceKind::Zaino {
            store_path: "rules/style.md".to_owned(),
            drifted: true,
            overridden: true,
        }
    );
    assert_eq!(
        row_action(&row),
        Some(RowAction::OpenInFiles {
            store_path: "rules/style.md".to_owned(),
        })
    );
}

#[test]
fn project_rows_open_in_editor_and_unmanaged_rows_let_the_daemon_pick_import_paths() {
    let project = project_row(
        "CLAUDE.md",
        "/home/me/site/CLAUDE.md",
        ConfigCategoryKind::Rules,
        LoadTimingKind::AtStart,
        10,
    );
    assert_eq!(
        row_action(&project),
        Some(RowAction::OpenInEditor {
            path: "/home/me/site/CLAUDE.md".to_owned(),
        })
    );

    let skill = unmanaged_row(
        "tdd",
        "/home/me/site/.claude/skills/tdd/SKILL.md",
        ConfigCategoryKind::Skills,
        LoadTimingKind::OnDemand,
        10,
    );
    assert_eq!(
        import_params(&skill),
        Some(zaino_protocol::ConfigImportFileParams {
            source_path: "/home/me/site/.claude/skills/tdd/SKILL.md".to_owned(),
            store_path: None,
            overwrite: false,
            confirmed_paths: Vec::new(),
            confirmed_preview: None,
        })
    );
    assert_eq!(
        row_action(&skill),
        Some(RowAction::Import {
            source_path: "/home/me/site/.claude/skills/tdd/SKILL.md".to_owned(),
        })
    );

    let policy = unmanaged_row(
        "settings",
        "/home/me/site/.claude/settings.json",
        ConfigCategoryKind::Policy,
        LoadTimingKind::AtStart,
        10,
    );
    assert_eq!(
        import_params(&policy).map(|params| params.store_path),
        Some(None)
    );

    let random = unmanaged_row(
        "notes",
        "/home/me/site/notes.txt",
        ConfigCategoryKind::Rules,
        LoadTimingKind::AtStart,
        10,
    );
    assert!(import_params(&random).is_none());
    assert!(row_action(&random).is_none());
}

#[test]
fn overridden_zaino_pill_is_marked_and_leak_note_is_muted() {
    let row = zaino_row(
        "style",
        "rules/style.md",
        ConfigCategoryKind::Rules,
        LoadTimingKind::AtStart,
        20,
        true,
        false,
    );
    let pill = source_pill(&source_kind(&row));
    assert!(
        pill.label.contains("overridden"),
        "overridden Zaino pill must be marked, got {:?}",
        pill.label
    );
    assert_eq!(pill.foreground, colors::TEXT_2);
    assert_eq!(pill.background, colors::BG_HOVER);

    let leak = leak_row("claude-root", "Move the file into the project.");
    let kind = source_kind(&leak);
    assert_eq!(source_note_color(&kind), Some(colors::TEXT_MUTED));
    assert_eq!(source_pill(&kind).label, "Leak");
}

#[test]
fn leak_rows_have_no_action_and_expose_the_explanation() {
    let row = leak_row("claude-root", "Move the file into the project.");
    assert!(row_action(&row).is_none());
    assert_eq!(
        source_kind(&row),
        SourceKind::Leak {
            reason: "~/.claude is a parent directory".to_owned(),
            hint: "Move the file into the project.".to_owned(),
        }
    );
}

#[test]
fn stale_results_are_dropped_by_the_generation_counter() {
    let mut model = EffectiveModel::new();
    model.set_dir("/home/me/site");
    let first = model.generation();
    model.set_harness(HarnessKind::Agy);
    let second = model.begin_compute().expect("params");

    assert!(!model.apply_compute(first, result("/home/me/site", Vec::new())));
    let mut fresh = result("/home/me/site", Vec::new());
    fresh.harness = HarnessKind::Agy;
    assert!(model.apply_compute(model.generation(), fresh));
    assert_eq!(model.result().map(|r| r.harness), Some(HarnessKind::Agy));
    assert_eq!(second.harness, HarnessKind::Agy);
}

#[test]
fn invalidate_clears_finished_feedback_but_keeps_a_busy_action() {
    let mut model = EffectiveModel::new();
    model.set_dir("/home/me/site");
    model.finish_action("Imported");
    model.set_dir("/home/me/other");
    assert!(model.action().message.is_none());
    assert!(model.action().error.is_none());

    model.begin_action();
    model.set_dir("/home/me/third");
    assert!(model.action().busy);
}

#[test]
fn destination_exists_import_requests_overwrite_and_can_be_cancelled() {
    let mut model = EffectiveModel::new();
    model.set_dir("/home/me/site");
    let generation = model.generation();
    assert!(model.fail_import_confirmation(
        generation,
        "/home/me/site/.claude/settings.json",
        vec![
            "settings.toml".to_owned(),
            "policies/imported.toml".to_owned(),
        ],
        ImportConfirmationKind::DestinationExists,
        "preview-id".to_owned(),
    ));

    let pending = model.pending_import().expect("pending import");
    assert_eq!(pending.generation, generation);
    assert_eq!(pending.source_path, "/home/me/site/.claude/settings.json");
    assert_eq!(pending.store_paths.len(), 2);
    assert_eq!(pending.kind, ImportConfirmationKind::DestinationExists);
    assert!(!model.action().busy);

    let params = model.request_overwrite_import().expect("overwrite params");
    assert_eq!(params.source_path, "/home/me/site/.claude/settings.json");
    assert_eq!(params.store_path, None);
    assert!(params.overwrite);
    assert_eq!(params.confirmed_preview.as_deref(), Some("preview-id"));
    assert_eq!(
        params.confirmed_paths,
        vec![
            "settings.toml".to_owned(),
            "policies/imported.toml".to_owned()
        ]
    );
    assert!(model.pending_import().is_none());
}

#[test]
fn cancelling_an_overwrite_import_clears_the_prompt() {
    let mut model = EffectiveModel::new();
    model.set_dir("/home/me/site");
    let generation = model.generation();
    assert!(model.fail_import_confirmation(
        generation,
        "/home/me/site/.claude/settings.json",
        vec!["settings.toml".to_owned()],
        ImportConfirmationKind::DestinationExists,
        "preview-id".to_owned(),
    ));
    model.cancel_pending_import();
    assert!(model.pending_import().is_none());
    assert!(model.action().error.is_none());
}

#[test]
fn stale_destination_exists_replies_are_dropped() {
    let mut model = EffectiveModel::new();
    model.set_dir("/home/me/site");
    let generation = model.generation();
    model.set_harness(HarnessKind::Agy);

    assert!(!model.fail_import_confirmation(
        generation,
        "/home/me/site/.claude/settings.json",
        vec!["settings.toml".to_owned()],
        ImportConfirmationKind::UnconfirmedChanges,
        "preview-id".to_owned(),
    ));
    assert!(model.pending_import().is_none());
}

#[test]
fn stale_failures_are_dropped_by_the_generation_counter() {
    let mut model = EffectiveModel::new();
    model.set_dir("/home/me/site");
    let first = model.generation();
    model.set_harness(HarnessKind::Agy);

    assert!(!model.fail_compute(first, "old request failed"));
    assert_eq!(model.state(), EffectiveState::Idle);
}

#[test]
fn fresh_failure_sets_the_error_state_for_retry() {
    let mut model = EffectiveModel::new();
    model.set_dir("/home/me/site");
    let generation = model.generation();

    assert!(model.fail_compute(generation, "Daemon offline"));
    assert_eq!(
        model.state(),
        EffectiveState::Error("Daemon offline".to_owned())
    );
}

#[test]
fn begin_compute_keeps_the_old_result_while_reloading() {
    let mut model = EffectiveModel::new();
    model.set_dir("/home/me/site");
    let generation = model.generation();
    assert!(model.apply_compute(generation, result("/home/me/site", Vec::new())));

    assert!(model.begin_compute().is_some());
    assert!(model.result().is_some());
    assert_eq!(model.state(), EffectiveState::Ready);
    assert_eq!(model.generation(), generation.wrapping_add(1));
}

#[test]
fn harness_and_role_changes_clear_the_previous_result() {
    let mut model = EffectiveModel::new();
    model.set_dir("/home/me/site");
    let generation = model.generation();
    assert!(model.apply_compute(generation, result("/home/me/site", Vec::new())));
    assert!(model.result().is_some());

    assert!(model.set_harness(HarnessKind::Agy));
    assert!(model.result().is_none());
    assert_eq!(model.state(), EffectiveState::Idle);

    assert!(model.apply_compute(model.generation(), result("/home/me/site", Vec::new())));
    assert!(model.set_role(Some(RoleChoice {
        id: "reviewer".to_owned(),
        name: "Reviewer".to_owned(),
    })));
    assert!(model.result().is_none());
}

#[test]
fn directory_issue_and_harness_notice_are_exposed() {
    let mut model = EffectiveModel::new();
    model.set_dir("/home/me/missing");
    let generation = model.generation();
    let mut computed = result("/home/me/missing", Vec::new());
    computed.directory_issue = Some("directory does not exist".to_owned());
    computed.harness_installed = false;
    computed.warnings = vec![
        "Claude Code is not installed on this Machine. This is what it would load.".to_owned(),
    ];
    assert!(model.apply_compute(generation, computed));

    assert_eq!(
        model.state(),
        EffectiveState::DirectoryIssue("directory does not exist".to_owned())
    );
    assert_eq!(
        model.notices().collect::<Vec<_>>(),
        vec!["Claude Code is not installed on this Machine. This is what it would load."]
    );
}

#[test]
fn notices_come_from_the_server_result() {
    let mut model = EffectiveModel::new();
    model.set_dir("/home/me/site");
    let generation = model.generation();
    let mut computed = result("/home/me/site", Vec::new());
    computed.warnings = vec![
            "Preview. Today the Machine Role `planner` loads. From Phase 2, Sessions with this Role load this."
                .to_owned(),
        ];
    assert!(model.apply_compute(generation, computed));

    assert!(
        model
            .notices()
            .any(|notice| notice.contains("Machine Role `planner`"))
    );
    assert!(
        !model
            .notices()
            .any(|notice| notice.contains("Today the Default loads")),
        "the Client must not invent a preview notice"
    );
}

#[test]
fn machine_role_is_labelled_from_the_result() {
    let mut model = EffectiveModel::new();
    model.set_dir("/home/me/site");
    assert_eq!(model.role_label(), "Default");
    assert!(model.is_default_active());

    let generation = model.generation();
    let mut computed = result("/home/me/site", Vec::new());
    computed.role_id = Some("planner".to_owned());
    computed.role_name = Some("Planner".to_owned());
    assert!(model.apply_compute(generation, computed));

    assert!(!model.explicit_default());
    assert_eq!(model.role_label(), "Machine Role: planner");
    assert!(!model.is_default_active());
}

#[test]
fn previewing_default_under_a_machine_role_sends_the_explicit_default() {
    let mut model = EffectiveModel::new();
    model.set_dir("/home/me/site");
    let generation = model.generation();
    let mut computed = result("/home/me/site", Vec::new());
    computed.role_id = Some("planner".to_owned());
    computed.role_name = Some("Planner".to_owned());
    assert!(model.apply_compute(generation, computed));
    assert_eq!(model.role_label(), "Machine Role: planner");

    assert!(model.set_role(None));
    assert!(model.explicit_default());
    assert_eq!(model.role_label(), "Default");
    let params = model.begin_compute().expect("params");
    assert_eq!(params.role.as_deref(), Some("Default"));
}

#[test]
fn the_machine_role_row_is_active_without_an_explicit_selection() {
    let mut model = EffectiveModel::new();
    model.set_dir("/home/me/site");
    let planner = RoleChoice {
        id: "planner".to_owned(),
        name: "Planner".to_owned(),
    };
    let reviewer = RoleChoice {
        id: "reviewer".to_owned(),
        name: "Reviewer".to_owned(),
    };

    let generation = model.generation();
    let mut computed = result("/home/me/site", Vec::new());
    computed.role_id = Some("planner".to_owned());
    computed.role_name = Some("Planner".to_owned());
    assert!(model.apply_compute(generation, computed));

    assert!(model.is_role_active(&planner));
    assert!(!model.is_role_active(&reviewer));

    assert!(model.set_role(Some(reviewer.clone())));
    assert!(!model.is_role_active(&planner));
    assert!(model.is_role_active(&reviewer));
}

#[test]
fn roles_from_config_list_drop_a_selection_that_disappeared() {
    let mut model = EffectiveModel::new();
    model.set_role(Some(RoleChoice {
        id: "reviewer".to_owned(),
        name: "Reviewer".to_owned(),
    }));
    model.set_roles_from_config_list(&ConfigListResult {
        entries: vec![
            StoreEntrySummary {
                path: "roles/reviewer.toml".to_owned(),
                category: ConfigCategoryKind::Roles,
                name: "Reviewer".to_owned(),
                approx_tokens: None,
                drifted: false,
                native_path: None,
                one_to_one: false,
                adopt_into_source: false,
            },
            StoreEntrySummary {
                path: "roles/planner.toml".to_owned(),
                category: ConfigCategoryKind::Roles,
                name: "Planner".to_owned(),
                approx_tokens: None,
                drifted: false,
                native_path: None,
                one_to_one: false,
                adopt_into_source: false,
            },
        ],
    });
    assert_eq!(model.roles().len(), 2);
    assert_eq!(model.role().map(|role| role.id.as_str()), Some("reviewer"));

    model.set_roles_from_config_list(&ConfigListResult {
        entries: vec![StoreEntrySummary {
            path: "roles/planner.toml".to_owned(),
            category: ConfigCategoryKind::Roles,
            name: "Planner".to_owned(),
            approx_tokens: None,
            drifted: false,
            native_path: None,
            one_to_one: false,
            adopt_into_source: false,
        }],
    });
    assert!(model.role().is_none());
}

#[tokio::test]
async fn model_applies_effective_compute_from_the_mock_daemon() {
    let mock = MockDaemonClient::new();
    let mut computed = result(
        "/home/me/site",
        vec![zaino_row(
            "style",
            "rules/style.md",
            ConfigCategoryKind::Rules,
            LoadTimingKind::AtStart,
            120,
            false,
            false,
        )],
    );
    computed.total_at_start_tokens = 120;
    mock.set_effective_result(computed);

    let mut model = EffectiveModel::new();
    model.set_dir("/home/me/site");
    let params = model.begin_compute().expect("params");
    let generation = model.generation();
    let computed = mock.effective_compute(params).await.expect("result");
    assert!(model.apply_compute(generation, computed));

    assert_eq!(model.state(), EffectiveState::Ready);
    assert_eq!(model.at_start_tokens(), 120);
    assert_eq!(model.at_start_rows().count(), 1);
    assert_eq!(mock.effective_calls().len(), 1);
    assert_eq!(mock.effective_calls()[0].dir, "/home/me/site");
}

#[tokio::test]
async fn suggestions_load_from_the_mock_daemon() {
    let mock = MockDaemonClient::new();
    mock.set_suggestions(DirectoriesSuggestResult {
        directories: vec![
            suggestion("/home/me/work", "work", DirectoryOrigin::Recent),
            suggestion("/home/me/site", "site", DirectoryOrigin::GitRepo),
        ],
    });

    let mut model = EffectiveModel::new();
    let result = mock
        .directories_suggest(zaino_protocol::DirectoriesSuggestParams::default())
        .await
        .expect("suggestions");
    model.set_suggestions(result.directories);

    assert_eq!(mock.suggest_count(), 1);
    assert_eq!(model.visible_suggestions().len(), 2);
    assert_eq!(
        model.visible_suggestions()[0].origin,
        DirectoryOrigin::Recent
    );
}

#[tokio::test]
async fn import_action_sends_config_import_file_to_the_mock_daemon() {
    let mock = MockDaemonClient::new();
    mock.set_import_result(zaino_protocol::ConfigImportFileResult {
        store_path: "rules/notes.md".to_owned(),
        bytes_written: 12,
        skipped_secret_count: 0,
    });
    let row = unmanaged_row(
        "notes",
        "/home/me/site/.claude/rules/notes.md",
        ConfigCategoryKind::Rules,
        LoadTimingKind::AtStart,
        20,
    );
    let params = import_params(&row).expect("import params");
    let result = mock
        .config_import_file(params)
        .await
        .expect("import result");

    assert_eq!(result.store_path, "rules/notes.md");
    assert_eq!(mock.import_calls().len(), 1);
    assert_eq!(
        mock.import_calls()[0].source_path,
        "/home/me/site/.claude/rules/notes.md"
    );
    assert_eq!(mock.import_calls()[0].store_path, None);
}
