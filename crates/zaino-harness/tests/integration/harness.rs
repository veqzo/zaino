use std::path::Path;

use zaino_harness::Harness;

#[test]
fn catalog_keeps_distinct_acp_model_ids_and_rejects_empty_refreshes() {
    for harness in Harness::ALL {
        assert_eq!(
            harness.model_catalog(&["fast", "", "fast", "provider/deep"]),
            Some(vec!["fast".to_owned(), "provider/deep".to_owned()])
        );
        assert_eq!(harness.model_catalog(&[" "]), None);
    }
}

#[test]
fn harness_identifiers_and_serde_round_trip() {
    assert_eq!(
        Harness::ALL,
        [
            Harness::Claude,
            Harness::Agy,
            Harness::Codex,
            Harness::OpenCode,
        ]
    );
    assert_eq!(Harness::Claude.as_str(), "claude");
    assert_eq!(Harness::Claude.display_name(), "Claude Code");
    assert_eq!(Harness::Agy.as_str(), "agy");
    assert_eq!(Harness::Agy.display_name(), "agy");
    assert_eq!(Harness::Claude.to_string(), "claude");

    for harness in Harness::ALL {
        let encoded = serde_json::to_string(&harness).expect("serialize Harness");
        let decoded: Harness = serde_json::from_str(&encoded).expect("deserialize Harness");
        assert_eq!(decoded, harness);
    }
}

#[test]
fn harness_lookup_parses_known_and_rejects_unknown_ids() {
    for harness in Harness::ALL {
        assert_eq!(Harness::from_id(harness.as_str()), Some(harness));
    }
    assert_eq!(Harness::from_id("unknown"), None);
    assert_eq!(Harness::from_id("Claude"), None);
}

#[test]
fn harness_acp_launch_specs_are_defined_per_adapter() {
    let claude = Harness::Claude.acp_launch_spec();
    assert_eq!(claude.program.to_string_lossy(), "claude-agent-acp");
    assert_eq!(claude.args, Vec::<String>::new());

    let agy = Harness::Agy.acp_launch_spec();
    assert_eq!(agy.program.to_string_lossy(), "agy");
    assert_eq!(agy.args, vec!["acp"]);
}

#[test]
fn shared_session_writes_only_to_side_directory() {
    use zaino_harness::ConfigRoot;
    let root = ConfigRoot::Shared {
        home: "native".into(),
        side_dir: "private".into(),
    };
    assert_eq!(root.writable(), Path::new("private"));
}

#[test]
fn launch_debug_omits_secret_arguments_and_environment_values() {
    let mut launch = Harness::ALL[0].acp_launch_spec();
    launch.args.push("synthetic-authorization".into());
    launch
        .env
        .insert("LOGIN".into(), "synthetic-credential".into());
    let output = format!("{launch:?}");
    assert!(!output.contains("synthetic-authorization"));
    assert!(!output.contains("synthetic-credential"));
}

#[test]
fn resolve_login_rejects_empty_secret() {
    use zaino_harness::{LoginInputs, LoginMode};
    let mut secrets = zaino_config::SecretMap::new();
    secrets.insert_env("CLAUDE_CODE_OAUTH_TOKEN".into(), "  ".into());
    let input = LoginInputs {
        home: Path::new("home"),
        root: Path::new("private"),
        secrets: &secrets,
        mode: LoginMode::Private,
    };
    assert!(Harness::Claude.resolve_login(&input).is_err());
}

#[test]
fn agy_usage_labels_describe_the_consumed_share() -> Result<(), &'static str> {
    use serde_json::json;
    use zaino_harness::{LoginInputs, LoginMode, UsageSource};

    let secrets = zaino_config::SecretMap::new();
    let login = Harness::Agy
        .resolve_login(&LoginInputs {
            home: Path::new("home"),
            root: Path::new("private"),
            secrets: &secrets,
            mode: LoginMode::Private,
        })
        .map_err(|_| "agy login should resolve")?;
    let UsageSource::Command(reader) = Harness::Agy.usage_source(&login) else {
        return Err("agy usage requires a manual command");
    };
    assert_eq!(reader.refusal_limit, 2);
    let group = |name: &str, short: f64, week: f64| {
        json!({
            "name": name,
            "buckets": [
                {"id": "short", "name": "Five Hour Limit Remaining", "window": "5h", "remaining_fraction": short},
                {"id": "week", "name": "Weekly Limit Remaining", "window": "weekly", "remaining_fraction": week}
            ]
        })
    };
    let windows = (reader.parse)(&json!({
        "status": "SUCCESS",
        "command": {"name": "usage", "data": {"groups": [
            group("Gemini Models", 0.82, 0.95),
            group("Claude and GPT models", 1.0, 0.0)
        ]}}
    }));
    let displayed: Vec<_> = windows
        .iter()
        .map(|window| {
            let used = window.used_percent.expect("available window");
            format!("{} {used:.0}%", window.label)
        })
        .collect();
    assert_eq!(
        displayed,
        [
            "Gemini Models · 5h used 18%",
            "Gemini Models · Week used 5%",
            "Claude and GPT models · 5h used 0%",
            "Claude and GPT models · Week used 100%",
        ]
    );
    Ok(())
}

#[test]
fn agy_links_the_linux_file_login_and_accepts_only_json_objects() {
    let home = Path::new("/home/user");
    let root = Path::new("/data/sessions/sess-1/config");
    let links = Harness::Agy.session_credential_links(home, root);
    assert!(
        Harness::Claude
            .session_credential_links(home, root)
            .is_empty()
    );
    if !cfg!(target_os = "linux") {
        assert!(links.is_empty());
        return;
    }
    assert_eq!(links.len(), 1, "{links:?}");
    let link = links.first().expect("one link");
    assert_eq!(
        link.source,
        home.join(".gemini/antigravity-cli/antigravity-oauth-token")
    );
    assert_eq!(
        link.destination,
        root.join("antigravity-cli/antigravity-oauth-token")
    );
    assert!((link.accepts)(br#"{"token":"synthetic"}"#));
    assert!(!(link.accepts)(b"synthetic fixture"));
    assert!(!(link.accepts)(b"[]"));
}

#[test]
fn agy_update_steps_fixture_maps_to_claude_plan_and_unknown_shapes_stay_unchanged() {
    use serde_json::{Value, json};

    let fixture: Vec<Value> =
        serde_json::from_str(include_str!("../fixtures/agy-update-steps.json"))
            .expect("parse agy update_steps fixture");
    assert_eq!(fixture.len(), 2, "tool_call and tool_call_update");
    let claude_plan = json!({
        "sessionUpdate": "plan_update",
        "plan": {
            "type": "items",
            "planId": "plan",
            "entries": [
                {"content": "One", "priority": "medium", "status": "completed"},
                {"content": "Two", "priority": "medium", "status": "in_progress"},
                {"content": "Three", "priority": "medium", "status": "pending"}
            ]
        }
    });
    for raw in fixture {
        let mut update = raw.clone();
        Harness::Agy.normalize_acp_update(&mut update);
        assert_eq!(update, claude_plan, "raw fixture update: {raw}");
    }

    let mut claude_after = claude_plan.clone();
    Harness::Claude.normalize_acp_update(&mut claude_after);
    assert_eq!(claude_after, claude_plan);

    for original in [
        json!({
            "sessionUpdate": "tool_call",
            "name": "update_steps",
            "rawInput": {"steps": [{"title": "One", "status": "blocked"}]}
        }),
        json!({
            "sessionUpdate": "tool_call_update",
            "name": "update_steps",
            "rawInput": {"steps": [{"status": "pending"}]}
        }),
        json!({
            "sessionUpdate": "tool_call",
            "name": "update_steps",
            "rawInput": {"steps": "One"}
        }),
        json!({
            "sessionUpdate": "tool_call",
            "name": "other",
            "rawInput": {"steps": [{"title": "One", "status": "pending"}]}
        }),
        json!({"sessionUpdate": "plan", "entries": []}),
    ] {
        let mut update = original.clone();
        Harness::Agy.normalize_acp_update(&mut update);
        assert_eq!(update, original);
    }
}

#[test]
fn harnesses_declare_secret_env_vars_and_usage_refusal_limits() -> Result<(), &'static str> {
    use zaino_harness::{LoginInputs, LoginMode, UsageSource};

    assert_eq!(
        Harness::Claude.secret_env_vars(),
        &["CLAUDE_CODE_OAUTH_TOKEN"]
    );
    assert_eq!(Harness::Agy.secret_env_vars(), [] as [&str; 0]);

    let mut secrets = zaino_config::SecretMap::new();
    secrets.insert_env("CLAUDE_CODE_OAUTH_TOKEN".into(), "synthetic-value".into());
    let login = Harness::Claude
        .resolve_login(&LoginInputs {
            home: Path::new("home"),
            root: Path::new("private"),
            secrets: &secrets,
            mode: LoginMode::Private,
        })
        .map_err(|_| "claude login resolves")?;
    let UsageSource::Http(reader) = Harness::Claude.usage_source(&login) else {
        return Err("claude usage source must be Http");
    };
    assert_eq!(reader.refusal_limit, 2);
    Ok(())
}
