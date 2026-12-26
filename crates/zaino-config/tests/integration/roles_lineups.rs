use std::fs;

use tempfile::TempDir;
use zaino_config::{
    MachineName, SkillsMode, StoreLoadError, StoreRoot, StructuredStoreError, init_store,
    load_lineups, load_store, load_structured_store,
};

#[test]
fn lineup_suggestions_round_trip_without_rewriting_sources() {
    let tmp = TempDir::new().unwrap();
    let root = StoreRoot::new(tmp.path().join(".zaino"));
    init_store(&root).unwrap();
    let dir = root.as_path().join("lineups");
    let path = dir.join("day.toml");
    let original = "# keep\r\nfallback = 'night'\r\n[thresholds.claude]\r\nfive_hour = 70\r\nseven_day = 90\r\n";
    fs::write(&path, original).unwrap();
    fs::write(dir.join("night.toml"), "").unwrap();
    let entries = load_lineups(&root).unwrap();
    let day = &entries[0];
    assert_eq!(day.fallback.as_deref(), Some("night"));
    assert_eq!(day.thresholds["claude"]["five_hour"], 70);
    assert_eq!(day.thresholds["claude"]["seven_day"], 90);
    let copy = StoreRoot::new(tmp.path().join("copy"));
    init_store(&copy).unwrap();
    for entry in &entries {
        fs::write(
            copy.as_path().join(&entry.store_path),
            toml::to_string(entry).unwrap(),
        )
        .unwrap();
    }
    assert_eq!(load_structured_store(&copy, &[]).unwrap().lineups, entries);
    assert_eq!(fs::read(path).unwrap(), original.as_bytes());
}

#[test]
fn invalid_fallback_identifies_both_lineups_and_preserves_input() {
    let tmp = TempDir::new().unwrap();
    let root = StoreRoot::new(tmp.path().join(".zaino"));
    init_store(&root).unwrap();
    let path = root.as_path().join("lineups/day.toml");
    for target in ["missing", "day", ""] {
        let raw = format!("fallback = '{target}'\n");
        fs::write(&path, &raw).unwrap();
        for error in [
            load_lineups(&root).unwrap_err(),
            load_store(&root, &[]).unwrap_err(),
        ] {
            let message = error.to_string();
            assert!(
                message.contains("day") && message.contains(&format!("{target:?}")),
                "{message}"
            );
        }
        assert_eq!(fs::read(&path).unwrap(), raw.as_bytes());
    }
}

#[test]
fn loads_roles_and_lineups_with_expected_defaults() {
    let tmp = TempDir::new().expect("temp dir");
    let root = StoreRoot::new(tmp.path().join(".zaino"));
    init_store(&root).expect("init store");

    fs::write(
        root.as_path().join("roles").join("implementer.toml"),
        r#"
name = "Implementer"
description = "Writes code and tests for a ticket."
policy = "standard-dev"
instructions = "Work only inside your worktree."
skills_mode = "explicit"
include_rules = ["02-extra"]
exclude_rules = ["03-skip"]
include_skills = ["tdd"]
exclude_skills = ["blocked-skill"]
include_mcp = ["github"]
exclude_mcp = ["danger-mcp"]
"#,
    )
    .expect("write implementer role");

    fs::write(
        root.as_path().join("roles").join("minimal.toml"),
        r#"
description = "Minimal role"
"#,
    )
    .expect("write minimal role");

    fs::write(
        root.as_path()
            .join("lineups")
            .join("claude-orchestrates.toml"),
        r#"
name = "Claude orchestrates"
description = "Claude plans and implements, agy explores."

[roles.planner]
harness = "claude"
model = "opus"

[roles.explorer]
harness = "agy"
"#,
    )
    .expect("write lineup");

    let store = load_structured_store(&root, &[]).expect("load structured store");
    assert_eq!(store.roles.len(), 2);

    let imp = store.resolve_role("implementer").expect("implementer role");
    assert_eq!(imp.name, "Implementer");
    assert_eq!(imp.policy.as_deref(), Some("standard-dev"));
    assert_eq!(
        imp.instructions.as_deref(),
        Some("Work only inside your worktree.")
    );
    assert_eq!(imp.skills_mode, SkillsMode::Explicit);
    assert_eq!(imp.include_rules, vec!["02-extra"]);
    assert_eq!(imp.exclude_rules, vec!["03-skip"]);
    assert_eq!(imp.include_skills, vec!["tdd"]);
    assert_eq!(imp.exclude_skills, vec!["blocked-skill"]);
    assert_eq!(imp.include_mcp, vec!["github"]);
    assert_eq!(imp.exclude_mcp, vec!["danger-mcp"]);

    let minimal = store.resolve_role("minimal").expect("minimal role");
    assert_eq!(minimal.name, "minimal");
    assert_eq!(minimal.policy, None);
    assert_eq!(minimal.instructions, None);
    assert_eq!(minimal.skills_mode, SkillsMode::All);

    assert_lineup_defaults(&store).expect("structured fixture");
}

#[test]
fn role_selection_enforces_exclude_include_and_harness_machine_precedence() {
    let tmp = TempDir::new().expect("temp dir");
    let root = StoreRoot::new(tmp.path().join(".zaino"));
    init_store(&root).expect("init store");

    fs::write(
        root.as_path().join("roles").join("reviewer.toml"),
        r#"
name = "Reviewer"
policy = "readonly-audit"
skills_mode = "explicit"
include_rules = ["01-forced", "02-both", "03-wrong-harness", "04-wrong-machine"]
exclude_rules = ["02-both", "05-excluded"]
include_skills = ["review", "excluded-skill"]
exclude_skills = ["excluded-skill"]
include_mcp = ["github", "disabled-mcp"]
exclude_mcp = ["blocked-mcp"]
"#,
    )
    .expect("write reviewer role");

    // Rules
    fs::write(
        root.as_path().join("rules").join("01-forced.md"),
        "---\nroles: [planner]\n---\nForced rule.\n",
    )
    .expect("write 01-forced");
    fs::write(
        root.as_path().join("rules").join("02-both.md"),
        "---\nroles: [reviewer]\n---\nBoth include and exclude -> excluded.\n",
    )
    .expect("write 02-both");
    fs::write(
        root.as_path().join("rules").join("03-wrong-harness.md"),
        "---\nharnesses: [agy]\n---\nWrong harness.\n",
    )
    .expect("write 03-wrong-harness");
    fs::write(
        root.as_path().join("rules").join("04-wrong-machine.md"),
        "---\nmachines: [other-box]\n---\nWrong machine.\n",
    )
    .expect("write 04-wrong-machine");
    fs::write(
        root.as_path().join("rules").join("05-excluded.md"),
        "# Normal rule excluded by role\n",
    )
    .expect("write 05-excluded");
    fs::write(
        root.as_path().join("rules").join("06-default.md"),
        "# Normal rule included by default\n",
    )
    .expect("write 06-default");

    // Skills
    for (name, content) in [
        ("review", "---\nroles: [planner]\n---\nReview skill.\n"),
        ("excluded-skill", "# Excluded\n"),
        ("unlisted-skill", "# Unlisted in explicit mode\n"),
    ] {
        let dir = root.as_path().join("skills").join(name);
        fs::create_dir_all(&dir).expect("create skill dir");
        fs::write(dir.join("SKILL.md"), content).expect("write skill");
    }

    // MCP servers
    fs::write(
        root.as_path().join("mcp").join("github.toml"),
        "roles = [\"planner\"]\ncommand = \"gh-mcp\"\n",
    )
    .expect("write github mcp");
    fs::write(
        root.as_path().join("mcp").join("disabled-mcp.toml"),
        "enabled = false\ncommand = \"nope\"\n",
    )
    .expect("write disabled mcp");
    fs::write(
        root.as_path().join("mcp").join("blocked-mcp.toml"),
        "command = \"blocked\"\n",
    )
    .expect("write blocked mcp");

    let snapshot = load_store(&root, &[]).expect("load store");
    let role = snapshot
        .structured
        .resolve_role("reviewer")
        .expect("reviewer role");
    let machine = MachineName::new("laptop").expect("machine");

    let selected_rules: Vec<&str> = snapshot
        .markdown
        .rules
        .iter()
        .filter(|r| role.selects_rule(r, "claude", &machine))
        .map(|r| r.name.as_str())
        .collect();
    assert_eq!(selected_rules, vec!["01-forced", "06-default"]);

    let selected_skills: Vec<&str> = snapshot
        .markdown
        .skills
        .iter()
        .filter(|s| role.selects_skill(s, "claude", &machine))
        .map(|s| s.name.as_str())
        .collect();
    assert_eq!(selected_skills, vec!["review"]);

    let selected_mcp: Vec<&str> = snapshot
        .structured
        .mcp_servers
        .iter()
        .filter(|m| role.selects_mcp(m, "claude", &machine))
        .map(|m| m.name.as_str())
        .collect();
    assert_eq!(selected_mcp, vec!["github"]);
}

#[test]
fn rejects_invalid_role_and_lineup_fields() {
    let tmp = TempDir::new().expect("temp dir");
    let root = StoreRoot::new(tmp.path().join(".zaino"));
    init_store(&root).expect("init store");

    fs::write(
        root.as_path().join("roles").join("bad.toml"),
        "policy = \"  \"\n",
    )
    .expect("write bad role");

    let err = load_structured_store(&root, &[]).expect_err("empty policy should fail");
    assert!(matches!(
        err,
        StoreLoadError::Structured {
            source: StructuredStoreError::EmptyRolePolicy,
            ..
        }
    ));

    fs::remove_file(root.as_path().join("roles").join("bad.toml")).expect("remove bad role");
    fs::write(
        root.as_path().join("lineups").join("bad.toml"),
        "[roles.planner]\nharness = \"\"\n",
    )
    .expect("write bad lineup");

    let err = load_structured_store(&root, &[]).expect_err("empty harness should fail");
    assert!(matches!(
        err,
        StoreLoadError::Structured {
            source: StructuredStoreError::EmptyLineupField {
                field: "roles.harness"
            },
            ..
        }
    ));
}

fn assert_lineup_defaults(
    store: &zaino_config::StructuredStore,
) -> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(store.lineups.len(), 1);
    let lineup = store
        .resolve_lineup("claude-orchestrates")
        .ok_or("lineup present")?;
    assert_eq!(lineup.name, "Claude orchestrates");
    assert_eq!(lineup.roles["planner"].harness, "claude");
    assert_eq!(lineup.roles["planner"].model.as_deref(), Some("opus"));
    assert_eq!(lineup.roles["explorer"].harness, "agy");
    assert_eq!(lineup.roles["explorer"].model, None);
    Ok(())
}
