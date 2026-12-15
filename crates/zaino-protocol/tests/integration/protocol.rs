use serde_json::json;
use zaino_protocol::{
    ClientCapabilities, DaemonAuth, EffectiveComputeParams, HarnessKind, InitializeParams,
    JsonRpcError, JsonRpcNotification, JsonRpcRequest, JsonRpcResponse, METHOD_INITIALIZE,
    NOTIFY_CONFIG_CHANGED, PROTOCOL_VERSION, ProtocolVersion, RequestId, StoreRelativePath,
};

#[test]
fn auth_credential_is_bound_to_the_upgrade_and_debug_redacts_the_key() {
    let token = "synthetic-protocol-test-key"; // secret-scan:allow
    let auth = DaemonAuth::new(token);
    let key = b"first-websocket-key";
    let credential = auth.upgrade_token(key);
    assert!(auth.verify_upgrade_token(key, &credential));
    assert!(!auth.verify_upgrade_token(key, token));
    assert!(!auth.verify_upgrade_token(b"second-websocket-key", &credential));
    assert_eq!(format!("{auth:?}"), "DaemonAuth(<redacted>)");
}

#[test]
fn protocol_version_round_trips_as_integer() {
    assert_eq!(PROTOCOL_VERSION, 3);
    let version = ProtocolVersion::CURRENT;
    assert_eq!(version.as_u32(), PROTOCOL_VERSION);

    let encoded = serde_json::to_string(&version).expect("serialize ProtocolVersion");
    assert_eq!(encoded, PROTOCOL_VERSION.to_string());

    let decoded: ProtocolVersion =
        serde_json::from_str(&encoded).expect("deserialize ProtocolVersion");
    assert_eq!(decoded, version);
}

#[test]
fn jsonrpc_envelopes_and_phase1_schemas_round_trip() {
    let init_params = InitializeParams {
        protocol_version: ProtocolVersion::CURRENT,
        nonce: Some([42; 32]),
        client_name: "zaino".to_owned(),
        client_version: "0.1.0".to_owned(),
        capabilities: ClientCapabilities {
            live_notifications: true,
        },
    };
    let req = JsonRpcRequest {
        jsonrpc: "2.0".to_owned(),
        id: Some(RequestId::Number(1)),
        method: METHOD_INITIALIZE.to_owned(),
        params: Some(serde_json::to_value(&init_params).expect("serialize init params")),
    };
    let raw = serde_json::to_string(&req).expect("serialize request");
    let parsed: JsonRpcRequest = serde_json::from_str(&raw).expect("parse request");
    assert_eq!(parsed, req);

    let ok = JsonRpcResponse::ok(RequestId::String("abc".to_owned()), json!({"ok": true}));
    let ok_json = serde_json::to_value(&ok).expect("serialize ok response");
    assert_eq!(ok_json["jsonrpc"], "2.0");
    assert_eq!(ok_json["id"], "abc");
    assert_eq!(ok_json["result"]["ok"], true);
    assert!(ok_json.get("error").is_none());

    let err = JsonRpcResponse::err(None, JsonRpcError::method_not_found("unknown"));
    let err_json = serde_json::to_value(&err).expect("serialize err response");
    assert_eq!(err_json["error"]["code"], -32601);

    let notif = JsonRpcNotification::new(NOTIFY_CONFIG_CHANGED, json!({"paths": ["rules/a.md"]}));
    let notif_json = serde_json::to_value(&notif).expect("serialize notification");
    assert_eq!(notif_json["method"], "config.changed");

    let eff = EffectiveComputeParams {
        dir: "/tmp/repo".to_owned(),
        harness: HarnessKind::Claude,
        role: Some("implementer".to_owned()),
        probe_project_mcp: false,
    };
    let eff_val = serde_json::to_value(&eff).expect("serialize effective params");
    assert_eq!(eff_val["harness"], "claude");
}

#[test]
fn store_relative_paths_reject_ntfs_and_hfs_git_aliases() {
    for bad in [
        ".git/config",
        ".GIT/config",
        ".git./config",
        ".git /config",
        ".g\u{200c}it/config",
        ".g\u{200d}it/config",
        "git~1/config",
        "GIT~12/config",
    ] {
        assert!(
            StoreRelativePath::parse(bad).is_none(),
            "`{bad}` must be rejected"
        );
    }
    for ok in [
        ".gitignore",
        ".github/workflows/ci.yml",
        "git~x/config",
        "rules/a.md",
    ] {
        assert!(
            StoreRelativePath::parse(ok).is_some(),
            "`{ok}` must be accepted"
        );
    }
}
