use zaino_protocol::PROTOCOL_VERSION;

#[test]
fn client_uses_current_protocol_version() {
    assert_eq!(zaino::protocol_version().as_u32(), PROTOCOL_VERSION);
}
