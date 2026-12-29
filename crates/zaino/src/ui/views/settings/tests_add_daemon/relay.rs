use gpui::{Modifiers, TestAppContext};

use super::super::add_daemon::ProbeStatus;
use super::super::{Section, SettingsPage};
use super::{click_settings_add_daemon, rt};
use crate::model::settings::{RemoteDaemon, RemoteTransport};
use crate::ui::test_frames::DrawnBounds as _;

#[gpui::test]
fn relay_add_accepts_uri_and_manual_fields(app: &mut TestAppContext) {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::in_memory(rt(), cx);
        page.section = Section::Daemons;
        page
    });
    view.run_until_parked_with_frame();
    click_settings_add_daemon(&mut view);
    let switch = view.drawn_bounds("add-daemon-relay").unwrap();
    view.simulate_click(switch.center(), Modifiers::default());
    view.run_until_parked_with_frame();
    assert!(view.drawn_bounds("relay-token").is_some());
    view.simulate_keystrokes("f6");
    view.run_until_parked_with_frame();
    assert!(view.drawn_bounds("add-daemon-destination").is_some());
    view.simulate_keystrokes("f6");
    view.run_until_parked_with_frame();
    assert!(view.drawn_bounds("relay-token").is_some());
    let pairing = zaino_relay::Pairing {
        relay_url: "ws://localhost".into(),
        daemon_id: zaino_relay::DaemonId::from_public_key([1; 32]),
        daemon_pubkey: [2; 32],
        one_time_secret: [3; 32],
    };
    page.update(&mut view, |page, cx| {
        page.set_relay_field(0, pairing.uri().unwrap(), cx);
        page.set_relay_field(4, "synthetic-token".into(), cx);
        let state = page.add_daemon.as_ref().unwrap();
        assert!(state.can_submit());
        let target = state.transport();
        let saved = serde_json::to_string(&target).unwrap();
        assert!(!saved.contains("synthetic-token"));
        assert!(!saved.contains("secret"));
        assert_eq!(target, serde_json::from_str(&saved).unwrap());
        page.set_relay_field(0, pairing.relay_url, cx);
        assert!(!page.add_daemon.as_ref().unwrap().can_submit());
        for i in 1_u8..=3 {
            page.set_relay_field(usize::from(i), URL_SAFE_NO_PAD.encode([i; 32]), cx);
        }
        let state = page.add_daemon.as_ref().unwrap();
        assert!(state.can_submit());
        assert_eq!(target, state.transport());
        page.add_remote_daemon(
            RemoteDaemon {
                transport: target,
                label: "Test".into(),
            },
            cx,
        )
        .unwrap();
        page.set_relay_field(2, URL_SAFE_NO_PAD.encode([9; 32]), cx);
        let state = page.add_daemon.as_ref().unwrap();
        assert!(matches!(&state.status,ProbeStatus::Error(message) if message.contains("key")));
        assert!(!state.can_submit());
    });
}

#[gpui::test]
fn relay_add_validates_and_stores_optional_editor_targets(app: &mut TestAppContext) {
    let (page, mut view) = app.add_window_view(|_, cx| {
        let mut page = SettingsPage::in_memory(rt(), cx);
        page.section = Section::Daemons;
        page
    });
    view.run_until_parked_with_frame();
    click_settings_add_daemon(&mut view);
    let switch = view.drawn_bounds("add-daemon-relay").unwrap();
    view.simulate_click(switch.center(), Modifiers::default());
    view.run_until_parked_with_frame();
    assert!(view.drawn_bounds("relay-ssh-destination").is_some());
    assert!(view.drawn_bounds("relay-editor-url").is_some());

    let pairing = zaino_relay::Pairing {
        relay_url: "ws://localhost".into(),
        daemon_id: zaino_relay::DaemonId::from_public_key([1; 32]),
        daemon_pubkey: [2; 32],
        one_time_secret: [3; 32],
    };
    page.update(&mut view, |page, cx| {
        page.set_relay_field(0, pairing.uri().unwrap(), cx);
        page.set_relay_ssh_destination("-oProxyCommand=id".into(), cx);
        let state = page.add_daemon.as_ref().unwrap();
        assert!(
            matches!(&state.status, ProbeStatus::Error(message) if message.contains("Invalid SSH destination"))
        );
        assert!(!state.can_submit());

        page.set_relay_ssh_destination("me@relay-host".into(), cx);
        page.set_relay_editor_url_template("https://vscode.dev/tunnel/dev{path}".into(), cx);
        let state = page.add_daemon.as_ref().unwrap();
        assert!(state.can_submit());
        let transport = state.transport();
        let json = serde_json::to_string(&transport).unwrap();
        assert!(json.contains("me@relay-host"));
        assert!(json.contains("https://vscode.dev/tunnel/dev{path}"));
        let parsed: RemoteTransport = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, transport);

        page.set_relay_editor_url_template("file:///etc/passwd".into(), cx);
        let state = page.add_daemon.as_ref().unwrap();
        assert!(!state.can_submit());
        assert!(
            matches!(&state.status, ProbeStatus::Error(message) if message.contains("http://"))
        );
    });
}
