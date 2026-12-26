use std::sync::Arc;

use zaino_protocol::{
    ConfigAdoptParams, ConfigCategoryKind, ConfigListResult, ConfigRegenerateParams,
    StoreEntrySummary,
};

use super::cache::parse_file_for_path;
use super::{FilesAction, FilesModel, LoadStatus, MarkdownBlock};

fn entry(
    path: &str,
    category: ConfigCategoryKind,
    tokens: Option<usize>,
    drifted: bool,
) -> StoreEntrySummary {
    StoreEntrySummary {
        path: path.to_owned(),
        category,
        name: path.rsplit('/').next().unwrap_or(path).to_owned(),
        approx_tokens: tokens,
        drifted,
        native_path: drifted.then(|| format!("/home/user/.claude/{path}")),
        one_to_one: drifted,
        adopt_into_source: drifted,
    }
}

fn list(entries: Vec<StoreEntrySummary>) -> ConfigListResult {
    ConfigListResult { entries }
}

#[test]
fn file_list_sorts_rows_and_exposes_drift_and_token_labels() {
    let mut model = FilesModel::new();
    model.set_entries(list(vec![
        entry("skills/tdd.md", ConfigCategoryKind::Skills, Some(120), true),
        entry("rules/style.md", ConfigCategoryKind::Rules, Some(42), false),
    ]));

    let paths: Vec<_> = model
        .entries()
        .iter()
        .map(|row| row.path.as_str())
        .collect();
    assert_eq!(paths, ["rules/style.md", "skills/tdd.md"]);
    assert_eq!(model.drift_count(), 1);
    assert_eq!(model.entries()[0].token_label().as_deref(), Some("≈42"));
    assert!(model.entries()[1].drifted);
    assert_eq!(
        model.entries()[1].native_path.as_deref(),
        Some("/home/user/.claude/skills/tdd.md")
    );
}

#[test]
fn token_label_uses_thousands_separators() {
    let mut model = FilesModel::new();
    model.set_entries(list(vec![entry(
        "skills/large.md",
        ConfigCategoryKind::Skills,
        Some(1234),
        false,
    )]));
    assert_eq!(model.entries()[0].token_label().as_deref(), Some("≈1,234"));
}

#[test]
fn refresh_keeps_a_valid_selection_and_drops_a_missing_one() {
    let mut model = FilesModel::new();
    model.set_entries_and_pick(list(vec![
        entry("rules/a.md", ConfigCategoryKind::Rules, None, false),
        entry("rules/b.md", ConfigCategoryKind::Rules, None, false),
    ]));
    assert_eq!(model.selected_path(), Some("rules/a.md"));
    assert!(model.select("rules/b.md"));

    model.set_entries_and_pick(list(vec![
        entry("rules/b.md", ConfigCategoryKind::Rules, None, false),
        entry("rules/c.md", ConfigCategoryKind::Rules, None, false),
    ]));
    assert_eq!(model.selected_path(), Some("rules/b.md"));

    model.set_entries_and_pick(list(vec![entry(
        "rules/c.md",
        ConfigCategoryKind::Rules,
        None,
        false,
    )]));
    assert_eq!(model.selected_path(), Some("rules/c.md"));
    assert!(!model.select("rules/missing.md"));
}

#[test]
fn drift_actions_build_rpc_params_only_for_drifted_rows() {
    let mut model = FilesModel::new();
    model.set_entries_and_pick(list(vec![
        entry("rules/clean.md", ConfigCategoryKind::Rules, None, false),
        entry("rules/drifted.md", ConfigCategoryKind::Rules, None, true),
    ]));
    assert!(model.regenerate_params().is_none());
    assert!(model.adopt_params().is_none());

    assert!(model.select("rules/drifted.md"));
    assert_eq!(
        model.regenerate_params(),
        Some(ConfigRegenerateParams {
            overwrite: vec!["/home/user/.claude/rules/drifted.md".to_owned()],
        })
    );
    assert_eq!(
        model.adopt_params(),
        Some(ConfigAdoptParams {
            source_path: "/home/user/.claude/rules/drifted.md".to_owned(),
            store_path: "rules/drifted.md".to_owned(),
        })
    );
}

#[test]
fn adopt_is_disabled_for_non_one_to_one_drift() {
    let mut model = FilesModel::new();
    let mut partial = entry("mcp/github.toml", ConfigCategoryKind::Mcp, None, true);
    partial.native_path = Some("/home/user/.claude.json".to_owned());
    partial.one_to_one = false;
    partial.adopt_into_source = false;
    model.set_entries_and_pick(list(vec![partial]));

    assert_eq!(
        model.regenerate_params(),
        Some(ConfigRegenerateParams {
            overwrite: vec!["/home/user/.claude.json".to_owned()],
        })
    );
    assert!(model.adopt_params().is_none());
    assert!(model.adopt_into_source_params().is_none());
    assert_eq!(
        model.adopt_blocked_reason(),
        Some("Adopt is only available for 1:1 Store files.")
    );
}

#[test]
fn reselecting_the_same_path_keeps_the_busy_and_message_lifecycle() {
    let mut model = FilesModel::new();
    model.set_entries_and_pick(list(vec![
        entry("rules/a.md", ConfigCategoryKind::Rules, None, true),
        entry("rules/b.md", ConfigCategoryKind::Rules, None, true),
    ]));
    model.begin_action(FilesAction::Regenerate);
    assert!(model.select("rules/a.md"));
    assert_eq!(model.action().running, Some(FilesAction::Regenerate));

    model.finish_action("Regenerated 1 file");
    assert!(model.select("rules/a.md"));
    assert_eq!(
        model.action().message.as_deref(),
        Some("Regenerated 1 file")
    );

    assert!(model.select("rules/b.md"));
    assert!(model.action().running.is_none());
    assert!(model.action().message.is_none());
}

#[test]
fn cached_parse_is_reused_without_parsing_again() {
    let mut model = FilesModel::new();
    model.set_entries_and_pick(list(vec![entry(
        "rules/style.md",
        ConfigCategoryKind::Rules,
        None,
        false,
    )]));
    let content = "---\nname: style\n---\n# Style\n";
    let first = model.apply_content(content);
    let hash = super::cache::content_hash(content);
    let second = model.cached(&hash).expect("cached parse");

    assert!(Arc::ptr_eq(&first, &second));
}

#[test]
fn editor_notice_does_not_clear_an_in_flight_action() {
    let mut model = FilesModel::new();
    model.set_entries_and_pick(list(vec![entry(
        "rules/style.md",
        ConfigCategoryKind::Rules,
        None,
        false,
    )]));
    model.begin_action(FilesAction::Adopt);
    model.set_message("Opened in external editor");
    assert_eq!(model.action().running, Some(FilesAction::Adopt));
    assert_eq!(
        model.action().message.as_deref(),
        Some("Opened in external editor")
    );

    model.set_error("editor failed");
    assert_eq!(model.action().running, Some(FilesAction::Adopt));
    assert_eq!(model.action().error.as_deref(), Some("editor failed"));
}

#[test]
fn config_changed_reloads_the_selected_store_path() {
    let mut model = FilesModel::new();
    model.set_entries_and_pick(list(vec![entry(
        "rules/style.md",
        ConfigCategoryKind::Rules,
        None,
        false,
    )]));

    assert_eq!(
        model.on_config_changed(&["rules/style.md".to_owned()]),
        Some("rules/style.md".to_owned())
    );
    assert_eq!(
        model.on_config_changed(&[]),
        Some("rules/style.md".to_owned())
    );
    assert_eq!(
        model.on_config_changed(&["rules/other.md".to_owned()]),
        None
    );
}

#[test]
fn apply_content_sets_detail_and_action_state_transitions() {
    let mut model = FilesModel::new();
    model.set_entries_and_pick(list(vec![entry(
        "rules/style.md",
        ConfigCategoryKind::Rules,
        None,
        false,
    )]));
    model.apply_content("---\nname: style\n---\n# Style\n");

    let detail = model.detail().expect("detail expected");
    assert_eq!(detail.row.path, "rules/style.md");
    assert_eq!(detail.parsed.frontmatter.rows[0].key, "name");
    assert_eq!(model.detail_status(), &LoadStatus::Idle);

    model.begin_action(FilesAction::Regenerate);
    assert_eq!(model.action().running, Some(FilesAction::Regenerate));
    model.finish_action("Regenerated 1 file");
    assert_eq!(
        model.action().message.as_deref(),
        Some("Regenerated 1 file")
    );
    model.fail_action("boom");
    assert_eq!(model.action().error.as_deref(), Some("boom"));
}

#[test]
fn toml_preview_keeps_line_breaks_and_indentation_while_markdown_stays_rendered() {
    let toml = "[command]\r\n  argv = [\"cargo\", \"test\"]\r\n\r\n[limits]\r\n  timeout = 30\r\n";
    let parsed_toml = parse_file_for_path("policies/standard-dev.toml", toml);
    assert!(!parsed_toml.frontmatter.present);
    assert_eq!(
        parsed_toml.markdown.blocks,
        vec![MarkdownBlock::CodeBlock {
            language: None,
            code: "[command]\n  argv = [\"cargo\", \"test\"]\n\n[limits]\n  timeout = 30"
                .to_owned(),
        }]
    );

    let markdown = "# Heading\n\n- item\n";
    let parsed_markdown = parse_file_for_path("rules/style.md", markdown);
    assert_eq!(parsed_markdown.markdown.blocks.len(), 2);
    assert!(matches!(
        parsed_markdown.markdown.blocks[0],
        MarkdownBlock::Heading { level: 1, .. }
    ));
    assert!(matches!(
        parsed_markdown.markdown.blocks[1],
        MarkdownBlock::ListItem { .. }
    ));
}
