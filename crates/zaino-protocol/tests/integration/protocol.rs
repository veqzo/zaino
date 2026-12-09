use zaino_protocol::{PROTOCOL_VERSION, ProtocolVersion};

#[test]
fn protocol_version_round_trips_as_integer() {
    let version = ProtocolVersion::CURRENT;
    assert_eq!(version.as_u32(), PROTOCOL_VERSION);

    let encoded = serde_json::to_string(&version).expect("serialize ProtocolVersion");
    assert_eq!(encoded, "1");

    let decoded: ProtocolVersion =
        serde_json::from_str(&encoded).expect("deserialize ProtocolVersion");
    assert_eq!(decoded, version);
}
