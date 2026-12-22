use std::path::Path;

use zaino_harness::Harness;

#[test]
fn harness_identifiers_and_serde_round_trip() {
    assert_eq!(Harness::ALL, [Harness::Claude, Harness::Agy]);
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
fn adapters_report_pending_guards_slot() {
    use zaino_harness::{NotSupportedYet, Phase2Slots};

    for harness in Harness::ALL {
        assert_eq!(
            harness.phase2(),
            Phase2Slots {
                guards: NotSupportedYet,
            },
        );
    }
}

#[test]
fn agy_usage_labels_describe_the_consumed_share() -> Result<(), &'static str> {
    use serde_json::json;
    use zaino_harness::UsageReader;

    let UsageReader::Command(reader) = Harness::Agy.usage_reader() else {
        return Err("agy usage requires a manual command");
    };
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
