use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use proptest::prelude::*;
use serde_json::json;
use zaino_protocol::{BindAddrError, DEFAULT_DAEMON_PORT, resolve_bind_addr};
use zaino_protocol::{
    ClientCapabilities, DaemonAuth, DaemonCapabilities, EffectiveComputeParams, Frame, HarnessKind,
    InitializeParams, JsonRpcError, JsonRpcNotification, JsonRpcRequest, JsonRpcResponse,
    MAX_FRAME_SIZE_BYTES, METHOD_INITIALIZE, NOTIFY_CONFIG_CHANGED, PROTOCOL_VERSION,
    ProtocolVersion, RequestId, StoreRelativePath, receiver_limits,
};

#[test]
fn an_older_peer_has_no_list_notifications() {
    let client: ClientCapabilities =
        serde_json::from_value(json!({"live_notifications": true})).expect("older Client");
    assert!(!client.list_notifications);
    assert_eq!(
        serde_json::to_value(&client).expect("serialize"),
        json!({"live_notifications": true})
    );

    let daemon: DaemonCapabilities = serde_json::from_value(json!({
        "live_notifications": true,
        "agent_config": true,
        "skill_packages": true,
        "store_sync": true,
        "supported_harnesses": [],
    }))
    .expect("older Daemon");
    assert!(!daemon.list_notifications);
}

#[test]
fn harness_metadata_matches_wire_ids_and_client_assets() {
    let expected = [
        (HarnessKind::Claude, "claude", "Claude Code", 0x8b_7c_ff),
        (HarnessKind::Agy, "agy", "agy", 0xf5_e5_3b),
        (HarnessKind::Codex, "codex", "Codex", 0x10_a3_7f),
        (HarnessKind::OpenCode, "opencode", "OpenCode", 0x3b_82_f6),
    ];
    assert_eq!(HarnessKind::ALL, expected.map(|row| row.0));
    for (kind, id, label, colour) in expected {
        assert_eq!(json!(kind), id);
        assert_eq!(kind.as_str(), id);
        assert_eq!(kind.display_name(), label);
        assert_eq!(kind.icon_path(), format!("icons/{id}.svg"));
        assert_eq!(kind.identity_rgb(), colour);
    }
}

#[test]
fn bind_errors_identify_the_rejected_input() {
    for input in ["", "not-an-address", "192.0.2.1:8080"] {
        let error = resolve_bind_addr(Some(input), false).expect_err("reject unsafe bind");
        assert!(error.to_string().contains(&format!("`{input}`")));
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        rng_seed: proptest::test_runner::RngSeed::Fixed(7432),
        ..ProptestConfig::default()
    })]

    #[test]
    fn bind_preserves_addresses_and_requires_remote_opt_in(
        ip in prop_oneof![
            any::<[u8; 4]>().prop_map(IpAddr::from),
            any::<[u8; 16]>().prop_map(IpAddr::from),
            any::<[u8; 3]>().prop_map(|[a, b, c]| IpAddr::V4(Ipv4Addr::new(127, a, b, c))),
            Just(IpAddr::V6(Ipv6Addr::LOCALHOST)),
        ],
        port in any::<u16>(),
    ) {
        let socket = SocketAddr::new(ip, port);
        for (input, addr) in [
            (format!(" {socket} "), socket),
            (ip.to_string(), SocketAddr::new(ip, DEFAULT_DAEMON_PORT)),
        ] {
            prop_assert_eq!(resolve_bind_addr(Some(&input), true), Ok(addr));
            let expected = if ip.is_loopback() {
                Ok(addr)
            } else {
                Err(BindAddrError::RemoteDisallowed { addr })
            };
            prop_assert_eq!(resolve_bind_addr(Some(&input), false), expected);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        rng_seed: proptest::test_runner::RngSeed::Fixed(7433),
        cases: 32,
        ..ProptestConfig::default()
    })]

    #[test]
    fn frame_encode_succeeds_exactly_when_the_receiver_accepts_the_bytes(
        delta in -8_i64..=8,
        method_len in 0_usize..=32,
    ) {
        let method = format!("test.method{}", "m".repeat(method_len));
        let limit = i64::try_from(MAX_FRAME_SIZE_BYTES).expect("frame limit fits in i64");
        let target = usize::try_from(limit + delta).expect("size near the frame limit");
        let empty = JsonRpcResponse::ok(RequestId::Number(1), json!({"blob": ""}));
        let base = serde_json::to_string(&empty).expect("encode empty response").len();
        let response = JsonRpcResponse::ok(
            RequestId::Number(1),
            json!({"blob": "a".repeat(target - base)}),
        );
        prop_assert_eq!(serde_json::to_string(&response).expect("encode response").len(), target);

        let result = Frame::encode(&response, &method);
        let accepted = receiver_limits().accepts(target);
        prop_assert_eq!(result.is_ok(), accepted);
        match result {
            Ok(frame) => {
                prop_assert_eq!(frame.len(), target);
                prop_assert_eq!(frame.as_str().len(), target);
            }
            Err(err) => {
                prop_assert_eq!(err.method, method);
                prop_assert_eq!(err.bytes, target);
                prop_assert_eq!(err.limit, MAX_FRAME_SIZE_BYTES);
            }
        }
    }
}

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
        client_name: zaino_protocol::ClientName::new("zaino"),
        client_version: "0.1.0".to_owned(),
        capabilities: ClientCapabilities {
            session_progress: true,
            agent_images: true,
            rich_views: true,
            live_notifications: true,
            list_notifications: true,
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

#[test]
fn permission_requested_deserializes_legacy_events_and_policy_files() {
    let legacy = json!({
        "kind": "permission_requested",
        "request_id": "perm-1",
        "tool_call_id": "tc-1",
        "title": "Run cargo test",
        "options": [
            { "option_id": "once", "name": "Allow once", "kind": "allow_once" }
        ]
    });
    let parsed: zaino_protocol::SessionEventKind =
        serde_json::from_value(legacy).expect("legacy permission_requested must deserialize");
    assert_eq!(
        parsed,
        zaino_protocol::SessionEventKind::PermissionRequested {
            request_id: "perm-1".to_owned(),
            tool_call_id: Some("tc-1".to_owned()),
            title: "Run cargo test".to_owned(),
            policy_files: Vec::new(),
            options: vec![zaino_protocol::PermissionOptionDto {
                option_id: "once".to_owned(),
                name: "Allow once".to_owned(),
                kind: "allow_once".to_owned(),
            }],
        }
    );

    let with_policies = zaino_protocol::SessionEventKind::PermissionRequested {
        request_id: "perm-2".to_owned(),
        tool_call_id: None,
        title: "Run git status".to_owned(),
        policy_files: vec!["review.toml".to_owned()],
        options: vec![],
    };
    let encoded = serde_json::to_value(&with_policies).expect("serialize permission_requested");
    assert_eq!(encoded["policy_files"], json!(["review.toml"]));
    let roundtrip: zaino_protocol::SessionEventKind =
        serde_json::from_value(encoded).expect("roundtrip permission_requested");
    assert_eq!(roundtrip, with_policies);
}

/// The Workspace fields of a Client that does not know `missing`.
#[derive(serde::Deserialize)]
struct OldWorkspace {
    id: String,
}

#[test]
fn workspace_missing_is_optional_for_old_peers() -> Result<(), serde_json::Error> {
    // An older Daemon sends no field.
    let old = serde_json::json!({
        "id": "ws-1", "path": "/repo", "name": "repo", "created_at_ms": 1
    });
    let workspace: zaino_protocol::WorkspaceDto = serde_json::from_value(old.clone())?;
    assert!(!workspace.missing);
    assert_eq!(serde_json::to_value(&workspace)?, old);

    // An older Client ignores the field of a newer Daemon.
    let missing = zaino_protocol::WorkspaceDto {
        missing: true,
        ..workspace
    };
    let wire = serde_json::to_value(&missing)?;
    assert_eq!(wire["missing"], true);
    assert_eq!(serde_json::from_value::<OldWorkspace>(wire)?.id, "ws-1");
    Ok(())
}

#[test]
fn client_names_strip_invisible_formatting() {
    assert_eq!(
        zaino_protocol::ClientName::new("a\u{200b}b\u{2060}c\u{feff}").as_str(),
        "abc"
    );
}
