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
fn harness_acp_launch_specs_are_defined_per_adapter() {
    let claude = Harness::Claude.acp_launch_spec();
    assert_eq!(claude.program.to_string_lossy(), "claude-agent-acp");
    assert_eq!(claude.args, Vec::<String>::new());

    let agy = Harness::Agy.acp_launch_spec();
    assert_eq!(agy.program.to_string_lossy(), "agy");
    assert_eq!(agy.args, vec!["acp"]);
}

#[test]
fn adapters_report_supported_and_pending_session_slots() {
    use zaino_harness::{NotSupportedYet, Phase2Slots};

    for harness in Harness::ALL {
        assert_eq!(
            harness.phase2(),
            Phase2Slots {
                launch: harness == Harness::Agy,
                session_config_plan: harness == Harness::Agy,
                login_check: NotSupportedYet,
                usage_reader: NotSupportedYet,
                limit_signal: NotSupportedYet,
                guards: NotSupportedYet,
            },
        );
    }
}
