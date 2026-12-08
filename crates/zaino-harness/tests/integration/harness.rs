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
